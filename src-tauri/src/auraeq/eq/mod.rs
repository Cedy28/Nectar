//! Equalizer filter types, biquad response evaluation, combiner, preamp, and APO serializer.

use serde::{Deserialize, Serialize};
use std::f64::consts::PI;

/// Standard 10-band ISO center frequencies (Hz).
pub const ISO_BANDS_HZ: [f64; 10] = [
    31.25, 62.5, 125.0, 250.0, 500.0, 1000.0, 2000.0, 4000.0, 8000.0, 16000.0,
];

/// Maximum adaptive EQ boost/cut magnitude per band (dB).
pub const ADAPTIVE_CLAMP_DB: f64 = 3.5;

const DEFAULT_SAMPLE_RATE_HZ: f64 = 48_000.0;
const DEFAULT_ISO_Q: f64 = 1.41;
const MIN_EFFECTIVE_GAIN_DB: f64 = 0.01;
const PREAMP_HEADROOM_DB: f64 = 0.5;
const RESPONSE_GRID_POINTS: usize = 256;
const RESPONSE_MIN_HZ: f64 = 20.0;
const RESPONSE_MAX_HZ: f64 = 20_000.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EqMode {
    Smart,
    Manual,
    Bypass,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FilterType {
    Peak,
    LowShelf,
    HighShelf,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ParametricFilter {
    pub enabled: bool,
    pub filter_type: FilterType,
    pub freq_hz: f64,
    pub gain_db: f64,
    pub q: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EqConfig {
    pub preamp_db: f64,
    pub filters: Vec<ParametricFilter>,
}

#[derive(Clone, Copy)]
struct BiquadCoeffs {
    b0: f64,
    b1: f64,
    b2: f64,
    a0: f64,
    a1: f64,
    a2: f64,
}

impl BiquadCoeffs {
    /// Computes Audio EQ Cookbook biquad coefficients for the given filter,
    /// returning `None` if the filter is disabled, unity, or has invalid parameters.
    fn from_filter(filter: &ParametricFilter, sample_rate: f64) -> Option<Self> {
        if !filter.enabled {
            return None;
        }
        if !sample_rate.is_finite() || sample_rate <= 0.0 {
            return None;
        }
        if !filter.freq_hz.is_finite()
            || filter.freq_hz <= 0.0
            || filter.freq_hz >= sample_rate * 0.5
        {
            return None;
        }
        if !filter.q.is_finite() || filter.q <= 0.0 {
            return None;
        }

        let gain_db = sanitize_gain(filter.gain_db);
        if gain_db.abs() < 1e-12 {
            return None;
        }

        let a = 10.0_f64.powf(gain_db / 40.0);
        let w0 = 2.0 * PI * filter.freq_hz / sample_rate;
        let cos_w0 = w0.cos();
        let sin_w0 = w0.sin();
        let alpha = sin_w0 / (2.0 * filter.q);

        let coeffs = match filter.filter_type {
            FilterType::Peak => Self {
                b0: 1.0 + alpha * a,
                b1: -2.0 * cos_w0,
                b2: 1.0 - alpha * a,
                a0: 1.0 + alpha / a,
                a1: -2.0 * cos_w0,
                a2: 1.0 - alpha / a,
            },
            FilterType::LowShelf => {
                let two_sqrt_a_alpha = 2.0 * a.sqrt() * alpha;
                Self {
                    b0: a * ((a + 1.0) - (a - 1.0) * cos_w0 + two_sqrt_a_alpha),
                    b1: 2.0 * a * ((a - 1.0) - (a + 1.0) * cos_w0),
                    b2: a * ((a + 1.0) - (a - 1.0) * cos_w0 - two_sqrt_a_alpha),
                    a0: (a + 1.0) + (a - 1.0) * cos_w0 + two_sqrt_a_alpha,
                    a1: -2.0 * ((a - 1.0) + (a + 1.0) * cos_w0),
                    a2: (a + 1.0) + (a - 1.0) * cos_w0 - two_sqrt_a_alpha,
                }
            }
            FilterType::HighShelf => {
                let two_sqrt_a_alpha = 2.0 * a.sqrt() * alpha;
                Self {
                    b0: a * ((a + 1.0) + (a - 1.0) * cos_w0 + two_sqrt_a_alpha),
                    b1: -2.0 * a * ((a - 1.0) + (a + 1.0) * cos_w0),
                    b2: a * ((a + 1.0) + (a - 1.0) * cos_w0 - two_sqrt_a_alpha),
                    a0: (a + 1.0) - (a - 1.0) * cos_w0 + two_sqrt_a_alpha,
                    a1: 2.0 * ((a - 1.0) - (a + 1.0) * cos_w0),
                    a2: (a + 1.0) - (a - 1.0) * cos_w0 - two_sqrt_a_alpha,
                }
            }
        };

        if coeffs.a0.abs() < 1e-18 {
            return None;
        }
        Some(coeffs)
    }

    /// Evaluates `20 * log10(|H(e^{j w})|)` on the unit circle at `freq_hz`.
    fn magnitude_db(&self, freq_hz: f64, sample_rate: f64) -> f64 {
        if !freq_hz.is_finite() || freq_hz <= 0.0 || !sample_rate.is_finite() || sample_rate <= 0.0
        {
            return 0.0;
        }

        let w = 2.0 * PI * freq_hz / sample_rate;
        let cos_w = w.cos();
        let sin_w = w.sin();
        let cos_2w = (2.0 * w).cos();
        let sin_2w = (2.0 * w).sin();

        let num_re = self.b0 + self.b1 * cos_w + self.b2 * cos_2w;
        let num_im = -self.b1 * sin_w - self.b2 * sin_2w;
        let den_re = self.a0 + self.a1 * cos_w + self.a2 * cos_2w;
        let den_im = -self.a1 * sin_w - self.a2 * sin_2w;

        let num_sq = num_re * num_re + num_im * num_im;
        let den_sq = den_re * den_re + den_im * den_im;
        if den_sq <= 0.0 || num_sq <= 0.0 {
            return 0.0;
        }

        let db = 10.0 * (num_sq / den_sq).log10();
        if db.is_finite() {
            db
        } else {
            0.0
        }
    }
}

fn sanitize_gain(gain_db: f64) -> f64 {
    if gain_db.is_finite() {
        gain_db
    } else {
        0.0
    }
}

fn normalize_zero_2dp(val: f64) -> f64 {
    if val.abs() < 0.005 {
        0.0
    } else {
        val
    }
}

fn sanitize_filter(filter: &ParametricFilter) -> ParametricFilter {
    let valid_params = filter.freq_hz.is_finite()
        && filter.freq_hz > 0.0
        && filter.q.is_finite()
        && filter.q > 0.0;

    ParametricFilter {
        enabled: filter.enabled && valid_params,
        filter_type: filter.filter_type,
        freq_hz: if filter.freq_hz.is_finite() && filter.freq_hz > 0.0 {
            filter.freq_hz
        } else {
            1000.0
        },
        gain_db: sanitize_gain(filter.gain_db),
        q: if filter.q.is_finite() && filter.q > 0.0 {
            filter.q
        } else {
            DEFAULT_ISO_Q
        },
    }
}

fn log_frequency_grid() -> Vec<f64> {
    let ratio = RESPONSE_MAX_HZ / RESPONSE_MIN_HZ;
    let denom = (RESPONSE_GRID_POINTS - 1) as f64;
    (0..RESPONSE_GRID_POINTS)
        .map(|i| RESPONSE_MIN_HZ * ratio.powf(i as f64 / denom))
        .collect()
}

/// Evaluates a single parametric biquad filter's magnitude response (in dB) at `freq_hz`.
pub fn biquad_magnitude_db(filter: &ParametricFilter, freq_hz: f64, sample_rate: f64) -> f64 {
    match BiquadCoeffs::from_filter(filter, sample_rate) {
        Some(coeffs) => coeffs.magnitude_db(freq_hz, sample_rate),
        None => 0.0,
    }
}

/// Evaluates the combined magnitude response (in dB) of cascaded filters across `freqs_hz`.
pub fn combined_response_db(
    filters: &[ParametricFilter],
    freqs_hz: &[f64],
    sample_rate: f64,
) -> Vec<f64> {
    let compiled: Vec<BiquadCoeffs> = filters
        .iter()
        .filter_map(|f| BiquadCoeffs::from_filter(f, sample_rate))
        .collect();

    freqs_hz
        .iter()
        .map(|&freq| {
            compiled
                .iter()
                .map(|c| c.magnitude_db(freq, sample_rate))
                .sum()
        })
        .collect()
}

/// Computes a clipping-safe negative preamp (`-(max(0.0, peak_positive_db) + 0.5) dB`)
/// over 256 log-spaced frequencies from 20 Hz to 20 kHz.
pub fn compute_safe_preamp_db(filters: &[ParametricFilter], sample_rate: f64) -> f64 {
    let grid = log_frequency_grid();
    let response = combined_response_db(filters, &grid, sample_rate);
    let peak_positive_db = response
        .into_iter()
        .filter(|v| v.is_finite())
        .fold(0.0_f64, f64::max);
    -(peak_positive_db + PREAMP_HEADROOM_DB)
}

/// Combines headphone correction filters, adaptive per-band gains (clamped to ±3.5 dB),
/// and user offsets into an `EqConfig` with clipping-safe preamp.
pub fn combine_layers(
    headphone: &[ParametricFilter],
    adaptive_gains_db: &[f64; 10],
    user_offsets_db: &[f64; 10],
    mode: EqMode,
) -> EqConfig {
    if mode == EqMode::Bypass {
        return EqConfig {
            preamp_db: 0.0,
            filters: Vec::new(),
        };
    }

    let mut filters: Vec<ParametricFilter> = headphone.iter().map(sanitize_filter).collect();

    for (idx, &freq_hz) in ISO_BANDS_HZ.iter().enumerate() {
        let user_db = sanitize_gain(user_offsets_db[idx]);
        let band_gain_db = match mode {
            EqMode::Manual => user_db,
            EqMode::Smart => {
                let adaptive_db =
                    sanitize_gain(adaptive_gains_db[idx]).clamp(-ADAPTIVE_CLAMP_DB, ADAPTIVE_CLAMP_DB);
                adaptive_db + user_db
            }
            EqMode::Bypass => unreachable!(),
        };

        if band_gain_db.abs() >= MIN_EFFECTIVE_GAIN_DB {
            filters.push(ParametricFilter {
                enabled: true,
                filter_type: FilterType::Peak,
                freq_hz,
                gain_db: band_gain_db,
                q: DEFAULT_ISO_Q,
            });
        }
    }

    let preamp_db = compute_safe_preamp_db(&filters, DEFAULT_SAMPLE_RATE_HZ);
    EqConfig { preamp_db, filters }
}

/// Serializes an `EqConfig` into deterministic Equalizer APO parametric directives.
pub fn serialize_apo_config(config: &EqConfig) -> String {
    let preamp = normalize_zero_2dp(sanitize_gain(config.preamp_db));
    let mut lines = Vec::with_capacity(config.filters.len() + 2);
    lines.push("# AuraEQ Generated Profile".to_string());
    lines.push(format!("Preamp: {preamp:.2} dB"));

    let mut filter_idx = 1usize;
    for raw_filter in &config.filters {
        let filter = sanitize_filter(raw_filter);
        if !filter.enabled {
            continue;
        }
        let code = match filter.filter_type {
            FilterType::Peak => "PK",
            FilterType::LowShelf => "LS",
            FilterType::HighShelf => "HS",
        };
        let gain = normalize_zero_2dp(filter.gain_db);
        lines.push(format!(
            "Filter {filter_idx}: ON {code} Fc {:.1} Hz Gain {gain:.2} dB Q {:.2}",
            filter.freq_hz, filter.q
        ));
        filter_idx += 1;
    }

    let mut out = lines.join("\n");
    out.push('\n');
    out
}

/// Computes the maximum absolute response difference (in dB) between two `EqConfig`s,
/// accounting for preamp changes, un-preamped filter curve shifts, and net response shifts.
pub fn max_response_delta_db(a: &EqConfig, b: &EqConfig, sample_rate: f64) -> f64 {
    let grid = log_frequency_grid();
    let a_resp = combined_response_db(&a.filters, &grid, sample_rate);
    let b_resp = combined_response_db(&b.filters, &grid, sample_rate);

    let preamp_a = sanitize_gain(a.preamp_db);
    let preamp_b = sanitize_gain(b.preamp_db);
    let mut max_delta = (preamp_a - preamp_b).abs();

    for (ra, rb) in a_resp.into_iter().zip(b_resp.into_iter()) {
        let unpreamped_delta = (ra - rb).abs();
        let total_delta = ((preamp_a + ra) - (preamp_b + rb)).abs();
        max_delta = max_delta.max(unpreamped_delta).max(total_delta);
    }

    max_delta
}

#[cfg(test)]
mod tests;
