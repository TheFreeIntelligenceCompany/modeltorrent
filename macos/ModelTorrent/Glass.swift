import SwiftUI

// Every Liquid Glass call lives in this file, behind #available(macOS 26, *).
// On macOS 15 the same modifiers fall back to materials.
// Glass belongs on the control layer only (floating controls); content rows and charts stay plain.

/// Glass capsule (or rounded rect) behind a floating control.
struct GlassSurface: ViewModifier {
    var cornerRadius: CGFloat? = nil   // nil = capsule
    @Environment(\.accessibilityReduceTransparency) private var reduceTransparency
    @Environment(\.colorSchemeContrast) private var contrast

    func body(content: Content) -> some View {
        let shape = cornerRadius.map { AnyShape(RoundedRectangle(cornerRadius: $0, style: .continuous)) } ?? AnyShape(Capsule())
        Group {
            if #available(macOS 26, *) {
                // The system adapts real glass to Reduce Transparency and Increase Contrast itself.
                content.glassEffect(.regular, in: shape)
            } else if reduceTransparency {
                content.background(Color(nsColor: .windowBackgroundColor), in: shape)
            } else {
                content.background(.regularMaterial, in: shape)
                    .shadow(color: .black.opacity(0.12), radius: 8, y: 2)
            }
        }
        .overlay {
            if contrast == .increased { shape.stroke(Color.primary.opacity(0.5), lineWidth: 1) }
        }
    }
}

/// Groups adjacent glass elements so they render and morph as one (GlassEffectContainer on 26).
struct GlassGroup<Content: View>: View {
    var spacing: CGFloat = 8
    @ViewBuilder var content: Content

    var body: some View {
        if #available(macOS 26, *) {
            GlassEffectContainer(spacing: spacing) { content }
        } else {
            content
        }
    }
}

struct GlassButton: ViewModifier {
    var prominent = false
    func body(content: Content) -> some View {
        if #available(macOS 26, *) {
            if prominent { content.buttonStyle(.glassProminent) } else { content.buttonStyle(.glass) }
        } else {
            if prominent { content.buttonStyle(.borderedProminent) } else { content.buttonStyle(.bordered) }
        }
    }
}

extension View {
    func glassSurface(cornerRadius: CGFloat? = nil) -> some View { modifier(GlassSurface(cornerRadius: cornerRadius)) }
    func glassButton(prominent: Bool = false) -> some View { modifier(GlassButton(prominent: prominent)) }
}
