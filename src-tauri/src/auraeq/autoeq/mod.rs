//! Strict ParametricEQ.txt parser and built-in JBL Tune 520BT Harman Target profile.

use crate::auraeq::eq::{FilterType, ParametricFilter};
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Maximum accepted AutoEQ ParametricEQ.txt payload size in bytes (64 KiB).
pub const MAX_AUTOEQ_BYTES: usize = 65_536;

/// Maximum number of parametric filter lines permitted in a single AutoEQ profile.
pub const MAX_AUTOEQ_FILTERS: usize = 32;

const MIN_FREQ_HZ: f64 = 10.0;
const MAX_FREQ_HZ: f64 = 24_000.0;
const MAX_ABS_GAIN_DB: f64 = 24.0;
const MIN_Q: f64 = 0.05;
const MAX_Q: f64 = 20.0;

#[derive(Error, Debug, PartialEq)]
pub enum AutoEqError {
    #[error("AutoEQ file exceeds maximum allowed size of {MAX_AUTOEQ_BYTES} bytes")]
    TooLarge,
    #[error("forbidden Equalizer APO directive or path sequence: {0}")]
    ForbiddenDirective(String),
    #[error("invalid AutoEQ line {0}: {1}")]
    InvalidLine(usize, String),
    #[error("AutoEQ profile exceeds maximum of {MAX_AUTOEQ_FILTERS} filters")]
    TooManyFilters,
    #[error("invalid AutoEQ parameter value: {0}")]
    InvalidValue(String),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct HeadphoneProfile {
    pub id: String,
    pub name: String,
    pub source: String,
    pub target: String,
    pub filters: Vec<ParametricFilter>,
}

fn parse_finite_f64(raw: &str, label: &str) -> Result<f64, AutoEqError> {
    let val: f64 = raw
        .parse()
        .map_err(|_| AutoEqError::InvalidValue(format!("{label}: `{raw}` is not a number")))?;
    if !val.is_finite() {
        return Err(AutoEqError::InvalidValue(format!(
            "{label}: non-finite value `{raw}` is not allowed"
        )));
    }
    Ok(val)
}

fn parse_preamp_line(line_no: usize, full_line: &str, rest: &str) -> Result<(), AutoEqError> {
    let tokens: Vec<&str> = rest.split_whitespace().collect();
    if tokens.len() != 2 || tokens[1] != "dB" {
        return Err(AutoEqError::InvalidLine(line_no, full_line.to_string()));
    }
    let _preamp_db = parse_finite_f64(tokens[0], "Preamp")?;
    Ok(())
}

fn parse_filter_line(
    line_no: usize,
    full_line: &str,
    head: &str,
    rest: &str,
) -> Result<ParametricFilter, AutoEqError> {
    let index_part = head["Filter ".len()..].trim();
    let filter_num: usize = index_part
        .parse()
        .map_err(|_| AutoEqError::InvalidLine(line_no, full_line.to_string()))?;
    if filter_num == 0 {
        return Err(AutoEqError::InvalidLine(line_no, full_line.to_string()));
    }

    let tokens: Vec<&str> = rest.split_whitespace().collect();
    if tokens.len() != 10 {
        return Err(AutoEqError::InvalidLine(line_no, full_line.to_string()));
    }

    let enabled = match tokens[0] {
        "ON" => true,
        "OFF" => false,
        _ => return Err(AutoEqError::InvalidLine(line_no, full_line.to_string())),
    };

    let filter_type = match tokens[1] {
        "PK" => FilterType::Peak,
        "LS" => FilterType::LowShelf,
        "HS" => FilterType::HighShelf,
        _ => return Err(AutoEqError::InvalidLine(line_no, full_line.to_string())),
    };

    if tokens[2] != "Fc" || tokens[4] != "Hz" || tokens[5] != "Gain" || tokens[7] != "dB" || tokens[8] != "Q"
    {
        return Err(AutoEqError::InvalidLine(line_no, full_line.to_string()));
    }

    let freq_hz = parse_finite_f64(tokens[3], "Fc")?;
    if !(MIN_FREQ_HZ..=MAX_FREQ_HZ).contains(&freq_hz) {
        return Err(AutoEqError::InvalidValue(format!(
            "Fc {freq_hz} Hz outside allowed range {MIN_FREQ_HZ}..={MAX_FREQ_HZ} Hz"
        )));
    }

    let gain_db = parse_finite_f64(tokens[6], "Gain")?;
    if gain_db.abs() > MAX_ABS_GAIN_DB {
        return Err(AutoEqError::InvalidValue(format!(
            "Gain {gain_db} dB exceeds +/-{MAX_ABS_GAIN_DB} dB limit"
        )));
    }

    let q = parse_finite_f64(tokens[9], "Q")?;
    if !(MIN_Q..=MAX_Q).contains(&q) {
        return Err(AutoEqError::InvalidValue(format!(
            "Q {q} outside allowed range {MIN_Q}..={MAX_Q}"
        )));
    }

    Ok(ParametricFilter {
        enabled,
        filter_type,
        freq_hz,
        gain_db,
        q,
    })
}

/// Strictly parses an AutoEQ `ParametricEQ.txt` payload using an allowlist of comments,
/// blank lines, `Preamp:`, and parametric `Filter N:` lines.
pub fn parse_autoeq_parametric(
    id: &str,
    name: &str,
    raw: &str,
) -> Result<HeadphoneProfile, AutoEqError> {
    if raw.len() > MAX_AUTOEQ_BYTES {
        return Err(AutoEqError::TooLarge);
    }

    if raw.contains("..") {
        return Err(AutoEqError::ForbiddenDirective(
            "path traversal sequence '..'".to_string(),
        ));
    }

    let mut filters = Vec::new();

    for (idx, raw_line) in raw.lines().enumerate() {
        let line_no = idx + 1;
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }

        let Some((head_raw, rest)) = line.split_once(':') else {
            return Err(AutoEqError::InvalidLine(line_no, line.to_string()));
        };
        let head = head_raw.trim();

        if head == "Preamp" {
            parse_preamp_line(line_no, line, rest)?;
        } else if head.starts_with("Filter ") {
            let filter = parse_filter_line(line_no, line, head, rest)?;
            if filters.len() >= MAX_AUTOEQ_FILTERS {
                return Err(AutoEqError::TooManyFilters);
            }
            filters.push(filter);
        } else {
            return Err(AutoEqError::ForbiddenDirective(head.to_string()));
        }
    }

    Ok(HeadphoneProfile {
        id: id.to_string(),
        name: name.to_string(),
        source: "AutoEQ ParametricEQ".to_string(),
        target: "Custom Target".to_string(),
        filters,
    })
}

/// Returns the built-in Harman Target compensation profile for JBL Tune 520BT.
pub fn default_jbl_520bt_profile() -> HeadphoneProfile {
    HeadphoneProfile {
        id: "jbl-tune-520bt".to_string(),
        name: "JBL Tune 520BT (Harman)".to_string(),
        source: "RTINGS / AuraEQ Calibrated".to_string(),
        target: "Harman Over-Ear / On-Ear".to_string(),
        filters: vec![
            ParametricFilter {
                enabled: true,
                filter_type: FilterType::LowShelf,
                freq_hz: 85.0,
                gain_db: 2.2,
                q: 0.71,
            },
            ParametricFilter {
                enabled: true,
                filter_type: FilterType::Peak,
                freq_hz: 240.0,
                gain_db: -1.2,
                q: 1.2,
            },
            ParametricFilter {
                enabled: true,
                filter_type: FilterType::Peak,
                freq_hz: 1800.0,
                gain_db: 1.0,
                q: 1.6,
            },
            ParametricFilter {
                enabled: true,
                filter_type: FilterType::Peak,
                freq_hz: 3600.0,
                gain_db: -0.8,
                q: 2.4,
            },
            ParametricFilter {
                enabled: true,
                filter_type: FilterType::Peak,
                freq_hz: 6200.0,
                gain_db: 1.4,
                q: 2.0,
            },
            ParametricFilter {
                enabled: true,
                filter_type: FilterType::HighShelf,
                freq_hz: 10500.0,
                gain_db: 2.0,
                q: 0.71,
            },
        ],
    }
}

/// Returns the built-in balanced nearfield compensation profile for laptop/desktop speakers.
pub fn default_speaker_profile() -> HeadphoneProfile {
    HeadphoneProfile {
        id: "laptop-speakers".to_string(),
        name: "Hoparlör (Laptop / Masaüstü)".to_string(),
        source: "AuraEQ Speaker Calibrated".to_string(),
        target: "Nearfield Balanced".to_string(),
        filters: vec![
            ParametricFilter {
                enabled: true,
                filter_type: FilterType::LowShelf,
                freq_hz: 75.0,
                gain_db: -3.0,
                q: 0.71,
            },
            ParametricFilter {
                enabled: true,
                filter_type: FilterType::Peak,
                freq_hz: 140.0,
                gain_db: 1.8,
                q: 1.1,
            },
            ParametricFilter {
                enabled: true,
                filter_type: FilterType::Peak,
                freq_hz: 360.0,
                gain_db: -1.5,
                q: 1.4,
            },
            ParametricFilter {
                enabled: true,
                filter_type: FilterType::Peak,
                freq_hz: 2800.0,
                gain_db: 1.4,
                q: 1.5,
            },
            ParametricFilter {
                enabled: true,
                filter_type: FilterType::HighShelf,
                freq_hz: 10000.0,
                gain_db: 1.2,
                q: 0.71,
            },
        ],
    }
}

/// Returns all built-in offline headphone and speaker profiles shipped with AuraEQ.
pub fn builtin_profiles() -> Vec<HeadphoneProfile> {
    vec![
        default_jbl_520bt_profile(),
        default_speaker_profile(),
        HeadphoneProfile {
            id: "flat".to_string(),
            name: "Flat Reference".to_string(),
            source: "AuraEQ Built-in".to_string(),
            target: "Flat (0 dB)".to_string(),
            filters: Vec::new(),
        },
    ]
}

#[cfg(test)]
mod tests;
