import { useLayoutEffect, useRef, useState } from 'react';
import {
  Music2,
  ChevronDown,
  ChevronUp,
  Copy,
  Check,
  AlertTriangle,
  RotateCw,
} from 'lucide-react';
import type { ApoStatus, EqMode, TrackState } from './types';

const DEFAULT_APO_ACTIVE_PATH = 'C:\\ProgramData\\AuraEQ\\auraeq_active.txt';

export interface TrackStatusCardProps {
  track: TrackState;
  mode: EqMode;
  preampDb: number;
  apo: ApoStatus;
  onModeChange: (mode: EqMode) => void;
  onReanalyze?: () => void;
}

const MODE_OPTIONS: { id: EqMode; label: string }[] = [
  { id: 'smart', label: 'Akıllı' },
  { id: 'manual', label: 'Manuel' },
  { id: 'bypass', label: 'Bypass' },
];

function formatTrackLabel(track: TrackState): string {
  const artist = track.artist.trim();
  const title = track.title.trim();
  if (artist && title) return `${artist} — ${title}`;
  if (title) return title;
  if (artist) return artist;
  return 'Şarkı bekleniyor';
}

function getAnalysisLabel(state: TrackState['analysisState']): string {
  switch (state) {
    case 'analyzing':
      return 'Analiz ediliyor';
    case 'settled':
      return 'Analiz tamamlandı';
    case 'cached':
      return 'Önbellekten';
    default:
      return 'Beklemede';
  }
}

export function TrackStatusCard({
  track,
  mode,
  preampDb,
  apo,
  onModeChange,
  onReanalyze,
}: TrackStatusCardProps) {
  const [guideOpen, setGuideOpen] = useState(false);
  const [copied, setCopied] = useState(false);
  const [thumbStyle, setThumbStyle] = useState<{ left: number; width: number }>({
    left: 0,
    width: 0,
  });
  const [animateThumb, setAnimateThumb] = useState(false);

  const groupRef = useRef<HTMLDivElement | null>(null);
  const btnRefs = useRef<Record<EqMode, HTMLButtonElement | null>>({
    smart: null,
    manual: null,
    bypass: null,
  });
  const mountedRef = useRef(false);

  useLayoutEffect(() => {
    const updateThumb = (allowAnimate: boolean) => {
      const btn = btnRefs.current[mode];
      if (!btn) return;
      setAnimateThumb(allowAnimate);
      setThumbStyle({
        left: btn.offsetLeft,
        width: btn.offsetWidth,
      });
    };

    updateThumb(mountedRef.current);
    mountedRef.current = true;

    const container = groupRef.current;
    if (!container || typeof ResizeObserver === 'undefined') return;

    const observer = new ResizeObserver(() => {
      updateThumb(false);
    });
    observer.observe(container);
    return () => observer.disconnect();
  }, [mode]);

  const trackLabel = formatTrackLabel(track);
  const hasTrack = Boolean(track.artist.trim() || track.title.trim());
  const analysisLabel = getAnalysisLabel(track.analysisState);
  const isApoActive = apo.mode === 'active';
  const activeFilePath = apo.activeFilePath || DEFAULT_APO_ACTIVE_PATH;
  const includeLine = `Include: ${activeFilePath}`;

  const handleCopyInclude = async () => {
    try {
      await navigator.clipboard.writeText(includeLine);
      setCopied(true);
      window.setTimeout(() => setCopied(false), 1600);
    } catch {
      // Clipboard API may be blocked in non-secure contexts
    }
  };

  return (
    <section className="eq-card eq-track-card">
      <div className="eq-track-row">
        <div className="eq-track-left">
          <div className="eq-track-icon">
            <Music2
              size={16}
              style={{ color: track.isPlaying ? '#ffffff' : 'rgba(255,255,255,0.55)' }}
            />
          </div>
          <div className="eq-track-info">
            <p className={`eq-track-title ${hasTrack ? '' : 'empty'}`} title={trackLabel}>
              {trackLabel}
            </p>
            <div className="eq-track-meta">
              <span className="eq-meta-status">
                <span
                  className={`eq-dot ${
                    track.analysisState === 'settled' || track.analysisState === 'cached'
                      ? 'green'
                      : track.analysisState === 'analyzing'
                        ? 'blue pulse'
                        : ''
                  }`}
                />
                <span>{analysisLabel}</span>
              </span>
              <span className="eq-meta-sep">·</span>
              <span className="eq-mono">
                Preamp {preampDb > 0 ? '+' : ''}
                {preampDb.toFixed(1)} dB
              </span>
              {track.crestFactorDb !== null && Number.isFinite(track.crestFactorDb) && (
                <>
                  <span className="eq-meta-sep">·</span>
                  <span className="eq-mono">Crest {track.crestFactorDb.toFixed(1)} dB</span>
                </>
              )}
              <span className="eq-meta-sep">·</span>
              {isApoActive ? (
                <span style={{ color: 'rgba(255,255,255,0.85)' }}>APO Aktif</span>
              ) : (
                <button
                  type="button"
                  onClick={() => setGuideOpen((prev) => !prev)}
                  className="eq-warn-link"
                >
                  <span>APO: Simülasyon Modu</span>
                  {guideOpen ? <ChevronUp size={12} /> : <ChevronDown size={12} />}
                </button>
              )}

              {track.trackKey && onReanalyze && (
                <button
                  type="button"
                  onClick={onReanalyze}
                  title="Bu şarkıyı baştan analiz et (elle kayıtlı ayarlar korunur)"
                  className="eq-pill-btn"
                >
                  <RotateCw size={10} />
                  <span>Yeniden Analiz</span>
                </button>
              )}
            </div>
          </div>
        </div>

        {/* Apple Sliding Segmented Control */}
        <div ref={groupRef} role="group" aria-label="EQ Modu" className="eq-segmented">
          {thumbStyle.width > 0 && (
            <div
              aria-hidden="true"
              className={`eq-seg-thumb ${animateThumb ? 'animate' : ''}`}
              style={{
                width: `${thumbStyle.width}px`,
                transform: `translateX(${thumbStyle.left}px)`,
              }}
            />
          )}
          {MODE_OPTIONS.map(({ id, label }) => {
            const active = mode === id;
            return (
              <button
                key={id}
                ref={(el) => {
                  btnRefs.current[id] = el;
                }}
                type="button"
                aria-pressed={active}
                onClick={() => onModeChange(id)}
                className={`eq-seg-btn ${active ? 'active' : ''}`}
              >
                {label}
              </button>
            );
          })}
        </div>
      </div>

      {!isApoActive && guideOpen && (
        <div className="eq-guide-box">
          <div style={{ minWidth: 0 }}>
            <strong style={{ color: '#fff' }}>Kurulum:</strong> Equalizer APO{' '}
            <code className="eq-code">config.txt</code> dosyasına ekleyin:{' '}
            <code className="eq-code">{includeLine}</code>
          </div>
          <button type="button" onClick={handleCopyInclude} className="eq-btn eq-btn-sm">
            {copied ? <Check size={12} style={{ color: '#34c759' }} /> : <Copy size={12} />}
            <span>{copied ? 'Kopyalandı' : 'Kopyala'}</span>
          </button>
        </div>
      )}

      {apo.configWarnings && apo.configWarnings.length > 0 && (
        <div className="eq-warning-box">
          <AlertTriangle size={14} style={{ flexShrink: 0, marginTop: 1, color: '#fcd34d' }} />
          <div style={{ minWidth: 0 }}>
            {apo.configWarnings.map((warning) => (
              <div key={warning}>{warning}</div>
            ))}
          </div>
        </div>
      )}
    </section>
  );
}
