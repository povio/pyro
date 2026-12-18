import Foundation
import SwiftUI

/// One State being edited: what it stores (`own`, its overrides) and what it inherits (the
/// resolved base). Every change saves soon and builds again.
final class StateDoc: ObservableObject {
    let id: String
    let base: String?
    unowned let controller: StatesController
    @Published var own: [String: Any]
    @Published var inherited: [String: Any]

    init(_ controller: StatesController, id: String) {
        self.controller = controller
        self.id = id
        let own = controller.stored(id)
        self.own = own
        let base = own["base"] as? String
        self.base = base
        self.inherited = base.map { controller.resolved($0) } ?? [:]
    }

    // MARK: Paths

    func get(_ path: [String]) -> Any? { Self.value(own, path) }
    func inh(_ path: [String]) -> Any? { Self.value(inherited, path) }
    func has(_ path: [String]) -> Bool { get(path) != nil }

    static func value(_ d: [String: Any], _ path: [String]) -> Any? {
        var cur: Any? = d
        for k in path { cur = (cur as? [String: Any])?[k] }
        if cur is NSNull { return cur }
        return cur
    }

    func set(_ path: [String], _ v: Any?) {
        own = Self.updated(own, path, v)
        commit()
    }

    /// `d` with `path` set (removed when `v` is nil, and its parents left empty with it).
    static func updated(_ d: [String: Any], _ path: [String], _ v: Any?) -> [String: Any] {
        var d = d
        guard let k = path.first else { return d }
        if path.count == 1 {
            if let v { d[k] = v } else { d[k] = nil }
        } else {
            let child = updated(d[k] as? [String: Any] ?? [:], Array(path.dropFirst()), v)
            d[k] = child.isEmpty ? nil : child
        }
        return d
    }

    func commit() { controller.save(id, own) }

    // MARK: Lists and maps

    var mocks: [[String: Any]] {
        get { own["network"] as? [[String: Any]] ?? [] }
        set { set(["network"], newValue.isEmpty ? nil : newValue) }
    }
    var steps: [[String: Any]] {
        get { own["steps"] as? [[String: Any]] ?? [] }
        set { set(["steps"], newValue.isEmpty ? nil : newValue) }
    }
    var cookies: [[String: Any]] {
        get { Self.value(own, ["storage", "cookies"]) as? [[String: Any]] ?? [] }
        set { set(["storage", "cookies"], newValue.isEmpty ? nil : newValue) }
    }
    var dialogs: [[String: Any]] {
        get { Self.value(own, ["ui", "dialogs"]) as? [[String: Any]] ?? [] }
        set { set(["ui", "dialogs"], newValue.isEmpty ? nil : newValue) }
    }

    static func mockKey(_ m: [String: Any]) -> String {
        let match = m["match"] as? [String: Any] ?? [:]
        let method = (match["method"] as? String)?.uppercased() ?? "*"
        return "\(method) \(match["url"] as? String ?? "")\((match["regex"] as? Bool) == true ? " (regex)" : "")"
    }

    func describe(mock m: [String: Any]) -> String {
        if (m["off"] as? Bool) == true { return "\(Self.mockKey(m)) → off" }
        if let f = m["fail"] as? String { return "\(Self.mockKey(m)) → fails (\(f))" }
        if m["hold"] != nil { return "\(Self.mockKey(m)) → held" }
        let r = m["respond"] as? [String: Any]
        let status = (r?["status"] as? NSNumber)?.intValue
        return "\(Self.mockKey(m)) → \(status.map(String.init) ?? "real server")"
    }

    // MARK: Text of values

    static func text(_ v: Any?) -> String {
        switch v {
        case let s as String: return s
        case let n as NSNumber:
            if CFGetTypeID(n) == CFBooleanGetTypeID() { return n.boolValue ? "true" : "false" }
            return n.doubleValue == n.doubleValue.rounded() ? "\(n.intValue)" : "\(n.doubleValue)"
        case let a as [Any]: return a.map { text($0) }.joined(separator: ", ")
        case let d as [String: Any]:
            if let data = try? JSONSerialization.data(withJSONObject: d, options: [.sortedKeys, .withoutEscapingSlashes]) { return String(data: data, encoding: .utf8) ?? "" }
            return ""
        default: return ""
        }
    }

    static func jsonText(_ v: Any?) -> String {
        guard let v, JSONSerialization.isValidJSONObject(v) || v is String || v is NSNumber,
              let data = try? JSONSerialization.data(withJSONObject: v, options: [.sortedKeys, .withoutEscapingSlashes, .fragmentsAllowed]) else { return "" }
        return String(data: data, encoding: .utf8) ?? ""
    }
}
