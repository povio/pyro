import { Panel } from "./components/Panel";

export default function App() {
  const names = ["one", "two"];
  return (
    <main className="min-h-screen bg-brand p-4 text-white">
      <h1 id="title" className="text-2xl font-bold">
        Welcome
      </h1>
      <div id="row" className="mt-4 flex gap-2">
        <button id="b1" className="rounded bg-ink px-3 py-1">
          One
        </button>
        <button id="b2" className="rounded bg-ink px-3 py-1">
          Two
        </button>
        <button id="b3" className="rounded bg-ink px-3 py-1">
          Three
        </button>
      </div>
      <div id="cards" className="mt-4 grid grid-cols-2 gap-2">
        <section id="card-a" className="rounded-lg bg-ink p-4">
          Card A
        </section>
        <section id="card-b" className="rounded-lg bg-ink p-4">
          Card B
        </section>
        <section id="card-c" className="rounded-lg bg-ink p-4">
          Card C
        </section>
        <section id="card-d" className="rounded-lg bg-ink p-4">
          Card D
        </section>
      </div>
      <p id="lead" className="mt-4">
        Edit me in Studio.
      </p>
      <div id="tools" className="mt-4">
        <span id="t1">First</span>
        <span id="t2">Second</span>
      </div>
      <ul id="list" className="mt-4">
        {names.map((x) => (
          <li key={x} className="px-2">
            {x}
          </li>
        ))}
      </ul>
      <Panel>
        <span id="pc">In the panel</span>
      </Panel>
    </main>
  );
}
