import AppKit
import SwiftUI

/// Test mode: library on the left, a plan (words and code) or a run's scrubber in the middle.
struct TestMode: View {
    @ObservedObject var m: E2eModel
    @State private var newPlan = false
    @State private var draftSheet = false
    var body: some View {
        HStack(spacing: 0) {
            PlanLibrary(m: m, newPlan: $newPlan, draftSheet: $draftSheet).frame(width: 270)
            Divider().overlay(T.line)
            VStack(spacing: 0) {
                RunBar(m: m)
                Divider().overlay(T.line)
                if m.scrub != nil { ScrubView(m: m) }
                else if m.plan != nil { PlanView(m: m) }
                else { EmptyTest(m: m) }
                if m.running || !m.jobs.isEmpty { Divider().overlay(T.line); JobsStrip(m: m) }
            }
        }
        .background(T.canvas)
        .sheet(isPresented: $newPlan) { NewPlanSheet(m: m) }
        .sheet(isPresented: $draftSheet) { DraftSheet(m: m) }
    }
}

struct EmptyTest: View {
    @ObservedObject var m: E2eModel
    var body: some View {
        VStack(spacing: 6) {
            Text("Tests in plain words").font(.system(size: 16, weight: .semibold))
            Text("Pick a plan on the left, or write one: each line is a step, like \u{201C}Click Add\u{201D} or \u{201C}See Red panda\u{201D}.").font(T.sm).foregroundStyle(T.muted)
            if !m.runs.isEmpty { Text("\(m.runs.count) earlier runs are kept; pick a plan to see them.").font(T.xs).foregroundStyle(T.faint) }
        }.frame(maxWidth: .infinity, maxHeight: .infinity)
    }
}

struct PlanLibrary: View {
    @ObservedObject var m: E2eModel
    @Binding var newPlan: Bool
    @Binding var draftSheet: Bool
    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            HStack(spacing: 6) {
                Button("New plan") { newPlan = true }.buttonStyle(.shellPrimary)
                Button("Draft with AI\u{2026}") { draftSheet = true }.buttonStyle(.shell)
            }.padding(10)
            ShellTextField(placeholder: "Search plans and tags", text: $m.query).padding(.horizontal, 10).padding(.bottom, 8)
                .onChange(of: m.query) { _, _ in m.reload() }
            Divider().overlay(T.line)
            ScrollView {
                VStack(alignment: .leading, spacing: 0) {
                    ForEach(groups, id: \.folder) { g in
                        Text(g.folder.isEmpty ? "No folder" : g.folder).font(T.xxs).foregroundStyle(T.faint).textCase(.uppercase).padding(.horizontal, 12).padding(.top, 10).padding(.bottom, 4)
                        ForEach(g.items, id: \.id) { e in PlanRow(m: m, e: e) }
                    }
                    if m.entries.isEmpty { Text("No plans yet.").font(T.xs).foregroundStyle(T.faint).padding(12) }
                }
            }
            Divider().overlay(T.line)
            HStack {
                Button("Run all") { Task { _ = await m.run(.all) } }.buttonStyle(.shellSmall).disabled(m.running || m.entries.isEmpty)
                if let f = m.selected.flatMap({ id in m.entries.first { $0.id == id }?.folder }), !f.isEmpty {
                    Button("Run folder") { Task { _ = await m.run(.folder(path: f)) } }.buttonStyle(.shellSmall).disabled(m.running)
                }
            }.padding(10)
        }.background(T.panel)
    }
    var groups: [(folder: String, items: [PlanEntry])] {
        Dictionary(grouping: m.entries, by: \.folder).map { ($0.key, $0.value.sorted { $0.title < $1.title }) }.sorted { $0.0 < $1.0 }
    }
}

struct PlanRow: View {
    @ObservedObject var m: E2eModel
    let e: PlanEntry
    var body: some View {
        let s = m.statusWords(e.id)
        Button { m.open(e.id) } label: {
            VStack(alignment: .leading, spacing: 2) {
                HStack(spacing: 6) {
                    Circle().fill(s.tone).frame(width: 7, height: 7)
                    Text(e.title).font(T.sm).lineLimit(1)
                    Spacer()
                    if e.drift { Pill(text: "edited", tone: .warn) }
                }
                HStack(spacing: 6) {
                    Text(s.text).font(T.xxs).foregroundStyle(s.tone)
                    Text("\(e.steps) steps").font(T.xxs).foregroundStyle(T.faint)
                    ForEach(e.tags.prefix(3), id: \.self) { Text("#\($0)").font(T.xxs).foregroundStyle(T.muted) }
                }.padding(.leading, 13)
                if let err = e.error { Text(err).font(T.xxs).foregroundStyle(T.badInk).padding(.leading, 13) }
            }
            .padding(.horizontal, 12).padding(.vertical, 6).frame(maxWidth: .infinity, alignment: .leading)
            .background(m.selected == e.id ? T.accentSoft : Color.clear)
            .contentShape(Rectangle())
        }.buttonStyle(.plain)
    }
}

// MARK: Run bar

struct RunBar: View {
    @ObservedObject var m: E2eModel
    @State private var target = "dev"
    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            HStack(spacing: 8) {
                if let p = m.plan {
                    Text(p.title).font(.system(size: 14, weight: .semibold)).lineLimit(1)
                    Text(startWords(p.start)).font(T.xs).foregroundStyle(T.muted)
                    if p.flaky != nil { Pill(text: "flaky", tone: .warn) }
                } else { Text("Test").font(.system(size: 14, weight: .semibold)) }
                Spacer()
                ForEach(E2eModel.sizeChoices, id: \.spec) { c in
                    Toggle(c.name, isOn: Binding(get: { m.sizes.contains(c.spec) }, set: { if $0 { m.sizes.insert(c.spec) } else if m.sizes.count > 1 { m.sizes.remove(c.spec) } })).toggleStyle(.button).controlSize(.small)
                }
                Picker("", selection: $target) { Text("Dev server").tag("dev"); Text(m.previewURL == nil ? "Preview (none yet)" : "Preview").tag("preview") }.labelsHidden().frame(width: 120).controlSize(.small)
                if m.running { Button("Stop") { m.stop() }.buttonStyle(.shellDanger) }
                else if let id = m.selected {
                    Button("Run this plan") { Task { _ = await m.run(.plan(id: id), target: target == "preview" ? m.previewURL.map { RunTarget(kind: .preview, url: $0) } : nil) } }.buttonStyle(.shellPrimary)
                }
            }
            if let s = m.stamp { StampLine(stamp: s) }
        }.padding(.horizontal, 14).padding(.vertical, 8).background(T.panel)
    }
}

func startWords(_ s: Start) -> String {
    switch s {
    case .none: "starts on the start page"
    case .state(let id): "starts from State \(id)"
    case .route(let r, let p): "starts at \(r)" + (p.map { " as \($0)" } ?? "")
    }
}

/// Every run shows what it ran against.
struct StampLine: View {
    let stamp: RunStamp
    var body: some View {
        HStack(spacing: 6) {
            Pill(text: stamp.branch, mono: true, icon: "arrow.triangle.branch")
            Pill(text: String(stamp.commit.prefix(9)) + (stamp.dirty ? " + changes" : ""), mono: true)
            Pill(text: stamp.target.url, mono: true, icon: "globe")
            Pill(text: stamp.sizes.joined(separator: ", "), mono: true)
            Pill(text: stamp.pyroVersion.lowercased().hasPrefix("pyro") ? stamp.pyroVersion : "Pyro \(stamp.pyroVersion)")
            Text(Date(timeIntervalSince1970: Double(stamp.startedMs) / 1000).formatted(date: .abbreviated, time: .shortened)).font(T.xxs).foregroundStyle(T.faint)
        }
    }
}

struct JobsStrip: View {
    @ObservedObject var m: E2eModel
    var body: some View {
        ScrollView(.horizontal) {
            HStack(alignment: .top, spacing: 8) {
                ForEach(m.jobs) { j in
                    VStack(alignment: .leading, spacing: 3) {
                        HStack { Dot(tone: j.result.map { $0.passed ? .ok : .bad } ?? .info); Text("\(j.plan.split(separator: "/").last.map(String.init) ?? j.plan)  \(j.size)").font(T.xs) }
                        Text(j.result.map { $0.passed ? "passed" : "failed at step \($0.failedStep ?? 0)" } ?? "step \(j.steps.count + 1)\u{2026}").font(T.xxs).foregroundStyle(T.muted)
                        if let r = j.result, let rec = m.runs.first(where: { $0.stamp.id == m.stamp?.id }) {
                            Button("Scrub") { Task { await m.openRecording(m.recordingOf(r, in: rec)) } }.buttonStyle(.shellSmall)
                        }
                    }.padding(8).background(RoundedRectangle(cornerRadius: 6).fill(T.panel2))
                }
            }.padding(10)
        }.frame(height: 84).background(T.panel)
    }
}

// MARK: Plan view

struct PlanView: View {
    @ObservedObject var m: E2eModel
    @State private var newStep = ""
    var body: some View {
        HStack(spacing: 0) {
            VStack(alignment: .leading, spacing: 0) {
                HStack { Text("Steps").font(T.xs).foregroundStyle(T.muted).textCase(.uppercase); Spacer()
                    Button("Recompile") { Task { await m.recompile() } }.buttonStyle(.shellSmall)
                    if m.plan?.flaky != nil { Button("Not flaky") { m.clearFlaky() }.buttonStyle(.shellSmall) }
                    else { Button("Mark flaky") { m.setFlaky(reason: "Fails now and then", retries: 2) }.buttonStyle(.shellSmall) }
                }.padding(10)
                ScrollView {
                    VStack(spacing: 6) {
                        ForEach(Array(m.steps.enumerated()), id: \.offset) { i, s in StepRowView(m: m, i: i, s: s) }
                        HStack {
                            ShellTextField(placeholder: "Add a step, e.g. Click Save", text: $newStep)
                            Button("Add") { let t = newStep; newStep = ""; Task { await m.addStep(t) } }.buttonStyle(.shell).disabled(newStep.trimmingCharacters(in: .whitespaces).isEmpty)
                        }.padding(.top, 4)
                    }.padding(.horizontal, 10).padding(.bottom, 12)
                }
                if let p = m.plan, !p.description.isEmpty { Text(p.description).font(T.xs).foregroundStyle(T.muted).padding(10) }
            }.frame(minWidth: 380)
            Divider().overlay(T.line)
            CodePane(m: m).frame(minWidth: 380)
        }
    }
}

struct StepRowView: View {
    @ObservedObject var m: E2eModel
    let i: Int
    let s: StepView
    @State private var text = ""
    var selected: Bool { m.selectedStep == i }
    var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            HStack(spacing: 8) {
                Text("\(i + 1)").font(T.mono).foregroundStyle(T.faint).frame(width: 18)
                TextField("", text: $text, onCommit: { if text != s.sentence { Task { await m.edit(step: i, sentence: text) } } })
                    .textFieldStyle(.plain).font(T.sm)
                    .onAppear { text = s.sentence }
                    .onChange(of: s.sentence) { _, n in text = n }
                if s.state == .codeEdited || s.state == .conflict { Pill(text: s.state == .conflict ? "both changed" : "edited by hand", tone: .warn) }
                if s.needsAi { Pill(text: "needs AI", tone: .bad) } else if s.unresolved { Pill(text: "guessed name", tone: .warn) }
            }
            if s.needsAi {
                HStack { Text("The compiler cannot write this step.").font(T.xxs).foregroundStyle(T.badInk); Spacer(); Button("Ask AI") { Task { await m.askAI(step: i) } }.buttonStyle(.shellSmall) }.padding(.leading, 26)
            } else if s.unresolved {
                Text("This name was not found on the page, so the code guesses it. Open the start State on the canvas, then Recompile.").font(T.xxs).foregroundStyle(T.warnInk).padding(.leading, 26)
            }
            if s.state == .codeEdited || s.state == .conflict {
                HStack { Text("The code differs from the sentence.").font(T.xxs).foregroundStyle(T.muted); Spacer()
                    Button("Accept") { m.accept(step: i) }.buttonStyle(.shellSmall)
                    Button("Revert") { Task { await m.revert(step: i) } }.buttonStyle(.shellSmall) }.padding(.leading, 26)
            }
            ForEach(s.expect, id: \.self) { Text("expect: \($0)").font(T.xxs).foregroundStyle(T.muted).padding(.leading, 26) }
        }
        .padding(8).background(RoundedRectangle(cornerRadius: 6).fill(selected ? T.accentSoft : T.panel))
        .overlay(RoundedRectangle(cornerRadius: 6).stroke(selected ? T.accentLine : T.line))
        .onTapGesture { m.selectedStep = i; m.publishContext() }
    }
}

struct CodePane: View {
    @ObservedObject var m: E2eModel
    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            HStack { Text("Code").font(T.xs).foregroundStyle(T.muted).textCase(.uppercase); Spacer(); Text(m.selected.map { "tests/e2e/\($0).spec.ts" } ?? "").font(T.mono).foregroundStyle(T.faint) }.padding(10)
            ScrollView {
                VStack(alignment: .leading, spacing: 0) {
                    ForEach(Array(m.steps.enumerated()), id: \.offset) { i, s in
                        VStack(alignment: .leading, spacing: 1) {
                            Text("// \(i + 1). \(s.sentence)").font(T.mono).foregroundStyle(T.faint)
                            ForEach(Array(s.code.enumerated()), id: \.offset) { _, l in Text(l).font(T.mono).foregroundStyle(l.contains("// unresolved") ? T.warnInk : T.ink) }
                        }
                        .padding(.horizontal, 10).padding(.vertical, 5).frame(maxWidth: .infinity, alignment: .leading)
                        .background(m.selectedStep == i ? T.accentSoft : Color.clear)
                        .onTapGesture { m.selectedStep = i }
                    }
                }
            }
        }.background(T.field)
    }
}

// MARK: Sheets

struct NewPlanSheet: View {
    @ObservedObject var m: E2eModel
    @Environment(\.dismiss) var dismiss
    @State private var title = ""
    @State private var folder = ""
    @State private var route = "/"
    @State private var state = ""
    @State private var text = ""
    var body: some View {
        DialogFrame(title: "New plan", width: 520) {
            FieldLabel(text: "Title"); ShellTextField(placeholder: "Add a panda", text: $title)
            FieldLabel(text: "Folder"); ShellTextField(placeholder: "shop", text: $folder)
            FieldLabel(text: "Start from a State (leave empty to start at a route)"); ShellTextField(placeholder: "home", text: $state)
            if state.isEmpty { FieldLabel(text: "Route"); ShellTextField(placeholder: "/", text: $route) }
            FieldLabel(text: "Steps, one per line")
            TextEditor(text: $text).font(T.sm).frame(height: 130).scrollContentBackground(.hidden).background(T.field).overlay(RoundedRectangle(cornerRadius: 6).stroke(T.line))
        } buttons: {
            Button("Cancel") { dismiss() }.buttonStyle(.shell)
            Button("Create") {
                let s = text.split(separator: "\n").map { $0.trimmingCharacters(in: .whitespaces) }.filter { !$0.isEmpty }
                Task { await m.create(folder: folder, title: title, start: state.isEmpty ? .route(route: route, profile: nil) : .state(id: state), sentences: s); dismiss() }
            }.buttonStyle(.shellPrimary).disabled(title.isEmpty)
        }
    }
}

struct DraftSheet: View {
    @ObservedObject var m: E2eModel
    @Environment(\.dismiss) var dismiss
    @State private var kind = 0
    @State private var text = ""
    @State private var folder = ""
    @State private var key = ""
    @State private var flow = ""
    var body: some View {
        DialogFrame(title: "Draft a plan with AI", width: 520) {
            Picker("", selection: $kind) { Text("A description").tag(0); Text("A card's criteria").tag(1); Text("A flow").tag(2) }.pickerStyle(.segmented).labelsHidden()
            switch kind {
            case 0: TextEditor(text: $text).font(T.sm).frame(height: 100).scrollContentBackground(.hidden).background(T.field)
            case 1:
                FieldLabel(text: "Card key (reads .pyro-studio/work/<key>/brief.md)"); ShellTextField(placeholder: "ABC-12", text: $key)
                Text(m.brief(forKey: key).map { "Brief found: \($0.prefix(120))" } ?? "No brief for this key yet; paste the criteria below.").font(T.xs).foregroundStyle(T.muted)
                TextEditor(text: $text).font(T.sm).frame(height: 70).scrollContentBackground(.hidden).background(T.field)
            default: FieldLabel(text: "Flow id"); ShellTextField(placeholder: "add-an-item", text: $flow)
            }
            FieldLabel(text: "Folder"); ShellTextField(placeholder: "shop", text: $folder)
            Text("The assistant reads only; the plan is checked by the compiler before it is saved.").font(T.xs).foregroundStyle(T.muted)
        } buttons: {
            Button("Cancel") { dismiss() }.buttonStyle(.shell)
            Button(m.busy ?? "Draft") {
                let source: DraftSource = kind == 0 ? .description(text: text) : kind == 1 ? .criteria(text: m.brief(forKey: key) ?? text) : .flow(id: flow)
                Task { _ = await m.draft(source, folder: folder); dismiss() }
            }.buttonStyle(.shellPrimary).disabled(m.busy != nil)
        }
    }
}

// MARK: Scrubber

func cssSize(_ spec: String) -> (w: Double, h: Double, scale: Double) {
    let parts = spec.split(separator: "@")
    let wh = parts[0].split(separator: "x").compactMap { Double($0) }
    return (wh.first ?? 1280, wh.count > 1 ? wh[1] : 800, parts.count > 1 ? Double(parts[1]) ?? 1 : 1)
}

/// A capture with the locator's box drawn on it.
struct CaptureView: View {
    let path: String?
    let bbox: BBox?
    let size: String
    var body: some View {
        if let path, let img = NSImage(contentsOfFile: path) {
            let css = cssSize(size)
            GeometryReader { g in
                let k = min(g.size.width / img.size.width, g.size.height / img.size.height)
                let w = img.size.width * k, h = img.size.height * k
                ZStack(alignment: .topLeading) {
                    Image(nsImage: img).resizable().frame(width: w, height: h)
                    if let b = bbox {
                        let f = w / css.w
                        RoundedRectangle(cornerRadius: 3).stroke(T.accent, lineWidth: 2).frame(width: b.width * f, height: b.height * f).offset(x: b.x * f, y: b.y * f)
                    }
                }.frame(width: w, height: h).frame(maxWidth: .infinity, maxHeight: .infinity)
            }
        } else { Text("No capture").font(T.xs).foregroundStyle(T.faint).frame(maxWidth: .infinity, maxHeight: .infinity) }
    }
}

struct ScrubView: View {
    @ObservedObject var m: E2eModel
    var body: some View {
        if let s = m.scrub {
            VStack(spacing: 0) {
                HStack(spacing: 8) {
                    Button { m.scrub = nil } label: { Image(systemName: "chevron.left") }.buttonStyle(.shellGhost)
                    Text("\(s.ref.plan) at \(s.ref.size)").font(T.sm)
                    Pill(text: s.run.passed ? "passed" : "failed", tone: s.run.passed ? .ok : .bad)
                    Text(String(format: "%.1f s", Double(s.run.durationMs) / 1000)).font(T.xs).foregroundStyle(T.muted)
                    Spacer()
                    if m.runs.contains(where: { $0.results.contains { $0.plan == s.ref.plan && $0.size != s.ref.size && $0.recorded } }) {
                        ForEach(otherSizes(s), id: \.self) { sz in Button(sz) { Task { await m.openRecording(RecordingRef(run: s.ref.run, plan: s.ref.plan, size: sz)) } }.buttonStyle(.shellSmall) }
                    }
                    if m.snapshotFrame != nil { Button("Back to capture") { m.closeSnapshot() }.buttonStyle(.shell) }
                    else { Button("Open snapshot") { m.showSnapshot() }.buttonStyle(.shell).disabled(s.index == 0 || m.studio == nil) }
                }.padding(10)
                Divider().overlay(T.line)
                HStack(spacing: 0) {
                    VStack(spacing: 0) {
                        if let f = m.snapshotFrame, let st = m.studio {
                            // The step's DOM as a live page of the engine: select, scroll and inspect it like the app.
                            StageView(studio: st, frame: f, css: m.snapshotCSS).padding(10).background(Color.black.opacity(0.3))
                        } else {
                            CaptureView(path: s.film[safe: s.index]?.capturePath, bbox: s.film[safe: s.index]?.bbox, size: s.ref.size).background(Color.black.opacity(0.3))
                        }
                        if let n = m.snapshotNote { Text(n).font(T.xs).foregroundStyle(T.badInk) }
                        Filmstrip(m: m, s: s)
                        Slider(value: Binding(get: { Double(s.index) }, set: { v in Task { await m.go(to: Int(v.rounded())) } }), in: 0...Double(max(1, s.film.count - 1)), step: 1).padding(.horizontal, 12)
                        TimelineView(m: m, s: s)
                    }
                    Divider().overlay(T.line)
                    StepInfo(m: m, s: s).frame(width: 400)
                }
            }
            .background { Group {
                Button("") { Task { await m.go(to: s.index - 1) } }.keyboardShortcut(.leftArrow, modifiers: [])
                Button("") { Task { await m.go(to: s.index + 1) } }.keyboardShortcut(.rightArrow, modifiers: [])
            }.opacity(0).frame(width: 0, height: 0) }
        }
    }
    func otherSizes(_ s: Scrub) -> [String] { m.runs.first { $0.stamp.id == s.ref.run }.map { Array(Set($0.results.filter { $0.plan == s.ref.plan && $0.recorded }.map(\.size))).sorted() } ?? [] }
}


struct Filmstrip: View {
    @ObservedObject var m: E2eModel
    let s: Scrub
    var body: some View {
        ScrollView(.horizontal, showsIndicators: false) {
            HStack(spacing: 6) {
                ForEach(s.film, id: \.n) { f in
                    VStack(spacing: 2) {
                        Group { if let p = f.capturePath, let img = NSImage(contentsOfFile: p) { Image(nsImage: img).resizable().scaledToFit() } else { Rectangle().fill(T.panel2) } }
                            .frame(width: 70, height: 90)
                            .overlay(RoundedRectangle(cornerRadius: 3).stroke(f.n == UInt32(s.index) ? T.accent : (f.status == .failed ? T.bad : T.line), lineWidth: f.n == UInt32(s.index) ? 2 : 1))
                        Text(f.n == 0 ? "start" : "\(f.n)").font(T.xxs).foregroundStyle(f.status == .failed ? T.badInk : T.muted)
                    }.onTapGesture { Task { await m.go(to: Int(f.n)) } }
                }
            }.padding(.horizontal, 12).padding(.vertical, 6)
        }.frame(height: 124).background(T.panel)
    }
}

/// Network calls and console errors under the slider; clicking one goes to its step.
struct TimelineView: View {
    @ObservedObject var m: E2eModel
    let s: Scrub
    @State private var picked: String?
    var body: some View {
        VStack(alignment: .leading, spacing: 2) {
            HStack { Text("Network and console").font(T.xxs).foregroundStyle(T.faint).textCase(.uppercase); Spacer() }
            ScrollView {
                VStack(alignment: .leading, spacing: 1) {
                    ForEach(Array(s.timeline.network.enumerated()), id: \.offset) { _, n in
                        HStack(spacing: 6) {
                            Text("step \(n.step)").font(T.xxs).foregroundStyle(T.faint).frame(width: 44, alignment: .leading)
                            Text(n.method).font(T.mono).foregroundStyle(T.blueInk)
                            Text(n.url).font(T.mono).lineLimit(1)
                            Spacer()
                            Text(n.failed ?? n.status.map(String.init) ?? "").font(T.mono).foregroundStyle((n.status ?? 200) >= 400 || n.failed != nil ? T.badInk : T.okInk)
                        }.onTapGesture { Task { await m.go(to: Int(n.step)) } }
                    }
                    ForEach(Array(s.timeline.console.enumerated()), id: \.offset) { _, c in
                        HStack(spacing: 6) {
                            Text("step \(c.step)").font(T.xxs).foregroundStyle(T.faint).frame(width: 44, alignment: .leading)
                            Text(c.level).font(T.mono).foregroundStyle(c.level == "error" ? T.badInk : T.warnInk)
                            Text(c.text).font(T.mono).lineLimit(1)
                        }.onTapGesture { Task { await m.go(to: Int(c.step)) } }
                    }
                    if s.timeline.network.isEmpty && s.timeline.console.isEmpty { Text("Nothing on the network or console.").font(T.xs).foregroundStyle(T.faint) }
                }
            }.frame(height: 90)
        }.padding(.horizontal, 12).padding(.vertical, 6).background(T.panel)
    }
}

struct StepInfo: View {
    @ObservedObject var m: E2eModel
    let s: Scrub
    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 10) {
                if s.index == 0 { Text("Start").font(.system(size: 14, weight: .semibold)); Text("The page before the first step.").font(T.xs).foregroundStyle(T.muted) }
                else if let r = s.run.steps.first(where: { $0.n == UInt32(s.index) }) {
                    HStack { Text("Step \(r.n)").font(T.xs).foregroundStyle(T.muted); Pill(text: r.status == .passed ? "passed" : r.status == .failed ? "failed" : "not run", tone: r.status == .passed ? .ok : r.status == .failed ? .bad : .neutral) }
                    Text(r.sentence).font(.system(size: 14, weight: .semibold))
                    if let st = m.steps[safe: s.index - 1] { ForEach(st.code, id: \.self) { Text($0).font(T.mono).padding(6).frame(maxWidth: .infinity, alignment: .leading).background(T.field) } }
                    if let l = r.locator { Text("Locator").font(T.xxs).foregroundStyle(T.faint); Text(l).font(T.mono) }
                    if let e = r.error, r.status == .failed { Text(e).font(T.xs).foregroundStyle(T.badInk).lineLimit(6) }
                    Text("\(r.networkCalls) network calls, \(r.consoleErrors) console errors").font(T.xs).foregroundStyle(T.muted)
                    if let d = s.detail { ForEach(Array(d.console.enumerated()), id: \.offset) { _, c in Text("\(c.level): \(c.text)").font(T.mono).foregroundStyle(T.warnInk) } }
                    if r.status == .failed, let d = s.diagnosis { FixPanel(m: m, d: d) }
                }
            }.padding(12)
        }.background(T.panel)
    }
}

/// The diagnosis in words, its evidence and the three ways out.
struct FixPanel: View {
    @ObservedObject var m: E2eModel
    let d: Diagnosis
    @State private var flaky = false
    @State private var reason = "Fails now and then"
    @State private var retries = 2
    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            Text("What went wrong").font(T.xxs).foregroundStyle(T.faint).textCase(.uppercase)
            Text(d.summary).font(T.sm)
            ViewThatFits(in: .horizontal) {
                HStack(spacing: 6) { actions }
                VStack(alignment: .leading, spacing: 6) { actions }
            }
            if let p = m.patch {
                VStack(alignment: .leading, spacing: 3) {
                    Text(p.description).font(T.xs)
                    ForEach(p.oldCode, id: \.self) { Text("- \($0)").font(T.mono).foregroundStyle(T.badInk) }
                    ForEach(p.newCode, id: \.self) { Text("+ \($0)").font(T.mono).foregroundStyle(T.okInk) }
                    HStack { Button("Apply and re-run") { Task { await m.applyPatch(thenRerun: true) } }.buttonStyle(.shellPrimary); Button("Cancel") { m.patch = nil }.buttonStyle(.shell) }
                }.padding(8).frame(maxWidth: .infinity, alignment: .leading).background(T.field)
            }
            if flaky {
                ShellTextField(placeholder: "Why", text: $reason)
                Stepper("Retries: \(retries)", value: $retries, in: 1...5).font(T.xs)
                Button("Mark flaky") { m.setFlaky(reason: reason, retries: retries); flaky = false }.buttonStyle(.shellSmall)
            }
            VStack(alignment: .leading, spacing: 2) { ForEach(d.evidence, id: \.self) { Text("\u{2022} \($0)").font(T.xs).foregroundStyle(T.muted) } }
            if let c = d.candidate { Text("Closest now: \(c.role ?? "element") \u{201C}\(c.name)\u{201D}. \(c.why)").font(T.xs).foregroundStyle(T.muted) }
            if let c = d.commit, let sha = c.sha { Text("\(c.certain ? "Changed in" : "Maybe changed in") \(sha.prefix(9)) \(c.subject ?? "")").font(T.xs).foregroundStyle(T.blueInk) }
        }.padding(10).background(RoundedRectangle(cornerRadius: 6).fill(T.badSoft)).overlay(RoundedRectangle(cornerRadius: 6).stroke(T.badLine))
    }
    @ViewBuilder var actions: some View {
        if d.updateTest != nil {
            if m.patch == nil { Button("Update test") { m.showPatch() }.buttonStyle(.shellPrimary) }
            else { Button("Update test") { m.showPatch() }.buttonStyle(.shell) }
        }
        Button("Fix the app instead") { fixApp() }.buttonStyle(.shell).lineLimit(1).fixedSize()
        Button("Mark flaky") { flaky.toggle() }.buttonStyle(.shell).lineLimit(1).fixedSize()
    }
    func fixApp() {
        guard let f = d.fixApp, let ai = m.app?.assistant else { m.notice = "The assistant is not available here."; return }
        let text = f.text + "\n\n" + f.note
        Task { do { _ = try await ai.askVariants(provider: .claudeCode, text: text, n: 1); m.notice = "Started a variant to fix the app." } catch { m.fail("Could not start the variant", error) } }
    }
}
