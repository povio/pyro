import SwiftUI

/// The side panel: mode, the selected element, a few style edits, and what was measured.
struct Panel: View {
    @ObservedObject var model: StudioModel

    private let swatches: [(String, Color)] = [
        ("rgb(220, 31, 38)", .red), ("rgb(240, 170, 0)", .orange), ("rgb(16, 150, 90)", .green),
        ("rgb(20, 110, 220)", .blue), ("rgb(20, 20, 24)", .black), ("rgb(255, 255, 255)", .white),
    ]

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 16) {
                Picker("Mode", selection: $model.mode) {
                    ForEach(Mode.allCases) { Text($0.rawValue).tag($0) }
                }
                .pickerStyle(.segmented)
                .labelsHidden()
                Text(model.mode == .select
                    ? "Click an element to select it in every frame. Drag or scroll to pan, pinch or ⌘-scroll to zoom."
                    : "Clicks, scrolling and typing go to the page.")
                    .font(.callout).foregroundStyle(.secondary)

                Divider()
                if let s = model.selection {
                    VStack(alignment: .leading, spacing: 6) {
                        Text("<\(s.tag)>").font(.system(.title3, design: .monospaced)).bold()
                        if !s.classes.isEmpty {
                            Text(s.classes).font(.system(.caption, design: .monospaced)).foregroundStyle(.secondary).lineLimit(4)
                        }
                        Text("\(Int(s.width)) × \(Int(s.height))").font(.callout)
                        Text(s.source ?? "No source stamp (data-pyro-src) on this element").font(.caption).foregroundStyle(.secondary)
                    }
                    row("Background") { v in model.setStyle("background-color", v) }
                    row("Text") { v in model.setStyle("color", v) }
                    HStack {
                        Text("Radius").frame(width: 84, alignment: .leading)
                        ForEach([0, 6, 12, 24], id: \.self) { r in
                            Button("\(r)") { model.setStyle("border-radius", "\(r)px") }
                        }
                    }
                    HStack {
                        Text("Padding").frame(width: 84, alignment: .leading)
                        ForEach([0, 8, 16, 32], id: \.self) { p in
                            Button("\(p)") { model.setStyle("padding", "\(p)px") }
                        }
                    }
                    Button("Clear these edits") {
                        for p in ["background-color", "color", "border-radius", "padding"] { model.setStyle(p, "") }
                    }
                } else {
                    Text("Nothing selected").foregroundStyle(.secondary)
                }

                Divider()
                Text("Measured").font(.headline)
                metric("Style edit → pixels, all frames", model.editMs.map { String(format: "%.1f ms", $0) }, target: "< 50 ms")
                metric("Hover hit test", model.hoverUs.map { String(format: "%.2f ms", $0 / 1000) }, target: "< 16 ms")
                ForEach(model.slots) { slot in
                    if let st = model.stats[slot.id] {
                        VStack(alignment: .leading, spacing: 2) {
                            Text(slot.name).font(.callout).bold()
                            Text(String(format: "paint %.1f  raster %.1f  copy %.1f ms", st.paintMs, st.rasterMs, st.copyMs))
                            Text("\(st.frames) frames, \(st.full) full, \(st.frames - st.full) dirty tile")
                        }
                        .font(.system(.caption, design: .monospaced))
                    }
                }
                Divider()
                Text(model.status).font(.caption).foregroundStyle(.secondary)
            }
            .padding(16)
        }
    }

    private func row(_ title: String, _ set: @escaping (String) -> Void) -> some View {
        HStack {
            Text(title).frame(width: 84, alignment: .leading)
            ForEach(swatches, id: \.0) { value, color in
                Button { set(value) } label: {
                    RoundedRectangle(cornerRadius: 5).fill(color).frame(width: 22, height: 22)
                        .overlay(RoundedRectangle(cornerRadius: 5).stroke(.gray.opacity(0.5)))
                }
                .buttonStyle(.plain)
            }
        }
    }

    private func metric(_ name: String, _ value: String?, target: String) -> some View {
        VStack(alignment: .leading, spacing: 1) {
            Text(name).font(.callout)
            HStack {
                Text(value ?? "not measured yet").font(.system(.body, design: .monospaced)).bold()
                Spacer()
                Text("target \(target)").font(.caption).foregroundStyle(.secondary)
            }
        }
    }
}
