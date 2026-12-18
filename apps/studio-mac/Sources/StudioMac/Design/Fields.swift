import AppKit
import SwiftUI

/// A number with a label that scrubs on drag, steps with the arrow keys and takes typing.
struct NumField: View {
    let label: String
    let value: Double?
    var unit = "px"
    var step = 1.0
    var lower: Double?
    var upper: Double?
    /// Shown value = real value × `scale` (opacity 0...1 shows as 0...100).
    var scale = 1.0
    var width: CGFloat = 78
    var placeholder = "auto"
    let onChange: (Double) -> Void

    @State private var text = ""
    @State private var dragBase: Double?
    @State private var dragging = false
    @FocusState private var focused: Bool

    private var shown: Double? { value.map { $0 * scale } }

    var body: some View {
        HStack(spacing: 4) {
            Text(label).font(.system(size: 10.5, weight: .medium)).foregroundStyle(T.faint).frame(minWidth: 12)
                .contentShape(Rectangle())
                .gesture(DragGesture(minimumDistance: 1)
                    .onChanged { g in
                        let base = dragBase ?? shown ?? 0
                        dragBase = base
                        dragging = true
                        let fine = NSEvent.modifierFlags.contains(.shift) ? 10.0 : 1.0
                        set(base + (g.translation.width / 2).rounded() * step * fine)
                    }
                    .onEnded { _ in dragBase = nil; dragging = false })
                .onHover { inside in if inside { NSCursor.resizeLeftRight.push() } else { NSCursor.pop() } }
            TextField(placeholder, text: $text)
                .textFieldStyle(.plain).font(.system(size: 12, design: .monospaced)).foregroundStyle(T.ink)
                .focused($focused)
                .onSubmit { commit() }
                .onKeyPress(.upArrow) { bump(1); return .handled }
                .onKeyPress(.downArrow) { bump(-1); return .handled }
        }
        .padding(.horizontal, 6).frame(width: width, height: 24)
        .background(RoundedRectangle(cornerRadius: 5).fill(T.field))
        .overlay(RoundedRectangle(cornerRadius: 5).stroke(focused ? T.blue : T.line))
        .onAppear { sync() }
        .onChange(of: value) { if !focused && !dragging { sync() } }
        .onChange(of: focused) { if !focused { commit() } }
    }

    private func sync() { text = shown.map(format) ?? "" }
    private func format(_ v: Double) -> String { v == v.rounded() ? String(Int(v)) : String(format: "%.2f", v) }

    private func set(_ v: Double) {
        var v = v
        if let lower { v = max(lower, v) }
        if let upper { v = min(upper, v) }
        text = format(v)
        onChange(v / scale)
    }

    private func bump(_ dir: Double) {
        let fine = NSEvent.modifierFlags.contains(.shift) ? 10.0 : 1.0
        set((shown ?? 0) + dir * step * fine)
    }

    private func commit() {
        let t = text.trimmingCharacters(in: CharacterSet(charactersIn: " ").union(CharacterSet(charactersIn: unit)))
        guard let v = Double(t), v != shown else { sync(); return }
        set(v)
    }
}

/// Opens the system colour panel for one swatch at a time and passes its changes on.
final class ColorPanelBridge: NSObject {
    static let shared = ColorPanelBridge()
    private var handler: ((NSColor) -> Void)?
    func show(_ color: NSColor, _ handler: @escaping (NSColor) -> Void) {
        let panel = NSColorPanel.shared
        self.handler = nil
        panel.showsAlpha = true
        panel.color = color
        panel.setTarget(self)
        panel.setAction(#selector(changed(_:)))
        self.handler = handler
        panel.orderFront(nil)
    }
    @objc private func changed(_ panel: NSColorPanel) { handler?(panel.color) }
}

/// A fixed 24 pt swatch (the system colour well's label area is wider than its slot); a click opens the colour panel.
struct Swatch: View {
    let color: NSColor?
    let onChange: (NSColor) -> Void
    var body: some View {
        Button { ColorPanelBridge.shared.show(color ?? .white, onChange) } label: {
            ZStack {
                RoundedRectangle(cornerRadius: 5).fill(Color.white)
                if let color, color.alphaComponent > 0 { RoundedRectangle(cornerRadius: 5).fill(Color(nsColor: color)) }
                else { Path { p in p.move(to: CGPoint(x: 20, y: 4)); p.addLine(to: CGPoint(x: 4, y: 20)) }.stroke(Color.red, lineWidth: 1.5) }
            }
            .frame(width: 24, height: 24)
            .overlay(RoundedRectangle(cornerRadius: 5).stroke(T.lineStrong))
        }
        .buttonStyle(.plain).frame(width: 24, height: 24).help("Choose a colour")
    }
}

/// A colour well and a hex field; `token` names the design token the value comes from.
struct ColorField: View {
    let value: String?
    var token: String?
    let onChange: (String) -> Void
    @State private var text = ""
    @FocusState private var focused: Bool

    private var transparent: Bool { value == nil || (Css.rgba(value ?? "").map { $0.a == 0 } ?? false) }

    var body: some View {
        HStack(spacing: 6) {
            Swatch(color: value.flatMap(Css.nsColor)) { onChange(Css.hex(of: $0)) }
            if let token {
                HStack(spacing: 3) {
                    Image(systemName: "circle.hexagongrid.fill").font(.system(size: 9))
                    Text(token.dropFirst(2)).lineLimit(1)
                }
                .font(.system(size: 10.5, weight: .medium)).foregroundStyle(T.violetInk)
                .padding(.horizontal, 6).frame(height: 20)
                .background(Capsule().fill(T.panel3))
                .help("This value comes from \(token). Edit it in Tokens to change every use.")
            }
            TextField("none", text: $text)
                .textFieldStyle(.plain).font(.system(size: 12, design: .monospaced)).foregroundStyle(T.ink)
                .focused($focused)
                .onSubmit { commit() }
                .padding(.horizontal, 6).frame(height: 24)
                .background(RoundedRectangle(cornerRadius: 5).fill(T.field))
                .overlay(RoundedRectangle(cornerRadius: 5).stroke(focused ? T.blue : T.line))
        }
        .onAppear { sync() }
        .onChange(of: value) { if !focused { sync() } }
    }

    private func sync() { text = transparent ? "" : (value.flatMap(Css.hex) ?? "") }
    private func commit() {
        let t = text.trimmingCharacters(in: .whitespaces)
        if t.isEmpty { return }
        if Css.nsColor(t.hasPrefix("#") ? t : "#" + t) != nil { onChange(t.hasPrefix("#") ? t : "#" + t) } else { sync() }
    }
}

/// A row of equal segments for a short list of choices.
struct Segments: View {
    let options: [(String, String)]
    let current: String
    let onPick: (String) -> Void
    var body: some View {
        HStack(spacing: 1) {
            ForEach(options, id: \.0) { value, title in
                Button { onPick(value) } label: {
                    Text(title).font(.system(size: 11, weight: .medium)).frame(maxWidth: .infinity).frame(height: 22)
                        .foregroundStyle(current == value ? T.ink : T.muted)
                        .background(RoundedRectangle(cornerRadius: 4).fill(current == value ? T.panel3 : Color.clear))
                }.buttonStyle(.plain)
            }
        }
        .padding(2).background(RoundedRectangle(cornerRadius: 6).fill(T.field)).overlay(RoundedRectangle(cornerRadius: 6).stroke(T.line))
    }
}

struct PanelSection<C: View>: View {
    let title: String
    @ViewBuilder var content: C
    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            Text(title).font(.system(size: 11, weight: .semibold)).foregroundStyle(T.muted).textCase(.uppercase)
            content
        }
        .padding(.horizontal, 12).padding(.vertical, 12)
        .frame(maxWidth: .infinity, alignment: .leading)
        .overlay(alignment: .bottom) { Rectangle().fill(T.line).frame(height: 1) }
    }
}
