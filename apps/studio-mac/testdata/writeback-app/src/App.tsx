function Chip() {
  return <span className="mx-1 rounded bg-ink px-2">Chip</span>;
}

export default function App() {
  return (
    <main className="min-h-screen bg-brand p-4 text-white">
      <h1 id="title" className="text-2xl font-bold">
        Welcome
      </h1>
      <p id="lead" className="mt-2">
        Edit me in Studio.
      </p>
      <section id="card" className="mt-4 rounded-lg bg-ink p-4">
        <span id="note">A note</span>
      </section>
      <p id="chips" className="mt-2">
        <Chip />
        <Chip />
      </p>
      <ul className="mt-4">
        {["one", "two"].map((x) => (
          <li key={x} className="px-2">
            Item
          </li>
        ))}
      </ul>
    </main>
  );
}
