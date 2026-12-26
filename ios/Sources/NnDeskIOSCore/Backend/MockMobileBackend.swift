// @author kongweiguang

import Foundation

// MARK: - 供单测与开发期注入的内存级测试桩（生产环境 `AppContainer.makeDefault` 绝不静默使用此桩）

/// 内存态 Vault 主密钥存取测试桩。
public final class InMemoryMasterKeyStorage: MasterKeyStorageProtocol, @unchecked Sendable {
    private let lock = NSLock()
    private var keyData: Data?

    public init(initialKey: Data? = nil) {
        self.keyData = initialKey
    }

    public func loadMasterKey() -> Data? {
        lock.withLock { keyData }
    }

    public func storeMasterKey(_ key: Data) {
        lock.withLock { keyData = key }
    }

    public func deleteMasterKey() {
        lock.withLock { keyData = nil }
    }
}

/// 空操作视频渲染引擎桩（用于 Linux 纯逻辑测试与不挂载真实图层的场景）。
public final class NoopVideoRendererEngine: VideoRendererEngineProtocol, @unchecked Sendable {
    private let lock = NSLock()
    private var count: UInt64 = 0
    private var suspended: Bool = false
    private var dimensionsHandler: (@Sendable (Int32, Int32) -> Void)?
    public var resumeShouldRequestIdr: Bool = false

    public init() {}

    public var renderedFrameCount: UInt64 {
        lock.withLock { count }
    }

    public var isBackgroundSuspended: Bool {
        lock.withLock { suspended }
    }

    public func setDecodedDimensionsChangeHandler(_ handler: (@Sendable (Int32, Int32) -> Void)?) {
        lock.withLock { dimensionsHandler = handler }
    }

    /// 供单元测试模拟硬解器从新 SPS/VPS `CMVideoFormatDescription` 提取出分辨率变更。
    public func simulateDecodedDimensionsChange(width: Int32, height: Int32) {
        let handler = lock.withLock { dimensionsHandler }
        handler?(width, height)
    }

    public func enqueueEncodedFrame(_ frame: EncodedVideoFramePacket) {
        lock.withLock {
            if !suspended {
                count += 1
            }
        }
    }

    public func prepareForForegroundResume() -> Bool {
        lock.withLock { suspended = false }
        return resumeShouldRequestIdr
    }

    public func suspendForBackground() {
        lock.withLock { suspended = true }
    }

    public func reset() {
        lock.withLock {
            count = 0
            suspended = false
        }
    }
}

/// 空操作音频引擎桩（记录后台暂停/前台恢复状态供生命周期分级单测断言）。
public final class NoopAudioSessionEngine: AudioSessionEngineProtocol, @unchecked Sendable {
    private let lock = NSLock()
    private var suspended = false
    public private(set) var suspendCallCount: Int = 0
    public private(set) var resumeCallCount: Int = 0

    public init() {}

    public var isBackgroundSuspended: Bool {
        lock.withLock { suspended }
    }

    public func startSessionAudio(sessionMediaHandle: UInt64, playbackMuted: Bool) {
        lock.withLock { suspended = false }
    }

    public func setPlaybackMuted(_ muted: Bool) {}
    public func setMicrophoneCaptureEnabled(_ enabled: Bool) async -> Bool { enabled }

    public func suspendForBackground() {
        lock.withLock {
            suspended = true
            suspendCallCount += 1
        }
    }

    public func resumeFromBackground() {
        lock.withLock {
            suspended = false
            resumeCallCount += 1
        }
    }

    public func stopSessionAudio() {
        lock.withLock { suspended = false }
    }
}

/// 确定性内存 Mock 会话客户端（记录键鼠、剪贴板、视频挂载与释放修饰键调用）。
public final class MockRemoteSessionClient: RemoteSessionClientProtocol, @unchecked Sendable {
    let lock = NSLock()
    public var currentSnapshot: SessionSnapshot
    public private(set) var videoSinkAttached: Bool = false
    public private(set) var releaseModifiersCallCount: Int = 0
    public private(set) var requestIdrCallCount: Int = 0
    public var retryVideoCompatibilityDelayMs: Int = 0
    public private(set) var retryVideoCompatibilityCallCount: Int = 0
    public private(set) var requestInputElevationCallCount: Int = 0
    public private(set) var reconnectCallCount: Int = 0
    public private(set) var disconnectCallCount: Int = 0
    public internal(set) var restoreAllWindowsCallCount: Int = 0
    public internal(set) var lastWindowFitParams: (enabled: Bool, widthPt: Int32, heightPt: Int32, dprX100: Int32, isTablet: Bool)?
    public internal(set) var windowFitCallHistory: [(enabled: Bool, widthPt: Int32, heightPt: Int32)] = []
    public internal(set) var sentFontZoomDeltas: [Int32] = []
    public var mockDiagnosis: LinkDiagnosisSnapshot = MockMobileBackend.defaultMockDiagnosis(isLocalOnly: false)
    public var fontZoomDelayMs: Int = 0
    /// 供并发竞态回归测试注入 `reconnect()` 异步挂起延迟（毫秒）。
    public var reconnectDelayMs: Int = 0
    public private(set) var sentHidEvents: [(Int32, Bool, Int32)] = []
    public private(set) var sentUnicodeTexts: [String] = []
    public private(set) var sentMouseButtons: [(RemoteMouseButton, Bool)] = []
    let callbacks: RemoteSessionCallbacks

    public init(initialSnapshot: SessionSnapshot, callbacks: RemoteSessionCallbacks) {
        self.currentSnapshot = initialSnapshot
        self.callbacks = callbacks
    }

    public func nativeHandle() -> Int64 { 1001 }
    public func sessionMediaHandle() -> UInt64 { 1001 }
    public func snapshot() -> SessionSnapshot {
        lock.withLock { currentSnapshot }
    }
    public func attachVideoSink() {
        lock.withLock { videoSinkAttached = true }
    }
    public func detachVideoSink() {
        lock.withLock { videoSinkAttached = false }
    }
    public func setInteractionMode(_ mode: SessionInteractionMode) {
        let snap = lock.withLock {
            currentSnapshot.interactionMode = mode
            if mode == .viewOnly { releaseModifiersCallCount += 1 }
            return currentSnapshot
        }
        callbacks.onSnapshotChanged(snap)
    }
    public func sendMouseMoveUnit(displayId: Int32, xUnit: Float, yUnit: Float) {}
    public func sendMouseRelative(dx: Int32, dy: Int32) {}
    public func sendMouseButton(_ button: RemoteMouseButton, pressed: Bool, displayId: Int32, xUnit: Float?, yUnit: Float?) {
        lock.withLock { sentMouseButtons.append((button, pressed)) }
    }
    public func sendMouseWheel(deltaX: Int32, deltaY: Int32, highResolution: Bool) {}
    public func sendHidKey(hidUsage: Int32, pressed: Bool, modifiersMask: Int32) {
        lock.withLock { sentHidEvents.append((hidUsage, pressed, modifiersMask)) }
    }
    public func sendKeyCombo(hidUsages: [Int32]) {}
    public func sendText(_ text: String) {
        lock.withLock { sentUnicodeTexts.append(text) }
    }
    public func releaseAllModifiers() {
        lock.withLock { releaseModifiersCallCount += 1 }
    }
    public func switchDisplay(_ displayId: Int32) async throws {
        let s = lock.withLock {
            currentSnapshot.activeDisplayId = displayId
            return currentSnapshot
        }
        callbacks.onSnapshotChanged(s)
    }
    public func createVirtualDisplay(width: Int32, height: Int32, refreshHz: Int32) async throws {
        let s = lock.withLock {
            let nextId = (currentSnapshot.displays.map(\.id).max() ?? 0) + 1
            currentSnapshot.displays.append(
                RemoteDisplayItem(id: nextId, name: "虚拟屏 \(nextId)", width: width, height: height, refreshHz: refreshHz, isPrimary: false, isVirtual: true)
            )
            return currentSnapshot
        }
        callbacks.onSnapshotChanged(s)
    }
    public func removeVirtualDisplay(_ displayId: Int32) async throws {
        let s = lock.withLock {
            currentSnapshot.displays.removeAll { $0.id == displayId && $0.isVirtual }
            return currentSnapshot
        }
        callbacks.onSnapshotChanged(s)
    }
    public func setAdaptiveMobileDisplay(enabled: Bool, widthPx: Int32, heightPx: Int32, refreshHz: Int32) async throws {
        try await setAdaptiveMobileDisplayMode(enabled: enabled, exclusive: false, widthPx: widthPx, heightPx: heightPx, refreshHz: refreshHz)
    }
    public func setAdaptiveMobileDisplayMode(enabled: Bool, exclusive: Bool, widthPx: Int32, heightPx: Int32, refreshHz: Int32) async throws {
        let s = lock.withLock {
            currentSnapshot.adaptiveDisplayEnabled = enabled
            currentSnapshot.adaptiveDisplayExclusive = enabled && exclusive
            return currentSnapshot
        }
        callbacks.onSnapshotChanged(s)
    }
    public func setDisplayDpiScale(displayId: Int32, scalePercent: Int32) async throws {}
    public func setStreamQuality(preset: StreamQualityPreset, targetFps: Int32) async throws {
        let s = lock.withLock {
            currentSnapshot.qualityPreset = preset
            currentSnapshot.targetFps = targetFps
            return currentSnapshot
        }
        callbacks.onSnapshotChanged(s)
    }
    public func setForceRelay(_ enabled: Bool) async throws {
        let s = lock.withLock {
            currentSnapshot.forceRelay = enabled
            return currentSnapshot
        }
        callbacks.onSnapshotChanged(s)
    }
    public func requestIdr() async throws {
        lock.withLock { requestIdrCallCount += 1 }
    }
    public func retryVideoCompatibility() async throws {
        let delayMs = lock.withLock {
            retryVideoCompatibilityCallCount += 1
            return retryVideoCompatibilityDelayMs
        }
        if delayMs > 0 {
            try? await Task.sleep(for: .milliseconds(delayMs))
        }
    }
    public func setLocalAudioMuted(_ muted: Bool) async throws {
        let s = lock.withLock {
            currentSnapshot.localAudioMuted = muted
            return currentSnapshot
        }
        callbacks.onSnapshotChanged(s)
    }
    public func setMicPassthrough(_ enabled: Bool) async throws {
        let s = lock.withLock {
            currentSnapshot.micPassthroughEnabled = enabled
            return currentSnapshot
        }
        callbacks.onSnapshotChanged(s)
    }
    public func setHostAudioMuted(_ muted: Bool) async throws {
        let s = lock.withLock {
            currentSnapshot.hostAudioMuted = muted
            return currentSnapshot
        }
        callbacks.onSnapshotChanged(s)
    }
    public func setPrivacyCurtain(_ enabled: Bool) async throws {
        let s = lock.withLock {
            currentSnapshot.privacyCurtainEnabled = enabled
            return currentSnapshot
        }
        callbacks.onSnapshotChanged(s)
    }
    public func setAutoLockOnDisconnect(_ enabled: Bool) async throws {
        let s = lock.withLock {
            currentSnapshot.autoLockOnDisconnect = enabled
            return currentSnapshot
        }
        callbacks.onSnapshotChanged(s)
    }
    public func sendPowerAction(_ action: RemotePowerActionKind) async throws {}
    public func requestInputElevation() async throws {
        lock.withLock { requestInputElevationCallCount += 1 }
    }
    public func sendClipboardText(_ text: String) async throws {}
    public func reconnect() async throws -> SessionSnapshot {
        let delayMs = lock.withLock { reconnectDelayMs }
        if delayMs > 0 {
            try? await Task.sleep(for: .milliseconds(delayMs))
        }
        return lock.withLock {
            reconnectCallCount += 1
            return currentSnapshot
        }
    }
    /// 供单测模拟远端推送状态快照变更（例如远端 `SessionClosing` 触发 `.failed` 或服务接管 `.reconnecting`）。
    public func simulateRemoteSnapshot(_ next: SessionSnapshot) {
        lock.withLock { currentSnapshot = next }
        callbacks.onSnapshotChanged(next)
    }
    /// 供单测模拟远端下发 `SystemControlAck`（如 `HostServiceTakeover` / `InputElevationRequired`）。
    public func simulateSystemControlAck(action: String, accepted: Bool, detail: String?) {
        callbacks.onSystemControlAck(action, accepted, detail)
    }
    public func disconnect(reason: String) async throws {
        let s = lock.withLock {
            disconnectCallCount += 1
            currentSnapshot.phase = .closed
            videoSinkAttached = false
            return currentSnapshot
        }
        callbacks.onSnapshotChanged(s)
    }
}

/// 确定性内存 Mock 文件传输客户端（完整验证失败保留 `.nndpart`、原 `TransferId` 续传与取消清理契约）。
public final class MockFileTransferClient: FileTransferClientProtocol, @unchecked Sendable {
    private let lock = NSLock()
    private var items: [FileTransferTaskItem] = []
    private let onUpdated: @Sendable ([FileTransferTaskItem]) -> Void
    public var simulateInitialDownloadFailure: Bool = false
    public var simulateUploadInProgress: Bool = false

    public init(onUpdated: @escaping @Sendable ([FileTransferTaskItem]) -> Void) {
        self.onUpdated = onUpdated
    }

    public func listRemoteRoots() async throws -> RemoteDirectoryListing {
        RemoteDirectoryListing(path: "", parent: nil, entries: [
            RemoteFileEntry(name: "C:", path: "C:/", kind: .drive),
            RemoteFileEntry(name: "Desktop", path: "C:/Users/kong/Desktop", kind: .directory),
        ])
    }

    public func listRemoteDir(path: String) async throws -> RemoteDirectoryListing {
        RemoteDirectoryListing(path: path, parent: "", entries: [
            RemoteFileEntry(name: "Logs", path: "\(path)/Logs", kind: .directory, modifiedUnixSecs: 200),
            RemoteFileEntry(name: "archive.zip", path: "\(path)/archive.zip", kind: .file, sizeBytes: 1_048_576, modifiedUnixSecs: 300),
            RemoteFileEntry(name: "notes.md", path: "\(path)/notes.md", kind: .file, sizeBytes: 4096, modifiedUnixSecs: 100),
        ])
    }

    public func createRemoteDir(parentPath: String, name: String) async throws -> String {
        "\(parentPath)/\(name)"
    }

    public func enqueueUpload(localFilePath: String, displayFileName: String?, remoteDirPath: String) async throws -> String {
        let id = "tx-\(UUID().uuidString.prefix(8))"
        let name = displayFileName ?? URL(fileURLWithPath: localFilePath).lastPathComponent
        let item = FileTransferTaskItem(
            transferId: id,
            direction: .upload,
            fileName: name,
            localPath: localFilePath,
            remotePath: "\(remoteDirPath)/\(name)",
            totalBytes: 65536,
            transferredBytes: simulateUploadInProgress ? 16384 : 65536,
            progressRatio: simulateUploadInProgress ? 0.25 : 1.0,
            state: simulateUploadInProgress ? .inProgress : .completed,
            blake3Verified: !simulateUploadInProgress
        )
        let snap = lock.withLock {
            items.insert(item, at: 0)
            return items
        }
        onUpdated(snap)
        return id
    }

    public func enqueueDownload(remoteFilePath: String, localDestPath: String) async throws -> String {
        let id = "dl-\(UUID().uuidString.prefix(8))"
        let name = URL(fileURLWithPath: remoteFilePath).lastPathComponent
        let partURL = URL(fileURLWithPath: localDestPath + ".nndpart")
        try? Data("partial".utf8).write(to: partURL)

        let item: FileTransferTaskItem
        if simulateInitialDownloadFailure {
            item = FileTransferTaskItem(
                transferId: id,
                direction: .download,
                fileName: name,
                localPath: localDestPath,
                remotePath: remoteFilePath,
                totalBytes: 1024,
                transferredBytes: 512,
                progressRatio: 0.5,
                state: .failed,
                errorMessage: "模拟网络中断（保留 .nndpart 待续传）"
            )
        } else {
            try? FileManager.default.removeItem(at: partURL)
            try? Data("completed".utf8).write(to: URL(fileURLWithPath: localDestPath))
            item = FileTransferTaskItem(
                transferId: id,
                direction: .download,
                fileName: name,
                localPath: localDestPath,
                remotePath: remoteFilePath,
                totalBytes: 1024,
                transferredBytes: 1024,
                progressRatio: 1.0,
                state: .completed,
                blake3Verified: true
            )
        }
        let snap = lock.withLock {
            items.insert(item, at: 0)
            return items
        }
        onUpdated(snap)
        return id
    }

    public func cancelTransfer(transferId: String) {
        let snap = lock.withLock {
            if let idx = items.firstIndex(where: { $0.transferId == transferId }) {
                let old = items[idx]
                try? FileManager.default.removeItem(atPath: old.localPath + ".nndpart")
                items[idx] = FileTransferTaskItem(
                    transferId: old.transferId,
                    direction: old.direction,
                    fileName: old.fileName,
                    localPath: old.localPath,
                    remotePath: old.remotePath,
                    totalBytes: old.totalBytes,
                    transferredBytes: old.transferredBytes,
                    state: .cancelled
                )
            }
            return items
        }
        onUpdated(snap)
    }

    public func retryTransfer(transferId: String) async throws -> String {
        let (resumedId, snap) = try lock.withLock { () -> (String, [FileTransferTaskItem]) in
            guard let idx = items.firstIndex(where: { $0.transferId == transferId }) else {
                throw NSError(domain: "MockTransfer", code: 404)
            }
            let old = items[idx]
            try? FileManager.default.removeItem(atPath: old.localPath + ".nndpart")
            try? Data("resumed-complete".utf8).write(to: URL(fileURLWithPath: old.localPath))
            items[idx] = FileTransferTaskItem(
                transferId: old.transferId,
                direction: old.direction,
                fileName: old.fileName,
                localPath: old.localPath,
                remotePath: old.remotePath,
                totalBytes: old.totalBytes,
                transferredBytes: old.totalBytes,
                progressRatio: 1.0,
                state: .completed,
                blake3Verified: true
            )
            return (old.transferId, items)
        }
        onUpdated(snap)
        return resumedId
    }

    public func clearCompletedTransfers() {
        let snap = lock.withLock {
            items.removeAll { $0.state == .completed || $0.state == .cancelled }
            return items
        }
        onUpdated(snap)
    }

    public func listTransfers() -> [FileTransferTaskItem] {
        lock.withLock { items }
    }

    public func closeClient() async {}
}
