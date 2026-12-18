import Foundation
import Security
import SwiftUI

/// Where the Robodev token lives: the macOS Keychain. The core asks for it on every call, so a signed-out app returns nil and
/// the core never falls back to the Robodev CLI's own credential file. `fixed` is for tests and for `PYRO_ROBODEV_TOKEN`.
final class RobodevTokenStore: TokenProvider, @unchecked Sendable {
    static let service = "dev.povio.pyro-studio.robodev"
    private let lock = NSLock()
    private var cached: String?
    var fixed: String?

    init(fixed: String? = nil) {
        self.fixed = fixed
        cached = fixed == nil ? Self.read() : nil
    }

    func token() -> String? {
        if let fixed { return fixed }
        lock.lock(); defer { lock.unlock() }
        return cached
    }

    var signedIn: Bool { token() != nil }

    func save(_ t: String) {
        let t = t.trimmingCharacters(in: .whitespacesAndNewlines)
        lock.lock(); cached = t.isEmpty ? nil : t; lock.unlock()
        guard fixed == nil else { return }
        let q: [String: Any] = [kSecClass as String: kSecClassGenericPassword, kSecAttrService as String: Self.service, kSecAttrAccount as String: "robodev"]
        SecItemDelete(q as CFDictionary)
        guard !t.isEmpty else { return }
        var add = q
        add[kSecValueData as String] = Data(t.utf8)
        SecItemAdd(add as CFDictionary, nil)
    }

    func signOut() { save("") }

    private static func read() -> String? {
        let q: [String: Any] = [kSecClass as String: kSecClassGenericPassword, kSecAttrService as String: service, kSecAttrAccount as String: "robodev", kSecReturnData as String: true, kSecMatchLimit as String: kSecMatchLimitOne]
        var out: CFTypeRef?
        guard SecItemCopyMatching(q as CFDictionary, &out) == errSecSuccess, let d = out as? Data else { return nil }
        return String(data: d, encoding: .utf8)
    }
}

/// "Paste a token": the simple sign-in. Reusing the Robodev CLI's login can come later.
struct PasteTokenSheet: View {
    @ObservedObject var model: BackendModel
    @State private var token = ""
    var body: some View {
        DialogFrame(title: "Sign in to Robodev", content: {
            Text("Paste a Robodev API token. Studio keeps it in your Keychain and sends it only to Robodev.").font(T.sm).foregroundStyle(T.muted)
            SecureField("Token", text: $token).textFieldStyle(.plain).font(T.mono).padding(.horizontal, 8).frame(height: 28)
                .background(RoundedRectangle(cornerRadius: 6).fill(T.field)).overlay(RoundedRectangle(cornerRadius: 6).stroke(T.line))
            Text("Later, Studio can reuse the login of the Robodev command line tool. It does not read that file today.").font(T.xs).foregroundStyle(T.faint)
        }, buttons: {
            Button("Cancel") { model.showToken = false }.buttonStyle(.shell)
            Button("Save token") { model.tokens.save(token); model.signedIn = model.tokens.signedIn; model.showToken = false; Task { await model.refreshAll() } }.buttonStyle(.shellPrimary).disabled(token.trimmingCharacters(in: .whitespaces).isEmpty)
        })
    }
}
