use super::*;
use crate::auraeq::eq::{compute_safe_preamp_db, serialize_apo_config, EqConfig, FilterType};

#[test]
fn test_parse_valid_autoeq_parametric_txt() {
    let raw = "\
# AutoEQ ParametricEQ export
# Target: Harman Over-Ear 2018

Preamp: -4.8 dB

Filter 1: ON LS Fc 105 Hz Gain 3.2 dB Q 0.71
Filter 2: ON PK Fc 240.0 Hz Gain -1.5 dB Q 1.41
Filter 3: OFF PK Fc 1000 Hz Gain 2.0 dB Q 2.0
Filter 4: ON HS Fc 10500.0 Hz Gain 1.8 dB Q 0.70
";

    let profile = parse_autoeq_parametric("custom-hp", "Custom Headphone", raw)
        .expect("valid ParametricEQ.txt should parse");

    assert_eq!(profile.id, "custom-hp");
    assert_eq!(profile.name, "Custom Headphone");
    assert_eq!(profile.filters.len(), 4);

    assert_eq!(profile.filters[0].enabled, true);
    assert_eq!(profile.filters[0].filter_type, FilterType::LowShelf);
    assert!((profile.filters[0].freq_hz - 105.0).abs() < 1e-6);
    assert!((profile.filters[0].gain_db - 3.2).abs() < 1e-6);
    assert!((profile.filters[0].q - 0.71).abs() < 1e-6);

    assert_eq!(profile.filters[1].enabled, true);
    assert_eq!(profile.filters[1].filter_type, FilterType::Peak);
    assert!((profile.filters[1].freq_hz - 240.0).abs() < 1e-6);
    assert!((profile.filters[1].gain_db + 1.5).abs() < 1e-6);
    assert!((profile.filters[1].q - 1.41).abs() < 1e-6);

    assert_eq!(profile.filters[2].enabled, false);
    assert_eq!(profile.filters[2].filter_type, FilterType::Peak);
    assert!((profile.filters[2].freq_hz - 1000.0).abs() < 1e-6);
    assert!((profile.filters[2].gain_db - 2.0).abs() < 1e-6);
    assert!((profile.filters[2].q - 2.0).abs() < 1e-6);

    assert_eq!(profile.filters[3].enabled, true);
    assert_eq!(profile.filters[3].filter_type, FilterType::HighShelf);
    assert!((profile.filters[3].freq_hz - 10500.0).abs() < 1e-6);
    assert!((profile.filters[3].gain_db - 1.8).abs() < 1e-6);
    assert!((profile.filters[3].q - 0.70).abs() < 1e-6);
}

#[test]
fn test_rejects_oversized_and_dangerous_directives() {
    let oversized = "# comment\n".repeat((MAX_AUTOEQ_BYTES / 10) + 2);
    assert!(oversized.len() > MAX_AUTOEQ_BYTES);
    assert_eq!(
        parse_autoeq_parametric("big", "Too Big", &oversized),
        Err(AutoEqError::TooLarge)
    );

    for directive in [
        "Include: C:\\evil.txt",
        "VSTPlugin: C:\\plugins\\bad.dll",
        "Convolver: C:\\ir\\room.wav",
        "GraphicEQ: 25 0; 40 1.5; 1000 -2.0",
    ] {
        let res = parse_autoeq_parametric("bad", "Bad", directive);
        assert!(
            matches!(res, Err(AutoEqError::ForbiddenDirective(_))),
            "expected ForbiddenDirective for `{directive}`, got {res:?}"
        );
    }

    let dotdot_cases = [
        "# ..\\secret.txt",
        "Filter 1: ON PK Fc 1000 Hz Gain 1.0 dB Q 1.0 ..",
        "Preamp: -1.0 dB\n# path/../escape",
    ];
    for raw in dotdot_cases {
        let res = parse_autoeq_parametric("bad-dotdot", "Bad DotDot", raw);
        assert!(
            matches!(res, Err(AutoEqError::ForbiddenDirective(_))),
            "expected ForbiddenDirective for `{raw}`, got {res:?}"
        );
    }

    let bad_values = [
        "Preamp: NaN dB",
        "Preamp: inf dB",
        "Filter 1: ON PK Fc NaN Hz Gain 1.0 dB Q 1.0",
        "Filter 1: ON PK Fc inf Hz Gain 1.0 dB Q 1.0",
        "Filter 1: ON PK Fc 1000 Hz Gain NaN dB Q 1.0",
        "Filter 1: ON PK Fc 1000 Hz Gain -inf dB Q 1.0",
        "Filter 1: ON PK Fc 1000 Hz Gain 1.0 dB Q NaN",
        "Filter 1: ON PK Fc 1000 Hz Gain 1.0 dB Q Infinity",
        "Filter 1: ON PK Fc 5 Hz Gain 1.0 dB Q 1.0",
        "Filter 1: ON PK Fc 30000 Hz Gain 1.0 dB Q 1.0",
        "Filter 1: ON PK Fc 1000 Hz Gain 24.5 dB Q 1.0",
        "Filter 1: ON PK Fc 1000 Hz Gain -24.1 dB Q 1.0",
        "Filter 1: ON PK Fc 1000 Hz Gain 1.0 dB Q 0.04",
        "Filter 1: ON PK Fc 1000 Hz Gain 1.0 dB Q 20.5",
    ];
    for raw in bad_values {
        let res = parse_autoeq_parametric("bad-val", "Bad Value", raw);
        assert!(
            matches!(res, Err(AutoEqError::InvalidValue(_))),
            "expected InvalidValue for `{raw}`, got {res:?}"
        );
    }

    let mut too_many = String::from("Preamp: -3.0 dB\n");
    for i in 1..=(MAX_AUTOEQ_FILTERS + 1) {
        too_many.push_str(&format!(
            "Filter {i}: ON PK Fc 1000.0 Hz Gain 0.5 dB Q 1.41\n"
        ));
    }
    assert_eq!(
        parse_autoeq_parametric("many", "Too Many", &too_many),
        Err(AutoEqError::TooManyFilters)
    );

    assert_eq!(
        parse_autoeq_parametric("bad-line", "Bad Line", "Filter 1: ON PK Fc 1000"),
        Err(AutoEqError::InvalidLine(
            1,
            "Filter 1: ON PK Fc 1000".to_string()
        ))
    );
    assert_eq!(
        parse_autoeq_parametric("no-colon", "No Colon", "plain garbage"),
        Err(AutoEqError::InvalidLine(1, "plain garbage".to_string()))
    );
}

#[test]
fn test_builtin_jbl_520bt_profile_is_valid_and_balanced() {
    let profile = default_jbl_520bt_profile();

    assert_eq!(profile.id, "jbl-tune-520bt");
    assert_eq!(profile.name, "JBL Tune 520BT (Harman)");
    assert_eq!(profile.source, "RTINGS / AuraEQ Calibrated");
    assert_eq!(profile.target, "Harman Over-Ear / On-Ear");
    assert_eq!(profile.filters.len(), 6);

    for f in &profile.filters {
        assert!(f.enabled);
        assert!(f.freq_hz.is_finite() && (10.0..=24_000.0).contains(&f.freq_hz));
        assert!(f.gain_db.is_finite() && f.gain_db.abs() <= 24.0);
        assert!(f.q.is_finite() && (0.05..=20.0).contains(&f.q));
    }

    let expected = [
        (FilterType::LowShelf, 85.0, 2.2, 0.71),
        (FilterType::Peak, 240.0, -1.2, 1.2),
        (FilterType::Peak, 1800.0, 1.0, 1.6),
        (FilterType::Peak, 3600.0, -0.8, 2.4),
        (FilterType::Peak, 6200.0, 1.4, 2.0),
        (FilterType::HighShelf, 10500.0, 2.0, 0.71),
    ];
    for (actual, (ft, fc, gain, q)) in profile.filters.iter().zip(expected.iter()) {
        assert_eq!(actual.filter_type, *ft);
        assert!((actual.freq_hz - fc).abs() < 1e-6);
        assert!((actual.gain_db - gain).abs() < 1e-6);
        assert!((actual.q - q).abs() < 1e-6);
    }

    let preamp_db = compute_safe_preamp_db(&profile.filters, 48_000.0);
    let apo_text = serialize_apo_config(&EqConfig {
        preamp_db,
        filters: profile.filters.clone(),
    });
    let round_tripped = parse_autoeq_parametric(&profile.id, &profile.name, &apo_text)
        .expect("serialized JBL profile should round-trip through parse_autoeq_parametric");

    assert_eq!(round_tripped.filters.len(), profile.filters.len());
    for (rt, orig) in round_tripped.filters.iter().zip(profile.filters.iter()) {
        assert_eq!(rt.enabled, orig.enabled);
        assert_eq!(rt.filter_type, orig.filter_type);
        assert!((rt.freq_hz - orig.freq_hz).abs() < 0.1);
        assert!((rt.gain_db - orig.gain_db).abs() < 0.01);
        assert!((rt.q - orig.q).abs() < 0.01);
    }
}

#[test]
fn test_builtin_profiles_contains_jbl_and_flat() {
    let profiles = builtin_profiles();
    assert!(profiles.len() >= 2);

    let jbl = profiles
        .iter()
        .find(|p| p.id == "jbl-tune-520bt")
        .expect("builtin_profiles must include jbl-tune-520bt");
    assert_eq!(jbl, &default_jbl_520bt_profile());

    let flat = profiles
        .iter()
        .find(|p| p.id == "flat")
        .expect("builtin_profiles must include flat");
    assert!(flat.filters.is_empty(), "flat profile should have no filters");
}

#[test]
fn test_builtin_speaker_profile_is_valid_and_roundtrips() {
    let profiles = builtin_profiles();
    let speakers = profiles
        .iter()
        .find(|p| p.id == "laptop-speakers")
        .expect("builtin_profiles must include laptop-speakers");
    assert_eq!(speakers, &default_speaker_profile());
    assert_eq!(speakers.name, "Hoparlör (Laptop / Masaüstü)");
    assert_eq!(speakers.filters.len(), 5);

    let preamp_db = compute_safe_preamp_db(&speakers.filters, 48_000.0);
    let apo_text = serialize_apo_config(&EqConfig {
        preamp_db,
        filters: speakers.filters.clone(),
    });
    let round_tripped = parse_autoeq_parametric(&speakers.id, &speakers.name, &apo_text)
        .expect("serialized speaker profile should round-trip");
    assert_eq!(round_tripped.filters.len(), speakers.filters.len());
}
