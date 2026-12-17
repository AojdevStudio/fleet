export function Icon({ name, size = 14 }: { name: IconName; size?: number }) {
  const common = {
    width: size,
    height: size,
    viewBox: "0 0 16 16",
    fill: "none",
    stroke: "currentColor",
    strokeWidth: 1.4,
    strokeLinecap: "round" as const,
    strokeLinejoin: "round" as const,
  };
  switch (name) {
    case "search":
      return <svg {...common}><circle cx="6.8" cy="6.8" r="4.3" /><path d="m10 10 3.5 3.5" /></svg>;
    case "server":
      return <svg {...common}><rect x="2" y="2" width="12" height="5" rx="1.5" /><rect x="2" y="9" width="12" height="5" rx="1.5" /><path d="M5 4.5h.01M5 11.5h.01" /></svg>;
    case "inbox":
      return <svg {...common}><path d="m2 9 2-6h8l2 6v4H2zM2 9h4l1 2h2l1-2h4" /></svg>;
    case "grid":
      return (
        <svg {...common}>
          <rect x="2" y="2" width="5" height="5" rx="1.2" />
          <rect x="9" y="2" width="5" height="5" rx="1.2" />
          <rect x="2" y="9" width="5" height="5" rx="1.2" />
          <rect x="9" y="9" width="5" height="5" rx="1.2" />
        </svg>
      );
    case "queue":
      return (
        <svg {...common}>
          <path d="M3 4h10M3 8h10M3 12h6" />
        </svg>
      );
    case "balance":
      return (
        <svg {...common}>
          <path d="M8 2.5v11M5 13.5h6M3 4.5h10M3 4.5 1.5 8.5a1.6 1.6 0 0 0 3 0zM13 4.5l-1.5 4a1.6 1.6 0 0 0 3 0z" />
        </svg>
      );
    case "chevron":
      return (
        <svg {...common}>
          <path d="M6 4l4 4-4 4" />
        </svg>
      );
    case "refresh":
      return (
        <svg {...common}>
          <path d="M13 8a5 5 0 1 1-1.5-3.6M13 2.5V5h-2.5" />
        </svg>
      );
    case "machine":
      return (
        <svg {...common}>
          <rect x="2" y="3" width="12" height="8" rx="1.5" />
          <path d="M6 14h4M8 11v3" />
        </svg>
      );
    case "runner":
      return (
        <svg {...common}>
          <circle cx="8" cy="8" r="5.5" />
          <path d="M7 5.8l2.6 2.2L7 10.2z" fill="currentColor" stroke="none" />
        </svg>
      );
    case "plus":
      return (
        <svg {...common}>
          <path d="M8 3v10M3 8h10" />
        </svg>
      );
    case "alert":
      return (
        <svg {...common}>
          <path d="M8 2.5l6 10.5H2z" />
          <path d="M8 7v2.5M8 11.2v.1" />
        </svg>
      );
    case "external":
      return (
        <svg {...common}>
          <path d="M9 3h4v4M13 3L7.5 8.5M11 9.5V13H3V5h3.5" />
        </svg>
      );
    case "settings":
      return (
        <svg {...common}>
          <circle cx="8" cy="8" r="2.1" />
          <path d="M6.6 1.8h2.8l.4 1.5c.4.1.8.3 1.1.5l1.4-.6 1.4 2.4-1.1 1c.1.4.1.9 0 1.4l1.1 1-1.4 2.4-1.4-.6c-.3.2-.7.4-1.1.5l-.4 1.5H6.6l-.4-1.5c-.4-.1-.8-.3-1.1-.5l-1.4.6-1.4-2.4 1.1-1a4.7 4.7 0 0 1 0-1.4l-1.1-1 1.4-2.4 1.4.6c.3-.2.7-.4 1.1-.5l.4-1.5Z" />
        </svg>
      );
    case "folder":
      return (
        <svg {...common}>
          <path d="M2 4.2A1.2 1.2 0 0 1 3.2 3h3l1.3 1.5h5.3A1.2 1.2 0 0 1 14 5.7v6.1a1.2 1.2 0 0 1-1.2 1.2H3.2A1.2 1.2 0 0 1 2 11.8V4.2Z" />
        </svg>
      );
    case "agent":
      return (
        <svg {...common}>
          <path d="M8 2.2v2M4 6.5h8a1.5 1.5 0 0 1 1.5 1.5v3.5A1.5 1.5 0 0 1 12 13H4a1.5 1.5 0 0 1-1.5-1.5V8A1.5 1.5 0 0 1 4 6.5Z" />
          <circle cx="6" cy="9.6" r=".8" fill="currentColor" stroke="none" />
          <circle cx="10" cy="9.6" r=".8" fill="currentColor" stroke="none" />
        </svg>
      );
    case "check":
      return (
        <svg {...common}>
          <path d="M3.5 8.5l3 3 6-7" />
        </svg>
      );
    case "x":
      return (
        <svg {...common}>
          <path d="M4 4l8 8M12 4l-8 8" />
        </svg>
      );
    case "dash":
      return (
        <svg {...common}>
          <path d="M4.5 8h7" />
        </svg>
      );
    case "plan":
      return (
        <svg {...common}>
          <rect x="3" y="2.5" width="10" height="11" rx="1.5" />
          <path d="M5.5 6h5M5.5 8.5h5M5.5 11h3" />
        </svg>
      );
    case "apple":
      return (
        <svg {...common}>
          <path d="M10.6 8.6c0-1.5 1.2-2.2 1.3-2.3-.7-1-1.8-1.2-2.2-1.2-.9-.1-1.8.6-2.3.6-.5 0-1.2-.5-2-.5-1 0-2 .6-2.5 1.6-1.1 1.9-.3 4.7.8 6.2.5.8 1.1 1.6 1.9 1.6.8 0 1-.5 2-.5s1.2.5 2 .5c.8 0 1.4-.8 1.9-1.5.6-.9.8-1.7.8-1.8 0 0-1.6-.6-1.7-2.7z" />
          <path d="M9.3 3.6c.4-.5.7-1.2.6-1.9-.6 0-1.4.4-1.8.9-.4.4-.7 1.1-.6 1.8.7.1 1.4-.3 1.8-.8z" />
        </svg>
      );
    case "linux":
      return (
        <svg {...common}>
          <rect x="1.8" y="2.5" width="12.4" height="11" rx="2" />
          <path d="M4.5 6.5l2 1.6-2 1.6M8 10h3.5" />
        </svg>
      );
    case "windows":
      return (
        <svg {...common}>
          <path d="M2.5 3.6l4.6-.7v4.6H2.5zM8.6 2.7l4.9-.7v5.5H8.6zM2.5 9h4.6v4.6l-4.6-.7zM8.6 9h4.9v5.5l-4.9-.7z" />
        </svg>
      );
    case "layers":
      return (
        <svg {...common}>
          <path d="M8 2.5l5.5 2.8L8 8.1 2.5 5.3z" />
          <path d="M2.5 8l5.5 2.8L13.5 8M2.5 10.7l5.5 2.8 5.5-2.8" />
        </svg>
      );
    case "unlink":
      return (
        <svg {...common}>
          <path d="M6.5 4.5l1-1a2.8 2.8 0 0 1 4 4l-1 1M9.5 11.5l-1 1a2.8 2.8 0 0 1-4-4l1-1M2.5 2.5l11 11" />
        </svg>
      );
    case "move":
      return (
        <svg {...common}>
          <path d="M2.5 5.5h10M10 3l2.5 2.5L10 8M13.5 10.5h-10M6 8l-2.5 2.5L6 13" />
        </svg>
      );
    case "retire":
      return (
        <svg {...common}>
          <path d="M2.5 4.5h11M6 4.5V3h4v1.5M4 4.5l.7 9h6.6l.7-9M6.8 7v4M9.2 7v4" />
        </svg>
      );
    case "pulse":
      return (
        <svg {...common}>
          <path d="M1.5 8.5h3l1.5-4 3 7 1.5-3h4" />
        </svg>
      );
    case "history":
      return (
        <svg {...common}>
          <path d="M2.8 8a5.2 5.2 0 1 0 1.5-3.7M2.5 2.5v2.4h2.4M8 5v3.2l2 1.3" />
        </svg>
      );
    case "stethoscope":
      return (
        <svg {...common}>
          <path d="M4 2.5H3v4a3 3 0 0 0 6 0v-4H8M6 9.5v1a3 3 0 0 0 6 0V9" />
          <circle cx="12" cy="7.5" r="1.5" />
        </svg>
      );
    case "priority":
      return (
        <svg {...common}>
          <path d="M8 13V3.5M4 7.5l4-4 4 4" />
        </svg>
      );
    case "vps":
      // A cube: a virtual machine.
      return (
        <svg {...common}>
          <path d="M8 1.8 13.5 4.8v6.4L8 14.2 2.5 11.2V4.8z" />
          <path d="M2.5 4.8 8 7.8l5.5-3M8 7.8v6.4" />
        </svg>
      );
    case "storage":
      // A drive bay with two disks.
      return (
        <svg {...common}>
          <rect x="2" y="3" width="12" height="10" rx="1.5" />
          <path d="M2 8h12M4.5 5.5h4M4.5 10.5h4" />
          <path d="M11.5 5.5h.01M11.5 10.5h.01" />
        </svg>
      );
  }
}

export type IconName =
  | "search"
  | "server"
  | "inbox"
  | "grid"
  | "queue"
  | "balance"
  | "chevron"
  | "refresh"
  | "machine"
  | "runner"
  | "plus"
  | "alert"
  | "external"
  | "settings"
  | "folder"
  | "agent"
  | "check"
  | "x"
  | "dash"
  | "plan"
  | "priority"
  | "apple"
  | "linux"
  | "windows"
  | "layers"
  | "unlink"
  | "move"
  | "retire"
  | "pulse"
  | "history"
  | "stethoscope"
  | "vps"
  | "storage";
