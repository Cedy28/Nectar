//! Windows SMTC (GlobalSystemMediaTransportControls) watcher filtered to Spotify.

use std::sync::atomic::AtomicBool;
#[cfg(not(windows))]
use std::sync::atomic::Ordering;
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;

/// Snapshot emitted by the Windows SMTC watcher for Spotify sessions.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SmtcSnapshot {
    pub spotify_connected: bool,
    pub is_playing: bool,
    pub artist: String,
    pub title: String,
}

impl Default for SmtcSnapshot {
    fn default() -> Self {
        Self {
            spotify_connected: false,
            is_playing: false,
            artist: String::new(),
            title: String::new(),
        }
    }
}

/// Starts the background SMTC watcher thread. Invokes `on_update` whenever the Spotify
/// playback state, artist, or title changes. Notify `shutdown_wake` after setting `stop`
/// so the watcher exits immediately without waiting for its safety timeout.
pub fn start_smtc_watcher<F>(
    stop: Arc<AtomicBool>,
    shutdown_wake: Arc<(Mutex<bool>, Condvar)>,
    on_update: F,
) -> JoinHandle<()>
where
    F: Fn(SmtcSnapshot) + Send + 'static,
{
    std::thread::Builder::new()
        .name("auraeq-smtc-watcher".to_string())
        .spawn(move || {
            #[cfg(windows)]
            windows_impl::run_smtc_loop(stop, shutdown_wake, on_update);

            #[cfg(not(windows))]
            {
                let _ = on_update;
                while !stop.load(Ordering::Acquire) {
                    let (lock, cvar) = &*shutdown_wake;
                    if let Ok(guard) = lock.lock() {
                        if !*guard && !stop.load(Ordering::Acquire) {
                            let (mut g, _) = cvar
                                .wait_timeout(guard, std::time::Duration::from_millis(500))
                                .unwrap_or_else(|e| e.into_inner());
                            *g = false;
                        }
                    }
                }
            }
        })
        .expect("failed to spawn SMTC watcher thread")
}

#[cfg(windows)]
mod windows_impl {
    use super::SmtcSnapshot;
    use crate::auraeq::audio::is_spotify_source_id;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Condvar, Mutex};
    use std::time::Duration;
    use windows::Foundation::TypedEventHandler;
    use windows::Media::Control::{
        GlobalSystemMediaTransportControlsSession,
        GlobalSystemMediaTransportControlsSessionManager,
        GlobalSystemMediaTransportControlsSessionPlaybackStatus,
    };
    use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};

    struct ComGuard(bool);

    impl ComGuard {
        fn init_mta() -> Self {
            let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
            // S_OK (0) or S_FALSE (1) means we must balance with CoUninitialize.
            Self(hr.is_ok())
        }
    }

    impl Drop for ComGuard {
        fn drop(&mut self) {
            if self.0 {
                unsafe { CoUninitialize() };
            }
        }
    }

    fn find_spotify_session(
        manager: &GlobalSystemMediaTransportControlsSessionManager,
    ) -> Option<GlobalSystemMediaTransportControlsSession> {
        if let Ok(current) = manager.GetCurrentSession() {
            if let Ok(aumid) = current.SourceAppUserModelId() {
                if is_spotify_source_id(&aumid.to_string_lossy()) {
                    return Some(current);
                }
            }
        }

        if let Ok(sessions) = manager.GetSessions() {
            if let Ok(count) = sessions.Size() {
                for idx in 0..count {
                    if let Ok(session) = sessions.GetAt(idx) {
                        if let Ok(aumid) = session.SourceAppUserModelId() {
                            if is_spotify_source_id(&aumid.to_string_lossy()) {
                                return Some(session);
                            }
                        }
                    }
                }
            }
        }

        None
    }

    fn read_spotify_snapshot(
        manager: &GlobalSystemMediaTransportControlsSessionManager,
    ) -> SmtcSnapshot {
        let Some(session) = find_spotify_session(manager) else {
            return SmtcSnapshot::default();
        };

        let is_playing = session
            .GetPlaybackInfo()
            .and_then(|info| info.PlaybackStatus())
            .map(|status| status == GlobalSystemMediaTransportControlsSessionPlaybackStatus::Playing)
            .unwrap_or(false);

        let (artist, title) = match session.TryGetMediaPropertiesAsync().and_then(|op| op.get()) {
            Ok(props) => {
                let artist = props
                    .Artist()
                    .map(|s| s.to_string_lossy())
                    .unwrap_or_default();
                let title = props
                    .Title()
                    .map(|s| s.to_string_lossy())
                    .unwrap_or_default();
                (artist, title)
            }
            Err(_) => (String::new(), String::new()),
        };

        SmtcSnapshot {
            spotify_connected: true,
            is_playing,
            artist,
            title,
        }
    }

    fn signal(pair: &(Mutex<bool>, Condvar)) {
        let (lock, cvar) = pair;
        if let Ok(mut dirty) = lock.lock() {
            *dirty = true;
            cvar.notify_one();
        }
    }

    pub fn run_smtc_loop<F>(
        stop: Arc<AtomicBool>,
        wake: Arc<(Mutex<bool>, Condvar)>,
        on_update: F,
    )
    where
        F: Fn(SmtcSnapshot) + Send + 'static,
    {
        let _com = ComGuard::init_mta();

        let mut last_snapshot: Option<SmtcSnapshot> = None;
        let mut manager: Option<GlobalSystemMediaTransportControlsSessionManager> = None;
        let mut attached_session_id: Option<String> = None;
        let mut attached_session: Option<GlobalSystemMediaTransportControlsSession> = None;
        let mut media_token = None;
        let mut playback_token = None;
        let mut sessions_token = None;

        while !stop.load(Ordering::Acquire) {
            if manager.is_none() {
                if let Ok(op) = GlobalSystemMediaTransportControlsSessionManager::RequestAsync() {
                    if let Ok(mgr) = op.get() {
                        let wake_ev = Arc::clone(&wake);
                        let handler = TypedEventHandler::new(move |_, _| {
                            signal(&wake_ev);
                            Ok(())
                        });
                        sessions_token = mgr.CurrentSessionChanged(&handler).ok();
                        manager = Some(mgr);
                    }
                }
            }

            if let Some(ref mgr) = manager {
                let current_spotify = find_spotify_session(mgr);
                let current_id = current_spotify
                    .as_ref()
                    .and_then(|s| s.SourceAppUserModelId().ok())
                    .map(|s| s.to_string_lossy());

                if current_id != attached_session_id {
                    if let Some(prev) = attached_session.take() {
                        if let Some(tok) = media_token.take() {
                            let _ = prev.RemoveMediaPropertiesChanged(tok);
                        }
                        if let Some(tok) = playback_token.take() {
                            let _ = prev.RemovePlaybackInfoChanged(tok);
                        }
                    }

                    if let Some(session) = current_spotify {
                        let wake_media = Arc::clone(&wake);
                        let media_handler = TypedEventHandler::new(move |_, _| {
                            signal(&wake_media);
                            Ok(())
                        });
                        media_token = session.MediaPropertiesChanged(&media_handler).ok();

                        let wake_play = Arc::clone(&wake);
                        let playback_handler = TypedEventHandler::new(move |_, _| {
                            signal(&wake_play);
                            Ok(())
                        });
                        playback_token = session.PlaybackInfoChanged(&playback_handler).ok();

                        attached_session = Some(session);
                    }
                    attached_session_id = current_id;
                }

                let snap = read_spotify_snapshot(mgr);
                if last_snapshot.as_ref() != Some(&snap) {
                    last_snapshot = Some(snap.clone());
                    on_update(snap);
                }
            }

            // Wait for event signal or periodic 1s safety check (also catches newly launched Spotify).
            let (lock, cvar) = &*wake;
            if let Ok(guard) = lock.lock() {
                if !*guard && !stop.load(Ordering::Acquire) {
                    let (mut guard, _) = cvar
                        .wait_timeout(guard, Duration::from_millis(1000))
                        .unwrap_or_else(|e| e.into_inner());
                    *guard = false;
                } else {
                    let mut g = guard;
                    *g = false;
                }
            }
        }

        if let Some(prev) = attached_session.take() {
            if let Some(tok) = media_token.take() {
                let _ = prev.RemoveMediaPropertiesChanged(tok);
            }
            if let Some(tok) = playback_token.take() {
                let _ = prev.RemovePlaybackInfoChanged(tok);
            }
        }
        if let (Some(mgr), Some(tok)) = (manager.take(), sessions_token.take()) {
            let _ = mgr.RemoveCurrentSessionChanged(tok);
        }
    }
}
