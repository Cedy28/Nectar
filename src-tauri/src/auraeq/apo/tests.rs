use super::*;
use crate::auraeq::eq::{EqConfig, FilterType, ParametricFilter, serialize_apo_config};
use std::fs;
use tempfile::tempdir;

fn single_peak_config(gain_db: f64, preamp_db: f64) -> EqConfig {
    EqConfig {
        preamp_db,
        filters: vec![ParametricFilter {
            enabled: true,
            filter_type: FilterType::Peak,
            freq_hz: 1000.0,
            gain_db,
            q: 1.41,
        }],
    }
}

#[test]
fn test_detect_apo_missing_enters_dry_run() {
    let tmp = tempdir().unwrap();
    let missing_apo_dir = tmp.path().join("missing_apo_config");
    let active_path = tmp.path().join("program_data").join("auraeq_active.txt");

    let status = detect_apo_status(&missing_apo_dir, &active_path);

    assert_eq!(status.mode, ApoMode::DryRunMissingApo);
    assert!(!status.apo_installed);
    assert!(!status.include_present);
    assert_eq!(
        status.active_file_path,
        active_path.to_string_lossy().as_ref()
    );
    assert_eq!(status.last_write_epoch_ms, None);
    assert_eq!(status.writes_skipped_deadband, 0);

    // Ensure serde serialization uses camelCase fields for ApoStatus and snake_case for ApoMode.
    let json = serde_json::to_value(&status).unwrap();
    assert_eq!(json["mode"], "dry_run_missing_apo");
    assert_eq!(json["apoInstalled"], false);
    assert_eq!(json["includePresent"], false);
    assert!(json.get("activeFilePath").is_some());
    assert!(json.get("lastWriteEpochMs").is_some());
    assert_eq!(json["writesSkippedDeadband"], 0);
}

#[test]
fn test_detect_apo_present_checks_include_line() {
    let tmp = tempdir().unwrap();
    let apo_dir = tmp.path().join("apo_config");
    let data_dir = tmp.path().join("program_data");
    fs::create_dir_all(&apo_dir).unwrap();
    fs::create_dir_all(&data_dir).unwrap();

    let active_path = data_dir.join("auraeq_active.txt");
    let config_txt = apo_dir.join("config.txt");

    // Case 1: config.txt exists without Include line
    fs::write(&config_txt, "Preamp: 0.0 dB\n").unwrap();
    let status_without = detect_apo_status(&apo_dir, &active_path);
    assert_eq!(status_without.mode, ApoMode::Active);
    assert!(status_without.apo_installed);
    assert!(!status_without.include_present);

    // Case 2: config.txt has commented-out Include line and unrelated filename suffix
    fs::write(
        &config_txt,
        format!(
            "# Include: {}\ninclude: C:\\other\\not_auraeq_active.txt\n",
            active_path.display()
        ),
    )
    .unwrap();
    let status_commented = detect_apo_status(&apo_dir, &active_path);
    assert!(status_commented.apo_installed);
    assert!(!status_commented.include_present);

    // Case 3: config.txt has valid lowercase include line referencing exact path
    fs::write(
        &config_txt,
        format!("include: {}\n", active_path.display()),
    )
    .unwrap();
    let status_with = detect_apo_status(&apo_dir, &active_path);
    assert_eq!(status_with.mode, ApoMode::Active);
    assert!(status_with.apo_installed);
    assert!(status_with.include_present);
    // Probe must not leave stray files in data_dir.
    assert_eq!(fs::read_dir(&data_dir).unwrap().count(), 0);
}

#[test]
fn test_detect_apo_warns_on_default_preamp_and_example_include() {
    let tmp = tempdir().unwrap();
    let apo_dir = tmp.path().join("EqualizerAPO").join("config");
    let data_dir = tmp.path().join("AuraEQ");
    let active_path = data_dir.join("auraeq_active.txt");
    fs::create_dir_all(&apo_dir).unwrap();
    fs::create_dir_all(&data_dir).unwrap();

    fs::write(
        apo_dir.join("config.txt"),
        format!(
            "\u{feff}Preamp: -6 dB\r\nInclude: example.txt\r\nInclude: {}\r\n",
            active_path.display()
        ),
    )
    .unwrap();

    let status = detect_apo_status(&apo_dir, &active_path);
    assert!(status.include_present);
    assert_eq!(status.config_warnings.len(), 2);
    assert!(status.config_warnings.iter().any(|w| w.contains("Preamp")));
    assert!(status
        .config_warnings
        .iter()
        .any(|w| w.contains("example.txt")));
}

#[test]
fn test_detect_apo_no_warnings_when_defaults_commented_out() {
    let tmp = tempdir().unwrap();
    let apo_dir = tmp.path().join("EqualizerAPO").join("config");
    let data_dir = tmp.path().join("AuraEQ");
    let active_path = data_dir.join("auraeq_active.txt");
    fs::create_dir_all(&apo_dir).unwrap();
    fs::create_dir_all(&data_dir).unwrap();

    fs::write(
        apo_dir.join("config.txt"),
        format!(
            "# [AuraEQ disabled default] Preamp: -6 dB\n# [AuraEQ disabled default] Include: example.txt\nInclude: {}\n",
            active_path.display()
        ),
    )
    .unwrap();

    let status = detect_apo_status(&apo_dir, &active_path);
    assert!(status.include_present);
    assert!(status.config_warnings.is_empty());
}

#[test]
fn test_atomic_write_leaves_no_tmp_file_and_exact_content() {
    let tmp = tempdir().unwrap();
    let expected_dir = tmp.path().join("auraeq_data");
    let target_path = expected_dir.join("auraeq_active.txt");
    let config = single_peak_config(2.5, -3.0);
    let expected_content = serialize_apo_config(&config);

    let returned = atomic_write_eq(&target_path, &expected_dir, &config).unwrap();

    assert_eq!(returned, expected_content);
    assert_eq!(fs::read_to_string(&target_path).unwrap(), expected_content);

    let entries: Vec<String> = fs::read_dir(&expected_dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(entries, vec!["auraeq_active.txt".to_string()]);

    // Overwrite atomically with updated content.
    let updated = single_peak_config(-1.5, -0.5);
    let expected_updated = serialize_apo_config(&updated);
    let returned_updated = atomic_write_eq(&target_path, &expected_dir, &updated).unwrap();
    assert_eq!(returned_updated, expected_updated);
    assert_eq!(fs::read_to_string(&target_path).unwrap(), expected_updated);
}

#[test]
fn test_atomic_write_rejects_path_outside_expected_dir() {
    let tmp = tempdir().unwrap();
    let expected_dir = tmp.path().join("expected");
    let outside_dir = tmp.path().join("outside");
    fs::create_dir_all(&expected_dir).unwrap();
    fs::create_dir_all(&outside_dir).unwrap();

    let config = single_peak_config(1.0, -1.5);

    // 1. Traversal with ParentDir (`..`)
    let traversal = expected_dir.join("..").join("outside").join("evil.txt");
    let err1 = atomic_write_eq(&traversal, &expected_dir, &config).unwrap_err();
    assert!(matches!(err1, ApoError::InvalidPath(_)));
    assert!(!outside_dir.join("evil.txt").exists());

    // 2. Absolute path in a different directory
    let outside = outside_dir.join("auraeq_active.txt");
    let err2 = atomic_write_eq(&outside, &expected_dir, &config).unwrap_err();
    assert!(matches!(err2, ApoError::InvalidPath(_)));
    assert!(!outside.exists());

    // 3. Nested subdirectory inside expected_dir (parent != expected_dir)
    let nested_dir = expected_dir.join("nested");
    fs::create_dir_all(&nested_dir).unwrap();
    let nested = nested_dir.join("auraeq_active.txt");
    let err3 = atomic_write_eq(&nested, &expected_dir, &config).unwrap_err();
    assert!(matches!(err3, ApoError::InvalidPath(_)));
    assert!(!nested.exists());
}

#[test]
fn test_deadband_skips_tiny_delta_writes() {
    let tmp = tempdir().unwrap();
    let apo_dir = tmp.path().join("apo");
    let data_dir = tmp.path().join("data");
    fs::create_dir_all(&apo_dir).unwrap();
    fs::create_dir_all(&data_dir).unwrap();
    let active_path = data_dir.join("auraeq_active.txt");
    fs::write(
        apo_dir.join("config.txt"),
        format!("{}\n", ensure_static_include_snippet(&active_path)),
    )
    .unwrap();

    let mut controller = ApoController::new(apo_dir, active_path.clone());
    assert_eq!(controller.status().mode, ApoMode::Active);

    // Initial write succeeds.
    let base = single_peak_config(0.0, 0.0);
    assert!(controller.apply_if_changed(&base, false).unwrap());
    assert!(controller.status().last_write_epoch_ms.is_some());
    assert_eq!(controller.status().writes_skipped_deadband, 0);
    assert!(controller.last_serialized().is_some());

    // 0.15 dB change is skipped (< DEADBAND_DB = 0.25).
    let tiny = single_peak_config(0.15, 0.0);
    assert!(!controller.apply_if_changed(&tiny, false).unwrap());
    assert_eq!(controller.status().writes_skipped_deadband, 1);

    // 0.30 dB change is written (>= DEADBAND_DB = 0.25).
    let significant = single_peak_config(0.30, 0.0);
    assert!(controller.apply_if_changed(&significant, false).unwrap());
    assert_eq!(controller.status().writes_skipped_deadband, 1);
    assert_eq!(
        fs::read_to_string(&active_path).unwrap(),
        serialize_apo_config(&significant)
    );

    // force = true writes even with zero delta.
    assert!(controller.apply_if_changed(&significant, true).unwrap());
    assert_eq!(controller.status().writes_skipped_deadband, 1);
}

#[test]
fn test_plan_transition_steps_caps_at_three() {
    let sample_rate = 48_000.0;
    let from = single_peak_config(0.0, 0.0);

    // 0 -> 2.0 dB: delta <= 3.0 -> 1 step
    let to_small = single_peak_config(2.0, -2.5);
    let steps_small = plan_transition_steps(&from, &to_small, sample_rate);
    assert_eq!(steps_small.len(), 1);
    assert_eq!(steps_small.last().unwrap(), &to_small);

    // 0 -> 5.0 dB: 3.0 < delta <= 6.0 -> 2 steps
    let to_med = single_peak_config(5.0, -5.5);
    let steps_med = plan_transition_steps(&from, &to_med, sample_rate);
    assert_eq!(steps_med.len(), 2);
    assert_eq!(steps_med.last().unwrap(), &to_med);
    assert!(steps_med[0].filters[0].gain_db > 0.0 && steps_med[0].filters[0].gain_db < 5.0);

    // 0 -> 8.0 dB: delta > 6.0 -> 3 steps
    let to_large = single_peak_config(8.0, -8.5);
    let steps_large = plan_transition_steps(&from, &to_large, sample_rate);
    assert_eq!(steps_large.len(), 3);
    assert_eq!(steps_large.last().unwrap(), &to_large);
    assert!(
        steps_large[0].filters[0].gain_db < steps_large[1].filters[0].gain_db
            && steps_large[1].filters[0].gain_db < steps_large[2].filters[0].gain_db
    );
}

#[test]
fn test_ensure_static_include_snippet_format() {
    let path = Path::new(DEFAULT_ACTIVE_EQ_PATH);
    assert_eq!(
        ensure_static_include_snippet(path),
        r"Include: C:\ProgramData\AuraEQ\auraeq_active.txt"
    );
}

#[test]
fn test_detect_apo_handles_utf8_bom_include_line() {
    let tmp = tempdir().unwrap();
    let apo_dir = tmp.path().join("apo_bom");
    let data_dir = tmp.path().join("data_bom");
    fs::create_dir_all(&apo_dir).unwrap();
    fs::create_dir_all(&data_dir).unwrap();

    let active_path = data_dir.join("auraeq_active.txt");
    let content = format!("\u{feff}Include: {}\n", active_path.display());
    fs::write(apo_dir.join("config.txt"), content).unwrap();

    let status = detect_apo_status(&apo_dir, &active_path);
    assert_eq!(status.mode, ApoMode::Active);
    assert!(status.apo_installed);
    assert!(status.include_present);
}

#[test]
fn test_atomic_write_does_not_follow_or_clobber_preexisting_tmp() {
    let tmp = tempdir().unwrap();
    let expected_dir = tmp.path().join("expected");
    let outside_dir = tmp.path().join("outside");
    fs::create_dir_all(&expected_dir).unwrap();
    fs::create_dir_all(&outside_dir).unwrap();

    let target_path = expected_dir.join("auraeq_active.txt");
    let legacy_tmp = expected_dir.join("auraeq_active.txt.tmp");
    let sentinel = "DO_NOT_OVERWRITE";

    #[cfg(windows)]
    let outside_file = outside_dir.join("victim.txt");
    #[cfg(windows)]
    let symlink_created = {
        fs::write(&outside_file, sentinel).unwrap();
        std::os::windows::fs::symlink_file(&outside_file, &legacy_tmp).is_ok()
    };
    #[cfg(not(windows))]
    let symlink_created = false;

    if !symlink_created {
        fs::write(&legacy_tmp, sentinel).unwrap();
    }

    let config = single_peak_config(2.0, -2.5);
    let expected_content = serialize_apo_config(&config);
    let written = atomic_write_eq(&target_path, &expected_dir, &config).unwrap();

    assert_eq!(written, expected_content);
    assert_eq!(fs::read_to_string(&target_path).unwrap(), expected_content);

    #[cfg(windows)]
    if symlink_created {
        assert_eq!(fs::read_to_string(&outside_file).unwrap(), sentinel);
    } else {
        assert_eq!(fs::read_to_string(&legacy_tmp).unwrap(), sentinel);
    }
    #[cfg(not(windows))]
    assert_eq!(fs::read_to_string(&legacy_tmp).unwrap(), sentinel);

    // Only the target and the untouched pre-existing legacy .tmp should remain (no leaked unique .tmp).
    let entries: Vec<String> = fs::read_dir(&expected_dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(entries.len(), 2);
}
