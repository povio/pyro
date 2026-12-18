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
final class CanvasNSView: NSView, NSTextFieldDelegate {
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
    // Drag and drop: the indicator, the container's outline and the label of the place.
    private let dropLine = CAShapeLayer()
    /// A white band with a dark edge under the line: it shows on any page colour.
    private let dropHalo = CAShapeLayer()
    private let dropBox = CAShapeLayer()
    private let dropParent = CAShapeLayer()
    private var dropLabel: CATextLayer?
    private var selectionBoxes: [UInt32: [(path: [UInt32], rect: CGRect)]] = [:]
    private var guideLabels: [CATextLayer] = []
    /// A press on a frame in Select mode: becomes a rubber band once the pointer moves.
    private var press: (slot: FrameSlot, start: CGPoint, world: CGPoint, extend: Bool, dragPath: [UInt32]?)?
    private var banding = false
    /// An element is being dragged from the canvas (a press on a selected element, moved past a small threshold).
    private var dragging = false
    // A Flow page: the links as arrows, the node being played, the nodes with problems.
    private let flowArrows = CAShapeLayer()
    private let flowHeads = CAShapeLayer()
    private let flowElements = CAShapeLayer()
    private let flowProblems = CAShapeLayer()
    private let flowActive = CAShapeLayer()
    private let flowArrowsDim = CAShapeLayer()
    private let flowHeadsDim = CAShapeLayer()
    /// Where each link's label is, in world units (after the last update).
    private(set) var flowLabelRects: [String: CGRect] = [:]
    /// How many link source boxes are drawn.
    private(set) var flowElementBoxCount = 0
    private var flowLabels: [String: CATextLayer] = [:]
    private var problemBadges: [String: CATextLayer] = [:]
    /// A node being dragged by its label: the State and where inside the label the pointer took it.
    private var nodeDrag: (state: String, grab: CGPoint)?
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
        for (l, color, w) in [(flowElements, NSColor.systemBlue, 2.0), (flowArrows, NSColor.systemBlue, 2.5), (flowProblems, NSColor.systemRed, 3.0), (flowActive, NSColor.systemYellow, 5.0)] {
            l.fillColor = nil
            l.strokeColor = color.cgColor
            l.lineWidth = w
            l.actions = ["path": NSNull(), "lineWidth": NSNull(), "strokeColor": NSNull()]
            world.addSublayer(l)
        }
        flowHeads.fillColor = NSColor.systemBlue.cgColor
        flowHeads.strokeColor = nil
        flowHeads.actions = ["path": NSNull(), "fillColor": NSNull()]
        world.addSublayer(flowHeads)
        for l in [flowArrowsDim, flowHeadsDim] {
            l.opacity = 0.3
            l.actions = ["path": NSNull(), "lineWidth": NSNull()]
            world.addSublayer(l)
        }
        flowArrowsDim.fillColor = nil
        flowArrowsDim.strokeColor = NSColor.systemBlue.cgColor
        flowArrowsDim.lineWidth = 2.5
        flowHeadsDim.fillColor = NSColor.systemBlue.cgColor
        flowHeadsDim.strokeColor = nil
        world.addSublayer(bandLayer)
        world.addSublayer(guideLayer)
        let accent = NSColor(calibratedRed: 1, green: 0.35, blue: 0.12, alpha: 1)
        dropHalo.fillColor = NSColor.white.cgColor
        dropHalo.strokeColor = NSColor.black.withAlphaComponent(0.55).cgColor
        dropLine.fillColor = accent.cgColor
        dropLine.strokeColor = nil
        dropBox.fillColor = accent.withAlphaComponent(0.12).cgColor
        dropBox.strokeColor = accent.cgColor
        dropParent.fillColor = nil
        dropParent.strokeColor = accent.withAlphaComponent(0.8).cgColor
        dropParent.lineDashPattern = [6, 4]
        for l in [dropParent, dropBox, dropHalo, dropLine] {
            l.actions = ["path": NSNull(), "lineWidth": NSNull(), "lineDashPattern": NSNull(), "hidden": NSNull()]
            world.addSublayer(l)
        }
        registerForDraggedTypes([.string])
        rebuild(fit: false)
        applyTransform()
    }

    // MARK: Frames of the page on show

    private var labelLayers: [UInt32: CATextLayer] = [:]
    private var noteLayers: [UInt32: CATextLayer] = [:]
    private var badgeLayers: [UInt32: CATextLayer] = [:]
    private var headerLayers: [String: CATextLayer] = [:]

    /// Makes a layer and a label for every frame of the page on show, drops the others, and (with
    /// `fit`) zooms to show them all.
    func rebuild(fit: Bool) {
        CATransaction.begin()
        CATransaction.setDisableActions(true)
        defer { CATransaction.commit() }
        let slots = model.allSlots
        let keep = Set(slots.map(\.id))
        for (id, l) in frameLayers where !keep.contains(id) {
            l.removeFromSuperlayer()
            frameLayers[id] = nil
            labelLayers[id]?.removeFromSuperlayer(); labelLayers[id] = nil
            noteLayers[id]?.removeFromSuperlayer(); noteLayers[id] = nil
            badgeLayers[id]?.removeFromSuperlayer(); badgeLayers[id] = nil
            beforeLayers[id]?.removeFromSuperlayer(); beforeLayers[id] = nil
        }
        for slot in slots {
            let l = frameLayers[slot.id] ?? CALayer()
            if frameLayers[slot.id] == nil {
                l.backgroundColor = NSColor.white.cgColor
                l.contentsGravity = .resize
                l.minificationFilter = .trilinear
                l.magnificationFilter = .linear
                l.isOpaque = true
                l.shadowOpacity = 0.18
                l.shadowRadius = 14
                l.shadowOffset = CGSize(width: 0, height: 4)
                l.actions = ["contents": NSNull()]
                world.insertSublayer(l, at: 0)
                frameLayers[slot.id] = l
                if let s = model.lastSurface[slot.id] { l.contents = s }
            }
            l.frame = CGRect(x: slot.x, y: slot.y, width: slot.width, height: slot.height)
            let label = labelLayers[slot.id] ?? CATextLayer()
            if labelLayers[slot.id] == nil {
                label.font = NSFont.systemFont(ofSize: 12, weight: .medium)
                label.fontSize = 12
                label.contentsScale = 4
                label.truncationMode = .end
                label.anchorPoint = CGPoint(x: 0, y: 1)
                label.actions = ["position": NSNull(), "bounds": NSNull(), "transform": NSNull(), "string": NSNull()]
                world.addSublayer(label)
                labelLayers[slot.id] = label
            }
            label.string = slot.name
            label.foregroundColor = NSColor.secondaryLabelColor.cgColor
        }
        let headers = model.states.activePage == livePageId ? [] : model.states.rowHeaders
        for (k, l) in headerLayers where !headers.contains(where: { $0.state == k }) { l.removeFromSuperlayer(); headerLayers[k] = nil }
        for h in headers where headerLayers[h.state] == nil {
            let l = CATextLayer()
            l.font = NSFont.systemFont(ofSize: 14, weight: .semibold)
            l.fontSize = 14
            l.contentsScale = 4
            l.alignmentMode = .center
            l.truncationMode = .end
            l.foregroundColor = NSColor.labelColor.cgColor
            l.backgroundColor = NSColor(calibratedWhite: 0.86, alpha: 1).cgColor
            l.cornerRadius = 3
            l.actions = ["position": NSNull(), "bounds": NSNull(), "transform": NSNull(), "string": NSNull()]
            world.addSublayer(l)
            headerLayers[h.state] = l
        }
        layoutLabels()
        updateOverlays()
        if fit { fitAll() }
    }

    /// Frame labels keep one size on screen (12 pt) and are elided to the frame's width; on a State matrix they
    /// stay inside the band above their frame (the scale stops growing when the band is full).
    private func layoutLabels() {
        CATransaction.begin()
        CATransaction.setDisableActions(true)
        defer { CATransaction.commit() }
        let cap: CGFloat = 7
        for slot in model.allSlots {
            guard let label = labelLayers[slot.id] else { continue }
            let matrix = slot.labelBand > 0
            let s = matrix ? min(1 / zoom, cap) : 1 / zoom
            // A narrow frame gets a shorter label instead of an elided one; a variant's name goes on two lines ("Variant 1" over "Phone").
            let screenW = slot.width / s
            let narrow = screenW < 130
            let tokens = slot.name.split(separator: " ", omittingEmptySubsequences: true)
            var text = slot.label ?? slot.name, lines = 1
            if matrix {
                if narrow { text = String((slot.label ?? slot.name).split(separator: " ").first ?? "") }
            } else if narrow {
                if screenW < 70, let dot = slot.name.range(of: " · ") {
                    // A dense matrix: one short line (the size), so labels never reach into the row above.
                    text = slot.name[dot.upperBound...].split(separator: " ").first.map(String.init) ?? slot.name
                } else if let dot = slot.name.range(of: " · ") {
                    text = String(slot.name[..<dot.lowerBound]) + "\n" + (slot.name[dot.upperBound...].split(separator: " ").first.map(String.init) ?? "")
                    lines = 2
                } else {
                    text = tokens.prefix(screenW < 92 ? 1 : 2).joined(separator: " ")
                }
            }
            label.string = text
            label.bounds = CGRect(x: 0, y: 0, width: max(20, screenW), height: lines == 2 ? 32 : 18)
            label.position = CGPoint(x: slot.x, y: slot.y - 4 * s)
            label.setAffineTransform(CGAffineTransform(scaleX: s, y: s))
        }
        for h in model.states.rowHeaders {
            guard let l = headerLayers[h.state] else { continue }
            let s = min(1 / zoom, cap)
            l.string = h.title
            l.anchorPoint = CGPoint(x: 0.5, y: 0.5)
            l.bounds = CGRect(x: 0, y: 0, width: max(20, h.rect.height / s), height: 24)
            l.position = CGPoint(x: h.rect.midX, y: h.rect.midY)
            // Reads bottom to top, along the row.
            l.setAffineTransform(CGAffineTransform(rotationAngle: .pi / 2).scaledBy(x: s, y: s))
        }
    }

    /// Zoom and pan to the frames of the selected State's row when a State is selected on a page; otherwise to the whole page.
    func fitAll(page: Bool = false) {
        var slots = model.allSlots
        var headers = model.states.activePage == livePageId ? [] : model.states.rowHeaders
        if !page, let sel = model.states.selected, model.states.activePage != livePageId {
            let row = slots.filter { $0.state == sel }
            if !row.isEmpty { slots = row; headers = headers.filter { $0.state == sel } }
        }
        fit(slots, headers: headers)
    }

    /// Zoom to one frame.
    func fit(frame: UInt32) {
        if let s = model.allSlots.first(where: { $0.id == frame }) { fit([s]) }
    }

    private func fit(_ slots: [FrameSlot], headers: [RowHeader] = []) {
        guard bounds.width > 100, !slots.isEmpty else { return }
        var rects = slots.map { s -> CGRect in
            let top = s.labelBand > 0 ? s.labelBand : labelGap
            return CGRect(x: s.x, y: s.y - top, width: s.width, height: s.height + top)
        }
        rects += headers.map(\.rect)
        let minX = rects.map(\.minX).min()!, maxX = rects.map(\.maxX).max()!
        let minY = rects.map(\.minY).min()!, maxY = rects.map(\.maxY).max()!
        let w = maxX - minX, h = maxY - minY
        zoom = max(0.05, min(1, (bounds.width - 80) / w, (bounds.height - 60) / h))
        pan = CGPoint(x: 40 - minX * zoom + max(0, (bounds.width - 80 - w * zoom) / 2), y: 30 - minY * zoom)
        applyTransform()
    }

    private func slotRect(_ slot: FrameSlot) -> CGRect { CGRect(x: slot.x, y: slot.y, width: slot.width, height: slot.height) }

    /// Status text (building, failed) and the interaction badge of each frame. Constant size on screen.
    func updateOverlays() {
        CATransaction.begin()
        CATransaction.setDisableActions(true)
        defer { CATransaction.commit() }
        let inverse = CGAffineTransform(scaleX: 1 / zoom, y: 1 / zoom)
        for slot in model.allSlots {
            // The note.
            if let text = model.states.note(for: slot) {
                let t = noteLayers[slot.id] ?? makeBadge(color: NSColor(calibratedWhite: 0.1, alpha: 0.82))
                if noteLayers[slot.id] == nil { noteLayers[slot.id] = t; t.alignmentMode = .center; t.isWrapped = true }
                let failed = text.hasPrefix("Failed") || text.hasPrefix("Could not")
                t.backgroundColor = (failed ? NSColor(calibratedRed: 0.55, green: 0.12, blue: 0.1, alpha: 0.92) : NSColor(calibratedWhite: 0.1, alpha: 0.82)).cgColor
                t.string = text
                t.anchorPoint = CGPoint(x: 0.5, y: 0.5)
                t.bounds = CGRect(x: 0, y: 0, width: min(300, slot.width * zoom - 16), height: failed ? 76 : 24)
                t.position = CGPoint(x: slot.x + slot.width / 2, y: slot.y + min(slot.height / 2, 200 / zoom))
                t.setAffineTransform(inverse)
                t.isHidden = false
            } else {
                noteLayers[slot.id]?.isHidden = true
            }
            // The badge: shows once the page took input since its State.
            let n = model.states.counts[slot.id] ?? 0
            if n > 0 {
                let t = badgeLayers[slot.id] ?? makeBadge(color: NSColor.systemOrange)
                if badgeLayers[slot.id] == nil { badgeLayers[slot.id] = t; t.alignmentMode = .center }
                let compact = Self.badgeIsCompact(slot, zoom: zoom)
                t.string = compact ? "↺ \(n)" : "\(n) interaction\(n == 1 ? "" : "s")  ·  Reset to state"
                t.anchorPoint = CGPoint(x: 1, y: 0)
                t.bounds = CGRect(x: 0, y: 0, width: Self.badgeWidth(slot, zoom: zoom), height: Self.badgeHeight)
                t.position = CGPoint(x: slot.x + slot.width - 6 / zoom, y: slot.y + 6 / zoom)
                t.setAffineTransform(inverse)
                t.isHidden = false
            } else {
                badgeLayers[slot.id]?.isHidden = true
            }
        }
        updateFlow()
    }

    // MARK: Flow page

    private func nodeSlot(_ state: String) -> FrameSlot? { model.allSlots.first { $0.state == state } }

    /// Arrows from each link's element in its source frame to its target frame, labelled with the action; red
    /// outlines and a note on the nodes and links the validation names; a yellow outline on the node being played.
    private func updateFlow() {
        let flows = model.states.flows
        guard model.states.page?.flow != nil, let doc = flows.doc else {
            for l in [flowArrows, flowHeads, flowElements, flowProblems, flowActive, flowArrowsDim, flowHeadsDim] { l.path = nil }
            flowLabels.values.forEach { $0.isHidden = true }
            problemBadges.values.forEach { $0.isHidden = true }
            return
        }
        CATransaction.begin()
        CATransaction.setDisableActions(true)
        defer { CATransaction.commit() }
        let arrows = CGMutablePath(), heads = CGMutablePath(), elements = CGMutablePath(), problems = CGMutablePath()
        let dimArrows = CGMutablePath(), dimHeads = CGMutablePath()
        let broken = Set(flows.issues.map(\.subject))
        var seen = Set<String>()
        var labelRects: [String: CGRect] = [:]
        var backCount = 0, boxCount = 0
        let blue = NSColor(calibratedRed: 0.1, green: 0.3, blue: 0.75, alpha: 0.95)
        for link in doc.links {
            guard let a = nodeSlot(link.from), let b = nodeSlot(link.to) else { continue }
            let frameA = CGRect(x: a.x, y: a.y, width: a.width, height: a.height), frameB = CGRect(x: b.x, y: b.y, width: b.width, height: b.height)
            // Once the page took input since its State (or is being recorded) its elements moved: the link's box is stale.
            let interacting = (model.states.counts[a.id] ?? 0) > 0 || flows.recording == a.id
            let elementBox: CGRect? = interacting ? nil : flows.boxes[link.id].map { model.toFrame($0, a.id).offsetBy(dx: a.x, dy: a.y) }
            if let r = elementBox { boxCount += 1; elements.addRoundedRect(in: r.insetBy(dx: -3, dy: -3), cornerWidth: 4, cornerHeight: 4) }
            let side = CGFloat(min(frameA.height / 2, 160)), sideB = CGFloat(min(frameB.height / 2, 160))
            let forward = frameB.minX >= frameA.maxX - 1, backward = frameB.maxX <= frameA.minX + 1
            var start: CGPoint, end: CGPoint, c1: CGPoint, c2: CGPoint
            if link.from == link.to {
                start = elementBox.map { CGPoint(x: $0.maxX, y: $0.midY) } ?? CGPoint(x: frameA.maxX, y: frameA.minY + side)
                end = CGPoint(x: frameA.maxX, y: start.y + 120)
                c1 = CGPoint(x: frameA.maxX + 160, y: start.y - 40); c2 = CGPoint(x: frameA.maxX + 160, y: end.y + 40)
            } else if forward {
                start = elementBox.map { CGPoint(x: $0.maxX, y: $0.midY) } ?? CGPoint(x: frameA.maxX, y: frameA.minY + side)
                end = CGPoint(x: frameB.minX, y: frameB.minY + sideB)
                let bend = max(70, min(abs(end.x - frameA.maxX) / 2, 260))
                c1 = CGPoint(x: max(start.x, frameA.maxX) + bend, y: start.y); c2 = CGPoint(x: end.x - bend, y: end.y)
            } else if backward {
                // Back to an earlier column: out of the right side, under both frames, into the target's right edge.
                backCount += 1
                start = elementBox.map { CGPoint(x: $0.maxX, y: $0.midY) } ?? CGPoint(x: frameA.maxX, y: frameA.minY + side)
                end = CGPoint(x: frameB.maxX, y: frameB.minY + sideB + 60)
                let low = max(frameA.maxY, frameB.maxY) + 110 + CGFloat(backCount) * 60
                let cy = start.y + (low - start.y) * 4 / 3
                c1 = CGPoint(x: frameA.maxX + 220, y: cy); c2 = CGPoint(x: frameB.maxX + 220, y: end.y + (low - end.y) * 4 / 3)
            } else {
                // Above or below: bottom edge to top edge (or the reverse), straight down or up.
                let down = frameB.minY >= frameA.minY
                start = elementBox.map { CGPoint(x: $0.midX, y: down ? $0.maxY : $0.minY) } ?? CGPoint(x: frameA.midX, y: down ? frameA.maxY : frameA.minY)
                end = CGPoint(x: frameB.midX, y: down ? frameB.minY : frameB.maxY)
                let bend = max(60, abs(end.y - start.y) / 3)
                c1 = CGPoint(x: start.x, y: start.y + (down ? bend : -bend)); c2 = CGPoint(x: end.x, y: end.y + (down ? -bend : bend))
            }
            let path = CGMutablePath()
            path.move(to: start)
            path.addCurve(to: end, control1: c1, control2: c2)
            let isBroken = broken.contains(link.id)
            (isBroken ? problems : (interacting ? dimArrows : arrows)).addPath(path)
            // The head, pointing along the end of the curve.
            let dir = CGPoint(x: end.x - c2.x, y: end.y - c2.y)
            let len = max(1, hypot(dir.x, dir.y)), ux = dir.x / len, uy = dir.y / len
            let hs = 16 / zoom
            let hp = interacting && !isBroken ? dimHeads : heads
            hp.move(to: end)
            hp.addLine(to: CGPoint(x: end.x - ux * hs - uy * hs * 0.45, y: end.y - uy * hs + ux * hs * 0.45))
            hp.addLine(to: CGPoint(x: end.x - ux * hs + uy * hs * 0.45, y: end.y - uy * hs - ux * hs * 0.45))
            hp.closeSubpath()
            seen.insert(link.id)
            // The label sits at the middle of the longest stretch of the curve that is outside both frames.
            func point(_ t: CGFloat) -> CGPoint {
                let u = 1 - t
                return CGPoint(x: u*u*u*start.x + 3*u*u*t*c1.x + 3*u*t*t*c2.x + t*t*t*end.x, y: u*u*u*start.y + 3*u*u*t*c1.y + 3*u*t*t*c2.y + t*t*t*end.y)
            }
            let pad: CGFloat = 4
            let blocked = [frameA, frameB].map { CGRect(x: $0.minX - pad, y: $0.minY - 34 / zoom, width: $0.width + 2 * pad, height: $0.height + 34 / zoom + pad) }
            var best: (Int, Int) = (-1, -1), runStart = -1
            let steps = 60
            for i in 0...steps + 1 {
                let free = i <= steps && !blocked.contains { $0.contains(point(CGFloat(i) / CGFloat(steps))) }
                if free { if runStart < 0 { runStart = i } }
                else if runStart >= 0 { if best.0 < 0 || (i - 1 - runStart) > (best.1 - best.0) { best = (runStart, i - 1) }; runStart = -1 }
            }
            let mid = best.0 >= 0 ? point(CGFloat(best.0 + best.1) / 2 / CGFloat(steps)) : point(0.5)
            let freeW = best.0 >= 0 ? abs(point(CGFloat(best.1) / CGFloat(steps)).x - point(CGFloat(best.0) / CGFloat(steps)).x) : 200
            let label = flowLabels[link.id] ?? makeBadge(color: blue)
            flowLabels[link.id] = label
            label.alignmentMode = .center
            label.fontSize = 11
            label.string = link.label
            label.backgroundColor = (isBroken ? NSColor.systemRed : blue).cgColor
            label.opacity = interacting && !isBroken ? 0.45 : 1
            label.truncationMode = .end
            label.zPosition = 10
            label.anchorPoint = CGPoint(x: 0.5, y: 0.5)
            let wanted = CGFloat(link.label.count) * 6.4 + 16
            let room = max(80, min(300, freeW * zoom - 16))
            let w = min(wanted, room)
            label.isWrapped = wanted > room
            label.bounds = CGRect(x: 0, y: 0, width: w, height: wanted > room ? 34 : 20)
            label.position = mid
            label.setAffineTransform(CGAffineTransform(scaleX: 1 / zoom, y: 1 / zoom))
            label.isHidden = false
            labelRects[link.id] = CGRect(x: mid.x - w / zoom / 2, y: mid.y - label.bounds.height / zoom / 2, width: w / zoom, height: label.bounds.height / zoom)
        }
        for (id, l) in flowLabels where !seen.contains(id) { l.isHidden = true }
        // Problems on nodes.
        var shownProblems = Set<String>()
        for issue in flows.issues {
            guard let slot = nodeSlot(issue.subject) else { continue }
            problems.addRect(CGRect(x: slot.x, y: slot.y, width: slot.width, height: slot.height).insetBy(dx: -3, dy: -3))
            let b = problemBadges[issue.subject] ?? makeBadge(color: NSColor(calibratedRed: 0.7, green: 0.12, blue: 0.1, alpha: 0.95))
            problemBadges[issue.subject] = b
            b.string = issue.message
            b.fontSize = 11
            b.alignmentMode = .left
            b.truncationMode = .end
            // At the top of the node (below the interaction badge when there is one): the bottom edge is often outside the view.
            let below = (model.states.counts[slot.id] ?? 0) > 0 ? 28.0 : 6.0
            b.anchorPoint = CGPoint(x: 0, y: 0)
            b.bounds = CGRect(x: 0, y: 0, width: min(slot.width * zoom - 12, 360), height: 20)
            b.position = CGPoint(x: slot.x + 6 / zoom, y: slot.y + below / zoom)
            b.setAffineTransform(CGAffineTransform(scaleX: 1 / zoom, y: 1 / zoom))
            b.isHidden = false
            shownProblems.insert(issue.subject)
        }
        for (id, l) in problemBadges where !shownProblems.contains(id) { l.isHidden = true }
        flowLabelRects = labelRects
        flowElementBoxCount = boxCount
        flowArrows.path = arrows
        flowArrowsDim.path = dimArrows
        flowHeadsDim.path = dimHeads
        flowArrowsDim.lineWidth = 2.5 / zoom
        flowHeads.path = heads
        flowElements.path = elements
        flowProblems.path = problems
        flowArrows.lineWidth = 2.5 / zoom
        flowElements.lineWidth = 2 / zoom
        flowProblems.lineWidth = 3 / zoom
        flowActive.lineWidth = 6 / zoom
        if flows.playing, let n = flows.currentNode, let slot = nodeSlot(n) {
            flowActive.path = CGPath(rect: CGRect(x: slot.x, y: slot.y, width: slot.width, height: slot.height).insetBy(dx: -5 / zoom, dy: -5 / zoom), transform: nil)
        } else {
            flowActive.path = nil
        }
    }

    /// The node whose label strip (just above its frame) holds the world point `w`.
    private func nodeLabel(at w: CGPoint) -> FrameSlot? {
        guard model.states.page?.flow != nil else { return nil }
        return model.allSlots.first { w.x >= $0.x && w.x <= $0.x + $0.width && w.y >= $0.y - 30 / zoom && w.y < $0.y }
    }

    static let fullBadgeWidth: CGFloat = 190, compactBadgeWidth: CGFloat = 46, badgeHeight: CGFloat = 22
    /// A narrow frame gets an icon and the count: the full words would hang off its left edge.
    static func badgeIsCompact(_ slot: FrameSlot, zoom: CGFloat) -> Bool { slot.width * zoom - 12 < fullBadgeWidth }
    static func badgeWidth(_ slot: FrameSlot, zoom: CGFloat) -> CGFloat { badgeIsCompact(slot, zoom: zoom) ? min(compactBadgeWidth, max(30, slot.width * zoom - 12)) : fullBadgeWidth }

    private func makeBadge(color: NSColor) -> CATextLayer {
        let t = CATextLayer()
        t.fontSize = 12
        t.font = NSFont.systemFont(ofSize: 12, weight: .semibold)
        t.foregroundColor = NSColor.white.cgColor
        t.backgroundColor = color.cgColor
        t.cornerRadius = 5
        t.contentsScale = 4
        t.actions = ["position": NSNull(), "bounds": NSNull(), "hidden": NSNull(), "transform": NSNull(), "string": NSNull()]
        world.addSublayer(t)
        return t
    }

    /// The frame whose Reset badge is under the view point `p`.
    private func badge(at p: CGPoint) -> UInt32? {
        for slot in model.allSlots where (model.states.counts[slot.id] ?? 0) > 0 {
            let right = pan.x + (slot.x + slot.width) * zoom - 6, top = pan.y + slot.y * zoom + 6
            let w = Self.badgeWidth(slot, zoom: zoom)
            if CGRect(x: right - w, y: top, width: w, height: Self.badgeHeight).contains(p) { return slot.id }
        }
        return nil
    }

    required init?(coder: NSCoder) { fatalError("not used") }

    override var isFlipped: Bool { true }
    override var acceptsFirstResponder: Bool { true }
    /// The click that brings the window forward also acts on the canvas.
    override func acceptsFirstMouse(for event: NSEvent?) -> Bool { true }

    override func layout() {
        super.layout()
        if !fitted, bounds.width > 100, let last = model.allSlots.last {
            fitted = true
            let total = last.x + last.width
            zoom = min(1, (bounds.width - 80) / total)
            pan = CGPoint(x: 40, y: 30 + labelGap * zoom + 20)
            applyTransform()
            if model.allSlots.count > 3 { fitAll() }
        }
    }

    override func updateTrackingAreas() {
        super.updateTrackingAreas()
        trackingAreas.forEach(removeTrackingArea)
        addTrackingArea(NSTrackingArea(rect: .zero, options: [.mouseMoved, .activeInKeyWindow, .inVisibleRect], owner: self))
    }

    private func applyTransform() {
        if textField != nil { endTextEdit(commit: true) }
        CATransaction.begin()
        CATransaction.setDisableActions(true)
        world.setAffineTransform(CGAffineTransform(translationX: pan.x, y: pan.y).scaledBy(x: zoom, y: zoom))
        hoverLayer.lineWidth = 1.5 / zoom
        selectionLayer.lineWidth = 2.5 / zoom
        bandLayer.lineWidth = 1 / zoom
        guideLayer.lineWidth = 1 / zoom
        dropBox.lineWidth = 2 / zoom
        dropParent.lineWidth = 1.5 / zoom
        dropParent.lineDashPattern = [NSNumber(value: Double(6 / zoom)), NSNumber(value: Double(4 / zoom))]
        if let d = model.drag { showDrag(d) }
        layoutLabels()
        for l in guideLabels { l.setAffineTransform(CGAffineTransform(scaleX: 1 / zoom, y: 1 / zoom)) }
        CATransaction.commit()
        updateOverlays()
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
        for slot in model.allSlots {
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
            l.frame = CGRect(x: slot.x, y: slot.y, width: slot.width / 2, height: slot.height)
            l.contents = surface
            l.isHidden = false
            let line = CAShapeLayer()
            line.path = CGPath(rect: CGRect(x: slot.x + slot.width / 2 - 1, y: slot.y, width: 2, height: slot.height), transform: nil)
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
                t.frame = CGRect(x: x, y: slot.y + 10, width: text == "AFTER" ? 52 : 62, height: 20)
                world.addSublayer(t)
                splitLabels.append(t)
            }
        }
    }

    private var diffLayers: [CALayer] = []

    /// Diff view: over each frame the changed pixels (red on a dimmed page), a box round each changed region, and the percentage.
    func showDiff(_ diffs: [UInt32: FrameDiff], _ slots: [FrameSlot]) {
        CATransaction.begin()
        CATransaction.setDisableActions(true)
        defer { CATransaction.commit() }
        diffLayers.forEach { $0.removeFromSuperlayer() }
        diffLayers = []
        for slot in slots {
            guard let d = diffs[slot.id] else { continue }
            let img = CALayer()
            if let ns = NSImage(data: d.diffPNG), let cg = ns.cgImage(forProposedRect: nil, context: nil, hints: nil) { img.contents = cg }
            img.contentsGravity = .resize
            img.frame = CGRect(x: slot.x, y: slot.y, width: slot.width, height: slot.height)
            world.addSublayer(img)
            diffLayers.append(img)
            let boxes = CAShapeLayer()
            let path = CGMutablePath()
            for b in d.boxes { path.addRect(b.offsetBy(dx: slot.x, dy: slot.y).insetBy(dx: -3, dy: -3)) }
            boxes.path = path
            boxes.fillColor = nil
            boxes.strokeColor = NSColor.systemYellow.cgColor
            boxes.lineWidth = 2 / zoom
            world.addSublayer(boxes)
            diffLayers.append(boxes)
            let t = makeBadge(color: d.percent == 0 ? NSColor(calibratedWhite: 0.2, alpha: 0.9) : NSColor.systemRed)
            t.string = d.percent == 0 ? "no change" : String(format: "%.2f%% changed", d.percent)
            t.alignmentMode = .center
            t.anchorPoint = CGPoint(x: 0, y: 0)
            t.bounds = CGRect(x: 0, y: 0, width: 130, height: 20)
            t.position = CGPoint(x: slot.x + 8 / zoom, y: slot.y + 8 / zoom)
            t.setAffineTransform(CGAffineTransform(scaleX: 1 / zoom, y: 1 / zoom))
            diffLayers.append(t)
        }
    }

    func showHover(frame: UInt32, hit: HitInfo?) {
        guard model.mode == .select, let hit, let slot = model.allSlots.first(where: { $0.id == frame }) else {
            hoverLayer.path = nil
            return
        }
        let hr = model.toFrame(CGRect(x: hit.x, y: hit.y, width: hit.width, height: hit.height), frame)
        hoverLayer.path = CGPath(rect: hr.offsetBy(dx: slot.x, dy: slot.y), transform: nil)
    }

    func showSelection(_ rects: [UInt32: [CGRect]], paths: [[UInt32]] = []) {
        selectionBoxes = [:]
        for (id, list) in rects where list.count == paths.count { selectionBoxes[id] = Array(zip(paths, list)).map { (path: $0.0, rect: $0.1) } }
        let path = CGMutablePath()
        for slot in model.allSlots {
            for r in rects[slot.id] ?? [] {
                // Clipped to the frame: the element may be scrolled out of its viewport.
                let frame = CGRect(x: slot.x, y: slot.y, width: slot.width, height: slot.height)
                let rect = r.offsetBy(dx: slot.x, dy: slot.y).intersection(frame)
                if !rect.isNull { path.addRect(rect) }
            }
        }
        selectionLayer.path = path
    }

    /// Hover from the layers tree: the element in every frame.
    func showHoverRects(_ rects: [UInt32: CGRect]) {
        let path = CGMutablePath()
        for slot in model.allSlots {
            if let r = rects[slot.id] {
                let rect = r.offsetBy(dx: slot.x, dy: slot.y).intersection(CGRect(x: slot.x, y: slot.y, width: slot.width, height: slot.height))
                if !rect.isNull { path.addRect(rect) }
            }
        }
        hoverLayer.path = path
    }

    /// Red lines with their distance in px, between the selection and the hovered element.
    func showGuides(_ guides: [GuideInfo], frame: UInt32?) {
        let path = CGMutablePath()
        guard let frame, let slot = model.allSlots.first(where: { $0.id == frame }) else {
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
            let ends = StudioModel.guideEnds(g, scale: model.layoutScale(slot.id))
            let a = CGPoint(x: slot.x + ends.0.x, y: slot.y + ends.0.y), b = CGPoint(x: slot.x + ends.1.x, y: slot.y + ends.1.y)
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

    /// The selected element whose box holds the point `p` (CSS px inside `frame`): the smallest one.
    func draggablePath(frame: UInt32, at p: CGPoint) -> [UInt32]? {
        selectionBoxes[frame]?.filter { $0.rect.contains(p) }.min { $0.rect.width * $0.rect.height < $1.rect.width * $1.rect.height }?.path
    }

    /// The drop indicator: a line between siblings, or the container highlighted; the container's outline and the label.
    func showDrag(_ d: DragState?) {
        CATransaction.begin()
        CATransaction.setDisableActions(true)
        defer { CATransaction.commit() }
        guard let d, let t = d.target, let slot = model.allSlots.first(where: { $0.id == d.frame }) else {
            for l in [dropLine, dropHalo, dropBox, dropParent] { l.path = nil }
            dropLabel?.isHidden = true
            return
        }
        // The core measures in layout px; a page wider than its frame (mobile, no viewport meta) is shown scaled down.
        let r = StudioModel.dropRect(t, scroll: d.scroll, scale: model.layoutScale(d.frame)).offsetBy(dx: slot.x, dy: slot.y)
        dropLine.path = nil
        dropHalo.path = nil
        dropBox.path = nil
        // Constant on screen at any zoom: 4 pt of colour inside a 2 pt white band with a dark edge.
        let thick = 4 / zoom, halo = 2 / zoom
        dropHalo.lineWidth = 1 / zoom
        if t.indicatorKind == "line" {
            let vertical = r.width < r.height
            let line = CGRect(x: r.minX - (vertical ? thick / 2 : 0), y: r.minY - (vertical ? 0 : thick / 2), width: vertical ? thick : r.width, height: vertical ? r.height : thick)
            dropHalo.path = CGPath(roundedRect: line.insetBy(dx: -halo, dy: -halo), cornerWidth: (thick + 2 * halo) / 2, cornerHeight: (thick + 2 * halo) / 2, transform: nil)
            dropLine.path = CGPath(roundedRect: line, cornerWidth: thick / 2, cornerHeight: thick / 2, transform: nil)
        } else {
            dropBox.path = CGPath(rect: r, transform: nil)
        }
        if let pr = d.parentRect {
            dropParent.path = CGPath(rect: model.toFrame(pr, d.frame).offsetBy(dx: slot.x, dy: slot.y), transform: nil)
        } else {
            dropParent.path = nil
        }
        let label = dropLabel ?? makeBadge(color: NSColor(calibratedRed: 0.85, green: 0.28, blue: 0.08, alpha: 0.95))
        dropLabel = label
        label.alignmentMode = .center
        label.anchorPoint = CGPoint(x: 0, y: 1)
        var text = model.dropLabel(t)
        let box = d.parentRect.map { model.toFrame($0, d.frame).offsetBy(dx: slot.x, dy: slot.y) } ?? r
        label.backgroundColor = (d.refusal == nil ? NSColor(calibratedRed: 0.85, green: 0.28, blue: 0.08, alpha: 0.95) : NSColor(calibratedRed: 0.55, green: 0.12, blue: 0.1, alpha: 0.95)).cgColor
        if let why = d.refusal { text += "  ·  not saved: \(why.count > 96 ? String(why.prefix(96)) + "…" : why)" }
        label.string = text
        label.alignmentMode = .left
        label.truncationMode = .end
        let width = min(CGFloat(text.count) * 6.4 + 18, 720)
        label.fontSize = 11
        label.bounds = CGRect(x: 0, y: 0, width: width, height: 20)
        label.position = CGPoint(x: max(box.minX, slot.x) + 4 / zoom, y: max(box.minY, slot.y) + 18 / zoom)
        label.setAffineTransform(CGAffineTransform(scaleX: 1 / zoom, y: 1 / zoom))
        label.isHidden = false
    }

    // MARK: Drops from the Insert palette

    private func paletteDrop(_ sender: NSDraggingInfo) -> NSDragOperation {
        guard model.mode == .select || model.mode == .interact else { return [] }
        guard let text = sender.draggingPasteboard.string(forType: .string), text.hasPrefix("pyro-palette:") else { return [] }
        let w = worldPoint(at: convert(sender.draggingLocation, from: nil))
        guard let (slot, p) = model.slot(at: w), !model.states.isStateFrame(slot.id) else { model.dragMove(frame: nil, at: nil); return [] }
        if model.drag == nil, case .palette(let item)? = model.dragPayload {
            model.beginDrag(frame: slot.id, source: .palette(item))
        }
        model.dragMove(frame: slot.id, at: p)
        return model.drag?.target == nil ? [] : .copy
    }

    override func draggingEntered(_ sender: NSDraggingInfo) -> NSDragOperation { paletteDrop(sender) }
    override func draggingUpdated(_ sender: NSDraggingInfo) -> NSDragOperation { paletteDrop(sender) }
    override func draggingExited(_ sender: NSDraggingInfo?) { if model.drag?.isInsert == true { model.cancelDrag() } }
    override func performDragOperation(_ sender: NSDraggingInfo) -> Bool { model.endDrag(commit: true) }

    /// Where the CSS point `p` of `frame` is on screen, in the coordinates CGEvent posts at (origin top left of the main display).
    func screenPoint(frame: UInt32, at p: CGPoint) -> CGPoint? {
        guard let slot = model.allSlots.first(where: { $0.id == frame }), let window else { return nil }
        let inView = CGPoint(x: pan.x + (slot.x + p.x) * zoom, y: pan.y + (slot.y + p.y) * zoom)
        let screen = window.convertPoint(toScreen: convert(inView, to: nil))
        return CGPoint(x: screen.x, y: (NSScreen.screens.first?.frame.height ?? 0) - screen.y)
    }

    private func worldPoint(at p: CGPoint) -> CGPoint { CGPoint(x: (p.x - pan.x) / zoom, y: (p.y - pan.y) / zoom) }

    /// The window as it draws itself, for the tests (no screen recording permission needed): the content view's
    /// own display, panels, frame layers and overlays included. Sheets are not part of it.
    func snapshot(to path: String) {
        guard let view = window?.contentView else { return }
        view.layoutSubtreeIfNeeded()
        guard let rep = view.bitmapImageRepForCachingDisplay(in: view.bounds) else { print("selftest: window snapshot failed"); return }
        view.cacheDisplay(in: view.bounds, to: rep)
        try? FileManager.default.createDirectory(atPath: (path as NSString).deletingLastPathComponent, withIntermediateDirectories: true)
        if let png = rep.representation(using: .png, properties: [:]), (try? png.write(to: URL(fileURLWithPath: path))) != nil {
            print("selftest: window snapshot written to \(path)")
        } else {
            print("selftest: window snapshot failed")
        }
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
        if let f = badge(at: convert(event.locationInWindow, from: nil)) {
            model.states.reset(f)
            return
        }
        if let node = nodeLabel(at: worldPoint(event)), let state = node.state {
            let w = worldPoint(event)
            nodeDrag = (state, CGPoint(x: w.x - node.x, y: w.y - node.y))
            return
        }
        guard let (slot, p) = model.slot(at: worldPoint(event)) else {
            if model.mode == .select && !event.modifierFlags.contains(.shift) { model.clearSelection() }
            return
        }
        switch model.mode {
        case .select:
            model.states.focusedFrame = slot.id
            if event.clickCount == 2 {
                press = nil
                let isState = model.states.isStateFrame(slot.id)
                model.textTarget(frame: slot.id, at: p) { [weak self] t in
                    if let t { self?.beginTextEdit(t) } else if isState { self?.fit(frame: slot.id) }
                }
                return
            }
            endTextEdit(commit: true)
            // A press on a selected element drags it; on anything else (or with ⌘ held) it starts a rubber band.
            let extend = event.modifierFlags.contains(.shift)
            let dragPath = extend || event.modifierFlags.contains(.command) ? nil : draggablePath(frame: slot.id, at: p)
            press = (slot, p, worldPoint(event), extend, dragPath)
            banding = false
            dragging = false
        case .interact:
            focused = slot.id
            model.states.focusedFrame = slot.id
            model.mouse(.down, frame: slot.id, at: p)
        }
    }

    override func mouseDragged(with event: NSEvent) {
        if let nd = nodeDrag {
            let w = worldPoint(event)
            model.states.flows.moveNode(nd.state, to: CGPoint(x: (w.x - nd.grab.x).rounded(), y: (w.y - nd.grab.y).rounded()), commit: false)
            return
        }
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
            if let path = press.dragPath, !banding {
                if !dragging && hypot(w.x - press.world.x, w.y - press.world.y) * zoom > 6 {
                    dragging = true
                    model.beginDrag(frame: press.slot.id, source: .element(path))
                }
                if dragging {
                    let inside = CGRect(x: press.slot.x, y: press.slot.y, width: press.slot.width, height: press.slot.height).contains(w)
                    model.dragMove(frame: inside ? press.slot.id : nil, at: inside ? CGPoint(x: w.x - press.slot.x, y: w.y - press.slot.y) : nil)
                }
                return
            }
            if !banding && hypot(w.x - press.world.x, w.y - press.world.y) * zoom > 4 { banding = true }
            if banding {
                // Kept inside the frame it started in.
                let f = CGRect(x: press.slot.x, y: press.slot.y, width: press.slot.width, height: press.slot.height)
                let r = CGRect(x: min(press.world.x, w.x), y: min(press.world.y, w.y), width: abs(w.x - press.world.x), height: abs(w.y - press.world.y)).intersection(f)
                bandLayer.path = r.isNull ? nil : CGPath(rect: r, transform: nil)
            }
        }
    }

    override func mouseUp(with event: NSEvent) {
        if let nd = nodeDrag {
            nodeDrag = nil
            let w = worldPoint(event)
            model.states.flows.moveNode(nd.state, to: CGPoint(x: (w.x - nd.grab.x).rounded(), y: (w.y - nd.grab.y).rounded()), commit: true)
            return
        }
        if model.mode == .interact, let (slot, p) = model.slot(at: worldPoint(event)) {
            model.mouse(.up, frame: slot.id, at: p)
        } else if model.mode == .select, let press {
            self.press = nil
            if dragging {
                dragging = false
                model.endDrag(commit: true)
                return
            }
            if banding {
                banding = false
                bandLayer.path = nil
                let w = worldPoint(event)
                let f = CGRect(x: press.slot.x, y: press.slot.y, width: press.slot.width, height: press.slot.height)
                let r = CGRect(x: min(press.world.x, w.x), y: min(press.world.y, w.y), width: abs(w.x - press.world.x), height: abs(w.y - press.world.y)).intersection(f)
                if !r.isNull { model.select(rect: r.offsetBy(dx: -press.slot.x, dy: -press.slot.y), frame: press.slot.id, extend: press.extend) }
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
        if event.keyCode == 53, model.drag != nil {
            // Escape cancels a drag; the rest of the gesture is ignored.
            model.cancelDrag()
            dragging = false
            press = nil
            return
        }
        if model.mode == .select, [51, 117].contains(event.keyCode), !model.selectedPaths.isEmpty, !event.modifierFlags.contains(.command) {
            model.deleteSelected()
            return
        }
        guard model.mode == .interact, let focused, !event.modifierFlags.contains(.command) else { super.keyDown(with: event); return }
        if model.states.isStateFrame(focused) {
            let named: [UInt16: String] = [36: "Enter", 76: "Enter", 48: "Tab", 51: "Backspace", 117: "Delete", 53: "Escape", 123: "ArrowLeft", 124: "ArrowRight", 125: "ArrowDown", 126: "ArrowUp"]
            if let key = named[event.keyCode] {
                model.key(event.modifierFlags.contains(.shift) && key == "Tab" ? "Shift+Tab" : key, frame: focused)
                return
            }
        }
        if let text = event.characters, !text.isEmpty { model.text(text, frame: focused) }
    }

    // MARK: Text editing in place

    private var textField: NSTextField?
    private var textTarget: TextEditTarget?

    /// Where the field of the text being edited is, in view points (for the tests).
    var textFieldFrame: CGRect? { textField?.frame }
    var textFieldFontSize: CGFloat? { textField?.font?.pointSize }

    func beginTextEdit(_ t: TextEditTarget) {
        endTextEdit(commit: true)
        guard let slot = model.allSlots.first(where: { $0.id == t.frame }) else { return }
        let f = NSTextField(frame: .zero)
        f.stringValue = t.text
        f.font = NSFont.systemFont(ofSize: max(11, t.fontSize * zoom))
        f.isBordered = false
        f.focusRingType = .none
        f.drawsBackground = true
        f.backgroundColor = .white
        f.textColor = .black
        f.wantsLayer = true
        f.layer?.borderColor = NSColor.systemOrange.cgColor
        f.layer?.borderWidth = 2
        f.cell?.usesSingleLineMode = false
        f.cell?.wraps = true
        f.delegate = self
        let w = max(80, t.rect.width * zoom), h = max(22, t.fontSize * zoom * 1.3, t.rect.height * zoom)
        f.frame = CGRect(x: pan.x + (slot.x + t.rect.minX) * zoom, y: pan.y + (slot.y + t.rect.minY) * zoom, width: w + 8, height: h)
        addSubview(f)
        textField = f
        textTarget = t
        window?.makeFirstResponder(f)
        f.currentEditor()?.selectAll(nil)
        model.choose(path: t.path, frame: t.frame, extend: false)
    }

    func endTextEdit(commit: Bool) {
        guard let f = textField, let t = textTarget else { return }
        textField = nil
        textTarget = nil
        let text = f.stringValue
        f.delegate = nil
        f.removeFromSuperview()
        window?.makeFirstResponder(self)
        if commit { model.commitText(t, text) }
    }

    /// Types into the open field, then Enter (the tests use this instead of key events).
    func finishTextEdit(with text: String?) {
        if let text { textField?.stringValue = text }
        endTextEdit(commit: true)
    }

    // MARK: Menu of a frame

    override func menu(for event: NSEvent) -> NSMenu? {
        guard let (slot, _) = model.slot(at: worldPoint(event)) else { return nil }
        let m = NSMenu()
        func add(_ title: String, _ action: @escaping () -> Void) {
            let i = NSMenuItem(title: title, action: #selector(runMenu(_:)), keyEquivalent: "")
            i.target = self
            i.representedObject = action
            m.addItem(i)
        }
        add("Reset to state") { [model] in model.states.reset(slot.id) }
        if let state = slot.state {
            m.addItem(.separator())
            add("Copy State") { [model] in model.states.copy(state) }
            for (title, part) in [("Mocks", "network"), ("Storage and auth", "storage"), ("Environment", "environment"), ("UI", "ui"), ("Steps", "steps")] {
                add("Copy \(title)") { [model] in model.states.copy(state, parts: part == "storage" ? ["storage", "auth"] : [part]) }
            }
            add("Copy State, resolved (standalone)") { [model] in model.states.copy(state, resolved: true) }
            add("Paste onto this State") { [model] in model.states.paste(onto: state) }
        }
        return m
    }

    @objc private func runMenu(_ item: NSMenuItem) { (item.representedObject as? () -> Void)?() }

    func control(_ control: NSControl, textView: NSTextView, doCommandBy selector: Selector) -> Bool {
        if selector == #selector(NSResponder.insertNewline(_:)) { endTextEdit(commit: true); return true }
        if selector == #selector(NSResponder.cancelOperation(_:)) { endTextEdit(commit: false); return true }
        return false
    }
}
