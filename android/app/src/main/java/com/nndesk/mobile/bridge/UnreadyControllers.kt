// @author kongweiguang
package com.nndesk.mobile.bridge

import android.net.Uri
import android.view.Surface
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.update

/** 失败页只持有本次打开的状态，冷启动期间的输入不得在后端就绪后重放。 */
internal class UnreadyRemoteSessionController(initial: RemoteSessionUiState) : RemoteSessionController {
    private val snapshot = MutableStateFlow(initial)
    override val state = snapshot.asStateFlow()

    /** 允许页面完成退出，即使从未建立连接。 */
    override fun disconnect() = snapshot.update { it.copy(phase = SessionLifecyclePhase.CLOSED) }

    /** 没有解码器，无需持有页面的 Surface。 */
    override fun attachSurface(surface: Surface, width: Int, height: Int) = Unit
    /** 允许页面照常释放 Surface。 */
    override fun detachSurface() = Unit
    /** 丢弃没有接收端的定位事件。 */
    override fun sendMouseMove(displayId: Int, xNorm: Int, yNorm: Int) = Unit
    /** 过期位移不能累积到下次连接。 */
    override fun sendMouseRelative(dx: Int, dy: Int) = Unit
    /** 不缓存按键状态，以免下次连接出现误触。 */
    override fun sendMouseButton(button: RemoteMouseButton, pressed: Boolean, displayId: Int, xNorm: Int?, yNorm: Int?) = Unit
    /** 滚轮事件只对当前连接有效。 */
    override fun sendMouseWheel(deltaX: Int, deltaY: Int, highRes: Boolean) = Unit
    /** 不向未来的会话传递键盘事件。 */
    override fun sendKeyHid(hidUsage: Int, pressed: Boolean, modifiersMask: Int) = Unit
    /** 未连接时组合键应整体丢弃。 */
    override fun sendKeyCombo(hidUsages: List<Int>) = Unit
    /** 未发送的文本不应被保留。 */
    override fun sendText(text: String) = Unit
    /** 未建立控制流，无需释放远端修饰键。 */
    override fun releaseAllModifiers() = Unit
    /** 失败页没有可切换的输入模式。 */
    override fun setInteractionMode(mode: SessionInteractionMode) = Unit
    /** 没有远端显示器可供选择。 */
    override fun switchDisplay(displayId: Int) = Unit
    /** 不为未连接的主机排队创建显示器。 */
    override fun attachVirtualDisplay(width: Int, height: Int, refreshHz: Int) = Unit
    /** 当前会话没有可卸载的显示器。 */
    override fun detachVirtualDisplay(displayId: Int) = Unit
    /** 自适应尺寸只对已连接的设备有效。 */
    override fun setPhoneAspectVirtualDisplay(enabled: Boolean, widthPx: Int, heightPx: Int, refreshHz: Int) = Unit
    /** 不将缩放请求带入后续连接。 */
    override fun setDisplayDpiScale(displayId: Int, scalePercent: Int) = Unit
    /** 没有视频流可供调节。 */
    override fun setStreamQuality(tier: StreamQualityTier, targetFps: Int) = Unit
    /** 不为失败的会话修改路由。 */
    override fun setForceRelay(enabled: Boolean) = Unit
    /** 没有本地播放资源需要静音。 */
    override fun setLocalAudioMuted(muted: Boolean) = Unit
    /** 未连接时不启用麦克风。 */
    override fun setMicPassthrough(enabled: Boolean) = Unit
    /** 不缓存远端音量操作。 */
    override fun setHostMuted(muted: Boolean) = Unit
    /** 未连接时不能更改主机隐私状态。 */
    override fun setPrivacyScreen(enabled: Boolean) = Unit
    /** 没有真实会话需要配置断开策略。 */
    override fun setLockOnDisconnect(enabled: Boolean) = Unit
    /** 失败页无视频视口可供锁定。 */
    override fun setLandscapeLocked(landscape: Boolean) = Unit
    /** 安全组合键不能延迟重放。 */
    override fun sendCtrlAltDel() = Unit
    /** 电源操作只对发起时的连接有效。 */
    override fun sendPowerCommand(command: RemotePowerCommand) = Unit
    /** 没有传输通道时不读取剪贴板。 */
    override fun syncClipboardToRemote(textOverride: String?) = Unit
    /** 没有视频流需要请求关键帧。 */
    override fun requestIdr() = Unit
    /** 保留根因供失败页展示。 */
    override fun dismissBanner() = Unit
    /** 新连接须通过主控台重新打开。 */
    override fun reconnect() = Unit
}

internal class UnreadyTerminalController(initial: TerminalUiState) : TerminalController {
    override val state = MutableStateFlow(initial).asStateFlow()

    /** 没有 PTY 时不创建本地假会话。 */
    override fun createSession(shell: String?, name: String?, rows: Int, cols: Int) = Unit
    /** 错误页没有可切换的会话。 */
    override fun switchSession(sessionId: String) = Unit
    /** 后端就绪后必须重新发起附着。 */
    override fun attachSession(sessionId: String, rows: Int, cols: Int) = Unit
    /** 不把重命名留给下一次连接执行。 */
    override fun renameSession(sessionId: String, newName: String) = Unit
    /** 失败页未持有远端会话。 */
    override fun closeSession(sessionId: String) = Unit
    /** 没有 PTY 需要同步尺寸。 */
    override fun resize(rows: Int, cols: Int) = Unit
    /** 防止用户输入在重新连接后意外执行。 */
    override fun sendStdin(bytes: ByteArray) = Unit
    /** 失败页不必为丢弃的粘贴内容分配字节数组。 */
    override fun sendText(text: String) = Unit
    /** 没有终端输出可滚动。 */
    override fun scrollBy(deltaLines: Int) = Unit
    /** 未附着会话没有回放位置。 */
    override fun scrollToBottom() = Unit
    /** 空缓冲区的选区沿用空串契约。 */
    override fun extractSelectionText(startRow: Int, startCol: Int, endRow: Int, endCol: Int) = ""
    /** 失败页不修改系统剪贴板。 */
    override fun copyToClipboard(text: String) = Unit
    /** 沿用未就绪时的空串，不读取系统剪贴板。 */
    override fun readClipboardText() = ""
    /** 始终保留初始化错误。 */
    override fun dismissMessage() = Unit
    /** 允许重复退出未附着的会话。 */
    override fun close() = Unit
}

internal class UnreadyFileTransferController(initial: FileTransferUiState) : FileTransferController {
    override val state = MutableStateFlow(initial).asStateFlow()

    /** 没有后端时保留目录错误。 */
    override fun navigateToRoots() = Unit
    /** 不能把请求路径标记为已打开。 */
    override fun navigateTo(path: String) = Unit
    /** 未打开目录就没有父路径。 */
    override fun navigateUp() = Unit
    /** 刷新不能清除初始化错误。 */
    override fun refreshDirectory() = Unit
    /** 不缓存远端写操作。 */
    override fun createRemoteDirectory(name: String) = Unit
    /** 不保留未发送文件的授权 URI。 */
    override fun uploadUris(uris: List<Uri>) = Unit
    /** 没有数据源时不打开目标文件。 */
    override fun downloadToUri(remoteFile: RemoteFsEntryUi, destinationUri: Uri) = Unit
    /** 没有文件可交给系统分享。 */
    override fun downloadAndShare(remoteFile: RemoteFsEntryUi) = Unit
    /** 未创建传输任务，取消可安全忽略。 */
    override fun cancelTransfer(transferId: String) = Unit
    /** 不为不存在的任务发起重试。 */
    override fun retryTransfer(transferId: String) = Unit
    /** 失败页没有已完成记录。 */
    override fun clearCompletedTransfers() = Unit
    /** 保留目录错误供页面展示。 */
    override fun dismissMessage() = Unit
    /** 未持有传输句柄，允许重复退出。 */
    override fun close() = Unit
}

internal class UnreadyPortForwardController(endpointId: String, peerName: String, private val message: String) : PortForwardController {
    override val state = MutableStateFlow(PortForwardUiState(peerName = peerName, endpointId = endpointId, errorMessage = message)).asStateFlow()

    /** 无法探测时保守返回不可用，同时保留用户输入与建议。 */
    override fun checkLocalPort(preferredPort: Int) = LocalPortCheckUi(preferredPort, false, suggestLocalPort(preferredPort), message)
    /** 建议值只依赖预设，无需访问后端。 */
    override fun suggestLocalPort(remotePort: Int) = PortForwardPresetUi.defaultSuggestedLocalPort(remotePort)
    /** 未连接时不打开监听端口。 */
    override fun addTunnel(name: String, localPort: Int, remoteHost: String, remotePort: Int) = Unit
    /** 不缓存会改变监听状态的请求。 */
    override fun setTunnelEnabled(ruleId: String, enabled: Boolean) = Unit
    /** 当前控制器没有可删除的规则。 */
    override fun removeTunnel(ruleId: String) = Unit
    /** 刷新不能把初始化错误显示为空列表。 */
    override fun refreshTunnels() = Unit
    /** 未监听的地址不可分享。 */
    override fun copyLocalAddress(tunnel: PortForwardTunnelUi) = Unit
    /** 失败页不修改系统剪贴板。 */
    override fun copyText(label: String, text: String) = Unit
    /** 没有可访问的隧道地址。 */
    override fun openInBrowser(tunnel: PortForwardTunnelUi) = Unit
    /** 保留初始化失败原因。 */
    override fun dismissMessage() = Unit
    /** 未建立隧道，无需释放监听资源。 */
    override fun close() = Unit
}
