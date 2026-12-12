import SwiftUI

/// The small Markdown an agent writes: paragraphs, headings, lists, fenced code, and bold, italic, code and links inside a line.
/// Block structure is read here line by line; the inside of a line goes through `AttributedString(markdown:)`.
enum MDBlock: Identifiable {
    case paragraph(Int, AttributedString)
    case heading(Int, Int, AttributedString)
    case bullet(Int, String, AttributedString)
    case code(Int, String, String)
    var id: Int { switch self { case .paragraph(let i, _), .heading(let i, _, _), .bullet(let i, _, _), .code(let i, _, _): i } }
}

func inlineMarkdown(_ s: String) -> AttributedString {
    var o = AttributedString.MarkdownParsingOptions()
    o.interpretedSyntax = .inlineOnlyPreservingWhitespace
    o.failurePolicy = .returnPartiallyParsedIfPossible
    return (try? AttributedString(markdown: s, options: o)) ?? AttributedString(s)
}

func parseMarkdown(_ text: String) -> [MDBlock] {
    var blocks: [MDBlock] = []
    var para: [String] = []
    var fence: (lang: String, lines: [String])?
    func flush() {
        if !para.isEmpty { blocks.append(.paragraph(blocks.count, inlineMarkdown(para.joined(separator: "\n")))); para = [] }
    }
    for raw in text.components(separatedBy: "\n") {
        let line = raw
        let trimmed = line.trimmingCharacters(in: .whitespaces)
        if var f = fence {
            if trimmed.hasPrefix("```") { blocks.append(.code(blocks.count, f.lang, f.lines.joined(separator: "\n"))); fence = nil }
            else { f.lines.append(line); fence = f }
            continue
        }
        if trimmed.hasPrefix("```") { flush(); fence = (String(trimmed.dropFirst(3)).trimmingCharacters(in: .whitespaces), []); continue }
        if trimmed.isEmpty { flush(); continue }
        if let h = trimmed.range(of: #"^#{1,6} "#, options: .regularExpression) {
            flush()
            blocks.append(.heading(blocks.count, trimmed.distance(from: trimmed.startIndex, to: h.upperBound) - 1, inlineMarkdown(String(trimmed[h.upperBound...]))))
            continue
        }
        if let m = trimmed.range(of: #"^([-*+]|\d+[.)]) "#, options: .regularExpression) {
            flush()
            let marker = String(trimmed[m]).trimmingCharacters(in: .whitespaces)
            let isNumber = marker.first?.isNumber == true
            blocks.append(.bullet(blocks.count, isNumber ? marker : "•", inlineMarkdown(String(trimmed[m.upperBound...]))))
            continue
        }
        para.append(line)
    }
    if let f = fence { blocks.append(.code(blocks.count, f.lang, f.lines.joined(separator: "\n"))) }
    flush()
    return blocks
}

/// Assistant text. Parsed again only when its text changes, and only this row is affected.
struct MarkdownText: View {
    let text: String
    var body: some View {
        let blocks = parseMarkdown(text)
        VStack(alignment: .leading, spacing: 8) {
            ForEach(blocks) { b in
                switch b {
                case .paragraph(_, let a): Text(a).font(T.sm).fixedSize(horizontal: false, vertical: true)
                case .heading(_, let level, let a): Text(a).font(.system(size: level <= 1 ? 16 : 14, weight: .semibold)).fixedSize(horizontal: false, vertical: true)
                case .bullet(_, let marker, let a):
                    HStack(alignment: .firstTextBaseline, spacing: 6) {
                        Text(marker).font(T.sm).foregroundStyle(T.muted).frame(minWidth: 14, alignment: .trailing)
                        Text(a).font(T.sm).fixedSize(horizontal: false, vertical: true)
                    }.padding(.leading, 6)
                case .code(_, let lang, let code):
                    VStack(alignment: .leading, spacing: 0) {
                        if !lang.isEmpty { Text(lang).font(T.xxs).foregroundStyle(T.faint).padding(.horizontal, 10).padding(.top, 6) }
                        Text(code).font(T.mono).foregroundStyle(T.ink).textSelection(.enabled).padding(10).frame(maxWidth: .infinity, alignment: .leading)
                    }
                    .background(RoundedRectangle(cornerRadius: 6).fill(T.field)).overlay(RoundedRectangle(cornerRadius: 6).stroke(T.line))
                }
            }
        }
        .textSelection(.enabled)
        .frame(maxWidth: .infinity, alignment: .leading)
    }
}

/// A unified diff in colour: added lines green, removed red, hunk headers blue. Lazy, so a long diff stays cheap.
struct DiffText: View {
    let text: String
    var maxLines = 4000
    var body: some View {
        let all = text.components(separatedBy: "\n")
        let lines = Array(all.prefix(maxLines))
        VStack(alignment: .leading, spacing: 0) {
            LazyVStack(alignment: .leading, spacing: 0) {
                ForEach(Array(lines.enumerated()), id: \.offset) { _, l in
                    Text(l.isEmpty ? " " : l).font(T.mono).foregroundStyle(ink(l)).frame(maxWidth: .infinity, alignment: .leading)
                        .padding(.horizontal, 8).background(back(l))
                }
            }
            if all.count > maxLines { Text("\(all.count - maxLines) more lines not shown").font(T.xxs).foregroundStyle(T.faint).padding(8) }
        }
        .textSelection(.enabled)
    }
    private func ink(_ l: String) -> Color {
        if l.hasPrefix("+++") || l.hasPrefix("---") || l.hasPrefix("diff ") || l.hasPrefix("index ") { return T.muted }
        if l.hasPrefix("+") { return T.okInk }
        if l.hasPrefix("-") { return T.badInk }
        if l.hasPrefix("@@") { return T.blueInk }
        return T.ink
    }
    private func back(_ l: String) -> Color {
        if l.hasPrefix("+++") || l.hasPrefix("---") { return .clear }
        if l.hasPrefix("+") { return T.okSoft }
        if l.hasPrefix("-") { return T.badSoft }
        return .clear
    }
}
