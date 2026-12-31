//! Equalizer APO detector, ProgramData path validator, atomic writer, debouncer, and Dry-Run mode.

use crate::auraeq::eq::{compute_safe_preamp_db, max_response_delta_db, serialize_apo_config, EqConfig, ParametricFilter};
use serde::{Deserialize, Serialize};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

static TEMP_FILE_SEQ: AtomicU64 = AtomicU64::new(0);

pub const DEFAULT_APO_CONFIG_DIR: &str = r"C:\Program Files\EqualizerAPO\config";
pub const DEFAULT_ACTIVE_EQ_PATH: &str = r"C:\ProgramData\AuraEQ\auraeq_active.txt";
pub const DEADBAND_DB: f64 = 0.25;
pub const SLIDER_DEBOUNCE_MS: u64 = 120;
pub const STEP_INTERVAL_MS: u64 = 250;

const DEFAULT_SAMPLE_RATE_HZ: f64 = 48_000.0;
const SINGLE_STEP_MAX_DELTA_DB: f64 = 3.0;
const TWO_STEP_MAX_DELTA_DB: f64 = 6.0;

#[derive(thiserror::Error, Debug)]
pub enum ApoError {
    #[error("invalid APO target path: {0}")]
    InvalidPath(String),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApoMode {
    Active,
    DryRunMissingApo,
    DryRunUnwritable,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ApoStatus {
    pub mode: ApoMode,
    pub apo_installed: bool,
    pub include_present: bool,
    pub active_file_path: String,
    pub last_write_epoch_ms: Option<u64>,
    pub writes_skipped_deadband: u64,
    pub config_warnings: Vec<String>,
}

fn now_epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn has_include_line(content: &str, active_file_path: &Path) -> bool {
    let content = content.strip_prefix('\u{feff}').unwrap_or(content);
    let target_full = active_file_path
        .to_string_lossy()
        .replace('\\', "/")
        .to_ascii_lowercase();
    let target_name = active_file_path
        .file_name()
        .map(|name| name.to_string_lossy().to_ascii_lowercase());
    let target_suffix = target_name.as_deref().map(|name| format!("/{name}"));

    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let Some(prefix) = trimmed.get(..8) else {
            continue;
        };
        if !prefix.eq_ignore_ascii_case("include:") {
            continue;
        }
        let arg = trimmed[8..]
            .trim()
            .trim_matches('"')
            .trim()
            .replace('\\', "/")
            .to_ascii_lowercase();
        if arg == target_full {
            return true;
        }
        if let Some(ref name) = target_name {
            if arg == *name {
                return true;
            }
        }
        if let Some(ref suffix) = target_suffix {
            if arg.ends_with(suffix) {
                return true;
            }
        }
    }

    false
}

fn is_active_dir_writable(active_file_path: &Path) -> bool {
    let Some(mut candidate) = active_file_path.parent() else {
        return false;
    };
    if candidate.as_os_str().is_empty() {
        candidate = Path::new(".");
    }

    let mut existing = candidate;
    while !existing.exists() {
        match existing.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => existing = parent,
            _ => return false,
        }
    }

    if !existing.is_dir() {
        return false;
    }

    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let probe_path = existing.join(format!(".auraeq_write_probe_{}_{}", std::process::id(), stamp));

    match OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe_path)
    {
        Ok(file) => {
            drop(file);
            let _ = fs::remove_file(&probe_path);
            true
        }
        Err(_) => false,
    }
}

fn detect_config_warnings(content: &str) -> Vec<String> {
    let content = content.strip_prefix('\u{feff}').unwrap_or(content);
    let mut warnings = Vec::new();
    let mut has_preamp = false;
    let mut has_example_include = false;

    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if let Some(prefix) = trimmed.get(..7) {
            if prefix.eq_ignore_ascii_case("preamp:") {
                has_preamp = true;
                continue;
            }
        }
        if let Some(prefix) = trimmed.get(..8) {
            if prefix.eq_ignore_ascii_case("include:") {
                let arg = trimmed[8..]
                    .trim()
                    .trim_matches('"')
                    .trim()
                    .replace('\\', "/")
                    .to_ascii_lowercase();
                if arg == "example.txt" || arg.ends_with("/example.txt") {
                    has_example_include = true;
                }
            }
        }
    }

    if has_preamp {
        warnings.push(
            "config.txt içinde fazladan Preamp satırı aktif (AuraEQ kendi preamp'ını yönetir)."
                .to_string(),
        );
    }
    if has_example_include {
        warnings.push(
            "config.txt içinde varsayılan Include: example.txt aktif (ek filtre uygulayabilir)."
                .to_string(),
        );
    }

    warnings
}

/// Detects Equalizer APO installation, static `Include:` presence, and active file writability.
pub fn detect_apo_status(apo_config_dir: &Path, active_file_path: &Path) -> ApoStatus {
    let config_txt = apo_config_dir.join("config.txt");
    let active_file_str = active_file_path.to_string_lossy().into_owned();

    if !config_txt.is_file() {
        return ApoStatus {
            mode: ApoMode::DryRunMissingApo,
            apo_installed: false,
            include_present: false,
            active_file_path: active_file_str,
            last_write_epoch_ms: None,
            writes_skipped_deadband: 0,
            config_warnings: Vec::new(),
        };
    }

    let (include_present, config_warnings) = match fs::read_to_string(&config_txt) {
        Ok(content) => (
            has_include_line(&content, active_file_path),
            detect_config_warnings(&content),
        ),
        Err(_) => (false, Vec::new()),
    };

    let mode = if is_active_dir_writable(active_file_path) {
        ApoMode::Active
    } else {
        ApoMode::DryRunUnwritable
    };

    ApoStatus {
        mode,
        apo_installed: true,
        include_present,
        active_file_path: active_file_str,
        last_write_epoch_ms: None,
        writes_skipped_deadband: 0,
        config_warnings,
    }
}

/// Returns the single static Equalizer APO `Include:` directive pointing to `active_file_path`.
pub fn ensure_static_include_snippet(active_file_path: &Path) -> String {
    format!("Include: {}", active_file_path.display())
}

fn filters_match(a: &ParametricFilter, b: &ParametricFilter) -> bool {
    a.enabled == b.enabled
        && a.filter_type == b.filter_type
        && (a.freq_hz - b.freq_hz).abs() < 1e-3
        && (a.q - b.q).abs() < 1e-3
}

fn interpolate_eq(from: &EqConfig, to: &EqConfig, t: f64, sample_rate: f64) -> EqConfig {
    let mut matched_to = vec![false; to.filters.len()];
    let mut filters = Vec::with_capacity(from.filters.len().max(to.filters.len()));

    for f in &from.filters {
        if let Some((idx, g)) = to
            .filters
            .iter()
            .enumerate()
            .find(|(idx, g)| !matched_to[*idx] && filters_match(f, g))
        {
            matched_to[idx] = true;
            filters.push(ParametricFilter {
                enabled: f.enabled,
                filter_type: f.filter_type,
                freq_hz: f.freq_hz,
                gain_db: f.gain_db + (g.gain_db - f.gain_db) * t,
                q: f.q,
            });
        } else {
            filters.push(ParametricFilter {
                enabled: f.enabled,
                filter_type: f.filter_type,
                freq_hz: f.freq_hz,
                gain_db: f.gain_db * (1.0 - t),
                q: f.q,
            });
        }
    }

    for (idx, g) in to.filters.iter().enumerate() {
        if !matched_to[idx] {
            filters.push(ParametricFilter {
                enabled: g.enabled,
                filter_type: g.filter_type,
                freq_hz: g.freq_hz,
                gain_db: g.gain_db * t,
                q: g.q,
            });
        }
    }

    let safe_preamp = compute_safe_preamp_db(&filters, sample_rate);
    let linear_preamp = from.preamp_db + (to.preamp_db - from.preamp_db) * t;
    let preamp_db = safe_preamp.min(linear_preamp);

    EqConfig { preamp_db, filters }
}

/// Plans at most 3 discrete EQ write steps between `from` and `to` to avoid zipper noise.
pub fn plan_transition_steps(from: &EqConfig, to: &EqConfig, sample_rate: f64) -> Vec<EqConfig> {
    let delta = max_response_delta_db(from, to, sample_rate);
    if !delta.is_finite() || delta <= SINGLE_STEP_MAX_DELTA_DB {
        return vec![to.clone()];
    }

    let factors: &[f64] = if delta <= TWO_STEP_MAX_DELTA_DB {
        &[0.5]
    } else {
        &[1.0 / 3.0, 2.0 / 3.0]
    };

    let mut steps = Vec::with_capacity(factors.len() + 1);
    for &t in factors {
        steps.push(interpolate_eq(from, to, t, sample_rate));
    }
    steps.push(to.clone());
    steps
}

/// Validates that `target_path` stays strictly inside `expected_dir` and writes `config`
/// atomically via a same-directory `.tmp` file with `sync_all()` and rename.
pub fn atomic_write_eq(
    target_path: &Path,
    expected_dir: &Path,
    config: &EqConfig,
) -> Result<String, ApoError> {
    if target_path
        .components()
        .any(|c| matches!(c, Component::ParentDir))
    {
        return Err(ApoError::InvalidPath(format!(
            "target path must not contain parent traversal: {}",
            target_path.display()
        )));
    }

    let file_name = target_path.file_name().ok_or_else(|| {
        ApoError::InvalidPath(format!(
            "target path must include a file name: {}",
            target_path.display()
        ))
    })?;

    let parent = target_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or_else(|| {
            ApoError::InvalidPath(format!(
                "target path must have a parent directory: {}",
                target_path.display()
            ))
        })?;

    fs::create_dir_all(expected_dir)?;

    let canonical_expected = fs::canonicalize(expected_dir)?;
    let canonical_parent = fs::canonicalize(parent).map_err(|_| {
        ApoError::InvalidPath(format!(
            "target parent directory does not exist: {}",
            parent.display()
        ))
    })?;

    if canonical_parent != canonical_expected {
        return Err(ApoError::InvalidPath(format!(
            "target parent {} does not match expected directory {}",
            canonical_parent.display(),
            canonical_expected.display()
        )));
    }

    let final_target = canonical_parent.join(file_name);
    if let Ok(meta) = fs::symlink_metadata(&final_target) {
        if meta.file_type().is_symlink() {
            return Err(ApoError::InvalidPath(format!(
                "target path must not be a symlink: {}",
                final_target.display()
            )));
        }
    }

    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let seq = TEMP_FILE_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_path = canonical_parent.join(format!(
        "{}.{}.{}.{}.tmp",
        file_name.to_string_lossy(),
        std::process::id(),
        stamp,
        seq
    ));
    let serialized = serialize_apo_config(config);

    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp_path)?;

    let write_result = (|| -> std::io::Result<()> {
        file.write_all(serialized.as_bytes())?;
        file.sync_all()?;
        drop(file);
        fs::rename(&tmp_path, &final_target)?;
        Ok(())
    })();

    if let Err(err) = write_result {
        let _ = fs::remove_file(&tmp_path);
        return Err(ApoError::Io(err));
    }

    Ok(serialized)
}

/// Stateful controller that enforces the deadband gate and transparently falls back to Dry-Run.
pub struct ApoController {
    _apo_config_dir: PathBuf,
    active_file_path: PathBuf,
    status: ApoStatus,
    last_config: Option<EqConfig>,
    last_serialized: Option<String>,
}

impl ApoController {
    pub fn new(apo_config_dir: PathBuf, active_file_path: PathBuf) -> Self {
        let status = detect_apo_status(&apo_config_dir, &active_file_path);
        Self {
            _apo_config_dir: apo_config_dir,
            active_file_path,
            status,
            last_config: None,
            last_serialized: None,
        }
    }

    /// Writes `config` if `force` is true, no config has been applied yet, or the maximum
    /// response/preamp delta meets or exceeds `DEADBAND_DB`.
    pub fn apply_if_changed(&mut self, config: &EqConfig, force: bool) -> Result<bool, ApoError> {
        if !force {
            if let Some(prev) = &self.last_config {
                if max_response_delta_db(prev, config, DEFAULT_SAMPLE_RATE_HZ) < DEADBAND_DB {
                    self.status.writes_skipped_deadband += 1;
                    return Ok(false);
                }
            }
        }

        let serialized = match self.status.mode {
            ApoMode::Active => {
                let expected_dir = self
                    .active_file_path
                    .parent()
                    .filter(|p| !p.as_os_str().is_empty())
                    .ok_or_else(|| {
                        ApoError::InvalidPath(format!(
                            "active EQ path has no parent directory: {}",
                            self.active_file_path.display()
                        ))
                    })?;
                atomic_write_eq(&self.active_file_path, expected_dir, config)?
            }
            ApoMode::DryRunMissingApo | ApoMode::DryRunUnwritable => serialize_apo_config(config),
        };

        self.last_serialized = Some(serialized);
        self.last_config = Some(config.clone());
        self.status.last_write_epoch_ms = Some(now_epoch_ms());
        Ok(true)
    }

    pub fn status(&self) -> ApoStatus {
        self.status.clone()
    }

    pub fn last_serialized(&self) -> Option<&str> {
        self.last_serialized.as_deref()
    }
}

#[cfg(test)]
mod tests;
