/**
 * Editing one step: its plain words, and what it does through a small form per kind.
 * The Playwright line is written from the form, never typed.
 */
import { useRef, useState } from 'react';
import type { AppSpec, AriaRole, StepAction, TestStep } from '@/model/types';
import { statesFor } from '@/sim/app';
import { codeFor } from '@/sim/world/base';
import { Button, Field, Input, Select } from '@/ui';
import { CLICK_ROLES, KINDS, SEE_ROLES, convert, makeStep, roleWord, validAction, wordsFor } from './data';

const LABEL = 92;
const cap = (s: string) => s.charAt(0).toUpperCase() + s.slice(1);

export function StepForm({ spec, step, onApply, onCancel, applyLabel = 'Apply' }: { spec: AppSpec; step?: TestStep; onApply: (step: TestStep) => void; onCancel: () => void; applyLabel?: string }) {
  const [action, setAction] = useState<StepAction>(step?.do ?? { kind: 'expectText', text: '' });
  const [text, setText] = useState(step?.text ?? '');
  // The words follow the form until the person writes their own.
  const auto = useRef(!step || step.text === wordsFor(spec, step.do));
  const set = (next: StepAction) => {
    setAction(next);
    if (auto.current) setText(wordsFor(spec, next));
  };
  const a = action;
  const routes = Object.entries(spec.routes).map(([path, r]) => ({ value: path, label: r.title, hint: path }));
  const roles = (list: AriaRole[]) => list.map((r) => ({ value: r, label: cap(roleWord(r)) }));
  const ok = validAction(a) && !!text.trim();
  const apply = () => ok && onApply(step ? makeStep(text.trim(), a, step.id) : makeStep(text.trim(), a));
  const within = 'within' in a || a.kind === 'click' || a.kind === 'expectText' || a.kind === 'expectNoText' || a.kind === 'expectVisible';

  return (
    <div className="flex flex-col gap-2 rounded-md border border-line bg-panel-2 p-3">
      <Field label="Plain words" layout="row" labelWidth={LABEL}>
        <Input size="sm" value={text} placeholder="What a person would say this step does" onValueChange={(v) => { auto.current = false; setText(v); }} />
      </Field>
      <Field label="It does" layout="row" labelWidth={LABEL}>
        <Select size="sm" value={a.kind} onChange={(kind) => set(convert(spec, a, kind))} options={KINDS} />
      </Field>
      {(a.kind === 'goto' || a.kind === 'expectUrl') && (
        <Field label="Screen" layout="row" labelWidth={LABEL}>
          <Select size="sm" value={a.route} onChange={(route) => set(a.kind === 'goto' ? { kind: 'goto', route } : { kind: 'expectUrl', route })} options={routes} />
        </Field>
      )}
      {a.kind === 'goto' && (
        <Field label="In the state" layout="row" labelWidth={LABEL}>
          <Select
            size="sm"
            value={a.state ?? 'default'}
            onChange={(state) => set(state === 'default' ? { kind: 'goto', route: a.route } : { kind: 'goto', route: a.route, state })}
            options={statesFor(spec, a.route).map((id) => ({ value: id, label: spec.studio.states[id]?.name ?? id }))}
          />
        </Field>
      )}
      {(a.kind === 'click' || a.kind === 'expectVisible') && (
        <>
          <Field label="A" layout="row" labelWidth={LABEL}>
            <Select size="sm" value={a.role} onChange={(role) => set({ ...a, role })} options={roles(a.kind === 'click' ? CLICK_ROLES : SEE_ROLES)} />
          </Field>
          <Field label={a.role === 'alert' ? 'Saying' : 'Named'} layout="row" labelWidth={LABEL}>
            <Input size="sm" value={a.name} placeholder="Upgrade to Pro" onValueChange={(name) => set({ ...a, name })} />
          </Field>
        </>
      )}
      {a.kind === 'fill' && (
        <>
          <Field label="Field" layout="row" labelWidth={LABEL}>
            <Input size="sm" value={a.label} placeholder="Card number" onValueChange={(label) => set({ ...a, label })} />
          </Field>
          <Field label="With" layout="row" labelWidth={LABEL}>
            <Input size="sm" value={a.value} placeholder="What to type" onValueChange={(value) => set({ ...a, value })} />
          </Field>
        </>
      )}
      {(a.kind === 'expectText' || a.kind === 'expectNoText') && (
        <Field label="Text" layout="row" labelWidth={LABEL}>
          <Input size="sm" value={a.text} placeholder="Welcome back" onValueChange={(t) => set({ ...a, text: t })} />
        </Field>
      )}
      {within && (a.kind === 'click' || a.kind === 'expectText' || a.kind === 'expectNoText' || a.kind === 'expectVisible') && (
        <Field label="Inside" layout="row" labelWidth={LABEL}>
          <Input
            size="sm"
            value={a.within ?? ''}
            placeholder="Anywhere on the screen, or a card or section by name"
            onValueChange={(w) => {
              const { within: _old, ...rest } = a;
              set((w ? { ...rest, within: w } : rest) as StepAction);
            }}
          />
        </Field>
      )}
      <Field label="Code" layout="row" labelWidth={LABEL}>
        <code className="block overflow-x-auto whitespace-nowrap rounded-sm border border-line bg-panel px-2 py-1 font-mono text-xs text-muted scroll-thin">{codeFor(a)}</code>
      </Field>
      <div className="flex justify-end gap-2 pt-1">
        <Button size="sm" variant="ghost" onClick={onCancel}>Cancel</Button>
        <Button size="sm" variant="primary" disabled={!ok} onClick={apply}>{applyLabel}</Button>
      </div>
    </div>
  );
}
