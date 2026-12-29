//! Availability-gated event and macro datasets.
//!
//! Every non-price row carries an `available_at` UTC timestamp; strategies ONLY ever
//! observe rows with `available_at <= decision_time(bar)`. Both normal execution and
//! Eval 1 lookahead cuts enforce this gate.

use std::collections::BTreeMap;
use std::fs::File;
use std::path::Path;

use arrow_array::{Array, Float64Array, StringArray, TimestampNanosecondArray};
use chrono::{NaiveTime, TimeZone, Utc};
use chrono_tz::America::New_York;
use parquet::arrow::arrow_reader::ParquetRecordBatchReaderBuilder;
use serde::{Deserialize, Serialize};

use crate::data::{DataError, Frequency};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EventRow {
    pub available_at_ns: i64,
    pub symbol: String,
    pub transaction_type: String,
    pub value: f64,
    pub member_name: String,
    pub chamber: String,
}

#[derive(Debug, Clone)]
pub struct EventDataset {
    pub name: String,
    pub rows: Vec<EventRow>,
}

impl EventDataset {
    pub fn truncate_as_of(&self, as_of_ns: i64) -> Self {
        Self {
            name: self.name.clone(),
            rows: self
                .rows
                .iter()
                .filter(|r| r.available_at_ns <= as_of_ns)
                .cloned()
                .collect(),
        }
    }
}

/// Decision timestamp for each bar (per AGENTS.md / docs/DATA.md):
/// - `1day`: completed session close (16:00 America/New_York)
/// - `1min`: bar end (`ts + 60 seconds`)
pub fn decision_times(timestamps: &[i64], frequency: Frequency) -> Vec<i64> {
    match frequency {
        Frequency::Min1 => timestamps
            .iter()
            .map(|&ts| ts.saturating_add(60_000_000_000))
            .collect(),
        Frequency::Day1 => timestamps
            .iter()
            .map(|&ts| {
                let secs = ts.div_euclid(1_000_000_000);
                let nsecs = ts.rem_euclid(1_000_000_000) as u32;
                let dt = Utc
                    .timestamp_opt(secs, nsecs)
                    .single()
                    .unwrap_or_else(|| Utc.timestamp_opt(0, 0).unwrap())
                    .with_timezone(&New_York);
                let close_naive = dt
                    .date_naive()
                    .and_time(NaiveTime::from_hms_opt(16, 0, 0).unwrap());
                New_York
                    .from_local_datetime(&close_naive)
                    .earliest()
                    .and_then(|d| d.with_timezone(&Utc).timestamp_nanos_opt())
                    .unwrap_or(ts)
            })
            .collect(),
    }
}

/// Strictly causal alignment of point-in-time macro observations (`(available_at_ns, value)`)
/// onto bar decision timestamps. Bar `t` only sees observations with `available_at <= decision[t]`.
pub fn align_macro_to_clock(obs: &[(i64, f64)], decision_ts: &[i64]) -> Vec<f64> {
    let mut out = vec![f64::NAN; decision_ts.len()];
    let mut idx = 0usize;
    let mut latest = f64::NAN;
    for (t, &dt) in decision_ts.iter().enumerate() {
        while idx < obs.len() && obs[idx].0 <= dt {
            if obs[idx].1.is_finite() {
                latest = obs[idx].1;
            }
            idx += 1;
        }
        out[t] = latest;
    }
    out
}

/// Count events for `symbol` matching `tx_filter` (case-insensitive substring, or empty for all)
/// whose `available_at` falls in `(decision_ts[t - lookback], decision_ts[t]]`.
/// Strictly causal: never observes any row with `available_at > decision_ts[t]`.
pub fn rolling_event_count(
    dataset: &EventDataset,
    symbol: &str,
    tx_filter: &str,
    lookback_bars: usize,
    decision_ts: &[i64],
) -> Vec<f64> {
    let filter_lc = tx_filter.trim().to_lowercase();
    let sym_uc = symbol.trim().to_uppercase();
    let times: Vec<i64> = dataset
        .rows
        .iter()
        .filter(|r| {
            r.symbol.eq_ignore_ascii_case(&sym_uc)
                && (filter_lc.is_empty() || r.transaction_type.to_lowercase().contains(&filter_lc))
        })
        .map(|r| r.available_at_ns)
        .collect();

    let n = decision_ts.len();
    let mut out = vec![0.0_f64; n];
    if times.is_empty() || lookback_bars == 0 {
        return out;
    }
    let mut left = 0usize;
    let mut right = 0usize;
    for t in 0..n {
        let end_ts = decision_ts[t];
        let start_ts = if t >= lookback_bars {
            decision_ts[t - lookback_bars]
        } else {
            i64::MIN
        };
        while right < times.len() && times[right] <= end_ts {
            right += 1;
        }
        while left < right && times[left] <= start_ts {
            left += 1;
        }
        out[t] = (right - left) as f64;
    }
    out
}

/// Causal buy/sell imbalance in `[-1, 1]`: `(buys - sells) / (buys + sells)`, or `0.0` when empty.
pub fn rolling_event_imbalance(
    dataset: &EventDataset,
    symbol: &str,
    lookback_bars: usize,
    decision_ts: &[i64],
) -> Vec<f64> {
    let buys = rolling_event_count(dataset, symbol, "purchase", lookback_bars, decision_ts);
    let sells = rolling_event_count(dataset, symbol, "sale", lookback_bars, decision_ts);
    buys.into_iter()
        .zip(sells)
        .map(|(b, s)| {
            let total = b + s;
            if total > 0.0 {
                (b - s) / total
            } else {
                0.0
            }
        })
        .collect()
}

pub fn load_event_dataset(
    data_root: &Path,
    name: &str,
    as_of_ns: i64,
) -> Result<EventDataset, DataError> {
    if !name
        .chars()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
    {
        return Err(DataError::Invalid(format!(
            "Invalid event dataset name: {name:?}"
        )));
    }
    let path = data_root.join("events").join(format!("{name}.parquet"));
    if !path.exists() {
        return Err(DataError::Invalid(format!(
            "Event dataset not found: {}",
            path.display()
        )));
    }
    let file = File::open(&path)?;
    let reader = ParquetRecordBatchReaderBuilder::try_new(file)?.build()?;
    let mut rows = Vec::new();
    for batch_res in reader {
        let batch = batch_res?;
        let schema = batch.schema();
        let avail_idx = schema
            .index_of("available_at")
            .map_err(|_| DataError::Invalid("Event dataset missing available_at".to_string()))?;
        let avail_col = batch
            .column(avail_idx)
            .as_any()
            .downcast_ref::<TimestampNanosecondArray>()
            .ok_or_else(|| {
                DataError::Invalid("available_at must be Timestamp(Nanosecond)".to_string())
            })?;
        let sym_col = schema
            .index_of("symbol")
            .or_else(|_| schema.index_of("series_id"))
            .ok()
            .and_then(|i| batch.column(i).as_any().downcast_ref::<StringArray>());
        let tx_col = schema
            .index_of("transaction_type")
            .ok()
            .and_then(|i| batch.column(i).as_any().downcast_ref::<StringArray>());
        let val_col = schema
            .index_of("value")
            .ok()
            .and_then(|i| batch.column(i).as_any().downcast_ref::<Float64Array>());
        let member_col = schema
            .index_of("member_name")
            .ok()
            .and_then(|i| batch.column(i).as_any().downcast_ref::<StringArray>());
        let chamber_col = schema
            .index_of("chamber")
            .ok()
            .and_then(|i| batch.column(i).as_any().downcast_ref::<StringArray>());

        for i in 0..batch.num_rows() {
            if avail_col.is_null(i) {
                return Err(DataError::Invalid(
                    "Null available_at in event dataset".to_string(),
                ));
            }
            let ts = avail_col.value(i);
            if ts > as_of_ns {
                continue;
            }
            rows.push(EventRow {
                available_at_ns: ts,
                symbol: sym_col
                    .and_then(|c| (!c.is_null(i)).then(|| c.value(i).to_string()))
                    .unwrap_or_default(),
                transaction_type: tx_col
                    .and_then(|c| (!c.is_null(i)).then(|| c.value(i).to_string()))
                    .unwrap_or_default(),
                value: val_col
                    .and_then(|c| (!c.is_null(i)).then(|| c.value(i)))
                    .unwrap_or(1.0),
                member_name: member_col
                    .and_then(|c| (!c.is_null(i)).then(|| c.value(i).to_string()))
                    .unwrap_or_default(),
                chamber: chamber_col
                    .and_then(|c| (!c.is_null(i)).then(|| c.value(i).to_string()))
                    .unwrap_or_default(),
            });
        }
    }
    rows.sort_by_key(|r| r.available_at_ns);
    Ok(EventDataset {
        name: name.to_string(),
        rows,
    })
}

/// Load FRED macro series from `data/events/macro_fred.parquet` if present, grouped by `series_id`.
pub fn load_macro_map(
    data_root: &Path,
    as_of_ns: i64,
) -> BTreeMap<String, Vec<(i64, f64)>> {
    let mut map: BTreeMap<String, Vec<(i64, f64)>> = BTreeMap::new();
    let Ok(ds) = load_event_dataset(data_root, "macro_fred", as_of_ns) else {
        return map;
    };
    for row in ds.rows {
        if !row.symbol.is_empty() && row.value.is_finite() {
            map.entry(row.symbol)
                .or_default()
                .push((row.available_at_ns, row.value));
        }
    }
    for list in map.values_mut() {
        list.sort_by_key(|&(ts, _)| ts);
    }
    map
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn macro_alignment_is_strictly_causal() {
        // Observations available at t=100 and t=300
        let obs = vec![(100, 4.5), (300, 5.0)];
        let decisions = vec![50, 100, 200, 299, 300, 400];
        let aligned = align_macro_to_clock(&obs, &decisions);
        assert!(aligned[0].is_nan());
        assert_eq!(aligned[1], 4.5);
        assert_eq!(aligned[2], 4.5);
        assert_eq!(aligned[3], 4.5); // Cannot see t=300 at t=299!
        assert_eq!(aligned[4], 5.0);
        assert_eq!(aligned[5], 5.0);
    }

    #[test]
    fn rolling_event_count_blocks_future_disclosures() {
        let ds = EventDataset {
            name: "test".to_string(),
            rows: vec![
                EventRow {
                    available_at_ns: 100,
                    symbol: "AAPL".to_string(),
                    transaction_type: "purchase".to_string(),
                    value: 1.0,
                    member_name: "A".to_string(),
                    chamber: "house".to_string(),
                },
                EventRow {
                    available_at_ns: 350,
                    symbol: "AAPL".to_string(),
                    transaction_type: "purchase".to_string(),
                    value: 1.0,
                    member_name: "B".to_string(),
                    chamber: "senate".to_string(),
                },
            ],
        };
        let decisions = vec![50, 100, 200, 300, 400];
        let counts = rolling_event_count(&ds, "AAPL", "purchase", 2, &decisions);
        // At t=0 (50): 0; t=1 (100): 1; t=2 (200): 1; t=3 (300, window (100,300]): 0; t=4 (400, window (200,400]): 1
        assert_eq!(counts, vec![0.0, 1.0, 1.0, 0.0, 1.0]);
    }
}
