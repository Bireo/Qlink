import SwiftUI
import UIKit

/// Qlink Remote Control Compact Standard Design System (Zero Liquid Glass, Flat & Sleek Console UI)
enum RemotePalette {
    static let canvasBlack = Color.black
    static let drawerBg = Color(red: 0.086, green: 0.094, blue: 0.114)       // #16181D
    static let railBg = Color(red: 0.075, green: 0.082, blue: 0.102)         // #13151A
    static let cardSurface = Color(red: 0.129, green: 0.141, blue: 0.173)    // #21242C
    static let cardSurfaceAlt = Color(red: 0.165, green: 0.180, blue: 0.216) // #2A2E37
    static let segmentTrack = Color(red: 0.106, green: 0.118, blue: 0.145)   // #1B1E25
    static let primaryBlue = Color(red: 0.220, green: 0.416, blue: 0.969)    // #386AF7
    static let warningOrange = Color(red: 1.0, green: 0.541, blue: 0.239)    // #FF8A3D
    static let onlineGreen = Color(red: 0.133, green: 0.773, blue: 0.369)
    static let dangerRed = Color(red: 0.937, green: 0.267, blue: 0.267)
    static let textPrimary = Color.white
    static let textSecondary = Color.white.opacity(0.65)
    static let textMuted = Color.white.opacity(0.42)
    static let divider = Color.white.opacity(0.08)
    static let border = Color.white.opacity(0.09)
    static let lightBg = Color(red: 0.949, green: 0.957, blue: 0.973)
    static let lightCard = Color.white
    static let lightTextPrimary = Color(red: 0.067, green: 0.094, blue: 0.153)
    static let lightTextSecondary = Color(red: 0.420, green: 0.447, blue: 0.502)
}

extension View {
    func remoteFlatSurface<S: InsettableShape>(
        in shape: S,
        fill: Color = RemotePalette.drawerBg.opacity(0.95),
        stroke: Color = RemotePalette.border
    ) -> some View {
        self
            .background(fill, in: shape)
            .overlay(shape.strokeBorder(stroke, lineWidth: 0.7))
    }

    func remoteCard(cornerRadius: CGFloat = 11) -> some View {
        let shape = RoundedRectangle(cornerRadius: cornerRadius, style: .continuous)
        return self
            .background(RemotePalette.cardSurface, in: shape)
            .overlay(shape.strokeBorder(RemotePalette.border, lineWidth: 0.6))
    }

    func remoteFilledPill<S: InsettableShape>(in shape: S, fill: Color) -> some View {
        self
            .background(fill, in: shape)
            .overlay(shape.strokeBorder(Color.white.opacity(0.10), lineWidth: 0.6))
    }
}

struct RemoteDrawerHeaderView<Trailing: View>: View {
    let title: String
    let onBack: () -> Void
    @ViewBuilder let trailing: () -> Trailing
    @State private var lastBackTapUptime: TimeInterval = 0

    init(title: String, onBack: @escaping () -> Void, @ViewBuilder trailing: @escaping () -> Trailing = { EmptyView() }) {
        self.title = title
        self.onBack = onBack
        self.trailing = trailing
    }

    private func triggerBack() {
        let now = ProcessInfo.processInfo.systemUptime
        guard now - lastBackTapUptime > 0.16 else { return }
        lastBackTapUptime = now
        onBack()
    }

    var body: some View {
        ZStack {
            HStack {
                Button(action: triggerBack) {
                    Image(systemName: "chevron.left")
                        .font(.system(size: 14, weight: .semibold))
                        .foregroundStyle(.white)
                        .frame(width: 28, height: 28)
                        .background(RemotePalette.cardSurfaceAlt, in: Circle())
                        .frame(width: 44, height: 44, alignment: .leading)
                        .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .highPriorityGesture(TapGesture().onEnded { triggerBack() })
                .accessibilityLabel("返回")
                Spacer()
                trailing()
            }
            Text(title)
                .font(.system(size: 14.5, weight: .semibold))
                .foregroundStyle(.white)
                .lineLimit(1)
                .allowsHitTesting(false)
        }
        .frame(height: 44)
        .padding(.horizontal, 10)
    }
}

struct RemoteSectionHeader: View {
    let title: String
    var body: some View {
        Text(title)
            .font(.system(size: 11, weight: .medium))
            .foregroundStyle(RemotePalette.textSecondary)
            .frame(maxWidth: .infinity, alignment: .leading)
            .padding(.leading, 3)
            .padding(.top, 5)
            .padding(.bottom, 2)
    }
}

struct RemoteNavRowView: View {
    let title: String
    var icon: String? = nil
    var subtitle: String? = nil
    var valueText: String? = nil
    var highlightColor: Color? = nil
    let action: () -> Void

    var body: some View {
        let fg = highlightColor ?? RemotePalette.textPrimary
        Button(action: action) {
            HStack(spacing: 9) {
                if let icon {
                    Image(systemName: icon)
                        .font(.system(size: 14.5, weight: .medium))
                        .foregroundStyle(fg)
                        .frame(width: 19)
                }
                VStack(alignment: .leading, spacing: 1.5) {
                    Text(title)
                        .font(.system(size: 13, weight: .medium))
                        .foregroundStyle(fg)
                        .lineLimit(1)
                    if let subtitle, !subtitle.isEmpty {
                        Text(subtitle)
                            .font(.system(size: 10.5))
                            .foregroundStyle(RemotePalette.textSecondary)
                            .fixedSize(horizontal: false, vertical: true)
                    }
                }
                Spacer(minLength: 4)
                if let valueText, !valueText.isEmpty {
                    Text(valueText)
                        .font(.system(size: 12))
                        .foregroundStyle(RemotePalette.textSecondary)
                        .lineLimit(1)
                        .minimumScaleFactor(0.85)
                        .layoutPriority(1)
                }
                Image(systemName: "chevron.right")
                    .font(.system(size: 11, weight: .semibold))
                    .foregroundStyle(RemotePalette.textMuted)
            }
            .padding(.horizontal, 11)
            .padding(.vertical, 9.5)
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
    }
}

struct RemoteSwitchRowView: View {
    let title: String
    var icon: String? = nil
    var subtitle: String? = nil
    var linkTitle: String? = nil
    var onLinkTap: (() -> Void)? = nil
    @Binding var isOn: Bool
    var onChanged: ((Bool) -> Void)? = nil

    var body: some View {
        HStack(spacing: 9) {
            if let icon {
                Image(systemName: icon)
                    .font(.system(size: 14.5, weight: .medium))
                    .foregroundStyle(.white)
                    .frame(width: 19)
            }
            VStack(alignment: .leading, spacing: 2) {
                Text(title)
                    .font(.system(size: 13, weight: .medium))
                    .foregroundStyle(.white)
                if let subtitle, !subtitle.isEmpty {
                    Text(subtitle)
                        .font(.system(size: 10.5))
                        .foregroundStyle(RemotePalette.textSecondary)
                        .fixedSize(horizontal: false, vertical: true)
                }
                if let linkTitle, let onLinkTap {
                    Button(linkTitle, action: onLinkTap)
                        .font(.system(size: 11, weight: .medium))
                        .foregroundStyle(RemotePalette.primaryBlue)
                }
            }
            Spacer(minLength: 6)
            Toggle("", isOn: Binding(
                get: { isOn },
                set: { newVal in
                    if UserDefaults.standard.object(forKey: "qlink.km.haptic") as? Bool ?? true {
                        UISelectionFeedbackGenerator().selectionChanged()
                    }
                    isOn = newVal
                    onChanged?(newVal)
                }
            ))
            .labelsHidden()
            .scaleEffect(0.86)
            .tint(RemotePalette.primaryBlue)
        }
        .padding(.horizontal, 11)
        .padding(.vertical, 8)
    }
}

struct RemoteSegmentedBarView: View {
    struct Option: Identifiable {
        let id: Int
        let title: String
        let subtitle: String?
        let dimmed: Bool
        init(_ id: Int, _ title: String, _ subtitle: String? = nil, dimmed: Bool = false) {
            self.id = id
            self.title = title
            self.subtitle = subtitle
            self.dimmed = dimmed
        }
    }

    let options: [Option]
    let selectedIndex: Int
    var height: CGFloat = 34
    let onSelect: (Int) -> Void

    var body: some View {
        HStack(spacing: 2) {
            ForEach(options) { opt in
                let isSel = opt.id == selectedIndex
                Button {
                    if opt.id != selectedIndex,
                       UserDefaults.standard.object(forKey: "qlink.km.haptic") as? Bool ?? true {
                        UISelectionFeedbackGenerator().selectionChanged()
                    }
                    withAnimation(.easeOut(duration: 0.16)) {
                        onSelect(opt.id)
                    }
                } label: {
                    VStack(spacing: 1) {
                        Text(opt.title)
                            .font(.system(size: 12, weight: isSel ? .semibold : .medium))
                            .foregroundStyle(
                                opt.dimmed
                                    ? Color.white.opacity(isSel ? 0.62 : 0.36)
                                    : (isSel ? .white : Color.white.opacity(0.78))
                            )
                            .lineLimit(1)
                            .minimumScaleFactor(0.75)
                        if let sub = opt.subtitle {
                            Text(sub)
                                .font(.system(size: 9))
                                .foregroundStyle(
                                    opt.dimmed
                                        ? Color.white.opacity(0.42)
                                        : (isSel ? Color.white.opacity(0.88) : RemotePalette.textMuted)
                                )
                                .lineLimit(1)
                                .minimumScaleFactor(0.75)
                        }
                    }
                    .padding(.horizontal, 2)
                    .frame(maxWidth: .infinity, maxHeight: .infinity)
                    .background(
                        RoundedRectangle(cornerRadius: 6.5, style: .continuous)
                            .fill(isSel ? (opt.dimmed ? RemotePalette.primaryBlue.opacity(0.45) : RemotePalette.primaryBlue) : Color.clear)
                    )
                    .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
            }
        }
        .padding(2.5)
        .frame(height: height)
        .background(RemotePalette.segmentTrack, in: RoundedRectangle(cornerRadius: 8.5, style: .continuous))
        .overlay(
            RoundedRectangle(cornerRadius: 8.5, style: .continuous)
                .strokeBorder(RemotePalette.border, lineWidth: 0.6)
        )
    }
}

struct RemoteQuickTileButton: View {
    let icon: String
    let label: String
    var active: Bool = false
    let action: () -> Void

    var body: some View {
        Button {
            if UserDefaults.standard.object(forKey: "qlink.km.haptic") as? Bool ?? true {
                UIImpactFeedbackGenerator(style: .light).impactOccurred(intensity: 0.75)
            }
            action()
        } label: {
            VStack(spacing: 5) {
                ZStack {
                    Circle()
                        .fill(active ? Color.white.opacity(0.22) : Color.white.opacity(0.09))
                        .frame(width: 28, height: 28)
                    Image(systemName: icon)
                        .font(.system(size: 13.5, weight: .semibold))
                        .foregroundStyle(.white)
                }
                Text(label)
                    .font(.system(size: 10.5, weight: .medium))
                    .foregroundStyle(active ? .white : Color.white.opacity(0.9))
                    .lineLimit(1)
            }
            .frame(width: 64, height: 58)
            .background(
                active ? RemotePalette.primaryBlue : RemotePalette.cardSurfaceAlt,
                in: RoundedRectangle(cornerRadius: 14, style: .continuous)
            )
            .overlay(
                RoundedRectangle(cornerRadius: 14, style: .continuous)
                    .strokeBorder(active ? Color.white.opacity(0.26) : RemotePalette.border, lineWidth: 0.7)
            )
        }
        .buttonStyle(.plain)
    }
}

struct RemoteSliderRowView: View {
    let title: String
    @Binding var value: Double
    let range: ClosedRange<Double>
    var valueLabel: String? = nil
    var onEditingEnded: (() -> Void)? = nil

    var body: some View {
        VStack(alignment: .leading, spacing: 2) {
            HStack {
                Text(title)
                    .font(.system(size: 12.5, weight: .medium))
                    .foregroundStyle(.white)
                Spacer()
                if let valueLabel {
                    Text(valueLabel)
                        .font(.system(size: 11.5))
                        .foregroundStyle(RemotePalette.textSecondary)
                }
            }
            Slider(
                value: $value,
                in: range,
                onEditingChanged: { editing in
                    if !editing { onEditingEnded?() }
                }
            )
            .tint(RemotePalette.primaryBlue)
        }
        .padding(.horizontal, 11)
        .padding(.vertical, 7)
    }
}

struct RemoteRowDividerView: View {
    var body: some View {
        Rectangle()
            .fill(RemotePalette.divider)
            .frame(height: 0.6)
            .padding(.horizontal, 11)
    }
}
