//! 4096-point Hann FFT, 64-bar logarithmic spectrum reducer, and 10-band adaptive EQ analyzer.

use crate::auraeq::eq::{ADAPTIVE_CLAMP_DB, ISO_BANDS_HZ};
use rustfft::num_complex::Complex;
use rustfft::{Fft, FftPlanner};
use serde::{Deserialize, Serialize};
use std::f32::consts::PI;
use std::f64::consts::SQRT_2;
use std::sync::Arc;

/// FFT window size in mono samples.
pub const FFT_SIZE: usize = 4096;

/// Number of logarithmic spectrum display bars returned per frame.
pub const DISPLAY_BARS: usize = 64;

/// Active frame count (~5 seconds at 48 kHz with 50% / 2048-sample hop) before adaptive EQ settles.
pub const SETTLE_FRAMES: usize = 117;

const DEFAULT_SAMPLE_RATE_HZ: f32 = 48_000.0;
const SILENCE_RMS_THRESHOLD: f32 = 1e-3; // -60 dBFS
const DISPLAY_MIN_HZ: f32 = 20.0;
const DISPLAY_MAX_HZ: f32 = 20_000.0;
const DISPLAY_FLOOR_DB: f32 = -60.0;
const ADAPTIVE_STRENGTH: f64 = 0.38;
const ADAPTIVE_DEADZONE_DB: f64 = 0.75;
const LOW_CREST_THRESHOLD_DB: f64 = 7.0;
const LOW_CREST_UPPER_MID_SCALE: f64 = 0.4;
const LOW_CREST_UPPER_MID_MAX_BOOST_DB: f64 = 1.0;

/// Zero-mean octave-band relative energy target calibrated for commercial music masters.
/// Accounts for natural high-frequency roll-off so pop/vocal tracks remain warm and balanced
/// instead of being over-brightened like a flat pink-noise target.
pub const MUSIC_TARGET_RELATIVE_DB: [f64; 10] = [
    -3.0, // 31.25 Hz (sub-bass)
    3.5,  // 62.5 Hz  (kick/bass)
    4.5,  // 125 Hz   (upper bass)
    3.5,  // 250 Hz   (lower mid)
    3.0,  // 500 Hz   (mid body)
    2.0,  // 1000 Hz  (vocal core)
    0.0,  // 2000 Hz  (vocal presence)
    -2.5, // 4000 Hz  (clarity)
    -5.0, // 8000 Hz  (brilliance)
    -6.0, // 16000 Hz (air)
];

/// User-selectable tonal character biasing the adaptive music target curve.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SoundProfile {
    Warm,
    #[default]
    Balanced,
    Bright,
}

/// Returns per-band dB target offsets for the selected `SoundProfile`.
pub fn sound_profile_target_offset_db(profile: SoundProfile) -> [f64; 10] {
    match profile {
        SoundProfile::Balanced => [0.0; 10],
        SoundProfile::Warm => [1.2, 1.5, 1.0, 0.4, 0.0, -0.3, -0.5, -0.8, -1.2, -1.3],
        SoundProfile::Bright => [-0.8, -0.6, -0.4, -0.4, 0.0, 0.4, 0.8, 0.8, 0.7, 0.5],
    }
}

/// Extension point for optional external or metadata-driven initial EQ suggestions.
pub trait TrackAnalyzer: Send + Sync {
    fn suggest_initial_gains(&self, title: &str, artist: &str) -> [f64; 10];
}

/// Default local analyzer returning flat `[0.0; 10]` initial gains with zero network calls.
#[derive(Clone, Copy, Debug, Default)]
pub struct LocalFlatAnalyzer;

impl TrackAnalyzer for LocalFlatAnalyzer {
    fn suggest_initial_gains(&self, _title: &str, _artist: &str) -> [f64; 10] {
        [0.0; 10]
    }
}

/// Running adaptive EQ analysis state emitted for active audio frames.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AdaptiveAnalysis {
    pub band_gains_db: [f64; 10],
    pub crest_factor_db: f64,
    pub frames_analyzed: usize,
    pub settled: bool,
}

#[derive(Clone, Copy, Debug)]
struct BandBinSlice {
    start_bin: usize,
    end_bin: usize,
    start_weight: f64,
    end_weight: f64,
}

/// Pre-allocated 4096-point Hann FFT, 64-bar spectrum reducer, and bounded 10-band adaptive analyzer.
pub struct DspEngine {
    settle_frames: usize,
    fft: Arc<dyn Fft<f32>>,
    fft_buffer: Vec<Complex<f32>>,
    fft_scratch: Vec<Complex<f32>>,
    hann_window: Vec<f32>,
    window_sum: f32,
    display_bin_ranges: [(usize, usize); DISPLAY_BARS],
    band_bin_slices: [BandBinSlice; 10],
    prev_bars: [f32; DISPLAY_BARS],
    accumulated_band_ratios: [f64; 10],
    crest_factor_sum_db: f64,
    frames_analyzed: usize,
    settled: bool,
    sound_profile: SoundProfile,
}

impl DspEngine {
    /// Creates a new `DspEngine` pre-allocating all FFT buffers, Hann window, and bin maps.
    pub fn new(sample_rate: f32) -> Self {
        let valid_rate = if sample_rate.is_finite() && sample_rate > 0.0 {
            sample_rate
        } else {
            DEFAULT_SAMPLE_RATE_HZ
        };

        let settle_frames = ((valid_rate * 5.0) / (FFT_SIZE as f32 * 0.5))
            .round()
            .max(1.0) as usize;

        let mut planner = FftPlanner::<f32>::new();
        let fft = planner.plan_fft_forward(FFT_SIZE);
        let scratch_len = fft.get_inplace_scratch_len();

        let mut hann_window = Vec::with_capacity(FFT_SIZE);
        let mut window_sum = 0.0_f32;
        for i in 0..FFT_SIZE {
            let w = 0.5 * (1.0 - (2.0 * PI * i as f32 / (FFT_SIZE as f32 - 1.0)).cos());
            window_sum += w;
            hann_window.push(w);
        }

        let display_bin_ranges = build_display_bin_ranges(valid_rate);
        let band_bin_slices = build_band_bin_slices(valid_rate);

        Self {
            settle_frames,
            fft,
            fft_buffer: vec![Complex::new(0.0, 0.0); FFT_SIZE],
            fft_scratch: vec![Complex::new(0.0, 0.0); scratch_len],
            hann_window,
            window_sum: window_sum.max(1.0),
            display_bin_ranges,
            band_bin_slices,
            prev_bars: [0.0; DISPLAY_BARS],
            accumulated_band_ratios: [0.0; 10],
            crest_factor_sum_db: 0.0,
            frames_analyzed: 0,
            settled: false,
            sound_profile: SoundProfile::Balanced,
        }
    }

    /// Updates the tonal character used when computing adaptive gains.
    pub fn set_sound_profile(&mut self, profile: SoundProfile) {
        self.sound_profile = profile;
    }

    /// Resets per-track accumulated adaptive analysis and display bar state.
    pub fn reset_for_track(&mut self) {
        self.prev_bars = [0.0; DISPLAY_BARS];
        self.accumulated_band_ratios = [0.0; 10];
        self.crest_factor_sum_db = 0.0;
        self.frames_analyzed = 0;
        self.settled = false;
    }

    /// Processes a single mono frame of at least `FFT_SIZE` samples with zero per-frame allocations.
    pub fn process_frame(
        &mut self,
        mono_samples: &[f32],
    ) -> Option<([f32; DISPLAY_BARS], Option<AdaptiveAnalysis>)> {
        if mono_samples.len() < FFT_SIZE {
            return None;
        }

        let frame = &mono_samples[..FFT_SIZE];
        let mut sum_sq = 0.0_f64;
        let mut peak = 0.0_f32;
        for &sample in frame {
            if !sample.is_finite() {
                return Some(([0.0; DISPLAY_BARS], None));
            }
            let s64 = sample as f64;
            sum_sq += s64 * s64;
            let abs_s = sample.abs();
            if abs_s > peak {
                peak = abs_s;
            }
        }

        let rms = (sum_sq / FFT_SIZE as f64).sqrt() as f32;
        if !rms.is_finite() || rms < SILENCE_RMS_THRESHOLD {
            for bar in &mut self.prev_bars {
                *bar *= 0.5;
                if *bar < 1e-4 {
                    *bar = 0.0;
                }
            }
            return Some((self.prev_bars, None));
        }

        for i in 0..FFT_SIZE {
            self.fft_buffer[i] = Complex::new(frame[i] * self.hann_window[i], 0.0);
        }
        self.fft
            .process_with_scratch(&mut self.fft_buffer, &mut self.fft_scratch);

        // Reduce positive-frequency FFT magnitudes into 64 bounded logarithmic display bars.
        let mag_scale = 2.0 / self.window_sum;
        for (bar_idx, &(start_bin, end_bin)) in self.display_bin_ranges.iter().enumerate() {
            let mut max_mag_sq = 0.0_f32;
            for bin in start_bin..end_bin {
                let c = self.fft_buffer[bin];
                let mag_sq = c.re * c.re + c.im * c.im;
                if mag_sq > max_mag_sq {
                    max_mag_sq = mag_sq;
                }
            }
            let mag_norm = max_mag_sq.sqrt() * mag_scale;
            let db = 20.0 * mag_norm.max(1e-12).log10();
            let target = ((db - DISPLAY_FLOOR_DB) / -DISPLAY_FLOOR_DB).clamp(0.0, 1.0);
            let prev = self.prev_bars[bar_idx];
            self.prev_bars[bar_idx] = if target >= prev {
                target
            } else {
                (prev * 0.6 + target * 0.4).clamp(0.0, 1.0)
            };
        }

        // Integrate linear power over each ISO octave band using precomputed fractional edge weights.
        let mut band_powers = [0.0_f64; 10];
        let mut band_power_sum = 0.0_f64;
        for (band_idx, slice) in self.band_bin_slices.iter().enumerate() {
            let power = if slice.start_bin == slice.end_bin {
                let c = self.fft_buffer[slice.start_bin];
                ((c.re as f64) * (c.re as f64) + (c.im as f64) * (c.im as f64))
                    * slice.start_weight
            } else {
                let mut acc = 0.0_f64;
                for bin in slice.start_bin..=slice.end_bin {
                    let c = self.fft_buffer[bin];
                    let bin_pow = (c.re as f64) * (c.re as f64) + (c.im as f64) * (c.im as f64);
                    let w = if bin == slice.start_bin {
                        slice.start_weight
                    } else if bin == slice.end_bin {
                        slice.end_weight
                    } else {
                        1.0
                    };
                    acc += bin_pow * w;
                }
                acc
            };
            band_powers[band_idx] = power;
            band_power_sum += power;
        }

        let mean_band_power = band_power_sum / 10.0;
        if mean_band_power > 0.0 && mean_band_power.is_finite() {
            for i in 0..10 {
                self.accumulated_band_ratios[i] += band_powers[i] / mean_band_power;
            }
        }

        let frame_crest_db = 20.0 * ((peak as f64) / (rms as f64)).max(1.0).log10();
        self.crest_factor_sum_db += frame_crest_db;
        self.frames_analyzed += 1;
        self.settled = self.frames_analyzed >= self.settle_frames;

        let frames_f64 = self.frames_analyzed as f64;
        let mut band_energies_db = [0.0_f64; 10];
        for i in 0..10 {
            let avg_ratio = self.accumulated_band_ratios[i] / frames_f64;
            band_energies_db[i] = 10.0 * avg_ratio.max(1e-12).log10();
        }
        let crest_factor_db = self.crest_factor_sum_db / frames_f64;
        let band_gains_db = Self::compute_adaptive_gains_with_profile(
            &band_energies_db,
            crest_factor_db,
            self.sound_profile,
        );

        Some((
            self.prev_bars,
            Some(AdaptiveAnalysis {
                band_gains_db,
                crest_factor_db,
                frames_analyzed: self.frames_analyzed,
                settled: self.settled,
            }),
        ))
    }

    /// Computes bounded `[-3.5, +3.5] dB` 10-band EQ corrections using the balanced target curve.
    pub fn compute_adaptive_gains(band_energies_db: &[f64; 10], crest_factor_db: f64) -> [f64; 10] {
        Self::compute_adaptive_gains_with_profile(
            band_energies_db,
            crest_factor_db,
            SoundProfile::Balanced,
        )
    }

    /// Computes bounded `[-3.5, +3.5] dB` 10-band EQ corrections relative to the commercial-music
    /// target curve biased by `profile`, softening upper-mid boosts (`2k–4k Hz`) on heavily
    /// compressed (`crest < 7.0 dB`) tracks.
    pub fn compute_adaptive_gains_with_profile(
        band_energies_db: &[f64; 10],
        crest_factor_db: f64,
        profile: SoundProfile,
    ) -> [f64; 10] {
        let mut finite_sum = 0.0_f64;
        let mut finite_count = 0usize;
        for &e in band_energies_db {
            if e.is_finite() {
                finite_sum += e;
                finite_count += 1;
            }
        }
        if finite_count == 0 {
            return [0.0; 10];
        }

        let mean_db = finite_sum / finite_count as f64;
        let crest = if crest_factor_db.is_finite() {
            crest_factor_db
        } else {
            12.0
        };
        let profile_offset = sound_profile_target_offset_db(profile);

        let mut gains = [0.0_f64; 10];
        for i in 0..10 {
            let energy = if band_energies_db[i].is_finite() {
                band_energies_db[i]
            } else {
                mean_db
            };
            let relative_db = energy - mean_db;
            let target_db = MUSIC_TARGET_RELATIVE_DB[i] + profile_offset[i];
            let error = target_db - relative_db;
            let mut gain = if error.abs() <= ADAPTIVE_DEADZONE_DB {
                0.0
            } else {
                (error - error.signum() * ADAPTIVE_DEADZONE_DB) * ADAPTIVE_STRENGTH
            };
            if crest < LOW_CREST_THRESHOLD_DB && (i == 6 || i == 7) && gain > 0.0 {
                gain = (gain * LOW_CREST_UPPER_MID_SCALE).min(LOW_CREST_UPPER_MID_MAX_BOOST_DB);
            }
            gains[i] = gain.clamp(-ADAPTIVE_CLAMP_DB, ADAPTIVE_CLAMP_DB);
        }
        gains
    }
}

fn build_display_bin_ranges(sample_rate: f32) -> [(usize, usize); DISPLAY_BARS] {
    let half = FFT_SIZE / 2;
    let bin_hz = sample_rate / FFT_SIZE as f32;
    let max_hz = (sample_rate * 0.5).min(DISPLAY_MAX_HZ).max(DISPLAY_MIN_HZ * 2.0);
    let min_hz = DISPLAY_MIN_HZ.min(max_hz * 0.5);
    let ratio = max_hz / min_hz;

    let mut ranges = [(1usize, 2usize); DISPLAY_BARS];
    for (i, slot) in ranges.iter_mut().enumerate() {
        let f_lo = min_hz * ratio.powf(i as f32 / DISPLAY_BARS as f32);
        let f_hi = min_hz * ratio.powf((i + 1) as f32 / DISPLAY_BARS as f32);
        let start = ((f_lo / bin_hz).floor() as usize).clamp(1, half - 1);
        let end = ((f_hi / bin_hz).ceil() as usize).clamp(start + 1, half);
        *slot = (start, end);
    }
    ranges
}

fn build_band_bin_slices(sample_rate: f32) -> [BandBinSlice; 10] {
    let half = FFT_SIZE / 2;
    let bin_hz = sample_rate as f64 / FFT_SIZE as f64;
    let nyquist = sample_rate as f64 * 0.5;
    let max_pos = half as f64 - 0.5;

    let mut slices = [BandBinSlice {
        start_bin: 1,
        end_bin: 1,
        start_weight: 1.0,
        end_weight: 1.0,
    }; 10];

    for (i, &fc) in ISO_BANDS_HZ.iter().enumerate() {
        let f_lo = fc / SQRT_2;
        let f_hi = (fc * SQRT_2).min(nyquist);
        let pos_lo = (f_lo / bin_hz).max(0.5);
        let pos_hi = (f_hi / bin_hz).min(max_pos);

        if pos_hi <= pos_lo {
            let k = ((fc / bin_hz).round() as usize).clamp(1, half - 1);
            slices[i] = BandBinSlice {
                start_bin: k,
                end_bin: k,
                start_weight: 1.0,
                end_weight: 1.0,
            };
            continue;
        }

        let start_bin = ((pos_lo + 0.5).floor() as usize).clamp(1, half - 1);
        let end_bin = ((pos_hi + 0.5).floor() as usize).clamp(start_bin, half - 1);

        if start_bin == end_bin {
            let w = (pos_hi - pos_lo).clamp(0.0, 1.0);
            slices[i] = BandBinSlice {
                start_bin,
                end_bin,
                start_weight: w,
                end_weight: w,
            };
        } else {
            let start_edge = start_bin as f64 + 0.5;
            let end_edge = end_bin as f64 - 0.5;
            let start_weight = (start_edge - pos_lo).clamp(0.0, 1.0);
            let end_weight = (pos_hi - end_edge).clamp(0.0, 1.0);
            slices[i] = BandBinSlice {
                start_bin,
                end_bin,
                start_weight,
                end_weight,
            };
        }
    }

    slices
}

#[cfg(test)]
mod tests;
