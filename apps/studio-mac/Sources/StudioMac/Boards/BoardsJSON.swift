import Foundation

/// A loose view of the JSON text the Boards and Build objects of the core return.
struct J: Identifiable {
    let v: Any?
    init(_ v: Any?) { self.v = v }
    init(text: String?) { v = text.flatMap { try? JSONSerialization.jsonObject(with: Data($0.utf8), options: [.fragmentsAllowed]) } }
    subscript(_ k: String) -> J { J((v as? [String: Any])?[k]) }
    subscript(_ i: Int) -> J { let a = v as? [Any] ?? []; return i >= 0 && i < a.count ? J(a[i]) : J(nil) }
    var s: String { v as? String ?? (v as? NSNumber)?.stringValue ?? "" }
    var opt: String? { v as? String }
    var i: Int { (v as? NSNumber)?.intValue ?? 0 }
    var b: Bool { (v as? NSNumber)?.boolValue ?? false }
    var a: [J] { (v as? [Any] ?? []).map { J($0) } }
    var keys: [String] { Array((v as? [String: Any] ?? [:]).keys).sorted() }
    var isNull: Bool { v == nil || v is NSNull }
    var exists: Bool { !isNull }
    var id: String { v is String || v is NSNumber ? s : "\(text().hashValue)" }
    var raw: Any { v ?? NSNull() }
    /// JSON text of the value. `JSONSerialization` raises an Objective-C exception (which AppKit swallows, abandoning the task that
    /// called it) for a top-level scalar or null, so only containers go through it.
    func text() -> String {
        guard let v, JSONSerialization.isValidJSONObject(v) else { return v is NSNull || v == nil ? "null" : (v as? String).map { "\"\($0)\"" } ?? "\(v!)" }
        return (try? JSONSerialization.data(withJSONObject: v, options: [.sortedKeys])).flatMap { String(data: $0, encoding: .utf8) } ?? "{}"
    }
}

func jsonText(_ o: Any) -> String {
    guard JSONSerialization.isValidJSONObject(o) else { return "{}" }
    return (try? JSONSerialization.data(withJSONObject: o, options: [.sortedKeys])).flatMap { String(data: $0, encoding: .utf8) } ?? "{}"
}

func boardsWords(_ e: Error) -> String {
    if let b = e as? BoardsFfiError, case .Failed(_, let m) = b { return m }
    if let b = e as? BackendFfiError, case .Failed(_, let m) = b { return m }
    return actionWords(e)
}

func boardsCode(_ e: Error) -> String {
    if let b = e as? BoardsFfiError, case .Failed(let c, _) = b { return c }
    if let b = e as? BackendFfiError, case .Failed(let c, _) = b { return c }
    if let a = e as? ActionError, case .Failed(let c, _) = a { return c }
    return ""
}
