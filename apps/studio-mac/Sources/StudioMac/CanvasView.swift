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
    private let hoverLayer = CAShapeLayer()
    private let selectionLayer = CAShapeLayer()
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
        for (shape, color, width) in [(hoverLayer, NSColor.systemBlue, 1.5), (selectionLayer, NSColor.systemOrange, 2.5)] {
            shape.fillColor = color.withAlphaComponent(0.08).cgColor
            shape.strokeColor = color.cgColor
            shape.lineWidth = width
            shape.actions = ["path": NSNull(), "lineWidth": NSNull()]
            world.addSublayer(shape)
        }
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
        CATransaction.commit()
    }

    // MARK: From the model

    func show(frame: UInt32, surface: IOSurfaceRef) {
        CATransaction.begin()
        CATransaction.setDisableActions(true)
        frameLayers[frame]?.contents = surface
        CATransaction.commit()
    }

    func showHover(frame: UInt32, hit: HitInfo?) {
        guard model.mode == .select, let hit, let slot = model.slots.first(where: { $0.id == frame }) else {
            hoverLayer.path = nil
            return
        }
        hoverLayer.path = CGPath(rect: CGRect(x: slot.x + hit.x, y: hit.y, width: hit.width, height: hit.height), transform: nil)
    }

    func showSelection(_ rects: [UInt32: CGRect]) {
        let path = CGMutablePath()
        for slot in model.slots {
            if let r = rects[slot.id] {
                // Clipped to the frame: the element may be scrolled out of its viewport.
                let frame = CGRect(x: slot.x, y: 0, width: slot.width, height: slot.height)
                let rect = r.offsetBy(dx: slot.x, dy: 0).intersection(frame)
                if !rect.isNull { path.addRect(rect) }
            }
        }
        selectionLayer.path = path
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
            if model.mode == .select {
                model.selection = nil
                model.refreshSelection()
            }
            return
        }
        switch model.mode {
        case .select: model.select(frame: slot.id, at: p)
        case .interact:
            focused = slot.id
            model.mouse(.down, frame: slot.id, at: p)
        }
    }

    override func mouseDragged(with event: NSEvent) {
        if model.mode == .interact, let (slot, p) = model.slot(at: worldPoint(event)) {
            model.mouse(.move, frame: slot.id, at: p)
        } else if model.mode == .select {
            pan.x += event.deltaX
            pan.y += event.deltaY
            applyTransform()
        }
    }

    override func mouseUp(with event: NSEvent) {
        if model.mode == .interact, let (slot, p) = model.slot(at: worldPoint(event)) {
            model.mouse(.up, frame: slot.id, at: p)
        }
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
