export type EqMode = 'smart' | 'manual' | 'bypass';

export type AnalysisState = 'idle' | 'analyzing' | 'settled' | 'cached';

export type ApoMode = 'active' | 'dry_run_missing_apo' | 'dry_run_missing_include';

export interface EqBand {
  freqHz: number;
  label: string;
  adaptiveDb: number;
  userOffsetDb: number;
  headphoneDb: number;
}

export interface TrackState {
  trackKey: string | null;
  title: string;
  artist: string;
  isPlaying: boolean;
  spotifyConnected: boolean;
  analysisState: AnalysisState;
  crestFactorDb: number | null;
}

export interface ApoStatus {
  mode: ApoMode;
  apoInstalled: boolean;
  includePresent: boolean;
  activeFilePath: string;
  lastWriteEpochMs: number | null;
  writesSkippedDeadband: number;
  configWarnings?: string[];
}

export interface HeadphoneProfile {
  id: string;
  name: string;
  source: string;
  target: string;
}

export interface AuraEqSnapshot {
  mode: EqMode;
  track: TrackState;
  apo: ApoStatus;
  activeHeadphoneId: string;
  headphones: HeadphoneProfile[];
  preampDb: number;
  adaptiveGainsDb: number[];
  userOffsetsDb: number[];
  bands: EqBand[];
}
