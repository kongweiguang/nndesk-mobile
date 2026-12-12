// @author kongweiguang

import Foundation
import XCTest
@testable import NnDeskIOSCore
@testable import NnDeskIOSMedia
@testable import NnDeskIOSPlatform

final class StoresAndRustBridgeTests: XCTestCase {
    /// 验证 `FileTransferStore` 失败保留 `.nndpart`、重试复用原 `TransferId` 真断点续传以及取消/完成清理暂存。
    @MainActor
    func testFileTransferResumeKeepsPartAndCancelCleansUp() async throws {
        let mockBackend = MockMobileBackend()
        mockBackend.simulateInitialDownloadFailure = true
        let store = FileTransferStore(backend: mockBackend)

        await store.open(target: ToolLaunchTarget(ticketOrEndpoint: "ep-test"))
        await store.navigateTo("C:/Users/kong/Desktop")
        XCTAssertEqual(store.entries.first?.kind, .directory) // 目录置顶

        let targetFile = store.entries.first { $0.kind == .file }!
        let destDir = URL(fileURLWithPath: mockBackend.cacheDirPath()).appendingPathComponent("dl_test")
        let initialId = await store.enqueueDownload(targetFile, destinationDirURL: destDir)
        XCTAssertNotNil(initialId)
        guard let initialId else { return }

        // 首次模拟网络中断：任务处于 `.failed`，且 `.nndpart` 必须保留在磁盘供断点续传！
        let failedTask = store.transfers.first { $0.transferId == initialId }
        XCTAssertEqual(failedTask?.state, .failed)
        let partPath = destDir.appendingPathComponent(targetFile.name + ".nndpart").path
        XCTAssertTrue(FileManager.default.fileExists(atPath: partPath))

        // 重试必须复用原 `transferId`，续传完成后原子移除 `.nndpart` 并落盘正式文件
        let resumedId = await store.retryTransfer(initialId)
        XCTAssertEqual(resumedId, initialId)
        let completedTask = store.transfers.first { $0.transferId == initialId }
        XCTAssertEqual(completedTask?.state, .completed)
        XCTAssertEqual(completedTask?.blake3Verified, true)
        XCTAssertFalse(FileManager.default.fileExists(atPath: partPath))
        XCTAssertTrue(FileManager.default.fileExists(atPath: destDir.appendingPathComponent(targetFile.name).path))

        // 再建一个失败任务后主动取消：`.nndpart` 必须立即被清除
        let secondFile = store.entries.last { $0.kind == .file }!
        let cancelId = await store.enqueueDownload(secondFile, destinationDirURL: destDir)
        XCTAssertNotNil(cancelId)
        let secondPartPath = destDir.appendingPathComponent(secondFile.name + ".nndpart").path
        XCTAssertTrue(FileManager.default.fileExists(atPath: secondPartPath))
        store.cancelTransfer(cancelId!)
        XCTAssertFalse(FileManager.default.fileExists(atPath: secondPartPath))

        // 验证通过 `importAndEnqueueUploads` 暂存的上传文件在取消后仍保留源文件以支持 `retryTransfer` 续传，完成后自动回收暂存
        mockBackend.lastTransferClient?.simulateUploadInProgress = true
        let externalSource = URL(fileURLWithPath: mockBackend.cacheDirPath()).appendingPathComponent("user_pick.bin")
        try Data("upload-payload".utf8).write(to: externalSource)
        await store.importAndEnqueueUploads(urls: [externalSource])
        let inFlightUpload = try XCTUnwrap(store.transfers.first { $0.direction == .upload })
        XCTAssertTrue(FileManager.default.fileExists(atPath: inFlightUpload.localPath))

        // 取消上传后暂存文件必须保留，供用户点「重试」复用原 `transferId` 断点续传
        store.cancelTransfer(inFlightUpload.transferId)
        XCTAssertTrue(FileManager.default.fileExists(atPath: inFlightUpload.localPath))

        let retriedUploadId = await store.retryTransfer(inFlightUpload.transferId)
        XCTAssertEqual(retriedUploadId, inFlightUpload.transferId)
        XCTAssertFalse(FileManager.default.fileExists(atPath: inFlightUpload.localPath))
    }

    /// 验证 `RemoteSessionStore` 三态前后台分级：
    /// `.inactive` 保持视频硬解不断流仅释放修饰键；`.background` 同步解绑硬解并暂停音频；`.active` 自愈恢复并请求 IDR。
    @MainActor
    func testRemoteSessionBackgroundDetachAndZeroStuckKeys() async throws {
        let mockBackend = MockMobileBackend()
        let renderer = NoopVideoRendererEngine()
        renderer.resumeShouldRequestIdr = true
        let audio = NoopAudioSessionEngine()
        let store = RemoteSessionStore(backend: mockBackend, videoRenderer: renderer, audioEngine: audio)

        let connected = await store.connect(SessionConnectRequest(ticketOrEndpoint: "ep-host-1"))
        XCTAssertTrue(connected)
        let sessionClient = try XCTUnwrap(mockBackend.lastSessionClient)
        XCTAssertTrue(sessionClient.videoSinkAttached)

        // 激活 Ctrl 单次粘滞与虚拟鼠标拖拽锁
        store.tapModifier(.ctrl)
        store.setVirtualMouseDragLocked(true)
        XCTAssertEqual(store.stickyModifiers.ctrl, .latched)
        XCTAssertTrue(store.virtualMouseDragLocked)

        // 1. `.inactive`（下拉通知栏/控制中心或 iPad 分屏失焦）：必须保持视频不断流、音频不断流，同时立即释放修饰键与拖拽锁！
        store.handleScenePhase(.inactive)
        XCTAssertTrue(sessionClient.videoSinkAttached, ".inactive must keep videoSink attached to avoid visible freeze")
        XCTAssertFalse(renderer.isBackgroundSuspended)
        XCTAssertFalse(audio.isBackgroundSuspended)
        XCTAssertEqual(store.stickyModifiers.ctrl, .idle)
        XCTAssertFalse(store.virtualMouseDragLocked)
        XCTAssertGreaterThanOrEqual(sessionClient.releaseModifiersCallCount, 1)

        // 2. 真正退入 `.background`：同步解绑视频接收器、挂起视频渲染器并暂停 CoreAudio 引擎
        store.tapModifier(.shift)
        store.handleScenePhase(.background)
        XCTAssertFalse(sessionClient.videoSinkAttached)
        XCTAssertTrue(renderer.isBackgroundSuspended)
        XCTAssertTrue(audio.isBackgroundSuspended)
        XCTAssertEqual(audio.suspendCallCount, 1)
        XCTAssertEqual(store.stickyModifiers.shift, .idle)

        // 3. 回前台 `.active`：平滑恢复音频、重新绑定视频接收器并触发 IDR
        store.handleScenePhase(.active)
        try await Task.sleep(for: .milliseconds(25))
        XCTAssertTrue(sessionClient.videoSinkAttached)
        XCTAssertFalse(renderer.isBackgroundSuspended)
        XCTAssertFalse(audio.isBackgroundSuspended)
        XCTAssertEqual(audio.resumeCallCount, 1)
        XCTAssertGreaterThanOrEqual(sessionClient.requestIdrCallCount, 1)
    }

    /// 验证 `KeychainMasterKeyProvider` 卸载重装（沙盒纪元标记丢失）时自动清理旧密钥防 Vault 失配。
    func testKeychainProviderResetsOrphanKeyWhenSandboxMarkerMissing() throws {
        let tempDir = FileManager.default.temporaryDirectory
            .appendingPathComponent("nndesk-kc-test-\(UUID().uuidString.prefix(8))", isDirectory: true)
        defer { try? FileManager.default.removeItem(at: tempDir) }

        let serviceName = "com.nndesk.test.\(UUID().uuidString.prefix(8))"
        let provider = KeychainMasterKeyProvider(
            serviceIdentifier: serviceName,
            accountIdentifier: "master",
            sandboxDirectory: tempDir
        )
        defer { provider.deleteMasterKey() }

        XCTAssertNil(provider.loadMasterKey())
        let sampleKey = Data((0..<32).map(UInt8.init))
        provider.storeMasterKey(sampleKey)
        #if os(macOS)
        // 无头 SSH 会话下 macOS login.keychain 处于锁定态（-25308 errSecInteractionNotAllowed / -34018 errSecMissingEntitlement），
        // 仅对此两类宿主环境限制跳过，真实 Keychain 写入失败仍严格报错。
        if provider.lastStoreStatus == -25308 || provider.lastStoreStatus == -34018 {
            throw XCTSkip("macOS 无头 SSH 会话钥匙串未解锁 (OSStatus=\(provider.lastStoreStatus))，跳过实机 Keychain 写入验证")
        }
        #endif
        XCTAssertEqual(provider.loadMasterKey(), sampleKey)

        // 模拟用户卸载并重装 App：沙盒标记文件被清空，再次冷启动读取必须返回 nil 而非残留旧密钥
        let markerURL = tempDir.appendingPathComponent(".vault_keychain_epoch_v1")
        try FileManager.default.removeItem(at: markerURL)
        XCTAssertNil(provider.loadMasterKey())
    }

    /// 真实跨 FFI 链接 `libnndesk_mobile_core` 集成测试：验证 `os="ios"`、身份持久化、口令解析与端口探测。
    func testLiveRustMobileBackendBootstrapAndIosIdentity() async throws {
        let rootDir = FileManager.default.temporaryDirectory
            .appendingPathComponent("nndesk-ios-ffi-\(UUID().uuidString.prefix(8))", isDirectory: true)
        defer { try? FileManager.default.removeItem(at: rootDir) }

        let filesDir = rootDir.appendingPathComponent("files", isDirectory: true).path
        let cacheDir = rootDir.appendingPathComponent("cache", isDirectory: true).path
        let keyStore = InMemoryMasterKeyStorage()

        let backend = try LiveRustMobileBackend(
            filesDir: filesDir,
            cacheDir: cacheDir,
            deviceName: "",
            masterKeyStorage: keyStore
        )

        XCTAssertEqual(backend.clientOs(), "ios")
        let endpoint1 = backend.localEndpointId()
        XCTAssertGreaterThanOrEqual(endpoint1.count, 32)

        // 空设备名在 iOS 运行时自动归一为 "nnDesk iOS"
        let initialPrefs = backend.loadSettings()
        XCTAssertEqual(initialPrefs.deviceName, "nnDesk iOS")

        // 保存偏好与 reduceMotion 后重新加载保持一致
        var updatedPrefs = initialPrefs
        updatedPrefs.themeMode = .dark
        updatedPrefs.reduceMotion = true
        updatedPrefs.defaultTargetFps = 120
        _ = try backend.saveSettings(updatedPrefs)
        let reloaded = backend.loadSettings()
        XCTAssertEqual(reloaded.themeMode, .dark)
        XCTAssertTrue(reloaded.reduceMotion)
        XCTAssertEqual(reloaded.defaultTargetFps, 120)

        // 校验特权端口探测与推荐
        let port22 = backend.checkLocalTcpPort(22)
        XCTAssertFalse(port22.available)
        XCTAssertGreaterThanOrEqual(port22.suggestedPort, 1024)

        // 无效音频会话句柄安全返回空且不崩溃
        let audioEngine = CoreAudioSessionEngine()
        audioEngine.startSessionAudio(sessionMediaHandle: 999_999_999, playbackMuted: false)
        let pulled = audioEngine.pullPlanarFramesForTesting(frameCount: 480)
        XCTAssertEqual(pulled.popped, 0)
        audioEngine.stopSessionAudio()
    }

    /// 验证首连失败后 `reconnect()` 回退重连闭环，以及最小化收起键盘解绑视频与重返会话 IDR 自愈。
    @MainActor
    func testInitialConnectFailureReconnectAndMinimizeIdrRecovery() async throws {
        let mockBackend = MockMobileBackend()
        mockBackend.failNextSessionConnectError = "模拟首连握手超时"
        let container = AppContainer(backend: mockBackend)

        let dev = DeviceItem(
            deviceId: "dev-win-1",
            name: "主力工作站",
            endpointId: "EP-UPPER-001",
            shortEndpointId: "EP-UPPER",
            sameAccountTrusted: true
        )
        await container.startDeviceSession(dev)
        XCTAssertEqual(container.sessionStore.snapshot.phase, .failed)
        XCTAssertEqual(mockBackend.sessionConnectCallCount, 1)

        // 首连失败（client == nil）时点击重连必须回退执行 connect(lastConnectRequest)
        mockBackend.failNextSessionConnectError = nil
        await container.sessionStore.reconnect()
        XCTAssertEqual(mockBackend.sessionConnectCallCount, 2)
        XCTAssertEqual(container.sessionStore.snapshot.phase, .streaming)
        let sessionClient = try XCTUnwrap(mockBackend.lastSessionClient)
        XCTAssertTrue(sessionClient.videoSinkAttached)

        // 打开系统输入法后最小化退回主控台：必须自动收起软键盘并解绑视频流
        container.sessionStore.setKeyboardMode(.systemIme)
        container.minimizeSessionToConsole()
        XCTAssertEqual(container.activeRoute, .console)
        XCTAssertEqual(container.sessionStore.keyboardMode, .hidden)
        XCTAssertFalse(sessionClient.videoSinkAttached)

        // 重返活跃会话：重新挂载 videoSink 并主动请求 IDR 关键帧
        let idrBefore = sessionClient.requestIdrCallCount
        container.returnToActiveSession()
        try await Task.sleep(for: .milliseconds(25))
        XCTAssertEqual(container.activeRoute, .remoteSession)
        XCTAssertTrue(sessionClient.videoSinkAttached)
        XCTAssertGreaterThan(sessionClient.requestIdrCallCount, idrBefore)
    }

    /// 验证会话内三大工具抽屉目标未变时零重连复用、退出会话统一回收以及 `FileTransferStore.close()` 卫生重置。
    @MainActor
    func testSessionDrawerReuseAndExitClosesAllToolStores() async throws {
        let mockBackend = MockMobileBackend()
        let container = AppContainer(backend: mockBackend)
        XCTAssertEqual(FileTransferStore.uploadStagingMaxAgeSeconds, 3600)

        let dev = DeviceItem(
            deviceId: "dev-reuse-1",
            name: "开发机",
            endpointId: "ep-reuse-001",
            shortEndpointId: "ep-reuse",
            status: .online,
            sameAccountTrusted: true
        )
        await container.startDeviceSession(dev)
        XCTAssertTrue(container.hasActiveSession)

        // 首次滑出端口映射抽屉并添加规则，关闭后再滑出不得重调 open() 杀断已有隧道
        await container.openSessionDrawerTool(.portForward)
        XCTAssertEqual(mockBackend.openPortForwardCallCount, 1)
        container.portForwardStore.setRemotePortDraft("5173")
        let added = await container.portForwardStore.submitNewTunnel()
        XCTAssertTrue(added)
        XCTAssertEqual(container.portForwardStore.tunnels.count, 1)

        container.closeSessionDrawer()
        await container.openSessionDrawerTool(.portForward)
        XCTAssertEqual(mockBackend.openPortForwardCallCount, 1)
        XCTAssertEqual(container.portForwardStore.tunnels.count, 1)

        // 文件传输与终端抽屉同样在同会话内复用连接
        await container.openSessionDrawerTool(.fileTransfer)
        await container.openSessionDrawerTool(.fileTransfer)
        XCTAssertEqual(mockBackend.openFileTransferCallCount, 1)

        await container.openSessionDrawerTool(.terminal)
        await container.openSessionDrawerTool(.terminal)
        XCTAssertEqual(mockBackend.openTerminalCallCount, 1)

        // 退出远控会话必须一并关闭全部三大工具 Store，清理目录/队列/隧道状态
        await container.exitActiveSession()
        XCTAssertFalse(container.fileTransferStore.isConnected)
        XCTAssertTrue(container.fileTransferStore.entries.isEmpty)
        XCTAssertTrue(container.fileTransferStore.transfers.isEmpty)
        XCTAssertNil(container.fileTransferStore.activeTargetKey)
        XCTAssertFalse(container.portForwardStore.isConnected)
        XCTAssertTrue(container.portForwardStore.tunnels.isEmpty)
        XCTAssertFalse(container.terminalStore.isConnected)
        XCTAssertTrue(container.terminalStore.sessions.isEmpty)
    }

    /// 验证带空格/连字符 PIN 清洗与快速启动单连接闭环（失败留当前页，成功复用会话句柄并弹成功 Toast）。
    @MainActor
    func testCredentialNormalizationAndQuickLaunchSingleSessionClosedLoop() async throws {
        XCTAssertEqual(
            ConnectionAuthKind.resolve(sameAccountTrusted: true, rawCredential: "847 291").kind,
            .trustedPeer
        )
        let pinSpaced = ConnectionAuthKind.resolve(sameAccountTrusted: false, rawCredential: " 847 291 ")
        XCTAssertEqual(pinSpaced.kind, .temporaryPin)
        XCTAssertEqual(pinSpaced.normalizedCredential, "847291")

        let pinHyphen = ConnectionAuthKind.resolve(sameAccountTrusted: false, rawCredential: "847-291")
        XCTAssertEqual(pinHyphen.kind, .temporaryPin)
        XCTAssertEqual(pinHyphen.normalizedCredential, "847291")

        let fixedPwd = ConnectionAuthKind.resolve(sameAccountTrusted: false, rawCredential: " My-Fixed#2026 ")
        XCTAssertEqual(fixedPwd.kind, .unattendedPassword)
        XCTAssertEqual(fixedPwd.normalizedCredential, "My-Fixed#2026")

        let untrustedDev = DeviceItem(
            deviceId: "dev-guest-1",
            name: "设计工作站",
            endpointId: "ep-guest-99",
            shortEndpointId: "ep-guest",
            status: .online,
            sameAccountTrusted: false
        )
        let mockBackend = MockMobileBackend(devices: [untrustedDev])
        let container = AppContainer(backend: mockBackend)

        // 验证远程协助口令请求也将格式化显示的 "847 291" 还原为紧凑 6 位 PIN
        container.consoleStore.updateAssistTicketDraft("ep-guest-99")
        container.consoleStore.updateAssistCredentialDraft("847 291")
        let assistReq = try XCTUnwrap(container.consoleStore.buildAssistConnectRequest(maxScreenFps: 60))
        XCTAssertEqual(assistReq.authKind, .temporaryPin)
        XCTAssertEqual(assistReq.credential, "847291")

        // 快速启动：建连失败时必须留在详情页且不发起 launchRemoteApp
        container.openDeviceDetail(deviceId: untrustedDev.deviceId)
        container.consoleStore.deviceAuthorization.remember("847 291", for: untrustedDev)
        mockBackend.failNextSessionConnectError = "验证码错误"
        let app = RemoteAppItem(name: "Blender", executablePath: "C:\\Blender\\blender.exe")
        await container.launchQuickAppAndEnterSession(app, on: untrustedDev, credential: "847 291")
        XCTAssertEqual(container.activeRoute, .deviceDetail(deviceId: untrustedDev.deviceId))
        XCTAssertNil(mockBackend.lastLaunchedApp)
        XCTAssertNil(container.consoleStore.deviceAuthorization.credential(for: untrustedDev, activeSession: false))

        // 快速启动：建连成功时复用同一会话 activeSessionHandle 单连接启动并弹出成功 Toast
        mockBackend.failNextSessionConnectError = nil
        await container.launchQuickAppAndEnterSession(app, on: untrustedDev, credential: "847 291")
        XCTAssertEqual(container.activeRoute, .remoteSession)
        XCTAssertEqual(mockBackend.lastConnectRequest?.authKind, .temporaryPin)
        XCTAssertEqual(mockBackend.lastConnectRequest?.credential, "847291")
        XCTAssertEqual(mockBackend.lastLaunchedAppTarget?.activeSessionHandle, 1001)
        XCTAssertEqual(mockBackend.lastLaunchedApp?.name, "Blender")
        XCTAssertEqual(container.toast?.text, "已为您在远端启动「Blender」")
    }

    /// 验证观看模式双向锁、大小写无关 `endpointId` 恢复操控、空剪贴板提示、Bonjour 联动与多分块流式文件拷贝。
    @MainActor
    func testViewOnlyTwoWayLockCaseInsensitiveEndpointAndPlatformBridges() async throws {
        final class CountingBonjourBrowser: BonjourPeerBrowserProtocol, @unchecked Sendable {
            private let lock = NSLock()
            private(set) var startCount = 0
            private(set) var stopCount = 0
            func startBrowsing() { lock.withLock { startCount += 1 } }
            func stopBrowsing() { lock.withLock { stopCount += 1 } }
        }

        let bonjour = CountingBonjourBrowser()
        let mockBackend = MockMobileBackend()
        let container = AppContainer(backend: mockBackend, bonjourBrowser: bonjour)
        XCTAssertEqual(container.consoleStore.appVersion, "0.1.6")

        // 开启 LAN 发现同步拉起 Bonjour，退后台同步停止
        container.consoleStore.setLanDiscoveryEnabled(true)
        XCTAssertEqual(bonjour.startCount, 1)
        container.handleScenePhaseChanged(isActive: false)
        XCTAssertFalse(container.consoleStore.lanDiscoveryEnabled)
        XCTAssertGreaterThanOrEqual(bonjour.stopCount, 1)

        // 空剪贴板轻提示
        container.sessionStore.notifyClipboardEmpty()
        XCTAssertNotNil(container.toast?.text)

        // 被控端仅授予观看权限时，禁止切为鼠标操控模式
        mockBackend.nextSessionGrantedFullControl = false
        let restrictedDev = DeviceItem(
            deviceId: "dev-ro",
            name: "只读演示机",
            endpointId: "AbCdEf-0099",
            shortEndpointId: "AbCdEf",
            status: .online,
            sameAccountTrusted: true
        )
        await container.startDeviceSession(restrictedDev, viewOnly: false)
        XCTAssertEqual(container.sessionStore.snapshot.interactionMode, .viewOnly)
        container.sessionStore.setInteractionMode(.mousePointer)
        XCTAssertEqual(container.sessionStore.snapshot.interactionMode, .viewOnly)
        XCTAssertEqual(container.toast?.style, .warning)
        await container.exitActiveSession()

        // 拥有完整控制权的会话先以观看模式打开，随后用全小写 endpointId + viewOnly: false 重进应复用会话并恢复默认操控模式
        mockBackend.nextSessionGrantedFullControl = true
        await container.startDeviceSession(restrictedDev, viewOnly: true)
        XCTAssertEqual(container.sessionStore.snapshot.interactionMode, .viewOnly)
        let connectsBefore = mockBackend.sessionConnectCallCount

        let lowerCasePeer = DeviceItem(
            deviceId: "dev-ro",
            name: "只读演示机",
            endpointId: "abcdef-0099",
            shortEndpointId: "abcdef",
            status: .online,
            sameAccountTrusted: true
        )
        await container.startDeviceSession(lowerCasePeer, viewOnly: false)
        XCTAssertEqual(mockBackend.sessionConnectCallCount, connectsBefore)
        XCTAssertEqual(container.sessionStore.snapshot.interactionMode, container.consoleStore.settings.defaultInteractionMode)

        // 验证 SecurityScopedFileStreamer 多 64KiB 分块无损拷贝
        let tempDir = FileManager.default.temporaryDirectory.appendingPathComponent("nndesk-chunk-\(UUID().uuidString.prefix(8))")
        try FileManager.default.createDirectory(at: tempDir, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: tempDir) }
        let srcURL = tempDir.appendingPathComponent("source_200kb.bin")
        let dstURL = tempDir.appendingPathComponent("dest_200kb.bin")
        let rawPayload = Data((0..<(200 * 1024)).map { UInt8(($0 * 13 + 7) & 0xFF) })
        try rawPayload.write(to: srcURL)
        try SecurityScopedFileStreamer.copyInFixedChunks(from: srcURL, to: dstURL)
        XCTAssertEqual(try Data(contentsOf: dstURL), rawPayload)
    }

    /// 验证 `FileTransferStore.enqueueDownload` 净化恶意相对路径文件名（防 `../` 越权写出目标目录）。
    @MainActor
    func testFileTransferDownloadSanitizesTraversalFilename() async throws {
        let mockBackend = MockMobileBackend()
        let store = FileTransferStore(backend: mockBackend)
        await store.open(target: ToolLaunchTarget(ticketOrEndpoint: "ep-sec"))

        let baseDir = FileManager.default.temporaryDirectory
            .appendingPathComponent("nndesk-dl-sec-\(UUID().uuidString.prefix(8))", isDirectory: true)
        let nestedDir = baseDir.appendingPathComponent("downloads", isDirectory: true)
        defer { try? FileManager.default.removeItem(at: baseDir) }

        let maliciousEntry = RemoteFileEntry(
            name: "../../evil.txt",
            path: "C:/../../evil.txt",
            kind: .file,
            sizeBytes: 128
        )
        let tid = await store.enqueueDownload(maliciousEntry, destinationDirURL: nestedDir)
        XCTAssertNotNil(tid)
        let task = try XCTUnwrap(store.transfers.first { $0.transferId == tid })
        // 落盘路径必须被严格收敛在 `nestedDir/evil.txt`，绝不逃逸到父目录
        XCTAssertEqual(URL(fileURLWithPath: task.localPath).deletingLastPathComponent().standardizedFileURL, nestedDir.standardizedFileURL)
        XCTAssertEqual(URL(fileURLWithPath: task.localPath).lastPathComponent, "evil.txt")
    }
}
