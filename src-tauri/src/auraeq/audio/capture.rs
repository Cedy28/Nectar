//! WASAPI Process Loopback capture targeting only `Spotify.exe` with zero heap allocations
//! inside the audio capture loop.

use crate::auraeq::audio::AudioError;
use ringbuf::HeapProd;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::thread::JoinHandle;

/// Locates the running `Spotify.exe` process ID using Win32 ToolHelp snapshots.
#[cfg(windows)]
pub fn find_spotify_pid() -> Option<u32> {
    windows_impl::find_spotify_pid()
}

#[cfg(not(windows))]
pub fn find_spotify_pid() -> Option<u32> {
    None
}

/// Starts a background thread capturing `AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK`
/// audio strictly for `pid`'s process tree into a lock-free `ringbuf::HeapProd<f32>`.
/// Zero heap allocations occur inside the capture loop, and no PCM is persisted to disk.
pub fn start_process_loopback(
    pid: u32,
    producer: HeapProd<f32>,
    stop: Arc<AtomicBool>,
) -> Result<JoinHandle<()>, AudioError> {
    if pid == 0 {
        return Err(AudioError::InvalidPid(pid));
    }

    #[cfg(windows)]
    {
        std::thread::Builder::new()
            .name("auraeq-wasapi-loopback".to_string())
            .spawn(move || {
                let _ = windows_impl::run_loopback_capture(pid, producer, stop);
            })
            .map_err(|e| AudioError::Capture(format!("failed to spawn loopback thread: {e}")))
    }

    #[cfg(not(windows))]
    {
        let _ = (producer, stop);
        Err(AudioError::UnsupportedPlatform)
    }
}

#[cfg(windows)]
mod windows_impl {
    use crate::auraeq::audio::AudioError;
    use ringbuf::traits::Producer;
    use ringbuf::HeapProd;
    use std::mem::{align_of, size_of, zeroed};
    use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
    use std::sync::Arc;
    use windows::core::{implement, IUnknown, Interface, Ref};
    use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
    use windows::Win32::Foundation::{
        CloseHandle, HANDLE, INVALID_HANDLE_VALUE, WAIT_OBJECT_0, WAIT_TIMEOUT,
    };
    use windows::Win32::Media::Audio::{
        ActivateAudioInterfaceAsync, IActivateAudioInterfaceAsyncOperation,
        IActivateAudioInterfaceCompletionHandler, IActivateAudioInterfaceCompletionHandler_Impl,
        IAudioCaptureClient, IAudioClient, AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED,
        AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM, AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
        AUDCLNT_STREAMFLAGS_LOOPBACK, AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
        AUDIOCLIENT_ACTIVATION_PARAMS, AUDIOCLIENT_ACTIVATION_PARAMS_0,
        AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK, AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS,
        PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE, VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
        WAVEFORMATEX,
    };
    use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};
    use windows::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
        TH32CS_SNAPPROCESS,
    };
    use windows::Win32::System::Threading::{CreateEventW, SetEvent, WaitForSingleObject};

    const TARGET_SAMPLE_RATE_HZ: u32 = 48_000;
    const TARGET_CHANNELS: u16 = 2;
    const TARGET_BITS_PER_SAMPLE: u16 = 32;
    const WAVE_FORMAT_IEEE_FLOAT: u16 = 3;
    const VT_BLOB: u16 = 65;
    const WAIT_TIMEOUT_MS: u32 = 50;

    /// Binary-compatible `PROPVARIANT` (`VT_BLOB`) without a `Drop` impl calling
    /// `PropVariantClear` / `CoTaskMemFree` on stack-allocated activation params.
    #[repr(C)]
    struct RawBlobPropVariant {
        vt: u16,
        w_reserved1: u16,
        w_reserved2: u16,
        w_reserved3: u16,
        cb_size: u32,
        p_blob_data: *mut u8,
    }

    const _: () = assert!(size_of::<RawBlobPropVariant>() == size_of::<PROPVARIANT>());
    const _: () = assert!(align_of::<RawBlobPropVariant>() == align_of::<PROPVARIANT>());

    struct OwnedHandle(HANDLE);

    unsafe impl Send for OwnedHandle {}
    // SAFETY: HANDLE is only passed to thread-safe Win32 sync APIs (SetEvent,
    // WaitForSingleObject); CloseHandle executes exclusively in Drop once the last Arc drops.
    unsafe impl Sync for OwnedHandle {}

    impl Drop for OwnedHandle {
        fn drop(&mut self) {
            if !self.0.is_invalid() && self.0 != HANDLE::default() {
                unsafe {
                    let _ = CloseHandle(self.0);
                }
            }
        }
    }

    struct ComGuard(bool);

    impl ComGuard {
        fn init_mta() -> Self {
            let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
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

    #[implement(IActivateAudioInterfaceCompletionHandler)]
    struct ActivationHandler {
        event: Arc<OwnedHandle>,
        stop: Arc<AtomicBool>,
        result_hr: Arc<AtomicI32>,
    }

    impl IActivateAudioInterfaceCompletionHandler_Impl for ActivationHandler_Impl {
        fn ActivateCompleted(
            &self,
            _activate_operation: Ref<'_, IActivateAudioInterfaceAsyncOperation>,
        ) -> windows::core::Result<()> {
            self.result_hr.store(0, Ordering::Release);
            if !self.stop.load(Ordering::Acquire) {
                unsafe {
                    let _ = SetEvent(self.event.0);
                }
            }
            Ok(())
        }
    }

    pub fn find_spotify_pid() -> Option<u32> {
        let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) }.ok()?;
        if snapshot == INVALID_HANDLE_VALUE {
            return None;
        }
        let _guard = OwnedHandle(snapshot);

        let mut entry: PROCESSENTRY32W = unsafe { zeroed() };
        entry.dwSize = size_of::<PROCESSENTRY32W>() as u32;

        if unsafe { Process32FirstW(snapshot, &mut entry) }.is_err() {
            return None;
        }

        let mut matches = Vec::new();
        loop {
            let len = entry
                .szExeFile
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(entry.szExeFile.len());
            let name = String::from_utf16_lossy(&entry.szExeFile[..len]);
            if name.eq_ignore_ascii_case("spotify.exe") {
                matches.push((entry.th32ProcessID, entry.th32ParentProcessID));
            }
            if unsafe { Process32NextW(snapshot, &mut entry) }.is_err() {
                break;
            }
        }

        if matches.is_empty() {
            return None;
        }
        // Prefer the root Spotify.exe (whose parent is not another Spotify.exe) so
        // PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE covers the audio utility child.
        matches
            .iter()
            .find(|(_, ppid)| !matches.iter().any(|(pid, _)| pid == ppid))
            .or_else(|| matches.first())
            .map(|(pid, _)| *pid)
    }

    pub fn run_loopback_capture(
        pid: u32,
        mut producer: HeapProd<f32>,
        stop: Arc<AtomicBool>,
    ) -> Result<(), AudioError> {
        let _com = ComGuard::init_mta();

        let activation_event = unsafe { CreateEventW(None, false, false, None) }
            .map_err(|e| AudioError::Capture(format!("CreateEventW activation failed: {e}")))?;
        let activation_event_guard = Arc::new(OwnedHandle(activation_event));

        let sample_event = unsafe { CreateEventW(None, false, false, None) }
            .map_err(|e| AudioError::Capture(format!("CreateEventW sample failed: {e}")))?;
        let sample_event_guard = OwnedHandle(sample_event);

        let mut activation_params = AUDIOCLIENT_ACTIVATION_PARAMS {
            ActivationType: AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
            Anonymous: AUDIOCLIENT_ACTIVATION_PARAMS_0 {
                ProcessLoopbackParams: AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS {
                    TargetProcessId: pid,
                    ProcessLoopbackMode: PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE,
                },
            },
        };

        let prop_variant = RawBlobPropVariant {
            vt: VT_BLOB,
            w_reserved1: 0,
            w_reserved2: 0,
            w_reserved3: 0,
            cb_size: size_of::<AUDIOCLIENT_ACTIVATION_PARAMS>() as u32,
            p_blob_data: (&mut activation_params as *mut AUDIOCLIENT_ACTIVATION_PARAMS).cast::<u8>(),
        };

        let completion_flag = Arc::new(AtomicI32::new(1));
        let handler: IActivateAudioInterfaceCompletionHandler = ActivationHandler {
            event: Arc::clone(&activation_event_guard),
            stop: Arc::clone(&stop),
            result_hr: Arc::clone(&completion_flag),
        }
        .into();

        let async_op = unsafe {
            ActivateAudioInterfaceAsync(
                VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
                &IAudioClient::IID,
                Some((&prop_variant as *const RawBlobPropVariant).cast::<PROPVARIANT>()),
                &handler,
            )
        }
        .map_err(|e| AudioError::Capture(format!("ActivateAudioInterfaceAsync failed: {e}")))?;

        // Wait until activation completes or stop is requested.
        loop {
            if stop.load(Ordering::Acquire) {
                return Ok(());
            }
            let wait = unsafe { WaitForSingleObject(activation_event_guard.0, WAIT_TIMEOUT_MS) };
            if wait == WAIT_OBJECT_0 || completion_flag.load(Ordering::Acquire) == 0 {
                break;
            }
        }

        let mut activate_hr = windows::core::HRESULT(0);
        let mut activated: Option<IUnknown> = None;
        unsafe { async_op.GetActivateResult(&mut activate_hr, &mut activated) }
            .map_err(|e| AudioError::Capture(format!("GetActivateResult failed: {e}")))?;
        activate_hr
            .ok()
            .map_err(|e| AudioError::Capture(format!("WASAPI activation rejected: {e}")))?;

        let audio_client: IAudioClient = activated
            .ok_or_else(|| AudioError::Capture("WASAPI returned null audio interface".into()))?
            .cast()
            .map_err(|e| AudioError::Capture(format!("IAudioClient cast failed: {e}")))?;

        let block_align = TARGET_CHANNELS * (TARGET_BITS_PER_SAMPLE / 8);
        let wfx = WAVEFORMATEX {
            wFormatTag: WAVE_FORMAT_IEEE_FLOAT,
            nChannels: TARGET_CHANNELS,
            nSamplesPerSec: TARGET_SAMPLE_RATE_HZ,
            nAvgBytesPerSec: TARGET_SAMPLE_RATE_HZ * block_align as u32,
            nBlockAlign: block_align,
            wBitsPerSample: TARGET_BITS_PER_SAMPLE,
            cbSize: 0,
        };

        let stream_flags = AUDCLNT_STREAMFLAGS_LOOPBACK
            | AUDCLNT_STREAMFLAGS_EVENTCALLBACK
            | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
            | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;

        unsafe {
            audio_client.Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                stream_flags,
                0,
                0,
                &wfx,
                None,
            )
        }
        .map_err(|e| AudioError::Capture(format!("IAudioClient::Initialize failed: {e}")))?;

        unsafe { audio_client.SetEventHandle(sample_event_guard.0) }
            .map_err(|e| AudioError::Capture(format!("IAudioClient::SetEventHandle failed: {e}")))?;

        let capture_client: IAudioCaptureClient = unsafe { audio_client.GetService() }
            .map_err(|e| AudioError::Capture(format!("GetService(IAudioCaptureClient) failed: {e}")))?;

        unsafe { audio_client.Start() }
            .map_err(|e| AudioError::Capture(format!("IAudioClient::Start failed: {e}")))?;

        let channels = TARGET_CHANNELS as usize;
        let sample_bytes = size_of::<f32>();

        // Hot capture loop: strictly ZERO heap allocations and zero disk writes.
        while !stop.load(Ordering::Acquire) {
            let wait = unsafe { WaitForSingleObject(sample_event_guard.0, WAIT_TIMEOUT_MS) };
            if wait == WAIT_TIMEOUT {
                continue;
            }
            if wait != WAIT_OBJECT_0 {
                let _ = unsafe { audio_client.Stop() };
                return Err(AudioError::Capture(format!(
                    "WaitForSingleObject failed with code {}",
                    wait.0
                )));
            }

            loop {
                let packet_frames = match unsafe { capture_client.GetNextPacketSize() } {
                    Ok(n) => n,
                    Err(e) => {
                        let _ = unsafe { audio_client.Stop() };
                        return Err(AudioError::Capture(format!(
                            "GetNextPacketSize failed: {e}"
                        )));
                    }
                };
                if packet_frames == 0 {
                    break;
                }

                let mut data_ptr: *mut u8 = std::ptr::null_mut();
                let mut frames_read: u32 = 0;
                let mut flags: u32 = 0;
                if let Err(e) = unsafe {
                    capture_client.GetBuffer(&mut data_ptr, &mut frames_read, &mut flags, None, None)
                } {
                    let _ = unsafe { audio_client.Stop() };
                    return Err(AudioError::Capture(format!("GetBuffer failed: {e}")));
                }

                let silent = (flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32) != 0 || data_ptr.is_null();
                if silent {
                    for _ in 0..frames_read {
                        let _ = producer.try_push(0.0);
                    }
                } else {
                    let frame_stride = channels * sample_bytes;
                    let base = data_ptr.cast_const();
                    for frame_idx in 0..frames_read as usize {
                        let frame_ptr = unsafe { base.add(frame_idx * frame_stride) };
                        let mut sum = 0.0_f32;
                        for ch in 0..channels {
                            let sample_ptr = unsafe { frame_ptr.add(ch * sample_bytes) }.cast::<f32>();
                            let s = unsafe { std::ptr::read_unaligned(sample_ptr) };
                            if s.is_finite() {
                                sum += s;
                            }
                        }
                        let mono = sum / channels as f32;
                        let _ = producer.try_push(mono);
                    }
                }

                if let Err(e) = unsafe { capture_client.ReleaseBuffer(frames_read) } {
                    let _ = unsafe { audio_client.Stop() };
                    return Err(AudioError::Capture(format!("ReleaseBuffer failed: {e}")));
                }
            }
        }

        let _ = unsafe { audio_client.Stop() };
        Ok(())
    }
}
