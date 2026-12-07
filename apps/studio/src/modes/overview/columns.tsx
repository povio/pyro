/**
 * The table's columns: which exist, how wide each is, and which are shown.
 *
 * Key and Title are always there. Every other column can be turned off in the Columns menu. When
 * the table has no room for all of them, Milestone, Plan and Tests are left out first (the board
 * and the ticket still say them), so the main columns never need sideways scrolling. A column you
 * turn on yourself stays on, and the table scrolls when it must.
 */
import { useLayoutEffect, useState } from 'react';
import type { RefObject } from 'react';
import { Columns3, RotateCcw } from 'lucide-react';
import { Button, Menu } from '@/ui';
import type { MenuItem } from '@/ui';

export type ColumnId = 'key' | 'title' | 'status' | 'priority' | 'type' | 'assignees' | 'milestone' | 'branch' | 'plan' | 'agent' | 'pr' | 'tests';
export interface ColumnDef {
  id: ColumnId;
  label: string;
  /** px. 0 = takes what is left (the title). */
  width: number;
  /** Always shown. */
  fixed?: boolean;
}
export const COLUMNS: ColumnDef[] = [
  { id: 'key', label: 'Key', width: 78, fixed: true },
  { id: 'title', label: 'Title', width: 0, fixed: true },
  { id: 'status', label: 'Status', width: 100 },
  { id: 'priority', label: 'Priority', width: 84 },
  { id: 'type', label: 'Type', width: 82 },
  { id: 'assignees', label: 'Assignees', width: 80 },
  { id: 'milestone', label: 'Milestone', width: 100 },
  { id: 'branch', label: 'Branch', width: 150 },
  { id: 'plan', label: 'Plan', width: 108 },
  { id: 'agent', label: 'Agent', width: 120 },
  { id: 'pr', label: 'PR', width: 74 },
  { id: 'tests', label: 'Tests', width: 132 },
];
/** The least the title gets before the table scrolls sideways. */
const TITLE_MIN = 200;
/** Left out first when there is no room, in this order. */
const SPARE: ColumnId[] = ['milestone', 'plan', 'tests'];

/** What you turned on or off yourself. A column that is not in here follows the width. */
export type Chosen = Partial<Record<ColumnId, boolean>>;
export interface Shown {
  ids: ColumnId[];
  /** Left out only because there is no room. */
  fitted: ColumnId[];
  /** The width the shown columns need, in px. */
  needs: number;
}
const needs = (ids: ColumnId[]): number => COLUMNS.reduce((n, c) => (ids.includes(c.id) ? n + (c.width || TITLE_MIN) : n), 0);

/** The columns to show in `width` px (0 = not measured yet: everything you have not turned off). */
export function shownColumns(width: number, chosen: Chosen): Shown {
  let ids = COLUMNS.filter((c) => c.fixed || chosen[c.id] !== false).map((c) => c.id);
  const fitted: ColumnId[] = [];
  for (const id of SPARE) {
    if (!width || needs(ids) <= width) break;
    if (chosen[id] !== undefined || !ids.includes(id)) continue;
    ids = ids.filter((x) => x !== id);
    fitted.push(id);
  }
  return { ids, fitted, needs: needs(ids) };
}

/** The inner width of an element, kept up to date. 0 until it is measured. */
export function useWidth(ref: RefObject<HTMLElement | null>): number {
  const [width, setWidth] = useState(0);
  useLayoutEffect(() => {
    const el = ref.current;
    if (!el) return;
    const measure = () => setWidth(el.clientWidth);
    measure();
    if (typeof ResizeObserver !== 'undefined') {
      const ro = new ResizeObserver(measure);
      ro.observe(el);
      return () => ro.disconnect();
    }
    window.addEventListener('resize', measure);
    return () => window.removeEventListener('resize', measure);
  }, [ref]);
  return width;
}

export function ColumnsMenu({ shown, chosen, compact, onChange }: { shown: Shown; chosen: Chosen; /** No room for the word: the icon and the count of hidden columns. */ compact?: boolean; onChange: (next: Chosen | undefined) => void }) {
  const hidden = COLUMNS.length - shown.ids.length;
  const items: MenuItem[] = [
    { type: 'section', label: 'Columns' },
    ...COLUMNS.filter((c) => !c.fixed).map((c): MenuItem => {
      const on = shown.ids.includes(c.id);
      return { id: c.id, label: c.label, checked: on, keepOpen: true, hint: shown.fitted.includes(c.id) ? 'no room' : undefined, onSelect: () => onChange({ ...chosen, [c.id]: !on }) };
    }),
    ...(Object.keys(chosen).length ? ([{ type: 'separator' }, { id: 'fit', label: 'Fit to the width', icon: RotateCcw, onSelect: () => onChange(undefined) }] satisfies MenuItem[]) : []),
  ];
  const label = hidden ? `Columns, ${hidden} hidden` : 'Columns';
  return (
    <Menu
      aria-label="Columns"
      placement="bottom-end"
      items={items}
      trigger={
        <Button variant="ghost" icon={Columns3} aria-label={label} title={shown.fitted.length ? `${label}: some are left out to fit the width. Turn them on here.` : label} className="gap-1 px-2 text-muted">
          {!compact && <span>Columns</span>}
          {hidden > 0 && <span className="rounded-full bg-panel-3 px-1.5 text-2xs leading-4 text-muted tnum">+{hidden}</span>}
        </Button>
      }
    />
  );
}
