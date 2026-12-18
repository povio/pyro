import AppKit
import CoreImage
import SwiftUI

/// What is drawn over the page around the focus. `highlight` is an outline; `spotlight` dims everything else.
struct OverlayModel: Equatable {
    var kind: String = "none"
    /// CSS px of the page.
    var boxes: [CGRect] = []
}

/// One frame of a canvas, drawn from its IOSurface (the stage of the Demo editor and of live playback, and
/// the replay of a step snapshot). Clicks go to the page; in pick mode a click chooses an element instead.
struct StageView: View {
    let studio: StudioModel
    let frame: UInt32
    let css: CGSize
    var overlay = OverlayModel()
    var picking = false
    var onPick: ((CGPoint) -> Void)?
    var onInteract: (() -> Void)?
    @State private var image: NSImage?
    @State private var tick = 0
    private let timer = Timer.publish(every: 0.1, on: .main, in: .common).autoconnect()

    var body: some View {
        GeometryReader { g in
            let k = min(g.size.width / css.width, g.size.height / css.height)
            let w = css.width * k, h = css.height * k
            ZStack(alignment: .topLeading) {
                Color.white
                if let image { Image(nsImage: image).resizable().interpolation(.medium).frame(width: w, height: h) }
                OverlayView(model: overlay, k: k).frame(width: w, height: h)
                if picking { Rectangle().fill(T.accent.opacity(0.06)).frame(width: w, height: h).overlay(Rectangle().stroke(T.accent, style: StrokeStyle(lineWidth: 2, dash: [6, 4]))) }
            }
            .frame(width: w, height: h)
            .contentShape(Rectangle())
            .gesture(DragGesture(minimumDistance: 0).onEnded { v in
                let p = CGPoint(x: v.location.x / k, y: v.location.y / k)
                if picking { onPick?(p) } else { click(p) }
            })
            .frame(width: g.size.width, height: g.size.height)
            .onReceive(timer) { _ in refresh() }
            .onAppear { refresh() }
        }
    }

    func refresh() {
        guard let s = studio.lastSurface[frame] else { return }
        let ci = CIImage(ioSurface: s)
        let rep = NSCIImageRep(ciImage: ci)
        let img = NSImage(size: rep.size)
        img.addRepresentation(rep)
        image = img
    }

    func click(_ p: CGPoint) {
        let f = frame
        if studio.detachedFrames.contains(f), let engine = studio.studio {
            studio.commands.async { engine.mouse(frame: f, event: .move, x: p.x, y: p.y, dx: 0, dy: 0); engine.mouse(frame: f, event: .down, x: p.x, y: p.y, dx: 0, dy: 0); engine.mouse(frame: f, event: .up, x: p.x, y: p.y, dx: 0, dy: 0) }
            return
        }
        guard let core = studio.states.core else { return }
        studio.states.input(f) { c in
            try c.frameMouse(frame: f, event: .move, x: p.x, y: p.y, dx: 0, dy: 0)
            try c.frameMouse(frame: f, event: .down, x: p.x, y: p.y, dx: 0, dy: 0)
            try c.frameMouse(frame: f, event: .up, x: p.x, y: p.y, dx: 0, dy: 0)
        }
        _ = core
        onInteract?()
    }
}

struct OverlayView: View {
    let model: OverlayModel
    let k: CGFloat
    var body: some View {
        ZStack(alignment: .topLeading) {
            if model.kind == "spotlight", !model.boxes.isEmpty {
                // The surround is dimmed; the focus is cut out.
                Canvas { ctx, size in
                    var p = Path(CGRect(origin: .zero, size: size))
                    for b in model.boxes { p.addRoundedRect(in: scaled(b).insetBy(dx: -6, dy: -6), cornerSize: CGSize(width: 6, height: 6)) }
                    ctx.fill(p, with: .color(.black.opacity(0.62)), style: FillStyle(eoFill: true))
                }.allowsHitTesting(false)
            }
            if model.kind == "highlight" || model.kind == "spotlight" {
                ForEach(Array(model.boxes.enumerated()), id: \.offset) { _, b in
                    let r = scaled(b).insetBy(dx: -4, dy: -4)
                    RoundedRectangle(cornerRadius: 6).stroke(T.accent, lineWidth: 2.5).frame(width: r.width, height: r.height).offset(x: r.minX, y: r.minY)
                }.allowsHitTesting(false)
            }
        }
    }
    func scaled(_ r: CGRect) -> CGRect { CGRect(x: r.minX * k, y: r.minY * k, width: r.width * k, height: r.height * k) }
}
