//! Audio orchestration, Windows SMTC Spotify watcher, WASAPI Process Loopback capture,
//! and lock-free `ringbuf` -> DSP -> Tauri raw `Channel` pipeline.

pub mod capture;
pub mod smtc;

pub use capture::{find_spotify_pid, start_process_loopback};
pub use smtc::start_smtc_watcher;

use crate::auraeq::apo::{
    plan_transition_steps, ApoController, ApoError, ApoStatus, STEP_INTERVAL_MS,
};
use crate::auraeq::autoeq::{
    builtin_profiles, default_jbl_520bt_profile, parse_autoeq_parametric, HeadphoneProfile,
};
use crate::auraeq::dsp::{
    AdaptiveAnalysis, DspEngine, LocalFlatAnalyzer, SoundProfile, TrackAnalyzer, DISPLAY_BARS,
    FFT_SIZE,
};
use crate::auraeq::eq::{
    combine_layers, combined_response_db, EqConfig, EqMode, ADAPTIVE_CLAMP_DB, ISO_BANDS_HZ,
};
use crate::auraeq::store::{AppPrefs, AuraStore, TrackRecord};
use ringbuf::traits::{Consumer, Split};
use ringbuf::HeapRb;
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tauri::ipc::{Channel, InvokeResponseBody};
use thiserror::Error;

/// Fixed lock-free SPSC ring buffer capacity (`16,384` `f32` samples = `64 KB`).
pub const RINGBUF_CAPACITY: usize = 16_384;

/// Fixed raw binary spectrum frame length (`64` `f32` LE bars = `256` bytes).
pub const SPECTRUM_PACKET_BYTES: usize = DISPLAY_BARS * 4;

/// Grace period after Spotify closes before AuraEQ exits automatically.
pub const SPOTIFY_CLOSE_EXIT_GRACE_SECS: u64 = 10;

/// Pure state tracker deciding when AuraEQ should exit after Spotify closes.
#[derive(Clone, Debug)]
pub struct SpotifyAutoExitTracker {
    seen_spotify: bool,
    disconnected_since: Option<Instant>,
    grace: Duration,
}

impl SpotifyAutoExitTracker {
    pub fn new(grace: Duration) -> Self {
        Self {
            seen_spotify: false,
            disconnected_since: None,
            grace,
        }
    }

    /// Returns `true` only after Spotify has been observed alive at least once and has
    /// then remained closed for at least `self.grace`.
    pub fn update(&mut self, spotify_alive: bool, now: Instant) -> bool {
        if spotify_alive {
            self.seen_spotify = true;
            self.disconnected_since = None;
            return false;
        }
        if !self.seen_spotify {
            return false;
        }
        let since = *self.disconnected_since.get_or_insert(now);
        now.saturating_duration_since(since) >= self.grace
    }
}

pub type ExitNotifier = Arc<dyn Fn() + Send + Sync>;

const DEFAULT_SAMPLE_RATE_HZ: f32 = 48_000.0;
const FFT_HOP_SIZE: usize = FFT_SIZE / 2;
const SPECTRUM_INTERVAL: Duration = Duration::from_millis(33); // ~30 FPS
const MAX_PROFILE_NAME_LEN: usize = 100;
const ISO_BAND_LABELS: [&str; 10] = ["31", "62", "125", "250", "500", "1k", "2k", "4k", "8k", "16k"];

#[derive(Error, Debug)]
pub enum AudioError {
    #[error("invalid process ID: {0}")]
    InvalidPid(u32),
    #[error("WASAPI process loopback error: {0}")]
    Capture(String),
    #[error("process loopback capture is only supported on Windows")]
    UnsupportedPlatform,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CapturePowerState {
    Active,
    Sleeping,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AnalysisState {
    Idle,
    Analyzing,
    Settled,
    Cached,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EqBand {
    pub freq_hz: f64,
    pub label: String,
    pub adaptive_db: f64,
    pub user_offset_db: f64,
    pub headphone_db: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TrackState {
    pub track_key: Option<String>,
    pub title: String,
    pub artist: String,
    pub is_playing: bool,
    pub spotify_connected: bool,
    pub analysis_state: AnalysisState,
    pub crest_factor_db: Option<f64>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HeadphoneProfileDto {
    pub id: String,
    pub name: String,
    pub source: String,
    pub target: String,
}

impl From<&HeadphoneProfile> for HeadphoneProfileDto {
    fn from(profile: &HeadphoneProfile) -> Self {
        Self {
            id: profile.id.clone(),
            name: profile.name.clone(),
            source: profile.source.clone(),
            target: profile.target.clone(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AuraEqSnapshot {
    pub mode: EqMode,
    pub sound_profile: SoundProfile,
    pub track: TrackState,
    pub apo: ApoStatus,
    pub active_headphone_id: String,
    pub headphones: Vec<HeadphoneProfileDto>,
    pub preamp_db: f64,
    pub adaptive_gains_db: [f64; 10],
    pub user_offsets_db: [f64; 10],
    pub bands: Vec<EqBand>,
}

/// Decides whether the WASAPI loopback capture & FFT engine should stay active or sleep.
pub fn decide_capture_power_state(
    spotify_playing: bool,
    ui_visible: bool,
    track_cached: bool,
    analysis_settled: bool,
) -> CapturePowerState {
    if !spotify_playing {
        return CapturePowerState::Sleeping;
    }
    if ui_visible {
        return CapturePowerState::Active;
    }
    if track_cached || analysis_settled {
        CapturePowerState::Sleeping
    } else {
        CapturePowerState::Active
    }
}

fn normalize_key_part(raw: &str) -> String {
    raw.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

/// Builds a deterministic lowercase, whitespace-normalized track cache key.
pub fn build_track_key(artist: &str, title: &str) -> String {
    let a = normalize_key_part(artist);
    let t = normalize_key_part(title);
    if a.is_empty() && t.is_empty() {
        String::new()
    } else {
        format!("{a}::{t}")
    }
}

/// Returns `true` only when the SMTC `SourceAppUserModelId` belongs to Spotify
/// (Desktop `.exe` or Microsoft Store / MSIX package).
pub fn is_spotify_source_id(source_app_user_model_id: &str) -> bool {
    let lower = source_app_user_model_id.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return false;
    }
    lower == "spotify.exe"
        || lower == "spotify"
        || lower.ends_with("\\spotify.exe")
        || lower.ends_with("/spotify.exe")
        || lower.starts_with("spotifyab.spotifymusic_")
        || lower == "spotifyab.spotifymusic"
}

/// Packs 64 normalized spectrum bar values into exactly `256` little-endian bytes,
/// sanitizing non-finite values (`NaN`, `±Inf`) to `0.0` and clamping finite values to `[0.0, 1.0]`.
pub fn pack_spectrum_bars(bars: &[f32; DISPLAY_BARS]) -> Vec<u8> {
    let mut out = Vec::with_capacity(SPECTRUM_PACKET_BYTES);
    for &bar in bars {
        let safe = if bar.is_finite() {
            bar.clamp(0.0, 1.0)
        } else {
            0.0
        };
        out.extend_from_slice(&safe.to_le_bytes());
    }
    out
}

fn now_epoch_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn validate_and_slugify_profile_name(raw_name: &str) -> Result<(String, String), String> {
    let name = raw_name.trim();
    if name.is_empty() {
        return Err("Profile name must not be empty".to_string());
    }
    if name.chars().count() > MAX_PROFILE_NAME_LEN {
        return Err(format!(
            "Profile name must not exceed {MAX_PROFILE_NAME_LEN} characters"
        ));
    }
    if name.contains('/') || name.contains('\\') || name.contains("..") {
        return Err("Profile name must not contain path separators or '..'".to_string());
    }
    if name.chars().any(|c| c.is_control()) {
        return Err("Profile name must not contain control characters".to_string());
    }

    let mut slug = String::with_capacity(name.len());
    let mut prev_dash = false;
    for ch in name.chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if (ch == '-' || ch == '_' || ch == ' ' || ch == '.') && !prev_dash && !slug.is_empty()
        {
            slug.push('-');
            prev_dash = true;
        }
    }
    let slug = slug.trim_matches('-').to_string();
    if slug.is_empty() || slug.contains("..") {
        return Err("Profile name must contain at least one letter or digit".to_string());
    }
    Ok((format!("custom-{slug}"), name.to_string()))
}

fn sanitize_offsets(offsets: [f64; 10]) -> [f64; 10] {
    let mut out = [0.0; 10];
    for i in 0..10 {
        out[i] = if offsets[i].is_finite() {
            offsets[i].clamp(-12.0, 12.0)
        } else {
            0.0
        };
    }
    out
}

/// Outcome of applying an adaptive DSP update, including any discrete transition steps
/// required when post-analysis settle exceeds the `3.0 dB` single-step threshold.
#[derive(Clone, Debug, PartialEq)]
pub struct AdaptiveStepPlan {
    pub applied: bool,
    pub settled: bool,
    pub steps: Vec<EqConfig>,
    pub track_key: Option<String>,
}

/// Core testable orchestrator combining SQLite track cache, AutoEQ profiles, DSP state,
/// and Equalizer APO atomic writes.
pub struct AudioOrchestrator {
    store: AuraStore,
    apo: ApoController,
    headphones: Vec<HeadphoneProfile>,
    active_headphone_id: String,
    mode: EqMode,
    sound_profile: SoundProfile,
    track: TrackState,
    adaptive_gains_db: [f64; 10],
    user_offsets_db: [f64; 10],
    ui_visible: bool,
    track_cached: bool,
    analysis_settled: bool,
    pending_dsp_reset: bool,
    analyzer: Box<dyn TrackAnalyzer>,
    current_eq: EqConfig,
}

impl AudioOrchestrator {
    pub fn new(store: AuraStore, apo: ApoController) -> Self {
        let mut headphones = builtin_profiles();
        if let Ok(custom) = store.list_custom_headphones() {
            for profile in custom {
                if let Some(existing) = headphones.iter_mut().find(|h| h.id == profile.id) {
                    *existing = profile;
                } else {
                    headphones.push(profile);
                }
            }
        }

        let prefs = store.get_prefs().unwrap_or_default();
        let active_headphone_id = if headphones.iter().any(|h| h.id == prefs.active_headphone_id) {
            prefs.active_headphone_id
        } else {
            default_jbl_520bt_profile().id
        };

        let mut orchestrator = Self {
            store,
            apo,
            headphones,
            active_headphone_id,
            mode: prefs.eq_mode,
            sound_profile: prefs.sound_profile,
            track: TrackState {
                track_key: None,
                title: String::new(),
                artist: String::new(),
                is_playing: false,
                spotify_connected: false,
                analysis_state: AnalysisState::Idle,
                crest_factor_db: None,
            },
            adaptive_gains_db: [0.0; 10],
            user_offsets_db: [0.0; 10],
            ui_visible: true,
            track_cached: false,
            analysis_settled: false,
            pending_dsp_reset: false,
            analyzer: Box::new(LocalFlatAnalyzer),
            current_eq: EqConfig {
                preamp_db: 0.0,
                filters: Vec::new(),
            },
        };
        orchestrator.recompute_eq();
        orchestrator
    }

    fn active_headphone(&self) -> &HeadphoneProfile {
        self.headphones
            .iter()
            .find(|h| h.id == self.active_headphone_id)
            .unwrap_or(&self.headphones[0])
    }

    fn recompute_eq(&mut self) {
        let effective_mode = if self.track.spotify_connected {
            self.mode
        } else {
            EqMode::Bypass
        };
        let filters = &self.active_headphone().filters;
        self.current_eq = combine_layers(
            filters,
            &self.adaptive_gains_db,
            &self.user_offsets_db,
            effective_mode,
        );
    }

    /// Forces Equalizer APO to a flat `Preamp: 0.00 dB` bypass on application exit.
    pub fn apply_shutdown_bypass(&mut self) -> Result<bool, ApoError> {
        self.current_eq = crate::auraeq::eq::EqConfig {
            preamp_db: 0.0,
            filters: Vec::new(),
        };
        self.apo.apply_if_changed(&self.current_eq, true)
    }

    /// Applies the current `EqConfig` to Equalizer APO (enforcing the deadband unless `force`).
    pub fn apply_pending_eq(&mut self, force: bool) -> Result<bool, ApoError> {
        self.recompute_eq();
        self.apo.apply_if_changed(&self.current_eq, force)
    }

    /// Returns the last serialized APO config string (for diagnostics and Dry-Run verification).
    pub fn last_serialized_apo(&self) -> Option<&str> {
        self.apo.last_serialized()
    }

    /// Updates track metadata and playback status from SMTC. Returns `true` if the active
    /// track changed (indicating DSP buffers should be reset).
    pub fn handle_smtc_update(
        &mut self,
        spotify_connected: bool,
        is_playing: bool,
        artist: String,
        title: String,
    ) -> Result<bool, ApoError> {
        let trimmed_artist = artist.trim().to_string();
        let trimmed_title = title.trim().to_string();
        let key_str = build_track_key(&trimmed_artist, &trimmed_title);
        let new_key = if key_str.is_empty() {
            None
        } else {
            Some(key_str)
        };

        let track_changed = new_key != self.track.track_key;
        let was_connected = self.track.spotify_connected;
        self.track.spotify_connected = spotify_connected;
        self.track.is_playing = is_playing;
        self.track.artist = trimmed_artist.clone();
        self.track.title = trimmed_title.clone();

        if track_changed {
            self.track.track_key = new_key.clone();
            self.pending_dsp_reset = true;

            if let Some(ref key) = new_key {
                if let Ok(Some(record)) = self.store.get_track(key) {
                    self.adaptive_gains_db = record.adaptive_gains_db;
                    self.user_offsets_db = record.user_offsets_db;
                    self.track.crest_factor_db = Some(record.crest_factor_db);
                    self.track.analysis_state = AnalysisState::Cached;
                    self.track_cached = true;
                    self.analysis_settled = true;
                } else {
                    self.adaptive_gains_db =
                        self.analyzer.suggest_initial_gains(&trimmed_title, &trimmed_artist);
                    self.user_offsets_db = [0.0; 10];
                    self.track.crest_factor_db = None;
                    self.track.analysis_state = if is_playing {
                        AnalysisState::Analyzing
                    } else {
                        AnalysisState::Idle
                    };
                    self.track_cached = false;
                    self.analysis_settled = false;
                }
            } else {
                self.adaptive_gains_db = [0.0; 10];
                self.user_offsets_db = [0.0; 10];
                self.track.crest_factor_db = None;
                self.track.analysis_state = AnalysisState::Idle;
                self.track_cached = false;
                self.analysis_settled = false;
            }

            self.apply_pending_eq(true)?;
        } else if was_connected != spotify_connected {
            self.apply_pending_eq(true)?;
        } else if is_playing
            && self.track.track_key.is_some()
            && self.track.analysis_state == AnalysisState::Idle
        {
            self.track.analysis_state = AnalysisState::Analyzing;
        }

        Ok(track_changed)
    }

    /// Consumes a DSP `AdaptiveAnalysis` update, returning discrete `plan_transition_steps`
    /// when an adaptive settle produces a response delta exceeding `3.0 dB`.
    pub fn plan_adaptive_analysis(
        &mut self,
        analysis: &AdaptiveAnalysis,
    ) -> Result<AdaptiveStepPlan, ApoError> {
        if self.pending_dsp_reset
            || self.track_cached
            || self.analysis_settled
            || self.mode != EqMode::Smart
        {
            return Ok(AdaptiveStepPlan {
                applied: false,
                settled: false,
                steps: Vec::new(),
                track_key: self.track.track_key.clone(),
            });
        }

        let prev_eq = self.current_eq.clone();
        let mut clamped = [0.0; 10];
        for i in 0..10 {
            let g = analysis.band_gains_db[i];
            clamped[i] = if g.is_finite() {
                g.clamp(-ADAPTIVE_CLAMP_DB, ADAPTIVE_CLAMP_DB)
            } else {
                0.0
            };
        }
        self.adaptive_gains_db = clamped;
        self.track.crest_factor_db = if analysis.crest_factor_db.is_finite() {
            Some(analysis.crest_factor_db)
        } else {
            None
        };

        if analysis.settled {
            self.analysis_settled = true;
            self.track.analysis_state = AnalysisState::Settled;
            self.persist_current_track();
            self.recompute_eq();
            let steps =
                plan_transition_steps(&prev_eq, &self.current_eq, DEFAULT_SAMPLE_RATE_HZ as f64);
            if steps.len() > 1 {
                return Ok(AdaptiveStepPlan {
                    applied: true,
                    settled: true,
                    steps,
                    track_key: self.track.track_key.clone(),
                });
            }
            let applied = self.apo.apply_if_changed(&self.current_eq, false)?;
            return Ok(AdaptiveStepPlan {
                applied,
                settled: true,
                steps,
                track_key: self.track.track_key.clone(),
            });
        }

        if self.track.track_key.is_some() {
            self.track.analysis_state = AnalysisState::Analyzing;
        }
        let applied = self.apply_pending_eq(false)?;
        Ok(AdaptiveStepPlan {
            applied,
            settled: false,
            steps: Vec::new(),
            track_key: self.track.track_key.clone(),
        })
    }

    /// Returns `true` if a multi-step adaptive transition for `expected_track_key` is still valid.
    pub fn can_continue_adaptive_transition(&self, expected_track_key: &Option<String>) -> bool {
        !self.pending_dsp_reset
            && self.mode == EqMode::Smart
            && &self.track.track_key == expected_track_key
    }

    /// Applies one discrete transition step if the track and Smart mode are still active.
    pub fn apply_transition_step(
        &mut self,
        step: &EqConfig,
        expected_track_key: &Option<String>,
    ) -> Result<bool, ApoError> {
        if !self.can_continue_adaptive_transition(expected_track_key) {
            return Ok(false);
        }
        self.apo.apply_if_changed(step, false)
    }

    /// Consumes a DSP `AdaptiveAnalysis` update, persisting to SQLite once settled and
    /// updating Equalizer APO when in `EqMode::Smart`. Preserves cached, settled, and
    /// manual/bypass EQ untouched (even while UI spectrum stays open).
    pub fn apply_adaptive_analysis(&mut self, analysis: &AdaptiveAnalysis) -> Result<bool, ApoError> {
        let plan = self.plan_adaptive_analysis(analysis)?;
        if plan.steps.len() > 1 {
            return self.apo.apply_if_changed(&self.current_eq, false);
        }
        Ok(plan.applied)
    }

    fn persist_current_track(&self) {
        if let Some(ref key) = self.track.track_key {
            let record = TrackRecord {
                track_key: key.clone(),
                title: self.track.title.clone(),
                artist: self.track.artist.clone(),
                adaptive_gains_db: self.adaptive_gains_db,
                user_offsets_db: self.user_offsets_db,
                crest_factor_db: self.track.crest_factor_db.unwrap_or(0.0),
                updated_at: now_epoch_secs(),
            };
            let _ = self.store.upsert_track(&record);
        }
    }

    fn persist_prefs(&self) {
        let _ = self.store.set_prefs(&AppPrefs {
            active_headphone_id: self.active_headphone_id.clone(),
            eq_mode: self.mode,
            sound_profile: self.sound_profile,
        });
    }

    pub fn set_eq_mode(&mut self, mode: EqMode) -> AuraEqSnapshot {
        self.mode = mode;
        self.persist_prefs();
        let _ = self.apply_pending_eq(true);
        self.snapshot()
    }

    /// Updates the tonal character (`Warm`/`Balanced`/`Bright`), persists it, and
    /// triggers fresh adaptive analysis for the current track while preserving user offsets.
    pub fn set_sound_profile(&mut self, profile: SoundProfile) -> AuraEqSnapshot {
        self.sound_profile = profile;
        self.persist_prefs();
        self.reanalyze_current_track()
    }

    /// Clears the active track's adaptive EQ cache so the DSP engine re-analyzes it from scratch
    /// while preserving any manually saved user offsets.
    pub fn reanalyze_current_track(&mut self) -> AuraEqSnapshot {
        self.adaptive_gains_db = [0.0; 10];
        self.track_cached = false;
        self.analysis_settled = false;
        self.pending_dsp_reset = true;
        self.track.crest_factor_db = None;
        self.track.analysis_state = if self.track.track_key.is_some() && self.track.is_playing {
            AnalysisState::Analyzing
        } else {
            AnalysisState::Idle
        };
        let _ = self.apply_pending_eq(true);
        self.snapshot()
    }

    pub fn sound_profile(&self) -> SoundProfile {
        self.sound_profile
    }

    pub fn set_headphone_profile(&mut self, profile_id: String) -> AuraEqSnapshot {
        if self.headphones.iter().any(|h| h.id == profile_id) {
            self.active_headphone_id = profile_id;
            self.persist_prefs();
            let _ = self.apply_pending_eq(true);
        }
        self.snapshot()
    }

    /// Updates in-memory user offsets immediately (the command layer debounces APO writes
    /// by `SLIDER_DEBOUNCE_MS`).
    pub fn set_user_offsets(&mut self, offsets: [f64; 10], save_for_track: bool) -> AuraEqSnapshot {
        self.user_offsets_db = sanitize_offsets(offsets);
        self.recompute_eq();
        if save_for_track {
            self.persist_current_track();
        }
        self.snapshot()
    }

    pub fn reset_user_offsets(&mut self) -> AuraEqSnapshot {
        self.user_offsets_db = [0.0; 10];
        self.persist_current_track();
        let _ = self.apply_pending_eq(true);
        self.snapshot()
    }

    pub fn import_autoeq_file(
        &mut self,
        name: String,
        raw_content: String,
    ) -> Result<HeadphoneProfileDto, String> {
        let (id, clean_name) = validate_and_slugify_profile_name(&name)?;
        let profile = parse_autoeq_parametric(&id, &clean_name, &raw_content)
            .map_err(|e| e.to_string())?;
        self.store
            .save_custom_headphone(&profile)
            .map_err(|e| e.to_string())?;
        let dto = HeadphoneProfileDto::from(&profile);
        if let Some(existing) = self.headphones.iter_mut().find(|h| h.id == profile.id) {
            *existing = profile;
        } else {
            self.headphones.push(profile);
        }
        Ok(dto)
    }

    pub fn set_ui_visible(&mut self, visible: bool) {
        self.ui_visible = visible;
    }

    pub fn power_state(&self) -> CapturePowerState {
        decide_capture_power_state(
            self.track.is_playing,
            self.ui_visible,
            self.track_cached,
            self.analysis_settled,
        )
    }

    pub fn take_pending_dsp_reset(&mut self) -> bool {
        let pending = self.pending_dsp_reset;
        self.pending_dsp_reset = false;
        pending
    }

    pub fn mode(&self) -> EqMode {
        self.mode
    }

    pub fn is_playing(&self) -> bool {
        self.track.is_playing
    }

    pub fn spotify_connected(&self) -> bool {
        self.track.spotify_connected
    }

    pub fn snapshot(&self) -> AuraEqSnapshot {
        let headphone_filters = &self.active_headphone().filters;
        let hp_response =
            combined_response_db(headphone_filters, &ISO_BANDS_HZ, DEFAULT_SAMPLE_RATE_HZ as f64);

        let bands = (0..10)
            .map(|i| EqBand {
                freq_hz: ISO_BANDS_HZ[i],
                label: ISO_BAND_LABELS[i].to_string(),
                adaptive_db: self.adaptive_gains_db[i],
                user_offset_db: self.user_offsets_db[i],
                headphone_db: if hp_response[i].is_finite() {
                    hp_response[i]
                } else {
                    0.0
                },
            })
            .collect();

        AuraEqSnapshot {
            mode: self.mode,
            sound_profile: self.sound_profile,
            track: self.track.clone(),
            apo: self.apo.status(),
            active_headphone_id: self.active_headphone_id.clone(),
            headphones: self.headphones.iter().map(HeadphoneProfileDto::from).collect(),
            preamp_db: self.current_eq.preamp_db,
            adaptive_gains_db: self.adaptive_gains_db,
            user_offsets_db: self.user_offsets_db,
            bands,
        }
    }
}

/// Decides whether the DSP supervisor should (re)spawn WASAPI loopback capture,
/// including recovery after an unexpected thread exit (e.g. `AUDCLNT_E_DEVICE_INVALIDATED`).
pub fn should_respawn_capture(
    has_capture: bool,
    capture_exited: bool,
    elapsed_since_last_attempt: Duration,
    backoff: Duration,
) -> bool {
    (!has_capture || capture_exited) && elapsed_since_last_attempt >= backoff
}

type SnapshotNotifier = Arc<dyn Fn() + Send + Sync>;

fn invoke_snapshot_notifier(slot: &Arc<Mutex<Option<SnapshotNotifier>>>) {
    let notifier = slot.lock().ok().and_then(|g| g.clone());
    if let Some(cb) = notifier {
        cb();
    }
}

/// Shared Tauri managed application state coordinating SMTC watcher, WASAPI loopback capture,
/// DSP FFT engine, slider debouncing, raw `Channel` spectrum streaming, and tray lifecycle.
pub struct AppState {
    pub orchestrator: Arc<Mutex<AudioOrchestrator>>,
    pub spectrum_channel: Arc<Mutex<Option<Channel<InvokeResponseBody>>>>,
    pub debounce_gen: Arc<AtomicU64>,
    pub stop_flag: Arc<AtomicBool>,
    pub quitting: Arc<AtomicBool>,
    wake_signal: Arc<(Mutex<u64>, Condvar)>,
    smtc_wake: Arc<(Mutex<bool>, Condvar)>,
    snapshot_notifier: Arc<Mutex<Option<SnapshotNotifier>>>,
    exit_notifier: Arc<Mutex<Option<ExitNotifier>>>,
    worker_handles: Mutex<Vec<JoinHandle<()>>>,
}

impl AppState {
    pub fn new(orchestrator: AudioOrchestrator) -> Self {
        Self {
            orchestrator: Arc::new(Mutex::new(orchestrator)),
            spectrum_channel: Arc::new(Mutex::new(None)),
            debounce_gen: Arc::new(AtomicU64::new(0)),
            stop_flag: Arc::new(AtomicBool::new(false)),
            quitting: Arc::new(AtomicBool::new(false)),
            wake_signal: Arc::new((Mutex::new(0), Condvar::new())),
            smtc_wake: Arc::new((Mutex::new(true), Condvar::new())),
            snapshot_notifier: Arc::new(Mutex::new(None)),
            exit_notifier: Arc::new(Mutex::new(None)),
            worker_handles: Mutex::new(Vec::new()),
        }
    }

    /// Registers a callback invoked when Spotify stays closed past the grace period.
    pub fn set_exit_notifier<F>(&self, notifier: F)
    where
        F: Fn() + Send + Sync + 'static,
    {
        if let Ok(mut slot) = self.exit_notifier.lock() {
            *slot = Some(Arc::new(notifier));
        }
    }

    /// Registers a lightweight callback invoked only on meaningful state transitions
    /// (track/play changes, adaptive settle, mode/headphone changes, tray Bypass).
    pub fn set_snapshot_notifier<F>(&self, notifier: F)
    where
        F: Fn() + Send + Sync + 'static,
    {
        if let Ok(mut slot) = self.snapshot_notifier.lock() {
            *slot = Some(Arc::new(notifier));
        }
    }

    pub fn notify_snapshot_changed(&self) {
        invoke_snapshot_notifier(&self.snapshot_notifier);
    }

    pub fn wake_supervisor(&self) {
        let (lock, cvar) = &*self.wake_signal;
        if let Ok(mut gen) = lock.lock() {
            *gen = gen.wrapping_add(1);
            cvar.notify_all();
        }
    }

    fn wake_smtc(&self) {
        let (lock, cvar) = &*self.smtc_wake;
        if let Ok(mut dirty) = lock.lock() {
            *dirty = true;
            cvar.notify_all();
        }
    }

    pub fn start_background_workers(&self) {
        let smtc_stop = Arc::clone(&self.stop_flag);
        let smtc_shutdown_wake = Arc::clone(&self.smtc_wake);
        let smtc_orch = Arc::clone(&self.orchestrator);
        let smtc_wake = Arc::clone(&self.wake_signal);
        let smtc_notifier = Arc::clone(&self.snapshot_notifier);
        let smtc_handle = start_smtc_watcher(smtc_stop, smtc_shutdown_wake, move |snap| {
            let should_notify = if let Ok(mut orch) = smtc_orch.lock() {
                let prev_playing = orch.is_playing();
                let prev_connected = orch.spotify_connected();
                let track_changed = orch
                    .handle_smtc_update(
                        snap.spotify_connected,
                        snap.is_playing,
                        snap.artist,
                        snap.title,
                    )
                    .unwrap_or(false);
                track_changed
                    || prev_playing != snap.is_playing
                    || prev_connected != snap.spotify_connected
            } else {
                false
            };
            if should_notify {
                invoke_snapshot_notifier(&smtc_notifier);
            }
            let (lock, cvar) = &*smtc_wake;
            if let Ok(mut gen) = lock.lock() {
                *gen = gen.wrapping_add(1);
                cvar.notify_all();
            }
        });

        let sup_stop = Arc::clone(&self.stop_flag);
        let sup_orch = Arc::clone(&self.orchestrator);
        let sup_chan = Arc::clone(&self.spectrum_channel);
        let sup_wake = Arc::clone(&self.wake_signal);
        let sup_notifier = Arc::clone(&self.snapshot_notifier);
        let sup_exit = Arc::clone(&self.exit_notifier);
        let sup_handle = std::thread::Builder::new()
            .name("auraeq-dsp-supervisor".to_string())
            .spawn(move || {
                run_dsp_supervisor(
                    sup_stop,
                    sup_orch,
                    sup_chan,
                    sup_wake,
                    sup_notifier,
                    sup_exit,
                )
            })
            .expect("failed to spawn DSP supervisor thread");

        if let Ok(mut handles) = self.worker_handles.lock() {
            handles.push(smtc_handle);
            handles.push(sup_handle);
        }
    }

    pub fn request_quit(&self) {
        self.quitting.store(true, Ordering::Release);
        self.stop_flag.store(true, Ordering::Release);
        if let Ok(mut ch) = self.spectrum_channel.lock() {
            *ch = None;
        }
        self.wake_smtc();
        self.wake_supervisor();
    }

    /// Signals all background workers to stop immediately, drains handles without holding
    /// locks while joining, and waits for clean thread termination.
    pub fn shutdown_workers(&self) {
        self.request_quit();
        let handles = match self.worker_handles.lock() {
            Ok(mut guard) => std::mem::take(&mut *guard),
            Err(e) => std::mem::take(&mut *e.into_inner()),
        };
        for handle in handles {
            let _ = handle.join();
        }
        if let Ok(mut orch) = self.orchestrator.lock() {
            let _ = orch.apply_shutdown_bypass();
        }
    }

    #[cfg(test)]
    pub fn worker_count(&self) -> usize {
        self.worker_handles.lock().map(|h| h.len()).unwrap_or(0)
    }

    pub fn is_quitting(&self) -> bool {
        self.quitting.load(Ordering::Acquire)
    }

    pub fn stop_spectrum(&self) {
        if let Ok(mut ch) = self.spectrum_channel.lock() {
            *ch = None;
        }
    }
}

struct ActiveCapture {
    pid: u32,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
    consumer: ringbuf::HeapCons<f32>,
}

impl ActiveCapture {
    fn shutdown(mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn send_spectrum_frame(
    channel_slot: &Arc<Mutex<Option<Channel<InvokeResponseBody>>>>,
    bars: &[f32; DISPLAY_BARS],
) {
    let mut guard = match channel_slot.lock() {
        Ok(g) => g,
        Err(_) => return,
    };
    if let Some(ref channel) = *guard {
        let packet = pack_spectrum_bars(bars);
        if channel.send(InvokeResponseBody::Raw(packet)).is_err() {
            *guard = None;
        }
    }
}

fn apply_adaptive_steps_with_spacing(
    steps: &[EqConfig],
    expected_track_key: &Option<String>,
    stop: &Arc<AtomicBool>,
    orchestrator: &Arc<Mutex<AudioOrchestrator>>,
    wake_signal: &Arc<(Mutex<u64>, Condvar)>,
    last_wake_gen: &mut u64,
) {
    let interval = Duration::from_millis(STEP_INTERVAL_MS);
    for (idx, step) in steps.iter().enumerate() {
        if stop.load(Ordering::Acquire) {
            return;
        }
        if idx > 0 {
            let deadline = Instant::now() + interval;
            loop {
                if stop.load(Ordering::Acquire) {
                    return;
                }
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    break;
                }
                let (lock, cvar) = &**wake_signal;
                if let Ok(guard) = lock.lock() {
                    if *guard != *last_wake_gen {
                        *last_wake_gen = *guard;
                        let should_continue = orchestrator
                            .lock()
                            .map(|orch| orch.can_continue_adaptive_transition(expected_track_key))
                            .unwrap_or(false);
                        if !should_continue {
                            return;
                        }
                        continue;
                    }
                    let (g, _) = cvar
                        .wait_timeout(guard, remaining)
                        .unwrap_or_else(|e| e.into_inner());
                    *last_wake_gen = *g;
                } else {
                    return;
                }
            }
        }

        let applied = orchestrator
            .lock()
            .ok()
            .and_then(|mut orch| orch.apply_transition_step(step, expected_track_key).ok())
            .unwrap_or(false);
        if !applied {
            let should_continue = orchestrator
                .lock()
                .map(|orch| orch.can_continue_adaptive_transition(expected_track_key))
                .unwrap_or(false);
            if !should_continue {
                return;
            }
        }
    }
}

fn run_dsp_supervisor(
    stop: Arc<AtomicBool>,
    orchestrator: Arc<Mutex<AudioOrchestrator>>,
    spectrum_channel: Arc<Mutex<Option<Channel<InvokeResponseBody>>>>,
    wake_signal: Arc<(Mutex<u64>, Condvar)>,
    snapshot_notifier: Arc<Mutex<Option<SnapshotNotifier>>>,
    exit_notifier: Arc<Mutex<Option<ExitNotifier>>>,
) {
    let mut dsp = DspEngine::new(DEFAULT_SAMPLE_RATE_HZ);
    let mut frame_buf = vec![0.0_f32; FFT_SIZE];
    let mut filled = 0usize;
    let mut latest_bars = [0.0_f32; DISPLAY_BARS];
    let mut active_capture: Option<ActiveCapture> = None;
    let mut last_pid_check = Instant::now() - Duration::from_secs(10);
    let mut last_exit_check = Instant::now() - Duration::from_secs(10);
    let mut last_device_check = Instant::now() - Duration::from_secs(10);
    let mut last_endpoint_id: Option<String> = None;
    let mut last_spectrum_send = Instant::now() - SPECTRUM_INTERVAL;
    let mut last_wake_gen = 0u64;
    let mut exit_tracker =
        SpotifyAutoExitTracker::new(Duration::from_secs(SPOTIFY_CLOSE_EXIT_GRACE_SECS));

    while !stop.load(Ordering::Acquire) {
        if last_device_check.elapsed() >= Duration::from_millis(3000) {
            last_device_check = Instant::now();
            if let Some((endpoint_id, friendly_name)) =
                crate::auraeq::device_watch::get_default_output_endpoint()
            {
                if last_endpoint_id.as_deref() != Some(endpoint_id.as_str()) {
                    last_endpoint_id = Some(endpoint_id);
                    if let Some(target_profile) =
                        crate::auraeq::device_watch::classify_output_device_profile(&friendly_name)
                    {
                        let switched = orchestrator
                            .lock()
                            .ok()
                            .map(|mut orch| {
                                if orch.active_headphone_id != target_profile {
                                    orch.set_headphone_profile(target_profile.to_string());
                                    true
                                } else {
                                    false
                                }
                            })
                            .unwrap_or(false);
                        if switched {
                            invoke_snapshot_notifier(&snapshot_notifier);
                        }
                    }
                }
            }
        }

        let (power_state, needs_reset, sound_profile, smtc_connected) = match orchestrator.lock() {
            Ok(mut orch) => (
                orch.power_state(),
                orch.take_pending_dsp_reset(),
                orch.sound_profile(),
                orch.spotify_connected(),
            ),
            Err(_) => (CapturePowerState::Sleeping, false, SoundProfile::Balanced, false),
        };
        dsp.set_sound_profile(sound_profile);

        // Skip 1s process-snapshot polling completely when embedded inside Nectar (no exit_notifier).
        let has_exit_notifier = exit_notifier.lock().ok().is_some_and(|g| g.is_some());
        if has_exit_notifier && (last_exit_check.elapsed() >= Duration::from_secs(1) || smtc_connected) {
            last_exit_check = Instant::now();
            let spotify_alive = smtc_connected || find_spotify_pid().is_some();
            if exit_tracker.update(spotify_alive, Instant::now()) {
                let notifier = exit_notifier.lock().ok().and_then(|g| g.clone());
                if let Some(notify) = notifier {
                    notify();
                    break;
                }
            }
        }

        if needs_reset {
            dsp.reset_for_track();
            frame_buf.fill(0.0);
            filled = 0;
            latest_bars = [0.0_f32; DISPLAY_BARS];
        }

        if power_state == CapturePowerState::Sleeping {
            if let Some(cap) = active_capture.take() {
                cap.shutdown();
            }
            latest_bars = [0.0_f32; DISPLAY_BARS];
            send_spectrum_frame(&spectrum_channel, &latest_bars);

            let (lock, cvar) = &*wake_signal;
            if let Ok(guard) = lock.lock() {
                if *guard == last_wake_gen && !stop.load(Ordering::Acquire) {
                    let (g, _) = cvar
                        .wait_timeout(guard, Duration::from_secs(1))
                        .unwrap_or_else(|e| e.into_inner());
                    last_wake_gen = *g;
                } else {
                    last_wake_gen = *guard;
                }
            }
            continue;
        }

        // Active state: ensure WASAPI process loopback capture is running for Spotify.exe,
        // recovering automatically after fatal errors (e.g. AUDCLNT_E_DEVICE_INVALIDATED).
        let capture_backoff = Duration::from_secs(1);
        let capture_exited = active_capture
            .as_ref()
            .is_some_and(|cap| cap.handle.as_ref().is_none_or(|h| h.is_finished()));
        if capture_exited {
            if let Some(dead) = active_capture.take() {
                dead.shutdown();
            }
            last_pid_check = Instant::now();
        }

        let need_spawn = if should_respawn_capture(
            active_capture.is_some(),
            false,
            last_pid_check.elapsed(),
            capture_backoff,
        ) {
            true
        } else if let Some(cap) = &active_capture {
            if last_pid_check.elapsed() >= Duration::from_secs(3) {
                last_pid_check = Instant::now();
                find_spotify_pid().is_some_and(|pid| pid != cap.pid)
            } else {
                false
            }
        } else {
            false
        };

        if need_spawn {
            last_pid_check = Instant::now();
            if let Some(pid) = find_spotify_pid() {
                if let Some(old) = active_capture.take() {
                    old.shutdown();
                }
                let rb = HeapRb::<f32>::new(RINGBUF_CAPACITY);
                let (prod, cons) = rb.split();
                let cap_stop = Arc::new(AtomicBool::new(false));
                if let Ok(handle) = start_process_loopback(pid, prod, Arc::clone(&cap_stop)) {
                    active_capture = Some(ActiveCapture {
                        pid,
                        stop: cap_stop,
                        handle: Some(handle),
                        consumer: cons,
                    });
                }
            }
        }

        // Drain available samples from the lock-free ring buffer with zero heap allocations.
        if let Some(ref mut cap) = active_capture {
            while let Some(sample) = cap.consumer.try_pop() {
                frame_buf[filled] = sample;
                filled += 1;
                if filled == FFT_SIZE {
                    if let Some((bars, analysis)) = dsp.process_frame(&frame_buf) {
                        latest_bars = bars;
                        if let Some(adaptive) = analysis {
                            let plan_opt = orchestrator
                                .lock()
                                .ok()
                                .and_then(|mut orch| orch.plan_adaptive_analysis(&adaptive).ok());
                            if let Some(plan) = plan_opt {
                                if plan.steps.len() > 1 {
                                    apply_adaptive_steps_with_spacing(
                                        &plan.steps,
                                        &plan.track_key,
                                        &stop,
                                        &orchestrator,
                                        &wake_signal,
                                        &mut last_wake_gen,
                                    );
                                }
                                if plan.settled {
                                    invoke_snapshot_notifier(&snapshot_notifier);
                                }
                            }
                        }
                    }
                    // 50% overlap hop (2048 samples).
                    frame_buf.copy_within(FFT_HOP_SIZE..FFT_SIZE, 0);
                    filled = FFT_SIZE - FFT_HOP_SIZE;
                }
            }
        }

        if last_spectrum_send.elapsed() >= SPECTRUM_INTERVAL {
            send_spectrum_frame(&spectrum_channel, &latest_bars);
            last_spectrum_send = Instant::now();
        }

        let (lock, cvar) = &*wake_signal;
        if let Ok(guard) = lock.lock() {
            if *guard == last_wake_gen && !stop.load(Ordering::Acquire) {
                let (g, _) = cvar
                    .wait_timeout(guard, Duration::from_millis(10))
                    .unwrap_or_else(|e| e.into_inner());
                last_wake_gen = *g;
            } else {
                last_wake_gen = *guard;
            }
        }
    }

    if let Some(cap) = active_capture.take() {
        cap.shutdown();
    }
}

#[cfg(test)]
mod tests;
