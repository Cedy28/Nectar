use super::*;
use crate::auraeq::apo::{ApoController, ApoMode};
use crate::auraeq::dsp::{AdaptiveAnalysis, DISPLAY_BARS};
use crate::auraeq::eq::{EqMode, ISO_BANDS_HZ};
use crate::auraeq::store::AuraStore;
use ringbuf::traits::{Consumer, Observer, Producer, Split};
use ringbuf::HeapRb;
use tempfile::TempDir;

fn make_test_orchestrator() -> (TempDir, AudioOrchestrator) {
    let tmp = TempDir::new().expect("temp dir should be created");
    let apo_dir = tmp.path().join("apo_config");
    let active_dir = tmp.path().join("auraeq");
    std::fs::create_dir_all(&apo_dir).expect("apo dir");
    std::fs::create_dir_all(&active_dir).expect("active dir");
    std::fs::write(apo_dir.join("config.txt"), "Include: auraeq_active.txt\n").expect("config.txt");

    let store = AuraStore::open_in_memory().expect("in-memory store");
    let apo = ApoController::new(apo_dir, active_dir.join("auraeq_active.txt"));
    assert_eq!(apo.status().mode, ApoMode::Active);
    (tmp, AudioOrchestrator::new(store, apo))
}

#[test]
fn test_is_spotify_source_id_matches_desktop_and_store_variants() {
    assert!(is_spotify_source_id("Spotify.exe"));
    assert!(is_spotify_source_id("spotify.exe"));
    assert!(is_spotify_source_id(
        r"C:\Users\user\AppData\Roaming\Spotify\Spotify.exe"
    ));
    assert!(is_spotify_source_id(
        "SpotifyAB.SpotifyMusic_zpdnekdrzrea0!Spotify"
    ));
    assert!(is_spotify_source_id(
        "spotifyab.spotifymusic_zpdnekdrzrea0!Spotify"
    ));
    assert!(is_spotify_source_id("  Spotify.exe  "));

    assert!(!is_spotify_source_id("chrome.exe"));
    assert!(!is_spotify_source_id("Discord.exe"));
    assert!(!is_spotify_source_id(""));
    assert!(!is_spotify_source_id("   "));
    assert!(!is_spotify_source_id("notspotify.exe"));
    assert!(!is_spotify_source_id("my_spotify_clone.exe"));
}

#[test]
fn test_build_track_key_normalizes_whitespace_and_case() {
    let key1 = build_track_key("  Gülşen ", "Ruhumu Asla");
    let key2 = build_track_key("gülşen", "  ruhumu   asla  ");
    let key3 = build_track_key("GÜLŞEN", "RUHUMU\tASLA");

    assert!(!key1.is_empty());
    assert_eq!(key1, key2);
    assert_eq!(key2, key3);
    assert_eq!(key1, key1.trim());
    assert!(key1.contains("gülşen"));
    assert!(key1.contains("ruhumu asla"));
    assert_ne!(
        build_track_key("Artist A", "Track One"),
        build_track_key("Artist A", "Track Two")
    );
}

#[test]
fn test_ringbuf_drops_gracefully_on_overflow_without_panicking() {
    assert_eq!(RINGBUF_CAPACITY, 16_384);
    let rb = HeapRb::<f32>::new(RINGBUF_CAPACITY);
    let (mut prod, mut cons) = rb.split();

    let mut dropped = 0usize;
    for i in 0..(RINGBUF_CAPACITY + 2_048) {
        if prod.try_push(i as f32).is_err() {
            dropped += 1;
        }
    }

    assert_eq!(dropped, 2_048);
    assert_eq!(cons.occupied_len(), RINGBUF_CAPACITY);
    assert_eq!(cons.try_pop(), Some(0.0));
}

#[test]
fn test_orchestrator_applies_cached_eq_on_track_change_and_respects_bypass() {
    let (_tmp, mut orch) = make_test_orchestrator();

    // First track arrives uncached while playing.
    let changed = orch
        .handle_smtc_update(true, true, "Daft Punk".into(), "Instant Crush".into())
        .expect("smtc update should succeed");
    assert!(changed);
    assert!(orch.take_pending_dsp_reset());
    assert_eq!(orch.snapshot().track.analysis_state, AnalysisState::Analyzing);

    // Adaptive analysis settles and persists to SQLite.
    let settled = AdaptiveAnalysis {
        band_gains_db: [1.5, 1.0, 0.5, 0.0, -0.5, 0.0, 0.8, 1.2, 0.5, 0.2],
        crest_factor_db: 9.5,
        frames_analyzed: 117,
        settled: true,
    };
    orch.apply_adaptive_analysis(&settled)
        .expect("apply analysis");
    assert_eq!(orch.snapshot().track.analysis_state, AnalysisState::Settled);

    // User adds offset and saves for track.
    let mut offsets = [0.0; 10];
    offsets[0] = 2.0;
    orch.set_user_offsets(offsets, true);
    orch.apply_pending_eq(true).expect("flush eq");

    // Switch to a second track -> resets offsets and adaptive gains.
    let changed2 = orch
        .handle_smtc_update(true, true, "Other Artist".into(), "Other Song".into())
        .expect("second track");
    assert!(changed2);
    assert_eq!(orch.snapshot().adaptive_gains_db, [0.0; 10]);
    assert_eq!(orch.snapshot().user_offsets_db, [0.0; 10]);

    // Switch back to the first track -> loaded from SQLite cache immediately!
    let changed3 = orch
        .handle_smtc_update(true, true, "Daft Punk".into(), "Instant Crush".into())
        .expect("back to cached track");
    assert!(changed3);
    let snap = orch.snapshot();
    assert_eq!(snap.track.analysis_state, AnalysisState::Cached);
    assert_eq!(snap.adaptive_gains_db, settled.band_gains_db);
    assert_eq!(snap.user_offsets_db[0], 2.0);
    assert_eq!(snap.track.crest_factor_db, Some(9.5));
    assert_eq!(snap.bands.len(), ISO_BANDS_HZ.len());

    // Bypass produces flat 0 dB preamp and zero filters in APO output.
    let bypass_snap = orch.set_eq_mode(EqMode::Bypass);
    assert_eq!(bypass_snap.mode, EqMode::Bypass);
    assert_eq!(bypass_snap.preamp_db, 0.0);
    assert!(
        orch.last_serialized_apo()
            .expect("serialized apo")
            .contains("Preamp: 0.00 dB")
    );
    assert!(
        !orch
            .last_serialized_apo()
            .expect("serialized apo")
            .contains("Filter 1:")
    );
}

#[test]
fn test_capture_sleeps_when_tray_only_and_track_settled() {
    // Paused -> always Sleeping regardless of UI/cache/settled flags
    assert_eq!(
        decide_capture_power_state(false, true, false, false),
        CapturePowerState::Sleeping
    );
    assert_eq!(
        decide_capture_power_state(false, false, false, false),
        CapturePowerState::Sleeping
    );

    // Playing + UI hidden + cached -> Sleeping
    assert_eq!(
        decide_capture_power_state(true, false, true, false),
        CapturePowerState::Sleeping
    );

    // Playing + UI hidden + settled -> Sleeping
    assert_eq!(
        decide_capture_power_state(true, false, false, true),
        CapturePowerState::Sleeping
    );

    // Playing + UI hidden + uncached & unsettled -> Active
    assert_eq!(
        decide_capture_power_state(true, false, false, false),
        CapturePowerState::Active
    );

    // Playing + UI visible -> Active regardless of cache/settled
    assert_eq!(
        decide_capture_power_state(true, true, true, true),
        CapturePowerState::Active
    );
    assert_eq!(
        decide_capture_power_state(true, true, false, false),
        CapturePowerState::Active
    );
}

#[test]
fn test_raw_spectrum_packet_is_exact_256_bytes() {
    assert_eq!(SPECTRUM_PACKET_BYTES, 256);
    let mut bars = [0.5_f32; DISPLAY_BARS];
    bars[0] = f32::NAN;
    bars[1] = f32::INFINITY;
    bars[2] = f32::NEG_INFINITY;
    bars[3] = -0.75;
    bars[4] = 1.8;
    bars[5] = 0.25;

    let bytes = pack_spectrum_bars(&bars);
    assert_eq!(bytes.len(), 256);

    let read_f32 = |idx: usize| -> f32 {
        let off = idx * 4;
        f32::from_le_bytes([bytes[off], bytes[off + 1], bytes[off + 2], bytes[off + 3]])
    };

    assert_eq!(read_f32(0), 0.0);
    assert_eq!(read_f32(1), 0.0);
    assert_eq!(read_f32(2), 0.0);
    assert_eq!(read_f32(3), 0.0);
    assert_eq!(read_f32(4), 1.0);
    assert!((read_f32(5) - 0.25).abs() < 1e-6);
    assert!((read_f32(63) - 0.5).abs() < 1e-6);
}

#[test]
fn test_import_autoeq_rejects_invalid_names_and_accepts_valid_profile() {
    let (_tmp, mut orch) = make_test_orchestrator();
    let sample = "Preamp: -3.0 dB\nFilter 1: ON PK Fc 100 Hz Gain 2.0 dB Q 1.0\n";

    assert!(orch.import_autoeq_file("".into(), sample.into()).is_err());
    assert!(orch.import_autoeq_file("   ".into(), sample.into()).is_err());
    assert!(
        orch.import_autoeq_file("a/b".into(), sample.into())
            .is_err()
    );
    assert!(
        orch.import_autoeq_file(r"a\b".into(), sample.into())
            .is_err()
    );
    assert!(
        orch.import_autoeq_file("../evil".into(), sample.into())
            .is_err()
    );
    assert!(
        orch.import_autoeq_file("bad\0name".into(), sample.into())
            .is_err()
    );
    assert!(
        orch.import_autoeq_file("x".repeat(101), sample.into())
            .is_err()
    );
    assert!(
        orch.import_autoeq_file("!!!".into(), sample.into())
            .is_err()
    );

    let dto = orch
        .import_autoeq_file("Sony WH-1000XM4".into(), sample.into())
        .expect("valid profile should import");
    assert_eq!(dto.id, "custom-sony-wh-1000xm4");
    assert_eq!(dto.name, "Sony WH-1000XM4");
    assert!(
        orch.snapshot()
            .headphones
            .iter()
            .any(|h| h.id == "custom-sony-wh-1000xm4")
    );

    // Custom imports must never shadow built-in headphone profile IDs.
    let flat_dto = orch
        .import_autoeq_file("Flat".into(), sample.into())
        .expect("custom Flat should import with prefix");
    assert_eq!(flat_dto.id, "custom-flat");
    let jbl_dto = orch
        .import_autoeq_file("JBL Tune 520BT".into(), sample.into())
        .expect("custom JBL should import with prefix");
    assert_eq!(jbl_dto.id, "custom-jbl-tune-520bt");
    let snap = orch.snapshot();
    assert!(snap.headphones.iter().any(|h| h.id == "flat"));
    assert!(snap.headphones.iter().any(|h| h.id == "jbl-tune-520bt"));
    assert!(snap.headphones.iter().any(|h| h.id == "custom-flat"));
    assert!(snap.headphones.iter().any(|h| h.id == "custom-jbl-tune-520bt"));
    assert_eq!(
        snap.headphones
            .iter()
            .find(|h| h.id == "flat")
            .expect("built-in flat must remain")
            .source,
        "AuraEQ Built-in"
    );
}

#[test]
fn test_snapshot_serializes_exact_camelcase_keys() {
    let (_tmp, orch) = make_test_orchestrator();
    let json = serde_json::to_value(orch.snapshot()).expect("snapshot json");

    for key in [
        "mode",
        "soundProfile",
        "track",
        "apo",
        "activeHeadphoneId",
        "headphones",
        "preampDb",
        "adaptiveGainsDb",
        "userOffsetsDb",
        "bands",
    ] {
        assert!(json.get(key).is_some(), "missing top-level key `{key}`");
    }

    let track = json.get("track").expect("track");
    for key in [
        "trackKey",
        "title",
        "artist",
        "isPlaying",
        "spotifyConnected",
        "analysisState",
        "crestFactorDb",
    ] {
        assert!(track.get(key).is_some(), "missing track key `{key}`");
    }

    let apo = json.get("apo").expect("apo");
    for key in [
        "mode",
        "apoInstalled",
        "includePresent",
        "activeFilePath",
        "lastWriteEpochMs",
        "writesSkippedDeadband",
        "configWarnings",
    ] {
        assert!(apo.get(key).is_some(), "missing apo key `{key}`");
    }

    let band = &json.get("bands").expect("bands")[0];
    for key in [
        "freqHz",
        "label",
        "adaptiveDb",
        "userOffsetDb",
        "headphoneDb",
    ] {
        assert!(band.get(key).is_some(), "missing band key `{key}`");
    }
}

#[test]
fn test_apply_adaptive_analysis_preserves_cached_settled_and_manual_eq() {
    let (_tmp, mut orch) = make_test_orchestrator();

    // Seed an initial track and let it settle.
    orch.handle_smtc_update(true, true, "Artist".into(), "Track".into())
        .expect("smtc update");
    assert!(orch.take_pending_dsp_reset());
    let original = AdaptiveAnalysis {
        band_gains_db: [1.5, 1.0, 0.5, 0.0, -0.5, 0.0, 0.8, 1.2, 0.5, 0.2],
        crest_factor_db: 9.5,
        frames_analyzed: 117,
        settled: true,
    };
    orch.apply_adaptive_analysis(&original).expect("settle");
    assert_eq!(orch.snapshot().track.analysis_state, AnalysisState::Settled);

    // Subsequent adaptive updates while Settled must NOT overwrite EQ or crest factor.
    let rogue = AdaptiveAnalysis {
        band_gains_db: [-3.5; 10],
        crest_factor_db: 2.0,
        frames_analyzed: 200,
        settled: true,
    };
    assert!(!orch.apply_adaptive_analysis(&rogue).expect("ignored when settled"));
    assert_eq!(orch.snapshot().adaptive_gains_db, original.band_gains_db);
    assert_eq!(orch.snapshot().track.crest_factor_db, Some(9.5));

    // Switch away and back so the track loads as Cached.
    orch.handle_smtc_update(true, true, "Other".into(), "Song".into())
        .expect("switch away");
    orch.handle_smtc_update(true, true, "Artist".into(), "Track".into())
        .expect("switch back");
    assert_eq!(orch.snapshot().track.analysis_state, AnalysisState::Cached);

    // Adaptive updates while Cached must NOT flip state or overwrite gains/crest/SQLite.
    assert!(!orch.apply_adaptive_analysis(&rogue).expect("ignored when cached"));
    let snap = orch.snapshot();
    assert_eq!(snap.track.analysis_state, AnalysisState::Cached);
    assert_eq!(snap.adaptive_gains_db, original.band_gains_db);
    assert_eq!(snap.track.crest_factor_db, Some(9.5));

    // On an uncached track in Manual mode, adaptive analysis must NOT overwrite gains.
    orch.set_eq_mode(EqMode::Manual);
    orch.handle_smtc_update(true, true, "New".into(), "Manual Track".into())
        .expect("uncached track");
    assert!(!orch.apply_adaptive_analysis(&rogue).expect("ignored in manual"));
    assert_eq!(orch.snapshot().adaptive_gains_db, [0.0; 10]);
}

#[test]
fn test_should_respawn_capture_after_unexpected_exit_with_backoff() {
    let backoff = Duration::from_secs(1);
    assert!(!should_respawn_capture(false, false, Duration::from_millis(500), backoff));
    assert!(should_respawn_capture(false, false, Duration::from_secs(1), backoff));
    assert!(!should_respawn_capture(true, false, Duration::from_secs(5), backoff));
    assert!(!should_respawn_capture(true, true, Duration::from_millis(500), backoff));
    assert!(should_respawn_capture(true, true, Duration::from_secs(1), backoff));
}

#[test]
fn test_app_state_shutdown_workers_wakes_and_joins_smtc_promptly() {
    let (_tmp, orch) = make_test_orchestrator();
    let state = AppState::new(orch);
    let started = Instant::now();
    state.start_background_workers();
    std::thread::sleep(Duration::from_millis(50));
    state.shutdown_workers();
    assert!(started.elapsed() < Duration::from_millis(900));
    assert!(state.is_quitting());
    assert_eq!(state.worker_count(), 0);
}

#[test]
fn test_apply_adaptive_analysis_discards_stale_frame_while_pending_reset() {
    let (_tmp, mut orch) = make_test_orchestrator();
    orch.handle_smtc_update(true, true, "Artist".into(), "New Track".into())
        .expect("smtc update");

    // Pending DSP reset has NOT been consumed yet by the supervisor.
    let stale = AdaptiveAnalysis {
        band_gains_db: [3.5; 10],
        crest_factor_db: 7.0,
        frames_analyzed: 120,
        settled: true,
    };
    let applied = orch
        .apply_adaptive_analysis(&stale)
        .expect("stale frame should not error");
    assert!(!applied, "stale frame arriving before reset must be discarded");
    let snap = orch.snapshot();
    assert_eq!(snap.adaptive_gains_db, [0.0; 10]);
    assert_eq!(snap.track.analysis_state, AnalysisState::Analyzing);
    assert_eq!(snap.track.crest_factor_db, None);

    // Once DSP reset is consumed, adaptive analysis applies normally.
    assert!(orch.take_pending_dsp_reset());
    let plan = orch
        .plan_adaptive_analysis(&stale)
        .expect("post-reset adaptive settle should succeed");
    assert!(plan.settled);
    assert_eq!(orch.snapshot().track.analysis_state, AnalysisState::Settled);
}

#[test]
fn test_plan_adaptive_analysis_uses_transition_steps_for_large_delta() {
    let (_tmp, mut orch) = make_test_orchestrator();
    orch.handle_smtc_update(true, true, "Artist".into(), "Big Jump".into())
        .expect("smtc update");
    assert!(orch.take_pending_dsp_reset());

    // Delta of +3.5 dB (> 3.0 dB threshold) must produce multi-step transition plan.
    let settle = AdaptiveAnalysis {
        band_gains_db: [3.5, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0],
        crest_factor_db: 8.0,
        frames_analyzed: 120,
        settled: true,
    };
    let plan = orch
        .plan_adaptive_analysis(&settle)
        .expect("plan adaptive analysis");
    assert!(plan.settled);
    assert!(plan.applied);
    assert!(
        plan.steps.len() >= 2 && plan.steps.len() <= 3,
        "expected 2-3 transition steps for >3.0 dB delta, got {}",
        plan.steps.len()
    );

    // Applying each step writes cleanly against the expected track key.
    for step in &plan.steps {
        let wrote = orch
            .apply_transition_step(step, &plan.track_key)
            .expect("apply transition step");
        assert!(wrote);
    }
    assert!(orch.last_serialized_apo().is_some());
}

#[test]
fn test_app_state_snapshot_notifier_fires_without_deadlock() {
    let (_tmp, orch) = make_test_orchestrator();
    let state = AppState::new(orch);
    let hits = Arc::new(AtomicU64::new(0));
    let hits_clone = Arc::clone(&hits);
    state.set_snapshot_notifier(move || {
        hits_clone.fetch_add(1, Ordering::AcqRel);
    });
    state.notify_snapshot_changed();
    state.notify_snapshot_changed();
    assert_eq!(hits.load(Ordering::Acquire), 2);
}

#[test]
fn test_eq_auto_bypasses_when_spotify_disconnects_and_restores_on_connect() {
    let (_tmp, mut orch) = make_test_orchestrator();

    // Spotify connected with a track -> filters active in APO output.
    orch.handle_smtc_update(true, true, "Gülşen".into(), "Ruhumu Asla".into())
        .expect("connect spotify");
    let active_apo = orch.last_serialized_apo().expect("active apo").to_string();
    assert!(active_apo.contains("Filter 1:"), "expected active filters when connected: {active_apo}");

    // Spotify disconnects -> EQ automatically bypasses to flat Preamp: 0.00 dB.
    orch.handle_smtc_update(false, false, String::new(), String::new())
        .expect("disconnect spotify");
    let bypassed_apo = orch.last_serialized_apo().expect("bypassed apo").to_string();
    assert!(bypassed_apo.contains("Preamp: 0.00 dB"), "expected 0 dB preamp when disconnected: {bypassed_apo}");
    assert!(!bypassed_apo.contains("Filter 1:"), "expected no filters when disconnected: {bypassed_apo}");

    // Even switching mode while disconnected keeps EQ bypassed until Spotify reconnects.
    let _ = orch.set_eq_mode(EqMode::Smart);
    let still_bypassed = orch.last_serialized_apo().expect("still bypassed apo");
    assert!(!still_bypassed.contains("Filter 1:"));

    // Spotify reconnects -> filters restore automatically.
    orch.handle_smtc_update(true, true, "Gülşen".into(), "Ruhumu Asla".into())
        .expect("reconnect spotify");
    let restored_apo = orch.last_serialized_apo().expect("restored apo");
    assert!(restored_apo.contains("Filter 1:"), "expected filters restored on reconnect: {restored_apo}");
}

#[test]
fn test_shutdown_workers_resets_apo_to_flat_bypass() {
    let (_tmp, mut orch) = make_test_orchestrator();
    orch.handle_smtc_update(true, true, "Artist".into(), "Track".into())
        .expect("connect spotify");
    assert!(orch.last_serialized_apo().expect("active apo").contains("Filter 1:"));

    let state = AppState::new(orch);
    state.shutdown_workers();
    assert!(state.is_quitting(), "shutdown_workers must mark state as quitting");

    let guard = state.orchestrator.lock().expect("lock orchestrator");
    let after_shutdown = guard.last_serialized_apo().expect("shutdown apo");
    assert!(
        after_shutdown.contains("Preamp: 0.00 dB"),
        "expected 0 dB preamp after shutdown: {after_shutdown}"
    );
    assert!(
        !after_shutdown.contains("Filter 1:"),
        "expected no filters after shutdown: {after_shutdown}"
    );
}

#[test]
fn test_spotify_auto_exit_tracker_respects_seen_and_grace_period() {
    let grace = Duration::from_secs(SPOTIFY_CLOSE_EXIT_GRACE_SECS);
    let mut tracker = SpotifyAutoExitTracker::new(grace);
    let t0 = Instant::now();

    // Never exits if Spotify was never seen yet.
    assert!(!tracker.update(false, t0));
    assert!(!tracker.update(false, t0 + grace + Duration::from_secs(60)));

    // Spotify opens.
    assert!(!tracker.update(true, t0 + Duration::from_secs(100)));

    // Spotify closes: timer starts, does not exit before grace expires.
    let close_t = t0 + Duration::from_secs(110);
    assert!(!tracker.update(false, close_t));
    assert!(!tracker.update(false, close_t + Duration::from_secs(SPOTIFY_CLOSE_EXIT_GRACE_SECS - 1)));

    // Reconnecting resets the timer.
    assert!(!tracker.update(true, close_t + Duration::from_secs(SPOTIFY_CLOSE_EXIT_GRACE_SECS)));

    // Closing again waits the full grace period, then signals exit.
    let close_t2 = close_t + Duration::from_secs(20);
    assert!(!tracker.update(false, close_t2));
    assert!(tracker.update(false, close_t2 + grace));
}

#[test]
fn test_reanalyze_current_track_clears_cached_adaptive_and_keeps_user_offsets() {
    let (_tmp, mut orch) = make_test_orchestrator();
    orch.handle_smtc_update(true, true, "İzel".into(), "Gurur".into())
        .expect("connect track");
    assert!(orch.take_pending_dsp_reset());

    // Settle adaptive analysis and save a user offset.
    let settle = AdaptiveAnalysis {
        band_gains_db: [2.0; 10],
        crest_factor_db: 9.5,
        frames_analyzed: 120,
        settled: true,
    };
    let _ = orch.plan_adaptive_analysis(&settle).expect("settle");
    let mut offsets = [0.0; 10];
    offsets[0] = 1.5;
    orch.set_user_offsets(offsets, true);

    let snap = orch.reanalyze_current_track();
    assert_eq!(snap.adaptive_gains_db, [0.0; 10]);
    assert_eq!(snap.user_offsets_db[0], 1.5);
    assert_eq!(snap.track.analysis_state, AnalysisState::Analyzing);
    assert_eq!(snap.track.crest_factor_db, None);
    assert!(orch.take_pending_dsp_reset());
}

#[test]
fn test_set_sound_profile_persists_and_triggers_reanalysis() {
    let (_tmp, mut orch) = make_test_orchestrator();
    orch.handle_smtc_update(true, true, "Artist".into(), "Song".into())
        .expect("connect track");
    assert!(orch.take_pending_dsp_reset());

    let snap = orch.set_sound_profile(SoundProfile::Warm);
    assert_eq!(snap.sound_profile, SoundProfile::Warm);
    assert_eq!(snap.track.analysis_state, AnalysisState::Analyzing);
    assert!(orch.take_pending_dsp_reset());
}
