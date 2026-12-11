import AppKit
import IOSurface
import QuartzCore
import SwiftUI

struct CanvasView: NSViewRepresentable {
    let model: StudioModel

    func makeNSView(context: Context) -> CanvasNSView {
        let view = CanvasNSView(model: model)
        model.canvas = view
        return view
    }
    func updateNSView(_ view: CanvasNSView, context: Context) {}
}

/// The canvas: every frame is a layer whose contents is the IOSurface the core rendered into, so
/// a new frame costs one assignment and the window server composites it. Pan and zoom transform
/// one parent layer and never touch the pages.
final class CanvasNSView: NSView {
    private let model: StudioModel
    private let world = CALayer()
    private var frameLayers: [UInt32: CALayer] = [:]
    /// Split: each frame's pixels from before the first edit, over its left half.
    private var beforeLayers: [UInt32: CALayer] = [:]
    private var splitMarks: [CAShapeLayer] = []
    private var splitLabels: [CATextLayer] = []
    private let hoverLayer = CAShapeLayer()
    private let selectionLayer = CAShapeLayer()
    private let bandLayer = CAShapeLayer()
    private let guideLayer = CAShapeLayer()
    private var guideLabels: [CATextLayer] = []
    /// A press on a frame in Select mode: becomes a rubber band once the pointer moves.
    private var press: (slot: FrameSlot, start: CGPoint, world: CGPoint, extend: Bool)?
    private var banding = false
    private var zoom: CGFloat = 0.5
    private var pan = CGPoint(x: 40, y: 70)
    private var fitted = false
    /// Where a label sits above its frame (world units).
    private let labelGap: CGFloat = 34

    init(model: StudioModel) {
        self.model = model
        super.init(frame: .zero)
        wantsLayer = true
        layer?.backgroundColor = NSColor(calibratedWhite: 0.93, alpha: 1).cgColor
        layer?.masksToBounds = true
        world.anchorPoint = .zero
        world.actions = ["transform": NSNull(), "sublayerTransform": NSNull(), "position": NSNull()]
        layer?.addSublayer(world)
        for slot in model.slots {
            let l = CALayer()
            l.frame = CGRect(x: slot.x, y: 0, width: slot.width, height: slot.height)
            l.backgroundColor = NSColor.white.cgColor
            l.contentsGravity = .resize
            l.minificationFilter = .trilinear
            l.magnificationFilter = .linear
            l.isOpaque = true
            l.shadowOpacity = 0.18
            l.shadowRadius = 14
            l.shadowOffset = CGSize(width: 0, height: 4)
            l.actions = ["contents": NSNull()]
            world.addSublayer(l)
            frameLayers[slot.id] = l
            let label = CATextLayer()
            label.string = slot.name
            label.font = NSFont.systemFont(ofSize: 22, weight: .medium)
            label.fontSize = 22
            label.foregroundColor = NSColor.secondaryLabelColor.cgColor
            label.contentsScale = 4
            label.frame = CGRect(x: slot.x, y: -labelGap, width: slot.width, height: 28)
            world.addSublayer(label)
        }
        bandLayer.fillColor = NSColor.systemBlue.withAlphaComponent(0.10).cgColor
        bandLayer.strokeColor = NSColor.systemBlue.cgColor
        bandLayer.lineWidth = 1
        bandLayer.actions = ["path": NSNull(), "lineWidth": NSNull()]
        guideLayer.fillColor = nil
        guideLayer.strokeColor = NSColor(calibratedRed: 1, green: 0.2, blue: 0.2, alpha: 1).cgColor
        guideLayer.lineWidth = 1
        guideLayer.actions = ["path": NSNull(), "lineWidth": NSNull()]
        for (shape, color, width) in [(hoverLayer, NSColor.systemBlue, 1.5), (selectionLayer, NSColor.systemOrange, 2.5)] {
            shape.fillColor = color.withAlphaComponent(0.08).cgColor
            shape.strokeColor = color.cgColor
            shape.lineWidth = width
            shape.actions = ["path": NSNull(), "lineWidth": NSNull()]
            world.addSublayer(shape)
        }
        world.addSublayer(bandLayer)
        world.addSublayer(guideLayer)
        applyTransform()
    }

    required init?(coder: NSCoder) { fatalError("not used") }

    override var isFlipped: Bool { true }
    override var acceptsFirstResponder: Bool { true }

    override func layout() {
        super.layout()
        if !fitted, bounds.width > 100, let last = model.slots.last {
            fitted = true
            let total = last.x + last.width
            zoom = min(1, (bounds.width - 80) / total)
            pan = CGPoint(x: 40, y: 30 + labelGap * zoom + 20)
            applyTransform()
        }
    }

    override func updateTrackingAreas() {
        super.updateTrackingAreas()
        trackingAreas.forEach(removeTrackingArea)
        addTrackingArea(NSTrackingArea(rect: .zero, options: [.mouseMoved, .activeInKeyWindow, .inVisibleRect], owner: self))
    }

    private func applyTransform() {
        CATransaction.begin()
        CATransaction.setDisableActions(true)
        world.setAffineTransform(CGAffineTransform(translationX: pan.x, y: pan.y).scaledBy(x: zoom, y: zoom))
        hoverLayer.lineWidth = 1.5 / zoom
        selectionLayer.lineWidth = 2.5 / zoom
        bandLayer.lineWidth = 1 / zoom
        guideLayer.lineWidth = 1 / zoom
        for l in guideLabels { l.setAffineTransform(CGAffineTransform(scaleX: 1 / zoom, y: 1 / zoom)) }
        CATransaction.commit()
    }

    // MARK: From the model

    func show(frame: UInt32, surface: IOSurfaceRef) {
        CATransaction.begin()
        CATransaction.setDisableActions(true)
        frameLayers[frame]?.contents = surface
        CATransaction.commit()
    }

    /// Split view: `surfaces` are the frames' "before" pixels; empty leaves the split.
    func showSplit(_ surfaces: [UInt32: IOSurfaceRef]) {
        CATransaction.begin()
        CATransaction.setDisableActions(true)
        defer { CATransaction.commit() }
        splitMarks.forEach { $0.removeFromSuperlayer() }
        splitMarks = []
        splitLabels.forEach { $0.removeFromSuperlayer() }
        splitLabels = []
        for slot in model.slots {
            guard let surface = surfaces[slot.id], let base = frameLayers[slot.id] else {
                beforeLayers[slot.id]?.isHidden = true
                continue
            }
            let l = beforeLayers[slot.id] ?? CALayer()
            if beforeLayers[slot.id] == nil {
                l.contentsGravity = .resize
                l.contentsRect = CGRect(x: 0, y: 0, width: 0.5, height: 1)
                l.minificationFilter = .trilinear
                l.isOpaque = true
                l.actions = ["contents": NSNull()]
                beforeLayers[slot.id] = l
                world.insertSublayer(l, above: base)
            }
            l.frame = CGRect(x: slot.x, y: 0, width: slot.width / 2, height: slot.height)
            l.contents = surface
            l.isHidden = false
            let line = CAShapeLayer()
            line.path = CGPath(rect: CGRect(x: slot.x + slot.width / 2 - 1, y: 0, width: 2, height: slot.height), transform: nil)
            line.fillColor = NSColor.systemOrange.cgColor
            world.addSublayer(line)
            splitMarks.append(line)
            for (text, x) in [("BEFORE", slot.x + 10), ("AFTER", slot.x + slot.width / 2 + 10)] {
                let t = CATextLayer()
                t.string = text
                t.fontSize = 13
                t.font = NSFont.systemFont(ofSize: 13, weight: .bold)
                t.foregroundColor = NSColor.white.cgColor
                t.backgroundColor = NSColor.systemOrange.cgColor
                t.cornerRadius = 3
                t.alignmentMode = .center
                t.contentsScale = 4
                t.frame = CGRect(x: x, y: 10, width: text == "AFTER" ? 52 : 62, height: 20)
                world.addSublayer(t)
                splitLabels.append(t)
            }
        }
    }

    func showHover(frame: UInt32, hit: HitInfo?) {
        guard model.mode == .select, let hit, let slot = model.slots.first(where: { $0.id == frame }) else {
            hoverLayer.path = nil
            return
        }
        hoverLayer.path = CGPath(rect: CGRect(x: slot.x + hit.x, y: hit.y, width: hit.width, height: hit.height), transform: nil)
    }

    func showSelection(_ rects: [UInt32: [CGRect]]) {
        let path = CGMutablePath()
        for slot in model.slots {
            for r in rects[slot.id] ?? [] {
                // Clipped to the frame: the element may be scrolled out of its viewport.
                let frame = CGRect(x: slot.x, y: 0, width: slot.width, height: slot.height)
                let rect = r.offsetBy(dx: slot.x, dy: 0).intersection(frame)
                if !rect.isNull { path.addRect(rect) }
            }
        }
        selectionLayer.path = path
    }

    /// Hover from the layers tree: the element in every frame.
    func showHoverRects(_ rects: [UInt32: CGRect]) {
        let path = CGMutablePath()
        for slot in model.slots {
            if let r = rects[slot.id] {
                let rect = r.offsetBy(dx: slot.x, dy: 0).intersection(CGRect(x: slot.x, y: 0, width: slot.width, height: slot.height))
                if !rect.isNull { path.addRect(rect) }
            }
        }
        hoverLayer.path = path
    }

    /// Red lines with their distance in px, between the selection and the hovered element.
    func showGuides(_ guides: [GuideInfo], frame: UInt32?) {
        let path = CGMutablePath()
        guard let frame, let slot = model.slots.first(where: { $0.id == frame }) else {
            guideLayer.path = nil
            guideLabels.forEach { $0.isHidden = true }
            return
        }
        while guideLabels.count < guides.count {
            let t = CATextLayer()
            t.fontSize = 11
            t.font = NSFont.monospacedDigitSystemFont(ofSize: 11, weight: .semibold)
            t.foregroundColor = NSColor.white.cgColor
            t.backgroundColor = NSColor(calibratedRed: 1, green: 0.2, blue: 0.2, alpha: 1).cgColor
            t.cornerRadius = 3
            t.alignmentMode = .center
            t.contentsScale = 4
            t.anchorPoint = CGPoint(x: 0.5, y: 0.5)
            t.actions = ["position": NSNull(), "bounds": NSNull(), "hidden": NSNull(), "transform": NSNull()]
            world.addSublayer(t)
            guideLabels.append(t)
        }
        CATransaction.begin()
        CATransaction.setDisableActions(true)
        for (i, l) in guideLabels.enumerated() {
            guard i < guides.count else { l.isHidden = true; continue }
            let g = guides[i]
            let a = CGPoint(x: slot.x + g.x1, y: g.y1), b = CGPoint(x: slot.x + g.x2, y: g.y2)
            path.move(to: a)
            path.addLine(to: b)
            // End caps.
            let horizontal = abs(b.x - a.x) >= abs(b.y - a.y)
            for p in [a, b] {
                if horizontal { path.move(to: CGPoint(x: p.x, y: p.y - 4)); path.addLine(to: CGPoint(x: p.x, y: p.y + 4)) }
                else { path.move(to: CGPoint(x: p.x - 4, y: p.y)); path.addLine(to: CGPoint(x: p.x + 4, y: p.y)) }
            }
            l.isHidden = false
            l.string = g.px == g.px.rounded() ? "\(Int(g.px))" : String(format: "%.1f", g.px)
            l.bounds = CGRect(x: 0, y: 0, width: 36, height: 16)
            l.position = CGPoint(x: (a.x + b.x) / 2, y: (a.y + b.y) / 2)
            l.setAffineTransform(CGAffineTransform(scaleX: 1 / zoom, y: 1 / zoom))
        }
        guideLayer.path = path
        CATransaction.commit()
    }

    /// The canvas as it is composited, for the selftest.
    func snapshot(to path: String) {
        guard let window else { return }
        let p = Process()
        p.executableURL = URL(fileURLWithPath: "/usr/sbin/screencapture")
        p.arguments = ["-x", "-o", "-l", String(window.windowNumber), path]
        try? p.run()
        p.waitUntilExit()
        print("selftest: window snapshot \(p.terminationStatus == 0 ? "written to \(path)" : "failed (screen recording permission)")")
    }

    // MARK: Events

    private func worldPoint(_ event: NSEvent) -> CGPoint {
        let p = convert(event.locationInWindow, from: nil)
        return CGPoint(x: (p.x - pan.x) / zoom, y: (p.y - pan.y) / zoom)
    }

    override func scrollWheel(with event: NSEvent) {
        if event.modifierFlags.contains(.command) {
            zoom(by: exp(-event.scrollingDeltaY * 0.01), at: convert(event.locationInWindow, from: nil))
            return
        }
        if model.mode == .interact, let (slot, p) = model.slot(at: worldPoint(event)) {
            model.mouse(.wheel, frame: slot.id, at: p, dx: -event.scrollingDeltaX, dy: -event.scrollingDeltaY)
            return
        }
        pan.x += event.scrollingDeltaX
        pan.y += event.scrollingDeltaY
        applyTransform()
    }

    override func magnify(with event: NSEvent) {
        zoom(by: 1 + event.magnification, at: convert(event.locationInWindow, from: nil))
    }

    private func zoom(by factor: CGFloat, at p: CGPoint) {
        let next = min(4, max(0.05, zoom * factor))
        // The point under the pointer stays under it.
        pan.x = p.x - (p.x - pan.x) * next / zoom
        pan.y = p.y - (p.y - pan.y) * next / zoom
        zoom = next
        applyTransform()
    }

    override func mouseMoved(with event: NSEvent) {
        guard let (slot, p) = model.slot(at: worldPoint(event)) else {
            hoverLayer.path = nil
            return
        }
        switch model.mode {
        case .select: model.hover(frame: slot.id, at: p)
        case .interact: model.mouse(.move, frame: slot.id, at: p)
        }
    }

    override func mouseDown(with event: NSEvent) {
        window?.makeFirstResponder(self)
        guard let (slot, p) = model.slot(at: worldPoint(event)) else {
            if model.mode == .select && !event.modifierFlags.contains(.shift) { model.clearSelection() }
            return
        }
        switch model.mode {
        case .select:
            press = (slot, p, worldPoint(event), event.modifierFlags.contains(.shift))
            banding = false
        case .interact:
            focused = slot.id
            model.mouse(.down, frame: slot.id, at: p)
        }
    }

    override func mouseDragged(with event: NSEvent) {
        if model.mode == .interact, let (slot, p) = model.slot(at: worldPoint(event)) {
            model.mouse(.move, frame: slot.id, at: p)
        } else if model.mode == .select {
            guard let press else {
                pan.x += event.deltaX
                pan.y += event.deltaY
                applyTransform()
                return
            }
            let w = worldPoint(event)
            if !banding && hypot(w.x - press.world.x, w.y - press.world.y) * zoom > 4 { banding = true }
            if banding {
                // Kept inside the frame it started in.
                let f = CGRect(x: press.slot.x, y: 0, width: press.slot.width, height: press.slot.height)
                let r = CGRect(x: min(press.world.x, w.x), y: min(press.world.y, w.y), width: abs(w.x - press.world.x), height: abs(w.y - press.world.y)).intersection(f)
                bandLayer.path = r.isNull ? nil : CGPath(rect: r, transform: nil)
            }
        }
    }

    override func mouseUp(with event: NSEvent) {
        if model.mode == .interact, let (slot, p) = model.slot(at: worldPoint(event)) {
            model.mouse(.up, frame: slot.id, at: p)
        } else if model.mode == .select, let press {
            self.press = nil
            if banding {
                banding = false
                bandLayer.path = nil
                let w = worldPoint(event)
                let f = CGRect(x: press.slot.x, y: 0, width: press.slot.width, height: press.slot.height)
                let r = CGRect(x: min(press.world.x, w.x), y: min(press.world.y, w.y), width: abs(w.x - press.world.x), height: abs(w.y - press.world.y)).intersection(f)
                if !r.isNull { model.select(rect: r.offsetBy(dx: -press.slot.x, dy: 0), frame: press.slot.id, extend: press.extend) }
            } else {
                model.select(frame: press.slot.id, at: press.start, extend: press.extend)
            }
        }
    }

    override func flagsChanged(with event: NSEvent) {
        model.optionChanged(event.modifierFlags.contains(.option))
        super.flagsChanged(with: event)
    }

    /// The frame that gets the keys in Interact mode: the last one clicked.
    private var focused: UInt32?

    override func keyDown(with event: NSEvent) {
        if model.mode == .interact, let focused, let text = event.characters, !text.isEmpty, !event.modifierFlags.contains(.command) {
            model.text(text, frame: focused)
        } else {
            super.keyDown(with: event)
        }
    }
}
