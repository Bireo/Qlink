import React from "react";

interface BrandLogoProps {
  size?: number;
  variant?: "dark" | "light";
  animated?: boolean;
  className?: string;
}

/**
 * Official Qlink 3D mascot brand icon — dynamically switches between Light and Dark artwork.
 */
export const QlinkBrandSvg: React.FC<BrandLogoProps> = ({
  size = 28,
  variant = "light",
  animated = true,
  className = "",
}) => {
  const isDark = variant === "dark";
  const src = isDark ? "/qlink-logo-dark.png" : "/qlink-logo-light.png";
  const radius = Math.round(size * 0.23);

  return (
    <img
      src={src}
      alt="Qlink"
      width={size}
      height={size}
      draggable={false}
      className={`qlink-brand-svg ${animated ? "is-animated" : ""} ${className}`}
      style={{
        width: size,
        height: size,
        borderRadius: radius,
        objectFit: "cover",
        display: "block",
        flexShrink: 0,
        boxShadow: isDark
          ? "0 4px 12px rgba(0, 0, 0, 0.42), 0 0 0 0.75px rgba(255, 255, 255, 0.14)"
          : "0 4px 12px rgba(15, 23, 42, 0.12), 0 0 0 0.75px rgba(15, 23, 42, 0.08)",
        transition: "transform 0.25s cubic-bezier(0.22, 1, 0.36, 1), box-shadow 0.25s ease",
      }}
    />
  );
};

export const AnimatedCheckSvg: React.FC<{ size?: number; color?: string }> = ({
  size = 16,
  color = "currentColor",
}) => (
  <svg width={size} height={size} viewBox="0 0 24 24" fill="none" className="svg-check-anim">
    <circle cx="12" cy="12" r="10" fill={color} fillOpacity="0.16" />
    <path
      d="M7.5 12.6L10.6 15.7L16.8 9.2"
      stroke={color}
      strokeWidth="2.4"
      strokeLinecap="round"
      strokeLinejoin="round"
      className="svg-check-path"
    />
  </svg>
);

export const AnimatedRefreshSvg: React.FC<{ size?: number; spinning?: boolean }> = ({
  size = 15,
  spinning = false,
}) => (
  <svg
    width={size}
    height={size}
    viewBox="0 0 24 24"
    fill="none"
    className={`svg-refresh ${spinning ? "spinning" : ""}`}
  >
    <path
      d="M20 11A8.1 8.1 0 0 0 4.5 9M4 5v4h4M4 13a8.1 8.1 0 0 0 15.5 2m.5 4v-4h-4"
      stroke="currentColor"
      strokeWidth="2.1"
      strokeLinecap="round"
      strokeLinejoin="round"
    />
  </svg>
);

export const AnimatedGearSvg: React.FC<{ size?: number; active?: boolean }> = ({
  size = 15,
  active = false,
}) => (
  <svg
    width={size}
    height={size}
    viewBox="0 0 24 24"
    fill="none"
    className={`svg-gear ${active ? "active" : ""}`}
  >
    <path
      d="M19.4 15a1.65 1.65 0 0 0 .33 1.82l.06.06a2 2 0 1 1-2.83 2.83l-.06-.06a1.65 1.65 0 0 0-1.82-.33 1.65 1.65 0 0 0-1 1.51V21a2 2 0 1 1-4 0v-.09A1.65 1.65 0 0 0 9 19.4a1.65 1.65 0 0 0-1.82.33l-.06.06a2 2 0 1 1-2.83-2.83l.06-.06a1.65 1.65 0 0 0 .33-1.82 1.65 1.65 0 0 0-1.51-1H3a2 2 0 1 1 0-4h.09A1.65 1.65 0 0 0 4.6 9a1.65 1.65 0 0 0-.33-1.82l-.06-.06a2 2 0 1 1 2.83-2.83l.06.06a1.65 1.65 0 0 0 1.82.33H9a1.65 1.65 0 0 0 1-1.51V3a2 2 0 1 1 4 0v.09a1.65 1.65 0 0 0 1 1.51 1.65 1.65 0 0 0 1.82-.33l.06-.06a2 2 0 1 1 2.83 2.83l-.06.06a1.65 1.65 0 0 0-.33 1.82V9c.26.6.85 1 1.51 1H21a2 2 0 1 1 0 4h-.09a1.65 1.65 0 0 0-1.51 1z"
      fill="currentColor"
      fillOpacity="0.18"
      stroke="currentColor"
      strokeWidth="1.95"
      strokeLinecap="round"
      strokeLinejoin="round"
    />
    <circle cx="12" cy="12" r="3.1" fill="var(--bg-sidebar, #fff)" stroke="currentColor" strokeWidth="2" />
  </svg>
);

export const AnimatedChevronSvg: React.FC<{ open: boolean; size?: number }> = ({
  open,
  size = 13,
}) => (
  <svg
    width={size}
    height={size}
    viewBox="0 0 24 24"
    fill="none"
    className={`svg-chevron ${open ? "open" : ""}`}
  >
    <path
      d="M6.5 9.5L12 15L17.5 9.5"
      stroke="currentColor"
      strokeWidth="2.3"
      strokeLinecap="round"
      strokeLinejoin="round"
    />
  </svg>
);

export const AnimatedStarSvg: React.FC<{ filled: boolean; size?: number }> = ({
  filled,
  size = 16,
}) => (
  <svg
    width={size}
    height={size}
    viewBox="0 0 24 24"
    fill={filled ? "#FF9F0A" : "currentColor"}
    fillOpacity={filled ? 1 : 0.12}
    className={`svg-star ${filled ? "filled" : ""}`}
  >
    <path
      d="M12 2.8L14.9 8.7L21.4 9.6L16.7 14.2L17.8 20.7L12 17.6L6.2 20.7L7.3 14.2L2.6 9.6L9.1 8.7L12 2.8Z"
      stroke={filled ? "#FF9F0A" : "currentColor"}
      strokeWidth="1.95"
      strokeLinejoin="round"
      strokeLinecap="round"
    />
  </svg>
);

export const AnimatedPulseDot: React.FC<{ online: boolean; size?: number }> = ({
  online,
  size = 7,
}) => (
  <span
    className={`pulse-dot-wrap ${online ? "online" : ""}`}
    style={{ width: size, height: size }}
  >
    <span className="pulse-dot-core" />
    {online && <span className="pulse-dot-ring" />}
  </span>
);

export const AnimatedCountdownRing: React.FC<{ seconds: number; total?: number }> = ({
  seconds,
  total = 60,
}) => {
  const r = 7;
  const c = 2 * Math.PI * r;
  const dash = c * (1 - Math.max(0, Math.min(1, seconds / total)));
  return (
    <span className="countdown-pill">
      <svg width="16" height="16" viewBox="0 0 18 18">
        <circle cx="9" cy="9" r={r} fill="none" stroke="currentColor" strokeOpacity="0.2" strokeWidth="2" />
        <circle
          cx="9"
          cy="9"
          r={r}
          fill="none"
          stroke="currentColor"
          strokeWidth="2"
          strokeLinecap="round"
          strokeDasharray={c}
          strokeDashoffset={dash}
          transform="rotate(-90 9 9)"
          style={{ transition: "stroke-dashoffset 0.95s linear" }}
        />
      </svg>
      <span>{seconds}s</span>
    </span>
  );
};

export const ArcSpinnerSvg: React.FC<{ size?: number; color?: string }> = ({
  size = 15,
  color = "currentColor",
}) => (
  <svg width={size} height={size} viewBox="0 0 24 24" fill="none" className="arc-spinner">
    <circle cx="12" cy="12" r="9.5" stroke={color} strokeOpacity="0.24" strokeWidth="2.6" />
    <path
      d="M12 2.5A9.5 9.5 0 0 1 21.5 12"
      stroke={color}
      strokeWidth="2.6"
      strokeLinecap="round"
    />
  </svg>
);

/**
 * Clean native-grade Qlink Windows startup splash animation:
 * soft sky-blue ambient glow, horizontal mascot + wordmark lockup,
 * smooth blue gradient progress bar, and subtle status caption.
 */
export const QlinkLaunchSplash: React.FC<{
  progress?: number;
  fading?: boolean;
  variant?: "dark" | "light";
  label?: string;
}> = ({ progress = 42, fading = false, variant = "light", label = "正在启动 Qlink" }) => {
  const pct = Math.max(6, Math.min(100, progress));
  return (
    <div
      className={`qlink-launch-splash ${variant === "dark" ? "is-dark" : "is-light"} ${
        fading ? "is-fading" : ""
      }`}
      data-tauri-drag-region
    >
      <div className="qlink-launch-glow-a" aria-hidden="true" />
      <div className="qlink-launch-glow-b" aria-hidden="true" />
      <div className="qlink-launch-center" data-tauri-drag-region>
        <div className="qlink-launch-lockup" data-tauri-drag-region>
          <img
            src="/qlink-logo-dark.png"
            alt="Qlink"
            width={68}
            height={68}
            draggable={false}
            className="qlink-launch-icon"
          />
          <span className="qlink-launch-wordmark">Qlink</span>
        </div>

        <div className="qlink-launch-progress-track" role="progressbar" aria-valuenow={pct} aria-valuemin={0} aria-valuemax={100}>
          <div className="qlink-launch-progress-fill" style={{ width: `${pct}%` }} />
        </div>

        <div className="qlink-launch-label">{label}</div>
      </div>
    </div>
  );
};

export const DeviceSkeletonRows: React.FC<{ count?: number }> = ({ count = 2 }) => (
  <div className="skeleton-list">
    {Array.from({ length: count }).map((_, idx) => (
      <div className="skeleton-card" key={idx} style={{ animationDelay: `${idx * 65}ms` }}>
        <div className="skeleton-box" />
        <div className="skeleton-lines">
          <div className="skeleton-bar w-40" />
          <div className="skeleton-bar w-24" />
        </div>
        <div className="skeleton-pill" />
      </div>
    ))}
  </div>
);

/* ==================== Apple SF Symbols-Inspired Plump Rounded Icon Set (Dynamic + Static Hybrid) ==================== */
export interface AnimatedIconProps {
  size?: number;
  color?: string;
  strokeWidth?: number;
  className?: string;
  style?: React.CSSProperties;
  fill?: string;
}

function makeAppleIcon(
  animClass: string,
  render: (sw: number, fill: string) => React.ReactNode
): React.FC<AnimatedIconProps> {
  return ({
    size = 16,
    color = "currentColor",
    strokeWidth = 2.05,
    className = "",
    style,
    fill = "none",
  }) => (
    <svg
      width={size}
      height={size}
      viewBox="0 0 24 24"
      fill="none"
      stroke={color}
      strokeWidth={strokeWidth}
      strokeLinecap="round"
      strokeLinejoin="round"
      className={`qsvg-icon ${animClass} ${className}`.trim()}
      style={style}
      aria-hidden="true"
    >
      {render(strokeWidth, fill)}
    </svg>
  );
}

const DF = { fill: "currentColor", fillOpacity: 0.18 } as const;

export const Activity = makeAppleIcon("qsvg-wave", () => (
  <polyline points="22 12 18 12 15 20.5 9 3.5 6 12 2 12" />
));

export const ArrowLeft = makeAppleIcon("qsvg-nudge-left", () => (
  <>
    <path d="M19 12H5" />
    <path d="m12 19-7-7 7-7" />
  </>
));

export const ArrowUp = makeAppleIcon("qsvg-bounce-up", () => (
  <>
    <path d="M12 19V5" />
    <path d="m5 12 7-7 7 7" />
  </>
));

export const ArrowLeftRight = makeAppleIcon("", () => (
  <>
    <path d="M8 3 4 7l4 4" />
    <path d="M4 7h16" />
    <path d="m16 21 4-4-4-4" />
    <path d="M20 17H4" />
  </>
));

export const BadgeCheck = makeAppleIcon("", () => (
  <>
    <path
      d="M3.85 8.62a4 4 0 0 1 4.78-4.77 4 4 0 0 1 6.74 0 4 4 0 0 1 4.78 4.78 4 4 0 0 1 0 6.74 4 4 0 0 1-4.77 4.78 4 4 0 0 1-6.75 0 4 4 0 0 1-4.78-4.77 4 4 0 0 1 0-6.76Z"
      {...DF}
    />
    <path d="m9 12 2 2 4-4" />
  </>
));

export const Bell = makeAppleIcon("qsvg-bell-ring", () => (
  <>
    <path d="M6 8.5a6 6 0 0 1 12 0c0 6.5 2.8 8.5 2.8 8.5H3.2S6 15 6 8.5" {...DF} />
    <path d="M10.3 20.8a1.94 1.94 0 0 0 3.4 0" />
  </>
));

export const Bookmark = makeAppleIcon("", (_sw, fill) => (
  <path
    d="m19 21-7-4-7 4V5.5A2.5 2.5 0 0 1 7.5 3h9A2.5 2.5 0 0 1 19 5.5V21z"
    fill={fill === "none" ? "currentColor" : fill}
    fillOpacity={fill === "none" ? 0.22 : 1}
  />
));

export const Check = makeAppleIcon("", () => (
  <path d="M20 6.5 9.5 17 4.5 12" />
));

export const ChevronDown = makeAppleIcon("", () => (
  <path d="m6 9 6 6 6-6" />
));

export const ChevronRight = makeAppleIcon("qsvg-nudge-right", () => (
  <path d="m9 18 6-6-6-6" />
));

export const ClipboardCheck = makeAppleIcon("", () => (
  <>
    <rect width="8" height="4" x="8" y="2" rx="1.5" {...DF} />
    <path d="M16 4h2a2.5 2.5 0 0 1 2.5 2.5v13A2.5 2.5 0 0 1 18 22H6a2.5 2.5 0 0 1-2.5-2.5v-13A2.5 2.5 0 0 1 6 4h2" {...DF} />
    <path d="m9 14 2 2 4-4" />
  </>
));

export const Command = makeAppleIcon("", () => (
  <path d="M15 6v12a3 3 0 1 0 3-3H6a3 3 0 1 0 3 3V6a3 3 0 1 0-3 3h12a3 3 0 1 0-3-3" />
));

export const Copy = makeAppleIcon("", () => (
  <>
    <rect width="13" height="13" x="9" y="9" rx="3" {...DF} />
    <path d="M5 15H4a2 2 0 0 1-2-2V4a2 2 0 0 1 2-2h9a2 2 0 0 1 2 2v1" />
  </>
));

export const Download = makeAppleIcon("qsvg-bounce-down", () => (
  <>
    <path d="M21 15v3.5A2.5 2.5 0 0 1 18.5 21h-13A2.5 2.5 0 0 1 3 18.5V15" />
    <polyline points="7.5 10.5 12 15 16.5 10.5" />
    <line x1="12" x2="12" y1="15" y2="3" />
  </>
));

export const ExternalLink = makeAppleIcon("", () => (
  <>
    <path d="M15 3h6v6" />
    <path d="M10 14 21 3" />
    <path d="M18 13v6a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V8a2 2 0 0 1 2-2h6" />
  </>
));

export const Eye = makeAppleIcon("", () => (
  <>
    <path
      d="M2.2 12.35a1 1 0 0 1 0-.7C4.2 7.5 7.8 5 12 5s7.8 2.5 9.8 6.65a1 1 0 0 1 0 .7C19.8 16.5 16.2 19 12 19s-7.8-2.5-9.8-6.65Z"
      {...DF}
    />
    <circle cx="12" cy="12" r="3" fill="currentColor" fillOpacity="0.35" />
  </>
));

export const EyeOff = makeAppleIcon("", () => (
  <>
    <path d="M10.733 5.076a10.744 10.744 0 0 1 11.205 6.575 1 1 0 0 1 0 .696 10.747 10.747 0 0 1-1.444 2.49" />
    <path d="M14.084 14.158a3 3 0 0 1-4.242-4.242" />
    <path d="M17.479 17.499a10.75 10.75 0 0 1-15.417-5.151 1 1 0 0 1 0-.696 10.75 10.75 0 0 1 4.446-5.143" />
    <path d="m3 3 18 18" />
  </>
));

export const File = makeAppleIcon("", () => (
  <>
    <path d="M14.5 2.5H6.5A2.5 2.5 0 0 0 4 5v14a2.5 2.5 0 0 0 2.5 2.5h11A2.5 2.5 0 0 0 20 19V8Z" {...DF} />
    <path d="M14 2.5V7a1.5 1.5 0 0 0 1.5 1.5H20" />
  </>
));

export const FileDown = makeAppleIcon("qsvg-bounce-down", () => (
  <>
    <path d="M14.5 2.5H6.5A2.5 2.5 0 0 0 4 5v14a2.5 2.5 0 0 0 2.5 2.5h11A2.5 2.5 0 0 0 20 19V8Z" {...DF} />
    <path d="M14 2.5V7a1.5 1.5 0 0 0 1.5 1.5H20" />
    <path d="M12 17.5v-5.5" />
    <path d="m9.5 15 2.5 2.5 2.5-2.5" />
  </>
));

export const Folder = makeAppleIcon("", () => (
  <path
    d="M19.5 20A2.5 2.5 0 0 0 22 17.5v-9A2.5 2.5 0 0 0 19.5 6h-7.4a2 2 0 0 1-1.66-.89L9.6 3.89A2 2 0 0 0 7.94 3H4.5A2.5 2.5 0 0 0 2 5.5v12A2.5 2.5 0 0 0 4.5 20Z"
    fill="currentColor"
    fillOpacity="0.24"
  />
));

export const FolderOpen = makeAppleIcon("", () => (
  <path
    d="m6 14 1.5-2.9A2 2 0 0 1 9.24 10H20a2 2 0 0 1 1.94 2.5l-1.44 5.6A2.5 2.5 0 0 1 18.08 20H4.5A2.5 2.5 0 0 1 2 17.5v-12A2.5 2.5 0 0 1 4.5 3h3.4a2 2 0 0 1 1.69.9l.81 1.2a2 2 0 0 0 1.67.9H18a2 2 0 0 1 2 2v2"
    fill="currentColor"
    fillOpacity="0.2"
  />
));

export const FolderSync = makeAppleIcon("", () => (
  <>
    <path
      d="M19.5 20A2.5 2.5 0 0 0 22 17.5v-9A2.5 2.5 0 0 0 19.5 6h-7.4a2 2 0 0 1-1.66-.89L9.6 3.89A2 2 0 0 0 7.94 3H4.5A2.5 2.5 0 0 0 2 5.5v12A2.5 2.5 0 0 0 4.5 20Z"
      fill="currentColor"
      fillOpacity="0.2"
    />
    <path d="M9 13h6m0 0-2-2m2 2-2 2" />
  </>
));

export const Gamepad2 = makeAppleIcon("", () => (
  <>
    <path
      d="M17.32 5H6.68a4 4 0 0 0-3.978 3.59c-.006.052-.01.101-.017.152C2.604 9.416 2 14.456 2 16a3 3 0 0 0 3 3c1 0 1.5-.5 2-1l1.414-1.414A2 2 0 0 1 9.828 16h4.344a2 2 0 0 1 1.414.586L17 18c.5.5 1 1 2 1a3 3 0 0 0 3-3c0-1.545-.604-6.584-.685-7.258-.007-.05-.011-.1-.017-.151A4 4 0 0 0 17.32 5z"
      {...DF}
    />
    <line x1="6.5" x2="10.5" y1="11" y2="11" />
    <line x1="8.5" x2="8.5" y1="9" y2="13" />
    <circle cx="15.2" cy="12" r="0.9" fill="currentColor" stroke="none" />
    <circle cx="17.8" cy="10" r="0.9" fill="currentColor" stroke="none" />
  </>
));

export const Globe = makeAppleIcon("", () => (
  <>
    <circle cx="12" cy="12" r="9.5" {...DF} />
    <path d="M12 2.5a14 14 0 0 0 0 19 14 14 0 0 0 0-19" />
    <path d="M2.5 12h19" />
  </>
));

export const Grid2x2 = makeAppleIcon("", () => (
  <>
    <rect x="3" y="3" width="7.8" height="7.8" rx="2.6" {...DF} />
    <rect x="13.2" y="3" width="7.8" height="7.8" rx="2.6" {...DF} />
    <rect x="3" y="13.2" width="7.8" height="7.8" rx="2.6" {...DF} />
    <rect x="13.2" y="13.2" width="7.8" height="7.8" rx="2.6" {...DF} />
  </>
));

export const HardDrive = makeAppleIcon("", () => (
  <>
    <rect width="20" height="9" x="2" y="12.5" rx="3" {...DF} />
    <path d="M5.45 5.11 2 13v4a2 2 0 0 0 2 2h16a2 2 0 0 0 2-2v-4l-3.45-7.89A2 2 0 0 0 16.76 4H7.24a2 2 0 0 0-1.79 1.11z" />
    <circle cx="6.5" cy="17" r="0.9" fill="currentColor" stroke="none" />
    <circle cx="10" cy="17" r="0.9" fill="currentColor" stroke="none" />
  </>
));

export const HardDriveDownload = makeAppleIcon("qsvg-bounce-down", () => (
  <>
    <path d="M12 2.5v8" />
    <path d="m16 7-4 4-4-4" />
    <rect width="20" height="8" x="2" y="13.5" rx="3" {...DF} />
    <circle cx="6.5" cy="17.5" r="0.9" fill="currentColor" stroke="none" />
    <circle cx="10" cy="17.5" r="0.9" fill="currentColor" stroke="none" />
  </>
));

export const Info = makeAppleIcon("", () => (
  <>
    <circle cx="12" cy="12" r="9.5" {...DF} />
    <path d="M12 16v-4.2" />
    <circle cx="12" cy="8.2" r="0.9" fill="currentColor" stroke="none" />
  </>
));

export const KeyRound = makeAppleIcon("", () => (
  <>
    <path
      d="M2.586 17.414A2 2 0 0 0 2 18.828V21a1 1 0 0 0 1 1h3a1 1 0 0 0 1-1v-1a1 1 0 0 1 1-1h1a1 1 0 0 0 1-1v-1a1 1 0 0 1 1-1h.172a2 2 0 0 0 1.414-.586l.814-.814a6.5 6.5 0 1 0-4-4z"
      {...DF}
    />
    <circle cx="16.5" cy="7.5" r="1.2" fill="currentColor" stroke="none" />
  </>
));

export const Keyboard = makeAppleIcon("", () => (
  <>
    <rect width="20" height="15" x="2" y="4.5" rx="3" {...DF} />
    <path d="M6 8.5h.01M10 8.5h.01M14 8.5h.01M18 8.5h.01M8 12h.01M12 12h.01M16 12h.01M7.5 15.8h9" />
  </>
));

export const Laptop = makeAppleIcon("", () => (
  <>
    <rect x="4" y="4.5" width="16" height="11" rx="2.2" {...DF} />
    <path d="M2 18.5h20" />
  </>
));

export const LayoutGrid = makeAppleIcon("", () => (
  <>
    <rect width="7.4" height="7.4" x="3" y="3" rx="2.4" fill="currentColor" fillOpacity="0.24" />
    <rect width="7.4" height="7.4" x="13.6" y="3" rx="2.4" fill="currentColor" fillOpacity="0.24" />
    <rect width="7.4" height="7.4" x="13.6" y="13.6" rx="2.4" fill="currentColor" fillOpacity="0.24" />
    <rect width="7.4" height="7.4" x="3" y="13.6" rx="2.4" fill="currentColor" fillOpacity="0.24" />
  </>
));

export const Link2 = makeAppleIcon("", () => (
  <>
    <path d="M9 17H7A5 5 0 0 1 7 7h2" />
    <path d="M15 7h2a5 5 0 1 1 0 10h-2" />
    <line x1="8" x2="16" y1="12" y2="12" />
  </>
));

export const Lock = makeAppleIcon("", () => (
  <>
    <rect width="17" height="11" x="3.5" y="10.5" rx="3" {...DF} />
    <path d="M7.5 10.5V7.5a4.5 4.5 0 0 1 9 0v3" />
  </>
));

export const LogOut = makeAppleIcon("qsvg-nudge-right", () => (
  <>
    <path d="M9 21H5.5A2.5 2.5 0 0 1 3 18.5v-13A2.5 2.5 0 0 1 5.5 3H9" />
    <polyline points="16 17 21 12 16 7" />
    <line x1="21" x2="9" y1="12" y2="12" />
  </>
));

export const Mail = makeAppleIcon("", () => (
  <>
    <rect width="20" height="15.5" x="2" y="4.2" rx="3" {...DF} />
    <path d="m21.5 7.5-8.5 5.4a1.9 1.9 0 0 1-2 0L2.5 7.5" />
  </>
));

export const Menu = makeAppleIcon("", () => (
  <>
    <line x1="4" x2="20" y1="6.5" y2="6.5" />
    <line x1="4" x2="20" y1="12" y2="12" />
    <line x1="4" x2="20" y1="17.5" y2="17.5" />
  </>
));

export const Minus = makeAppleIcon("", () => (
  <path d="M5 12h14" />
));

export const Monitor = makeAppleIcon("", () => (
  <>
    <rect width="20" height="13.5" x="2" y="3.2" rx="3" {...DF} />
    <line x1="8" x2="16" y1="20.8" y2="20.8" />
    <line x1="12" x2="12" y1="16.7" y2="20.8" />
  </>
));

export const MonitorCog = makeAppleIcon("", () => (
  <>
    <path d="M12 17v4" />
    <path d="M8 21h8" />
    <path d="M22 13v1.5a2.5 2.5 0 0 1-2.5 2.5h-15A2.5 2.5 0 0 1 2 14.5v-9A2.5 2.5 0 0 1 4.5 3H12" {...DF} />
    <circle cx="18" cy="6" r="2.6" {...DF} />
    <path d="M18 2.2v1.2M18 8.6v1.2M14.2 6h1.2M20.6 6h1.2" />
  </>
));

export const Moon = makeAppleIcon("", () => (
  <path d="M12 3a6.2 6.2 0 0 0 9 9 9 9 0 1 1-9-9Z" {...DF} />
));

export const MoreHorizontal = makeAppleIcon("", () => (
  <>
    <circle cx="5.5" cy="12" r="1.6" fill="currentColor" stroke="none" />
    <circle cx="12" cy="12" r="1.6" fill="currentColor" stroke="none" />
    <circle cx="18.5" cy="12" r="1.6" fill="currentColor" stroke="none" />
  </>
));

export const MoreVertical = makeAppleIcon("", () => (
  <>
    <circle cx="12" cy="5.5" r="1.5" fill="currentColor" stroke="none" />
    <circle cx="12" cy="12" r="1.5" fill="currentColor" stroke="none" />
    <circle cx="12" cy="18.5" r="1.5" fill="currentColor" stroke="none" />
  </>
));

export const Network = makeAppleIcon("", () => (
  <>
    <rect x="15.8" y="15.8" width="6.2" height="6.2" rx="2" {...DF} />
    <rect x="2" y="15.8" width="6.2" height="6.2" rx="2" {...DF} />
    <rect x="8.9" y="2" width="6.2" height="6.2" rx="2" {...DF} />
    <path d="M5.1 15.8v-2.8a1.2 1.2 0 0 1 1.2-1.2h11.4a1.2 1.2 0 0 1 1.2 1.2v2.8" />
    <path d="M12 11.8V8.2" />
  </>
));

export const Pencil = makeAppleIcon("", () => (
  <>
    <path
      d="M21.174 6.812a1 1 0 0 0-3.986-3.987L3.842 16.174a2 2 0 0 0-.5.83l-1.321 4.352a.5.5 0 0 0 .623.622l4.353-1.32a2 2 0 0 0 .83-.497z"
      {...DF}
    />
    <path d="m15 5 4 4" />
  </>
));

export const Play = makeAppleIcon("qsvg-nudge-right", (_sw, fill) => (
  <path
    d="M7.2 4.3c-1.1-.68-2.45.12-2.45 1.4v12.6c0 1.28 1.35 2.08 2.45 1.4l10.6-6.3a1.64 1.64 0 0 0 0-2.8L7.2 4.3Z"
    fill={fill === "none" ? "currentColor" : fill}
  />
));

export const Plus = makeAppleIcon("", () => (
  <>
    <path d="M5 12h14" />
    <path d="M12 5v14" />
  </>
));

export const Power = makeAppleIcon("", () => (
  <>
    <path d="M12 2.5v9.5" />
    <path d="M18.2 6.6a8.8 8.8 0 1 1-12.4 0" />
  </>
));

export const RefreshCw = makeAppleIcon("qsvg-spin-hover", () => (
  <>
    <path d="M3 12a9 9 0 0 1 9-9 9.75 9.75 0 0 1 6.74 2.74L21 8" />
    <path d="M21 3v5h-5" />
    <path d="M21 12a9 9 0 0 1-9 9 9.75 9.75 0 0 1-6.74-2.74L3 16" />
    <path d="M8 16H3v5" />
  </>
));

export const RotateCcw = makeAppleIcon("qsvg-spin-ccw-hover", () => (
  <>
    <path d="M3 12a9 9 0 1 0 9-9 9.75 9.75 0 0 0-6.74 2.74L3 8" />
    <path d="M3 3v5h5" />
  </>
));

export const Search = makeAppleIcon("", () => (
  <>
    <circle cx="11" cy="11" r="7.5" {...DF} />
    <path d="m20.5 20.5-4.1-4.1" />
  </>
));

export const Server = makeAppleIcon("", () => (
  <>
    <rect width="20" height="7.5" x="2" y="2.5" rx="2.6" {...DF} />
    <rect width="20" height="7.5" x="2" y="14" rx="2.6" {...DF} />
    <circle cx="6.2" cy="6.25" r="0.9" fill="currentColor" stroke="none" />
    <circle cx="6.2" cy="17.75" r="0.9" fill="currentColor" stroke="none" />
  </>
));

export const Settings = makeAppleIcon("qsvg-gear-hover", () => (
  <>
    <path
      d="M19.4 15a1.65 1.65 0 0 0 .33 1.82l.06.06a2 2 0 1 1-2.83 2.83l-.06-.06a1.65 1.65 0 0 0-1.82-.33 1.65 1.65 0 0 0-1 1.51V21a2 2 0 1 1-4 0v-.09A1.65 1.65 0 0 0 9 19.4a1.65 1.65 0 0 0-1.82.33l-.06.06a2 2 0 1 1-2.83-2.83l.06-.06a1.65 1.65 0 0 0 .33-1.82 1.65 1.65 0 0 0-1.51-1H3a2 2 0 1 1 0-4h.09A1.65 1.65 0 0 0 4.6 9a1.65 1.65 0 0 0-.33-1.82l-.06-.06a2 2 0 1 1 2.83-2.83l.06.06a1.65 1.65 0 0 0 1.82.33H9a1.65 1.65 0 0 0 1-1.51V3a2 2 0 1 1 4 0v.09a1.65 1.65 0 0 0 1 1.51 1.65 1.65 0 0 0 1.82-.33l.06-.06a2 2 0 1 1 2.83 2.83l-.06.06a1.65 1.65 0 0 0-.33 1.82V9c.26.6.85 1 1.51 1H21a2 2 0 1 1 0 4h-.09a1.65 1.65 0 0 0-1.51 1z"
      {...DF}
    />
    <circle cx="12" cy="12" r="3" />
  </>
));

export const Shield = makeAppleIcon("", () => (
  <path
    d="M20 13c0 5-3.5 7.5-7.66 8.95a1 1 0 0 1-.67-.01C7.5 20.5 4 18 4 13V6a1 1 0 0 1 1-1c2 0 4.5-1.2 6.24-2.72a1.17 1.17 0 0 1 1.52 0C14.51 3.81 17 5 19 5a1 1 0 0 1 1 1z"
    {...DF}
  />
));

export const ShieldCheck = makeAppleIcon("", () => (
  <>
    <path
      d="M20 13c0 5-3.5 7.5-7.66 8.95a1 1 0 0 1-.67-.01C7.5 20.5 4 18 4 13V6a1 1 0 0 1 1-1c2 0 4.5-1.2 6.24-2.72a1.17 1.17 0 0 1 1.52 0C14.51 3.81 17 5 19 5a1 1 0 0 1 1 1z"
      {...DF}
    />
    <path d="m9 12 2 2 4-4" />
  </>
));

export const SlidersHorizontal = makeAppleIcon("", () => (
  <>
    <line x1="21" x2="14.5" y1="5" y2="5" />
    <line x1="9.5" x2="3" y1="5" y2="5" />
    <line x1="21" x2="12.5" y1="12" y2="12" />
    <line x1="7.5" x2="3" y1="12" y2="12" />
    <line x1="21" x2="16.5" y1="19" y2="19" />
    <line x1="11.5" x2="3" y1="19" y2="19" />
    <circle cx="12" cy="5" r="2.2" {...DF} />
    <circle cx="10" cy="12" r="2.2" {...DF} />
    <circle cx="14" cy="19" r="2.2" {...DF} />
  </>
));

export const Smartphone = makeAppleIcon("", () => (
  <>
    <rect width="13.5" height="19.5" x="5.25" y="2.25" rx="3.2" {...DF} />
    <line x1="10" x2="14" y1="18.2" y2="18.2" />
  </>
));

export const Sparkles = makeAppleIcon("qsvg-pop", () => (
  <>
    <path
      d="M9.9 3.5 11.4 8l4.5 1.5-4.5 1.5-1.5 4.5-1.5-4.5-4.5-1.5 4.5-1.5L9.9 3.5Z"
      fill="currentColor"
      fillOpacity="0.28"
    />
    <path
      d="M17.5 13.5 18.4 16l2.5.9-2.5.9-.9 2.5-.9-2.5-2.5-.9 2.5-.9.9-2.5Z"
      fill="currentColor"
      fillOpacity="0.35"
    />
  </>
));

export const Star = makeAppleIcon("", (_sw, fill) => (
  <polygon
    points="12 2.5 15.09 8.26 21.5 9.27 16.8 14.14 17.9 20.6 12 17.6 6.1 20.6 7.2 14.14 2.5 9.27 8.91 8.26 12 2.5"
    fill={fill === "none" ? "currentColor" : fill}
    fillOpacity={fill === "none" ? 0.16 : 1}
  />
));

export const Sun = makeAppleIcon("qsvg-gear-hover", () => (
  <>
    <circle cx="12" cy="12" r="4.2" {...DF} />
    <path d="M12 2.5v2M12 19.5v2M5.2 5.2l1.4 1.4M17.4 17.4l1.4 1.4M2.5 12h2M19.5 12h2M5.2 18.8l1.4-1.4M17.4 6.6l1.4-1.4" />
  </>
));

export const Terminal = makeAppleIcon("", () => (
  <>
    <rect x="2.5" y="4" width="19" height="16" rx="3.2" {...DF} />
    <polyline points="6.8 14.8 10.2 11.6 6.8 8.4" />
    <line x1="12.5" x2="17.2" y1="15" y2="15" />
  </>
));

export const Trash2 = makeAppleIcon("", () => (
  <>
    <path d="M3.5 6h17" />
    <path d="M18.5 6v13a2.5 2.5 0 0 1-2.5 2.5H8A2.5 2.5 0 0 1 5.5 19V6" {...DF} />
    <path d="M8.5 6V4.5A2 2 0 0 1 10.5 2.5h3a2 2 0 0 1 2 2V6" />
    <line x1="10" x2="10" y1="10.5" y2="16.5" />
    <line x1="14" x2="14" y1="10.5" y2="16.5" />
  </>
));

export const Upload = makeAppleIcon("qsvg-bounce-up", () => (
  <>
    <path d="M21 15v3.5A2.5 2.5 0 0 1 18.5 21h-13A2.5 2.5 0 0 1 3 18.5V15" />
    <polyline points="16.5 8 12 3.5 7.5 8" />
    <line x1="12" x2="12" y1="3.5" y2="15" />
  </>
));

export const User = makeAppleIcon("", () => (
  <>
    <path d="M19 21v-1.8a4.2 4.2 0 0 0-4.2-4.2H9.2A4.2 4.2 0 0 0 5 19.2V21" {...DF} />
    <circle cx="12" cy="7.5" r="4" {...DF} />
  </>
));

export const UserCheck = makeAppleIcon("", () => (
  <>
    <path d="M16 21v-1.8A4.2 4.2 0 0 0 11.8 15H6.2A4.2 4.2 0 0 0 2 19.2V21" {...DF} />
    <circle cx="9" cy="7.5" r="4" {...DF} />
    <polyline points="16.2 11.2 18.2 13.2 22 9.2" />
  </>
));

export const VolumeX = makeAppleIcon("", () => (
  <>
    <path
      d="M11 4.702a.705.705 0 0 0-1.203-.498L6.413 7.587A1.4 1.4 0 0 1 5.416 8H3.5A1.5 1.5 0 0 0 2 9.5v5A1.5 1.5 0 0 0 3.5 16h1.916a1.4 1.4 0 0 1 .997.413l3.383 3.384A.705.705 0 0 0 11 19.298z"
      {...DF}
    />
    <line x1="21.5" x2="16" y1="9.2" y2="14.8" />
    <line x1="16" x2="21.5" y1="9.2" y2="14.8" />
  </>
));

export const Wifi = makeAppleIcon("", () => (
  <>
    <circle cx="12" cy="19.5" r="1.2" fill="currentColor" stroke="none" />
    <path d="M2.5 9.2a14.5 14.5 0 0 1 19 0" />
    <path d="M5.6 13a10 10 0 0 1 12.8 0" />
    <path d="M8.8 16.4a5.2 5.2 0 0 1 6.4 0" />
  </>
));

export const X = makeAppleIcon("", () => (
  <>
    <path d="M18 6 6 18" />
    <path d="m6 6 12 12" />
  </>
));

export const Mic = makeAppleIcon("", () => (
  <>
    <rect x="9" y="2.5" width="6" height="11" rx="3" {...DF} />
    <path d="M5.5 11a6.5 6.5 0 0 0 13 0" />
    <line x1="12" x2="12" y1="17.5" y2="21.5" />
    <line x1="8.5" x2="15.5" y1="21.5" y2="21.5" />
  </>
));

export const Zap = makeAppleIcon("", () => (
  <polygon points="13 2 3.5 13.5 11.5 13.5 10.5 22 20.5 10.5 12.5 10.5 13 2" {...DF} />
));
