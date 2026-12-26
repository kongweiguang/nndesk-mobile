// @author kongweiguang

import Foundation

// MARK: - 远控键盘、粘滞键防卡死、虚拟鼠标胶囊与控制中心操作扩展

extension RemoteSessionStore {
    public func setVirtualMouseVisible(_ visible: Bool) {
        if !visible && virtualMouseDragLocked {
            setVirtualMouseDragLocked(false)
        }
        virtualMouseVisible = visible
    }

    public func setVirtualMouseDragLocked(_ locked: Bool) {
        guard locked != virtualMouseDragLocked else { return }
        if locked && snapshot.interactionMode == .viewOnly { return }
        virtualMouseDragLocked = locked
        setMouseButton(.left, pressed: locked, at: nil)
    }

    // MARK: - 虚拟键盘、系统输入法（IME）与物理外接键盘

    public func setKeyboardMode(_ mode: SessionKeyboardMode) {
        if mode != keyboardMode {
            brakeActiveMomentum()
            if mode == .hidden {
                imeArbiter.unmarkText()
                if imeMarkedText != nil { imeMarkedText = nil }
            }
            keyboardMode = mode
        }
    }

    public func setPcKeyboardPage(_ page: PcKeyboardPage) {
        guard pcKeyboardPage != page else { return }
        pcKeyboardPage = page
    }

    public func tapPcKey(_ spec: PcKeySpec) {
        guard snapshot.interactionMode != .viewOnly else { return }
        let nowMs = Self.monotonicNowMs()
        let cmds = PcVirtualKeyboardCatalog.dispatchKeySpec(
            spec,
            stickyMachine: &stickyMachine,
            isRemoteMacOS: snapshot.remoteOs.isMacOS,
            nowMs: nowMs,
            onToggleCapsLock: { [weak self] in
                self?.capsLockOn.toggle()
            }
        )
        updateStickyModifiersIfChanged(stickyMachine.snapshot)
        dispatchKeyboardWireCommands(cmds)
    }

    public func tapModifier(_ mod: SessionModifierKey) {
        guard snapshot.interactionMode != .viewOnly else { return }
        let cmds = stickyMachine.onModifierTap(mod, nowMs: Self.monotonicNowMs())
        updateStickyModifiersIfChanged(stickyMachine.snapshot)
        dispatchKeyboardWireCommands(cmds)
    }

    public func tapShortcutCombo(_ hidUsages: [Int32]) {
        guard snapshot.interactionMode != .viewOnly, !hidUsages.isEmpty else { return }
        let releaseCmds = stickyMachine.onPointerClickCompleted()
        updateStickyModifiersIfChanged(stickyMachine.snapshot)
        dispatchKeyboardWireCommands(releaseCmds)
        client?.sendKeyCombo(hidUsages: hidUsages)
    }

    public func setImeMarkedText(_ text: String?) {
        imeArbiter.updateMarkedText(text)
        if imeMarkedText != imeArbiter.markedText {
            imeMarkedText = imeArbiter.markedText
        }
    }

    public func commitImeText(_ text: String) {
        guard snapshot.interactionMode != .viewOnly else { return }
        let submissions = imeArbiter.commitInsertText(
            text,
            stickyMachine: &stickyMachine,
            nowMs: Self.monotonicNowMs()
        )
        if imeMarkedText != imeArbiter.markedText {
            imeMarkedText = imeArbiter.markedText
        }
        updateStickyModifiersIfChanged(stickyMachine.snapshot)

        for item in submissions {
            switch item {
            case .wireCommands(let cmds):
                dispatchKeyboardWireCommands(cmds)
            case .unicodeText(let str):
                client?.sendText(str)
            }
        }
    }

    public func sendBackspaceKey() {
        guard snapshot.interactionMode != .viewOnly else { return }
        let cmds = imeArbiter.handleDeleteBackward(stickyMachine: &stickyMachine)
        updateStickyModifiersIfChanged(stickyMachine.snapshot)
        dispatchKeyboardWireCommands(cmds)
    }

    /// 外接蓝牙/妙控物理键盘直通（带同帧单字符去重登记）。
    public func sendHardwareHidKey(
        hidUsage: Int32,
        pressed: Bool,
        modifiersMask: Int32 = 0,
        equivalentChar: Character? = nil
    ) {
        if pressed && snapshot.interactionMode == .viewOnly { return }
        if pressed {
            imeArbiter.recordHardwareKeyPress(equivalentChar: equivalentChar, nowMs: Self.monotonicNowMs())
        }
        let combinedMask = modifiersMask | stickyMachine.snapshot.activeBitmask
        client?.sendHidKey(hidUsage: hidUsage, pressed: pressed, modifiersMask: combinedMask)
    }

    /// 立即清空本地粘滞修饰键并向远端下发 `releaseAllModifiers()`（供外接物理键盘失焦排空普通键 `keyUp` 后联动调用）。
    public func releaseHardwareModifiersImmediately() {
        let cmds = stickyMachine.forceReleaseAll()
        updateStickyModifiersIfChanged(stickyMachine.snapshot)
        dispatchKeyboardWireCommands(cmds)
    }

    /// 零卡键绝对红线：在失焦、退后台、打开抽屉、切换观看模式或断线时立即排空已按下物理普通键、粘滞修饰键与左键锁。
    public func releaseAllModifiersAndLocks() {
        brakeActiveMomentum()
        for hook in hardwareKeyReleaseHooks.values {
            hook()
        }
        let interruptOutputs = gestureMachine.cancelOrInterrupt()
        applyGestureOutputs(interruptOutputs)
        if virtualMouseDragLocked {
            virtualMouseDragLocked = false
            client?.sendMouseButton(
                .left,
                pressed: false,
                displayId: snapshot.activeDisplayId,
                xUnit: localCursorNormalized.x,
                yUnit: localCursorNormalized.y
            )
        }
        let cmds = stickyMachine.forceReleaseAll()
        updateStickyModifiersIfChanged(stickyMachine.snapshot)
        imeArbiter.unmarkText()
        if imeMarkedText != nil { imeMarkedText = nil }
        dispatchKeyboardWireCommands(cmds)
    }

    func updateStickyModifiersIfChanged(_ next: StickyModifierSnapshot) {
        guard stickyModifiers != next else { return }
        stickyModifiers = next
    }

    // MARK: - 控制中心全量实时控制开关

    public func setInteractionMode(_ mode: SessionInteractionMode) {
        if mode != .viewOnly && !snapshot.grantedFullControl {
            onToast?("被控端仅授予观看权限，无法切换为操控模式", .warning)
            return
        }
        if mode != snapshot.interactionMode {
            brakeActiveMomentum()
        }
        if mode != .touchScroll {
            gestureMachine.stopMomentum()
        }
        if mode == .viewOnly {
            releaseAllModifiersAndLocks()
            keyboardMode = .hidden
        }
        snapshot.interactionMode = mode
        client?.setInteractionMode(mode)
    }

    public func switchDisplay(_ displayId: Int32) async {
        guard let client else { return }
        do {
            try await client.switchDisplay(displayId)
        } catch {
            onToast?(LiveRustTypeMappers.describeError(error), .error)
        }
    }

    public func createVirtualDisplay(width: Int32, height: Int32, refreshHz: Int32) async {
        guard let client else { return }
        do {
            try await client.createVirtualDisplay(width: width, height: height, refreshHz: refreshHz)
            onToast?("已请求新增扩展虚拟显示器", .success)
        } catch {
            onToast?(LiveRustTypeMappers.describeError(error), .error)
        }
    }

    public func removeVirtualDisplay(_ displayId: Int32) async {
        guard let client else { return }
        do {
            try await client.removeVirtualDisplay(displayId)
        } catch {
            onToast?(LiveRustTypeMappers.describeError(error), .error)
        }
    }

    public func setAdaptiveDisplay(
        _ enabled: Bool,
        screenWidthPx: Int32,
        screenHeightPx: Int32,
        refreshHz: Int32,
        exclusive: Bool = false
    ) async {
        guard let client else { return }
        // 直接透传真实横竖屏画布像素，由 Rust 内核统一执行 8px 对齐与上下限夹紧，避免竖屏被强行翻转成横屏。
        do {
            try await client.setAdaptiveMobileDisplayMode(
                enabled: enabled,
                exclusive: exclusive,
                widthPx: screenWidthPx,
                heightPx: screenHeightPx,
                refreshHz: refreshHz
            )
        } catch {
            onToast?(LiveRustTypeMappers.describeError(error), .error)
        }
    }

    public func setDisplayDpiScale(displayId: Int32, scalePercent: Int32) async {
        guard let client else { return }
        do {
            try await client.setDisplayDpiScale(displayId: displayId, scalePercent: scalePercent)
        } catch {
            onToast?(LiveRustTypeMappers.describeError(error), .error)
        }
    }

    public func setStreamQuality(preset: StreamQualityPreset, targetFps: Int32) async {
        guard let client else { return }
        do {
            try await client.setStreamQuality(preset: preset, targetFps: targetFps)
        } catch {
            onToast?(LiveRustTypeMappers.describeError(error), .error)
        }
    }

    public func setForceRelay(_ enabled: Bool) async {
        guard let client else { return }
        do {
            try await client.setForceRelay(enabled)
        } catch {
            onToast?(LiveRustTypeMappers.describeError(error), .error)
        }
    }

    public func requestIdr() async {
        guard let client else { return }
        try? await client.requestIdr()
    }

    /// 用户点击兼容模式重试：切到 H.264 显式软件解码并请求新 IDR。
    public func retryVideoCompatibility() async {
        guard !isRetryingVideoRecovery, let client else { return }
        isRetryingVideoRecovery = true
        defer { isRetryingVideoRecovery = false }
        do {
            try await client.retryVideoCompatibility()
        } catch {
            onToast?(LiveRustTypeMappers.describeError(error), .error)
        }
    }

    public func setLocalAudioMuted(_ muted: Bool) async {
        audioEngine.setPlaybackMuted(muted)
        snapshot.localAudioMuted = muted
        if let client {
            try? await client.setLocalAudioMuted(muted)
        }
    }

    public func setMicPassthrough(_ enabled: Bool) async {
        guard let client else { return }
        if enabled {
            let granted = await audioEngine.setMicrophoneCaptureEnabled(true)
            guard granted else {
                snapshot.micPassthroughEnabled = false
                onToast?("未获得麦克风权限，请在系统设置中开启", .warning)
                return
            }
        } else {
            _ = await audioEngine.setMicrophoneCaptureEnabled(false)
        }
        do {
            try await client.setMicPassthrough(enabled)
        } catch {
            if enabled { _ = await audioEngine.setMicrophoneCaptureEnabled(false) }
            onToast?(LiveRustTypeMappers.describeError(error), .error)
        }
    }

    public func setHostAudioMuted(_ muted: Bool) async {
        guard snapshot.capabilities.supportsHostMute, snapshot.canMutateRemote, let client else {
            onToast?("当前会话不允许变更被控端静音", .warning)
            return
        }
        do {
            try await client.setHostAudioMuted(muted)
        } catch {
            onToast?(LiveRustTypeMappers.describeError(error), .error)
        }
    }

    public func setPrivacyCurtain(_ enabled: Bool) async {
        guard let client else { return }
        do {
            try await client.setPrivacyCurtain(enabled)
        } catch {
            onToast?(LiveRustTypeMappers.describeError(error), .error)
        }
    }

    public func setAutoLockOnDisconnect(_ enabled: Bool) async {
        guard let client else { return }
        try? await client.setAutoLockOnDisconnect(enabled)
    }

    public func sendPowerAction(_ action: RemotePowerActionKind) async {
        guard let client else { return }
        do {
            try await client.sendPowerAction(action)
            onToast?("系统控制指令已发送", .info)
        } catch {
            onToast?(LiveRustTypeMappers.describeError(error), .error)
        }
    }

    /// 主动请求被控端启用高权限系统服务以解除 Windows UIPI / 锁屏安全桌面拦截。
    ///
    /// 设计原因与约束：
    /// - 观看模式或已有在途请求时直接拦截，避免重复触发远端 UAC 弹窗；
    /// - 请求发出后启动受 `connectGeneration` 守卫的 30 秒自动复位定时器，若远端未回执 `SystemControlAck`
    ///   （例如用户直接关闭远端 UAC 提示或网络丢包），超时后自动解除 `inputElevationInFlight`，防止按钮永久卡在「等待确认…」。
    public func requestInputElevation() async {
        guard snapshot.grantedFullControl, snapshot.interactionMode != .viewOnly else {
            onToast?("当前处于观看模式，请先切换为控制模式后再请求启用高权限控制", .info)
            return
        }
        guard !inputElevationInFlight, let client else { return }
        let expectedGeneration = connectGeneration
        inputElevationInFlight = true
        cancelInputElevationTimeout()
        do {
            try await client.requestInputElevation()
            guard connectGeneration == expectedGeneration else { return }
            onToast?("已请求启用被控端系统服务，请在远端确认提权提示…", .info)
            let timeout = inputElevationTimeoutDuration
            inputElevationTimeoutTask = Task { @MainActor [weak self] in
                try? await Task.sleep(for: timeout)
                guard !Task.isCancelled,
                      let self,
                      self.connectGeneration == expectedGeneration,
                      self.inputElevationInFlight
                else { return }
                self.inputElevationInFlight = false
                self.inputElevationTimeoutTask = nil
            }
        } catch {
            guard connectGeneration == expectedGeneration else { return }
            inputElevationInFlight = false
            cancelInputElevationTimeout()
            onToast?(LiveRustTypeMappers.describeError(error), .error)
        }
    }

    /// 临时收起顶缘 UIPI 高权限控制提示条。
    public func dismissInputElevationBanner() {
        inputElevationRequired = false
    }

    public func sendClipboardText(_ text: String) async {
        guard !text.isEmpty else {
            notifyClipboardEmpty()
            return
        }
        guard let client else { return }
        do {
            try await client.sendClipboardText(text)
            onToast?("已同步剪贴板到远端电脑", .success)
        } catch {
            onToast?(LiveRustTypeMappers.describeError(error), .error)
        }
    }

    /// 供本地系统粘贴板为空时触发轻提示，避免用户点击「发送剪贴板」无任何反馈。
    public func notifyClipboardEmpty() {
        onToast?("当前剪贴板为空，暂无可同步文本", .info)
    }

    // MARK: - 内部指令派发辅助

    func dispatchKeyboardWireCommands(_ commands: [KeyboardWireCommand]) {
        guard let client else { return }
        for cmd in commands {
            switch cmd {
            case .hidKey(let usage, let pressed, let mask):
                client.sendHidKey(hidUsage: usage, pressed: pressed, modifiersMask: mask)
            case .keyCombo(let usages):
                client.sendKeyCombo(hidUsages: usages)
            case .releaseAllModifiers:
                client.releaseAllModifiers()
            }
        }
    }

    func applyGestureOutputs(_ outputs: [PointerGestureOutput]) {
        for out in outputs {
            switch out {
            case .moveRelative(let dx, let dy):
                movePointerRelativePreAccelerated(dxPts: dx, dyPts: dy)
            case .moveAbsolute(let pt):
                movePointerAbsolute(viewPoint: pt)
            case .mouseButton(let btn, let pressed, let pt):
                setMouseButton(btn, pressed: pressed, at: pt)
            case .click(let btn, let pt):
                clickMouse(btn, at: pt)
            case .doubleClick(let pt):
                doubleClickMouse(at: pt)
            case .wheel(let dx, let dy, let hiRes):
                sendWheel(deltaX: dx, deltaY: dy, highResolution: hiRes)
            case .pinchZoom(let delta, let focal):
                handlePinchZoom(scaleDelta: delta, focalPoint: focal)
            case .panViewport(let dx, let dy):
                updateViewportIfChanged(SessionViewportMath.applyPan(state: viewport, deltaX: dx, deltaY: dy))
            case .triggerHapticLongPress, .triggerHapticDragLock, .momentumLaunched:
                break
            }
        }
    }

    static func monotonicNowMs() -> Int64 {
        Int64((ProcessInfo.processInfo.systemUptime * 1000.0).rounded())
    }
}
