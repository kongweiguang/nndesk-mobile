// @author kongweiguang
package com.nndesk.mobile.bridge

import android.net.Uri
import android.view.Surface
import com.nndesk.mobile.theme.NnDeskThemeMode
import kotlinx.coroutines.flow.StateFlow

/**
 * 远程桌面会话控制器契约（由 `@android-session` 消费，`@android-foundation` 对接 Rust `MobileRemoteSession` + JNI）。
 */
interface RemoteSessionController {
    val state: StateFlow<RemoteSessionUiState>

    /** 绑定 `SurfaceView` 的原生 `Surface` 启动或热更新 `AMediaCodec` 低延迟硬解。 */
    fun attachSurface(surface: Surface, width: Int, height: Int)

    /** 在 `surfaceDestroyed` 同步立即停止硬解并释放 `ANativeWindow`，杜绝退后台/息屏崩溃。 */
    fun detachSurface()

    /** 发送 `0..65535` 归一化绝对鼠标位置（并同步更新本地光标叠加坐标）。 */
    fun sendMouseMove(displayId: Int, xNorm: Int, yNorm: Int)

    /** 发送 `[0f, 1f]` 归一化单位绝对鼠标位置。 */
    fun sendMouseMoveUnit(displayId: Int, xUnit: Float, yUnit: Float) {
        val nx = (xUnit.coerceIn(0f, 1f) * 65535f).toInt()
        val ny = (yUnit.coerceIn(0f, 1f) * 65535f).toInt()
        sendMouseMove(displayId, nx, ny)
    }

    /** 发送带平滑加速度曲线的相对位移增量，同时推进本地 0ms 光标坐标。 */
    fun sendMouseRelative(dx: Int, dy: Int)

    /** 发送鼠标按键按下/抬起（可选附带 `0..65535` 归一化坐标）。 */
    fun sendMouseButton(
        button: RemoteMouseButton,
        pressed: Boolean,
        displayId: Int,
        xNorm: Int? = null,
        yNorm: Int? = null,
    )

    /** 发送鼠标按键按下/抬起（可选附带 `[0f, 1f]` 单位坐标）。 */
    fun sendMouseButtonUnit(
        button: RemoteMouseButton,
        pressed: Boolean,
        displayId: Int,
        xUnit: Float? = null,
        yUnit: Float? = null,
    ) {
        sendMouseButton(
            button = button,
            pressed = pressed,
            displayId = displayId,
            xNorm = xUnit?.let { (it.coerceIn(0f, 1f) * 65535f).toInt() },
            yNorm = yUnit?.let { (it.coerceIn(0f, 1f) * 65535f).toInt() },
        )
    }

    /** 发送平滑或离散滚轮事件。 */
    fun sendMouseWheel(deltaX: Int, deltaY: Int, highRes: Boolean = true)

    /** 发送 USB HID Usage Page `0x07` 键码按下/抬起事件。 */
    fun sendKeyHid(hidUsage: Int, pressed: Boolean, modifiersMask: Int = 0)

    /** 一键触发组合键（顺序按下全部键码后逆序释放）。 */
    fun sendKeyCombo(hidUsages: List<Int>)

    /** 通过可靠控制流注入整句中文或非 ASCII Unicode 文本。 */
    fun sendText(text: String)

    /** 强制释放全部远端修饰键（失焦、退后台、切观看模式、断连时必须调用）。 */
    fun releaseAllModifiers()

    /** 切换鼠标指针 / 触屏直点 / 观看防误触模式。 */
    fun setInteractionMode(mode: SessionInteractionMode)

    /** 切换远端目标物理或虚拟显示器。 */
    fun switchDisplay(displayId: Int)

    /** 请求新建并挂载远端扩展虚拟显示器。 */
    fun attachVirtualDisplay(width: Int = 1920, height: Int = 1080, refreshHz: Int = 60)

    /** 单独卸载指定虚拟显示器。 */
    fun detachVirtualDisplay(displayId: Int)

    /** 开启或关闭自适应本手机屏幕比例的专属虚拟屏。 */
    fun setPhoneAspectVirtualDisplay(
        enabled: Boolean,
        widthPx: Int,
        heightPx: Int,
        refreshHz: Int = 60,
    )

    /** 调整指定远端显示器的系统 DPI 缩放百分比（100/125/150/175/200）。 */
    fun setDisplayDpiScale(displayId: Int, scalePercent: Int)

    /** 热切换串流画质档位与目标帧率。 */
    fun setStreamQuality(tier: StreamQualityTier, targetFps: Int)

    /** 仅针对当前远控会话强制开启或关闭加密中转链路。 */
    fun setForceRelay(enabled: Boolean)

    /** 切换手机本地音频播放静音。 */
    fun setLocalAudioMuted(muted: Boolean)

    /** 开启或关闭手机麦克风 Opus 语音上行（需已获 `RECORD_AUDIO` 权限）。 */
    fun setMicPassthrough(enabled: Boolean)

    /** 开启或关闭被控端电脑扬声器静音运行。 */
    fun setHostMuted(muted: Boolean)

    /** 开启或关闭被控端物理屏幕防窥黑幕。 */
    fun setPrivacyScreen(enabled: Boolean)

    /** 设置退出远控时是否自动锁定被控端电脑屏幕。 */
    fun setLockOnDisconnect(enabled: Boolean)

    /** 请求切换手机会话视窗横竖屏锁定方向。 */
    fun setLandscapeLocked(landscape: Boolean)

    /** 向被控端发送 `Ctrl+Alt+Del` 安全组合键。 */
    fun sendCtrlAltDel()

    /** 执行远端电源控制动作（锁屏/注销/重启/关机）。 */
    fun sendPowerCommand(command: RemotePowerCommand)

    /** 读取手机剪贴板（或传入显式文本）并同步发送至远端电脑。 */
    fun syncClipboardToRemote(textOverride: String? = null)

    /** 手动请求远端立即生成 IDR 关键帧刷新画面。 */
    fun requestIdr()

    /** 关闭顶部非破坏提示条。 */
    fun dismissBanner()

    /** 手动立即触发断线重连。 */
    fun reconnect()

    /**
     * 请求被控端启用高权限系统服务以解除 Windows UIPI / UAC 高权限窗口拦截（30s 超时自动复位）。
     * 默认空实现：预览/假控制器无需关心提权。
     */
    fun requestInputElevation() {}

    /** 关闭 UIPI 高权限受限横幅（不影响会话与已发出的提权请求）。 */
    fun dismissInputElevationBanner() {}

    /** 开启/关闭跨平台免驱动「单窗就地自适应」（原物理屏活动窗口贴合当前画布尺寸）。 */
    fun setMobileWindowFit(
        enabled: Boolean,
        canvasWidthPt: Int,
        canvasHeightPt: Int,
        devicePixelRatioX100: Int,
        isTablet: Boolean,
    ) {}

    /** 调整远端活动窗口字号缩放：`A-` 传 `-1`，`A+` 传 `1`，`100%` 传 `0` 归零。 */
    fun adjustRemoteFontZoom(delta: Int) {}

    /** 一键强制还原被控端全部经单窗自适应调整过的窗口几何与字号。 */
    fun restoreAllRemoteWindows() {}

    /** 对当前活跃远控会话执行白话链路诊断并生成代理规则与 AI 排障提示词。 */
    fun runLinkDiagnosis() {}

    /** 在远控会话内将诊断生成的代理规则或 AI 排障提示词写入手机剪贴板并弹出轻提示。 */
    fun copyTextToClipboard(label: String, text: String) {}

    /** 幂等断开当前远控会话（自动释放修饰键、还原自适应虚拟屏并停止前台保活服务）。 */
    fun disconnect()
}

/**
 * 原生远程终端控制器契约（由 `@android-tools` 消费，支持免视频独立直开与远控会话内叠加）。
 */
interface TerminalController {
    val state: StateFlow<TerminalUiState>

    /** 新建命名持久化终端会话（`shell` 可传 `"pwsh"` / `"powershell"` / `"cmd"` / `"sh"` 或 `null` 自动探测）。 */
    fun createSession(
        shell: String? = null,
        name: String? = null,
        rows: Int = 24,
        cols: Int = 80,
    )

    /** 切换当前激活展示的终端会话标签。 */
    fun switchSession(sessionId: String)

    /** 附着既有持久化终端会话并按当前画布行列重绘回放。 */
    fun attachSession(sessionId: String, rows: Int, cols: Int)

    /** 重命名指定终端会话标签。 */
    fun renameSession(sessionId: String, newName: String)

    /** 销毁并终止指定持久化终端会话。 */
    fun closeSession(sessionId: String)

    /** 按画布像素与等宽字号计算出的新行列尺寸调整当前终端 PTY。 */
    fun resize(rows: Int, cols: Int)

    /** 向当前激活终端写入原始字节流（如控制转义序列）。 */
    fun sendStdin(bytes: ByteArray)

    /** 向当前激活终端写入 UTF-8 字符串输入。 */
    fun sendText(text: String) {
        sendStdin(text.encodeToByteArray())
    }

    /** 按行数上下回溯终端历史滚屏缓冲（正数向上看历史，负数向下回底部）。 */
    fun scrollBy(deltaLines: Int)

    /** 一键滚回终端实时输出最底部。 */
    fun scrollToBottom()

    /** 提取指定网格起止坐标范围内的纯文本以供选区复制。 */
    fun extractSelectionText(startRow: Int, startCol: Int, endRow: Int, endCol: Int): String

    /** 将文本写入手机系统剪贴板。 */
    fun copyToClipboard(text: String)

    /** 用户主动点击“粘贴”时读取手机系统剪贴板文本。 */
    fun readClipboardText(): String?

    /** 清除顶部提示或错误信息。 */
    fun dismissMessage()

    /** 释放当前终端客户端视图句柄（服务端持久化 PTY 仍按协议保留供下次重连附着）。 */
    fun close()
}

/**
 * 流式双向文件浏览与传输控制器契约（由 `@android-tools` 消费）。
 */
interface FileTransferController {
    val state: StateFlow<FileTransferUiState>

    /** 列出远端电脑盘符与快捷根目录。 */
    fun navigateToRoots()

    /** 进入指定远端目录绝对路径。 */
    fun navigateTo(path: String)

    /** 返回当前远端目录的父级目录（已在父级为空时退回盘符根列表）。 */
    fun navigateUp()

    /** 静默刷新当前远端目录列表。 */
    fun refreshDirectory()

    /** 在当前远端目录下新建子文件夹。 */
    fun createRemoteDirectory(name: String)

    /** 通过系统 SAF 选择器返回的文档 `Uri` 列表批量流式上传至当前远端目录。 */
    fun uploadUris(uris: List<Uri>)

    /** 将远端文件流式下载写入系统 SAF `CreateDocument` 指定的本地目标 `Uri`。 */
    fun downloadToUri(remoteFile: RemoteFsEntryUi, destinationUri: Uri)

    /** 将远端文件下载至应用受控目录并在校验通过后唤起系统分享面板。 */
    fun downloadAndShare(remoteFile: RemoteFsEntryUi)

    /** 取消正在排队或传输中的指定任务。 */
    fun cancelTransfer(transferId: String)

    /** 重新发起失败或已取消的传输任务。 */
    fun retryTransfer(transferId: String)

    /** 一键清空已完成、已取消的终态任务记录。 */
    fun clearCompletedTransfers()

    /** 清除顶部状态提示。 */
    fun dismissMessage()

    /** 关闭文件传输客户端连接句柄（若为独立免视频连接则优雅回收）。 */
    fun close()
}

/**
 * 移动端本地 TCP 端口映射控制器契约（由 `PortForwardScreen` 消费，支持全屏独立页与会话内 `380.dp` 抽屉）。
 */
interface PortForwardController {
    val state: StateFlow<PortForwardUiState>

    /** 检测手机本地端口是否可用，并在 `<1024` 特权端口或端口冲突时返回空闲推荐端口。 */
    fun checkLocalPort(preferredPort: Int): LocalPortCheckUi

    /** 根据远端目标端口推导手机本地可用监听端口（如 `22 -> 10022`）。 */
    fun suggestLocalPort(remotePort: Int): Int

    /** 新增并立即开启一条手机 `127.0.0.1:<localPort>` → 远端 `<remoteHost>:<remotePort>` 转发隧道。 */
    fun addTunnel(
        name: String = "",
        localPort: Int,
        remoteHost: String = PortForwardPresetUi.DEFAULT_LOOPBACK_HOST,
        remotePort: Int,
    )

    /** 启用或暂停指定端口映射规则。 */
    fun setTunnelEnabled(ruleId: String, enabled: Boolean)

    /** 立即断开并移除指定端口映射隧道（释放本地监听 Socket）。 */
    fun removeTunnel(ruleId: String)

    /** 刷新当前活跃端口映射隧道快照。 */
    fun refreshTunnels()

    /** 一键复制隧道本地访问地址（Web 端口复制完整 `http://127.0.0.1:<port>`，其余复制 `127.0.0.1:<port>`）。 */
    fun copyLocalAddress(tunnel: PortForwardTunnelUi)

    /** 将指定文本写入手机剪贴板并给出轻量状态提示。 */
    fun copyText(label: String, text: String)

    /** 对 HTTP/Web 端口调起手机系统浏览器打开 `http://127.0.0.1:<localPort>` 预览远端网页。 */
    fun openInBrowser(tunnel: PortForwardTunnelUi)

    /** 清除顶部提示或错误消息。 */
    fun dismissMessage()

    /** 关闭端口映射客户端并释放全部本地监听端口资源。 */
    fun close()
}

/**
 * 发起远程桌面或轻量工具连接的统一请求参数。
 */
data class ConnectSessionParams(
    val targetTicketOrEndpoint: String,
    val pinOrPassword: String = "",
    val deviceId: String? = null,
    val displayNameHint: String? = null,
    val initialMode: SessionInteractionMode? = null,
    val initialLaunchApp: RemoteAppItemUi? = null,
)

/**
 * 三栏主控台与全局应用编排桥接契约。
 */
interface ConsoleBridge {
    val deviceCredentials: DeviceCredentialCache
    val state: StateFlow<ConsoleUiState>

    /** 静默刷新已保存设备、云同步设备与局域网在线状态，不产生占位骨架抖动。 */
    fun refreshDevices()

    /** 展开或收起设备页中的指定设备动作卡片。 */
    fun toggleExpandedDevice(deviceId: String)

    /** 重命名已保存设备。 */
    fun renameDevice(deviceId: String, newName: String)

    /** 切换设备收藏置顶状态。 */
    fun setDeviceFavorite(deviceId: String, favorite: Boolean)

    /** 配置设备的 Wake-on-LAN MAC 地址与广播地址。 */
    fun configureDeviceWol(
        deviceId: String,
        macAddress: String,
        broadcastAddr: String = "255.255.255.255",
        port: Int = 9,
    )

    /** 发送局域网 WoL 魔术包唤醒离线主机。 */
    fun wakeDevice(deviceId: String)

    /** 删除指定已保存设备。 */
    fun deleteDevice(deviceId: String)

    /** 向已在线设备发起远程电源操作（重启/关机/锁屏，非同账号设备可传入验证码或无人值守密码）。 */
    fun triggerRemotePower(device: DeviceCardUi, command: RemotePowerCommand, pinOrPassword: String = "")

    /** 智能拆填 `nnd1:` 分享票据或整段微信/飞书协助口令。 */
    fun parseAssistInput(rawText: String): ParsedAssistInputUi

    /** 用户显式点击或开启允许开关时读取系统剪贴板并尝试识别协助口令。 */
    fun readClipboardAssistCandidate(): ParsedAssistInputUi?

    /** 切换「最近连接」条目的星标状态。 */
    fun toggleRecentPeerFavorite(endpointId: String)

    /** 移除单条「最近连接」历史胶囊。 */
    fun removeRecentPeer(endpointId: String)

    /** 清空全部「最近连接」历史记录。 */
    fun clearRecentPeers()

    /** 绑定「远程协助」页可见性以按需启停 Wi-Fi 组播锁与 mDNS 局域网扫描。 */
    fun setAssistTabVisible(visible: Boolean)

    /** 复制本机或指定文本至系统剪贴板并弹出轻量提示。 */
    fun copyTextToClipboard(label: String, text: String)

    /** 异步探测自建 `nndesk-server` 连通性与延迟。 */
    fun probeServer(serverUrl: String)

    /** 登录自建 `nndesk-server` 并注册本机为 `Controller` 节点以启用同账号免 PIN。 */
    fun loginAccount(serverUrl: String, username: String, password: String)

    /** 注册自建 `nndesk-server` 新账号并自动登录。 */
    fun registerAccount(
        serverUrl: String,
        username: String,
        password: String,
        inviteCode: String? = null,
    )

    /** 手动立即拉取账号名下最新的受控电脑列表。 */
    fun syncAccountDevices()

    /** 退出登录并调用服务端 `DELETE /api/v1/devices/{id}` 吊销本手机免密信任。 */
    fun logoutAccount()

    /** 更新外观主题（浅色/深色/跟随系统）并实时持久化。 */
    fun updateThemeMode(mode: NnDeskThemeMode)

    /** 更新任意偏好配置项并原子持久化保存。 */
    fun updatePreferences(transform: (MobilePreferencesUi) -> MobilePreferencesUi)

    /** 导出脱敏诊断日志并通过系统 `FileProvider` 调起分享面板。 */
    fun exportAndShareDiagnostics()

    /** 在「我的」页免凭据执行本机网络环境体检（NAT/IPv6/TUN/代理检测 + 规则与提示词）。 */
    fun runLocalLinkDiagnosis() {}

    /** 关闭主控台顶部提示条。 */
    fun dismissBanner()

    /** 只有后端能接手连接时才切页；未就绪时由主控台展示初始化进度。 */
    fun prepareControllerOpen(): Boolean = true

    /** 建立或复用远程桌面会话并返回对应的 [RemoteSessionController]。 */
    fun openRemoteSession(params: ConnectSessionParams): RemoteSessionController

    /** 返回当前活跃远程桌面会话控制器（用于从通知栏或主控台重返会话）。 */
    fun activeSessionController(): RemoteSessionController?

    /** 打开针对指定目标的远程终端控制器（会话内复用连接，首页直开自动建轻量连接）。 */
    fun openTerminal(
        endpointOrTicket: String,
        peerName: String,
        pinOrPassword: String = "",
        deviceId: String? = null,
    ): TerminalController

    /** 打开针对指定目标的文件浏览与传输控制器。 */
    fun openFileTransfer(
        endpointOrTicket: String,
        peerName: String,
        pinOrPassword: String = "",
        deviceId: String? = null,
    ): FileTransferController

    /** 打开针对指定目标的本地 TCP 端口映射控制器（会话内复用连接，独立进入自动建免视频轻量连接）。 */
    fun openPortForward(
        endpointOrTicket: String,
        peerName: String,
        pinOrPassword: String = "",
        deviceId: String? = null,
    ): PortForwardController

    /** 异步拉取或刷新指定受控电脑的已安装桌面应用列表（非同账号设备可透传凭据）。 */
    fun refreshRemoteApps(device: DeviceCardUi, pinOrPassword: String = "")

    /** 为指定受控电脑添加自定义快速启动程序路径并本地持久化。 */
    fun addCustomRemoteApp(
        endpointId: String,
        name: String,
        executablePath: String,
        args: List<String> = emptyList(),
    )

    /** 移除指定受控电脑下的单条自定义快速启动项。 */
    fun removeCustomRemoteApp(endpointId: String, executablePath: String)

    /** 强制立即断开所有活跃远控会话（供通知栏「立即断开」与进程划掉兜底调用）。 */
    fun disconnectAllSessions(reason: String)
}
