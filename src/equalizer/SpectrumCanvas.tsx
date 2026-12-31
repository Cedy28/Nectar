import { useEffect, useRef } from 'react';
import { Channel, invoke } from '@tauri-apps/api/core';
import type { EqBand, EqMode } from './types';

const BAR_COUNT = 64;
const PACKET_BYTES = BAR_COUNT * 4;
const FRAME_INTERVAL_MS = 33;
const DB_MIN = -12;
const DB_MAX = 12;

const DB_GRID_LINES = [12, 6, 0, -6, -12];
const FREQ_AXIS_LABELS: { label: string; pos: number }[] = [
  { label: '31', pos: 0 },
  { label: '62', pos: 1 / 9 },
  { label: '125', pos: 2 / 9 },
  { label: '250', pos: 3 / 9 },
  { label: '500', pos: 4 / 9 },
  { label: '1K', pos: 5 / 9 },
  { label: '2K', pos: 6 / 9 },
  { label: '4K', pos: 7 / 9 },
  { label: '8K', pos: 8 / 9 },
  { label: '16K', pos: 1 },
];

export interface SpectrumCanvasProps {
  bands: EqBand[];
  mode: EqMode;
  activeHeadphoneId?: string;
}

function ingestSpectrumPacket(payload: ArrayBuffer | ArrayBufferView, target: Float32Array): void {
  const view =
    payload instanceof ArrayBuffer
      ? new DataView(payload)
      : new DataView(payload.buffer, payload.byteOffset, payload.byteLength);

  if (view.byteLength < PACKET_BYTES) return;

  for (let i = 0; i < BAR_COUNT; i++) {
    const raw = view.getFloat32(i * 4, true);
    target[i] = Number.isFinite(raw) ? Math.min(1, Math.max(0, raw)) : 0;
  }
}

function dbToY(db: number, top: number, height: number): number {
  const clamped = Math.min(DB_MAX, Math.max(DB_MIN, Number.isFinite(db) ? db : 0));
  const norm = (DB_MAX - clamped) / (DB_MAX - DB_MIN);
  return top + norm * height;
}

function drawSmoothCurve(ctx: CanvasRenderingContext2D, points: { x: number; y: number }[]): void {
  if (points.length === 0) return;
  ctx.beginPath();
  ctx.moveTo(points[0].x, points[0].y);
  if (points.length === 1) return;

  for (let i = 0; i < points.length - 1; i++) {
    const p0 = points[Math.max(0, i - 1)];
    const p1 = points[i];
    const p2 = points[i + 1];
    const p3 = points[Math.min(points.length - 1, i + 2)];

    const cp1x = p1.x + (p2.x - p0.x) / 6;
    const cp1y = p1.y + (p2.y - p0.y) / 6;
    const cp2x = p2.x - (p3.x - p1.x) / 6;
    const cp2y = p2.y - (p3.y - p1.y) / 6;
    ctx.bezierCurveTo(cp1x, cp1y, cp2x, cp2y, p2.x, p2.y);
  }
}

export function SpectrumCanvas({ bands, mode, activeHeadphoneId }: SpectrumCanvasProps) {
  const canvasRef = useRef<HTMLCanvasElement | null>(null);
  const barsRef = useRef<Float32Array>(new Float32Array(BAR_COUNT));
  const bandsRef = useRef<EqBand[]>(bands);
  const modeRef = useRef<EqMode>(mode);

  bandsRef.current = bands;
  modeRef.current = mode;

  useEffect(() => {
    const canvas = canvasRef.current;
    if (!canvas) return;
    const ctx = canvas.getContext('2d');
    if (!ctx) return;

    let disposed = false;
    let rafId: number | null = null;
    let lastPaintMs = -Infinity;
    let width = 760;
    let height = 220;

    const resizeCanvas = () => {
      const rect = canvas.getBoundingClientRect();
      width = rect.width > 0 ? rect.width : canvas.clientWidth || 760;
      height = rect.height > 0 ? rect.height : canvas.clientHeight || 220;
      const dpr = Math.min(window.devicePixelRatio || 1, 2);
      canvas.width = Math.max(1, Math.floor(width * dpr));
      canvas.height = Math.max(1, Math.floor(height * dpr));
      ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
    };

    resizeCanvas();
    const resizeObserver =
      typeof ResizeObserver !== 'undefined' ? new ResizeObserver(resizeCanvas) : null;
    resizeObserver?.observe(canvas);

    const drawFrame = () => {
      const padLeft = 36;
      const padRight = 16;
      const padTop = 26;
      const padBottom = 24;
      const plotW = Math.max(1, width - padLeft - padRight);
      const plotH = Math.max(1, height - padTop - padBottom);
      const zeroY = dbToY(0, padTop, plotH);

      ctx.clearRect(0, 0, width, height);
      ctx.fillStyle = '#0b0b0f';
      ctx.fillRect(0, 0, width, height);

      ctx.lineWidth = 1;
      ctx.font = '10px -apple-system, BlinkMacSystemFont, "Segoe UI", system-ui, sans-serif';
      ctx.textAlign = 'right';
      ctx.textBaseline = 'middle';

      for (const db of DB_GRID_LINES) {
        const y = Math.round(dbToY(db, padTop, plotH)) + 0.5;
        ctx.strokeStyle =
          db === 0 ? 'rgba(255, 255, 255, 0.18)' : 'rgba(255, 255, 255, 0.05)';
        ctx.setLineDash(db === 0 ? [3, 4] : []);
        ctx.beginPath();
        ctx.moveTo(padLeft, y);
        ctx.lineTo(padLeft + plotW, y);
        ctx.stroke();

        ctx.fillStyle = db === 0 ? 'rgba(255, 255, 255, 0.65)' : 'rgba(255, 255, 255, 0.40)';
        ctx.fillText(db > 0 ? `+${db}` : `${db}`, padLeft - 8, y);
      }
      ctx.setLineDash([]);

      ctx.textAlign = 'center';
      ctx.textBaseline = 'top';
      for (const tick of FREQ_AXIS_LABELS) {
        const x = padLeft + tick.pos * plotW;
        ctx.fillStyle = 'rgba(255, 255, 255, 0.45)';
        ctx.fillText(tick.label, x, padTop + plotH + 7);
      }

      const bars = barsRef.current;
      const specPoints: { x: number; y: number }[] = [];
      for (let i = 0; i < BAR_COUNT; i++) {
        const mag = bars[i] ?? 0;
        const x = padLeft + (i / (BAR_COUNT - 1)) * plotW;
        const y = padTop + plotH - mag * plotH * 0.92;
        specPoints.push({ x, y });
      }

      const specGrad = ctx.createLinearGradient(0, padTop, 0, padTop + plotH);
      specGrad.addColorStop(0, 'rgba(255, 255, 255, 0.12)');
      specGrad.addColorStop(1, 'rgba(255, 255, 255, 0.01)');

      ctx.save();
      drawSmoothCurve(ctx, specPoints);
      ctx.strokeStyle = 'rgba(255, 255, 255, 0.18)';
      ctx.lineWidth = 1;
      ctx.stroke();
      ctx.lineTo(padLeft + plotW, padTop + plotH);
      ctx.lineTo(padLeft, padTop + plotH);
      ctx.closePath();
      ctx.fillStyle = specGrad;
      ctx.fill();
      ctx.restore();

      const currentBands = bandsRef.current;
      const currentMode = modeRef.current;

      if (currentBands.length > 0) {
        const denom = Math.max(1, currentBands.length - 1);

        const baselinePoints = currentBands.map((b, idx) => ({
          x: padLeft + (idx / denom) * plotW,
          y: dbToY(b.headphoneDb, padTop, plotH),
        }));

        ctx.save();
        ctx.setLineDash([4, 4]);
        ctx.strokeStyle = 'rgba(255, 255, 255, 0.24)';
        ctx.lineWidth = 1.25;
        drawSmoothCurve(ctx, baselinePoints);
        ctx.stroke();
        ctx.restore();

        const combinedPoints = currentBands.map((b, idx) => {
          const totalDb =
            currentMode === 'bypass'
              ? 0
              : currentMode === 'smart'
                ? b.headphoneDb + b.adaptiveDb + b.userOffsetDb
                : b.headphoneDb + b.userOffsetDb;
          return {
            x: padLeft + (idx / denom) * plotW,
            y: dbToY(totalDb, padTop, plotH),
          };
        });

        if (currentMode !== 'bypass') {
          ctx.save();
          drawSmoothCurve(ctx, combinedPoints);
          ctx.lineTo(padLeft + plotW, zeroY);
          ctx.lineTo(padLeft, zeroY);
          ctx.closePath();
          ctx.fillStyle = 'rgba(10, 132, 255, 0.13)';
          ctx.fill();
          ctx.restore();
        }

        ctx.save();
        ctx.shadowBlur = 0;
        if (currentMode === 'bypass') {
          ctx.strokeStyle = 'rgba(255, 255, 255, 0.42)';
          ctx.setLineDash([5, 4]);
          ctx.lineWidth = 1.5;
        } else {
          ctx.strokeStyle = '#0a84ff';
          ctx.lineWidth = 2;
        }
        drawSmoothCurve(ctx, combinedPoints);
        ctx.stroke();
        ctx.restore();

        if (currentMode !== 'bypass') {
          for (const pt of combinedPoints) {
            ctx.beginPath();
            ctx.arc(pt.x, pt.y, 3.6, 0, Math.PI * 2);
            ctx.fillStyle = '#ffffff';
            ctx.fill();
            ctx.lineWidth = 1.5;
            ctx.strokeStyle = '#0a84ff';
            ctx.stroke();
          }
        }
      }
    };

    const tick = (timestamp: number) => {
      if (disposed || document.hidden) {
        rafId = null;
        return;
      }
      if (timestamp - lastPaintMs >= FRAME_INTERVAL_MS) {
        lastPaintMs = timestamp;
        drawFrame();
      }
      rafId = requestAnimationFrame(tick);
    };

    const startLoop = () => {
      if (disposed || document.hidden || rafId !== null) return;
      rafId = requestAnimationFrame(tick);
    };

    const stopLoop = () => {
      if (rafId !== null) {
        cancelAnimationFrame(rafId);
        rafId = null;
      }
    };

    const handleVisibilityChange = () => {
      if (document.hidden) {
        stopLoop();
      } else {
        lastPaintMs = -Infinity;
        startLoop();
      }
    };

    document.addEventListener('visibilitychange', handleVisibilityChange);
    startLoop();

    const channel = new Channel<ArrayBuffer>();
    channel.onmessage = (payload) => {
      if (!disposed && payload) {
        ingestSpectrumPacket(payload, barsRef.current);
      }
    };
    Promise.resolve(invoke('auraeq_stream_spectrum', { channel })).catch(() => {});

    return () => {
      disposed = true;
      stopLoop();
      document.removeEventListener('visibilitychange', handleVisibilityChange);
      resizeObserver?.disconnect();
      Promise.resolve(invoke('auraeq_stop_spectrum_stream')).catch(() => {});
    };
  }, []);

  const baseLegendLabel = activeHeadphoneId?.includes('speaker')
    ? 'Hoparlör Bazı'
    : 'Kulaklık Bazı';

  return (
    <section className="eq-card eq-spectrum-card">
      <div className="eq-legend">
        <span className="eq-legend-item">
          <span className="eq-legend-dot" />
          <span>Spektrum</span>
        </span>
        <span className="eq-legend-item">
          <span className={`eq-legend-line ${mode === 'bypass' ? 'bypass' : ''}`} />
          <span>Toplam EQ</span>
        </span>
        <span className="eq-legend-item">
          <span className="eq-legend-dash" />
          <span>{baseLegendLabel}</span>
        </span>
      </div>

      <canvas
        ref={canvasRef}
        aria-label="Gerçek zamanlı ses spektrumu ve EQ eğrisi"
        className="eq-canvas"
      />
    </section>
  );
}
