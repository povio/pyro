import AppKit
import Foundation

/// An element's text being edited in place on a frame: where it sits (frame px), its font size (frame px) and its text.
struct TextEditTarget: Equatable {
    let frame: UInt32
    let path: [UInt32]
    let rect: CGRect
    let fontSize: CGFloat
    let text: String
    let tag: String
}

/// Double-click a text element in Select mode: an overlay field on the element; Enter writes it through the edit
/// session as `SetText`, Escape drops it. Elements that hold other elements are not text elements here.
extension StudioModel {
    /// Looks for the element under `p` (frame px); calls `done` with the target when it holds only text.
    func textTarget(frame: UInt32, at p: CGPoint, done: @escaping (TextEditTarget?) -> Void) {
        guard let studio else { done(nil); return }
        let lp = toLayout(p, frame)
        commands.async { [self] in
            var target: TextEditTarget?
            if let hit = studio.hitTest(frame: frame, x: lp.x, y: lp.y),
               let layer = (try? studio.layers(frame: frame))?.first(where: { $0.path == hit.path }),
               layer.children == 0 || layer.tag == "button",
               !layer.text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty,
               let rect = studio.rects(frame: frame, paths: [hit.path]).first.flatMap({ $0 }) {
                let size = (try? studio.inspect(frame: frame, path: hit.path))?.computed.first { $0.name == "font-size" }?.value
                let px = size.flatMap { Double($0.trimmingCharacters(in: CharacterSet(charactersIn: "px "))) } ?? 16
                let k = layoutScale(frame)
                target = TextEditTarget(frame: frame, path: hit.path, rect: CGRect(x: rect.x * k, y: rect.y * k, width: rect.width * k, height: rect.height * k), fontSize: CGFloat(px) * k, text: layer.text, tag: layer.tag)
            }
            DispatchQueue.main.async { done(target) }
        }
    }

    /// Writes `text` as the element's text in every frame (the session keeps undo and the change list). Unchanged text writes nothing.
    func commitText(_ t: TextEditTarget, _ text: String) {
        guard let studio, text != t.text else { return }
        lastEdit = nil
        expectPixels()
        commands.async { [self] in
            let r = Result { try studio.editText(frame: t.frame, path: t.path, text: text, coalesce: false) }
            DispatchQueue.main.async { [self] in
                finish(r)
                choose(path: t.path, frame: t.frame, extend: false)
            }
        }
    }
}
