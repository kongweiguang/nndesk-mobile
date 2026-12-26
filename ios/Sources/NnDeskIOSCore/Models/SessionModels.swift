// @author kongweiguang

import Foundation

/// 远控会话生命周期阶段。
public enum SessionPhaseKind: String, Codable, Sendable {
    case idle
    case connecting
    case authenticating
    case negotiating
    case streaming
    case reconnecting
    case disconnecting
    case closed
    case failed

    /// 是否处于活跃或重连保活周期中。
    public var isActiveOrConnecting: Bool {
        switch self {
        case .connecting, .authenticating, .negotiating, .streaming, .reconnecting:
            true
        case .idle, .disconnecting, .closed, .failed:
            false
        }
    }

    /// 面向 UI 握手轻卡片或重连横幅的中文阶段文案。
    public var statusLabel: String {
        switch self {
        case .idle: "空闲"
        case .connecting: "寻址与 P2P 打洞中…"
        case .authenticating: "身份安全鉴权中…"
        case .negotiating: "协商低延迟视频流…"
        case .streaming: "远控流传输中"
        case .reconnecting: "网络切换，正在重连…"
        case .disconnecting: "正在安全断开…"
        case .closed: "会话已结束"
        case .failed: "连接失败"
        }
    }
}

/// 实际传输网络路径分类。
public enum TransportPathType: String, Codable, Sendable {
    case connecting
    case directLan
    case directWan
    case relay

    /// 面向控制中心头栏与悬浮球微胶囊的零截断路径徽标文案。
    public var badgeText: String {
        switch self {
        case .connecting: "握手中"
        case .directLan: "LAN P2P"
        case .directWan: "WAN P2P"
        case .relay: "RELAY 中继"
        }
    }

    public var isDirectP2P: Bool {
        self == .directLan || self == .directWan
    }
}

/// 视频流编码格式枚举。
public enum EncodedVideoCodec: String, Codable, Sendable {
    case h264
    case hevc
    case av1
}

/// Rust 无锁宿主视频通道回调投递给 Swift 媒体层的单帧编码视频包。
public struct EncodedVideoFramePacket: Equatable, Sendable {
    public let codec: EncodedVideoCodec
    public let width: UInt32
    public let height: UInt32
    public let isKeyframe: Bool
    public let timestampUs: UInt64
    public let annexBData: Data
    /// 渲染回执身份；默认值仅供不关心光标边界的合成测试包使用。
    public let displayId: Int32
    public let frameSeq: UInt64
    public let connectionGeneration: UInt64

    public init(
        codec: EncodedVideoCodec,
        width: UInt32,
        height: UInt32,
        isKeyframe: Bool,
        timestampUs: UInt64,
        annexBData: Data,
        displayId: Int32 = 0,
        frameSeq: UInt64 = 0,
        connectionGeneration: UInt64 = 0
    ) {
        self.codec = codec
        self.width = width
        self.height = height
        self.isKeyframe = isKeyframe
        self.timestampUs = timestampUs
        self.annexBData = annexBData
        self.displayId = displayId
        self.frameSeq = frameSeq
        self.connectionGeneration = connectionGeneration
    }
}

/// 远端物理或扩展虚拟显示器信息。
public struct RemoteDisplayItem: Identifiable, Equatable, Hashable, Sendable {
    public let id: Int32
    public let name: String
    public let modelName: String?
    public let width: Int32
    public let height: Int32
    public let refreshHz: Int32
    public let isPrimary: Bool
    public let isVirtual: Bool
    public let dpiScalePercent: Int32

    public init(
        id: Int32,
        name: String,
        modelName: String? = nil,
        width: Int32,
        height: Int32,
        refreshHz: Int32 = 60,
        isPrimary: Bool = true,
        isVirtual: Bool = false,
        dpiScalePercent: Int32 = 100
    ) {
        self.id = id
        self.name = name
        self.modelName = modelName
        self.width = width
        self.height = height
        self.refreshHz = refreshHz
        self.isPrimary = isPrimary
        self.isVirtual = isVirtual
        self.dpiScalePercent = dpiScalePercent
    }
}

/// 被控端平台能力开关快照。
public struct HostCapabilitiesSnapshot: Equatable, Sendable {
    public var supportsPrivacyScreen: Bool
    public var supportsHostMute: Bool
    public var supportsVirtualDisplay: Bool
    public var supportsCtrlAltDel: Bool
    public var supportsSystemAudio: Bool
    public var supportsClipboard: Bool
    public var supportsMicPassthrough: Bool
    public var supportsDisplayScaleSwitch: Bool
    public var supportsRemoteTerminal: Bool
    public var supportsMobileViewportFit: Bool
    public var missingPermissions: [String]

    public init(
        supportsPrivacyScreen: Bool = true,
        supportsHostMute: Bool = true,
        supportsVirtualDisplay: Bool = true,
        supportsCtrlAltDel: Bool = true,
        supportsSystemAudio: Bool = true,
        supportsClipboard: Bool = true,
        supportsMicPassthrough: Bool = true,
        supportsDisplayScaleSwitch: Bool = true,
        supportsRemoteTerminal: Bool = true,
        supportsMobileViewportFit: Bool = true,
        missingPermissions: [String] = []
    ) {
        self.supportsPrivacyScreen = supportsPrivacyScreen
        self.supportsHostMute = supportsHostMute
        self.supportsVirtualDisplay = supportsVirtualDisplay
        self.supportsCtrlAltDel = supportsCtrlAltDel
        self.supportsSystemAudio = supportsSystemAudio
        self.supportsClipboard = supportsClipboard
        self.supportsMicPassthrough = supportsMicPassthrough
        self.supportsDisplayScaleSwitch = supportsDisplayScaleSwitch
        self.supportsRemoteTerminal = supportsRemoteTerminal
        self.supportsMobileViewportFit = supportsMobileViewportFit
        self.missingPermissions = missingPermissions
    }
}

/// 端到端实时网络与硬解性能遥测快照。
public struct SessionTelemetrySnapshot: Equatable, Sendable {
    public var pathKind: TransportPathType
    public var rttMs: Int32
    public var fps: Float
    public var bitrateKbps: Int32
    public var encodeMs: Float
    public var decodeMs: Float
    public var frameDelayMs: Float
    public var packetLossPct: Float
    public var codecName: String
    public var hwAccelerated: Bool
    public var remoteAddr: String?
    public var localAddr: String?
    public var jitterMs: Int32
    public var txBitrateKbps: Int32
    public var hostHwEncode: Bool?
    public var captureBackend: String?

    public init(
        pathKind: TransportPathType = .connecting,
        rttMs: Int32 = 0,
        fps: Float = 0,
        bitrateKbps: Int32 = 0,
        encodeMs: Float = 0,
        decodeMs: Float = 0,
        frameDelayMs: Float = 0,
        packetLossPct: Float = 0,
        codecName: String = "HEVC",
        hwAccelerated: Bool = true,
        remoteAddr: String? = nil,
        localAddr: String? = nil,
        jitterMs: Int32 = 0,
        txBitrateKbps: Int32 = 0,
        hostHwEncode: Bool? = nil,
        captureBackend: String? = nil
    ) {
        self.pathKind = pathKind
        self.rttMs = rttMs
        self.fps = fps
        self.bitrateKbps = bitrateKbps
        self.encodeMs = encodeMs
        self.decodeMs = decodeMs
        self.frameDelayMs = frameDelayMs
        self.packetLossPct = packetLossPct
        self.codecName = codecName
        self.hwAccelerated = hwAccelerated
        self.remoteAddr = remoteAddr
        self.localAddr = localAddr
        self.jitterMs = jitterMs
        self.txBitrateKbps = txBitrateKbps
        self.hostHwEncode = hostHwEncode
        self.captureBackend = captureBackend
    }
}

/// 远控会话完整状态快照。
public struct SessionSnapshot: Equatable, Sendable {
    public var sessionId: String
    public var phase: SessionPhaseKind
    public var reconnectAttempt: Int32
    public var targetEndpoint: String
    public var remoteHostName: String
    public var remoteOs: DeviceOsKind
    public var grantedFullControl: Bool
    public var interactionMode: SessionInteractionMode
    public var qualityPreset: StreamQualityPreset
    public var targetFps: Int32
    public var videoWidth: Int32
    public var videoHeight: Int32
    public var activeDisplayId: Int32
    public var displays: [RemoteDisplayItem]
    public var adaptiveDisplayEnabled: Bool
    public var adaptiveDisplayExclusive: Bool
    public var adaptiveDisplayPending: Bool
    public var adaptiveVirtualDisplayId: Int32?
    public var forceRelay: Bool
    public var localAudioMuted: Bool
    public var micPassthroughEnabled: Bool
    public var hostAudioMuted: Bool
    public var privacyCurtainEnabled: Bool
    public var autoLockOnDisconnect: Bool
    public var capabilities: HostCapabilitiesSnapshot
    public var telemetry: SessionTelemetrySnapshot
    public var adjustmentReasons: [String]
    public var lastError: String?
    public var mobileWindowFitEnabled: Bool
    public var mobileWindowFitActive: Bool
    public var mobileWindowFitUserOverridden: Bool
    public var mobileWindowFitDetail: String?
    public var remoteFontZoomSteps: Int32
    /// 视频解码恢复阶段（0 标准、1 最小配置、2 软件解码、3 H.264 降级、4 耗尽）。
    public var videoRecoveryStage: Int32
    /// 当前真实解码器组件名。
    public var activeDecoderName: String?
    /// 持续零输出时的可操作恢复告警。
    public var videoStallWarning: String?
    /// 内核实际确认的鉴权方法，用于写回保存的重连请求。
    public var authKind: ConnectionAuthKind

    public init(
        sessionId: String = "",
        phase: SessionPhaseKind = .idle,
        reconnectAttempt: Int32 = 0,
        targetEndpoint: String = "",
        remoteHostName: String = "",
        remoteOs: DeviceOsKind = .windows,
        grantedFullControl: Bool = true,
        interactionMode: SessionInteractionMode = .mousePointer,
        qualityPreset: StreamQualityPreset = .auto,
        targetFps: Int32 = 60,
        videoWidth: Int32 = 1920,
        videoHeight: Int32 = 1080,
        activeDisplayId: Int32 = 0,
        displays: [RemoteDisplayItem] = [],
        adaptiveDisplayEnabled: Bool = false,
        adaptiveDisplayExclusive: Bool = false,
        adaptiveDisplayPending: Bool = false,
        adaptiveVirtualDisplayId: Int32? = nil,
        forceRelay: Bool = false,
        localAudioMuted: Bool = false,
        micPassthroughEnabled: Bool = false,
        hostAudioMuted: Bool = false,
        privacyCurtainEnabled: Bool = false,
        autoLockOnDisconnect: Bool = false,
        capabilities: HostCapabilitiesSnapshot = HostCapabilitiesSnapshot(),
        telemetry: SessionTelemetrySnapshot = SessionTelemetrySnapshot(),
        adjustmentReasons: [String] = [],
        lastError: String? = nil,
        mobileWindowFitEnabled: Bool = false,
        mobileWindowFitActive: Bool = false,
        mobileWindowFitUserOverridden: Bool = false,
        mobileWindowFitDetail: String? = nil,
        remoteFontZoomSteps: Int32 = 0,
        videoRecoveryStage: Int32 = 0,
        activeDecoderName: String? = nil,
        videoStallWarning: String? = nil,
        authKind: ConnectionAuthKind = .trustedPeer
    ) {
        self.sessionId = sessionId
        self.phase = phase
        self.reconnectAttempt = reconnectAttempt
        self.targetEndpoint = targetEndpoint
        self.remoteHostName = remoteHostName
        self.remoteOs = remoteOs
        self.grantedFullControl = grantedFullControl
        self.interactionMode = interactionMode
        self.qualityPreset = qualityPreset
        self.targetFps = targetFps
        self.videoWidth = videoWidth
        self.videoHeight = videoHeight
        self.activeDisplayId = activeDisplayId
        self.displays = displays
        self.adaptiveDisplayEnabled = adaptiveDisplayEnabled
        self.adaptiveDisplayExclusive = adaptiveDisplayExclusive
        self.adaptiveDisplayPending = adaptiveDisplayPending
        self.adaptiveVirtualDisplayId = adaptiveVirtualDisplayId
        self.forceRelay = forceRelay
        self.localAudioMuted = localAudioMuted
        self.micPassthroughEnabled = micPassthroughEnabled
        self.hostAudioMuted = hostAudioMuted
        self.privacyCurtainEnabled = privacyCurtainEnabled
        self.autoLockOnDisconnect = autoLockOnDisconnect
        self.capabilities = capabilities
        self.telemetry = telemetry
        self.adjustmentReasons = adjustmentReasons
        self.lastError = lastError
        self.mobileWindowFitEnabled = mobileWindowFitEnabled
        self.mobileWindowFitActive = mobileWindowFitActive
        self.mobileWindowFitUserOverridden = mobileWindowFitUserOverridden
        self.mobileWindowFitDetail = mobileWindowFitDetail
        self.remoteFontZoomSteps = remoteFontZoomSteps
        self.videoRecoveryStage = videoRecoveryStage
        self.activeDecoderName = activeDecoderName
        self.videoStallWarning = videoStallWarning
        self.authKind = authKind
    }

    /// 与 Android `canMutateRemote` 同口径：完整授权且非本地观看模式才允许远端变更。
    public var canMutateRemote: Bool {
        grantedFullControl && interactionMode != .viewOnly
    }

    /// 控制中心头栏第 1 行网络与帧率摘要（零截断展示，如 `LAN P2P · 11ms · 60fps`）。
    public var headerTelemetryLine: String {
        let fpsInt = Int(telemetry.fps.rounded())
        return "\(telemetry.pathKind.badgeText) · \(telemetry.rttMs)ms · \(fpsInt)fps"
    }

    /// 控制中心头栏第 2 行分辨率与编码器摘要（如 `1920×1080 · HEVC`）。
    public var headerResolutionCodecLine: String {
        "\(videoWidth)×\(videoHeight) · \(telemetry.codecName)"
    }

    /// 面向会话异常卡片的结构化诊断与可操作引导信息（特别识别 Windows 锁屏 / 安全桌面 `0x80070005` 采集受限）。
    public var failurePresentation: SessionFailurePresentation {
        SessionFailurePresentation.from(lastError: lastError)
    }
}

/// 远端硬件光标位图与热点快照（支持 RGBA32 自定义位图与本地矢量光标无缝回退）。
public struct CursorSnapshot: Equatable, Sendable {
    public var shapeId: Int64
    public var visible: Bool
    public var width: Int32
    public var height: Int32
    public var hotspotX: Int32
    public var hotspotY: Int32
    public var rgbaPixels: Data

    public init(
        shapeId: Int64 = 0,
        visible: Bool = true,
        width: Int32 = 0,
        height: Int32 = 0,
        hotspotX: Int32 = 0,
        hotspotY: Int32 = 0,
        rgbaPixels: Data = Data()
    ) {
        self.shapeId = shapeId
        self.visible = visible
        self.width = width
        self.height = height
        self.hotspotX = hotspotX
        self.hotspotY = hotspotY
        self.rgbaPixels = rgbaPixels
    }

    /// 校验当前 RGBA32 像素载荷是否完整有效，无效时由 UI 绘制高对比矢量箭头光标。
    public var hasValidCustomBitmap: Bool {
        guard width > 0, height > 0, width <= 512, height <= 512 else { return false }
        let expectedBytes = Int(width) * Int(height) * 4
        return rgbaPixels.count >= expectedBytes
    }
}

/// 远端鼠标按键枚举。
public enum RemoteMouseButton: String, Codable, Sendable {
    case left
    case right
    case middle
    case back
    case forward
}

/// 远端电源与安全组合指令枚举。
public enum RemotePowerActionKind: String, CaseIterable, Codable, Sendable {
    case lockScreen
    case sendCtrlAltDel
    case signOut
    case restart
    case shutdown
}

/// 远控会话虚拟键盘展示模式。
public enum SessionKeyboardMode: String, CaseIterable, Codable, Sendable {
    case hidden
    case builtinPc
    case systemIme
}

/// 会话内按需滑出的控制中心或专业工具覆盖抽屉枚举。
/// 当非 `.none` 时，背景贴边悬浮球与顶部微胶囊自动隐藏以消除视觉重影。
public enum SessionToolDrawer: String, Equatable, Sendable {
    case none
    case controlCenter
    case fileTransfer
    case portForward
    case terminal
}
