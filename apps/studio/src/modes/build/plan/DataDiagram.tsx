/**
 * The data model as a picture: one card per table with its columns, a line per reference.
 * Laid out automatically in layers by reference (a table sits right of the tables it points to).
 * Compare shows two schemas at once: added green, changed amber, removed red and struck through.
 */
import { useMemo } from 'react';
import { KeyRound, Link2 } from 'lucide-react';
import { deepEqual } from '@/model/spec';
import type { ColumnSpec, DataSpec, TableSpec } from '@/model/types';
import { Badge, cn } from '@/ui';
import { Surface, arrowHead } from './Surface';

export type Show = 'now' | 'planned' | 'compare';
type Mark = 'same' | 'added' | 'changed' | 'removed';
interface ColView { name: string; col: ColumnSpec; mark: Mark }
interface TableView { name: string; mark: Mark; cols: ColView[]; x: number; y: number; h: number; depth: number }

const W = 236;
const HEAD = 30;
const ROW = 22;
const FOOT = 6;
const GAP_X = 92;
const GAP_Y = 26;

/** What a column is, in a few words: "uuid, key", "text, one of admin, member", "timestamp, may be empty". */
export function describeColumn(c: ColumnSpec): string {
  const parts: string[] = [c.type];
  if (c.pk) parts.push('key');
  if (c.ref) parts.push(`to ${c.ref.table}.${c.ref.column}${c.ref.onDelete ? ` (${c.ref.onDelete === 'cascade' ? 'deleted with it' : c.ref.onDelete === 'set null' ? 'emptied when it is deleted' : 'blocks its delete'})` : ''}`);
  if (c.enum?.length) parts.push(`one of ${c.enum.join(', ')}`);
  if (c.unique) parts.push('unique');
  if (c.default) parts.push(`default ${c.default}`);
  if (c.nullable) parts.push('may be empty');
  return parts.join(', ');
}

function tablesToShow(now: DataSpec, planned: DataSpec, show: Show): Omit<TableView, 'x' | 'y' | 'h' | 'depth'>[] {
  const cols = (t: TableSpec, mark: Mark): ColView[] => Object.entries(t.columns ?? {}).map(([name, col]) => ({ name, col, mark }));
  if (show !== 'compare') return Object.entries((show === 'now' ? now : planned).tables).map(([name, t]) => ({ name, mark: 'same' as const, cols: cols(t, 'same') }));
  const out: Omit<TableView, 'x' | 'y' | 'h' | 'depth'>[] = [];
  for (const name of new Set([...Object.keys(now.tables), ...Object.keys(planned.tables)])) {
    const a = now.tables[name];
    const b = planned.tables[name];
    if (!a && b) out.push({ name, mark: 'added', cols: cols(b, 'added') });
    else if (a && !b) out.push({ name, mark: 'removed', cols: cols(a, 'removed') });
    else if (a && b) {
      const list: ColView[] = Object.entries(b.columns ?? {}).map(([c, col]) => ({ name: c, col, mark: !a.columns?.[c] ? 'added' : deepEqual(a.columns[c], col) ? 'same' : 'changed' }));
      for (const [c, col] of Object.entries(a.columns ?? {})) if (!b.columns?.[c]) list.push({ name: c, col, mark: 'removed' });
      out.push({ name, mark: list.some((c) => c.mark !== 'same') ? 'changed' : 'same', cols: list });
    }
  }
  return out;
}

/** Layers by reference: a table that points to nothing is in the first column; others sit one right of the furthest table they point to. */
function layout(tables: Omit<TableView, 'x' | 'y' | 'h' | 'depth'>[]): { tables: TableView[]; width: number; height: number } {
  const byName = new Map(tables.map((t) => [t.name, t]));
  const depth = new Map<string, number>();
  const visit = (name: string, seen: Set<string>): number => {
    if (depth.has(name)) return depth.get(name)!;
    if (seen.has(name)) return 0;
    seen.add(name);
    let d = 0;
    for (const c of byName.get(name)?.cols ?? []) if (c.col.ref && c.col.ref.table !== name && byName.has(c.col.ref.table)) d = Math.max(d, visit(c.col.ref.table, seen) + 1);
    depth.set(name, d);
    return d;
  };
  for (const t of tables) visit(t.name, new Set());
  const columns: TableView[][] = [];
  for (const t of tables) {
    const d = depth.get(t.name) ?? 0;
    (columns[d] ??= []).push({ ...t, depth: d, x: d * (W + GAP_X), y: 0, h: HEAD + t.cols.length * ROW + FOOT });
  }
  const placed = new Map<string, TableView>();
  let height = 0;
  for (const col of columns) {
    if (!col) continue;
    // Tables go near the tables they point to, to keep the lines short.
    const centre = (t: TableView) => {
      const ys = t.cols.map((c) => (c.col.ref ? placed.get(c.col.ref.table) : undefined)).filter((p): p is TableView => !!p).map((p) => p.y + p.h / 2);
      return ys.length ? ys.reduce((a, b) => a + b, 0) / ys.length : Number.MAX_SAFE_INTEGER;
    };
    if (col[0]!.depth > 0) col.sort((a, b) => centre(a) - centre(b));
    let y = 0;
    for (const t of col) {
      t.y = y;
      y += t.h + GAP_Y;
      placed.set(t.name, t);
    }
    height = Math.max(height, y - GAP_Y);
  }
  // Centre every column on the tallest one.
  for (const col of columns) {
    if (!col?.length) continue;
    const last = col[col.length - 1]!;
    const shift = Math.round((height - (last.y + last.h)) / 2);
    for (const t of col) t.y += shift;
  }
  return { tables: columns.flat().filter(Boolean), width: Math.max(W, columns.length * (W + GAP_X) - GAP_X), height: Math.max(height, HEAD) };
}

const MARK_ROW: Record<Mark, string> = { same: '', added: 'bg-ok-soft text-ok-ink', changed: 'bg-warn-soft text-warn-ink', removed: 'bg-bad-soft text-bad-ink line-through' };
const MARK_BOX: Record<Mark, string> = { same: 'border-line-strong', added: 'border-ok', changed: 'border-warn', removed: 'border-bad opacity-80' };
const MARK_HEAD: Record<Mark, string> = { same: 'bg-panel-2', added: 'bg-ok-soft', changed: 'bg-panel-2', removed: 'bg-bad-soft line-through' };
const MARK_STROKE: Record<Mark, string> = { same: 'var(--color-faint)', added: 'var(--color-ok)', changed: 'var(--color-warn)', removed: 'var(--color-bad)' };

export interface DataDiagramProps {
  now: DataSpec;
  planned: DataSpec;
  show: Show;
  /** Makes tables clickable. */
  onTable?: (name: string) => void;
  wheelZoom?: boolean;
  /** Words for the second schema in the legend: "Planned", "Built". */
  afterLabel?: string;
  className?: string;
}

export function DataDiagram({ now, planned, show, onTable, wheelZoom, afterLabel = 'Planned', className }: DataDiagramProps) {
  const model = useMemo(() => layout(tablesToShow(now, planned, show)), [now, planned, show]);
  const lines = useMemo(() => {
    const at = new Map(model.tables.map((t) => [t.name, t]));
    const out: { d: string; head: string; mark: Mark; key: string }[] = [];
    for (const t of model.tables) {
      t.cols.forEach((c, i) => {
        const target = c.col.ref ? at.get(c.col.ref.table) : undefined;
        if (!c.col.ref || !target) return;
        const row = Math.max(0, target.cols.findIndex((x) => x.name === c.col.ref!.column));
        const y1 = t.y + HEAD + i * ROW + ROW / 2;
        const y2 = target.y + HEAD + row * ROW + ROW / 2;
        const mark: Mark = t.mark === 'added' || c.mark === 'added' ? 'added' : t.mark === 'removed' || c.mark === 'removed' ? 'removed' : c.mark === 'changed' ? 'changed' : 'same';
        if (target.x < t.x) {
          const x1 = t.x;
          const x2 = target.x + W;
          const bend = Math.max(36, (x1 - x2) * 0.45);
          out.push({ key: `${t.name}.${c.name}`, mark, d: `M ${x1} ${y1} C ${x1 - bend} ${y1}, ${x2 + bend + 8} ${y2}, ${x2 + 8} ${y2}`, head: arrowHead(x2 + 1, y2, Math.PI) });
        } else {
          // Same column or a loop: go round the right side.
          const x1 = t.x + W;
          const x2 = target.x + W;
          const out2 = Math.max(x1, x2) + 44;
          out.push({ key: `${t.name}.${c.name}`, mark, d: `M ${x1} ${y1} C ${out2} ${y1}, ${out2} ${y2}, ${x2 + 8} ${y2}`, head: arrowHead(x2 + 1, y2, Math.PI) });
        }
      });
    }
    return out;
  }, [model]);

  const legend = show === 'compare' ? (
    <div className="flex items-center gap-1.5 rounded-md border border-line bg-panel px-2 py-1 text-2xs text-muted shadow-raise">
      <span>Now compared with {afterLabel.toLowerCase()}:</span>
      <Badge tone="ok">Added</Badge>
      <Badge tone="warn">Changed</Badge>
      <Badge tone="bad">Removed</Badge>
    </div>
  ) : undefined;

  return (
    <Surface width={model.width} height={model.height} label="Data model" fitKey={`${show}:${model.tables.length}:${model.height}`} wheelZoom={wheelZoom} overlay={legend} className={className}>
      <svg width={model.width} height={model.height} className="pointer-events-none absolute left-0 top-0 overflow-visible" aria-hidden>
        {lines.map((l) => (
          <g key={l.key}>
            <path d={l.d} fill="none" stroke={MARK_STROKE[l.mark]} strokeWidth={1.5} strokeDasharray={l.mark === 'removed' ? '4 3' : undefined} />
            <path d={l.head} fill={MARK_STROKE[l.mark]} />
          </g>
        ))}
      </svg>
      {model.tables.map((t) => {
        const Box = onTable ? 'button' : 'div';
        return (
          <Box
            key={t.name}
            {...(onTable ? { type: 'button' as const, onClick: () => onTable(t.name), 'aria-label': `Table ${t.name}` } : { role: 'group', 'aria-label': `Table ${t.name}` })}
            className={cn('absolute overflow-hidden rounded-md border bg-panel text-left shadow-raise', MARK_BOX[t.mark], onTable && 'cursor-pointer hover:border-blue focus-visible:border-blue')}
            style={{ left: t.x, top: t.y, width: W, height: t.h }}
          >
            <div className={cn('flex items-center gap-1.5 border-b border-line px-2 font-mono text-xs font-semibold text-ink', MARK_HEAD[t.mark])} style={{ height: HEAD }}>
              <span className="min-w-0 flex-1 truncate">{t.name}</span>
              {t.mark === 'added' && <Badge tone="ok">New</Badge>}
              {t.mark === 'removed' && <Badge tone="bad">Removed</Badge>}
              {t.mark === 'changed' && <Badge tone="warn">Changed</Badge>}
            </div>
            {t.cols.map((c) => (
              <div key={c.name} title={describeColumn(c.col)} className={cn('flex items-center gap-1.5 px-2 text-2xs', MARK_ROW[c.mark])} style={{ height: ROW }}>
                <span className="grid w-3 shrink-0 place-items-center text-faint">{c.col.pk ? <KeyRound className="size-3" aria-label="Key" /> : c.col.ref ? <Link2 className="size-3" aria-label="Reference" /> : null}</span>
                <span className={cn('min-w-0 flex-1 truncate font-mono', c.mark === 'same' && 'text-ink')}>{c.name}</span>
                <span className={cn('max-w-[58%] shrink-0 truncate', c.mark === 'same' ? 'text-muted' : 'opacity-80')}>
                  {c.col.ref ? `${c.col.ref.table}.${c.col.ref.column}` : c.col.enum?.length ? c.col.enum.join(' | ') : c.col.type}
                  {c.col.nullable ? ' ?' : ''}
                </span>
              </div>
            ))}
          </Box>
        );
      })}
    </Surface>
  );
}
