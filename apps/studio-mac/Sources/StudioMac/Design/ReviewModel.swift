import AppKit
import IOSurface
import SwiftUI

/// What changed in one frame between the page before the edits and now.
struct FrameDiff: Identifiable {
    var id: UInt32 { frame }
    let frame: UInt32
    let name: String
    let percent: Double
    let changedPixels: UInt64
    /// The changed regions in the frame's CSS px.
    let boxes: [CGRect]
    let sizeChanged: Bool
    let before: Data
    let after: Data
    let diffPNG: Data
}

enum ViewChoice: String, CaseIterable, Identifiable {
    case before = "Before", after = "After", split = "Split", diff = "Diff"
    var id: String { rawValue }
}

extension StudioModel {
    var viewChoice: ViewChoice {
        get { diffOn ? .diff : (viewMode == .before ? .before : viewMode == .split ? .split : .after) }
        set {
            if newValue == .diff {
                if viewMode != .after { setViewMode(.after) }
                diffOn = true
                refreshDiffs()
            } else {
                if diffOn { diffOn = false; canvas?.showDiff([:], []) }
                setViewMode(newValue == .before ? .before : newValue == .split ? .split : .after)
            }
        }
    }

    /// Compares every frame of the page on show with its pixels from before the first edit.
    func computeDiffs(_ done: @escaping ([FrameDiff]) -> Void) {
        guard let studio else { done([]); return }
        let slots = allSlots
        let now = lastSurface
        let sizes = frameSize
        diffBusy = true
        commands.async { [self] in
            let before = Dictionary(uniqueKeysWithValues: studio.editBefore().map { ($0.frame, $0.surface) })
            let review = Review()
            var out: [FrameDiff] = []
            for slot in slots {
                guard let b = before[slot.id], let a = now[slot.id] else { continue }
                let aPtr = UInt64(UInt(bitPattern: Unmanaged.passUnretained(a).toOpaque()))
                let content = sizes[slot.id]
                guard let bp0 = try? review.captureSurfacePng(surface: b), let ap0 = try? review.captureSurfacePng(surface: aPtr),
                      let bp = cropPNG(bp0, to: content), let ap = cropPNG(ap0, to: content),
                      let d = try? review.diffPngs(before: bp, after: ap, threshold: 0) else { continue }
                let scale = max(1, (content?.width ?? CGFloat(IOSurfaceGetWidth(a))) / max(1, slot.width))
                out.append(FrameDiff(frame: slot.id, name: slot.name, percent: d.percent, changedPixels: d.changedPixels,
                                     boxes: d.boxes.map { CGRect(x: CGFloat($0.x) / scale, y: CGFloat($0.y) / scale, width: CGFloat($0.width) / scale, height: CGFloat($0.height) / scale) },
                                     sizeChanged: d.sizeChanged, before: bp, after: ap, diffPNG: d.diffPng))
            }
            DispatchQueue.main.async { [self] in diffBusy = false; done(out) }
        }
    }

    func refreshDiffs() {
        computeDiffs { [self] d in
            diffs = d
            if diffOn { canvas?.showDiff(Dictionary(uniqueKeysWithValues: d.map { ($0.frame, $0) }), allSlots) }
        }
    }

    /// The pull request section for the edits on the canvas: a text summary of what changed, and with `attachImages`
    /// the pictures pushed to the `pyro-studio-review` branch (never otherwise).
    func reviewMarkdown(worktree: String, key: String, attachImages: Bool) async -> String? {
        let d: [FrameDiff] = await withCheckedContinuation { c in computeDiffs { c.resume(returning: $0) } }
        guard !d.isEmpty else { return nil }
        let dir = NSTemporaryDirectory() + "pyro-studio-review-\(UUID().uuidString)"
        let pairs = d.map { ReviewPair(name: $0.name, beforePng: $0.before, afterPng: $0.after) }
        return await withCheckedContinuation { (c: CheckedContinuation<String?, Never>) in
            commands.async {
                let review = Review()
                guard (try? review.buildReport(pairs: pairs, dir: dir, threshold: 0)) != nil else { c.resume(returning: nil); return }
                if attachImages, let p = try? review.attachMarkdown(dir: dir, repo: worktree, key: key, remote: "origin", branch: "pyro-studio-review", push: true) {
                    c.resume(returning: p.markdown)
                } else {
                    c.resume(returning: try? review.markdown(dir: dir))
                }
            }
        }
    }
}

extension CanvasNSView {}

/// Every State and size on the page with its before, after and diff pictures.
struct ReviewSheet: View {
    @ObservedObject var model: StudioModel
    var body: some View {
        DialogFrame(title: "Review the edits", width: 820) {
            if model.diffBusy { HStack { ProgressView().controlSize(.small); Text("Comparing the frames…").font(T.xs).foregroundStyle(T.muted) } }
            let changed = model.diffs.filter { $0.percent > 0 }.count
            Text("\(changed) of \(model.diffs.count) frames changed.").font(T.xs).foregroundStyle(T.muted)
            ScrollView {
                VStack(spacing: 8) {
                    ForEach(model.diffs) { d in
                        HStack(spacing: 10) {
                            VStack(alignment: .leading, spacing: 2) {
                                Text(d.name).font(.system(size: 12, weight: .medium)).lineLimit(2)
                                Text(d.percent == 0 ? "no change" : String(format: "%.2f%% changed", d.percent)).font(T.xxs).foregroundStyle(d.percent == 0 ? T.faint : T.warnInk)
                                if d.sizeChanged { Text("size changed").font(T.xxs).foregroundStyle(T.badInk) }
                            }.frame(width: 190, alignment: .leading)
                            thumb(d.before, "Before")
                            thumb(d.after, "After")
                            thumb(d.diffPNG, "Diff")
                        }
                        .padding(8).background(RoundedRectangle(cornerRadius: 6).fill(T.panel2))
                    }
                }
            }.frame(height: 360)
        } buttons: {
            Button("Close") { model.reviewOpen = false }.buttonStyle(.shellPrimary).keyboardShortcut(.cancelAction)
        }
    }

    @ViewBuilder private func thumb(_ png: Data, _ label: String) -> some View {
        VStack(spacing: 2) {
            if let img = NSImage(data: png) {
                Image(nsImage: img).resizable().aspectRatio(contentMode: .fit).frame(width: 150, height: 90).background(Color.white).overlay(Rectangle().stroke(T.line))
            }
            Text(label).font(T.xxs).foregroundStyle(T.faint)
        }
    }
}

/// The top-left `size` device pixels of a PNG (a frame's surface can be larger than what it painted).
func cropPNG(_ data: Data, to size: CGSize?) -> Data? {
    guard let size, size.width > 0, let rep = NSBitmapImageRep(data: data) else { return data }
    if Int(size.width) >= rep.pixelsWide && Int(size.height) >= rep.pixelsHigh { return data }
    guard let cg = rep.cgImage?.cropping(to: CGRect(x: 0, y: 0, width: min(CGFloat(rep.pixelsWide), size.width), height: min(CGFloat(rep.pixelsHigh), size.height))) else { return data }
    return NSBitmapImageRep(cgImage: cg).representation(using: .png, properties: [:])
}
