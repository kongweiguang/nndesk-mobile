// @author kongweiguang

import Foundation

// MARK: - 平台与媒体能力解耦协议（使 `NnDeskIOSCore` 保持 100% 跨平台纯 Swift 6）

/// Vault 32 字节主密钥安全存储协议（iOS 由 `KeychainMasterKeyProvider` 实现，单测由内存实现）。
public protocol MasterKeyStorageProtocol: Sendable {
    func loadMasterKey() -> Data?
    func storeMasterKey(_ key: Data)
    func deleteMasterKey()
}

/// 渲染器实际输出一帧后的回执（displayId、frameSeq、connectionGeneration）。
public typealias RenderedVideoFrameHandler = @Sendable (Int32, UInt64, UInt64) -> Void

/// 零拷贝视频硬解渲染引擎协议（iOS 由 `SampleBufferVideoRendererEngine` 基于 `layer.sampleBufferRenderer` 实现）。
public protocol VideoRendererEngineProtocol: Sendable {
    /// 投递单帧 Annex-B 编码视频包（内部必须异步串行排队，绝不阻塞 Rust 回调线程）。
    func enqueueEncodedFrame(_ frame: EncodedVideoFramePacket)
    /// 检查渲染器是否因退后台进入 `.failed` 或 `requiresFlushToResumeDecoding`，按需 flush 并返回是否需要请求 IDR。
    func prepareForForegroundResume() -> Bool
    /// 退后台或断开会话时清空队列并刷新缓冲。
    func suspendForBackground()
    /// 会话关闭时彻底重置参数集与渲染状态。
    func reset()
    /// 注册硬解器遇丢帧/失效时主动向远端请求 IDR 关键帧的回调（带默认空实现兼容测试桩）。
    func setKeyframeRequestHandler(_ handler: (@Sendable () -> Void)?)
    /// 注册硬解器从 `CMVideoFormatDescription`（SPS/VPS）解析出真实编码像素宽高变化时的回调（双保险闭环根治切屏黑边与触控偏移）。
    func setDecodedDimensionsChangeHandler(_ handler: (@Sendable (Int32, Int32) -> Void)?)
    /// 注册真正送入平台渲染器后的帧回执；入队、转换或无头构造成功均不得触发。
    func setRenderedFrameHandler(_ handler: RenderedVideoFrameHandler?)
    /// 已成功解码送显的累计帧计数（供单测与 HUD 诊断）。
    var renderedFrameCount: UInt64 { get }
}

public extension VideoRendererEngineProtocol {
    func setKeyframeRequestHandler(_ handler: (@Sendable () -> Void)?) {}
    func setDecodedDimensionsChangeHandler(_ handler: (@Sendable (Int32, Int32) -> Void)?) {}
    func setRenderedFrameHandler(_ handler: RenderedVideoFrameHandler?) {}
}

/// 实时无锁平面浮点播放与麦克风重采样采集引擎协议（iOS 由 `CoreAudioSessionEngine` 实现）。
public protocol AudioSessionEngineProtocol: Sendable {
    /// 绑定活跃远控会话无符号媒体句柄并按需启动 `AVAudioEngine` 播放管线。
    func startSessionAudio(sessionMediaHandle: UInt64, playbackMuted: Bool)
    /// 更新本地扬声器静音开关。
    func setPlaybackMuted(_ muted: Bool)
    /// 动态启停麦克风 48kHz 单声道采集透传。
    func setMicrophoneCaptureEnabled(_ enabled: Bool) async -> Bool
    /// 真正进入系统 `.background` 时暂停底层 `AVAudioEngine`（`.inactive` 下拉通知栏/分屏失焦不调用此方法）。
    func suspendForBackground()
    /// 从 `.background` 重回 `.active` 时平滑恢复音频管线。
    func resumeFromBackground()
    /// 安全停止 `AVAudioEngine`、移除节点后再释放底层 Rust 音频句柄（根绝实时线程 UAF）。
    func stopSessionAudio()
}

public extension AudioSessionEngineProtocol {
    func suspendForBackground() {}
    func resumeFromBackground() {}
}

/// 系统网络路径变化观察协议（iOS 由 `IosNetworkPathObserver` 基于 `NWPathMonitor` 实现）。
public protocol NetworkPathObserverProtocol: Sendable {
    func startObserving(onPathChanged: @escaping @Sendable () -> Void)
    func stopObserving()
}

/// 局域网 Bonjour 服务发现与 iOS 本地网络权限触发协议（iOS 由 `BonjourPeerBrowser` 实现）。
public protocol BonjourPeerBrowserProtocol: Sendable {
    func startBrowsing()
    func stopBrowsing()
}

public typealias LanBonjourBrowserProtocol = BonjourPeerBrowserProtocol

/// 安全作用域文件导入暂存与下载目录协调协议（iOS 由 `SecurityScopedFileStreamer` 实现）。
public protocol FileImportExportBridgeProtocol: Sendable {
    /// 将用户从系统 `UIDocumentPicker` 选择的安全作用域 URL 以 `64KiB` 分块拷贝至应用传输暂存区，返回本地可读路径与原始文件名。
    func stageSecurityScopedFileForUpload(sourceURL: URL, stagingDir: URL) throws -> (stagedPath: String, displayName: String)
    /// 返回默认下载落盘目录（自动创建目录）。
    func defaultDownloadsDirectory(fallbackCacheDir: URL) throws -> URL
    /// 清理超过指定秒数的陈旧上传暂存文件（保留未超期的失败断点续传缓存）。
    func sweepExpiredUploadStagingFiles(stagingDir: URL, maxAgeSeconds: TimeInterval)
}

// MARK: - 实时事件监听回调包

public struct RemoteSessionCallbacks: Sendable {
    public var onSnapshotChanged: @Sendable (SessionSnapshot) -> Void
    public var onVideoSizeChanged: @Sendable (Int32, Int32, Int32) -> Void
    public var onCursorUpdated: @Sendable (CursorSnapshot) -> Void
    public var onRemoteClipboardText: @Sendable (String) -> Void
    public var onSystemControlAck: @Sendable (String, Bool, String?) -> Void
    public var onSessionError: @Sendable (String) -> Void
    public var onEncodedVideoFrame: @Sendable (EncodedVideoFramePacket) -> Void

    public init(
        onSnapshotChanged: @escaping @Sendable (SessionSnapshot) -> Void = { _ in },
        onVideoSizeChanged: @escaping @Sendable (Int32, Int32, Int32) -> Void = { _, _, _ in },
        onCursorUpdated: @escaping @Sendable (CursorSnapshot) -> Void = { _ in },
        onRemoteClipboardText: @escaping @Sendable (String) -> Void = { _ in },
        onSystemControlAck: @escaping @Sendable (String, Bool, String?) -> Void = { _, _, _ in },
        onSessionError: @escaping @Sendable (String) -> Void = { _ in },
        onEncodedVideoFrame: @escaping @Sendable (EncodedVideoFramePacket) -> Void = { _ in }
    ) {
        self.onSnapshotChanged = onSnapshotChanged
        self.onVideoSizeChanged = onVideoSizeChanged
        self.onCursorUpdated = onCursorUpdated
        self.onRemoteClipboardText = onRemoteClipboardText
        self.onSystemControlAck = onSystemControlAck
        self.onSessionError = onSessionError
        self.onEncodedVideoFrame = onEncodedVideoFrame
    }
}

public struct TerminalClientCallbacks: Sendable {
    public var onSessionsUpdated: @Sendable ([TerminalSessionTab]) -> Void
    public var onGridUpdated: @Sendable (String) -> Void
    public var onSessionExited: @Sendable (String, Int32, String?) -> Void

    public init(
        onSessionsUpdated: @escaping @Sendable ([TerminalSessionTab]) -> Void = { _ in },
        onGridUpdated: @escaping @Sendable (String) -> Void = { _ in },
        onSessionExited: @escaping @Sendable (String, Int32, String?) -> Void = { _, _, _ in }
    ) {
        self.onSessionsUpdated = onSessionsUpdated
        self.onGridUpdated = onGridUpdated
        self.onSessionExited = onSessionExited
    }
}

// MARK: - 活跃会话与三大专业工具客户端协议

public protocol RemoteSessionClientProtocol: Sendable {
    func nativeHandle() -> Int64
    func sessionMediaHandle() -> UInt64
    func snapshot() -> SessionSnapshot
    func attachVideoSink()
    func detachVideoSink()
    /// 将渲染器的实际输出回执返回 Rust；测试客户端可使用下方空实现。
    func notifyVideoFrameRendered(displayId: Int32, frameSeq: UInt64, connectionGeneration: UInt64)
    func setInteractionMode(_ mode: SessionInteractionMode)
    func sendMouseMoveUnit(displayId: Int32, xUnit: Float, yUnit: Float)
    func sendMouseRelative(dx: Int32, dy: Int32)
    func sendMouseButton(_ button: RemoteMouseButton, pressed: Bool, displayId: Int32, xUnit: Float?, yUnit: Float?)
    func sendMouseWheel(deltaX: Int32, deltaY: Int32, highResolution: Bool)
    func sendHidKey(hidUsage: Int32, pressed: Bool, modifiersMask: Int32)
    func sendKeyCombo(hidUsages: [Int32])
    func sendText(_ text: String)
    func releaseAllModifiers()
    func switchDisplay(_ displayId: Int32) async throws
    func createVirtualDisplay(width: Int32, height: Int32, refreshHz: Int32) async throws
    func removeVirtualDisplay(_ displayId: Int32) async throws
    func setAdaptiveMobileDisplay(enabled: Bool, widthPx: Int32, heightPx: Int32, refreshHz: Int32) async throws
    func setAdaptiveMobileDisplayMode(enabled: Bool, exclusive: Bool, widthPx: Int32, heightPx: Int32, refreshHz: Int32) async throws
    func setDisplayDpiScale(displayId: Int32, scalePercent: Int32) async throws
    func setStreamQuality(preset: StreamQualityPreset, targetFps: Int32) async throws
    func setForceRelay(_ enabled: Bool) async throws
    func requestIdr() async throws
    /// 持续零输出时一键切换 H.264 兼容软件解码并请求新关键帧。
    func retryVideoCompatibility() async throws
    func setLocalAudioMuted(_ muted: Bool) async throws
    func setMicPassthrough(_ enabled: Bool) async throws
    func setHostAudioMuted(_ muted: Bool) async throws
    func setPrivacyCurtain(_ enabled: Bool) async throws
    func setAutoLockOnDisconnect(_ enabled: Bool) async throws
    func sendPowerAction(_ action: RemotePowerActionKind) async throws
    func requestInputElevation() async throws
    func setMobileWindowFit(enabled: Bool, canvasWidthPt: Int32, canvasHeightPt: Int32, devicePixelRatioX100: Int32, isTablet: Bool) async throws
    func adjustRemoteFontZoom(delta: Int32) async throws
    func restoreAllRemoteWindows() async throws
    func diagnoseSessionLink() async throws -> LinkDiagnosisSnapshot
    func listRemoteAppsV2() async throws -> [RemoteAppItem]
    func sendClipboardText(_ text: String) async throws
    func reconnect() async throws -> SessionSnapshot
    func disconnect(reason: String) async throws
}

public extension RemoteSessionClientProtocol {
    func notifyVideoFrameRendered(displayId: Int32, frameSeq: UInt64, connectionGeneration: UInt64) {}
    func setAdaptiveMobileDisplayMode(enabled: Bool, exclusive: Bool, widthPx: Int32, heightPx: Int32, refreshHz: Int32) async throws {
        try await setAdaptiveMobileDisplay(enabled: enabled, widthPx: widthPx, heightPx: heightPx, refreshHz: refreshHz)
    }
    func retryVideoCompatibility() async throws {}
    func requestInputElevation() async throws {}
    func setMobileWindowFit(enabled: Bool, canvasWidthPt: Int32, canvasHeightPt: Int32, devicePixelRatioX100: Int32, isTablet: Bool) async throws {}
    func adjustRemoteFontZoom(delta: Int32) async throws {}
    func restoreAllRemoteWindows() async throws {}
    func diagnoseSessionLink() async throws -> LinkDiagnosisSnapshot { LinkDiagnosisSnapshot() }
    func listRemoteAppsV2() async throws -> [RemoteAppItem] { [] }
}

public protocol TerminalClientProtocol: Sendable {
    func listSessions() -> [TerminalSessionTab]
    func gridSnapshot(sessionId: String) -> TerminalGridSnapshot?
    func extractSelectionText(sessionId: String, startRow: Int32, startCol: Int32, endRow: Int32, endCol: Int32) -> String
    func sendStdin(sessionId: String, data: Data)
    func sendText(sessionId: String, text: String)
    func resizeSession(sessionId: String, rows: Int32, cols: Int32)
    func scrollBy(sessionId: String, deltaLines: Int32)
    func scrollToBottom(sessionId: String)
    func openSession(name: String, shell: String?, rows: Int32, cols: Int32) async throws -> String
    func attachSession(sessionId: String, rows: Int32, cols: Int32) async throws
    func renameSession(sessionId: String, newName: String) async throws
    func killSession(sessionId: String) async throws
    func closeClient() async
}

public protocol FileTransferClientProtocol: Sendable {
    func listRemoteRoots() async throws -> RemoteDirectoryListing
    func listRemoteDir(path: String) async throws -> RemoteDirectoryListing
    func createRemoteDir(parentPath: String, name: String) async throws -> String
    func enqueueUpload(localFilePath: String, displayFileName: String?, remoteDirPath: String) async throws -> String
    func enqueueDownload(remoteFilePath: String, localDestPath: String) async throws -> String
    func cancelTransfer(transferId: String)
    func retryTransfer(transferId: String) async throws -> String
    func clearCompletedTransfers()
    func listTransfers() -> [FileTransferTaskItem]
    func closeClient() async
}

public protocol PortForwardClientProtocol: Sendable {
    func checkLocalPort(_ preferredPort: Int) -> LocalPortCheckResult
    func suggestLocalPort(remotePort: Int) -> Int
    func listTunnels() -> [PortForwardTunnelItem]
    func addTunnel(name: String, localPort: Int, remoteHost: String, remotePort: Int) async throws -> PortForwardTunnelItem
    func setTunnelEnabled(ruleId: String, enabled: Bool) async throws -> PortForwardTunnelItem
    func removeTunnel(ruleId: String) async throws -> Bool
    func closeClient() async
}

/// 顶层移动端共享内核运行时协议（支持注入 `MockMobileBackend` 跑极速离线单测，以及 `LiveRustMobileBackend` 真连服务端/受控端）。
public protocol MobileBackendProtocol: Sendable {
    func localEndpointId() -> String
    func cacheDirPath() -> String
    func notifyNetworkChanged()
    func setLanDiscoveryEnabled(_ enabled: Bool)
    func listDevices() throws -> [DeviceItem]
    func listMoreDevices() throws -> [DeviceInfoItemUI]
    /// 主线程外异步聚合完整设备目录快照（设备列表 + 「更多」只读投影），避免宿主线程阻塞。
    func loadDeviceSnapshotAsync() async throws -> DeviceSnapshot
    func parseAssistInput(_ rawText: String) -> ParsedAssistTicket
    func listRecentPeers() -> [RecentPeerItem]
    func saveRecentPeer(endpointId: String, displayName: String, ticketOrId: String, os: DeviceOsKind, starred: Bool?) throws -> [RecentPeerItem]
    func removeRecentPeer(endpointId: String) throws -> [RecentPeerItem]
    func clearRecentPeers() throws
    func renameDevice(deviceId: String, newName: String) async throws -> DeviceItem
    /// 重命名本机移动设备：已登录时严格服务端优先，返回服务端规范化后的权威名称；未登录时仅本地持久化。
    func renameLocalDevice(newName: String) async throws -> String
    func setDeviceFavorite(deviceId: String, favorite: Bool) async throws -> DeviceItem
    func configureDeviceWol(deviceId: String, macAddress: String?, broadcastAddr: String?, port: Int?) async throws -> DeviceItem
    func wakeDevice(deviceId: String) async throws
    func deleteDevice(deviceId: String) async throws -> Bool
    func probeServer(serverUrl: String) async throws -> ServerProbeSnapshot
    func loginAccount(serverUrl: String, username: String, password: String) async throws -> AccountSnapshot
    func registerAccount(serverUrl: String, username: String, password: String, inviteCode: String?) async throws -> AccountSnapshot
    func logoutAccount() async throws -> AccountLogoutResult
    func syncAccountDevices() async throws -> [DeviceItem]
    func refreshAccountHeartbeatAndDevices() async throws -> [DeviceItem]
    func accountSnapshot() -> AccountSnapshot
    func loadSettings() -> AppPreferences
    func saveSettings(_ settings: AppPreferences) throws -> AppPreferences
    func exportDiagnosticLogs() -> String
    func connectSession(request: SessionConnectRequest, callbacks: RemoteSessionCallbacks) async throws -> any RemoteSessionClientProtocol
    func disconnectAllSessions(reason: String) async
    func listRemoteApps(target: ToolLaunchTarget) async throws -> [RemoteAppItem]
    func listRemoteAppsV2(target: ToolLaunchTarget) async throws -> [RemoteAppItem]
    func filterRemoteApps(_ apps: [RemoteAppItem], query: String) -> [RemoteAppItem]
    func launchRemoteApp(target: ToolLaunchTarget, app: RemoteAppItem) async throws
    func diagnoseSessionLink(sessionHandle: Int64) async throws -> LinkDiagnosisSnapshot
    func diagnoseDeviceLink(target: ToolLaunchTarget) async throws -> LinkDiagnosisSnapshot
    func diagnoseLocalLink() async throws -> LinkDiagnosisSnapshot
    func checkLocalTcpPort(_ preferredPort: Int) -> LocalPortCheckResult
    func openTerminalClient(target: ToolLaunchTarget, callbacks: TerminalClientCallbacks) async throws -> any TerminalClientProtocol
    func openFileTransferClient(target: ToolLaunchTarget, onUpdated: @escaping @Sendable ([FileTransferTaskItem]) -> Void) async throws -> any FileTransferClientProtocol
    func openPortForwardClient(target: ToolLaunchTarget, onUpdated: @escaping @Sendable ([PortForwardTunnelItem]) -> Void) async throws -> any PortForwardClientProtocol
}

public extension MobileBackendProtocol {
    /// 兼容旧测试桩：未实现异步快照时回退到同步列表读取；生产后端与 Mock 均显式实现异步入口。
    func loadDeviceSnapshotAsync() async throws -> DeviceSnapshot {
        DeviceSnapshot(devices: try listDevices(), moreDevices: try listMoreDevices())
    }

    /// 兼容旧测试桩：未实现本机重命名时返回明确不支持错误。
    func renameLocalDevice(newName: String) async throws -> String {
        throw NSError(
            domain: "NnDeskIOSCore",
            code: 501,
            userInfo: [NSLocalizedDescriptionKey: "当前后端不支持本机设备重命名"]
        )
    }

    func listRemoteAppsV2(target: ToolLaunchTarget) async throws -> [RemoteAppItem] {
        try await listRemoteApps(target: target)
    }

    func filterRemoteApps(_ apps: [RemoteAppItem], query: String) -> [RemoteAppItem] {
        RemoteAppSearchFilter.filter(apps, query: query)
    }

    func diagnoseSessionLink(sessionHandle: Int64) async throws -> LinkDiagnosisSnapshot {
        LinkDiagnosisSnapshot()
    }

    func diagnoseDeviceLink(target: ToolLaunchTarget) async throws -> LinkDiagnosisSnapshot {
        LinkDiagnosisSnapshot()
    }

    func diagnoseLocalLink() async throws -> LinkDiagnosisSnapshot {
        LinkDiagnosisSnapshot()
    }
}
