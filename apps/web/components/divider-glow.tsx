/** A thin glowing line along the top of a section. */
export function DividerGlow() {
  return (
    <div className="pointer-events-none absolute inset-x-0 top-0 h-px bg-gradient-to-r from-transparent via-accent/30 to-transparent" />
  );
}
