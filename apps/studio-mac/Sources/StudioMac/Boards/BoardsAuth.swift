import AppKit
import AuthenticationServices
import CryptoKit
import Foundation
import Security

/// The sign-in to Povio Boards: OAuth 2.1 with PKCE and dynamic client registration (what the Boards MCP server
/// documents: scopes `boards:read boards:write`, no device flow). The app owns it; the core only gets the bearer token.
enum BoardsOAuth {
    static let defaultServer = "https://boards.povio.dev"
    static let scopes = "boards:read boards:write"
    static let callbackScheme = "pyro-studio"
    static let redirect = "pyro-studio://oauth/callback"

    struct Endpoints { var authorize: URL; var token: URL; var register: URL }

    /// The endpoints from the server origin. `discovered` overrides the conventional paths (the authorization server
    /// metadata at `/.well-known/oauth-authorization-server`, read at sign-in).
    static func endpoints(server: String = defaultServer, discovered: [String: Any]? = nil) -> Endpoints {
        let base = URL(string: server)!
        func pick(_ k: String, _ path: String) -> URL { (discovered?[k] as? String).flatMap(URL.init(string:)) ?? base.appendingPathComponent(path) }
        return Endpoints(authorize: pick("authorization_endpoint", "authorize"), token: pick("token_endpoint", "token"), register: pick("registration_endpoint", "register"))
    }

    static func base64url(_ d: Data) -> String {
        d.base64EncodedString().replacingOccurrences(of: "+", with: "-").replacingOccurrences(of: "/", with: "_").replacingOccurrences(of: "=", with: "")
    }

    static func challenge(for verifier: String) -> String { base64url(Data(SHA256.hash(data: Data(verifier.utf8)))) }

    static func pkce() -> (verifier: String, challenge: String) {
        var bytes = [UInt8](repeating: 0, count: 48)
        _ = SecRandomCopyBytes(kSecRandomDefault, bytes.count, &bytes)
        let v = base64url(Data(bytes))
        return (v, challenge(for: v))
    }

    static func authorizeURL(_ e: Endpoints, clientId: String, challenge: String, state: String) -> URL {
        var c = URLComponents(url: e.authorize, resolvingAgainstBaseURL: false)!
        c.queryItems = [
            .init(name: "response_type", value: "code"), .init(name: "client_id", value: clientId),
            .init(name: "redirect_uri", value: redirect), .init(name: "scope", value: scopes),
            .init(name: "code_challenge", value: challenge), .init(name: "code_challenge_method", value: "S256"), .init(name: "state", value: state),
        ]
        return c.url!
    }

    static func form(_ items: [(String, String)]) -> Data {
        let allowed = CharacterSet.alphanumerics.union(CharacterSet(charactersIn: "-._~"))
        return Data(items.map { "\($0.0)=\($0.1.addingPercentEncoding(withAllowedCharacters: allowed) ?? "")" }.joined(separator: "&").utf8)
    }

    static func tokenRequest(_ e: Endpoints, clientId: String, code: String, verifier: String) -> URLRequest {
        var r = URLRequest(url: e.token)
        r.httpMethod = "POST"
        r.setValue("application/x-www-form-urlencoded", forHTTPHeaderField: "Content-Type")
        r.httpBody = form([("grant_type", "authorization_code"), ("code", code), ("redirect_uri", redirect), ("client_id", clientId), ("code_verifier", verifier)])
        return r
    }

    static func refreshRequest(_ e: Endpoints, clientId: String, refresh: String) -> URLRequest {
        var r = URLRequest(url: e.token)
        r.httpMethod = "POST"
        r.setValue("application/x-www-form-urlencoded", forHTTPHeaderField: "Content-Type")
        r.httpBody = form([("grant_type", "refresh_token"), ("refresh_token", refresh), ("client_id", clientId)])
        return r
    }

    /// The `code` and the `state` of the redirect, or nil when it is not ours.
    static func parseCallback(_ url: URL, expectedState: String) -> String? {
        guard url.scheme == callbackScheme, let items = URLComponents(url: url, resolvingAgainstBaseURL: false)?.queryItems else { return nil }
        guard items.first(where: { $0.name == "state" })?.value == expectedState else { return nil }
        return items.first(where: { $0.name == "code" })?.value
    }

    /// Claims of an `id_token`, when the server sends one (who the person is: Boards' MCP has no whoami).
    static func me(fromIdToken t: String) -> [String: String]? {
        let parts = t.split(separator: ".")
        guard parts.count >= 2 else { return nil }
        var s = String(parts[1]).replacingOccurrences(of: "-", with: "+").replacingOccurrences(of: "_", with: "/")
        while s.count % 4 != 0 { s += "=" }
        guard let d = Data(base64Encoded: s), let o = try? JSONSerialization.jsonObject(with: d) as? [String: Any] else { return nil }
        return ["id": o["sub"] as? String ?? "", "name": o["name"] as? String ?? (o["email"] as? String ?? ""), "email": o["email"] as? String ?? ""]
    }

    private static func send(_ r: URLRequest) async throws -> [String: Any] {
        let (d, resp) = try await URLSession.shared.data(for: r)
        let o = (try? JSONSerialization.jsonObject(with: d) as? [String: Any]) ?? [:]
        if let h = resp as? HTTPURLResponse, h.statusCode >= 400 { throw NSError(domain: "BoardsOAuth", code: h.statusCode, userInfo: [NSLocalizedDescriptionKey: o["error_description"] as? String ?? o["error"] as? String ?? "Boards answered \(h.statusCode)."]) }
        return o
    }

    /// The whole sign-in (never run by the tests): discovery, client registration, the browser sheet, the code exchange.
    @MainActor
    static func signIn(server: String = defaultServer, presenter: ASWebAuthenticationPresentationContextProviding, store: BoardsTokenStore) async throws {
        var meta: [String: Any]?
        if let u = URL(string: server + "/.well-known/oauth-authorization-server") { meta = try? await send(URLRequest(url: u)) }
        let e = endpoints(server: server, discovered: meta)
        var clientId = store.clientId
        if clientId == nil {
            var r = URLRequest(url: e.register)
            r.httpMethod = "POST"
            r.setValue("application/json", forHTTPHeaderField: "Content-Type")
            r.httpBody = Data(jsonText(["client_name": "Pyro Studio", "redirect_uris": [redirect], "grant_types": ["authorization_code", "refresh_token"], "response_types": ["code"], "token_endpoint_auth_method": "none", "scope": scopes]).utf8)
            clientId = (try await send(r))["client_id"] as? String
        }
        guard let clientId else { throw NSError(domain: "BoardsOAuth", code: 1, userInfo: [NSLocalizedDescriptionKey: "Boards did not register Studio as a client."]) }
        let (verifier, challenge) = pkce()
        let state = base64url(Data((0..<16).map { _ in UInt8.random(in: 0...255) }))
        let url = authorizeURL(e, clientId: clientId, challenge: challenge, state: state)
        let callback: URL = try await withCheckedThrowingContinuation { cont in
            let s = ASWebAuthenticationSession(url: url, callbackURLScheme: callbackScheme) { u, err in
                if let u { cont.resume(returning: u) } else { cont.resume(throwing: err ?? NSError(domain: "BoardsOAuth", code: 2)) }
            }
            s.presentationContextProvider = presenter
            if !s.start() { cont.resume(throwing: NSError(domain: "BoardsOAuth", code: 3, userInfo: [NSLocalizedDescriptionKey: "The sign-in sheet could not open."])) }
        }
        guard let code = parseCallback(callback, expectedState: state) else { throw NSError(domain: "BoardsOAuth", code: 4, userInfo: [NSLocalizedDescriptionKey: "The sign-in answer was not for this request."]) }
        let t = try await send(tokenRequest(e, clientId: clientId, code: code, verifier: verifier))
        guard let access = t["access_token"] as? String else { throw NSError(domain: "BoardsOAuth", code: 5, userInfo: [NSLocalizedDescriptionKey: "Boards sent no token."]) }
        var saved = BoardsTokenStore.Saved(access: access, refresh: t["refresh_token"] as? String, expiresAt: Date().addingTimeInterval((t["expires_in"] as? Double) ?? 3600), clientId: clientId, server: server, me: store.saved?.me)
        if let id = t["id_token"] as? String, let me = me(fromIdToken: id) { saved.me = me }
        store.save(saved)
    }
}

/// Where the token lives: the macOS Keychain (`kSecClassGenericPassword`). Tests set `fixed` and never touch it.
final class BoardsTokenStore: BoardsTokens, @unchecked Sendable {
    struct Saved: Codable { var access: String; var refresh: String?; var expiresAt: Date; var clientId: String?; var server: String; var me: [String: String]? }
    static let service = "dev.povio.pyro-studio.boards"
    private let lock = NSLock()
    private var cached: Saved?
    /// A fixed token for tests and for `PYRO_BOARDS_TOKEN`; the Keychain is not read or written while it is set.
    var fixed: String?

    init(fixed: String? = nil) { self.fixed = fixed; cached = fixed == nil && ProcessInfo.processInfo.environment["PYRO_STUDIO_NO_BOARDS"] != "1" ? Self.read() : nil }

    var saved: Saved? { lock.lock(); defer { lock.unlock() }; return cached }
    var clientId: String? { saved?.clientId }
    var signedIn: Bool { fixed != nil || saved != nil }

    func token() -> String? {
        if let fixed { return fixed }
        guard var s = saved else { return nil }
        if s.expiresAt.timeIntervalSinceNow < 60, let refresh = s.refresh, let cid = s.clientId {
            let e = BoardsOAuth.endpoints(server: s.server)
            let sem = DispatchSemaphore(value: 0)
            var out: [String: Any]?
            URLSession.shared.dataTask(with: BoardsOAuth.refreshRequest(e, clientId: cid, refresh: refresh)) { d, _, _ in
                out = d.flatMap { try? JSONSerialization.jsonObject(with: $0) as? [String: Any] }
                sem.signal()
            }.resume()
            _ = sem.wait(timeout: .now() + 15)
            if let a = out?["access_token"] as? String {
                s.access = a
                s.refresh = out?["refresh_token"] as? String ?? refresh
                s.expiresAt = Date().addingTimeInterval((out?["expires_in"] as? Double) ?? 3600)
                save(s)
            }
        }
        return s.access
    }

    func save(_ s: Saved) {
        lock.lock(); cached = s; lock.unlock()
        guard fixed == nil, ProcessInfo.processInfo.environment["PYRO_STUDIO_NO_BOARDS"] != "1", let data = try? JSONEncoder().encode(s) else { return }
        let q: [String: Any] = [kSecClass as String: kSecClassGenericPassword, kSecAttrService as String: Self.service, kSecAttrAccount as String: "boards"]
        SecItemDelete(q as CFDictionary)
        var add = q
        add[kSecValueData as String] = data
        SecItemAdd(add as CFDictionary, nil)
    }

    func signOut() {
        lock.lock(); cached = nil; lock.unlock()
        guard fixed == nil else { return }
        SecItemDelete([kSecClass as String: kSecClassGenericPassword, kSecAttrService as String: Self.service, kSecAttrAccount as String: "boards"] as CFDictionary)
    }

    private static func read() -> Saved? {
        let q: [String: Any] = [kSecClass as String: kSecClassGenericPassword, kSecAttrService as String: service, kSecAttrAccount as String: "boards", kSecReturnData as String: true, kSecMatchLimit as String: kSecMatchLimitOne]
        var out: CFTypeRef?
        guard SecItemCopyMatching(q as CFDictionary, &out) == errSecSuccess, let d = out as? Data else { return nil }
        return try? JSONDecoder().decode(Saved.self, from: d)
    }
}

final class SignInPresenter: NSObject, ASWebAuthenticationPresentationContextProviding {
    func presentationAnchor(for session: ASWebAuthenticationSession) -> ASPresentationAnchor { NSApp.keyWindow ?? NSApp.windows.first ?? ASPresentationAnchor() }
}
