type BadgeProps = { label: string; tone?: "info" | "warn" };

export function Badge({ label, tone = "info" }: BadgeProps) {
  return (
    <span data-tone={tone} className="rounded bg-ink px-2 py-1 text-sm">
      {label}
    </span>
  );
}
