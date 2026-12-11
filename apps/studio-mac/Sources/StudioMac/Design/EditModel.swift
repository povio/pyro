import AppKit
import Foundation

enum PanelTab: String, CaseIterable, Identifiable {
    case design = "Design", tokens = "Tokens", code = "Code"
    var id: String { rawValue }
}

/// Live editing, from the app's side: every change goes through the core's edit session, which
/// applies it to all frames in one command and keeps undo, redo and the list of pending changes.
extension StudioModel {
    private var editFrame: UInt32 { selectionFrame ?? layersFrame ?? slots.last?.id ?? 0 }

    private func expectPixels() {
        editStart = CACurrentMediaTime()
        editPending = Set(slots.map(\.id))
    }

    private func finish(_ r: Result<EditResult, Error>) {
        switch r {
        case .success(let e):
            editInfo = e
            if e.changes == 0 && viewMode != .after { viewMode = .after; canvas?.showSplit([:]) }
            if viewMode == .split { refreshSplit() }
        case .failure(let e):
            status = "Edit failed: \(e)"
            editStart = nil
        }
        refreshPending()
        scheduleTokens()
    }

    /// Sets a style on every selected element, in every frame. `coalesce` nil: a quick repeat of
    /// the same property (a scrub, a colour drag) joins the previous undo step.
    func editStyle(_ property: String, _ value: String, coalesce: Bool? = nil) {
        guard let studio, !selectedPaths.isEmpty else { return }
        let paths = selectedPaths, frame = editFrame
        let key = "\(property)|\(paths.map(key).joined(separator: ","))"
        let now = CACurrentMediaTime()
        let join = coalesce ?? (lastEdit.map { $0.key == key && now - $0.at < 0.6 } ?? false)
        lastEdit = (key, now)
        expectPixels()
        commands.async { [self] in
            let r = Result { try studio.editStyle(frame: frame, paths: paths, property: property, value: value, coalesce: join) }
            DispatchQueue.main.async { [self] in finish(r) }
        }
    }

    /// Several properties as one undo step.
    func editStyles(_ pairs: [(String, String)]) {
        guard let studio, !selectedPaths.isEmpty else { return }
        let paths = selectedPaths, frame = editFrame
        lastEdit = nil
        expectPixels()
        commands.async { [self] in
            let r = Result { try studio.editStyles(frame: frame, paths: paths, properties: pairs.map(\.0), values: pairs.map(\.1), coalesce: false) }
            DispatchQueue.main.async { [self] in finish(r) }
        }
    }

    func editClass(add: [String], remove: [String]) {
        guard let studio, !selectedPaths.isEmpty else { return }
        let paths = selectedPaths, frame = editFrame
        expectPixels()
        commands.async { [self] in
            let r = Result { try studio.editClass(frame: frame, paths: paths, add: add, remove: remove, coalesce: false) }
            DispatchQueue.main.async { [self] in finish(r) }
        }
    }

    func editToken(_ name: String, _ value: String, scope: TokenScope = .both, coalesce: Bool? = nil) {
        guard let studio else { return }
        let now = CACurrentMediaTime()
        let k = "token|\(name)|\(scope)"
        let join = coalesce ?? (lastEdit.map { $0.key == k && now - $0.at < 0.6 } ?? false)
        lastEdit = (k, now)
        expectPixels()
        commands.async { [self] in
            let r = Result { try studio.editToken(name: name, value: value, scopeOf: scope, coalesce: join) }
            DispatchQueue.main.async { [self] in finish(r) }
        }
    }

    func editUndo() { run { try $0.editUndo() } }
    func editRedo() { run { try $0.editRedo() } }
    func editRevert(_ id: UInt64) { run { try $0.editRevert(id: id) } }
    func editClearAll() { run { try $0.editClear() } }

    private func run(_ body: @escaping (Studio) throws -> EditResult) {
        guard let studio else { return }
        expectPixels()
        commands.async { [self] in
            let r = Result { try body(studio) }
            DispatchQueue.main.async { [self] in finish(r) }
        }
    }

    func setViewMode(_ mode: ViewMode) {
        guard let studio else { return }
        viewMode = mode
        expectPixels()
        commands.async { [self] in
            let r = Result { try studio.editView(mode: mode) }
            DispatchQueue.main.async { [self] in
                if mode == .split { refreshSplit() } else { canvas?.showSplit([:]) }
                finish(r)
            }
        }
    }

    /// Split: each frame's pixels from before the first edit, drawn over the left half.
    func refreshSplit() {
        guard let studio else { return }
        commands.async { [self] in
            let before = studio.editBefore()
            DispatchQueue.main.async { [self] in
                var surfaces: [UInt32: IOSurfaceRef] = [:]
                for b in before {
                    if let raw = UnsafeRawPointer(bitPattern: UInt(b.surface)) { surfaces[b.frame] = Unmanaged<IOSurfaceRef>.fromOpaque(raw).takeUnretainedValue() }
                }
                canvas?.showSplit(surfaces)
            }
        }
    }

    func refreshPending() {
        guard let studio else { return }
        commands.async { [self] in
            let p = studio.editPending()
            DispatchQueue.main.async { [self] in pending = p }
        }
    }

    // MARK: Tokens

    func refreshTokens() {
        guard let studio, let frame = layersFrame else { return }
        commands.async { [self] in
            let t = try? studio.editTokens(frame: frame)
            DispatchQueue.main.async { [self] in if let t { tokens = t } }
        }
    }

    /// After a token edit: refetch once the edits stop.
    private func scheduleTokens() {
        guard panelTab == .tokens else { return }
        tokensTick += 1
        let tick = tokensTick
        DispatchQueue.main.asyncAfter(deadline: .now() + 0.35) { [self] in if tick == tokensTick { refreshTokens() } }
    }

    // MARK: Forced states

    func toggleForce(frame: UInt32, _ state: StateForce, active: Bool) {
        guard let studio, let path = selectedPaths.last else { return }
        commands.async { [self] in
            _ = studio.editForce(frame: frame, path: path, state: active ? .none : state)
            let f = studio.editForcing(frame: frame)
            DispatchQueue.main.async { [self] in forcing[frame] = f }
        }
    }

    func toggleDark(frame: UInt32) {
        guard let studio else { return }
        let next: Bool? = forcing[frame]?.dark == true ? nil : true
        commands.async { [self] in
            studio.editDark(frame: frame, dark: next)
            let f = studio.editForcing(frame: frame)
            DispatchQueue.main.async { [self] in forcing[frame] = f; if panelTab == .tokens { refreshTokens() } }
        }
    }

    // MARK: Reload and HMR

    /// After frames change: puts the overrides back on a page that was reloaded or rebuilt.
    func maintainEdits() {
        guard let studio, editInfo.changes > 0 || !forcing.isEmpty else { return }
        commands.async { [self] in
            let again = studio.editMaintain()
            let waiting = studio.editWaiting()
            DispatchQueue.main.async { [self] in
                if !again.isEmpty && viewMode == .split { refreshSplit() }
                if waiting { DispatchQueue.main.asyncAfter(deadline: .now() + 0.35) { [self] in maintainEdits() } }
            }
        }
    }

    /// A frame finished loading (again): its overrides are gone until `maintainEdits` brings them back.
    func editReloaded() {
        maintainEdits()
        if panelTab == .tokens { refreshTokens() }
    }

    // MARK: Values for the panel

    func computed(_ name: String) -> String? { inspection?.computed.first { $0.name == name }?.value }

    func number(_ name: String) -> Double? {
        guard let v = computed(name) else { return nil }
        return Double(v.trimmingCharacters(in: CharacterSet(charactersIn: "px ")))
    }

    /// `--color-panel` when the element's own rule writes `property` as `var(--color-panel)`.
    func tokenOf(_ properties: [String]) -> String? {
        guard let rules = inspection?.rules else { return nil }
        for r in rules {
            for d in r.declarations where properties.contains(d.name) {
                if let range = d.value.range(of: "var(--") {
                    let rest = d.value[range.lowerBound...].dropFirst(4)
                    let name = rest.prefix { $0 != ")" && $0 != "," && $0 != " " }
                    return String(name)
                }
                return nil
            }
        }
        return nil
    }
}

enum Css {
    /// `rgb(r, g, b)` / `rgba(...)` as components 0...1 and alpha.
    static func rgba(_ v: String) -> (r: Double, g: Double, b: Double, a: Double)? {
        let nums = v.split(whereSeparator: { !"0123456789.".contains($0) }).compactMap { Double($0) }
        guard v.hasPrefix("rgb"), nums.count >= 3 else { return nil }
        return (nums[0] / 255, nums[1] / 255, nums[2] / 255, nums.count > 3 ? nums[3] : 1)
    }

    static func hex(_ v: String) -> String? {
        if v.hasPrefix("#") { return v }
        guard let c = rgba(v) else { return nil }
        let h = { (x: Double) in String(format: "%02x", Int((x * 255).rounded())) }
        return "#" + h(c.r) + h(c.g) + h(c.b) + (c.a < 1 ? h(c.a) : "")
    }

    /// `oklch(L C h / a)` as sRGB (what Tailwind v4's palette is written in).
    static func oklch(_ v: String) -> NSColor? {
        guard v.hasPrefix("oklch("), let close = v.lastIndex(of: ")") else { return nil }
        let body = v[v.index(v.startIndex, offsetBy: 6)..<close].replacingOccurrences(of: "none", with: "0")
        let parts = body.split(whereSeparator: { $0 == " " || $0 == "/" || $0 == "," }).map(String.init)
        guard parts.count >= 3 else { return nil }
        func num(_ s: String) -> Double? { s.hasSuffix("%") ? Double(s.dropLast()).map { $0 / 100 } : Double(s) }
        guard let l = num(parts[0]), let c = num(parts[1]), let h = Double(parts[2].replacingOccurrences(of: "deg", with: "")) else { return nil }
        let alpha = parts.count > 3 ? (num(parts[3]) ?? 1) : 1
        let a = c * cos(h * .pi / 180), b = c * sin(h * .pi / 180)
        let l_ = pow(l + 0.3963377774 * a + 0.2158037573 * b, 3), m_ = pow(l - 0.1055613458 * a - 0.0638541728 * b, 3), s_ = pow(l - 0.0894841775 * a - 1.2914855480 * b, 3)
        let lin = [4.0767416621 * l_ - 3.3077115913 * m_ + 0.2309699292 * s_, -1.2684380046 * l_ + 2.6097574011 * m_ - 0.3413193965 * s_, -0.0041960863 * l_ - 0.7034186147 * m_ + 1.7076147010 * s_]
        let g = lin.map { x -> Double in let y = min(1, max(0, x)); return y <= 0.0031308 ? 12.92 * y : 1.055 * pow(y, 1 / 2.4) - 0.055 }
        return NSColor(srgbRed: g[0], green: g[1], blue: g[2], alpha: alpha)
    }

    static func nsColor(_ v: String) -> NSColor? {
        if let c = oklch(v) { return c }
        if let c = rgba(v) { return NSColor(srgbRed: c.r, green: c.g, blue: c.b, alpha: c.a) }
        guard v.hasPrefix("#") else { return nil }
        var h = String(v.dropFirst())
        if h.count == 3 { h = h.map { "\($0)\($0)" }.joined() }
        guard h.count == 6 || h.count == 8, let n = UInt64(h, radix: 16) else { return nil }
        if h.count == 6 { return NSColor(srgbRed: Double((n >> 16) & 255) / 255, green: Double((n >> 8) & 255) / 255, blue: Double(n & 255) / 255, alpha: 1) }
        return NSColor(srgbRed: Double((n >> 24) & 255) / 255, green: Double((n >> 16) & 255) / 255, blue: Double((n >> 8) & 255) / 255, alpha: Double(n & 255) / 255)
    }

    static func hex(of color: NSColor) -> String {
        let c = color.usingColorSpace(.sRGB) ?? color
        let h = { (x: CGFloat) in String(format: "%02x", Int((x * 255).rounded())) }
        return "#" + h(c.redComponent) + h(c.greenComponent) + h(c.blueComponent) + (c.alphaComponent < 0.999 ? h(c.alphaComponent) : "")
    }
}
