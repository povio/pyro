import SwiftUI

/// The app's design tokens, read from its CSS: edit one and every use changes live.
struct TokensTab: View {
    @ObservedObject var model: StudioModel
    @State private var scope: [String: TokenScope] = [:]
    private let order = ["Colors", "Typography", "Spacing", "Radius", "Sizing", "Effects", "Other"]

    var body: some View {
        let groups = Dictionary(grouping: model.tokens, by: \.group)
        if model.tokens.isEmpty {
            VStack(spacing: 6) {
                Text("No design tokens found").font(.system(size: 13, weight: .medium)).foregroundStyle(T.muted)
                Text("Tokens are custom properties declared on :root, .dark or in a Tailwind @theme.").font(T.xs).foregroundStyle(T.faint).multilineTextAlignment(.center)
            }.padding(24).frame(maxWidth: .infinity, maxHeight: .infinity)
        } else {
            ScrollView {
                LazyVStack(alignment: .leading, spacing: 0) {
                    ForEach(order, id: \.self) { g in
                        if let items = groups[g] {
                            Text("\(g) · \(items.count)").font(.system(size: 11, weight: .semibold)).foregroundStyle(T.muted).textCase(.uppercase)
                                .padding(.horizontal, 12).padding(.top, 14).padding(.bottom, 6)
                            ForEach(sorted(items), id: \.name) { row($0) }
                        }
                    }
                }
            }
        }
    }

    private func rank(_ t: TokenInfo) -> Int { (t.new != nil ? 1_000_000 : 0) + Int(t.usage) }
    private func sorted(_ items: [TokenInfo]) -> [TokenInfo] { items.sorted { rank($0) > rank($1) } }

    private func row(_ t: TokenInfo) -> some View {
        let changed = t.new != nil
        let isColor = t.group == "Colors"
        let change = model.pending.first { $0.kind == "token" && $0.property == t.name }
        return VStack(alignment: .leading, spacing: 3) {
            HStack(spacing: 8) {
                if isColor {
                    RoundedRectangle(cornerRadius: 4).fill(t.resolved.flatMap(Css.nsColor).map { Color(nsColor: $0) } ?? Color.clear).frame(width: 18, height: 18)
                        .overlay(RoundedRectangle(cornerRadius: 4).stroke(T.lineStrong))
                }
                Text(String(t.name.dropFirst(2))).font(.system(size: 11.5, design: .monospaced)).foregroundStyle(changed ? T.accentInk : T.ink).lineLimit(1).truncationMode(.middle)
                Spacer(minLength: 4)
                if t.usage > 0 { Text("\(t.usage)").font(.system(size: 10, weight: .medium, design: .monospaced)).foregroundStyle(T.muted).padding(.horizontal, 5).frame(height: 16).background(Capsule().fill(T.panel3)).help("\(t.usage) rules use this token") }
                if let c = change { Button { model.editRevert(c.id) } label: { Image(systemName: "arrow.uturn.backward.circle").font(.system(size: 12)) }.buttonStyle(.plain).foregroundStyle(T.muted).help("Revert \(t.name)") }
            }
            HStack(spacing: 6) {
                TokenValue(token: t, isColor: isColor, scope: scope[t.name] ?? .both) { v in model.editToken(t.name, v, scope: scope[t.name] ?? .both) }
                if isColor && (t.dark != nil || t.value.hasPrefix("light-dark(")) {
                    Menu {
                        Button("Both") { scope[t.name] = .both }
                        Button("Light") { scope[t.name] = .light }
                        Button("Dark") { scope[t.name] = .dark }
                    } label: { Text(label(scope[t.name] ?? .both)).font(.system(size: 10.5)).foregroundStyle(T.muted).padding(.horizontal, 6).frame(height: 24).background(RoundedRectangle(cornerRadius: 5).fill(T.panel2)) }
                        .menuStyle(.borderlessButton).menuIndicator(.hidden).frame(width: 52)
                }
            }
            if let o = t.old, let n = t.new {
                HStack(spacing: 4) { Text(o).foregroundStyle(T.faint).strikethrough(); Text("→").foregroundStyle(T.faint); Text(n).foregroundStyle(T.okInk) }
                    .font(.system(size: 10.5, design: .monospaced)).lineLimit(1).truncationMode(.middle)
            } else if let r = t.resolved, r != t.value {
                Text("= \(r)").font(.system(size: 10.5, design: .monospaced)).foregroundStyle(T.faint).lineLimit(1)
            }
            if let f = t.file {
                Button { model.openInEditor(file: f, line: t.line) } label: {
                    Text("\(model.shortPath(f))\(t.line.map { ":\($0)" } ?? "")").font(.system(size: 10, design: .monospaced)).foregroundStyle(T.blueInk).lineLimit(1).truncationMode(.head)
                }.buttonStyle(.plain)
            }
        }
        .padding(.horizontal, 12).padding(.vertical, 7)
        .background(changed ? T.accentSoft.opacity(0.5) : Color.clear)
    }

    private func label(_ s: TokenScope) -> String { switch s { case .both: "Both"; case .light: "Light"; case .dark: "Dark" } }
}

/// A token's value: a field to type in, and for colours a well.
struct TokenValue: View {
    let token: TokenInfo
    let isColor: Bool
    let scope: TokenScope
    let onChange: (String) -> Void
    @State private var text = ""
    @FocusState private var focused: Bool
    private var current: String { token.new ?? token.value }

    var body: some View {
        HStack(spacing: 6) {
            if isColor {
                ColorPicker("", selection: Binding(
                    get: { Color(nsColor: token.resolved.flatMap(Css.nsColor) ?? Css.nsColor(token.value) ?? .clear) },
                    set: { onChange(Css.hex(of: NSColor($0))) }
                ), supportsOpacity: true).labelsHidden().frame(width: 28)
            }
            TextField("value", text: $text)
                .textFieldStyle(.plain).font(.system(size: 11.5, design: .monospaced)).foregroundStyle(T.ink)
                .focused($focused)
                .onSubmit { if !text.isEmpty && text != current { onChange(text) } }
                .padding(.horizontal, 6).frame(height: 24)
                .background(RoundedRectangle(cornerRadius: 5).fill(T.field))
                .overlay(RoundedRectangle(cornerRadius: 5).stroke(focused ? T.blue : T.line))
        }
        .onAppear { text = current }
        .onChange(of: current) { if !focused { text = current } }
    }
}
