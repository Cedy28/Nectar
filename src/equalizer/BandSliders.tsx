import { useEffect, useRef, useState } from 'react';
import { RotateCcw, BookmarkCheck, GitCompareArrows } from 'lucide-react';
import type { EqBand, EqMode } from './types';

const DEBOUNCE_MS = 120;
const BAND_LABELS = ['31', '62', '125', '250', '500', '1K', '2K', '4K', '8K', '16K'];

export interface BandSlidersProps {
  bands: EqBand[];
  mode: EqMode;
  userOffsets: number[];
  onOffsetsChange: (offsets: number[], saveForTrack: boolean) => void;
  onReset: () => void;
  onBypassDown: () => void;
  onBypassUp: () => void;
}

function formatDb(value: number): string {
  const safe = Number.isFinite(value) ? value : 0;
  if (Math.abs(safe) < 0.05) return '0.0';
  return `${safe > 0 ? '+' : ''}${safe.toFixed(1)}`;
}

function normalizeOffsets(offsets: number[]): number[] {
  const out = new Array<number>(10).fill(0);
  for (let i = 0; i < 10; i++) {
    const val = offsets[i];
    out[i] = Number.isFinite(val) ? Math.min(12, Math.max(-12, val)) : 0;
  }
  return out;
}

export function BandSliders({
  bands,
  mode,
  userOffsets,
  onOffsetsChange,
  onReset,
  onBypassDown,
  onBypassUp,
}: BandSlidersProps) {
  const [draftOffsets, setDraftOffsets] = useState<number[]>(() =>
    normalizeOffsets(userOffsets)
  );
  const [holdingAb, setHoldingAb] = useState(false);

  const latestOffsetsRef = useRef<number[]>(normalizeOffsets(userOffsets));
  const debounceTimerRef = useRef<number | null>(null);
  const isHoldingRef = useRef(false);
  const onBypassUpRef = useRef(onBypassUp);
  onBypassUpRef.current = onBypassUp;

  useEffect(() => {
    if (debounceTimerRef.current !== null) return;
    const normalized = normalizeOffsets(userOffsets);
    latestOffsetsRef.current = normalized;
    setDraftOffsets(normalized);
  }, [userOffsets]);

  useEffect(() => {
    return () => {
      if (debounceTimerRef.current !== null) {
        window.clearTimeout(debounceTimerRef.current);
        debounceTimerRef.current = null;
      }
      if (isHoldingRef.current) {
        isHoldingRef.current = false;
        onBypassUpRef.current();
      }
    };
  }, []);

  const clearPendingTimer = () => {
    if (debounceTimerRef.current !== null) {
      window.clearTimeout(debounceTimerRef.current);
      debounceTimerRef.current = null;
    }
  };

  const handleSliderChange = (index: number, rawValue: string) => {
    const parsed = Number.parseFloat(rawValue);
    const clamped = Number.isFinite(parsed) ? Math.min(12, Math.max(-12, parsed)) : 0;

    const next = [...latestOffsetsRef.current];
    next[index] = clamped;
    latestOffsetsRef.current = next;
    setDraftOffsets(next);

    clearPendingTimer();
    debounceTimerRef.current = window.setTimeout(() => {
      debounceTimerRef.current = null;
      onOffsetsChange([...latestOffsetsRef.current], false);
    }, DEBOUNCE_MS);
  };

  const handleBandReset = (index: number) => {
    const next = [...latestOffsetsRef.current];
    next[index] = 0;
    latestOffsetsRef.current = next;
    setDraftOffsets(next);

    clearPendingTimer();
    debounceTimerRef.current = window.setTimeout(() => {
      debounceTimerRef.current = null;
      onOffsetsChange([...latestOffsetsRef.current], false);
    }, DEBOUNCE_MS);
  };

  const handleReset = () => {
    clearPendingTimer();
    const zeros = new Array<number>(10).fill(0);
    latestOffsetsRef.current = zeros;
    setDraftOffsets(zeros);
    onReset();
  };

  const handleSaveForTrack = () => {
    clearPendingTimer();
    onOffsetsChange([...latestOffsetsRef.current], true);
  };

  const beginBypassHold = () => {
    if (isHoldingRef.current) return;
    isHoldingRef.current = true;
    setHoldingAb(true);
    onBypassDown();
  };

  const endBypassHold = () => {
    if (!isHoldingRef.current) return;
    isHoldingRef.current = false;
    setHoldingAb(false);
    onBypassUp();
  };

  return (
    <section className="eq-card eq-sliders-card">
      <div className="eq-sliders-header">
        <div className="eq-sliders-title-group">
          <span className="eq-sliders-title">10-Bant Ekolayzır</span>
          <span className="eq-sliders-range">-12 / +12 dB</span>
        </div>

        <div className="eq-sliders-actions">
          <button type="button" onClick={handleReset} className="eq-btn eq-btn-sm">
            <RotateCcw size={12} style={{ color: 'rgba(255,255,255,0.6)' }} />
            <span>Sıfırla</span>
          </button>

          <button type="button" onClick={handleSaveForTrack} className="eq-btn eq-btn-sm">
            <BookmarkCheck size={12} style={{ color: '#0a84ff' }} />
            <span>Bu Şarkı İçin Kaydet</span>
          </button>

          <button
            type="button"
            onPointerDown={beginBypassHold}
            onPointerUp={endBypassHold}
            onPointerLeave={endBypassHold}
            onPointerCancel={endBypassHold}
            onKeyDown={(e) => {
              if ((e.key === ' ' || e.key === 'Enter') && !e.repeat) {
                e.preventDefault();
                beginBypassHold();
              }
            }}
            onKeyUp={(e) => {
              if (e.key === ' ' || e.key === 'Enter') {
                e.preventDefault();
                endBypassHold();
              }
            }}
            onBlur={endBypassHold}
            className={`eq-btn eq-btn-sm eq-btn-ab ${holdingAb ? 'holding' : ''}`}
          >
            <GitCompareArrows size={12} />
            <span>A/B Karşılaştır</span>
          </button>
        </div>
      </div>

      <div className={`eq-sliders-grid ${mode === 'bypass' ? 'bypass' : ''}`}>
        {BAND_LABELS.map((label, idx) => {
          const userVal = draftOffsets[idx] ?? 0;
          const adaptiveDb = bands[idx]?.adaptiveDb ?? 0;
          const showAdaptive = mode === 'smart' && Math.abs(adaptiveDb) >= 0.05;
          const fillPct = (Math.abs(userVal) / 12) * 50;

          return (
            <div key={label} className="eq-band-col">
              <span className={`eq-band-db ${Math.abs(userVal) >= 0.05 ? 'nonzero' : ''}`}>
                {formatDb(userVal)}
              </span>

              <span
                className={`eq-band-adaptive ${showAdaptive ? '' : 'hidden'}`}
                title={showAdaptive ? `Adaptif: ${formatDb(adaptiveDb)} dB` : undefined}
              >
                {showAdaptive ? `A${formatDb(adaptiveDb)}` : '·'}
              </span>

              <div className="eq-slider-stage">
                <div className="eq-zero-tick" />
                {Math.abs(userVal) >= 0.05 && mode !== 'bypass' && (
                  <div
                    className="eq-active-fill"
                    style={{
                      height: `${fillPct}%`,
                      bottom: userVal >= 0 ? '50%' : 'auto',
                      top: userVal < 0 ? '50%' : 'auto',
                    }}
                  />
                )}
                <input
                  type="range"
                  min={-12}
                  max={12}
                  step={0.5}
                  value={userVal}
                  aria-label={`${label} Hz`}
                  title="Çift tıkla: 0.0 dB"
                  data-mode={mode}
                  onChange={(e) => handleSliderChange(idx, e.target.value)}
                  onDoubleClick={() => handleBandReset(idx)}
                  className="eq-slider-vertical"
                />
              </div>

              <span className="eq-band-label">{label}</span>
            </div>
          );
        })}
      </div>
    </section>
  );
}
