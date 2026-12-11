/**
 * A small freeform board for what the generated diagrams do not say: boxes, notes, text and
 * arrows between them. It is a file on the branch (.pyro-studio/whiteboards), so every change
 * goes through the guarded edit like any other.
 */
import { useEffect, useRef, useState } from 'react';
import type { PointerEvent as ReactPointerEvent, RefObject } from 'react';
import { MoveRight, Pencil, Square, StickyNote, Trash2, Type } from 'lucide-react';
import type { Json, Whiteboard as Board } from '@/model/types';
import { useEdit } from '@/shell/api';
import { useHere } from '@/shell/here';
import { useRoute } from '@/shell/router';
import { Button, Divider, Toolbar, cn } from '@/ui';
import { Surface, arrowHead, useSurface } from './Surface';
import type { SurfaceApi } from './Surface';
import { newId, useEditGate } from './shared';

/** A shape of the model, plus where an arrow starts (the model names only where it ends). */
type Shape = Board['shapes'][number] & { from?: string };
type Kind = 'box' | 'note' | 'text';
const SIZE: Record<Kind, { w: number; h: number; text: string }> = { box: { w: 170, h: 76, text: 'Box' }, note: { w: 160, h: 110, text: 'Note' }, text: { w: 200, h: 34, text: 'Text' } };
const LOOK: Record<Kind, string> = {
  box: 'rounded-md border border-line-strong bg-panel text-ink shadow-raise items-center justify-center text-center',
  note: 'rounded-sm border border-warn-line bg-warn-soft text-ink shadow-raise items-start',
  text: 'rounded-sm border border-transparent text-ink items-center',
};
const sizeOf = (s: Shape) => ({ w: s.w ?? SIZE[s.kind as Kind]?.w ?? 160, h: s.h ?? SIZE[s.kind as Kind]?.h ?? 80 });

/** Where the line from the middle of `a` towards `to` leaves the rectangle `a`. */
function edge(a: { x: number; y: number; w: number; h: number }, to: { x: number; y: number }): { x: number; y: number } {
  const cx = a.x + a.w / 2;
  const cy = a.y + a.h / 2;
  const dx = to.x - cx;
  const dy = to.y - cy;
  if (!dx && !dy) return { x: cx, y: cy };
  const t = Math.min(dx ? a.w / 2 / Math.abs(dx) : Infinity, dy ? a.h / 2 / Math.abs(dy) : Infinity);
  return { x: cx + dx * t, y: cy + dy * t };
}

function Grab({ into }: { into: RefObject<SurfaceApi | null> }) {
  into.current = useSurface();
  return null;
}

export function Whiteboard() {
  const { ctx } = useHere();
  const edit = useEdit();
  const gate = useEditGate();
  const params = useRoute().params;
  const boards = ctx.spec.studio.whiteboards ?? {};
  const id = params.board && boards[params.board] ? params.board : (Object.keys(boards)[0] ?? 'board');
  const board: Board = boards[id] ?? { id, name: 'Whiteboard', shapes: [] };
  const shapes = board.shapes as Shape[];
  const [selected, setSelected] = useState<string | null>(null);
  const [editing, setEditing] = useState<string | null>(null);
  const [draft, setDraft] = useState('');
  const [connecting, setConnecting] = useState(false);
  const [drag, setDrag] = useState<{ id: string; x: number; y: number } | null>(null);
  const surface = useRef<SurfaceApi | null>(null);

  const save = (next: Shape[]) => edit({ path: ['studio', 'whiteboards', id], value: { ...board, shapes: next } as unknown as Json }, { label: 'Whiteboard' });
  const boxes = shapes.filter((s) => s.kind !== 'arrow');
  const at = (s: Shape) => ({ ...(drag?.id === s.id ? { x: drag.x, y: drag.y } : { x: s.x, y: s.y }), ...sizeOf(s) });
  const byId = new Map(boxes.map((s) => [s.id, s]));
  const sel = shapes.find((s) => s.id === selected);

  const add = async (kind: Kind) => {
    const c = surface.current?.center() ?? { x: 300, y: 200 };
    const size = SIZE[kind];
    // The middle of the view, or the nearest free place beside what is already there.
    let x = Math.round(c.x - size.w / 2);
    let y = Math.round(c.y - size.h / 2);
    const taken = () => boxes.some((b) => x < b.x + sizeOf(b).w + 16 && x + size.w + 16 > b.x && y < b.y + sizeOf(b).h + 16 && y + size.h + 16 > b.y);
    for (let i = 0; i < 40 && taken(); i++) {
      x += size.w + 28;
      if ((i + 1) % 4 === 0) {
        x = Math.round(c.x - size.w / 2);
        y += size.h + 28;
      }
    }
    const shape: Shape = { id: newId(kind), kind, x, y, w: size.w, h: size.h, text: size.text };
    if (!(await save([...shapes, shape]))) return;
    setSelected(shape.id);
    setConnecting(false);
  };
  const remove = () => {
    if (!selected) return;
    void save(shapes.filter((s) => s.id !== selected && s.from !== selected && s.to !== selected));
    setSelected(null);
    setEditing(null);
  };
  // Typing waits for a branch that can save it: on one you cannot edit, the first try offers the way in.
  const startEdit = (s: Shape) =>
    gate(() => {
      setDraft(s.text ?? '');
      setEditing(s.id);
    }, 'Whiteboard');
  const commitText = () => {
    const s = shapes.find((x) => x.id === editing);
    setEditing(null);
    if (s && draft !== (s.text ?? '')) void save(shapes.map((x) => (x.id === s.id ? { ...x, text: draft } : x)));
  };

  const pick = (s: Shape) => {
    if (connecting && selected && selected !== s.id && byId.has(selected)) {
      if (!shapes.some((a) => a.kind === 'arrow' && a.from === selected && a.to === s.id)) void save([...shapes, { id: newId('arrow'), kind: 'arrow', x: 0, y: 0, from: selected, to: s.id }]);
      setConnecting(false);
      return;
    }
    setSelected(s.id);
  };
  const onDown = (e: ReactPointerEvent, s: Shape) => {
    if (e.button !== 0 || editing === s.id) return;
    const k = surface.current?.k ?? 1;
    const start = { cx: e.clientX, cy: e.clientY, x: s.x, y: s.y };
    let moved: { x: number; y: number } | null = null;
    const move = (ev: PointerEvent) => {
      const dx = (ev.clientX - start.cx) / k;
      const dy = (ev.clientY - start.cy) / k;
      if (!moved && Math.abs(dx) + Math.abs(dy) < 3) return;
      moved = { x: Math.round(start.x + dx), y: Math.round(start.y + dy) };
      setDrag({ id: s.id, ...moved });
    };
    const up = () => {
      window.removeEventListener('pointermove', move);
      window.removeEventListener('pointerup', up);
      if (moved) {
        const to = moved;
        void save(shapes.map((x) => (x.id === s.id ? { ...x, x: to.x, y: to.y } : x))).then(() => setDrag(null));
      } else pick(s);
    };
    window.addEventListener('pointermove', move);
    window.addEventListener('pointerup', up);
  };

  // Delete and Backspace remove the selected shape, unless you are typing.
  const removeRef = useRef(remove);
  removeRef.current = remove;
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      const t = e.target as HTMLElement | null;
      if (t && (t.tagName === 'INPUT' || t.tagName === 'TEXTAREA' || t.isContentEditable)) return;
      if (e.key === 'Delete' || e.key === 'Backspace') removeRef.current();
      if (e.key === 'Escape') setConnecting(false);
    };
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
  }, []);

  const width = Math.max(900, ...boxes.map((s) => s.x + sizeOf(s).w + 40));
  const height = Math.max(520, ...boxes.map((s) => s.y + sizeOf(s).h + 40));
  const arrows = shapes.filter((s) => s.kind === 'arrow' && s.from && s.to && byId.has(s.from) && byId.has(s.to));

  const tools = (
    <Toolbar floating role="toolbar" aria-label="Whiteboard tools">
      <Button size="sm" variant="ghost" icon={Square} onClick={() => void add('box')}>Box</Button>
      <Button size="sm" variant="ghost" icon={StickyNote} onClick={() => void add('note')}>Note</Button>
      <Button size="sm" variant="ghost" icon={Type} onClick={() => void add('text')}>Text</Button>
      <Divider vertical />
      <Button size="sm" variant="ghost" icon={MoveRight} pressed={connecting} disabled={!sel || sel.kind === 'arrow'} onClick={() => setConnecting((c) => !c)}>Connect</Button>
      <Button size="sm" variant="ghost" icon={Pencil} disabled={!sel || sel.kind === 'arrow'} onClick={() => sel && startEdit(sel)}>Edit text</Button>
      <Button size="sm" variant="ghost" icon={Trash2} disabled={!sel} onClick={remove}>Delete</Button>
      {connecting && <span className="px-1 text-xs text-blue-ink">Click the shape the arrow should point to</span>}
    </Toolbar>
  );

  return (
    <Surface width={width} height={height} label="Whiteboard" wheelZoom fitKey={`board:${id}`} className="flex-1" overlay={tools} onBackground={() => { setSelected(null); setConnecting(false); }}>
      <Grab into={surface} />
      {!shapes.length && (
        <div className="absolute left-0 top-0 grid place-items-center text-center text-sm text-muted" style={{ width, height }}>
          <div className="max-w-sm">
            <div className="mb-1 text-base font-medium text-ink">An empty whiteboard</div>
            For what the generated diagrams do not say: a sketch of an idea, a note for the team. Add a box, a note or text, and connect them with arrows. It is saved on this branch.
          </div>
        </div>
      )}
      <svg width={width} height={height} className="absolute left-0 top-0 overflow-visible" aria-hidden>
        {arrows.map((a) => {
          const from = at(byId.get(a.from!)!);
          const to = at(byId.get(a.to!)!);
          const p1 = edge(from, { x: to.x + to.w / 2, y: to.y + to.h / 2 });
          const p2 = edge(to, { x: from.x + from.w / 2, y: from.y + from.h / 2 });
          const angle = Math.atan2(p2.y - p1.y, p2.x - p1.x);
          const stroke = selected === a.id ? 'var(--color-blue)' : 'var(--color-muted)';
          return (
            <g key={a.id} data-nopan="" className="cursor-pointer" onClick={() => setSelected(a.id)}>
              <line x1={p1.x} y1={p1.y} x2={p2.x} y2={p2.y} stroke="transparent" strokeWidth={14} />
              <line x1={p1.x} y1={p1.y} x2={p2.x - Math.cos(angle) * 6} y2={p2.y - Math.sin(angle) * 6} stroke={stroke} strokeWidth={selected === a.id ? 2.5 : 1.75} />
              <path d={arrowHead(p2.x, p2.y, angle, 10)} fill={stroke} />
            </g>
          );
        })}
      </svg>
      {boxes.map((s) => {
        const r = at(s);
        const kind = s.kind as Kind;
        return (
          <div
            key={s.id}
            data-nopan=""
            role="button"
            tabIndex={0}
            aria-label={`${kind === 'box' ? 'Box' : kind === 'note' ? 'Note' : 'Text'}: ${s.text ?? ''}`}
            aria-pressed={selected === s.id}
            onPointerDown={(e) => onDown(e, s)}
            onDoubleClick={() => startEdit(s)}
            className={cn('absolute flex cursor-move select-none overflow-hidden whitespace-pre-wrap p-2 text-sm leading-snug', LOOK[kind], selected === s.id && 'ring-2 ring-blue', connecting && selected !== s.id && 'cursor-crosshair hover:ring-2 hover:ring-blue-line')}
            style={{ left: r.x, top: r.y, width: r.w, height: r.h }}
          >
            {editing === s.id ? (
              <textarea
                autoFocus
                value={draft}
                onChange={(e) => setDraft(e.target.value)}
                onBlur={commitText}
                onPointerDown={(e) => e.stopPropagation()}
                onKeyDown={(e) => {
                  if (e.key === 'Escape' || (e.key === 'Enter' && !e.shiftKey)) (e.target as HTMLTextAreaElement).blur();
                }}
                aria-label="Text of the shape"
                className={cn('h-full w-full resize-none bg-transparent text-sm leading-snug text-ink outline-none', kind === 'box' && 'text-center')}
              />
            ) : (s.text || <span className="text-faint">Empty</span>)}
          </div>
        );
      })}
    </Surface>
  );
}
