import SwiftUI

/// The Figma-style properties of the selection. Every control edits through the session, so every
/// change is on all frames at once and can be undone. Controls that do not apply are not shown.
struct DesignTab: View {
    @ObservedObject var model: StudioModel

    private var display: String { model.computed("display") ?? "" }
    private var isFlex: Bool { display.hasSuffix("flex") }
    private var isGrid: Bool { display.hasSuffix("grid") }
    private var path: [UInt32]? { model.selectedPaths.last }
    private var layer: LayerInfo? { model.layers.first { $0.path == path } }
    private var hasText: Bool {
        guard let l = layer else { return false }
        return !l.text.isEmpty || ["button", "a", "p", "span", "label", "input", "textarea", "li", "h1", "h2", "h3", "h4", "h5", "h6", "td", "th"].contains(l.tag)
    }

    var body: some View {
        if model.inspection == nil || model.selectedPaths.isEmpty {
            VStack(spacing: 6) {
                Text("Nothing selected").font(.system(size: 13, weight: .medium)).foregroundStyle(T.muted)
                Text("Click an element on the canvas, or drag a rectangle around several.").font(T.xs).foregroundStyle(T.faint).multilineTextAlignment(.center)
            }
            .padding(24).frame(maxWidth: .infinity, maxHeight: .infinity)
        } else if let i = model.inspection {
            ScrollView {
                VStack(spacing: 0) {
                    header(i)
                    frameSection(i)
                    if isFlex || isGrid { layoutSection }
                    appearance
                    fill
                    stroke
                    if hasText { typography }
                    effects
                }
            }
        }
    }

    // MARK: Header

    private func header(_ i: InspectInfo) -> some View {
        HStack(spacing: 6) {
            Text("<\(i.tag)>").font(.system(size: 13, weight: .semibold, design: .monospaced))
            if !i.id.isEmpty { Text("#\(i.id)").font(T.mono).foregroundStyle(T.okInk) }
            Spacer()
            if model.selectedPaths.count > 1 { Pill(text: "\(model.selectedPaths.count) elements", tone: .accent) }
            else if let c = i.components.first { Pill(text: c, tone: .neutral, icon: "puzzlepiece.extension") }
        }
        .foregroundStyle(T.ink).padding(.horizontal, 12).frame(height: 40)
        .overlay(alignment: .bottom) { Rectangle().fill(T.line).frame(height: 1) }
    }

    // MARK: Frame

    private func frameSection(_ i: InspectInfo) -> some View {
        PanelSection(title: "Frame") {
            VStack(alignment: .leading, spacing: 6) {
                HStack(spacing: 6) {
                    NumField(label: "W", value: i.borderBox.width, lower: 0) { model.editStyle("width", cssPx($0)) }
                    NumField(label: "H", value: i.borderBox.height, lower: 0) { model.editStyle("height", cssPx($0)) }
                }
                HStack(spacing: 6) {
                    sizing("Width", "width", i.borderBox.width)
                    sizing("Height", "height", i.borderBox.height)
                }
            }
        }
    }

    private func sizing(_ title: String, _ prop: String, _ current: Double) -> some View {
        let edited = model.pending.last { $0.kind == "style" && $0.property == prop }?.new
        let mode = edited == "fit-content" ? "hug" : edited == "100%" ? "fill" : "fixed"
        return Menu {
            Button("Fixed") { model.editStyle(prop, cssPx(current), coalesce: false) }
            Button("Hug contents") { model.editStyle(prop, "fit-content", coalesce: false) }
            Button("Fill container") { model.editStyle(prop, "100%", coalesce: false) }
        } label: {
            HStack { Text(mode == "hug" ? "Hug" : mode == "fill" ? "Fill" : "Fixed").font(.system(size: 11.5)); Spacer(); Image(systemName: "chevron.up.chevron.down").font(.system(size: 8)) }
                .foregroundStyle(T.ink).padding(.horizontal, 8).frame(height: 24)
                .background(RoundedRectangle(cornerRadius: 5).fill(T.field)).overlay(RoundedRectangle(cornerRadius: 5).stroke(T.line))
        }
        .menuStyle(.borderlessButton).menuIndicator(.hidden).help("\(title) sizing")
    }

    // MARK: Auto layout

    private var layoutSection: some View {
        let dir = model.computed("flex-direction") ?? "row"
        let column = dir.hasPrefix("column")
        return PanelSection(title: "Auto layout") {
            VStack(alignment: .leading, spacing: 8) {
                if isFlex {
                    Segments(options: [("row", "Row"), ("column", "Column"), ("row-reverse", "Row ↔"), ("column-reverse", "Col ↕")], current: dir) { model.editStyle("flex-direction", $0, coalesce: false) }
                }
                HStack(alignment: .top, spacing: 10) {
                    if isFlex {
                        AlignGrid(column: column, justify: model.computed("justify-content") ?? "", align: model.computed("align-items") ?? "") { j, a in
                            model.editStyles([("justify-content", j), ("align-items", a)])
                        }
                    }
                    VStack(alignment: .leading, spacing: 6) {
                        NumField(label: "↔", value: model.number("column-gap") ?? model.number("gap"), lower: 0, placeholder: "0") { v in model.editStyle("gap", cssPx(v)) }
                        Text("gap").font(T.xxs).foregroundStyle(T.faint)
                    }
                }
                VStack(alignment: .leading, spacing: 4) {
                    Text("Padding").font(T.xxs).foregroundStyle(T.faint)
                    HStack(spacing: 6) {
                        padField("T", "padding-top"); padField("R", "padding-right")
                    }
                    HStack(spacing: 6) {
                        padField("B", "padding-bottom"); padField("L", "padding-left")
                    }
                }
            }
        }
    }

    private func padField(_ label: String, _ prop: String) -> some View {
        NumField(label: label, value: model.number(prop), lower: 0, placeholder: "0") { model.editStyle(prop, cssPx($0)) }
    }

    // MARK: Appearance, fill, stroke

    private var appearance: some View {
        PanelSection(title: "Appearance") {
            HStack(spacing: 6) {
                NumField(label: "◐", value: model.number("opacity") ?? 1, unit: "%", lower: 0, upper: 100, scale: 100) { model.editStyle("opacity", String(format: "%.2f", $0)) }
                NumField(label: "⌜", value: model.number("border-top-left-radius") ?? 0, lower: 0, placeholder: "0") { model.editStyle("border-radius", cssPx($0)) }
                Text("opacity · radius").font(T.xxs).foregroundStyle(T.faint)
            }
        }
    }

    private var fill: some View {
        PanelSection(title: "Fill") {
            ColorField(value: model.computed("background-color"), token: model.tokenOf(["background-color", "background"])) { model.editStyle("background-color", $0) }
        }
    }

    private var stroke: some View {
        let width = model.number("border-top-width") ?? 0
        return PanelSection(title: "Stroke") {
            VStack(alignment: .leading, spacing: 6) {
                ColorField(value: width > 0 ? model.computed("border-top-color") : nil, token: model.tokenOf(["border-color", "border-top-color"])) { model.editStyles([("border-style", "solid"), ("border-width", width > 0 ? cssPx(width) : "1px"), ("border-color", $0)]) }
                NumField(label: "W", value: width, lower: 0, placeholder: "0") { v in
                    model.editStyles([("border-style", v > 0 ? "solid" : "none"), ("border-width", cssPx(v))])
                }
            }
        }
    }

    // MARK: Typography

    private var typography: some View {
        PanelSection(title: "Typography") {
            VStack(alignment: .leading, spacing: 6) {
                FamilyField(value: model.computed("font-family") ?? "") { model.editStyle("font-family", $0, coalesce: false) }
                HStack(spacing: 6) {
                    NumField(label: "Aa", value: model.number("font-size"), lower: 1, placeholder: "16") { model.editStyle("font-size", cssPx($0)) }
                    weightMenu
                }
                HStack(spacing: 6) {
                    NumField(label: "↕", value: model.number("line-height"), lower: 0, placeholder: "auto") { model.editStyle("line-height", cssPx($0)) }
                    NumField(label: "A|", value: model.number("letter-spacing"), step: 0.1, placeholder: "0") { model.editStyle("letter-spacing", String(format: "%.2fpx", $0)) }
                }
                ColorField(value: model.computed("color"), token: model.tokenOf(["color"])) { model.editStyle("color", $0) }
            }
        }
    }

    private var weightMenu: some View {
        let weights = [("Thin", "100"), ("Light", "300"), ("Regular", "400"), ("Medium", "500"), ("Semibold", "600"), ("Bold", "700"), ("Black", "900")]
        let cur = model.computed("font-weight") ?? "400"
        return Menu {
            ForEach(weights, id: \.1) { name, w in Button("\(name)  \(w)") { model.editStyle("font-weight", w, coalesce: false) } }
        } label: {
            HStack { Text(weights.first { $0.1 == cur }?.0 ?? cur).font(.system(size: 11.5)); Spacer(); Image(systemName: "chevron.up.chevron.down").font(.system(size: 8)) }
                .foregroundStyle(T.ink).padding(.horizontal, 8).frame(height: 24)
                .background(RoundedRectangle(cornerRadius: 5).fill(T.field)).overlay(RoundedRectangle(cornerRadius: 5).stroke(T.line))
        }
        .menuStyle(.borderlessButton).menuIndicator(.hidden)
    }

    // MARK: Effects

    private var effects: some View {
        let shadows = [("None", "none"), ("Small", "0 1px 2px rgba(0,0,0,0.25)"), ("Medium", "0 4px 12px rgba(0,0,0,0.25)"), ("Large", "0 12px 32px rgba(0,0,0,0.35)")]
        let cur = model.computed("box-shadow") ?? "none"
        return PanelSection(title: "Effects") {
            VStack(alignment: .leading, spacing: 6) {
                Menu {
                    ForEach(shadows, id: \.0) { name, v in Button(name) { model.editStyle("box-shadow", v, coalesce: false) } }
                } label: {
                    HStack { Text("Drop shadow").font(.system(size: 11.5)); Spacer(); Text(cur == "none" ? "None" : "On").font(.system(size: 11.5)).foregroundStyle(T.muted); Image(systemName: "chevron.up.chevron.down").font(.system(size: 8)) }
                        .foregroundStyle(T.ink).padding(.horizontal, 8).frame(height: 24)
                        .background(RoundedRectangle(cornerRadius: 5).fill(T.field)).overlay(RoundedRectangle(cornerRadius: 5).stroke(T.line))
                }
                .menuStyle(.borderlessButton).menuIndicator(.hidden)
                if cur != "none" { Text(cur).font(.system(size: 10, design: .monospaced)).foregroundStyle(T.faint).lineLimit(2) }
            }
        }
    }
}

/// px without a trailing `.0`.
func cssPx(_ v: Double) -> String { v == v.rounded() ? "\(Int(v))px" : String(format: "%.2fpx", v) }

struct FamilyField: View {
    let value: String
    let onCommit: (String) -> Void
    @State private var text = ""
    @FocusState private var focused: Bool
    var body: some View {
        TextField("font-family", text: $text)
            .textFieldStyle(.plain).font(.system(size: 12)).foregroundStyle(T.ink)
            .focused($focused)
            .onSubmit { if !text.isEmpty { onCommit(text) } }
            .padding(.horizontal, 8).frame(height: 24)
            .background(RoundedRectangle(cornerRadius: 5).fill(T.field))
            .overlay(RoundedRectangle(cornerRadius: 5).stroke(focused ? T.blue : T.line))
            .onAppear { text = value }
            .onChange(of: value) { if !focused { text = value } }
    }
}

/// The 3 × 3 alignment of a flex container's children (main and cross axis).
struct AlignGrid: View {
    let column: Bool
    let justify: String
    let align: String
    let onPick: (String, String) -> Void

    private func index(_ v: String) -> Int? {
        switch v {
        case "flex-start", "start", "normal", "stretch", "left": 0
        case "center": 1
        case "flex-end", "end", "right": 2
        default: nil
        }
    }
    private let names = ["flex-start", "center", "flex-end"]

    var body: some View {
        // Row: x is the main axis (justify), y the cross axis (align). Column: the other way.
        let jx = column ? index(align) : index(justify)
        let ay = column ? index(justify) : index(align)
        VStack(spacing: 2) {
            ForEach(0..<3, id: \.self) { y in
                HStack(spacing: 2) {
                    ForEach(0..<3, id: \.self) { x in
                        let on = jx == x && ay == y
                        Button {
                            let (j, a) = column ? (names[y], names[x]) : (names[x], names[y])
                            onPick(j, a)
                        } label: {
                            Circle().fill(on ? T.accent : T.lineStrong).frame(width: on ? 8 : 4, height: on ? 8 : 4).frame(width: 22, height: 22)
                                .background(RoundedRectangle(cornerRadius: 3).fill(on ? T.accentSoft : Color.clear))
                        }.buttonStyle(.plain)
                    }
                }
            }
        }
        .padding(4).background(RoundedRectangle(cornerRadius: 6).fill(T.field)).overlay(RoundedRectangle(cornerRadius: 6).stroke(T.line))
        .help("Alignment")
    }
}
