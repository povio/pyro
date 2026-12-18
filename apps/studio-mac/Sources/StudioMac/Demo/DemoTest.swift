import AppKit
import SwiftUI

/// `--demotest <app-dir>`: a four-step demo over two States, edited through the model the UI uses, played live,
/// checked, exported, rendered with the silent narration only, and recorded.
final class DemoTestRun: StatesTestRun {
    var d: DemoModel!
    override init(model: StudioModel, dir: String) { super.init(model: model, dir: dir); prefix = "demotest" }

    func sync<T: Sendable>(_ f: @escaping @MainActor () async -> T) -> T {
        let sem = DispatchSemaphore(value: 0)
        nonisolated(unsafe) var out: T?
        Task { @MainActor in out = await f(); sem.signal() }
        sem.wait()
        return out!
    }

    func rect(_ frame: UInt32, _ css: String) -> CGRect {
        let raw = eval(frame, "(() => { const r = document.querySelector('\(css)').getBoundingClientRect(); return JSON.stringify([r.x, r.y, r.width, r.height]) })()")
        let inner = (try? JSONSerialization.jsonObject(with: Data(raw.utf8), options: .fragmentsAllowed)) as? String ?? "[0,0,0,0]"
        let a = (try? JSONSerialization.jsonObject(with: Data(inner.utf8)) as? [Double]) ?? [0, 0, 0, 0]
        return CGRect(x: a[0], y: a[1], width: a[2], height: a[3])
    }

    func pickCSS(_ css: String) {
        let f = ui { d.stageFrame } ?? 0
        let r = rect(f, css)
        ui { d.picking = true; d.pick(at: CGPoint(x: r.midX, y: r.midY)) }
        _ = waitUI(15) { !d.focusList().isEmpty }
    }

    override func run() {
        setvbuf(stdout, nil, _IOLBF, 0)
        guard waitUI(20, { c.core != nil }) else { step("States object for the worktree", false, "none"); exit(1) }
        let shots = ProcessInfo.processInfo.environment["E2E_SHOTS"] ?? (ProcessInfo.processInfo.environment["STUDIO_SHOTS"].map { $0 + "/demotest" } ?? "/tmp/demotest-shots")
        try? FileManager.default.createDirectory(atPath: shots, withIntermediateDirectories: true)
        _ = shell(dir, ["init", "-q", "-b", "main"])
        try? "<button id=add>Add</button>\n".write(toFile: dir + "/app.html", atomically: true, encoding: .utf8)
        _ = shell(dir, ["add", "app.html"]); _ = shell(dir, ["commit", "-q", "-m", "The app"])

        // Two States: Home, and Home with the dialog open and a name typed.
        let home = make("Home", base: nil) { d in d.set(["route"], "/") }
        let dialog = make("Add dialog", base: home) { d in
            d.set(["ui", "dialogs"], [["selector": "#dlg", "modal": true, "open": true]])
            d.set(["ui", "forms", "#name"], "Bamboo")
        }
        _ = waitUI(10) { c.stored(home)["route"] != nil && c.stored(dialog)["ui"] != nil }
        step("two States: Home and Add dialog", true, "\(home), \(dialog)")
        ui { d = DemoModel(worktree: dir, dataDir: dir + "-data"); d.attach(studio: model) }

        // 1. The demo, built through the model.
        ui { d.create(title: "Add a panda", folder: "Onboarding") }
        step("demo created in a folder", ui { d.selected } == "add-a-panda" && ui { d.rows.first?.folder } == "Onboarding", ui { d.selected } ?? "")
        ui {
            d.edit { doc in
                doc["languages"] = [["code": "en"], ["code": "sl"]]
                doc["viewport"] = ["width": 480, "height": 360]
                doc["title"] = ["en": "Add a panda", "sl": "Dodaj pando"]
            }
            for (id, st, label) in [("s1", home, "The Add button"), ("s2", home, "Open the dialog"), ("s3", dialog, "Name the panda"), ("s4", home, "Back to the list")] {
                d.edit { doc in var s = doc["steps"] as? [JSON] ?? []; s.append(["id": id, "state": st, "label": label]); doc["steps"] = s }
            }
            d.stepIndex = 0
        }
        step("four steps over two States", ui { d.steps.count } == 4 && Set(ui { d.steps.compactMap { $0["state"] as? String } }) == [home, dialog])

        // 2. Focus tags: the stage shows the step's State in a frame; picking an element tags it.
        ui { d.ensureStage() }
        let staged = waitUI(60) { d.stageFrame.map { c.core != nil && model.lastSurface[$0] != nil } ?? false }
        step("the stage shows the step's State in a frame", staged)
        Thread.sleep(forTimeInterval: 1.0)
        pickCSS("#add")
        let tag = ui { d.focusList().first }
        step("picking #add on the stage tags it (key, role, name)", tag?["key"] as? String == "#add" && tag?["role"] as? String == "button" && tag?["name"] as? String == "Add", "\(tag ?? [:])")
        Thread.sleep(forTimeInterval: 1.2)
        step("the focus chip says same", ui { d.chips[0]?.first?.outcome } == "same", ui { d.chips[0]?.first?.outcome } ?? "none")
        ui { d.stepIndex = 2; d.ensureStage() }
        _ = waitUI(60) { d.stageFrame.map { model.lastSurface[$0] != nil } ?? false }
        Thread.sleep(forTimeInterval: 3.0)
        print("demotest: stage css \(ui { d.cssSize }) frame \(ui { d.stageFrame ?? 0 })")
        pickCSS("#name")
        step("step 3 (a screen jump to another State) tagged #name", ui { d.focusList().first?["key"] as? String } == "#name")
        // Action on step 2, narration in two languages, notes, overlay.
        ui {
            d.editStep(1) { $0["action"] = [["do": "click", "target": ["role": "button", "name": "Add"]], ["do": "wait", "ms": 150]] }
            let n: [(String, String, String)] = [("This is where you add a panda.", "Tukaj dodate pando.", "Internal: ask about the shortcut."), ("Press Add and the dialog opens.", "Pritisnite Dodaj in pogovorno okno se odpre.", ""), ("Type a name for the new panda.", "Vpišite ime nove pande.", ""), ("The list is back.", "Seznam je spet tu.", "")]
            for (i, t) in n.enumerated() {
                d.editStep(i) { $0["narration"] = ["en": t.0, "sl": t.1]; if !t.2.isEmpty { $0["notes"] = t.2 } }
            }
            d.editStep(0) { $0["overlay"] = "spotlight" }
        }
        let text = (try? String(contentsOfFile: dir + "/.pyro-studio/demos/Onboarding/add-a-panda.json", encoding: .utf8)) ?? ""
        step("the demo file has focus, action, two languages and notes", text.contains("\"focus\"") && text.contains("\"action\"") && text.contains("\"sl\"") && text.contains("ask about the shortcut"), "\(text.count) bytes")
        step("narration length estimate", ui { d.seconds(d.narrationText("en")) } > 0.5, ui { String(format: "%.1f s", d.seconds("one two three four five six seven eight")) })
        step("library row: 4 steps, 2 languages, lengths", ui { d.rows.first.map { $0.steps == 4 && $0.languages.count == 2 && $0.lengths.count == 2 } } == true, ui { d.rows.first?.lengths.joined(separator: " ") } ?? "")
        ui { d.stepIndex = 0; d.ensureStage() }
        _ = waitUI(60) { d.stageFrame.map { model.lastSurface[$0] != nil } ?? false }
        Thread.sleep(forTimeInterval: 1.5)
        ui { d.refreshChips() }
        Thread.sleep(forTimeInterval: 1.5)
        ui { renderOffscreen(DemoMode(m: self.d), size: CGSize(width: 1500, height: 860), to: shots + "/demo-editor.png") }
        print("screenshot: \(shots)/demo-editor.png")
        ui { d.closeStage() }

        // 3. Live playback on the canvas's States object.
        ui { d.play() }
        let started = waitUI(60) { d.current != nil }
        step("live playback: step 1 entered with focus boxes", started && ui { d.current?.boxes.count } == 4, ui { "\(d.current?.boxes ?? []) overlay \(d.current?.overlay ?? "")" })
        step("overlay model: the step's spotlight with the focus box", ui { d.overlay.kind == "spotlight" && d.overlay.boxes.count == 1 })
        let f1 = ui { d.current?.frame } ?? 0
        _ = waitUI(30) { model.lastSurface[f1] != nil }
        Thread.sleep(forTimeInterval: 1.5)
        ui { renderOffscreen(DemoMode(m: self.d), size: CGSize(width: 1500, height: 860), to: shots + "/demo-playback.png") }
        print("screenshot: \(shots)/demo-playback.png")
        ui { d.next() }; _ = waitUI(60) { d.events.filter { $0.kind == "step-entered" }.count >= 2 }
        ui { d.next() }; _ = waitUI(60) { d.events.filter { $0.kind == "step-entered" }.count >= 3 }
        ui { d.next() }; _ = waitUI(60) { d.events.filter { $0.kind == "step-entered" }.count >= 4 }
        let entered = ui { d.events.filter { $0.kind == "step-entered" } }
        step("events in order: four steps with their labels", entered.map(\.index) == [0, 1, 2, 3] && entered.map(\.label) == ["The Add button", "Open the dialog", "Name the panda", "Back to the list"], entered.map(\.label).joined(separator: " | "))
        step("an action ran on step 2", ui { d.events.contains { $0.kind == "action-run" } })
        step("step 3 carries its focus box, step 2 none, narration and notes arrive", entered[2].boxes.count == 4 && entered[1].boxes.isEmpty && entered[0].narration == "This is where you add a panda." && entered[0].notes.contains("shortcut"))
        step("default overlay is none unless the step asks", entered[1].overlay == "none" && entered[2].overlay == "none" && entered[0].overlay == "spotlight")
        ui { d.closePlay() }

        // 4. Check, export, render (silent only), record.
        let ex: Void = sync { await self.d.runExport() }; _ = ex
        let script = ui { d.exported?.script } ?? ""
        step("export writes script.json", FileManager.default.fileExists(atPath: script) && script.hasSuffix("script.json"), script)
        sync { await self.d.runCheck() }
        step("check right after: up to date", ui { d.check.map { !$0.stale } } == true && ui { d.rows.first?.status } == "up-to-date", ui { "\(d.check?.reasons ?? []) \(d.rows.first?.status ?? "")" })
        if ui({ d.skillFound }) {
            ui { d.narration = "silent" }
            sync { await self.d.runRender() }
            let outs = ui { d.rendered?.outputs } ?? []
            step("render with silent narration: MP4s listed", !outs.isEmpty && outs.allSatisfy { FileManager.default.fileExists(atPath: $0) && $0.hasSuffix(".mp4") }, outs.joined(separator: ", ") + " " + (ui { d.notice } ?? ""))
        } else { print("demotest: SKIP render (the feature-video skill was not found at \(DemoModel.skillDir))") }
        sync { await self.d.runRecord() }
        let rec = ui { d.recorded }
        step("record a motion clip", rec.map { $0.frames > 0 && FileManager.default.fileExists(atPath: $0.file) } == true, rec.map { "\($0.frames) frames \($0.width)x\($0.height) \($0.encoder)" } ?? "none")
        // Rename the focused button: the demo goes stale.
        E2eTestServer.labelOverride = "Add panda"
        try? "<button id=add>Add panda</button>\n".write(toFile: dir + "/app.html", atomically: true, encoding: .utf8)
        _ = shell(dir, ["commit", "-q", "-am", "Say Add panda on the button"])
        ui { d.core.appChanged() }
        sync { await self.d.runCheck() }
        step("after the rename: check says stale and the reason is the rename", ui { d.check?.stale } == true && (ui { d.check?.reasons } ?? []).contains { $0.contains("renamed") } && ui { d.rows.first?.status } == "stale", (ui { d.check?.reasons } ?? []).joined(separator: "; "))
        ui { d.stepIndex = 1; d.ensureStage() }
        _ = waitUI(60) { d.stageFrame.map { model.lastSurface[$0] != nil } ?? false }
        Thread.sleep(forTimeInterval: 1.5)
        ui { renderOffscreen(DemoMode(m: self.d), size: CGSize(width: 1500, height: 860), to: shots + "/demo-stale.png") }
        print("screenshot: \(shots)/demo-stale.png")
        ui { d.closeStage() }
        let st = status()
        step("the demo file is an unsaved change of the workspace", st.contains(".pyro-studio/demos/Onboarding/add-a-panda.json"), st.split(separator: "\n").prefix(4).joined(separator: ", "))
        step("Cmd K context names the demo and step", ui { d.stepIndex = 1; return d.contextLine.contains("add-a-panda") && d.contextLine.contains("Open the dialog") }, ui { d.contextLine })

        print(failures == 0 ? "demotest: ALL PASS" : "demotest: \(failures) FAILED")
        fflush(stdout)
        let ok = failures == 0; DispatchQueue.main.async { self.model.states.shutdown(); exit(ok ? 0 : 1) }
    }

    func status() -> String { shell(dir, ["status", "--porcelain", "--untracked-files=all"]) }
}
