
use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::Duration;

use tauri::{AppHandle, Emitter, Manager, WebviewUrl, WebviewWindow, WebviewWindowBuilder};

pub const SETTINGS: &str = "settings";
pub const CALENDAR: &str = "calendar";
pub const EQUALIZER: &str = "equalizer";
pub const OVERLAY: &str = "overlay";

static SETTINGS_BUILDING: AtomicBool = AtomicBool::new(false);
static CALENDAR_BUILDING: AtomicBool = AtomicBool::new(false);
static EQUALIZER_BUILDING: AtomicBool = AtomicBool::new(false);
static OVERLAY_BUILDING: AtomicBool = AtomicBool::new(false);
static OVERLAY_READY: AtomicBool = AtomicBool::new(false);
static OVERLAY_IDLE_GEN: AtomicU64 = AtomicU64::new(0);
static OVERLAY_LIFECYCLE_LOCK: Mutex<()> = Mutex::new(());
static PENDING_OVERLAY_TRIGGER: Mutex<Option<OverlayTrigger>> = Mutex::new(None);
static WAITING_FOR_PAINT: Mutex<Option<HashSet<&'static str>>> = Mutex::new(None);

const PAINT_WAIT: Duration = Duration::from_millis(2500);
const OVERLAY_IDLE_DESTROY: Duration = Duration::from_secs(90);

#[derive(Clone, Debug, PartialEq)]
pub enum OverlayTrigger {
    Volume { volume: f32, is_muted: bool },
    Brightness { brightness: u32 },
    VolumeEdgeHover(bool),
    BrightnessEdgeHover(bool),
}

fn should_spawn_for_trigger(trigger: &OverlayTrigger) -> bool {
    !matches!(
        trigger,
        OverlayTrigger::VolumeEdgeHover(false) | OverlayTrigger::BrightnessEdgeHover(false)
    )
}

fn overlay_setting_keys(trigger: &OverlayTrigger) -> &'static [&'static str] {
    match trigger {
        OverlayTrigger::Volume { .. } => &["nectar-volume-overlay-enabled"],
        OverlayTrigger::Brightness { .. } => &["nectar-brightness-overlay-enabled"],
        OverlayTrigger::VolumeEdgeHover(_) => {
            &["nectar-volume-overlay-enabled", "nectar-volume-edge-enabled"]
        }
        OverlayTrigger::BrightnessEdgeHover(_) => {
            &["nectar-brightness-overlay-enabled", "nectar-brightness-edge-enabled"]
        }
    }
}

fn trigger_enabled(app: &AppHandle, trigger: &OverlayTrigger) -> bool {
    overlay_setting_keys(trigger).iter().all(|key| {
        crate::utils::get_setting_str(app, key).is_none_or(|v| v != "false")
    })
}

fn clear_stale_pending_edge(pending: &mut Option<OverlayTrigger>, incoming: &OverlayTrigger) {
    let matches = matches!(
        (pending.as_ref(), incoming),
        (
            Some(OverlayTrigger::VolumeEdgeHover(true)),
            OverlayTrigger::VolumeEdgeHover(false)
        ) | (
            Some(OverlayTrigger::BrightnessEdgeHover(true)),
            OverlayTrigger::BrightnessEdgeHover(false)
        )
    );
    if matches {
        *pending = None;
    }
}

pub fn cancel_overlay_idle_destroy() {
    let _guard = OVERLAY_LIFECYCLE_LOCK.lock().ok();
    OVERLAY_IDLE_GEN.fetch_add(1, Ordering::SeqCst);
}

pub fn schedule_overlay_idle_destroy(app: &AppHandle) {
    let gen = {
        let _guard = OVERLAY_LIFECYCLE_LOCK.lock().ok();
        OVERLAY_IDLE_GEN.fetch_add(1, Ordering::SeqCst) + 1
    };
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(OVERLAY_IDLE_DESTROY).await;
        let _guard = OVERLAY_LIFECYCLE_LOCK.lock().ok();
        if OVERLAY_IDLE_GEN.load(Ordering::SeqCst) != gen {
            return;
        }
        if crate::state::OVERLAY_IN_SPLASH.load(Ordering::Relaxed) {
            return;
        }
        if let Some(win) = app.get_webview_window(OVERLAY) {
            if win.is_visible().unwrap_or(false) {
                return;
            }
            OVERLAY_READY.store(false, Ordering::SeqCst);
            let _ = win.destroy();
            crate::memory_saver::trim_soon();
        }
    });
}

fn build_overlay(app: &AppHandle) -> Option<WebviewWindow> {
    OVERLAY_READY.store(false, Ordering::SeqCst);
    let window = WebviewWindowBuilder::new(
        app,
        OVERLAY,
        WebviewUrl::App("overlay.html?nosplash=1".into()),
    )
    .title("Overlay")
    .inner_size(1920.0, 300.0)
    .position(0.0, 0.0)
    .decorations(false)
    .transparent(true)
    .resizable(false)
    .maximizable(false)
    .minimizable(false)
    .closable(true)
    .always_on_top(true)
    .visible_on_all_workspaces(true)
    .focused(false)
    .skip_taskbar(true)
    .shadow(false)
    .visible(false)
    .build()
    .ok()?;

    let _ = window.set_ignore_cursor_events(true);
    crate::services::apply_low_memory_target(&window);
    crate::services::sync_overlays(app);
    Some(window)
}

pub fn ensure_overlay(app: &AppHandle, trigger: OverlayTrigger) -> bool {
    if crate::state::SHUTTING_DOWN.load(Ordering::Relaxed) {
        return false;
    }
    let exists = {
        let _guard = OVERLAY_LIFECYCLE_LOCK.lock().ok();
        if app.get_webview_window(OVERLAY).is_some() {
            OVERLAY_IDLE_GEN.fetch_add(1, Ordering::SeqCst);
            true
        } else {
            false
        }
    };
    if exists {
        if !OVERLAY_READY.load(Ordering::SeqCst) {
            if let Ok(mut pending) = PENDING_OVERLAY_TRIGGER.lock() {
                if should_spawn_for_trigger(&trigger) {
                    if trigger_enabled(app, &trigger) {
                        *pending = Some(trigger);
                    }
                } else {
                    clear_stale_pending_edge(&mut pending, &trigger);
                }
            }
        }
        return true;
    }

    if !should_spawn_for_trigger(&trigger) {
        if let Ok(mut pending) = PENDING_OVERLAY_TRIGGER.lock() {
            clear_stale_pending_edge(&mut pending, &trigger);
        }
        return false;
    }

    if !trigger_enabled(app, &trigger) {
        return false;
    }

    if let Ok(mut pending) = PENDING_OVERLAY_TRIGGER.lock() {
        *pending = Some(trigger);
    }

    if OVERLAY_BUILDING.swap(true, Ordering::SeqCst) {
        return false;
    }

    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let has_pending = PENDING_OVERLAY_TRIGGER
            .lock()
            .ok()
            .is_some_and(|guard| guard.is_some());
        if has_pending {
            let built = build_overlay(&app).is_some();
            if !built {
                if let Ok(mut pending) = PENDING_OVERLAY_TRIGGER.lock() {
                    *pending = None;
                }
            }
        }
        OVERLAY_BUILDING.store(false, Ordering::SeqCst);
    });
    false
}

#[tauri::command]
pub fn overlay_window_ready(app: AppHandle) {
    OVERLAY_READY.store(true, Ordering::SeqCst);
    let trigger = PENDING_OVERLAY_TRIGGER
        .lock()
        .ok()
        .and_then(|mut guard| guard.take());
    let Some(trigger) = trigger else {
        schedule_overlay_idle_destroy(&app);
        return;
    };
    cancel_overlay_idle_destroy();
    match trigger {
        OverlayTrigger::Volume { volume, is_muted } => {
            let _ = app.emit_to(
                OVERLAY,
                "volume-change",
                crate::types::VolumeChangeEvent { volume, is_muted },
            );
        }
        OverlayTrigger::Brightness { brightness } => {
            let _ = app.emit_to(
                OVERLAY,
                "brightness-change",
                crate::types::BrightnessChangeEvent { brightness },
            );
        }
        OverlayTrigger::VolumeEdgeHover(hover) => {
            let _ = app.emit_to(OVERLAY, "volume-edge-hover", hover);
        }
        OverlayTrigger::BrightnessEdgeHover(hover) => {
            let _ = app.emit_to(OVERLAY, "brightness-edge-hover", hover);
        }
    }
}

fn take_waiting(label: &str) -> bool {
    let Ok(mut guard) = WAITING_FOR_PAINT.lock() else { return false };
    guard.as_mut().is_some_and(|set| set.remove(label))
}

fn start_waiting(label: &'static str) {
    if let Ok(mut guard) = WAITING_FOR_PAINT.lock() {
        guard.get_or_insert_with(HashSet::new).insert(label);
    }
}

struct Spec {
    label: &'static str,
    url: &'static str,
    title: &'static str,
    width: f64,
    height: f64,
    min_width: f64,
    min_height: f64,
}

const SETTINGS_SPEC: Spec = Spec {
    label: SETTINGS,
    url: "settings.html",
    title: "Settings",
    width: 760.0,
    height: 620.0,
    min_width: 620.0,
    min_height: 480.0,
};

const CALENDAR_SPEC: Spec = Spec {
    label: CALENDAR,
    url: "calendar.html",
    title: "Calendar",
    width: 880.0,
    height: 600.0,
    min_width: 700.0,
    min_height: 480.0,
};

const EQUALIZER_SPEC: Spec = Spec {
    label: EQUALIZER,
    url: "equalizer.html",
    title: "AuraEQ",
    width: 780.0,
    height: 560.0,
    min_width: 680.0,
    min_height: 480.0,
};

fn spec_for(label: &str) -> Option<&'static Spec> {
    match label {
        SETTINGS => Some(&SETTINGS_SPEC),
        CALENDAR => Some(&CALENDAR_SPEC),
        EQUALIZER => Some(&EQUALIZER_SPEC),
        _ => None,
    }
}

fn building_flag(label: &str) -> Option<&'static AtomicBool> {
    match label {
        SETTINGS => Some(&SETTINGS_BUILDING),
        CALENDAR => Some(&CALENDAR_BUILDING),
        EQUALIZER => Some(&EQUALIZER_BUILDING),
        _ => None,
    }
}

fn build(app: &AppHandle, spec: &Spec) -> Option<WebviewWindow> {
    let window = WebviewWindowBuilder::new(app, spec.label, WebviewUrl::App(spec.url.into()))
        .title(spec.title)
        .inner_size(spec.width, spec.height)
        .min_inner_size(spec.min_width, spec.min_height)
        .decorations(false)
        .transparent(true)
        .resizable(true)
        .maximizable(false)
        .minimizable(true)
        .closable(true)
        .always_on_top(false)
        .visible_on_all_workspaces(false)
        .focused(true)
        .skip_taskbar(false)
        .shadow(true)
        .visible(false)
        .center()
        .build()
        .ok()?;

    #[cfg(target_os = "windows")]
    {
        let _ = window_vibrancy::apply_acrylic(&window, Some((10, 10, 15, 20)));
    }
    if let Ok(hwnd) = window.hwnd() {
        crate::active_look::keep_active_look(hwnd);
    }
    crate::services::apply_low_memory_target(&window);

    let label = spec.label;
    let app_for_close = app.clone();
    window.on_window_event(move |event| match event {
        tauri::WindowEvent::CloseRequested { .. } | tauri::WindowEvent::Destroyed => {
            take_waiting(label);
            if label == EQUALIZER {
                crate::auraeq::on_ui_closed(&app_for_close);
            }
            crate::memory_saver::trim_soon();
        }
        _ => {}
    });

    Some(window)
}

pub fn open(app: &AppHandle, label: &str) {
    if crate::state::SHUTTING_DOWN.load(Ordering::Relaxed) {
        return;
    }
    crate::memory_saver::mark_interaction();

    if let Some(win) = app.get_webview_window(label) {
        present(&win);
        return;
    }

    let Some(spec) = spec_for(label) else { return };
    let Some(flag) = building_flag(label) else { return };

    if flag.swap(true, Ordering::SeqCst) {
        return;
    }

    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        if let Some(win) = build(&app, spec) {
            start_waiting(spec.label);
            tokio::time::sleep(PAINT_WAIT).await;
            if take_waiting(spec.label) {
                present(&win);
            }
        }
        flag.store(false, Ordering::SeqCst);
    });
}

pub fn toggle(app: &AppHandle, label: &str) {
    if crate::state::SHUTTING_DOWN.load(Ordering::Relaxed) {
        return;
    }
    if let Some(win) = app.get_webview_window(label) {
        if label == EQUALIZER {
            crate::auraeq::on_ui_closed(app);
        }
        take_waiting(label);
        let _ = win.destroy();
        crate::memory_saver::trim_soon();
        return;
    }
    open(app, label);
}

fn present(win: &WebviewWindow) {
    let _ = win.show();
    let _ = win.unminimize();
    let _ = win.set_focus();
    if let Ok(hwnd) = win.hwnd() {
        unsafe {
            use windows::Win32::UI::WindowsAndMessaging::{
                SetForegroundWindow, ShowWindow, SW_RESTORE, SW_SHOW,
            };
            let _ = ShowWindow(hwnd, SW_SHOW);
            let _ = ShowWindow(hwnd, SW_RESTORE);
            let _ = SetForegroundWindow(hwnd);
        }
    }
}

#[tauri::command]
pub fn on_demand_window_ready(app: AppHandle, window: tauri::Window) {
    if take_waiting(window.label()) {
        if let Some(win) = app.get_webview_window(window.label()) {
            present(&win);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spec_for_matches_only_on_demand_labels() {
        assert_eq!(spec_for(SETTINGS).map(|s| s.url), Some("settings.html"));
        assert_eq!(spec_for(CALENDAR).map(|s| s.url), Some("calendar.html"));
        assert_eq!(spec_for(EQUALIZER).map(|s| s.url), Some("equalizer.html"));
        assert!(spec_for("main").is_none());
    }

    #[test]
    fn waiting_state_clears_once_taken() {
        start_waiting(SETTINGS);
        assert!(take_waiting(SETTINGS));
        assert!(!take_waiting(SETTINGS));
    }

    #[test]
    fn edge_hover_false_never_spawns_overlay() {
        assert!(!should_spawn_for_trigger(&OverlayTrigger::VolumeEdgeHover(false)));
        assert!(!should_spawn_for_trigger(&OverlayTrigger::BrightnessEdgeHover(false)));
        assert!(should_spawn_for_trigger(&OverlayTrigger::VolumeEdgeHover(true)));
        assert!(should_spawn_for_trigger(&OverlayTrigger::Volume { volume: 0.5, is_muted: false }));
        assert!(should_spawn_for_trigger(&OverlayTrigger::Brightness { brightness: 60 }));
    }

    #[test]
    fn cancel_overlay_idle_destroy_bumps_generation() {
        let before = OVERLAY_IDLE_GEN.load(Ordering::SeqCst);
        cancel_overlay_idle_destroy();
        assert!(OVERLAY_IDLE_GEN.load(Ordering::SeqCst) > before);
    }

    #[test]
    fn edge_hover_triggers_require_both_overlay_and_edge_settings() {
        assert_eq!(
            overlay_setting_keys(&OverlayTrigger::Volume { volume: 0.5, is_muted: false }),
            &["nectar-volume-overlay-enabled"]
        );
        assert_eq!(
            overlay_setting_keys(&OverlayTrigger::Brightness { brightness: 50 }),
            &["nectar-brightness-overlay-enabled"]
        );
        assert_eq!(
            overlay_setting_keys(&OverlayTrigger::VolumeEdgeHover(true)),
            &["nectar-volume-overlay-enabled", "nectar-volume-edge-enabled"]
        );
        assert_eq!(
            overlay_setting_keys(&OverlayTrigger::BrightnessEdgeHover(true)),
            &["nectar-brightness-overlay-enabled", "nectar-brightness-edge-enabled"]
        );
    }

    #[test]
    fn edge_hover_false_clears_matching_pending_edge_only() {
        let mut pending = Some(OverlayTrigger::VolumeEdgeHover(true));
        clear_stale_pending_edge(&mut pending, &OverlayTrigger::BrightnessEdgeHover(false));
        assert!(pending.is_some());
        clear_stale_pending_edge(&mut pending, &OverlayTrigger::VolumeEdgeHover(false));
        assert!(pending.is_none());

        let mut pending_vol = Some(OverlayTrigger::Volume { volume: 0.7, is_muted: false });
        clear_stale_pending_edge(&mut pending_vol, &OverlayTrigger::VolumeEdgeHover(false));
        assert!(pending_vol.is_some());
    }
}
