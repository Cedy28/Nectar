use super::*;
use crate::auraeq::eq::ADAPTIVE_CLAMP_DB;
use std::f32::consts::PI;

fn sine_frame(freq_hz: f32, amplitude: f32, sample_rate: f32) -> Vec<f32> {
    (0..FFT_SIZE)
        .map(|i| amplitude * (2.0 * PI * freq_hz * i as f32 / sample_rate).sin())
        .collect()
}

#[test]
fn test_music_target_spectrum_produces_near_flat_adaptive_gains() {
    let music_spectrum: [f64; 10] = std::array::from_fn(|i| -18.0 + MUSIC_TARGET_RELATIVE_DB[i]);
    let gains = DspEngine::compute_adaptive_gains(&music_spectrum, 10.0);
    for (idx, &g) in gains.iter().enumerate() {
        assert!(
            g.is_finite() && g.abs() <= 0.5,
            "band {idx} expected within ±0.5 dB for commercial-music target, got {g}"
        );
    }

    // A naturally rolling-off pop master should NOT slam 4k-16k to +3.5 dB
    // or cut 62-1000 Hz down to -3.5 dB.
    let pop_track = [-21.5, -14.0, -13.0, -14.0, -14.5, -15.5, -17.5, -20.5, -23.5, -25.0];
    let pop_gains = DspEngine::compute_adaptive_gains(&pop_track, 9.9);
    for (idx, &g) in pop_gains.iter().enumerate() {
        assert!(
            g.is_finite() && g.abs() <= 1.0,
            "natural pop track band {idx} should stay gentle (<=1.0 dB), got {g}"
        );
    }
}

#[test]
fn test_perceptual_deadzone_ignores_small_target_deviations() {
    let mut slightly_off: [f64; 10] = std::array::from_fn(|i| -18.0 + MUSIC_TARGET_RELATIVE_DB[i]);
    // Shift two bands in opposite directions by 0.6 dB (mean stays unchanged, within 0.75 dB deadzone).
    slightly_off[2] += 0.6;
    slightly_off[7] -= 0.6;
    let gains = DspEngine::compute_adaptive_gains(&slightly_off, 10.0);
    assert_eq!(gains, [0.0; 10]);
}

#[test]
fn test_sound_profile_warm_and_bright_bias_target() {
    let neutral: [f64; 10] = std::array::from_fn(|i| -18.0 + MUSIC_TARGET_RELATIVE_DB[i]);
    let balanced = DspEngine::compute_adaptive_gains_with_profile(&neutral, 10.0, SoundProfile::Balanced);
    let warm = DspEngine::compute_adaptive_gains_with_profile(&neutral, 10.0, SoundProfile::Warm);
    let bright = DspEngine::compute_adaptive_gains_with_profile(&neutral, 10.0, SoundProfile::Bright);

    assert_eq!(balanced, [0.0; 10]);
    assert!(warm[1] > balanced[1], "warm profile should lift 62.5 Hz bass ({} vs {})", warm[1], balanced[1]);
    assert!(warm[8] < balanced[8], "warm profile should relax 8 kHz treble ({} vs {})", warm[8], balanced[8]);
    assert!(bright[6] > balanced[6], "bright profile should lift 2 kHz presence ({} vs {})", bright[6], balanced[6]);
    assert!(bright[1] <= balanced[1], "bright profile should not boost bass above balanced");
}

#[test]
fn test_muddy_spectrum_cuts_250_500hz_within_clamp() {
    let mut band_energies = [-20.0_f64; 10];
    band_energies[3] = -10.0; // 250 Hz +10 dB bump
    band_energies[4] = -10.0; // 500 Hz +10 dB bump

    let gains = DspEngine::compute_adaptive_gains(&band_energies, 11.0);
    assert!(
        gains[3] < 0.0 && gains[3] >= -ADAPTIVE_CLAMP_DB,
        "expected negative cut at 250 Hz within clamp, got {}",
        gains[3]
    );
    assert!(
        gains[4] < 0.0 && gains[4] >= -ADAPTIVE_CLAMP_DB,
        "expected negative cut at 500 Hz within clamp, got {}",
        gains[4]
    );
    for (idx, &g) in gains.iter().enumerate() {
        assert!(
            g.is_finite() && (-ADAPTIVE_CLAMP_DB..=ADAPTIVE_CLAMP_DB).contains(&g),
            "band {idx} exceeded adaptive clamp: {g}"
        );
    }
}

#[test]
fn test_low_crest_factor_softens_upper_mid_boost() {
    let mut band_energies = [-20.0_f64; 10];
    band_energies[6] = -26.0; // 2000 Hz deficient
    band_energies[7] = -26.0; // 4000 Hz deficient

    let compressed = DspEngine::compute_adaptive_gains(&band_energies, 5.5);
    let dynamic = DspEngine::compute_adaptive_gains(&band_energies, 12.0);

    assert!(
        dynamic[6] > 0.0 && dynamic[7] > 0.0,
        "expected positive upper-mid boost for dynamic track, got {:?}",
        &dynamic[6..=7]
    );
    assert!(
        compressed[6] > 0.0 && compressed[6] < dynamic[6],
        "expected softened 2kHz boost for crest 5.5 ({}) vs 12.0 ({})",
        compressed[6],
        dynamic[6]
    );
    assert!(
        compressed[7] > 0.0 && compressed[7] < dynamic[7],
        "expected softened 4kHz boost for crest 5.5 ({}) vs 12.0 ({})",
        compressed[7],
        dynamic[7]
    );
}

#[test]
fn test_silence_and_nan_samples_do_not_corrupt_state() {
    let mut engine = DspEngine::new(48_000.0);

    // Short slice returns None.
    assert!(engine.process_frame(&[0.1; FFT_SIZE - 1]).is_none());

    // First active frame advances count to 1.
    let active = sine_frame(1000.0, 0.25, 48_000.0);
    let (_, first_analysis) = engine.process_frame(&active).expect("active frame returns Some");
    assert_eq!(first_analysis.expect("active frame analyzes").frames_analyzed, 1);

    // Silence (< -60 dBFS) emits finite bars in [0, 1], None analysis, and does not advance count.
    let silence = vec![0.0_f32; FFT_SIZE];
    let (silence_bars, silence_analysis) = engine
        .process_frame(&silence)
        .expect("silence frame returns bounded bars");
    assert!(silence_analysis.is_none());
    assert!(silence_bars.iter().all(|v| v.is_finite() && (0.0..=1.0).contains(v)));

    // NaN / Inf samples emit finite outputs (or None) without advancing count or poisoning state.
    let mut bad = sine_frame(1000.0, 0.25, 48_000.0);
    bad[10] = f32::NAN;
    bad[20] = f32::INFINITY;
    bad[30] = f32::NEG_INFINITY;
    if let Some((bad_bars, bad_analysis)) = engine.process_frame(&bad) {
        assert!(bad_analysis.is_none(), "NaN/Inf frame must not produce AdaptiveAnalysis");
        assert!(bad_bars.iter().all(|v| v.is_finite() && (0.0..=1.0).contains(v)));
    }

    // Next valid active frame should resume cleanly at frames_analyzed == 2 with finite gains.
    let (next_bars, next_analysis) = engine
        .process_frame(&active)
        .expect("subsequent active frame should succeed");
    let analysis = next_analysis.expect("subsequent active frame should analyze");
    assert_eq!(analysis.frames_analyzed, 2);
    assert!(next_bars.iter().all(|v| v.is_finite() && (0.0..=1.0).contains(v)));
    assert!(analysis.band_gains_db.iter().all(|g| g.is_finite()));
    assert!(analysis.crest_factor_db.is_finite());
}

#[test]
fn test_display_bars_64_bounded_zero_to_one() {
    let mut engine = DspEngine::new(48_000.0);
    let sine = sine_frame(1000.0, 0.5, 48_000.0);
    let (bars, _) = engine.process_frame(&sine).expect("1kHz sine returns bars");

    assert_eq!(bars.len(), DISPLAY_BARS);
    for (idx, &v) in bars.iter().enumerate() {
        assert!(
            v.is_finite() && (0.0..=1.0).contains(&v),
            "bar {idx} out of [0.0, 1.0]: {v}"
        );
    }

    let (peak_idx, &peak_val) = bars
        .iter()
        .enumerate()
        .max_by(|a, b| a.1.total_cmp(b.1))
        .expect("64 bars non-empty");
    assert!(peak_val > 0.5, "expected clear 1 kHz peak > 0.5, got {peak_val}");
    assert!(
        (30..=42).contains(&peak_idx),
        "expected 1 kHz peak bar in mid-frequency region (30..=42), got {peak_idx}"
    );
}

#[test]
fn test_reset_for_track_clears_accumulated_state() {
    let mut engine = DspEngine::new(48_000.0);
    let active = sine_frame(1000.0, 0.25, 48_000.0);

    let mut settled_seen = false;
    for _ in 0..SETTLE_FRAMES {
        if let Some((_, Some(analysis))) = engine.process_frame(&active) {
            settled_seen = analysis.settled;
        }
    }
    assert!(
        settled_seen,
        "expected adaptive analysis to settle after {SETTLE_FRAMES} active frames"
    );

    engine.reset_for_track();

    let (_, after_reset) = engine.process_frame(&active).expect("active frame after reset");
    let analysis = after_reset.expect("active frame after reset yields analysis");
    assert_eq!(analysis.frames_analyzed, 1);
    assert!(!analysis.settled);
}

#[test]
fn test_local_flat_analyzer_returns_zeros() {
    let analyzer: Box<dyn TrackAnalyzer> = Box::new(LocalFlatAnalyzer);
    assert_eq!(
        analyzer.suggest_initial_gains("Blinding Lights", "The Weeknd"),
        [0.0; 10]
    );
}
