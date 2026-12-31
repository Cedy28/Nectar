//! Embedded AuraEQ smart equalizer module running natively inside Nectar (single binary,
//! shared runtime, zero idle WebView2 RAM, and automatic Windows audio endpoint switching).

pub mod apo;
pub mod audio;
pub mod autoeq;
pub mod commands;
pub mod device_watch;
pub mod dsp;
pub mod eq;
pub mod store;

use crate::auraeq::apo::{ApoController, DEFAULT_ACTIVE_EQ_PATH, DEFAULT_APO_CONFIG_DIR};
use crate::auraeq::audio::{AppState, AudioOrchestrator};
use crate::auraeq::store::AuraStore;
use std::path::PathBuf;
use tauri::{AppHandle, Emitter, Manager};

fn resolve_auraeq_db_path() -> Option<PathBuf> {
    let local_app_data = std::env::var_os("LOCALAPPDATA")?;
    let dir = PathBuf::from(local_app_data).join("AuraEQ");
    let _ = std::fs::create_dir_all(&dir);
    Some(dir.join("auraeq.db"))
}

fn init_store(app: &AppHandle) -> AuraStore {
    // Reuse standalone AuraEQ's DB path so saved tracks & AutoEQ profiles persist seamlessly.
    if let Some(db_path) = resolve_auraeq_db_path() {
        if let Ok(store) = AuraStore::open(&db_path) {
            return store;
        }
    }
    if let Ok(dir) = app.path().app_data_dir() {
        let _ = std::fs::create_dir_all(&dir);
        if let Ok(store) = AuraStore::open(&dir.join("auraeq.db")) {
            return store;
        }
    }
    AuraStore::open_in_memory().expect("failed to initialize fallback in-memory AuraStore")
}

/// Initializes AuraEQ state and background workers inside Nectar without spawning a window.
pub fn init(app: &AppHandle) {
    let store = init_store(app);
    let apo = ApoController::new(
        PathBuf::from(DEFAULT_APO_CONFIG_DIR),
        PathBuf::from(DEFAULT_ACTIVE_EQ_PATH),
    );
    let orchestrator = AudioOrchestrator::new(store, apo);
    let app_state = AppState::new(orchestrator);

    let emit_handle = app.clone();
    app_state.set_snapshot_notifier(move || {
        let _ = emit_handle.emit("auraeq://snapshot-changed", ());
    });

    // Do NOT exit Nectar when Spotify closes; AuraEQ stays idle & bypasses APO instead.
    app_state.start_background_workers();
    app.manage(app_state);
}

/// Called when the on-demand Equalizer window closes so spectrum CPU drops to 0%.
pub fn on_ui_closed(app: &AppHandle) {
    if let Some(state) = app.try_state::<AppState>() {
        if let Ok(mut orch) = state.orchestrator.lock() {
            orch.set_ui_visible(false);
        }
        state.stop_spectrum();
        state.wake_supervisor();
    }
}

/// Stops AuraEQ background workers and resets Equalizer APO cleanly to flat `Preamp: 0.00 dB`.
pub fn shutdown(app: &AppHandle) {
    if let Some(state) = app.try_state::<AppState>() {
        state.shutdown_workers();
    }
}
