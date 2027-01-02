// The strip's and the drawer's icons, drawn here so they look the same on every platform
// (a symbol character comes from whichever font the system falls back to). Each is
// decoration for a button that carries its own label.
import type { ReactNode } from "react";

function Icon({ children }: { children: ReactNode }) {
  return (
    <svg
      className="nhk-icon-glyph"
      viewBox="0 0 16 16"
      fill="none"
      stroke="currentColor"
      strokeWidth="1.5"
      strokeLinecap="round"
      strokeLinejoin="round"
      aria-hidden
    >
      {children}
    </svg>
  );
}

export const ReloadIcon = () => (
  <Icon>
    <path d="M13 8a5 5 0 1 1-1.6-3.7" />
    <path d="M13 2v3h-3" />
  </Icon>
);

export const BypassIcon = () => (
  <Icon>
    <path d="M8 2v6" />
    <path d="M4.6 4.4a5 5 0 1 0 6.8 0" />
  </Icon>
);

export const RoutingIcon = () => (
  <Icon>
    <path d="M2 5h11M10.5 2.5 13 5l-2.5 2.5" />
    <path d="M14 11H3M5.5 8.5 3 11l2.5 2.5" />
  </Icon>
);

export const MacrosIcon = () => (
  <Icon>
    <circle cx="8" cy="8" r="5.5" />
    <circle cx="8" cy="8" r="2" />
  </Icon>
);

export const DiagnosticsIcon = () => (
  <Icon>
    <circle cx="8" cy="8" r="6" />
    <path d="M8 7.5V11M8 5v.01" />
  </Icon>
);

export const SettingsIcon = () => (
  <Icon>
    <path d="M2 4h6M12 4h2M2 8h1M7 8h7M2 12h6M12 12h2" />
    <circle cx="10" cy="4" r="1.6" />
    <circle cx="5" cy="8" r="1.6" />
    <circle cx="10" cy="12" r="1.6" />
  </Icon>
);

export const PresetsIcon = () => (
  <Icon>
    <path d="M3 3.5h10M3 8h10M3 12.5h6" />
    <path d="m11.5 11 1.5 1.5L15 10" />
  </Icon>
);

export const CloseIcon = () => (
  <Icon>
    <path d="m4 4 8 8M12 4l-8 8" />
  </Icon>
);

export const ChainIcon = () => (
  <Icon>
    <rect x="1.5" y="5" width="4.5" height="6" rx="1" />
    <rect x="10" y="5" width="4.5" height="6" rx="1" />
    <path d="M6 8h4" />
  </Icon>
);

export const AddIcon = () => (
  <Icon>
    <path d="M8 3v10M3 8h10" />
  </Icon>
);

export const ParallelIcon = () => (
  <Icon>
    <path d="M1.5 4.5h6.5M1.5 11.5h6.5" />
    <path d="M12 5.5v5M9.5 8h5" />
  </Icon>
);

export const GripIcon = () => (
  <Icon>
    <path d="M6 4h.01M10 4h.01M6 8h.01M10 8h.01M6 12h.01M10 12h.01" strokeWidth="2.2" />
  </Icon>
);

export const EarlierIcon = () => (
  <Icon>
    <path d="m10 3.5-4.5 4.5 4.5 4.5" />
  </Icon>
);

export const LaterIcon = () => (
  <Icon>
    <path d="m6 3.5 4.5 4.5-4.5 4.5" />
  </Icon>
);

export const UpIcon = () => (
  <Icon>
    <path d="m3.5 10 4.5-4.5 4.5 4.5" />
  </Icon>
);

export const DownIcon = () => (
  <Icon>
    <path d="m3.5 6 4.5 4.5 4.5-4.5" />
  </Icon>
);
