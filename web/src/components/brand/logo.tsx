import { useId } from "react";
import { cn } from "@/lib/utils";
import { site } from "@/config/site";

/** Brand mark: three staggered spans, like a trace waterfall, on the brand gradient. */
export function LogoMark({ size = 28, className }: { size?: number; className?: string }) {
  const id = useId().replace(/:/g, "");
  return (
    <svg
      width={size}
      height={size}
      viewBox="0 0 32 32"
      fill="none"
      aria-hidden="true"
      className={cn("logo-mark", className)}
    >
      <defs>
        <linearGradient
          id={`lg-${id}`}
          x1="0"
          y1="0"
          x2="32"
          y2="32"
          gradientUnits="userSpaceOnUse"
        >
          <stop offset="0" style={{ stopColor: "var(--lp-cyan-strong)" }} />
          <stop offset="0.55" style={{ stopColor: "var(--lp-violet-strong)" }} />
          <stop offset="1" style={{ stopColor: "var(--lp-pink-strong)" }} />
        </linearGradient>
      </defs>
      <rect width="32" height="32" rx="9" fill={`url(#lg-${id})`} />
      <g stroke="#fff" strokeWidth="3.2" strokeLinecap="round">
        <path d="M8 10.5h9" opacity="0.6" />
        <path d="M12 16h12" />
        <path d="M16.5 21.5h5" opacity="0.85" />
      </g>
    </svg>
  );
}

export function Logo({ className, showName = true }: { className?: string; showName?: boolean }) {
  return (
    <span className={cn("logo", className)}>
      <LogoMark />
      {showName && <span className="logo-name nav-label">{site.name}</span>}
    </span>
  );
}
