import Foundation

/// One transcript row of assistant text: a paragraph, a list, or a (piece of a) code block. An assistant message is a run of
/// these, so the lazy transcript always holds many modest rows and never one huge text layout. Only the last block of a message
/// changes while it streams; finished blocks never change again.
@MainActor
final class TBlock: ObservableObject, Identifiable {
    nonisolated let id: String
    let owner: String
    let run: String
    /// Markdown source of this block.
    @Published var text = ""
    /// The message is still being written and this is its last block.
    @Published var streaming = true
    init(id: String, owner: String, run: String) { self.id = id; self.owner = owner; self.run = run }
}

/// Cuts streamed assistant text into blocks as it arrives, in time proportional to the new text and the block being written.
/// Blank lines end a paragraph; a list stays together; a fenced code block stays together (cut after `maxCodeLines`, each piece
/// fenced again); a paragraph with no breaks is cut near `maxChars` at a space.
struct BlockSplitter {
    enum Kind { case para, list, code }
    static let maxChars = 1200
    static let maxLines = 40
    static let maxCodeLines = 80

    private var lines: [String] = []
    private var chars = 0
    private var kind = Kind.para
    private var fence = ""
    private var partial = ""

    /// The text of the block being written (what is not yet emitted).
    var live: String {
        var l = lines
        if !partial.isEmpty { l.append(partial) }
        return l.joined(separator: "\n")
    }

    mutating func feed(_ s: String, emit: (String) -> Void) {
        partial += s
        while let nl = partial.firstIndex(of: "\n") {
            let line = String(partial[..<nl])
            partial.removeSubrange(...nl)
            take(line, emit)
        }
        capPartial(emit)
    }

    /// The text is complete: whatever is left becomes a block.
    mutating func finish(emit: (String) -> Void) {
        if !partial.isEmpty { let p = partial; partial = ""; take(p, emit) }
        flush(emit)
    }

    private mutating func flush(_ emit: (String) -> Void) {
        if !lines.isEmpty { emit(lines.joined(separator: "\n")) }
        lines = []; chars = 0; kind = .para; fence = ""
    }

    private mutating func add(_ line: String, _ emit: (String) -> Void) {
        lines.append(line); chars += line.count + 1
        if kind != .code, chars > Self.maxChars || lines.count > Self.maxLines { flush(emit) }
    }

    private mutating func take(_ line: String, _ emit: (String) -> Void) {
        let t = line.trimmingCharacters(in: .whitespaces)
        if kind == .code {
            lines.append(line)
            if t.hasPrefix("```") { flush(emit) }
            else if lines.count >= Self.maxCodeLines {
                emit(lines.joined(separator: "\n") + "\n```")
                lines = [fence]
            }
            return
        }
        if t.hasPrefix("```") { flush(emit); kind = .code; fence = line; lines = [line]; return }
        if t.isEmpty { flush(emit); return }
        if t.range(of: #"^#{1,6} "#, options: .regularExpression) != nil { flush(emit); emit(line); return }
        let isItem = t.range(of: #"^([-*+]|\d+[.)]) "#, options: .regularExpression) != nil
        if isItem {
            if kind != .list { flush(emit); kind = .list }
        } else if kind == .list, !line.hasPrefix(" ") {
            flush(emit)
        }
        add(line, emit)
    }

    /// A long stretch of text with no line break is cut at a space.
    private mutating func capPartial(_ emit: (String) -> Void) {
        while kind != .code, partial.count > Self.maxChars {
            let head = partial.prefix(Self.maxChars)
            let cut = head.lastIndex(of: " ").map { head.distance(from: head.startIndex, to: $0) + 1 } ?? Self.maxChars
            let piece = String(partial.prefix(cut))
            partial.removeFirst(cut)
            take(piece, emit)
            flush(emit)
        }
    }
}
