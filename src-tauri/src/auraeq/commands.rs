//! Namespaced Tauri v2 IPC commands for the embedded AuraEQ module inside Nectar.

use crate::auraeq::apo::SLIDER_DEBOUNCE_MS;
use crate::auraeq::audio::{AppState, AuraEqSnapshot, HeadphoneProfileDto};
use crate::auraeq::eq::EqMode;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;
use tauri::ipc::{Channel, InvokeResponseBody};
use tauri::State;

#[tauri::command]
pub fn auraeq_get_snapshot(state: State<'_, AppState>) -> AuraEqSnapshot {
    let orch = state.orchestrator.lock().expect("orchestrator mutex poisoned");
    orch.snapshot()
}

#[tauri::command]
pub fn auraeq_set_eq_mode(state: State<'_, AppState>, mode: EqMode) -> AuraEqSnapshot {
    state.debounce_gen.fetch_add(1, Ordering::AcqRel);
    let snap = {
        let mut orch = state.orchestrator.lock().expect("orchestrator mutex poisoned");
        orch.set_eq_mode(mode)
    };
    state.notify_snapshot_changed();
    state.wake_supervisor();
    snap
}

#[tauri::command]
pub fn auraeq_set_headphone_profile(
    state: State<'_, AppState>,
    profile_id: String,
) -> AuraEqSnapshot {
    state.debounce_gen.fetch_add(1, Ordering::AcqRel);
    let snap = {
        let mut orch = state.orchestrator.lock().expect("orchestrator mutex poisoned");
        orch.set_headphone_profile(profile_id)
    };
    state.notify_snapshot_changed();
    state.wake_supervisor();
    snap
}

#[tauri::command]
pub fn auraeq_set_user_offsets(
    state: State<'_, AppState>,
    offsets: [f64; 10],
    save_for_track: bool,
) -> AuraEqSnapshot {
    let snap = {
        let mut orch = state.orchestrator.lock().expect("orchestrator mutex poisoned");
        orch.set_user_offsets(offsets, save_for_track)
    };

    let my_gen = state.debounce_gen.fetch_add(1, Ordering::AcqRel) + 1;
    let gen_ref = Arc::clone(&state.debounce_gen);
    let orch_ref = Arc::clone(&state.orchestrator);
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(Duration::from_millis(SLIDER_DEBOUNCE_MS)).await;
        if gen_ref.load(Ordering::Acquire) == my_gen {
            if let Ok(mut orch) = orch_ref.lock() {
                let _ = orch.apply_pending_eq(false);
            }
        }
    });

    snap
}

#[tauri::command]
pub fn auraeq_reset_user_offsets(state: State<'_, AppState>) -> AuraEqSnapshot {
    state.debounce_gen.fetch_add(1, Ordering::AcqRel);
    let mut orch = state.orchestrator.lock().expect("orchestrator mutex poisoned");
    orch.reset_user_offsets()
}

#[tauri::command]
pub fn auraeq_import_autoeq_file(
    state: State<'_, AppState>,
    name: String,
    raw_content: String,
) -> Result<HeadphoneProfileDto, String> {
    let mut orch = state.orchestrator.lock().expect("orchestrator mutex poisoned");
    orch.import_autoeq_file(name, raw_content)
}

#[tauri::command]
pub fn auraeq_set_ui_visible(state: State<'_, AppState>, visible: bool) {
    if let Ok(mut orch) = state.orchestrator.lock() {
        orch.set_ui_visible(visible);
    }
    if !visible {
        state.stop_spectrum();
    }
    state.wake_supervisor();
}

#[tauri::command]
pub fn auraeq_stream_spectrum(
    state: State<'_, AppState>,
    channel: Channel<InvokeResponseBody>,
) -> Result<(), String> {
    let mut slot = state
        .spectrum_channel
        .lock()
        .map_err(|_| "spectrum channel lock poisoned".to_string())?;
    *slot = Some(channel);
    drop(slot);
    state.wake_supervisor();
    Ok(())
}

#[tauri::command]
pub fn auraeq_stop_spectrum_stream(state: State<'_, AppState>) {
    state.stop_spectrum();
    state.wake_supervisor();
}

#[tauri::command]
pub fn auraeq_reanalyze_current_track(state: State<'_, AppState>) -> AuraEqSnapshot {
    state.debounce_gen.fetch_add(1, Ordering::AcqRel);
    let snap = {
        let mut orch = state.orchestrator.lock().expect("orchestrator mutex poisoned");
        orch.reanalyze_current_track()
    };
    state.notify_snapshot_changed();
    state.wake_supervisor();
    snap
}
