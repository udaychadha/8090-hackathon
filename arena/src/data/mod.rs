//! Market data loader (Parquet/Arrow), chronological IS/OOS splits, and dataset catalog.
//!
//! HOLDOUT stays sealed from strategy execution and public previews.

pub mod events;
pub mod feeds;

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs::File;
use std::path::{Path, PathBuf};

use arrow_array::{Array, BooleanArray, Float64Array, TimestampNanosecondArray};
use chrono::{DateTime, NaiveDate, TimeZone, Utc};
use chrono_tz::America::New_York;
use parquet::arrow::arrow_reader::ParquetRecordBatchReaderBuilder;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::config::{DAILY_ETFS, DAILY_LIMITATION, INTRADAY_UNIVERSE};

#[derive(Debug, Error)]
pub enum DataError {
    #[error("Data error: {0}")]
    Invalid(String),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("Parquet error: {0}")]
    Parquet(#[from] parquet::errors::ParquetError),
    #[error("Arrow error: {0}")]
    Arrow(#[from] arrow_schema::ArrowError),
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Frequency {
    #[serde(rename = "1min")]
    Min1,
    #[serde(rename = "1day")]
    Day1,
}

impl Frequency {
    pub fn as_str(&self) -> &'static str {
        match self {
            Frequency::Min1 => "1min",
            Frequency::Day1 => "1day",
        }
    }

    pub fn from_str_checked(s: &str) -> Result<Self, DataError> {
        match s {
            "1min" => Ok(Frequency::Min1),
            "1day" => Ok(Frequency::Day1),
            other => Err(DataError::Invalid(format!("Unsupported frequency: {other:?}"))),
        }
    }

    pub fn limitation(&self) -> Option<&'static str> {
        match self {
            Frequency::Day1 => Some(DAILY_LIMITATION),
            Frequency::Min1 => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Split {
    Is,
    Oos,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SplitRange {
    pub start: String,
    pub end: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TierSplits {
    #[serde(rename = "IS")]
    pub is: SplitRange,
    #[serde(rename = "OOS")]
    pub oos: SplitRange,
    #[serde(rename = "HOLDOUT")]
    pub holdout: SplitRange,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TierManifest {
    pub frequency: String,
    pub symbols: Vec<String>,
    pub start: String,
    pub through: String,
    pub feed: String,
    pub adjustment: String,
    pub splits: TierSplits,
    #[serde(default)]
    pub complete: bool,
}

/// Columnar OHLCV bar frame for one symbol. All timestamps are UTC nanoseconds.
#[derive(Debug, Clone)]
pub struct BarFrame {
    pub timestamps: Vec<i64>,
    pub open: Vec<f64>,
    pub high: Vec<f64>,
    pub low: Vec<f64>,
    pub close: Vec<f64>,
    pub volume: Vec<f64>,
    pub is_filled: Vec<bool>,
}

impl BarFrame {
    pub fn len(&self) -> usize {
        self.timestamps.len()
    }

    pub fn is_empty(&self) -> bool {
        self.timestamps.is_empty()
    }

    pub fn slice_inclusive(&self, start_ns: i64, end_ns: i64) -> Self {
        let mut timestamps = Vec::new();
        let mut open = Vec::new();
        let mut high = Vec::new();
        let mut low = Vec::new();
        let mut close = Vec::new();
        let mut volume = Vec::new();
        let mut is_filled = Vec::new();
        for i in 0..self.timestamps.len() {
            let ts = self.timestamps[i];
            if ts >= start_ns && ts <= end_ns {
                timestamps.push(ts);
                open.push(self.open[i]);
                high.push(self.high[i]);
                low.push(self.low[i]);
                close.push(self.close[i]);
                volume.push(self.volume[i]);
                is_filled.push(self.is_filled[i]);
            }
        }
        Self {
            timestamps,
            open,
            high,
            low,
            close,
            volume,
            is_filled,
        }
    }

    pub fn truncate_to(&self, last_ns: i64) -> Self {
        let end = self.timestamps.partition_point(|&ts| ts <= last_ns);
        Self {
            timestamps: self.timestamps[..end].to_vec(),
            open: self.open[..end].to_vec(),
            high: self.high[..end].to_vec(),
            low: self.low[..end].to_vec(),
            close: self.close[..end].to_vec(),
            volume: self.volume[..end].to_vec(),
            is_filled: self.is_filled[..end].to_vec(),
        }
    }

    pub fn concat(&self, other: &Self) -> Result<Self, DataError> {
        if let (Some(&last_a), Some(&first_b)) = (self.timestamps.last(), other.timestamps.first())
        {
            if last_a >= first_b {
                return Err(DataError::Invalid(
                    "OOS bars must start strictly after IS bars end".to_string(),
                ));
            }
        }
        let cap = self.len() + other.len();
        let mut timestamps = Vec::with_capacity(cap);
        let mut open = Vec::with_capacity(cap);
        let mut high = Vec::with_capacity(cap);
        let mut low = Vec::with_capacity(cap);
        let mut close = Vec::with_capacity(cap);
        let mut volume = Vec::with_capacity(cap);
        let mut is_filled = Vec::with_capacity(cap);

        timestamps.extend_from_slice(&self.timestamps);
        timestamps.extend_from_slice(&other.timestamps);
        open.extend_from_slice(&self.open);
        open.extend_from_slice(&other.open);
        high.extend_from_slice(&self.high);
        high.extend_from_slice(&other.high);
        low.extend_from_slice(&self.low);
        low.extend_from_slice(&other.low);
        close.extend_from_slice(&self.close);
        close.extend_from_slice(&other.close);
        volume.extend_from_slice(&self.volume);
        volume.extend_from_slice(&other.volume);
        is_filled.extend_from_slice(&self.is_filled);
        is_filled.extend_from_slice(&other.is_filled);

        Ok(Self {
            timestamps,
            open,
            high,
            low,
            close,
            volume,
            is_filled,
        })
    }

    /// Reindex onto the shared sorted union clock, inserting NaN for missing timestamps.
    pub fn reindex_close(&self, union_ts: &[i64]) -> Vec<f64> {
        let mut out = vec![f64::NAN; union_ts.len()];
        let mut i = 0usize;
        let mut j = 0usize;
        while i < union_ts.len() && j < self.timestamps.len() {
            if union_ts[i] == self.timestamps[j] {
                out[i] = self.close[j];
                i += 1;
                j += 1;
            } else if union_ts[i] < self.timestamps[j] {
                i += 1;
            } else {
                j += 1;
            }
        }
        out
    }

    pub fn reindex_ohlcv(&self, union_ts: &[i64]) -> AlignedOhlcv {
        let n = union_ts.len();
        let mut open = vec![f64::NAN; n];
        let mut high = vec![f64::NAN; n];
        let mut low = vec![f64::NAN; n];
        let mut close = vec![f64::NAN; n];
        let mut volume = vec![f64::NAN; n];
        let mut i = 0usize;
        let mut j = 0usize;
        while i < n && j < self.timestamps.len() {
            if union_ts[i] == self.timestamps[j] {
                open[i] = self.open[j];
                high[i] = self.high[j];
                low[i] = self.low[j];
                close[i] = self.close[j];
                volume[i] = self.volume[j];
                i += 1;
                j += 1;
            } else if union_ts[i] < self.timestamps[j] {
                i += 1;
            } else {
                j += 1;
            }
        }
        AlignedOhlcv {
            open,
            high,
            low,
            close,
            volume,
        }
    }
}

#[derive(Debug, Clone)]
pub struct AlignedOhlcv {
    pub open: Vec<f64>,
    pub high: Vec<f64>,
    pub low: Vec<f64>,
    pub close: Vec<f64>,
    pub volume: Vec<f64>,
}

/// Ordered collection of bars by symbol, preserving deterministic universe order.
#[derive(Debug, Clone)]
pub struct BarsMap {
    pub symbols: Vec<String>,
    pub frames: HashMap<String, BarFrame>,
    pub allow_empty_symbols: bool,
}

impl BarsMap {
    pub fn new(
        symbols: Vec<String>,
        frames: HashMap<String, BarFrame>,
        allow_empty_symbols: bool,
    ) -> Self {
        Self {
            symbols,
            frames,
            allow_empty_symbols,
        }
    }

    /// Sorted unique union of all bar timestamps across all symbols.
    pub fn union_index(&self) -> Result<Vec<i64>, DataError> {
        if self.symbols.is_empty() {
            return Err(DataError::Invalid("Bars map has no symbols".to_string()));
        }
        let mut set = BTreeSet::new();
        for sym in &self.symbols {
            let frame = self
                .frames
                .get(sym)
                .ok_or_else(|| DataError::Invalid(format!("Missing bar frame for {sym}")))?;
            if frame.is_empty() && !self.allow_empty_symbols {
                return Err(DataError::Invalid(format!(
                    "Empty bar frame for symbol {sym}"
                )));
            }
            for &ts in &frame.timestamps {
                set.insert(ts);
            }
        }
        if set.is_empty() {
            return Err(DataError::Invalid("Union timestamp index is empty".to_string()));
        }
        Ok(set.into_iter().collect())
    }

    pub fn validate(&self) -> Result<Vec<i64>, DataError> {
        for sym in &self.symbols {
            let frame = self
                .frames
                .get(sym)
                .ok_or_else(|| DataError::Invalid(format!("Missing symbol {sym}")))?;
            if frame.is_empty() && !self.allow_empty_symbols {
                return Err(DataError::Invalid(format!("Empty bars for {sym}")));
            }
            for i in 0..frame.len() {
                if i > 0 && frame.timestamps[i] <= frame.timestamps[i - 1] {
                    return Err(DataError::Invalid(format!(
                        "{sym}: timestamps must be strictly increasing"
                    )));
                }
                let (o, h, l, c, v) = (
                    frame.open[i],
                    frame.high[i],
                    frame.low[i],
                    frame.close[i],
                    frame.volume[i],
                );
                if !(o.is_finite() && h.is_finite() && l.is_finite() && c.is_finite() && v.is_finite())
                {
                    return Err(DataError::Invalid(format!("{sym}: non-finite OHLCV value")));
                }
                if o <= 0.0 || h <= 0.0 || l <= 0.0 || c <= 0.0 || v < 0.0 {
                    return Err(DataError::Invalid(format!("{sym}: invalid price/volume sign")));
                }
                if h < o.max(c).max(l) || l > o.min(c).min(h) {
                    return Err(DataError::Invalid(format!("{sym}: inconsistent OHLC bounds")));
                }
            }
        }
        self.union_index()
    }

    pub fn truncate(&self, last_ns: i64) -> Result<Self, DataError> {
        let mut frames = HashMap::with_capacity(self.symbols.len());
        let mut empty_syms = Vec::new();
        for sym in &self.symbols {
            let cut = self.frames[sym].truncate_to(last_ns);
            if cut.is_empty() {
                empty_syms.push(sym.clone());
            }
            frames.insert(sym.clone(), cut);
        }
        if !empty_syms.is_empty() && !self.allow_empty_symbols {
            return Err(DataError::Invalid(format!(
                "No bars before lookahead cut for {empty_syms:?}"
            )));
        }
        if empty_syms.len() == self.symbols.len() {
            return Err(DataError::Invalid(
                "No observed bars before lookahead cut".to_string(),
            ));
        }
        Ok(Self {
            symbols: self.symbols.clone(),
            frames,
            allow_empty_symbols: self.allow_empty_symbols,
        })
    }

    pub fn concat(&self, other: &Self) -> Result<Self, DataError> {
        if self.symbols != other.symbols {
            return Err(DataError::Invalid("Symbol universes do not match".to_string()));
        }
        let mut frames = HashMap::with_capacity(self.symbols.len());
        for sym in &self.symbols {
            frames.insert(sym.clone(), self.frames[sym].concat(&other.frames[sym])?);
        }
        Ok(Self {
            symbols: self.symbols.clone(),
            frames,
            allow_empty_symbols: self.allow_empty_symbols || other.allow_empty_symbols,
        })
    }
}

pub fn validate_symbol(symbol: &str) -> Result<String, DataError> {
    let bytes = symbol.as_bytes();
    if bytes.is_empty() || bytes.len() > 15 || !bytes[0].is_ascii_uppercase() {
        return Err(DataError::Invalid(format!("Invalid equity symbol: {symbol:?}")));
    }
    if !bytes
        .iter()
        .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || *b == b'.')
    {
        return Err(DataError::Invalid(format!("Invalid equity symbol: {symbol:?}")));
    }
    Ok(symbol.to_string())
}

pub fn parse_rfc3339_ns(s: &str) -> Result<i64, DataError> {
    let dt = DateTime::parse_from_rfc3339(s)
        .map_err(|e| DataError::Invalid(format!("Invalid timestamp {s:?}: {e}")))?;
    dt.timestamp_nanos_opt()
        .ok_or_else(|| DataError::Invalid(format!("Timestamp out of ns range: {s:?}")))
}

pub fn ns_to_rfc3339(ns: i64) -> String {
    let secs = ns.div_euclid(1_000_000_000);
    let nsecs = ns.rem_euclid(1_000_000_000) as u32;
    let dt = Utc
        .timestamp_opt(secs, nsecs)
        .single()
        .unwrap_or_else(|| Utc.timestamp_opt(0, 0).unwrap());
    dt.to_rfc3339()
}

pub fn ns_to_ny_date(ns: i64) -> NaiveDate {
    let secs = ns.div_euclid(1_000_000_000);
    let nsecs = ns.rem_euclid(1_000_000_000) as u32;
    let dt = Utc
        .timestamp_opt(secs, nsecs)
        .single()
        .unwrap_or_else(|| Utc.timestamp_opt(0, 0).unwrap());
    dt.with_timezone(&New_York).date_naive()
}

pub fn read_tier_manifest(data_root: &Path, frequency: Frequency) -> Result<TierManifest, DataError> {
    let path = data_root.join(frequency.as_str()).join("manifest.json");
    let text = std::fs::read_to_string(&path)
        .map_err(|e| DataError::Invalid(format!("Missing tier manifest {}: {e}", path.display())))?;
    let manifest: TierManifest = serde_json::from_str(&text)?;
    if manifest.frequency != frequency.as_str() {
        return Err(DataError::Invalid(format!(
            "Manifest frequency mismatch: expected {}, got {}",
            frequency.as_str(),
            manifest.frequency
        )));
    }
    Ok(manifest)
}

pub fn read_parquet_bars(path: &Path) -> Result<BarFrame, DataError> {
    let file = File::open(path)?;
    let builder = ParquetRecordBatchReaderBuilder::try_new(file)?;
    let reader = builder.build()?;

    let mut timestamps = Vec::new();
    let mut open = Vec::new();
    let mut high = Vec::new();
    let mut low = Vec::new();
    let mut close = Vec::new();
    let mut volume = Vec::new();
    let mut is_filled = Vec::new();

    for batch_res in reader {
        let batch = batch_res?;
        let schema = batch.schema();
        let ts_idx = schema
            .index_of("timestamp")
            .map_err(|_| DataError::Invalid("Missing timestamp column".to_string()))?;
        let o_idx = schema
            .index_of("open")
            .map_err(|_| DataError::Invalid("Missing open column".to_string()))?;
        let h_idx = schema
            .index_of("high")
            .map_err(|_| DataError::Invalid("Missing high column".to_string()))?;
        let l_idx = schema
            .index_of("low")
            .map_err(|_| DataError::Invalid("Missing low column".to_string()))?;
        let c_idx = schema
            .index_of("close")
            .map_err(|_| DataError::Invalid("Missing close column".to_string()))?;
        let v_idx = schema
            .index_of("volume")
            .map_err(|_| DataError::Invalid("Missing volume column".to_string()))?;
        let f_idx = schema.index_of("is_filled").ok();

        let ts_col = batch
            .column(ts_idx)
            .as_any()
            .downcast_ref::<TimestampNanosecondArray>()
            .ok_or_else(|| {
                DataError::Invalid("timestamp column must be Timestamp(Nanosecond)".to_string())
            })?;
        let o_col = batch
            .column(o_idx)
            .as_any()
            .downcast_ref::<Float64Array>()
            .ok_or_else(|| DataError::Invalid("open must be Float64".to_string()))?;
        let h_col = batch
            .column(h_idx)
            .as_any()
            .downcast_ref::<Float64Array>()
            .ok_or_else(|| DataError::Invalid("high must be Float64".to_string()))?;
        let l_col = batch
            .column(l_idx)
            .as_any()
            .downcast_ref::<Float64Array>()
            .ok_or_else(|| DataError::Invalid("low must be Float64".to_string()))?;
        let c_col = batch
            .column(c_idx)
            .as_any()
            .downcast_ref::<Float64Array>()
            .ok_or_else(|| DataError::Invalid("close must be Float64".to_string()))?;
        let v_col = batch
            .column(v_idx)
            .as_any()
            .downcast_ref::<Float64Array>()
            .ok_or_else(|| DataError::Invalid("volume must be Float64".to_string()))?;
        let f_col = f_idx.and_then(|idx| {
            batch
                .column(idx)
                .as_any()
                .downcast_ref::<BooleanArray>()
        });

        for row in 0..batch.num_rows() {
            if ts_col.is_null(row)
                || o_col.is_null(row)
                || h_col.is_null(row)
                || l_col.is_null(row)
                || c_col.is_null(row)
                || v_col.is_null(row)
            {
                return Err(DataError::Invalid("Null value in OHLCV parquet".to_string()));
            }
            timestamps.push(ts_col.value(row));
            open.push(o_col.value(row));
            high.push(h_col.value(row));
            low.push(l_col.value(row));
            close.push(c_col.value(row));
            volume.push(v_col.value(row));
            is_filled.push(f_col.map(|a| !a.is_null(row) && a.value(row)).unwrap_or(false));
        }
    }

    Ok(BarFrame {
        timestamps,
        open,
        high,
        low,
        close,
        volume,
        is_filled,
    })
}

/// Load IS or OOS bars for the given universe. HOLDOUT is intentionally inaccessible here.
pub fn load_bars(
    data_root: &Path,
    frequency: Frequency,
    symbols: &[String],
    split: Split,
    allow_empty_symbols: bool,
) -> Result<BarsMap, DataError> {
    if symbols.is_empty() {
        return Err(DataError::Invalid("Universe cannot be empty".to_string()));
    }
    let manifest = read_tier_manifest(data_root, frequency)?;
    let range = match split {
        Split::Is => &manifest.splits.is,
        Split::Oos => &manifest.splits.oos,
    };
    let start_ns = parse_rfc3339_ns(&range.start)?;
    let end_ns = parse_rfc3339_ns(&range.end)?;

    let mut clean_symbols = Vec::with_capacity(symbols.len());
    let mut frames = HashMap::with_capacity(symbols.len());

    for raw_sym in symbols {
        let sym = validate_symbol(raw_sym)?;
        let path: PathBuf = data_root.join(frequency.as_str()).join(format!("{sym}.parquet"));
        if !path.exists() {
            return Err(DataError::Invalid(format!(
                "Missing local price bars for {sym} ({})",
                frequency.as_str()
            )));
        }
        let full = read_parquet_bars(&path)?;
        let sliced = full.slice_inclusive(start_ns, end_ns);
        if sliced.is_empty() && !allow_empty_symbols {
            return Err(DataError::Invalid(format!(
                "No bars for {sym} in {:?} split",
                split
            )));
        }
        clean_symbols.push(sym.clone());
        frames.insert(sym, sliced);
    }

    let bars = BarsMap::new(clean_symbols, frames, allow_empty_symbols);
    bars.validate()?;
    Ok(bars)
}

/// List available symbols on disk for a frequency tier (reading manifest or fallback defaults).
pub fn available_symbols(data_root: &Path, frequency: Frequency) -> Vec<String> {
    if let Ok(manifest) = read_tier_manifest(data_root, frequency) {
        return manifest.symbols;
    }
    match frequency {
        Frequency::Min1 => INTRADAY_UNIVERSE.iter().map(|s| s.to_string()).collect(),
        Frequency::Day1 => DAILY_ETFS.iter().map(|s| s.to_string()).collect(),
    }
}

/// Summarize local datasets for agent prompts (IS coverage only — never exposes HOLDOUT).
pub fn available_data_summary(data_root: &Path) -> BTreeMap<String, serde_json::Value> {
    let mut out = BTreeMap::new();
    for freq in [Frequency::Day1, Frequency::Min1] {
        if let Ok(m) = read_tier_manifest(data_root, freq) {
            out.insert(
                freq.as_str().to_string(),
                serde_json::json!({
                    "symbol_count": m.symbols.len(),
                    "sample_symbols": m.symbols.iter().take(20).cloned().collect::<Vec<_>>(),
                    "etfs": if freq == Frequency::Day1 {
                        DAILY_ETFS.iter().map(|s| s.to_string()).collect::<Vec<_>>()
                    } else {
                        INTRADAY_UNIVERSE.iter().take(14).map(|s| s.to_string()).collect::<Vec<_>>()
                    },
                    "is_range": { "start": m.splits.is.start, "end": m.splits.is.end },
                }),
            );
        }
    }
    out
}
