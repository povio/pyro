import { cn } from './cn';

export type AvatarSize = 'xs' | 'sm' | 'md' | 'lg';

export interface AvatarProps {
  /** Full name: gives the initials, the colour and the accessible name. */
  name: string;
  /** Override the colour picked from the name (any CSS colour). */
  color?: string;
  size?: AvatarSize;
  /** Draw a panel-coloured ring, for avatars that overlap. */
  ring?: boolean;
  className?: string;
}

/* Fixed hues with enough contrast for white initials in both themes. */
export const AVATAR_COLORS = ['#2f6bff', '#0f8a4f', '#7c3aed', '#d9480f', '#0b7f9c', '#b425c4', '#a56a05', '#cf2f2f'];

const sizes: Record<AvatarSize, string> = {
  xs: 'size-4 text-[8px]',
  sm: 'size-5 text-[9px]',
  md: 'size-6 text-[10px]',
  lg: 'size-8 text-xs',
};

export function initials(name: string): string {
  const words = name.trim().split(/\s+/).filter(Boolean);
  if (words.length === 0) return '?';
  if (words.length === 1) return words[0].slice(0, 2).toUpperCase();
  return (words[0][0] + words[words.length - 1][0]).toUpperCase();
}

export function avatarColor(name: string): string {
  let hash = 0;
  for (let i = 0; i < name.length; i++) hash = (hash * 31 + name.charCodeAt(i)) >>> 0;
  return AVATAR_COLORS[hash % AVATAR_COLORS.length];
}

/** A person: initials on a colour. */
export function Avatar({ name, color, size = 'md', ring, className }: AvatarProps) {
  return (
    <span
      role="img"
      aria-label={name}
      title={name}
      className={cn(
        'inline-flex shrink-0 select-none items-center justify-center rounded-full font-semibold leading-none text-on-solid',
        sizes[size],
        ring && 'shadow-[0_0_0_1.5px_var(--color-panel)]',
        className,
      )}
      style={{ backgroundColor: color ?? avatarColor(name) }}
    >
      {initials(name)}
    </span>
  );
}

export interface AvatarStackProps {
  people: { name: string; color?: string }[];
  /** How many to show before "+N". Default 3. */
  max?: number;
  size?: AvatarSize;
  className?: string;
}

/** Overlapping avatars with a "+N" for the rest. */
export function AvatarStack({ people, max = 3, size = 'md', className }: AvatarStackProps) {
  const shown = people.slice(0, max);
  const rest = people.length - shown.length;
  return (
    <span
      role="group"
      aria-label={people.map((p) => p.name).join(', ')}
      className={cn('inline-flex shrink-0 items-center', className)}
    >
      {shown.map((person, i) => (
        <Avatar key={person.name + i} name={person.name} color={person.color} size={size} ring className={i > 0 ? '-ml-1' : undefined} />
      ))}
      {rest > 0 && (
        <span
          className={cn(
            '-ml-1 inline-flex shrink-0 items-center justify-center rounded-full bg-panel-3 font-semibold leading-none text-muted shadow-[0_0_0_1.5px_var(--color-panel)]',
            sizes[size],
          )}
        >
          +{rest}
        </span>
      )}
    </span>
  );
}
