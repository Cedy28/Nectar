import { useCallback, useEffect, useRef, useState } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import { getCurrentWebviewWindow } from '@tauri-apps/api/webviewWindow';
import { HeaderBar } from './HeaderBar';
import { TrackStatusCard } from './TrackStatusCard';
import { SpectrumCanvas } from './SpectrumCanvas';
import { BandSliders } from './BandSliders';
import type { AuraEqSnapshot, EqMode, HeadphoneProfile } from './types';
import './Equalizer.css';

const DEFAULT_LABELS = ['31', '62', '125', '250', '500', '1k', '2k', '4k', '8k', '16k'];
const DEFAULT_FREQS = [31, 62, 125, 250, 500, 1000, 2000, 4000, 8000, 16000];

const FALLBACK_SNAPSHOT: AuraEqSnapshot = {
  mode: 'smart',
  track: {
    trackKey: null,
    title: '',
    artist: '',
    isPlaying: false,
    spotifyConnected: false,
    analysisState: 'idle',
    crestFactorDb: null,
  },
  apo: {
    mode: 'dry_run_missing_apo',
    apoInstalled: false,
    includePresent: false,
    activeFilePath: 'C:\\ProgramData\\AuraEQ\\auraeq_active.txt',
    lastWriteEpochMs: null,
    writesSkippedDeadband: 0,
    configWarnings: [],
  },
  activeHeadphoneId: 'jbl-tune-520bt',
  headphones: [
    {
      id: 'jbl-tune-520bt',
      name: 'JBL Tune 520BT (Harman)',
      source: 'built-in',
      target: 'Harman Over-Ear 2018',
    },
    {
      id: 'laptop-speakers',
      name: 'Hoparlör (Laptop / Masaüstü)',
      source: 'built-in',
      target: 'Nearfield Balanced',
    },
  ],
  preampDb: 0,
  adaptiveGainsDb: new Array(10).fill(0),
  userOffsetsDb: new Array(10).fill(0),
  bands: DEFAULT_FREQS.map((freqHz, i) => ({
    freqHz,
    label: DEFAULT_LABELS[i],
    adaptiveDb: 0,
    userOffsetDb: 0,
    headphoneDb: 0,
  })),
};

export function EqualizerApp() {
  const [snapshot, setSnapshot] = useState<AuraEqSnapshot>(FALLBACK_SNAPSHOT);
  const [importError, setImportError] = useState<string | null>(null);
  const [importSuccess, setImportSuccess] = useState<string | null>(null);

  const priorModeRef = useRef<EqMode>('smart');
  const feedbackTimerRef = useRef<number | null>(null);

  const showImportFeedback = useCallback((kind: 'success' | 'error', message: string) => {
    if (feedbackTimerRef.current !== null) {
      window.clearTimeout(feedbackTimerRef.current);
    }
    if (kind === 'success') {
      setImportError(null);
      setImportSuccess(message);
    } else {
      setImportSuccess(null);
      setImportError(message);
    }
    feedbackTimerRef.current = window.setTimeout(() => {
      setImportError(null);
      setImportSuccess(null);
      feedbackTimerRef.current = null;
    }, 4000);
  }, []);

  useEffect(() => {
    let active = true;
    let unlisten: (() => void) | null = null;

    const fetchSnapshot = async () => {
      try {
        const snap = await invoke<AuraEqSnapshot>('auraeq_get_snapshot');
        if (active && snap) {
          setSnapshot(snap);
        }
      } catch {
        // Keep fallback snapshot in browser preview
      }
    };

    const hydrate = async () => {
      await invoke('auraeq_set_ui_visible', { visible: true }).catch(() => {});
      await fetchSnapshot();
      await invoke('on_demand_window_ready').catch(() => {});
    };

    void hydrate();

    Promise.resolve(
      listen('auraeq://snapshot-changed', () => {
        if (active) {
          void fetchSnapshot();
        }
      })
    )
      .then((fn) => {
        if (active) {
          unlisten = fn;
        } else {
          fn();
        }
      })
      .catch(() => {});

    return () => {
      active = false;
      if (unlisten) {
        unlisten();
        unlisten = null;
      }
      if (feedbackTimerRef.current !== null) {
        window.clearTimeout(feedbackTimerRef.current);
      }
      void invoke('auraeq_set_ui_visible', { visible: false }).catch(() => {});
    };
  }, []);

  const handleModeChange = useCallback(async (mode: EqMode) => {
    setSnapshot((prev) => ({ ...prev, mode }));
    try {
      const snap = await invoke<AuraEqSnapshot>('auraeq_set_eq_mode', { mode });
      if (snap) setSnapshot(snap);
    } catch {}
  }, []);

  const handleSelectHeadphone = useCallback(async (profileId: string) => {
    setSnapshot((prev) => ({ ...prev, activeHeadphoneId: profileId }));
    try {
      const snap = await invoke<AuraEqSnapshot>('auraeq_set_headphone_profile', { profileId });
      if (snap) setSnapshot(snap);
    } catch {}
  }, []);

  const handleImportAutoEq = useCallback(
    async (name: string, rawContent: string) => {
      try {
        const profile = await invoke<HeadphoneProfile>('auraeq_import_autoeq_file', {
          name,
          rawContent,
        });
        const snap = await invoke<AuraEqSnapshot>('auraeq_set_headphone_profile', {
          profileId: profile.id,
        });
        if (snap) setSnapshot(snap);
        showImportFeedback('success', `"${profile.name}" profili içe aktarıldı.`);
      } catch (err) {
        const msg =
          typeof err === 'string'
            ? err
            : err instanceof Error
              ? err.message
              : 'AutoEQ dosyası içe aktarılamadı.';
        showImportFeedback('error', msg);
      }
    },
    [showImportFeedback]
  );

  const handleOffsetsChange = useCallback(async (offsets: number[], saveForTrack: boolean) => {
    setSnapshot((prev) => ({
      ...prev,
      userOffsetsDb: offsets,
      bands: prev.bands.map((b, i) => ({
        ...b,
        userOffsetDb: offsets[i] ?? 0,
      })),
    }));
    try {
      const snap = await invoke<AuraEqSnapshot>('auraeq_set_user_offsets', {
        offsets,
        saveForTrack,
      });
      if (snap) setSnapshot(snap);
    } catch {}
  }, []);

  const handleReset = useCallback(async () => {
    const zeros = new Array(10).fill(0);
    setSnapshot((prev) => ({
      ...prev,
      userOffsetsDb: zeros,
      bands: prev.bands.map((b) => ({ ...b, userOffsetDb: 0 })),
    }));
    try {
      const snap = await invoke<AuraEqSnapshot>('auraeq_reset_user_offsets');
      if (snap) setSnapshot(snap);
    } catch {}
  }, []);

  const handleBypassDown = useCallback(() => {
    priorModeRef.current = snapshot.mode;
    if (snapshot.mode !== 'bypass') {
      void handleModeChange('bypass');
    }
  }, [snapshot.mode, handleModeChange]);

  const handleBypassUp = useCallback(() => {
    const restore = priorModeRef.current;
    if (restore !== 'bypass') {
      void handleModeChange(restore);
    }
  }, [handleModeChange]);

  const handleReanalyze = useCallback(async () => {
    try {
      const snap = await invoke<AuraEqSnapshot>('auraeq_reanalyze_current_track');
      if (snap) setSnapshot(snap);
    } catch {}
  }, []);

  const handleCloseWindow = useCallback(() => {
    void invoke('auraeq_set_ui_visible', { visible: false }).catch(() => {});
    void getCurrentWebviewWindow().close().catch(() => {});
  }, []);

  return (
    <div className="eq-window">
      <HeaderBar
        spotifyConnected={snapshot.track.spotifyConnected}
        headphones={snapshot.headphones}
        activeHeadphoneId={snapshot.activeHeadphoneId}
        onSelectHeadphone={handleSelectHeadphone}
        onImportAutoEq={handleImportAutoEq}
        onImportClientError={(msg) => showImportFeedback('error', msg)}
        onCloseWindow={handleCloseWindow}
        importError={importError}
        importSuccess={importSuccess}
      />

      <main className="eq-main">
        <TrackStatusCard
          track={snapshot.track}
          mode={snapshot.mode}
          preampDb={snapshot.preampDb}
          apo={snapshot.apo}
          onModeChange={handleModeChange}
          onReanalyze={handleReanalyze}
        />

        <SpectrumCanvas
          bands={snapshot.bands}
          mode={snapshot.mode}
          activeHeadphoneId={snapshot.activeHeadphoneId}
        />

        <BandSliders
          bands={snapshot.bands}
          mode={snapshot.mode}
          userOffsets={snapshot.userOffsetsDb}
          onOffsetsChange={handleOffsetsChange}
          onReset={handleReset}
          onBypassDown={handleBypassDown}
          onBypassUp={handleBypassUp}
        />
      </main>
    </div>
  );
}
