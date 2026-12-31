# Nectar Hibrit Native Mimari Planı (Yol 2 — Ayrı Proje)

> **Hedef:** Sürekli açık masaüstü yüzeylerini WebView2'den çıkarıp **Rust + DirectComposition / Direct2D / DirectWrite** üzerine taşıyarak boşta **25–60 MB RAM** ve **minimal iGPU VRAM** elde etmek; nadir açılan karmaşık panelleri (`settings`, `calendar`, `equalizer`) ise **on-demand WebView2** olarak bırakmak.
>
> **Kapsam Kuralı:** Bu belge ayrı proje olarak geliştirilecek v2 mimarisi içindir; mevcut `kua8/Nectar` fork'u Yol 1 (WebView2 optimize) üzerinde %100 piksel eşliğiyle yaşamaya devam eder.

---

## 1. Mimari Özet

```mermaid
flowchart TB
    Core["nectar-core (Rust)<br/>Ayarlar · Medya (SMTC) · Ses (WASAPI)<br/>Pencere/Hook/AppBar · AuraEQ · Takvim Sync"]
    Core --> Notch["Native Surface: Notch<br/>DirectComposition + Direct2D + DirectWrite"]
    Core --> Dock["Native Surface: Dock<br/>DirectComposition + Direct2D + WIC Icons"]
    Core --> Overlay["Native Surface: Overlay<br/>Ses / Parlaklık HUD (Compact Band)"]
    Core -.->|"IPC / On-Demand<br/>(Boşta 0 MB)"| Settings["WebView2: Settings"]
    Core -.->|"IPC / On-Demand<br/>(Boşta 0 MB)"| Calendar["WebView2: Calendar"]
    Core -.->|"IPC / On-Demand<br/>(Boşta 0 MB)"| Eq["WebView2: Equalizer (AuraEQ)"]
```

| Katman | Teknoloji | Sürekli RAM |
|---|---|---|
| Çekirdek & servisler | Rust (`windows` crate, `tokio` / worker threads) | ~12–20 MB |
| `notch`, `dock`, `overlay` | DirectComposition + Direct2D 1.3 + DirectWrite + WIC | ~12–35 MB |
| `settings`, `calendar`, `equalizer` | On-demand WebView2 (açılınca spawn, kapanınca destroy) | **0 MB** (kapalıyken) |
| **Toplam (boşta)** | | **~25–60 MB** |

---

## 2. Neden Bu Mimari?

1. **WebView2 taban maliyeti sıfırlanır:** Chromium Browser + GPU + V8/Blink/Skia süreci yalnızca kullanıcı ayarlar/takvim/equalizer açtığında yaşar.
2. **Hibrit GPU dostu:** DirectComposition swapchain'leri D3D11/DXGI ile düşük güç adaptöründe (iGPU) çalışır; harici GPU'yu (dGPU) uyandırmaz.
3. **Gerçek masaüstü efektleri (opsiyonel):** Mevcut `surfaces.css` şeffaf WebView2 penceresinde gerçek blur yapamadığı için duvar kağıdı kopyası çiziyor. Native tarafta DWM/DirectComposition backdrop blur (`D2D1_EFFECT_GAUSSIANBLUR` + `DXGI`) daha düşük maliyetle gerçek cam efekti verebilir.
4. **Mevcut Rust kodu yeniden kullanılır:** Mevcut projedeki `26.8K` satır Rust (medya, WASAPI, Wi-Fi/Bluetooth, AppBar, AuraEQ, CalDAV/ICS, görev çubuğu koruması) doğrudan `nectar-core` crate'ine taşınır.

---

## 3. Tasarım & Görünüm Eşliği Riskleri (Önceden Kabul Edilmesi Gerekenler)

Tasarımın %97–99 aynı olması hedeflenir; piksel düzeyinde fark çıkacak alanlar ve azaltma yöntemleri:

| Alan | Fark Riski | Azaltma Yöntemi |
|---|---|---|
| **Font rendering** | DirectWrite ≠ Chromium/Skia kerning ve anti-aliasing | `D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE` + aynı Segoe UI / SF font ağırlıkları + CSS pikselinden 1:1 DIP dönüşümü |
| **`SurfaceShape` eğrileri** | Path rasterization küçük fark | Mevcut `src/components/SurfaceShape.tsx` SVG `silhouette()` matematiğini birebir `ID2D1PathGeometry` (arc + line) olarak port et |
| **Gölgeler / Glass / Grain** | `box-shadow` ve `saturate()` + noise | Offscreen `ID2D1Effect` (`GaussianBlur`, `ColorMatrix`, `Flood`) + prosedürel 128×128 noise bitmap brush |
| **Medya ambient glow** | `blur(52px)` | 64×36 küçültülmüş albüm kapağı → `ID2D1Effect(GaussianBlur)` → GPU scale (sıfır maliyet) |
| **Yay animasyonları** | `framer-motion` spring hissi | `stiffness: 480, damping: 36` sönümlü harmonik osilatörü sabit `dt` / `DComposition` frame sync ile port et |
| **İkonlar & Emoji** | SVG/emoji tutarlılığı | `lucide` ve SF SVG'leri build-time vektör/bitmap atlas olarak paketle; emoji için `D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT` |
| **RTL / Çok dil** | Arapça/Çince hizalama | DirectWrite `IDWriteTextLayout` `SetReadingDirection` |

---

## 4. Önerilen Proje (Workspace) Yapısı

```text
nectar-native/
├── Cargo.toml                  # Workspace
├── crates/
│   ├── nectar-core/            # Mevcut src-tauri'den UI-bağımsız Rust modülleri
│   │   ├── appbar.rs           # Shell_TrayWnd / ABM_* (değişmeden güvenli)
│   │   ├── media.rs            # SMTC + kapak paleti + FFT görselleştirici
│   │   ├── system.rs           # Ses, parlaklık, Wi-Fi, BT, güç, metrikler
│   │   ├── settings.rs         # settings.json + tema token'ları
│   │   └── auraeq/             # Mevcut DSP + APO modülü
│   ├── nectar-render/          # DirectComposition + D2D/DWrite + Spring engine
│   │   ├── device.rs           # iGPU tercihli DXGI/D3D11 cihazı + DeviceLost recovery
│   │   ├── surface.rs          # WS_EX_NOREDIRECTIONBITMAP + DComp Visual + SwapChain
│   │   ├── shape.rs            # SurfaceShape -> ID2D1PathGeometry port
│   │   ├── anim.rs             # Critically damped spring scheduler (VSync driven)
│   │   └── atlas.rs            # Icon / thumbnail LRU cache (GPU texture)
│   ├── nectar-surfaces/        # Sürekli açık 3 native yüzey
│   │   ├── overlay.rs          # Faz 1 PoC: ses/parlaklık bandı
│   │   ├── notch.rs            # Faz 2: notch + kompakt medya + bağlantılar
│   │   └── dock.rs             # Faz 3: dock + önizleme + drag-drop + sağ tık menü
│   └── nectar-companion/       # Faz 4: On-demand Tauri/WebView2 (Settings/Calendar/EQ)
└── ui-companion/               # Mevcut src/ içinden sadece Settings, Calendar, Equalizer
```

---

## 5. Pencere, DPI ve Görev Çubuğu Kuralları

1. **Görev çubuğu güvenliği (`Shell_TrayWnd`):** Mevcut `NECTAR_RESTARTING`, crash-recovery marker, `ctrl_handler` ve `ABM_REMOVE` çıkışı `nectar-core/appbar.rs`'te birebir korunur.
2. **Swapchain boyutlandırma:**
   - Her yüzey yalnızca aktif sınırlarını kaplar (`WS_EX_NOREDIRECTIONBITMAP | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE`).
   - Animasyon bittiğinde (idle) swapchain yalnızca gereken `W × H` bandına çekilir ve render loop **uykuya geçer** (0% CPU, 0 frame/s).
3. **Click-through:** `WM_NCHITTEST` + bölgesel `HRGN` veya mevcut mouse hook ile şeffaf alanlar tıklamayı alt pencereye geçirir.
4. **Hibrit GPU seçimi:** `IDXGIFactory6::EnumAdapterByGpuPreference(DXGI_GPU_PREFERENCE_MINIMUM_POWER)` ile dGPU'nun uyanması engellenir.
5. **Multi-DPI / Device Lost:** `WM_DPICHANGED` ve `DXGI_ERROR_DEVICE_REMOVED` için tüm D2D resource'larını yeniden kuran tek `rebuild_resources()` yolu baştan tasarlanır.

---

## 6. Faz Bazlı Uygulama Yol Haritası

| Faz | Çıktı | Doğrulama Kriteri |
|---|---|---|
| **Faz 0 — Altyapı** | `nectar-core` + `nectar-render` (iGPU D3D11 + DComp + spring motoru) | Boş şeffaf DComp penceresi < 10 MB RAM, 0% idle CPU, `DeviceLost` testi |
| **Faz 1 — Overlay PoC** | Native ses & parlaklık bandı (`overlay`) | Mevcut `Overlay.tsx` ile yan yana görsel eşlik, < 15 MB RAM, 60/120Hz akıcılık |
| **Faz 2 — Notch** | Native `notch` (saat, medya + ambient glow, shelf, kontrol merkezi, BT/Wi-Fi) | Tüm modlar (`fixed`/`smart`/`peek`), tema stilleri (`solid`/`material`/`frosted`/`liquid`) |
| **Faz 3 — Dock** | Native `dock` (ikonlar, magnify animasyonu, önizleme, context menu, drag-drop) | Görev çubuğu/AppBar sıfır bozulma, `Win+1..9` ve live preview |
| **Faz 4 — Companion** | `settings`, `calendar`, `equalizer` on-demand WebView2 bağlantısı | Kapatılınca WebView2 süreçleri tamamen sonlanır, boşta toplam **25–60 MB RAM** |

---

## 7. Başarı Metrikleri (Hedef)

- **Boşta RAM (Private + Working Set):** `≤ 60 MB` (şu an `200–260 MB`)
- **Idle CPU:** `< 0.2%`
- **dGPU uyandırma:** `0` (tüm çizim iGPU'da)
- **Animasyon kare süresi:** `< 4 ms` @ 144 Hz (P99 < `8 ms`)
- **Görsel eşlik:** Tema/renk/radius/font/yay fiziği side-by-side karşılaştırmada ≥ %98 eşlik

---

## 8. Önerilen Crate'ler

- `windows` (Win32, Direct3D11, Direct2D, DirectWrite, DirectComposition, DXGI, WIC, Media_Control, UI_Shell)
- `serde` / `serde_json` (mevcut ayar/IPC uyumluluğu)
- `tokio` / `crossbeam-channel` (arka plan servisleri & UI mesaj kuyruğu)
- `tauri` (yalnızca `nectar-companion` ikilisinde, on-demand pencere yöneticisi olarak)
- **Not:** `winit` veya `eframe` yerine doğrudan ince Win32 + DComp katmanı tercih edilir; AppBar, `WS_EX_NOACTIVATE`, `WS_EX_NOREDIRECTIONBITMAP` ve `WM_DPICHANGED` üzerinde tam kontrol gerekir.
