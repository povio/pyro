import SwiftUI

/// The right panel in Design mode: what the selected element is, its boxes, its computed values,
/// the rules that style it and where it comes from. Measurements sit behind a debug toggle.
struct InspectorPanel: View {
    @ObservedObject var model: StudioModel
    /// Inside the right panel's Code tab: no mode picker (the toolbar has it), no quick edits
    /// (the Design tab edits through the undoable session).
    var embedded = false
    @State private var debug = false
    @State private var showAll: Set<String> = []

    var body: some View {
        VStack(spacing: 0) {
            HStack(spacing: 8) {
                if !embedded {
                    Picker("Mode", selection: $model.mode) {
                        ForEach(Mode.allCases) { Text($0.rawValue).tag($0) }
                    }
                    .pickerStyle(.segmented).labelsHidden().frame(width: 150)
                }
                Spacer()
                Button { debug.toggle() } label: {
                    Image(systemName: "gauge.with.dots.needle.33percent").foregroundStyle(debug ? T.accentInk : T.faint)
                }
                .buttonStyle(.plain).help("Measurements")
            }
            .padding(.horizontal, 12).frame(height: 34)
            Divider().overlay(T.line)
            ScrollView {
                VStack(alignment: .leading, spacing: 14) {
                    if model.selectedPaths.count > 1 {
                        Text("\(model.selectedPaths.count) elements selected").font(T.xs).foregroundStyle(T.muted)
                    }
                    if let i = model.inspection, !model.selectedPaths.isEmpty {
                        header(i)
                        boxModel(i)
                        computed(i)
                        rules(i)
                        if !embedded { quickEdit }
                    } else if let e = model.inspectError, !model.selectedPaths.isEmpty {
                        Text(e).font(T.xs).foregroundStyle(T.badInk)
                    } else {
                        Text(model.mode == .select ? "Click an element, or drag a rectangle around several. Hold Option over another element for spacing." : "Clicks, scrolling and typing go to the page.")
                            .font(T.xs).foregroundStyle(T.faint)
                    }
                    if debug { measured }
                    Text(model.status).font(T.xxs).foregroundStyle(T.faint).lineLimit(2)
                }
                .padding(12)
            }
        }
        .background(T.panel)
        .environment(\.colorScheme, .dark)
    }

    // MARK: Header

    private func header(_ i: InspectInfo) -> some View {
        VStack(alignment: .leading, spacing: 6) {
            HStack(spacing: 6) {
                Text("<\(i.tag)>").font(.system(size: 14, weight: .semibold, design: .monospaced)).foregroundStyle(T.ink)
                if !i.id.isEmpty { Text("#\(i.id)").font(T.mono).foregroundStyle(T.okInk) }
                Spacer()
                Text(String(format: "%.0f × %.0f", i.borderBox.width, i.borderBox.height)).font(T.xs).foregroundStyle(T.muted)
            }
            if !i.classes.isEmpty {
                Text(i.classes).font(.system(size: 10.5, design: .monospaced)).foregroundStyle(T.faint).lineLimit(3)
            }
            if !i.components.isEmpty {
                HStack(spacing: 4) {
                    Image(systemName: "puzzlepiece.extension").font(.system(size: 10)).foregroundStyle(T.violetInk)
                    Text(i.components.prefix(4).joined(separator: " ‹ ")).font(T.xs).foregroundStyle(T.violetInk).lineLimit(1)
                }
                .help(i.components.joined(separator: " ‹ "))
            }
            if let s = i.source {
                sourceLink(file: s.file, line: s.line, column: s.column, note: i.sourceInferred ? "first <\(i.tag)> in \(i.components.first ?? "the component")" : nil)
            } else if let note = i.sourceNote {
                Text(note).font(T.xxs).foregroundStyle(T.faint).fixedSize(horizontal: false, vertical: true)
            } else if !i.components.isEmpty {
                Text("Source unknown for this element").font(T.xxs).foregroundStyle(T.faint)
            } else if i.components.isEmpty {
                Text("Not rendered by a React component, or not a dev build").font(T.xxs).foregroundStyle(T.faint)
            }
            if let u = i.usedAt.first ?? nil, let name = i.components.first {
                HStack(spacing: 4) {
                    Text("<\(name)> used at").font(T.xxs).foregroundStyle(T.faint)
                    sourceLink(file: u.file, line: u.line, column: u.column, note: nil)
                }
            }
        }
    }

    private func sourceLink(file: String, line: UInt32, column: UInt32, note: String?) -> some View {
        Button { model.openInEditor(file: file, line: line, column: column) } label: {
            HStack(spacing: 4) {
                Text("\(model.shortPath(file)):\(line):\(column)").font(.system(size: 11, design: .monospaced)).foregroundStyle(T.blueInk).underline().lineLimit(1).truncationMode(.head)
                if let note { Text("(\(note))").font(T.xxs).foregroundStyle(T.faint).lineLimit(1) }
            }
        }
        .buttonStyle(.plain)
        .help("Open in VS Code")
    }

    // MARK: Box model

    private func boxModel(_ i: InspectInfo) -> some View {
        section("Box model") {
            let n = { (v: Double) -> String in v == v.rounded() ? "\(Int(v))" : String(format: "%.1f", v) }
            VStack(spacing: 0) {
                layer("margin", T.warnSoft, T.warnLine, i.margin, n) {
                    layer("border", T.panel3, T.lineStrong, i.border, n) {
                        layer("padding", T.okSoft, T.okLine, i.padding, n) {
                            Text("\(n(i.contentBox.width)) × \(n(i.contentBox.height))")
                                .font(.system(size: 11, design: .monospaced)).foregroundStyle(T.ink)
                                .padding(.vertical, 6).frame(maxWidth: .infinity)
                                .background(T.blueSoft).overlay(Rectangle().stroke(T.blueLine))
                        }
                    }
                }
            }
        }
    }

    private func layer<C: View>(_ name: String, _ fill: Color, _ line: Color, _ s: SidesInfo, _ n: (Double) -> String, @ViewBuilder _ inner: () -> C) -> some View {
        let mono = Font.system(size: 10.5, design: .monospaced)
        return VStack(spacing: 2) {
            HStack { Text(name).font(.system(size: 9)).foregroundStyle(T.faint); Spacer() }
            Text(n(s.top)).font(mono).foregroundStyle(T.ink)
            HStack(spacing: 4) {
                Text(n(s.left)).font(mono).foregroundStyle(T.ink).frame(minWidth: 18)
                inner()
                Text(n(s.right)).font(mono).foregroundStyle(T.ink).frame(minWidth: 18)
            }
            Text(n(s.bottom)).font(mono).foregroundStyle(T.ink)
        }
        .padding(.horizontal, 6).padding(.vertical, 4)
        .background(fill).overlay(Rectangle().stroke(line, style: StrokeStyle(lineWidth: 1, dash: name == "margin" ? [3, 2] : [])))
    }

    // MARK: Computed

    private func computed(_ i: InspectInfo) -> some View {
        let groups = Dictionary(grouping: i.computed, by: \.group)
        let order = ["Layout", "Size", "Spacing", "Typography", "Colour", "Border", "Effects"]
        return section("Computed") {
            VStack(alignment: .leading, spacing: 10) {
                ForEach(order, id: \.self) { g in
                    if let all = groups[g] {
                        let shown = showAll.contains(g) ? all : all.filter { !isDefault($0) }
                        if !shown.isEmpty {
                            VStack(alignment: .leading, spacing: 2) {
                                Text(g).font(.system(size: 10.5, weight: .semibold)).foregroundStyle(T.muted)
                                ForEach(shown, id: \.name) { c in
                                    HStack(alignment: .firstTextBaseline, spacing: 6) {
                                        Text(c.name).font(.system(size: 10.5, design: .monospaced)).foregroundStyle(T.faint).frame(width: 118, alignment: .leading).lineLimit(1)
                                        if c.name.contains("color"), let col = cssColor(c.value) {
                                            RoundedRectangle(cornerRadius: 2).fill(col).frame(width: 10, height: 10).overlay(RoundedRectangle(cornerRadius: 2).stroke(T.lineStrong))
                                        }
                                        Text(c.value).font(.system(size: 10.5, design: .monospaced)).foregroundStyle(T.ink).lineLimit(2).textSelection(.enabled)
                                        Spacer(minLength: 0)
                                    }
                                }
                                if all.count > shown.count || showAll.contains(g) {
                                    Button(showAll.contains(g) ? "Only set values" : "All \(all.count)") { if showAll.contains(g) { showAll.remove(g) } else { showAll.insert(g) } }
                                        .buttonStyle(.plain).font(T.xxs).foregroundStyle(T.blueInk)
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    /// Values that say nothing: an initial value the element never set.
    private func isDefault(_ c: ComputedInfo) -> Bool {
        ["none", "normal", "auto", "0px", "static", "visible", "start", "rgba(0, 0, 0, 0)", "0", "baseline", "stretch", "row", "nowrap", "content-box", "block", "1", "0 1 auto", "pointer"].contains(c.value) && !["display", "box-sizing", "opacity", "position"].contains(c.name)
            || (c.name.hasPrefix("border-") && c.value == "none")
    }

    private func cssColor(_ v: String) -> Color? {
        let nums = v.split(whereSeparator: { !"0123456789.".contains($0) }).compactMap { Double($0) }
        guard v.hasPrefix("rgb"), nums.count >= 3 else { return nil }
        return Color(.sRGB, red: nums[0] / 255, green: nums[1] / 255, blue: nums[2] / 255, opacity: nums.count > 3 ? nums[3] : 1)
    }

    // MARK: Matched rules

    /// Strongest first: the style attribute, then by specificity, then the later rule.
    private func cascadeOrder(_ rules: [RuleInfo]) -> [RuleInfo] {
        rules.sorted { a, b in
            let (ia, ib) = (a.origin == "inline", b.origin == "inline")
            if ia != ib { return ia }
            if a.specificity != b.specificity { return a.specificity.lexicographicallyPrecedes(b.specificity) ? false : true }
            return a.order > b.order
        }
    }

    private func rules(_ i: InspectInfo) -> some View {
        section("Matched rules · \(i.rules.count)") {
            VStack(alignment: .leading, spacing: 10) {
                ForEach(Array(cascadeOrder(i.rules).enumerated()), id: \.offset) { _, r in
                    VStack(alignment: .leading, spacing: 2) {
                        HStack(alignment: .firstTextBaseline) {
                            Text(r.selector).font(.system(size: 11, design: .monospaced)).foregroundStyle(T.warnInk).lineLimit(2)
                            Spacer(minLength: 4)
                            ruleSource(r)
                        }
                        HStack(spacing: 6) {
                            Text(r.origin == "inline" ? "style attribute" : "specificity \(r.specificity.map(String.init).joined(separator: ","))").font(.system(size: 10)).foregroundStyle(T.faint)
                            if let l = r.layer { Text("@layer \(l)").font(.system(size: 10)).foregroundStyle(T.violetInk) }
                        }
                        if !r.at.isEmpty {
                            Text(r.at.joined(separator: " ")).font(.system(size: 10, design: .monospaced)).foregroundStyle(T.faint).lineLimit(2)
                        }
                        ForEach(Array(r.declarations.enumerated().filter { $0.element.overridden || $0.offset < 8 }), id: \.offset) { _, d in
                            Text("\(d.name): \(d.value)\(d.important ? " !important" : "")").font(.system(size: 10.5, design: .monospaced)).foregroundStyle(d.overridden ? T.faint : T.muted).strikethrough(d.overridden).lineLimit(1).padding(.leading, 10)
                                .help(d.overridden ? "Another rule wins for \(d.name) on this element" : "")
                        }
                        if r.declarations.count > 8 { Text("… \(r.declarations.enumerated().filter { !$0.element.overridden && $0.offset >= 8 }.count) more").font(T.xxs).foregroundStyle(T.faint).padding(.leading, 10) }
                    }
                }
            }
        }
    }

    @ViewBuilder private func ruleSource(_ r: RuleInfo) -> some View {
        if let file = r.file, let line = r.line {
            Button { model.openInEditor(file: file, line: line) } label: {
                Text("\(model.shortPath(file)):\(line)").font(.system(size: 10, design: .monospaced)).foregroundStyle(T.blueInk).underline().lineLimit(1).truncationMode(.head)
            }.buttonStyle(.plain).help("Open in VS Code")
        } else if let file = r.file {
            Button { model.openInEditor(file: file, line: nil) } label: {
                Text("\(model.shortPath(file)) · generated").font(.system(size: 10, design: .monospaced)).foregroundStyle(T.faint).lineLimit(1).truncationMode(.head)
            }.buttonStyle(.plain).help("Generated CSS: no source line")
        } else {
            Text(r.sheet).font(.system(size: 10, design: .monospaced)).foregroundStyle(T.faint).lineLimit(1)
        }
    }

    // MARK: Quick edit, measurements

    private let swatches: [(String, Color)] = [
        ("rgb(220, 31, 38)", .red), ("rgb(240, 170, 0)", .orange), ("rgb(16, 150, 90)", .green),
        ("rgb(20, 110, 220)", .blue), ("rgb(20, 20, 24)", .black), ("rgb(255, 255, 255)", .white),
    ]

    private var quickEdit: some View {
        section("Quick edit") {
            VStack(alignment: .leading, spacing: 6) {
                swatchRow("Background") { model.setStyle("background-color", $0) }
                swatchRow("Text") { model.setStyle("color", $0) }
                HStack {
                    Text("Radius").font(T.xs).foregroundStyle(T.muted).frame(width: 74, alignment: .leading)
                    ForEach([0, 6, 12, 24], id: \.self) { r in Button("\(r)") { model.setStyle("border-radius", "\(r)px") } }
                }
                Button("Clear these edits") { for p in ["background-color", "color", "border-radius", "padding"] { model.setStyle(p, "") } }
            }
        }
    }

    private func swatchRow(_ title: String, _ set: @escaping (String) -> Void) -> some View {
        HStack {
            Text(title).font(T.xs).foregroundStyle(T.muted).frame(width: 74, alignment: .leading)
            ForEach(swatches, id: \.0) { value, color in
                Button { set(value) } label: {
                    RoundedRectangle(cornerRadius: 5).fill(color).frame(width: 20, height: 20).overlay(RoundedRectangle(cornerRadius: 5).stroke(.gray.opacity(0.5)))
                }.buttonStyle(.plain)
            }
        }
    }

    private var measured: some View {
        section("Measured") {
            VStack(alignment: .leading, spacing: 4) {
                metric("Style edit → pixels, all frames", model.editMs.map { String(format: "%.1f ms", $0) })
                metric("Hover hit test", model.hoverUs.map { String(format: "%.2f ms", $0 / 1000) })
                metric("Inspect", model.inspectMs.map { String(format: "%.1f ms", $0) })
                ForEach(model.slots) { slot in
                    if let st = model.stats[slot.id] {
                        Text("\(slot.name): paint \(String(format: "%.1f", st.paintMs)) raster \(String(format: "%.1f", st.rasterMs)) ms, \(st.frames) frames")
                            .font(.system(size: 10, design: .monospaced)).foregroundStyle(T.faint)
                    }
                }
            }
        }
    }

    private func metric(_ name: String, _ value: String?) -> some View {
        HStack { Text(name).font(T.xs).foregroundStyle(T.muted); Spacer(); Text(value ?? "not measured yet").font(.system(size: 11, design: .monospaced)).foregroundStyle(T.ink) }
    }

    private func section<C: View>(_ title: String, @ViewBuilder _ content: () -> C) -> some View {
        VStack(alignment: .leading, spacing: 8) {
            Divider().overlay(T.line)
            Text(title).font(.system(size: 11, weight: .semibold)).foregroundStyle(T.muted).textCase(.uppercase)
            content()
        }
    }
}
