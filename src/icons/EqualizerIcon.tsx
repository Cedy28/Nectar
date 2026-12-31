interface EqualizerIconProps {
  size?: number;
  className?: string;
  style?: React.CSSProperties;
}

export function EqualizerIcon({ size = 16, className, style }: EqualizerIconProps) {
  return (
    <svg
      width={size}
      height={size}
      viewBox="0 0 24 24"
      fill="none"
      className={className}
      style={style}
      aria-hidden="true"
    >
      <rect x="2.2" y="7.5" width="2.8" height="9" rx="1.4" fill="currentColor" opacity="0.82" />
      <rect x="6.4" y="4.5" width="2.8" height="15" rx="1.4" fill="currentColor" />
      <rect x="10.6" y="2.5" width="2.8" height="19" rx="1.4" fill="currentColor" />
      <rect x="14.8" y="4.5" width="2.8" height="15" rx="1.4" fill="currentColor" />
      <rect x="19.0" y="7.5" width="2.8" height="9" rx="1.4" fill="currentColor" opacity="0.82" />
    </svg>
  );
}
