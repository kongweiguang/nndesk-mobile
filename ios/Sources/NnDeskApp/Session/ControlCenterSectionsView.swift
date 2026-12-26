// @author kongweiguang
#if canImport(SwiftUI) && canImport(UIKit)
import Foundation
import NnDeskIOSCore
import NnDeskIOSMedia
import SwiftUI
import UIKit

/// 控制中心下半部「屏幕与虚拟屏管理」、「画质与高刷帧率」及「声音、按需麦克风权限与隐私安全」分区（`ControlCenterSectionsView`）：
/// - 多显示器流式胶囊条 + `+ 虚拟屏`（最多 5 屏，虚拟屏右侧附 `×` 一键销毁）、自适应手机比例、DPI `100%..200%`；
/// - 画质档位与动态高刷档位（按 `store.maxScreenFps` 如实开放 `30..120fps`）；
/// - 开启麦克风时按需申请系统录音权限，被拒时优雅回退并提供一键跳转系统设置入口，绝不崩溃。
@MainActor
struct ControlCenterSectionsView: View {
    @Environment(\.nnDeskColors) private var colors
    @Environment(\.nnDeskMetrics) private var metrics
    @Environment(\.displayScale) private var displayScale

    @Bindable var store: RemoteSessionStore
    let containerSize: CGSize
    let onDismissDrawer: () -> Void

    @State private var micPermissionDeniedHint: Bool = false

    private static let dpiScaleTiers: [Int32] = [100, 125, 150, 175, 200]

    private var activeDisplay: RemoteDisplayItem? {
        store.snapshot.displays.first(where: { $0.id == store.snapshot.activeDisplayId })
            ?? store.snapshot.displays.first
    }

    var body: some View {
        VStack(alignment: .leading, spacing: CGFloat(metrics.md)) {
            displayManagementSection

            Rectangle()
                .fill(colors.border)
                .frame(height: CGFloat(metrics.hairline))

            qualityAndFrameRateSection

            Rectangle()
                .fill(colors.border)
                .frame(height: CGFloat(metrics.hairline))

            audioAndSecuritySection
        }
    }

    // MARK: - 1. 多显示器与虚拟屏管理

    private var displayManagementSection: some View {
        let caps = store.snapshot.capabilities
        let canAddVirtual = caps.supportsVirtualDisplay && store.snapshot.displays.count < 5
        let addShape = RoundedRectangle(cornerRadius: CGFloat(metrics.radiusCtrl), style: .continuous)

        return VStack(alignment: .leading, spacing: 8) {
            sectionTitle("屏幕管理")

            FlowWrapLayout(horizontalSpacing: 6, verticalSpacing: 6) {
                ForEach(store.snapshot.displays) { disp in
                    displayTabPill(disp)
                }

                if canAddVirtual {
                    Button {
                        UIImpactFeedbackGenerator(style: .light).impactOccurred()
                        Task {
                            await store.createVirtualDisplay(width: 1920, height: 1080, refreshHz: 60)
                        }
                    } label: {
                        HStack(spacing: 4) {
                            Image(systemName: "plus")
                                .font(.system(size: 13, weight: .semibold))
                            Text("虚拟屏")
                                .font(.system(size: CGFloat(metrics.fontSm), weight: .medium))
                        }
                        .foregroundStyle(colors.accent)
                        .padding(.horizontal, 12)
                        .frame(minHeight: CGFloat(metrics.minTouchTarget))
                        .background(addShape.fill(colors.surfaceSubtle))
                        .overlay(addShape.strokeBorder(colors.borderStrong, lineWidth: CGFloat(metrics.hairline)))
                    }
                    .buttonStyle(.plain)
                    .accessibilityLabel("新增虚拟显示器")
                }
            }

            let adaptiveSubtitle: String = {
                let snap = store.snapshot
                if snap.adaptiveDisplayPending && snap.adaptiveDisplayExclusive {
                    return "正在切换独占虚拟屏并收拢窗口…"
                }
                if snap.adaptiveDisplayPending && !snap.adaptiveDisplayEnabled {
                    return "正在卸载独占虚拟屏并恢复物理显示器…"
                }
                if snap.adaptiveDisplayPending {
                    return "正在挂载自适应虚拟屏…"
                }
                if snap.adaptiveDisplayEnabled && snap.adaptiveDisplayExclusive {
                    return snap.remoteOs == .macOS
                        ? "已独占虚拟屏：物理屏已镜像至匹配当前设备比例的虚拟屏"
                        : "已独占虚拟屏：物理屏已关闭，全部窗口已收拢至此屏幕"
                }
                return "自动创建匹配当前设备长宽比的无黑边虚拟桌面"
            }()

            let computeAdaptiveParams: () -> (Int32, Int32, Int32) = {
                let scale = max(displayScale, 2.0)
                let wPx = max(Int32((containerSize.width * scale).rounded()), 360)
                let hPx = max(Int32((containerSize.height * scale).rounded()), 360)
                let hz = min(max(store.maxScreenFps, 30), 120)
                return (wPx, hPx, hz)
            }

            let canMutate = store.snapshot.canMutateRemote
            ControlCenterSwitchRow(
                title: "自适应手机屏幕比例",
                subtitle: adaptiveSubtitle,
                isOn: store.snapshot.adaptiveDisplayEnabled,
                isEnabled: caps.supportsVirtualDisplay && canMutate
            ) { wantEnable in
                let (wPx, hPx, hz) = computeAdaptiveParams()
                let keepExclusive = wantEnable && store.snapshot.adaptiveDisplayExclusive
                Task {
                    await store.setAdaptiveDisplay(
                        wantEnable,
                        screenWidthPx: wPx,
                        screenHeightPx: hPx,
                        refreshHz: hz,
                        exclusive: keepExclusive
                    )
                }
            }

            if caps.supportsVirtualDisplay && (store.snapshot.remoteOs == .windows || store.snapshot.remoteOs == .macOS) {
                HStack(spacing: 8) {
                    selectableChip(
                        title: "扩展副屏",
                        selected: store.snapshot.adaptiveDisplayEnabled && !store.snapshot.adaptiveDisplayExclusive
                    ) {
                        let (wPx, hPx, hz) = computeAdaptiveParams()
                        Task {
                            await store.setAdaptiveDisplay(
                                true,
                                screenWidthPx: wPx,
                                screenHeightPx: hPx,
                                refreshHz: hz,
                                exclusive: false
                            )
                        }
                    }
                    selectableChip(
                        title: (store.snapshot.adaptiveDisplayPending && store.snapshot.adaptiveDisplayExclusive)
                            ? "独占切换中…"
                            : "独占超级屏",
                        selected: store.snapshot.adaptiveDisplayEnabled && store.snapshot.adaptiveDisplayExclusive
                    ) {
                        let (wPx, hPx, hz) = computeAdaptiveParams()
                        Task {
                            await store.setAdaptiveDisplay(
                                true,
                                screenWidthPx: wPx,
                                screenHeightPx: hPx,
                                refreshHz: hz,
                                exclusive: true
                            )
                        }
                    }
                }
                .disabled(!canMutate)
                .opacity(canMutate ? 1.0 : 0.45)
                Text(
                    store.snapshot.remoteOs == .macOS
                        ? "macOS 独占模式会将物理屏镜像到贴合设备比例的虚拟屏并收拢全部窗口，退出时自动解除镜像恢复原分辨率。"
                        : "Windows 独占模式会关闭物理显示器并将窗口收拢到虚拟屏，优先原地改分辨率；退出时自动恢复物理屏。"
                )
                .font(.system(size: CGFloat(metrics.fontXs)))
                .foregroundStyle(colors.subtle)
            }

            ControlCenterWindowFitSection(
                store: store,
                containerSize: containerSize
            )

            if caps.supportsDisplayScaleSwitch, let activeDisplay {
                Text("远端系统缩放 (DPI)")
                    .font(.system(size: CGFloat(metrics.fontXs), weight: .medium))
                    .foregroundStyle(colors.subtle)

                HStack(spacing: 6) {
                    ForEach(Self.dpiScaleTiers, id: \.self) { pct in
                        selectableChip(
                            title: "\(pct)%",
                            selected: activeDisplay.dpiScalePercent == pct
                        ) {
                            Task {
                                await store.setDisplayDpiScale(displayId: activeDisplay.id, scalePercent: pct)
                            }
                        }
                    }
                }
            }
        }
    }

    private func displayTabPill(_ disp: RemoteDisplayItem) -> some View {
        let selected = disp.id == store.snapshot.activeDisplayId
        let shape = RoundedRectangle(cornerRadius: CGFloat(metrics.radiusCtrl), style: .continuous)
        let titleText: String = {
            if let model = disp.modelName, !model.isEmpty, model != disp.name {
                return "\(disp.name) · \(model)"
            }
            return disp.isVirtual ? "\(disp.name) (虚拟)" : disp.name
        }()

        return HStack(spacing: 4) {
            Button {
                UIImpactFeedbackGenerator(style: .light).impactOccurred()
                Task { await store.switchDisplay(disp.id) }
            } label: {
                Text(titleText)
                    .font(.system(size: CGFloat(metrics.fontSm), weight: selected ? .semibold : .medium))
                    .foregroundStyle(selected ? colors.accent : colors.foreground)
                    .lineLimit(1)
                    .padding(.leading, 12)
                    .padding(.trailing, disp.isVirtual ? 4 : 12)
                    .frame(minHeight: CGFloat(metrics.minTouchTarget))
            }
            .buttonStyle(.plain)

            if disp.isVirtual {
                Button {
                    UIImpactFeedbackGenerator(style: .medium).impactOccurred()
                    Task { await store.removeVirtualDisplay(disp.id) }
                } label: {
                    Image(systemName: "xmark")
                        .font(.system(size: 11, weight: .bold))
                        .foregroundStyle(colors.muted)
                        .frame(width: 36, height: CGFloat(metrics.minTouchTarget))
                        .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .accessibilityLabel("销毁虚拟显示器 \(disp.name)")
            }
        }
        .background(shape.fill(selected ? colors.selected : colors.surfaceSubtle))
        .overlay(
            shape.strokeBorder(selected ? colors.accent : colors.border, lineWidth: CGFloat(metrics.hairline))
        )
    }

    // MARK: - 2. 画质与高刷档位

    private var qualityAndFrameRateSection: some View {
        let fpsTiers = SessionViewportMath.supportedFpsTiers(maxScreenFps: store.maxScreenFps)

        return VStack(alignment: .leading, spacing: 8) {
            sectionTitle("画质与帧率")

            HStack(spacing: 6) {
                ForEach(StreamQualityPreset.allCases, id: \.rawValue) { preset in
                    selectableChip(
                        title: preset.displayTitle,
                        selected: store.snapshot.qualityPreset == preset
                    ) {
                        Task {
                            await store.setStreamQuality(preset: preset, targetFps: store.snapshot.targetFps)
                        }
                    }
                }
            }

            HStack(spacing: 6) {
                ForEach(fpsTiers, id: \.self) { fps in
                    selectableChip(
                        title: "\(fps)fps",
                        selected: store.snapshot.targetFps == fps
                    ) {
                        Task {
                            await store.setStreamQuality(preset: store.snapshot.qualityPreset, targetFps: fps)
                        }
                    }
                }
            }

            ControlCenterSwitchRow(
                title: "强制安全中转",
                subtitle: "跨网丢包波动时切换加密中继提升稳定性",
                isOn: store.snapshot.forceRelay,
                isEnabled: true
            ) { next in
                Task { await store.setForceRelay(next) }
            }
        }
    }

    // MARK: - 3. 声音、麦克风按需权限与隐私安全

    private var audioAndSecuritySection: some View {
        let caps = store.snapshot.capabilities
        let isControllable = store.snapshot.canMutateRemote
        let cadEnabled = caps.supportsCtrlAltDel && isControllable
        let cadShape = RoundedRectangle(cornerRadius: CGFloat(metrics.radiusCtrl), style: .continuous)

        return VStack(alignment: .leading, spacing: 6) {
            sectionTitle("声音与隐私安全")

            ControlCenterSwitchRow(
                title: "本地静音",
                subtitle: "关闭本机扬声器播放远端电脑声音",
                isOn: store.snapshot.localAudioMuted,
                isEnabled: caps.supportsSystemAudio
            ) { muted in
                Task { await store.setLocalAudioMuted(muted) }
            }

            ControlCenterSwitchRow(
                title: "麦克风对讲",
                subtitle: "将本机麦克风实时重采样编码发送至远端电脑",
                isOn: store.snapshot.micPassthroughEnabled,
                isEnabled: caps.supportsMicPassthrough && isControllable
            ) { wantEnable in
                if !wantEnable {
                    micPermissionDeniedHint = false
                    Task { await store.setMicPassthrough(false) }
                } else {
                    Task {
                        let granted = await CoreAudioSessionEngine.requestMicrophonePermission()
                        if granted {
                            micPermissionDeniedHint = false
                            await store.setMicPassthrough(true)
                        } else {
                            micPermissionDeniedHint = true
                            await store.setMicPassthrough(false)
                        }
                    }
                }
            }

            if micPermissionDeniedHint {
                micDeniedGuidanceRow
            }

            ControlCenterSwitchRow(
                title: "被控端静音运行",
                subtitle: "静音远端电脑物理音箱，本机仍可正常收听",
                isOn: store.snapshot.hostAudioMuted,
                isEnabled: caps.supportsHostMute && store.snapshot.canMutateRemote
            ) { muted in
                Task { await store.setHostAudioMuted(muted) }
            }

            ControlCenterSwitchRow(
                title: "被控端防窥黑屏",
                subtitle: "在远端电脑物理显示器开启隐私黑幕防旁人窥视",
                isOn: store.snapshot.privacyCurtainEnabled,
                isEnabled: caps.supportsPrivacyScreen
            ) { curtain in
                Task { await store.setPrivacyCurtain(curtain) }
            }

            ControlCenterSwitchRow(
                title: "结束自动锁屏",
                subtitle: "断开本次远控时自动锁定被控电脑系统桌面",
                isOn: store.snapshot.autoLockOnDisconnect,
                isEnabled: true
            ) { autoLock in
                Task { await store.setAutoLockOnDisconnect(autoLock) }
            }

            ControlCenterSwitchRow(
                title: "显示网络状态微胶囊",
                subtitle: "在右上角常驻展示 P2P/Relay · 延迟 · 帧率",
                isOn: store.hudVisible,
                isEnabled: true
            ) { visible in
                store.hudVisible = visible
            }

            Button {
                UIImpactFeedbackGenerator(style: .medium).impactOccurred()
                onDismissDrawer()
                Task { await store.sendPowerAction(.sendCtrlAltDel) }
            } label: {
                Text("发送 Ctrl + Alt + Del")
                    .font(.system(size: CGFloat(metrics.fontBody), weight: .medium))
                    .foregroundStyle(cadEnabled ? colors.foreground : colors.subtle)
                    .frame(maxWidth: .infinity, minHeight: CGFloat(metrics.minTouchTarget))
                    .background(cadShape.fill(colors.surfaceSubtle))
                    .overlay(cadShape.strokeBorder(colors.borderStrong, lineWidth: CGFloat(metrics.hairline)))
                    .contentShape(cadShape)
            }
            .buttonStyle(.plain)
            .disabled(!cadEnabled)
            .padding(.top, 4)
        }
    }

    private var micDeniedGuidanceRow: some View {
        let shape = RoundedRectangle(cornerRadius: CGFloat(metrics.radiusCtrl), style: .continuous)
        return HStack(spacing: 8) {
            Text("未授予麦克风权限，对讲未开启")
                .font(.system(size: CGFloat(metrics.fontXs)))
                .foregroundStyle(colors.danger)
                .frame(maxWidth: .infinity, alignment: .leading)

            Button {
                if let url = URL(string: UIApplication.openSettingsURLString) {
                    UIApplication.shared.open(url)
                }
            } label: {
                Text("去设置")
                    .font(.system(size: CGFloat(metrics.fontXs), weight: .semibold))
                    .foregroundStyle(colors.accent)
                    .padding(.horizontal, 8)
                    .padding(.vertical, 6)
            }
            .buttonStyle(.plain)
        }
        .padding(.horizontal, 10)
        .padding(.vertical, 6)
        .background(shape.fill(colors.dangerSoft))
        .overlay(shape.strokeBorder(colors.danger.opacity(0.35), lineWidth: CGFloat(metrics.hairline)))
    }

    private func sectionTitle(_ text: String) -> some View {
        Text(text)
            .font(.system(size: CGFloat(metrics.fontSm), weight: .semibold))
            .foregroundStyle(colors.muted)
    }

    private func selectableChip(
        title: String,
        selected: Bool,
        action: @escaping () -> Void
    ) -> some View {
        let shape = RoundedRectangle(cornerRadius: CGFloat(metrics.radiusCtrl), style: .continuous)
        return Button {
            UIImpactFeedbackGenerator(style: .light).impactOccurred()
            action()
        } label: {
            Text(title)
                .font(.system(size: CGFloat(metrics.fontXs), weight: selected ? .semibold : .medium))
                .foregroundStyle(selected ? colors.accent : colors.foreground)
                .lineLimit(1)
                .minimumScaleFactor(0.8)
                .padding(.horizontal, 4)
                .frame(maxWidth: .infinity, minHeight: CGFloat(metrics.minTouchTarget))
                .background(shape.fill(selected ? colors.selected : colors.surfaceSubtle))
                .overlay(
                    shape.strokeBorder(selected ? colors.accent : colors.border, lineWidth: CGFloat(metrics.hairline))
                )
                .contentShape(shape)
        }
        .buttonStyle(.plain)
    }
}

/// 控制中心内统一高对比开关行（整行满足 `>= 48pt` 触控热区）。
@MainActor
struct ControlCenterSwitchRow: View {
    @Environment(\.nnDeskColors) private var colors
    @Environment(\.nnDeskMetrics) private var metrics

    let title: String
    let subtitle: String?
    let isOn: Bool
    let isEnabled: Bool
    let onToggle: (Bool) -> Void

    var body: some View {
        HStack(spacing: 10) {
            VStack(alignment: .leading, spacing: 2) {
                Text(title)
                    .font(.system(size: CGFloat(metrics.fontBody), weight: .medium))
                    .foregroundStyle(isEnabled ? colors.foreground : colors.subtle)

                if let subtitle, !subtitle.isEmpty {
                    Text(subtitle)
                        .font(.system(size: CGFloat(metrics.fontMicro)))
                        .foregroundStyle(colors.muted)
                        .fixedSize(horizontal: false, vertical: true)
                }
            }
            .frame(maxWidth: .infinity, alignment: .leading)

            Toggle(
                "",
                isOn: Binding(
                    get: { isOn },
                    set: { next in
                        guard isEnabled else { return }
                        onToggle(next)
                    }
                )
            )
            .labelsHidden()
            .tint(colors.accent)
            .disabled(!isEnabled)
        }
        .frame(minHeight: CGFloat(metrics.minTouchTarget))
    }
}
#endif
