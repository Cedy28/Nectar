//! Watches the Windows default audio render endpoint and maps headphones vs. speakers
//! to built-in AuraEQ profiles without overriding manual selections on the same device.

/// Built-in headphone profile identifier (JBL Tune 520BT Harman).
pub const HEADPHONE_PROFILE_ID: &str = "jbl-tune-520bt";

/// Built-in speaker profile identifier (Laptop / Desktop Nearfield).
pub const SPEAKER_PROFILE_ID: &str = "laptop-speakers";

/// Classifies a Windows audio render endpoint friendly name into a built-in AuraEQ profile ID.
/// Returns `None` when the name is ambiguous so the user's current profile is left untouched.
pub fn classify_output_device_profile(device_name: &str) -> Option<&'static str> {
    let lower = device_name
        .replace('İ', "i")
        .replace('I', "i")
        .to_lowercase();

    const HEADPHONE_KEYWORDS: &[&str] = &[
        "jbl",
        "520bt",
        "kulakl",
        "headphone",
        "headset",
        "earbud",
        "airpod",
        "buds",
        "hands-free",
        "bluetooth",
    ];
    if HEADPHONE_KEYWORDS.iter().any(|kw| lower.contains(kw)) {
        return Some(HEADPHONE_PROFILE_ID);
    }

    const SPEAKER_KEYWORDS: &[&str] = &[
        "speaker",
        "hoparl",
        "realtek",
        "built-in",
        "internal",
        "monitor",
        "hdmi",
        "displayport",
    ];
    if SPEAKER_KEYWORDS.iter().any(|kw| lower.contains(kw)) {
        return Some(SPEAKER_PROFILE_ID);
    }

    None
}

/// Returns `(endpoint_id, friendly_name)` for the current default Windows render endpoint.
#[cfg(windows)]
pub fn get_default_output_endpoint() -> Option<(String, String)> {
    windows_impl::get_default_output_endpoint()
}

#[cfg(not(windows))]
pub fn get_default_output_endpoint() -> Option<(String, String)> {
    None
}

#[cfg(windows)]
mod windows_impl {
    use windows::core::GUID;
    use windows::Win32::Foundation::PROPERTYKEY;
    use windows::Win32::Media::Audio::{
        eConsole, eRender, IMMDevice, IMMDeviceEnumerator, MMDeviceEnumerator,
    };
    use windows::Win32::System::Com::StructuredStorage::{
        PropVariantClear, PropVariantToStringAlloc,
    };
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_ALL,
        COINIT_MULTITHREADED, STGM_READ,
    };

    const PKEY_DEVICE_FRIENDLY_NAME: PROPERTYKEY = PROPERTYKEY {
        fmtid: GUID::from_u128(0xa45c254e_df1c_4efd_8020_67d146a850e0),
        pid: 14,
    };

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

    unsafe fn read_device_id(device: &IMMDevice) -> Option<String> {
        let raw = device.GetId().ok()?;
        let id = String::from_utf16_lossy(raw.as_wide());
        CoTaskMemFree(Some(raw.0 as *const _));
        Some(id)
    }

    unsafe fn read_device_name(device: &IMMDevice) -> String {
        let Ok(store) = device.OpenPropertyStore(STGM_READ) else {
            return String::new();
        };
        let Ok(mut value) = store.GetValue(&PKEY_DEVICE_FRIENDLY_NAME) else {
            return String::new();
        };
        let name = PropVariantToStringAlloc(&value)
            .ok()
            .map(|s| {
                let text = String::from_utf16_lossy(s.as_wide());
                CoTaskMemFree(Some(s.0 as *const _));
                text
            })
            .unwrap_or_default();
        let _ = PropVariantClear(&mut value);
        name
    }

    pub fn get_default_output_endpoint() -> Option<(String, String)> {
        let _com = ComGuard::init_mta();
        unsafe {
            let enumerator: IMMDeviceEnumerator =
                CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).ok()?;
            let device = enumerator.GetDefaultAudioEndpoint(eRender, eConsole).ok()?;
            let id = read_device_id(&device)?;
            let name = read_device_name(&device);
            Some((id, name))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_jbl_and_turkish_bluetooth_headphones() {
        assert_eq!(
            classify_output_device_profile("JBL Tune 520BT"),
            Some(HEADPHONE_PROFILE_ID)
        );
        assert_eq!(
            classify_output_device_profile(
                "Kulaklıklar (Bluetooth Ses için Intel Smart Sound Teknolojisi)"
            ),
            Some(HEADPHONE_PROFILE_ID)
        );
        assert_eq!(
            classify_output_device_profile("Headphones (Realtek(R) Audio)"),
            Some(HEADPHONE_PROFILE_ID)
        );
        assert_eq!(
            classify_output_device_profile("Efe's AirPods Pro"),
            Some(HEADPHONE_PROFILE_ID)
        );
    }

    #[test]
    fn classifies_laptop_and_desktop_speakers() {
        assert_eq!(
            classify_output_device_profile("Speakers (Realtek(R) Audio)"),
            Some(SPEAKER_PROFILE_ID)
        );
        assert_eq!(
            classify_output_device_profile("Hoparlör (Laptop)"),
            Some(SPEAKER_PROFILE_ID)
        );
        assert_eq!(
            classify_output_device_profile("LG Monitor (NVIDIA High Definition Audio)"),
            Some(SPEAKER_PROFILE_ID)
        );
        assert_eq!(
            classify_output_device_profile("HDMI Output"),
            Some(SPEAKER_PROFILE_ID)
        );
    }

    #[test]
    fn returns_none_for_ambiguous_device_names() {
        assert_eq!(classify_output_device_profile("Voicemeeter Input"), None);
        assert_eq!(classify_output_device_profile("CABLE Input"), None);
        assert_eq!(classify_output_device_profile(""), None);
    }
}
