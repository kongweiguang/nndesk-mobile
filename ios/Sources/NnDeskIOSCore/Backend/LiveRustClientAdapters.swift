// @author kongweiguang

import Foundation
import NnDeskMobileCore

// MARK: - 工具层 DTO 转换补充

extension LiveRustTypeMappers {
    static func toRemoteAppItem(_ item: MobileRemoteAppItem) -> RemoteAppItem {
        RemoteAppItem(
            name: item.name,
            executablePath: item.executablePath,
            iconKey: item.iconKey,
            args: item.args,
            isCustom: false,
            englishName: item.englishName,
            isRunning: item.isRunning,
            windowTitles: item.windowTitles
        )
    }

    static func fromRemoteAppItem(_ item: RemoteAppItem) -> MobileRemoteAppItem {
        MobileRemoteAppItem(
            name: item.name,
            executablePath: item.executablePath,
            iconKey: item.iconKey,
            args: item.args,
            englishName: item.englishName,
            isRunning: item.isRunning,
            windowTitles: item.windowTitles
        )
    }

    static func toLocalPortCheck(_ check: MobileLocalPortCheck) -> LocalPortCheckResult {
        LocalPortCheckResult(
            requestedPort: Int(check.requestedPort),
            available: check.available,
            suggestedPort: Int(check.suggestedPort),
            reason: check.reason
        )
    }

    static func toTerminalSessionTab(_ s: MobileTerminalSessionInfo) -> TerminalSessionTab {
        TerminalSessionTab(
            sessionId: s.sessionId,
            name: s.name,
            shell: s.shell,
            rows: s.rows,
            cols: s.cols,
            createdAtUnixSecs: s.createdAtUnixSecs,
            alive: s.alive
        )
    }

    static func toTerminalGrid(_ g: MobileTerminalGridSnapshot) -> TerminalGridSnapshot {
        let cells = g.cells.map { c -> TerminalCellItem in
            let fg: TerminalCellColor = switch c.fgKind {
            case .default: .default
            case .ansi16: .ansi(Int(c.fgAnsiIndex))
            case .rgb: .rgb(UInt8(clamping: c.fgR), UInt8(clamping: c.fgG), UInt8(clamping: c.fgB))
            }
            let bg: TerminalCellColor = switch c.bgKind {
            case .default: .default
            case .ansi16: .ansi(Int(c.bgAnsiIndex))
            case .rgb: .rgb(UInt8(clamping: c.bgR), UInt8(clamping: c.bgG), UInt8(clamping: c.bgB))
            }
            return TerminalCellItem(
                text: c.text,
                foreground: fg,
                background: bg,
                flagsBitmask: c.flagsBitmask
            )
        }
        return TerminalGridSnapshot(
            sessionId: g.sessionId,
            rows: g.rows,
            cols: g.cols,
            cursorRow: g.cursorRow,
            cursorCol: g.cursorCol,
            cursorVisible: g.cursorVisible,
            isAlternateScreen: g.isAlternateScreen,
            scrollOffset: g.scrollOffset,
            scrollbackLen: g.scrollbackLen,
            title: g.title,
            cells: cells
        )
    }

    static func toDirectoryListing(_ d: MobileFsDirectoryListing) -> RemoteDirectoryListing {
        let entries = d.entries.map { e in
            let kind: RemoteFsEntryKind = switch e.kind {
            case .drive: .drive
            case .directory: .directory
            case .file: .file
            }
            return RemoteFileEntry(
                name: e.name,
                path: e.path,
                kind: kind,
                sizeBytes: e.sizeBytes,
                modifiedUnixSecs: e.modifiedUnixSecs
            )
        }
        return RemoteDirectoryListing(path: d.path, parent: d.parent, entries: entries)
    }

    static func toTransferItem(_ item: MobileTransferItem) -> FileTransferTaskItem {
        let dir: FileTransferDirection = (item.direction == .upload) ? .upload : .download
        let st: FileTransferTaskState = switch item.state {
        case .queued: .queued
        case .inProgress: .inProgress
        case .paused: .paused
        case .verifying: .verifying
        case .completed: .completed
        case .cancelled: .cancelled
        case .failed: .failed
        }
        return FileTransferTaskItem(
            transferId: item.transferId,
            direction: dir,
            fileName: item.fileName,
            localPath: item.localPath,
            remotePath: item.remotePath,
            totalBytes: item.totalBytes,
            transferredBytes: item.transferredBytes,
            bytesPerSec: item.bytesPerSec,
            progressRatio: item.progressRatio,
            state: st,
            blake3Hex: item.blake3Hex,
            blake3Verified: item.blake3Verified,
            errorMessage: item.errorMessage
        )
    }

    static func toTunnelItem(_ t: MobilePortForwardTunnel) -> PortForwardTunnelItem {
        let st: PortTunnelState = switch t.state {
        case .starting: .starting
        case .listening: .listening
        case .stopped: .stopped
        case .error: .error
        }
        return PortForwardTunnelItem(
            ruleId: t.ruleId,
            name: t.name,
            bindHost: t.bindHost,
            localPort: Int(t.localPort),
            remoteHost: t.remoteHost,
            remotePort: Int(t.remotePort),
            enabled: t.enabled,
            state: st,
            activeConnections: Int(t.activeConnections),
            totalConnections: t.totalConnections,
            bytesTx: t.bytesTx,
            bytesRx: t.bytesRx,
            localUrlHint: t.localUrlHint,
            lastError: t.lastError
        )
    }
}

// MARK: - UniFFI 回调桥接器与真实客户端适配器

final class RustSessionListenerBridge: MobileSessionListener {
    private let callbacks: RemoteSessionCallbacks

    init(callbacks: RemoteSessionCallbacks) {
        self.callbacks = callbacks
    }

    func onSessionSnapshotChanged(snapshot: MobileSessionSnapshot) {
        callbacks.onSnapshotChanged(LiveRustTypeMappers.toSessionSnapshot(snapshot))
    }

    func onVideoSizeChanged(displayId: Int32, width: Int32, height: Int32) {
        callbacks.onVideoSizeChanged(displayId, width, height)
    }

    func onCursorUpdated(cursor: MobileCursorSnapshot) {
        callbacks.onCursorUpdated(
            CursorSnapshot(
                shapeId: cursor.shapeId,
                visible: cursor.visible,
                width: cursor.width,
                height: cursor.height,
                hotspotX: cursor.hotspotX,
                hotspotY: cursor.hotspotY,
                rgbaPixels: cursor.rgbaPixels
            )
        )
    }

    func onRemoteClipboardText(text: String) {
        callbacks.onRemoteClipboardText(text)
    }

    func onSystemControlAck(action: String, accepted: Bool, detail: String?) {
        callbacks.onSystemControlAck(action, accepted, detail)
    }

    func onSessionError(message: String) {
        callbacks.onSessionError(message)
    }
}

final class RustVideoFrameSinkBridge: MobileVideoFrameSink {
    private let onFrame: @Sendable (EncodedVideoFramePacket) -> Void

    init(onFrame: @escaping @Sendable (EncodedVideoFramePacket) -> Void) {
        self.onFrame = onFrame
    }

    func onVideoFrame(frame: MobileEncodedVideoFrame) {
        onFrame(LiveRustTypeMappers.toEncodedFrame(frame))
    }
}

final class LiveRustRemoteSessionAdapter: RemoteSessionClientProtocol {
    private let inner: MobileRemoteSession
    private let videoSinkBridge: RustVideoFrameSinkBridge

    init(inner: MobileRemoteSession, onEncodedFrame: @escaping @Sendable (EncodedVideoFramePacket) -> Void) {
        self.inner = inner
        self.videoSinkBridge = RustVideoFrameSinkBridge(onFrame: onEncodedFrame)
    }

    func nativeHandle() -> Int64 { inner.nativeHandle() }
    func sessionMediaHandle() -> UInt64 { inner.sessionMediaHandle() }
    func snapshot() -> SessionSnapshot { LiveRustTypeMappers.toSessionSnapshot(inner.snapshot()) }
    func attachVideoSink() { inner.attachVideoSink(sink: videoSinkBridge) }
    func detachVideoSink() { inner.detachVideoSink() }
    func notifyVideoFrameRendered(displayId: Int32, frameSeq: UInt64, connectionGeneration: UInt64) {
        inner.notifyVideoFrameRendered(
            displayId: displayId,
            frameSeq: frameSeq,
            connectionGeneration: connectionGeneration
        )
    }

    func setInteractionMode(_ mode: SessionInteractionMode) {
        inner.setControlInteractionMode(mode: LiveRustTypeMappers.fromInteractionMode(mode))
    }

    func sendMouseMoveUnit(displayId: Int32, xUnit: Float, yUnit: Float) {
        inner.sendMouseMoveUnit(displayId: displayId, xUnit: xUnit, yUnit: yUnit)
    }

    func sendMouseRelative(dx: Int32, dy: Int32) {
        inner.sendMouseRelative(dx: dx, dy: dy)
    }

    func sendMouseButton(_ button: RemoteMouseButton, pressed: Bool, displayId: Int32, xUnit: Float?, yUnit: Float?) {
        let btn: MobileMouseButton = switch button {
        case .left: .left
        case .right: .right
        case .middle: .middle
        case .back: .back
        case .forward: .forward
        }
        inner.sendMouseButton(button: btn, pressed: pressed, displayId: displayId, xUnit: xUnit, yUnit: yUnit)
    }

    func sendMouseWheel(deltaX: Int32, deltaY: Int32, highResolution: Bool) {
        inner.sendMouseWheel(deltaX: deltaX, deltaY: deltaY, highResolution: highResolution)
    }

    func sendHidKey(hidUsage: Int32, pressed: Bool, modifiersMask: Int32) {
        inner.sendHidKey(hidUsage: hidUsage, pressed: pressed, modifiersMask: modifiersMask)
    }

    func sendKeyCombo(hidUsages: [Int32]) {
        inner.sendKeyCombo(hidUsages: hidUsages)
    }

    func sendText(_ text: String) {
        inner.sendText(text: text)
    }

    func releaseAllModifiers() {
        inner.releaseAllModifiers()
    }

    func switchDisplay(_ displayId: Int32) async throws {
        try await inner.switchDisplay(displayId: displayId)
    }

    func createVirtualDisplay(width: Int32, height: Int32, refreshHz: Int32) async throws {
        try await inner.createVirtualDisplay(width: width, height: height, refreshHz: refreshHz)
    }

    func removeVirtualDisplay(_ displayId: Int32) async throws {
        try await inner.removeVirtualDisplay(displayId: displayId)
    }

    func setAdaptiveMobileDisplay(enabled: Bool, widthPx: Int32, heightPx: Int32, refreshHz: Int32) async throws {
        try await inner.setAdaptiveMobileDisplay(
            enabled: enabled,
            phoneWidthPx: widthPx,
            phoneHeightPx: heightPx,
            refreshHz: refreshHz
        )
    }

    func setAdaptiveMobileDisplayMode(enabled: Bool, exclusive: Bool, widthPx: Int32, heightPx: Int32, refreshHz: Int32) async throws {
        try await inner.setAdaptiveMobileDisplayMode(
            enabled: enabled,
            exclusive: exclusive,
            phoneWidthPx: widthPx,
            phoneHeightPx: heightPx,
            refreshHz: refreshHz
        )
    }

    func setDisplayDpiScale(displayId: Int32, scalePercent: Int32) async throws {
        try await inner.setDisplayDpiScale(displayId: displayId, scalePercent: scalePercent)
    }

    func setStreamQuality(preset: StreamQualityPreset, targetFps: Int32) async throws {
        try await inner.setStreamQuality(
            preset: LiveRustTypeMappers.fromQualityPreset(preset),
            targetFps: targetFps
        )
    }

    func setForceRelay(_ enabled: Bool) async throws {
        try await inner.setForceRelay(enabled: enabled)
    }

    func requestIdr() async throws {
        try await inner.requestIdr()
    }

    func retryVideoCompatibility() async throws {
        try await inner.retryVideoCompatibility()
    }

    func setLocalAudioMuted(_ muted: Bool) async throws {
        try await inner.setLocalAudioMuted(muted: muted)
    }

    func setMicPassthrough(_ enabled: Bool) async throws {
        try await inner.setMicPassthrough(enabled: enabled)
    }

    func setHostAudioMuted(_ muted: Bool) async throws {
        try await inner.setHostAudioMuted(muted: muted)
    }

    func setPrivacyCurtain(_ enabled: Bool) async throws {
        try await inner.setPrivacyCurtain(enabled: enabled)
    }

    func setAutoLockOnDisconnect(_ enabled: Bool) async throws {
        try await inner.setAutoLockOnDisconnect(enabled: enabled)
    }

    func sendPowerAction(_ action: RemotePowerActionKind) async throws {
        let act: MobilePowerAction = switch action {
        case .lockScreen: .lockScreen
        case .sendCtrlAltDel: .sendCtrlAltDel
        case .signOut: .signOut
        case .restart: .restart
        case .shutdown: .shutdown
        }
        try await inner.sendPowerAction(action: act)
    }

    func requestInputElevation() async throws {
        try await inner.requestInputElevation()
    }

    func setMobileWindowFit(
        enabled: Bool,
        canvasWidthPt: Int32,
        canvasHeightPt: Int32,
        devicePixelRatioX100: Int32,
        isTablet: Bool
    ) async throws {
        try await inner.setMobileWindowFit(
            enabled: enabled,
            canvasWidthPt: canvasWidthPt,
            canvasHeightPt: canvasHeightPt,
            devicePixelRatioX100: devicePixelRatioX100,
            isTablet: isTablet
        )
    }

    func adjustRemoteFontZoom(delta: Int32) async throws {
        try await inner.adjustRemoteFontZoom(delta: delta)
    }

    func restoreAllRemoteWindows() async throws {
        try await inner.restoreAllRemoteWindows()
    }

    func diagnoseSessionLink() async throws -> LinkDiagnosisSnapshot {
        LiveRustTypeMappers.toLinkDiagnosis(try await inner.diagnoseSessionLink())
    }

    func listRemoteAppsV2() async throws -> [RemoteAppItem] {
        try await inner.listRemoteAppsV2().map(LiveRustTypeMappers.toRemoteAppItem)
    }

    func sendClipboardText(_ text: String) async throws {
        try await inner.sendClipboardText(text: text)
    }

    func reconnect() async throws -> SessionSnapshot {
        LiveRustTypeMappers.toSessionSnapshot(try await inner.reconnect())
    }

    func disconnect(reason: String) async throws {
        try await inner.disconnect(reason: reason)
    }
}
