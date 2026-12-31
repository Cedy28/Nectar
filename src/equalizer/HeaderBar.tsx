import { useEffect, useRef, useState, type ChangeEvent } from 'react';
import {
  Headphones,
  Volume2,
  Upload,
  AlertCircle,
  CheckCircle2,
  Power,
  ChevronDown,
  Check,
} from 'lucide-react';
import type { HeadphoneProfile } from './types';

const MAX_AUTOEQ_BYTES = 65_536;
const DEFAULT_HEADPHONE_LABEL = 'JBL Tune 520BT (Harman)';

export interface HeaderBarProps {
  spotifyConnected: boolean;
  headphones: HeadphoneProfile[];
  activeHeadphoneId: string;
  onSelectHeadphone: (profileId: string) => void;
  onImportAutoEq: (name: string, rawContent: string) => Promise<void> | void;
  onImportClientError?: (message: string) => void;
  onCloseWindow: () => void;
  importError?: string | null;
  importSuccess?: string | null;
}

export function HeaderBar({
  spotifyConnected,
  headphones,
  activeHeadphoneId,
  onSelectHeadphone,
  onImportAutoEq,
  onImportClientError,
  onCloseWindow,
  importError,
  importSuccess,
}: HeaderBarProps) {
  const fileInputRef = useRef<HTMLInputElement | null>(null);
  const dropdownRef = useRef<HTMLDivElement | null>(null);
  const [menuOpen, setMenuOpen] = useState(false);

  const profileOptions: HeadphoneProfile[] =
    headphones.length === 0
      ? [
          {
            id: 'jbl-tune-520bt',
            name: DEFAULT_HEADPHONE_LABEL,
            source: 'built-in',
            target: 'Harman Over-Ear 2018',
          },
        ]
      : headphones;

  const activeProfile =
    profileOptions.find((hp) => hp.id === activeHeadphoneId) ?? profileOptions[0];

  useEffect(() => {
    if (!menuOpen) return;

    const handlePointerDown = (event: MouseEvent) => {
      if (dropdownRef.current && !dropdownRef.current.contains(event.target as Node)) {
        setMenuOpen(false);
      }
    };

    const handleKeyDown = (event: KeyboardEvent) => {
      if (event.key === 'Escape') {
        setMenuOpen(false);
      }
    };

    document.addEventListener('mousedown', handlePointerDown);
    document.addEventListener('keydown', handleKeyDown);
    return () => {
      document.removeEventListener('mousedown', handlePointerDown);
      document.removeEventListener('keydown', handleKeyDown);
    };
  }, [menuOpen]);

  const handleOpenPicker = () => {
    fileInputRef.current?.click();
  };

  const handleFileChange = async (event: ChangeEvent<HTMLInputElement>) => {
    const file = event.target.files?.[0];
    event.target.value = '';
    if (!file) return;

    if (file.size > MAX_AUTOEQ_BYTES) {
      onImportClientError?.('AutoEQ dosyası en fazla 64 KB olabilir.');
      return;
    }

    try {
      const rawContent = await file.text();
      const byteLength = new TextEncoder().encode(rawContent).length;
      if (byteLength > MAX_AUTOEQ_BYTES) {
        onImportClientError?.('AutoEQ dosyası en fazla 64 KB olabilir.');
        return;
      }
      const cleanName = file.name.replace(/\.txt$/i, '').trim() || 'Özel Kulaklık';
      await onImportAutoEq(cleanName, rawContent);
    } catch {
      onImportClientError?.('AutoEQ dosyası okunamadı.');
    }
  };

  return (
    <header className="eq-header-bar">
      <div className="eq-header-row">
        {/* Brand */}
        <div className="eq-brand">
          <svg width="28" height="28" viewBox="0 0 64 64" fill="none" aria-hidden="true">
            <defs>
              <linearGradient id="nectar-auraeq-tile-bg" x1="0" y1="0" x2="0" y2="1">
                <stop offset="0%" stopColor="#1c1c22" />
                <stop offset="100%" stopColor="#0d0d12" />
              </linearGradient>
            </defs>
            <rect
              x="3"
              y="3"
              width="58"
              height="58"
              rx="13"
              fill="url(#nectar-auraeq-tile-bg)"
              stroke="rgba(255,255,255,0.14)"
              strokeWidth="1.2"
            />
            <rect x="13.2" y="24" width="4.8" height="16" rx="2.4" fill="rgba(255,255,255,0.52)" />
            <rect x="21.4" y="18.2" width="4.8" height="27.6" rx="2.4" fill="rgba(255,255,255,0.85)" />
            <rect x="29.6" y="13.8" width="4.8" height="36.4" rx="2.4" fill="#0a84ff" />
            <circle cx="32" cy="21.8" r="3.4" fill="#0a84ff" />
            <circle cx="32" cy="21.8" r="1.9" fill="#f5f5f7" />
            <rect x="37.8" y="18.2" width="4.8" height="27.6" rx="2.4" fill="rgba(255,255,255,0.85)" />
            <rect x="46" y="24" width="4.8" height="16" rx="2.4" fill="rgba(255,255,255,0.52)" />
          </svg>
          <h1 className="eq-brand-title">AuraEQ</h1>
        </div>

        {/* Controls */}
        <div className="eq-header-controls">
          <span className="eq-spotify-pill">
            <span className={`eq-dot ${spotifyConnected ? 'green pulse' : ''}`} />
            <span>{spotifyConnected ? 'Spotify Bağlı' : 'Spotify Bekleniyor'}</span>
          </span>

          <div ref={dropdownRef} className="eq-dropdown">
            <button
              type="button"
              aria-label="Kulaklık profili"
              aria-haspopup="listbox"
              aria-expanded={menuOpen}
              onClick={() => setMenuOpen((prev) => !prev)}
              className={`eq-dropdown-trigger ${menuOpen ? 'open' : ''}`}
            >
              {activeHeadphoneId.includes('speaker') ? (
                <Volume2 size={14} style={{ color: 'rgba(255,255,255,0.6)', flexShrink: 0 }} />
              ) : (
                <Headphones size={14} style={{ color: 'rgba(255,255,255,0.6)', flexShrink: 0 }} />
              )}
              <span className="eq-dropdown-label">{activeProfile.name}</span>
              <ChevronDown size={12} className="eq-dropdown-chevron" />
            </button>

            {menuOpen && (
              <div role="listbox" aria-label="Çıkış profili seçin" className="eq-dropdown-menu">
                {profileOptions.map((hp) => {
                  const selected = hp.id === activeHeadphoneId;
                  const isSpeaker = hp.id.includes('speaker');
                  return (
                    <button
                      key={hp.id}
                      type="button"
                      role="option"
                      aria-selected={selected}
                      onClick={() => {
                        onSelectHeadphone(hp.id);
                        setMenuOpen(false);
                      }}
                      className={`eq-dropdown-item ${selected ? 'selected' : ''}`}
                    >
                      <span className="eq-dropdown-item-left">
                        {isSpeaker ? (
                          <Volume2
                            size={14}
                            style={{
                              flexShrink: 0,
                              color: selected ? 'rgba(255,255,255,0.85)' : 'rgba(255,255,255,0.55)',
                            }}
                          />
                        ) : (
                          <Headphones
                            size={14}
                            style={{
                              flexShrink: 0,
                              color: selected ? 'rgba(255,255,255,0.85)' : 'rgba(255,255,255,0.55)',
                            }}
                          />
                        )}
                        <span className="eq-dropdown-item-name">{hp.name}</span>
                      </span>
                      <Check
                        size={14}
                        style={{
                          flexShrink: 0,
                          color: '#0a84ff',
                          opacity: selected ? 1 : 0,
                        }}
                      />
                    </button>
                  );
                })}
              </div>
            )}
          </div>

          <input
            ref={fileInputRef}
            type="file"
            accept=".txt"
            onChange={handleFileChange}
            style={{ display: 'none' }}
            aria-label="AutoEQ dosyası seç"
          />
          <button
            type="button"
            onClick={handleOpenPicker}
            title="AutoEQ ParametricEQ (.txt) içe aktar (maks. 64 KB)"
            className="eq-btn"
          >
            <Upload size={13} style={{ color: 'rgba(255,255,255,0.6)' }} />
            <span>AutoEQ</span>
          </button>

          <button
            type="button"
            onClick={onCloseWindow}
            aria-label="Pencereyi kapat"
            title="Equalizer penceresini kapat (Nectar ve akıllı EQ arka planda çalışmaya devam eder)"
            className="eq-btn eq-btn-quit"
          >
            <Power size={13} />
            <span>Kapat</span>
          </button>
        </div>
      </div>

      {(importError || importSuccess) && (
        <div className={`eq-feedback ${importError ? 'error' : ''}`}>
          {importError ? (
            <AlertCircle size={14} style={{ flexShrink: 0 }} />
          ) : (
            <CheckCircle2 size={14} style={{ flexShrink: 0, color: '#34c759' }} />
          )}
          <span style={{ overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}>
            {importError ?? importSuccess}
          </span>
        </div>
      )}
    </header>
  );
}
