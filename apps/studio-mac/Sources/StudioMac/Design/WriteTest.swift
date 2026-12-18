import AppKit
import Foundation

/// `--writetest <app-dir>`: starts the app's Vite dev server, opens it, edits padding and
/// background of an element, the text of a heading, a colour token and an element in a loop,
/// applies to code, waits for HMR and prints the diffs, the refusals and whether the page's
/// values match once the overrides are dropped.
enum WriteTestServer {
    static var process: Process?

    /// Starts `bun run dev` in `dir` on a free port and waits until it answers.
    static func start(dir: String) -> String {
        let port = freePort()
        let p = Process()
        p.executableURL = URL(fileURLWithPath: "/usr/bin/env")
        p.arguments = ["bun", "run", "dev", "--port", "\(port)", "--strictPort", "--host", "127.0.0.1"]
        p.currentDirectoryURL = URL(fileURLWithPath: dir)
        p.standardOutput = FileHandle.nullDevice
        p.standardError = FileHandle.nullDevice
        do { try p.run() } catch { print("writetest: the dev server did not start in \(dir): \(error)"); return "" }
        process = p
        atexit { if let p = WriteTestServer.process, p.isRunning { p.terminate() } }
        let url = "http://127.0.0.1:\(port)/"
        for _ in 0..<150 {
            let sem = DispatchSemaphore(value: 0)
            var ok = false
            URLSession.shared.dataTask(with: URL(string: url)!) { _, r, _ in ok = (r as? HTTPURLResponse)?.statusCode == 200; sem.signal() }.resume()
            sem.wait()
            if ok { break }
            Thread.sleep(forTimeInterval: 0.2)
        }
        return url
    }

    private static func freePort() -> Int {
        let fd = socket(AF_INET, SOCK_STREAM, 0)
        defer { close(fd) }
        var addr = sockaddr_in()
        addr.sin_family = sa_family_t(AF_INET)
        addr.sin_addr.s_addr = inet_addr("127.0.0.1")
        addr.sin_port = 0
        _ = withUnsafePointer(to: &addr) { $0.withMemoryRebound(to: sockaddr.self, capacity: 1) { bind(fd, $0, socklen_t(MemoryLayout<sockaddr_in>.size)) } }
        var len = socklen_t(MemoryLayout<sockaddr_in>.size)
        _ = withUnsafeMutablePointer(to: &addr) { $0.withMemoryRebound(to: sockaddr.self, capacity: 1) { getsockname(fd, $0, &len) } }
        return Int(UInt16(bigEndian: addr.sin_port))
    }
}

extension StudioModel {
    private func say(_ s: String) { print("writetest: \(s)") }
    private func fail(_ s: String) -> Never { print("writetest: FAIL \(s)"); exit(1) }

    func runWriteTest() {
        guard let studio, let desktop = slots.last, let root = writetest else { return }
        setvbuf(stdout, nil, _IOLBF, 0)
        DispatchQueue.main.asyncAfter(deadline: .now() + 4.0) { [self] in
            commands.async { [self] in
                let layers = (try? studio.layers(frame: desktop.id)) ?? []
                func path(_ id: String) -> [UInt32] {
                    guard let l = layers.first(where: { $0.id == id }) else { fail("no #\(id) in the page") }
                    return l.path
                }
                guard let li = layers.first(where: { $0.tag == "li" }) else { fail("no <li> in the page") }
                guard let chip = layers.first(where: { $0.tag == "span" && $0.text.contains("Chip") }) else { fail("no <span> of the shared component in the page") }
                let frame = desktop.id
                for (n, p) in [("title", path("title")), ("lead", path("lead")), ("card", path("card")), ("li", li.path)] {
                    guard let i = try? studio.inspect(frame: frame, path: p) else { fail("inspect \(n)") }
                    say("#\(n): <\(i.tag)> source \(i.source.map { shortPath($0.file) } ?? "none"):\(i.source.map { String($0.line) } ?? "?") inferred=\(i.sourceInferred)")
                }
                func edit(_ what: String, _ f: () throws -> EditResult) { do { _ = try f() } catch { fail("\(what): \(error)") } }
                edit("padding") { try studio.editStyle(frame: frame, paths: [path("card")], property: "padding", value: "24px", coalesce: false) }
                edit("background") { try studio.editStyle(frame: frame, paths: [path("card")], property: "background-color", value: "rgb(42, 59, 76)", coalesce: false) }
                edit("text") { try studio.editText(frame: frame, path: path("title"), text: "Welcome back", coalesce: false) }
                edit("token") { try studio.editToken(name: "--color-brand", value: "#aa3366", scopeOf: .both, coalesce: false) }
                edit("shared component") { try studio.editStyle(frame: frame, paths: [chip.path], property: "padding-right", value: "12px", coalesce: false) }
                edit("loop") { try studio.editStyle(frame: frame, paths: [li.path], property: "padding-left", value: "16px", coalesce: false) }
                let pend = studio.editPending()
                say("\(pend.count) pending: " + pend.map { "\($0.kind) \($0.property) -> \($0.new)" }.joined(separator: "; "))

                let plan = studio.writebackPlan(root: root, choices: [], tokenFiles: [])
                say("plan: \(plan.edits.count) files, \(plan.refusals.count) refusal(s)")
                for r in plan.refusals { say("  refused #\(r.change) [\(r.kind)]: \(r.reason)") }

                // The changes list with the scope choice for the edit in a loop (what a person sees before Apply to code).
                DispatchQueue.main.sync { [self] in
                    pending = pend
                    writePlan = plan
                    editInfo = studio.editState()
                    renderOffscreen(ChangesList(model: self).padding(10), size: CGSize(width: 420, height: 900), to: shotPath("writetest-changes-scope-choice.png"))
                }
                let r = studio.writebackApply(root: root, choices: [], tokenFiles: [], timeoutMs: 20000)
                say("applied: \(summary(r))")
                say("formatter: \(r.formatter ?? "none in this project")\(r.formatError.map { " (error: \($0))" } ?? "")")
                for e in r.plan.edits {
                    say("diff of \(shortPath(e.file)) for changes \(e.changes):")
                    print(e.diff)
                }
                for n in r.plan.notes { say("  wrote #\(n.change): \(n.text)") }
                say("HMR reached the page: \(r.hmr)")
                var allOk = r.hmr && !r.verified.isEmpty
                for v in r.verified {
                    say("  #\(v.change) \(v.ok ? "MATCH" : "DIFFERS"): override gave \(v.expected ?? "nil"), page now shows \(v.actual ?? "nil") without it")
                    allOk = allOk && v.ok
                }
                let left = studio.editPending()
                say("still pending (not saved): " + left.map { "\($0.kind) \($0.property)" }.joined(separator: ", "))
                if let e = r.error { say("error: \(e)") }
                say(allOk && left.count == r.plan.refusals.count ? "OK: all written values match after the overrides were dropped" : "CHECK: see above")
                exit(allOk ? 0 : 2)
            }
        }
    }
}
