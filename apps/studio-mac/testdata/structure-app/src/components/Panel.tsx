export function Panel({ children }: { children?: React.ReactNode }) {
  return <div id="panel" className="panel-shell mt-4 rounded border p-6">{children}</div>;
}
