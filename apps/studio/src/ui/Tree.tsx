import { useMemo, useRef, type KeyboardEvent, type ReactNode } from 'react';
import { ChevronRight } from 'lucide-react';
import { cn } from './cn';
import { useControllable } from './hooks';
import { renderIcon, type IconLike } from './icon';

export interface TreeNode {
  id: string;
  label: ReactNode;
  /** Plain text of the label when `label` is not a string (for the accessible name). */
  text?: string;
  icon?: IconLike;
  /** Muted text right after the label (a file and line, a count). */
  hint?: ReactNode;
  /** Right-aligned slot: a badge, an eye toggle. */
  trailing?: ReactNode;
  children?: TreeNode[];
  disabled?: boolean;
}

export interface TreeProps {
  nodes: TreeNode[];
  /** The selected row id. */
  selected?: string | null;
  onSelect?: (id: string, node: TreeNode) => void;
  /** Open branches. Leave out to let the tree keep them (see `defaultExpanded`). */
  expanded?: string[];
  defaultExpanded?: string[];
  onExpandedChange?: (ids: string[]) => void;
  /** Called when the pointer enters or leaves a row (canvas hover highlight). */
  onHover?: (id: string | null) => void;
  /** Indent per level in px. Default 14. */
  indent?: number;
  'aria-label'?: string;
  className?: string;
}

interface FlatRow {
  node: TreeNode;
  depth: number;
  parent: string | null;
}

/** Collapsible, selectable rows. Arrows move; Right opens, Left closes; Enter selects. */
export function Tree({ nodes, selected, onSelect, expanded: expandedProp, defaultExpanded, onExpandedChange, onHover, indent = 14, className, ...aria }: TreeProps) {
  const [expanded, setExpanded] = useControllable(expandedProp, defaultExpanded ?? [], onExpandedChange);
  const root = useRef<HTMLDivElement | null>(null);
  const open = useMemo(() => new Set(expanded), [expanded]);
  const rows = useMemo(() => {
    const out: FlatRow[] = [];
    const walk = (list: TreeNode[], depth: number, parent: string | null) => {
      for (const node of list) {
        out.push({ node, depth, parent });
        if (node.children?.length && open.has(node.id)) walk(node.children, depth + 1, node.id);
      }
    };
    walk(nodes, 0, null);
    return out;
  }, [nodes, open]);

  const toggle = (id: string, want?: boolean) => {
    const isOpen = open.has(id);
    const next = want ?? !isOpen;
    if (next === isOpen) return;
    setExpanded(next ? [...expanded, id] : expanded.filter((x) => x !== id));
  };
  const focusRow = (id: string) => root.current?.querySelector<HTMLElement>(`[data-tree-id="${CSS.escape(id)}"]`)?.focus();
  const tabStop = selected != null && rows.some((row) => row.node.id === selected) ? selected : rows[0]?.node.id;

  const onKeyDown = (event: KeyboardEvent, row: FlatRow, index: number) => {
    const { node } = row;
    const hasChildren = !!node.children?.length;
    switch (event.key) {
      case 'ArrowDown':
        event.preventDefault();
        if (rows[index + 1]) focusRow(rows[index + 1].node.id);
        break;
      case 'ArrowUp':
        event.preventDefault();
        if (rows[index - 1]) focusRow(rows[index - 1].node.id);
        break;
      case 'ArrowRight':
        event.preventDefault();
        if (hasChildren && !open.has(node.id)) toggle(node.id, true);
        else if (hasChildren && rows[index + 1]) focusRow(rows[index + 1].node.id);
        break;
      case 'ArrowLeft':
        event.preventDefault();
        if (hasChildren && open.has(node.id)) toggle(node.id, false);
        else if (row.parent) focusRow(row.parent);
        break;
      case 'Home':
        event.preventDefault();
        if (rows[0]) focusRow(rows[0].node.id);
        break;
      case 'End':
        event.preventDefault();
        if (rows.length) focusRow(rows[rows.length - 1].node.id);
        break;
      case 'Enter':
      case ' ':
        event.preventDefault();
        if (!node.disabled) onSelect?.(node.id, node);
        break;
    }
  };

  return (
    <div ref={root} role="tree" aria-label={aria['aria-label']} className={cn('flex flex-col', className)}>
      {rows.map((row, index) => {
        const { node, depth } = row;
        const hasChildren = !!node.children?.length;
        const isOpen = open.has(node.id);
        const isSelected = node.id === selected;
        return (
          <div
            key={node.id}
            role="treeitem"
            data-tree-id={node.id}
            aria-level={depth + 1}
            aria-selected={isSelected}
            aria-expanded={hasChildren ? isOpen : undefined}
            aria-disabled={node.disabled || undefined}
            aria-label={node.text ?? (typeof node.label === 'string' ? node.label : undefined)}
            tabIndex={node.id === tabStop ? 0 : -1}
            onClick={() => {
              if (!node.disabled) onSelect?.(node.id, node);
            }}
            onKeyDown={(event) => onKeyDown(event, row, index)}
            onPointerEnter={onHover ? () => onHover(node.id) : undefined}
            onPointerLeave={onHover ? () => onHover(null) : undefined}
            style={{ paddingLeft: 4 + depth * indent }}
            className={cn(
              'group flex h-7 shrink-0 select-none items-center gap-1 rounded-sm pr-1.5 text-sm focus-ring-inset',
              node.disabled && 'opacity-45',
              isSelected ? 'bg-blue-soft text-ink' : 'text-ink hover:bg-hover',
            )}
          >
            <span
              role="presentation"
              onClick={(event) => {
                if (!hasChildren) return;
                event.stopPropagation();
                toggle(node.id);
              }}
              className={cn('flex size-4 shrink-0 items-center justify-center rounded-xs text-faint', hasChildren && 'hover:bg-hover hover:text-ink')}
            >
              {hasChildren && <ChevronRight className={cn('size-3 transition-transform duration-150', isOpen && 'rotate-90')} aria-hidden />}
            </span>
            {node.icon && renderIcon(node.icon, cn('size-3.5 shrink-0', isSelected ? 'text-blue-ink' : 'text-muted'))}
            <span className="min-w-0 truncate">{node.label}</span>
            {node.hint != null && <span className="min-w-0 shrink truncate text-xs text-faint">{node.hint}</span>}
            {node.trailing != null && <span className="ml-auto flex shrink-0 items-center gap-1 pl-1">{node.trailing}</span>}
          </div>
        );
      })}
    </div>
  );
}
