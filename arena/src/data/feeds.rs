//! Pluggable point-in-time data feed ingestion (`arena ingest fred|edgar|alpaca`).
//!
//! All ingested event/macro datasets carry explicit `available_at` UTC timestamps and
//! SHA-256 manifests so strategies can never observe data before it was public.

use std::fs::{self, File};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use arrow_array::{Float64Array, RecordBatch, StringArray, TimestampNanosecondArray};
use arrow_schema::{DataType, Field, Schema, TimeUnit};
use chrono::{DateTime, Days, NaiveDate, NaiveTime, TimeZone, Utc};
use parquet::arrow::ArrowWriter;
use parquet::file::properties::WriterProperties;
use reqwest::Client;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::data::events::EventRow;
use crate::data::DataError;

/// Default macro series fetched from FRED public CSV endpoints (no API key required).
pub const DEFAULT_FRED_SERIES: &[(&str, &str)] = &[
    ("DTB3", "3-Month Treasury Bill Secondary Market Rate (%) — daily risk-free rate"),
    ("T10Y2Y", "10-Year Treasury Constant Maturity Minus 2-Year (%) — yield curve slope"),
    ("BAMLH0A0HYM2", "ICE BofA US High Yield Index Option-Adjusted Spread (%) — credit stress"),
    ("VIXCLS", "CBOE Volatility Index (VIX) close — equity implied volatility regime"),
];

/// Parse FRED public CSV (`DATE,VALUE`) into strictly point-in-time `EventRow`s.
///
/// Conservative `available_at`: next calendar day at `14:30:00 UTC` (09:30/10:30 NY),
/// guaranteeing a daily bar at close on day `T` never sees day `T`'s FRED print early.
pub fn parse_fred_csv(series_id: &str, csv_text: &str) -> Result<Vec<EventRow>, DataError> {
    let mut rows = Vec::new();
    for (idx, line) in csv_text.lines().enumerate() {
        if idx == 0 || line.trim().is_empty() {
            continue;
        }
        let Some((date_str, val_str)) = line.split_once(',') else {
            continue;
        };
        let val_str = val_str.trim();
        if val_str.is_empty() || val_str == "." {
            continue;
        }
        let Ok(val) = val_str.parse::<f64>() else {
            continue;
        };
        if !val.is_finite() {
            continue;
        }
        let Ok(date) = NaiveDate::parse_from_str(date_str.trim(), "%Y-%m-%d") else {
            continue;
        };
        let next_day = date
            .checked_add_days(Days::new(1))
            .ok_or_else(|| DataError::Invalid("Date overflow".to_string()))?;
        let avail_dt = Utc.from_utc_datetime(
            &next_day.and_time(NaiveTime::from_hms_opt(14, 30, 0).unwrap()),
        );
        let Some(avail_ns) = avail_dt.timestamp_nanos_opt() else {
            continue;
        };
        rows.push(EventRow {
            available_at_ns: avail_ns,
            symbol: series_id.to_uppercase(),
            transaction_type: "macro_release".to_string(),
            value: val,
            member_name: date_str.trim().to_string(),
            chamber: "FRED".to_string(),
        });
    }
    rows.sort_by_key(|r| r.available_at_ns);
    Ok(rows)
}

/// Parse SEC EDGAR submissions JSON (`filings.recent`) for Form 4 insider filings.
///
/// Uses SEC's exact `acceptanceDateTime` as `available_at` (true point-in-time availability).
pub fn parse_sec_form4_submissions(symbol: &str, json_val: &Value) -> Vec<EventRow> {
    let mut out = Vec::new();
    let Some(recent) = json_val.get("filings").and_then(|f| f.get("recent")) else {
        return out;
    };
    let forms = recent
        .get("form")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    let acceptance = recent
        .get("acceptanceDateTime")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    let accession = recent
        .get("accessionNumber")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    let filing_dates = recent
        .get("filingDate")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();

    for i in 0..forms.len() {
        let form = forms[i].as_str().unwrap_or("");
        if form != "4" && form != "4/A" {
            continue;
        }
        let acc_ts = acceptance.get(i).and_then(|v| v.as_str()).unwrap_or("");
        let parsed_ns = DateTime::parse_from_rfc3339(acc_ts)
            .ok()
            .and_then(|dt| dt.with_timezone(&Utc).timestamp_nanos_opt())
            .or_else(|| {
                // Fallback: next day 14:30 UTC after filingDate if acceptanceDateTime absent
                let fd = filing_dates.get(i).and_then(|v| v.as_str())?;
                let d = NaiveDate::parse_from_str(fd, "%Y-%m-%d").ok()?.checked_add_days(Days::new(1))?;
                Utc.from_utc_datetime(&d.and_time(NaiveTime::from_hms_opt(14, 30, 0).unwrap()))
                    .timestamp_nanos_opt()
            });
        let Some(avail_ns) = parsed_ns else {
            continue;
        };
        out.push(EventRow {
            available_at_ns: avail_ns,
            symbol: symbol.to_uppercase(),
            transaction_type: format!("form_{form}"),
            value: 1.0,
            member_name: accession
                .get(i)
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
            chamber: "SEC_EDGAR".to_string(),
        });
    }
    out.sort_by_key(|r| r.available_at_ns);
    out
}

/// Write normalized `EventRow`s into `data/events/{name}.parquet` + manifest JSON.
pub fn write_event_parquet(
    data_root: &Path,
    name: &str,
    source_url: &str,
    verified: bool,
    notes: Vec<String>,
    mut rows: Vec<EventRow>,
) -> Result<usize, DataError> {
    rows.sort_by_key(|r| r.available_at_ns);
    let events_dir = data_root.join("events");
    fs::create_dir_all(&events_dir)?;
    let parquet_path = events_dir.join(format!("{name}.parquet"));

    let schema = Arc::new(Schema::new(vec![
        Field::new(
            "available_at",
            DataType::Timestamp(TimeUnit::Nanosecond, Some("UTC".into())),
            false,
        ),
        Field::new("symbol", DataType::Utf8, false),
        Field::new("transaction_type", DataType::Utf8, false),
        Field::new("value", DataType::Float64, false),
        Field::new("member_name", DataType::Utf8, false),
        Field::new("chamber", DataType::Utf8, false),
    ]));

    let avail_arr = TimestampNanosecondArray::from(
        rows.iter().map(|r| r.available_at_ns).collect::<Vec<_>>(),
    )
    .with_timezone("UTC");
    let sym_arr = StringArray::from(rows.iter().map(|r| r.symbol.as_str()).collect::<Vec<_>>());
    let tx_arr = StringArray::from(
        rows.iter()
            .map(|r| r.transaction_type.as_str())
            .collect::<Vec<_>>(),
    );
    let val_arr = Float64Array::from(rows.iter().map(|r| r.value).collect::<Vec<_>>());
    let mem_arr = StringArray::from(
        rows.iter()
            .map(|r| r.member_name.as_str())
            .collect::<Vec<_>>(),
    );
    let ch_arr = StringArray::from(rows.iter().map(|r| r.chamber.as_str()).collect::<Vec<_>>());

    let batch = RecordBatch::try_new(
        schema.clone(),
        vec![
            Arc::new(avail_arr),
            Arc::new(sym_arr),
            Arc::new(tx_arr),
            Arc::new(val_arr),
            Arc::new(mem_arr),
            Arc::new(ch_arr),
        ],
    )?;

    let file = File::create(&parquet_path)?;
    let props = WriterProperties::builder().build();
    let mut writer = ArrowWriter::try_new(file, schema, Some(props))?;
    writer.write(&batch)?;
    writer.close()?;

    let bytes = fs::read(&parquet_path)?;
    let sha = hex::encode(Sha256::digest(&bytes));
    let start = rows
        .first()
        .map(|r| crate::data::ns_to_rfc3339(r.available_at_ns))
        .unwrap_or_default();
    let end = rows
        .last()
        .map(|r| crate::data::ns_to_rfc3339(r.available_at_ns))
        .unwrap_or_default();

    let manifest = json!({
        "name": format!("data/events/{name}.parquet"),
        "schema_version": "1.0.0",
        "calendar": "XNYS",
        "created_at": Utc::now().to_rfc3339(),
        "kind": "events",
        "frequency": "event",
        "feed": "point_in_time",
        "adjustment": "not_applicable",
        "source": source_url,
        "start": start.chars().take(10).collect::<String>(),
        "through": end.chars().take(10).collect::<String>(),
        "verified": verified,
        "notes": notes,
        "row_count": rows.len(),
        "fill_rate": 0.0,
        "date_range": { "start": start, "end": end },
        "sha256": sha,
    });
    fs::write(
        events_dir.join(format!("{name}.manifest.json")),
        serde_json::to_string_pretty(&manifest)?,
    )?;

    Ok(rows.len())
}

/// Fetch all configured FRED macro series into `data/events/macro_fred.parquet`.
pub async fn ingest_fred_macro(
    data_root: &Path,
    series: &[&str],
) -> Result<usize, DataError> {
    let client = Client::builder()
        .timeout(Duration::from_secs(30))
        .user_agent("FinancialModelsArena/0.1 (research; contact@example.com)")
        .build()
        .map_err(|e| DataError::Invalid(e.to_string()))?;

    let mut all_rows = Vec::new();
    for &sid in series {
        let url = format!("https://fred.stlouisfed.org/graph/fredgraph.csv?id={sid}");
        let resp = client
            .get(&url)
            .send()
            .await
            .map_err(|e| DataError::Invalid(format!("FRED fetch failed for {sid}: {e}")))?;
        if !resp.status().is_success() {
            return Err(DataError::Invalid(format!(
                "FRED HTTP {} for {sid}",
                resp.status()
            )));
        }
        let text = resp
            .text()
            .await
            .map_err(|e| DataError::Invalid(e.to_string()))?;
        let parsed = parse_fred_csv(sid, &text)?;
        tracing::info!("FRED {sid}: parsed {} observations", parsed.len());
        all_rows.extend(parsed);
    }

    write_event_parquet(
        data_root,
        "macro_fred",
        "https://fred.stlouisfed.org/graph/fredgraph.csv",
        true,
        vec![
            "Official Federal Reserve Economic Data (FRED) macro & rates series.".to_string(),
            "Conservative available_at = next calendar day 14:30 UTC to prevent same-day lookahead."
                .to_string(),
        ],
        all_rows,
    )
}

/// Fetch SEC EDGAR Form 4 insider filings for the given equity tickers into `data/events/sec_form4.parquet`.
pub async fn ingest_sec_form4(
    data_root: &Path,
    symbols: &[String],
    user_agent: &str,
) -> Result<usize, DataError> {
    let client = Client::builder()
        .timeout(Duration::from_secs(30))
        .user_agent(user_agent)
        .build()
        .map_err(|e| DataError::Invalid(e.to_string()))?;

    let tickers_val: Value = client
        .get("https://www.sec.gov/files/company_tickers.json")
        .send()
        .await
        .map_err(|e| DataError::Invalid(format!("SEC tickers fetch failed: {e}")))?
        .json()
        .await
        .map_err(|e| DataError::Invalid(e.to_string()))?;

    let mut cik_map = std::collections::HashMap::new();
    if let Some(obj) = tickers_val.as_object() {
        for entry in obj.values() {
            if let (Some(ticker), Some(cik)) = (
                entry.get("ticker").and_then(|v| v.as_str()),
                entry.get("cik_str").and_then(|v| v.as_u64()),
            ) {
                cik_map.insert(ticker.to_uppercase(), format!("{cik:010}"));
            }
        }
    }

    let mut all_rows = Vec::new();
    for sym in symbols {
        let sym_u = sym.trim().to_uppercase();
        let Some(cik) = cik_map.get(&sym_u) else {
            tracing::warn!("SEC EDGAR: no CIK found for {sym_u}");
            continue;
        };
        let url = format!("https://data.sec.gov/submissions/CIK{cik}.json");
        let resp = client
            .get(&url)
            .send()
            .await
            .map_err(|e| DataError::Invalid(format!("SEC submissions fetch failed for {sym_u}: {e}")))?;
        if resp.status().is_success() {
            if let Ok(val) = resp.json::<Value>().await {
                let rows = parse_sec_form4_submissions(&sym_u, &val);
                tracing::info!("SEC Form 4 {sym_u} (CIK {cik}): {} filings", rows.len());
                all_rows.extend(rows);
            }
        }
        // Respect SEC fair-access rate limit (max 10 req/sec).
        tokio::time::sleep(Duration::from_millis(150)).await;
    }

    write_event_parquet(
        data_root,
        "sec_form4",
        "https://data.sec.gov/submissions/",
        true,
        vec![
            "Official SEC EDGAR Form 4 insider filing timestamps (exact acceptanceDateTime)."
                .to_string(),
        ],
        all_rows,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_fred_csv_with_next_day_available_at() {
        let csv = "DATE,DTB3\n2024-01-02,5.24\n2024-01-03,.\n2024-01-04,5.21\n";
        let rows = parse_fred_csv("DTB3", csv).unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].symbol, "DTB3");
        assert!((rows[0].value - 5.24).abs() < 1e-12);
        // 2024-01-02 observation becomes available on 2024-01-03T14:30:00Z
        let expected = Utc
            .with_ymd_and_hms(2024, 1, 3, 14, 30, 0)
            .unwrap()
            .timestamp_nanos_opt()
            .unwrap();
        assert_eq!(rows[0].available_at_ns, expected);
    }

    #[test]
    fn parses_sec_form4_acceptance_timestamp() {
        let sample = json!({
            "filings": {
                "recent": {
                    "form": ["10-K", "4", "4/A"],
                    "acceptanceDateTime": [
                        "2024-02-01T21:00:00.000Z",
                        "2024-03-15T20:15:32.000Z",
                        "2024-03-16T12:00:00.000Z"
                    ],
                    "accessionNumber": ["0001", "0002", "0003"],
                    "filingDate": ["2024-02-01", "2024-03-15", "2024-03-16"]
                }
            }
        });
        let rows = parse_sec_form4_submissions("AAPL", &sample);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].symbol, "AAPL");
        assert_eq!(rows[0].transaction_type, "form_4");
        assert_eq!(rows[1].transaction_type, "form_4/A");
    }

    #[test]
    fn writes_and_reloads_event_parquet_roundtrip() {
        let tmp = tempfile::tempdir().unwrap();
        let csv = "DATE,DTB3\n2024-01-02,5.25\n2024-01-03,5.20\n";
        let rows = parse_fred_csv("DTB3", csv).unwrap();
        let count = write_event_parquet(
            tmp.path(),
            "macro_fred",
            "test",
            true,
            vec!["test".to_string()],
            rows,
        )
        .unwrap();
        assert_eq!(count, 2);
        let reloaded = crate::data::events::load_macro_map(tmp.path(), i64::MAX);
        assert_eq!(reloaded["DTB3"].len(), 2);
    }
}
