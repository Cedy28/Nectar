use super::*;

#[test]
fn test_biquad_peak_center_gain() {
    let filter = ParametricFilter {
        enabled: true,
        filter_type: FilterType::Peak,
        freq_hz: 1000.0,
        gain_db: 4.0,
        q: 1.41,
    };
    let at_center = biquad_magnitude_db(&filter, 1000.0, 48_000.0);
    assert!(
        (at_center - 4.0).abs() < 0.05,
        "expected ~4.0 dB at 1000 Hz, got {at_center}"
    );

    let at_low = biquad_magnitude_db(&filter, 40.0, 48_000.0);
    assert!(
        at_low.abs() < 0.15,
        "expected near 0 dB at 40 Hz, got {at_low}"
    );
}

#[test]
fn test_stacked_filters_preamp_prevents_clipping() {
    let filters = vec![
        ParametricFilter {
            enabled: true,
            filter_type: FilterType::Peak,
            freq_hz: 800.0,
            gain_db: 4.0,
            q: 1.41,
        },
        ParametricFilter {
            enabled: true,
            filter_type: FilterType::Peak,
            freq_hz: 1000.0,
            gain_db: 4.0,
            q: 1.41,
        },
    ];
    let grid: Vec<f64> = (0..256)
        .map(|i| 20.0 * (20_000.0_f64 / 20.0).powf(i as f64 / 255.0))
        .collect();
    let resp = combined_response_db(&filters, &grid, 48_000.0);
    let peak = resp.into_iter().fold(f64::NEG_INFINITY, f64::max);
    assert!(peak > 6.5, "expected peak combined boost > 6.5 dB, got {peak}");

    let preamp = compute_safe_preamp_db(&filters, 48_000.0);
    assert!(
        preamp <= -7.0 && preamp < -4.5,
        "expected safe preamp <= -7.0 dB (strictly lower than -4.5 dB), got {preamp}"
    );
}

#[test]
fn test_combine_layers_clamps_adaptive_to_3_5_db() {
    let mut adaptive = [0.0; 10];
    adaptive[0] = 9.0;
    adaptive[5] = -8.0;
    let user_offsets = [0.0; 10];

    let cfg = combine_layers(&[], &adaptive, &user_offsets, EqMode::Smart);
    assert_eq!(cfg.filters.len(), 2);
    assert!((cfg.filters[0].freq_hz - ISO_BANDS_HZ[0]).abs() < 1e-6);
    assert!((cfg.filters[0].gain_db - ADAPTIVE_CLAMP_DB).abs() < 1e-6);
    assert!((cfg.filters[1].freq_hz - ISO_BANDS_HZ[5]).abs() < 1e-6);
    assert!((cfg.filters[1].gain_db + ADAPTIVE_CLAMP_DB).abs() < 1e-6);
    assert!(
        cfg.preamp_db <= -3.95,
        "expected clipping-safe preamp for +3.5 dB peak, got {}",
        cfg.preamp_db
    );
}

#[test]
fn test_combine_layers_bypass_returns_zero_preamp_and_disabled() {
    let hp = vec![ParametricFilter {
        enabled: true,
        filter_type: FilterType::LowShelf,
        freq_hz: 105.0,
        gain_db: 5.0,
        q: 0.71,
    }];
    let adaptive = [2.0; 10];
    let user = [1.0; 10];

    let cfg = combine_layers(&hp, &adaptive, &user, EqMode::Bypass);
    assert_eq!(cfg.preamp_db, 0.0);
    assert!(cfg.filters.is_empty());
}

#[test]
fn test_serialize_apo_config_only_parametric_directives() {
    let cfg = EqConfig {
        preamp_db: -4.25,
        filters: vec![
            ParametricFilter {
                enabled: true,
                filter_type: FilterType::LowShelf,
                freq_hz: 105.0,
                gain_db: 3.5,
                q: 0.71,
            },
            ParametricFilter {
                enabled: false,
                filter_type: FilterType::Peak,
                freq_hz: 500.0,
                gain_db: -2.0,
                q: 1.41,
            },
            ParametricFilter {
                enabled: true,
                filter_type: FilterType::HighShelf,
                freq_hz: 10000.0,
                gain_db: 1.75,
                q: 0.7,
            },
        ],
    };

    let apo = serialize_apo_config(&cfg);
    assert!(!apo.contains("GraphicEQ:"));
    assert!(!apo.contains("VSTPlugin:"));
    assert!(!apo.contains("Convolver:"));
    assert!(!apo.contains("Include:"));

    let lines: Vec<&str> = apo.lines().filter(|l| !l.trim().is_empty()).collect();
    assert!(lines.iter().any(|l| l.starts_with('#')));
    assert!(lines.iter().any(|l| *l == "Preamp: -4.25 dB"));

    for line in &lines {
        let valid = line.starts_with('#')
            || line.starts_with("Preamp:")
            || (line.starts_with("Filter ")
                && (line.contains(" ON PK ") || line.contains(" ON LS ") || line.contains(" ON HS "))
                && line.contains(" Fc ")
                && line.contains(" Hz Gain ")
                && line.contains(" dB Q "));
        assert!(valid, "unexpected APO directive line: {line}");
    }
    assert_eq!(
        lines.iter().filter(|l| l.starts_with("Filter ")).count(),
        2,
        "disabled filter must not be emitted"
    );
}

#[test]
fn test_non_finite_gains_rejected_or_sanitized() {
    let bad_filters = vec![
        ParametricFilter {
            enabled: true,
            filter_type: FilterType::Peak,
            freq_hz: 1000.0,
            gain_db: f64::NAN,
            q: 1.41,
        },
        ParametricFilter {
            enabled: true,
            filter_type: FilterType::Peak,
            freq_hz: 2000.0,
            gain_db: f64::INFINITY,
            q: 1.41,
        },
    ];
    for f in &bad_filters {
        assert_eq!(biquad_magnitude_db(f, 1000.0, 48_000.0), 0.0);
    }

    let preamp = compute_safe_preamp_db(&bad_filters, 48_000.0);
    assert!(preamp.is_finite());
    assert!((preamp + 0.5).abs() < 1e-6, "expected -0.5 dB, got {preamp}");

    let mut adaptive = [0.0; 10];
    adaptive[0] = f64::NAN;
    adaptive[1] = f64::NEG_INFINITY;
    let mut user = [0.0; 10];
    user[2] = f64::INFINITY;

    let cfg = combine_layers(&bad_filters, &adaptive, &user, EqMode::Smart);
    assert!(cfg.preamp_db.is_finite());
    for f in &cfg.filters {
        assert!(f.gain_db.is_finite());
        assert_eq!(f.gain_db, 0.0);
    }

    let apo = serialize_apo_config(&EqConfig {
        preamp_db: f64::NAN,
        filters: bad_filters,
    });
    assert!(!apo.contains("NaN") && !apo.contains("inf"));
}

#[test]
fn test_max_response_delta_db_detects_band_and_preamp_changes() {
    let base = combine_layers(&[], &[0.0; 10], &[0.0; 10], EqMode::Manual);
    let mut tiny_user = [0.0; 10];
    tiny_user[4] = 0.1;
    let tiny = combine_layers(&[], &[0.0; 10], &tiny_user, EqMode::Manual);

    let delta_tiny = max_response_delta_db(&base, &tiny, 48_000.0);
    assert!(
        delta_tiny < 0.25,
        "expected tiny shift < 0.25 dB, got {delta_tiny}"
    );

    let mut large_user = [0.0; 10];
    large_user[4] = 0.6;
    let large = combine_layers(&[], &[0.0; 10], &large_user, EqMode::Manual);

    let delta_large = max_response_delta_db(&base, &large, 48_000.0);
    assert!(
        delta_large > 0.25,
        "expected larger shift > 0.25 dB, got {delta_large}"
    );

    let preamp_only = EqConfig {
        preamp_db: base.preamp_db - 0.8,
        filters: base.filters.clone(),
    };
    let delta_preamp = max_response_delta_db(&base, &preamp_only, 48_000.0);
    assert!(
        delta_preamp > 0.25,
        "expected preamp shift > 0.25 dB, got {delta_preamp}"
    );
}
