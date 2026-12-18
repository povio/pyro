import SwiftUI

/// The prototype's dark tokens (apps/studio/src/index.css), as colours.
enum T {
    static func hex(_ v: UInt32, _ a: Double = 1) -> Color {
        Color(.sRGB, red: Double((v >> 16) & 255) / 255, green: Double((v >> 8) & 255) / 255, blue: Double(v & 255) / 255, opacity: a)
    }
    static let bg = hex(0x121316)
    static let canvas = hex(0x0d0e10)
    static let panel = hex(0x1b1c20)
    static let panel2 = hex(0x232429)
    static let panel3 = hex(0x2c2e34)
    static let field = hex(0x151619)
    static let line = hex(0x2e3036)
    static let lineStrong = hex(0x40434b)
    static let hover = hex(0xe9eaee, 0.07)
    static let press = hex(0xe9eaee, 0.12)
    static let ink = hex(0xe9eaee)
    static let muted = hex(0x9a9fab)
    static let faint = hex(0x6d727d)
    static let accent = hex(0xff5a1f)
    static let accentInk = hex(0xff8f66)
    static let accentSoft = hex(0x3a2116)
    static let accentLine = hex(0x6b3620)
    static let blue = hex(0x2f6bff)
    static let blueInk = hex(0x86abff)
    static let blueSoft = hex(0x18254a)
    static let blueLine = hex(0x2b407c)
    static let ok = hex(0x1f9d55)
    static let okInk = hex(0x4cc98a)
    static let okSoft = hex(0x15301f)
    static let okLine = hex(0x24553a)
    static let warn = hex(0xb7791f)
    static let warnInk = hex(0xe0aa4c)
    static let warnSoft = hex(0x33270f)
    static let warnLine = hex(0x5c4518)
    static let bad = hex(0xd8432f)
    static let badInk = hex(0xff8371)
    static let badSoft = hex(0x3a1a16)
    static let badLine = hex(0x6b2b23)
    static let violetInk = hex(0xb69cff)

    static let sm = Font.system(size: 13)
    static let xs = Font.system(size: 12)
    static let xxs = Font.system(size: 11)
    static let mono = Font.system(size: 11.5, design: .monospaced)
}

enum Tone { case neutral, ok, warn, bad, info, accent
    var ink: Color { switch self { case .neutral: T.muted; case .ok: T.okInk; case .warn: T.warnInk; case .bad: T.badInk; case .info: T.blueInk; case .accent: T.accentInk } }
    var soft: Color { switch self { case .neutral: T.panel2; case .ok: T.okSoft; case .warn: T.warnSoft; case .bad: T.badSoft; case .info: T.blueSoft; case .accent: T.accentSoft } }
    var line: Color { switch self { case .neutral: T.line; case .ok: T.okLine; case .warn: T.warnLine; case .bad: T.badLine; case .info: T.blueLine; case .accent: T.accentLine } }
}

struct ShellButtonStyle: ButtonStyle {
    enum Kind { case normal, primary, ghost, danger }
    var kind: Kind = .normal
    var small = false
    @Environment(\.isEnabled) private var enabled
    func makeBody(configuration: Configuration) -> some View {
        let bg: Color = switch kind {
        case .primary: configuration.isPressed ? T.accent.opacity(0.8) : T.accent
        case .danger: configuration.isPressed ? T.bad.opacity(0.8) : T.bad
        case .ghost: configuration.isPressed ? T.press : Color.clear
        case .normal: configuration.isPressed ? T.panel3 : T.panel2
        }
        let fg: Color = (kind == .primary || kind == .danger) ? .white : T.ink
        configuration.label
            .font(.system(size: small ? 12 : 13, weight: .medium))
            .foregroundStyle(fg)
            .padding(.horizontal, small ? 8 : 10)
            .frame(height: small ? 22 : 28)
            .background(RoundedRectangle(cornerRadius: 6).fill(bg))
            .overlay(RoundedRectangle(cornerRadius: 6).stroke(kind == .normal ? T.line : Color.clear))
            .opacity(enabled ? 1 : 0.4)
            .contentShape(Rectangle())
    }
}

extension ButtonStyle where Self == ShellButtonStyle {
    static var shell: ShellButtonStyle { .init() }
    static var shellPrimary: ShellButtonStyle { .init(kind: .primary) }
    static var shellGhost: ShellButtonStyle { .init(kind: .ghost) }
    static var shellDanger: ShellButtonStyle { .init(kind: .danger) }
    static var shellSmall: ShellButtonStyle { .init(small: true) }
}

struct Pill: View {
    let text: String
    var tone: Tone = .neutral
    var mono = false
    var icon: String?
    var body: some View {
        HStack(spacing: 4) {
            if let icon { Image(systemName: icon).font(.system(size: 10)) }
            Text(text).font(mono ? T.mono : T.xxs).lineLimit(1).truncationMode(.middle)
        }
        .foregroundStyle(tone.ink)
        .padding(.horizontal, 7).frame(height: 20)
        .background(Capsule().fill(tone == .neutral ? T.panel : tone.soft))
        .overlay(Capsule().stroke(tone.line))
    }
}

struct Dot: View {
    var tone: Tone
    var body: some View { Circle().fill(tone.ink).frame(width: 7, height: 7) }
}

/// A modal's frame: title, body, buttons on the right.
struct DialogFrame<Content: View, Buttons: View>: View {
    let title: String
    var width: CGFloat = 440
    @ViewBuilder var content: Content
    @ViewBuilder var buttons: Buttons
    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            Text(title).font(.system(size: 15, weight: .semibold)).padding(.horizontal, 16).padding(.vertical, 14)
            Divider().overlay(T.line)
            VStack(alignment: .leading, spacing: 12) { content }.padding(16)
            Divider().overlay(T.line)
            HStack(spacing: 8) { Spacer(); buttons }.padding(.horizontal, 16).padding(.vertical, 10).background(T.panel2)
        }
        .frame(width: width)
        .background(T.panel)
        .preferredColorScheme(.dark)
    }
}

struct FieldLabel: View {
    let text: String
    var body: some View { Text(text).font(.system(size: 12, weight: .medium)).foregroundStyle(T.muted) }
}

struct ShellTextField: View {
    let placeholder: String
    @Binding var text: String
    var mono = false
    var body: some View {
        TextField(placeholder, text: $text)
            .textFieldStyle(.plain)
            .font(mono ? T.mono : T.sm)
            .padding(.horizontal, 8).frame(height: 28)
            .background(RoundedRectangle(cornerRadius: 6).fill(T.field))
            .overlay(RoundedRectangle(cornerRadius: 6).stroke(T.line))
    }
}
