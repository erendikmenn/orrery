/** The orbit mark. The motif appears only here and in the loading state. */
export function OrbitMark({ moving = false }: { moving?: boolean }) {
  return (
    <svg width="20" height="20" viewBox="0 0 20 20" fill="none" aria-hidden="true">
      <g className={moving ? "orbit-moving" : undefined}>
        <circle cx="10" cy="10" r="2.4" fill="currentColor" />
        <ellipse
          cx="10"
          cy="10"
          rx="8.6"
          ry="4"
          transform="rotate(-28 10 10)"
          stroke="currentColor"
          strokeWidth="1.1"
        />
        <circle cx="17.1" cy="6.1" r="1.4" fill="currentColor" />
      </g>
    </svg>
  );
}

export function Logo() {
  return (
    <span className="flex items-center gap-2">
      <span className="text-mark">
        <OrbitMark />
      </span>
      <span className="text-heading font-semibold tracking-[-0.01em]">orrery</span>
    </span>
  );
}
