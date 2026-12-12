// @author kongweiguang
package com.nndesk.mobile.bridge

import androidx.compose.runtime.Immutable
import com.nndesk.mobile.theme.NnDeskThemeMode

/**
 * 设备来源分类（本地设备簿、自建服账号同步、局域网 mDNS 发现、远程协助历史）。
 */
enum class DiscoverySourceUi {
    SAVED,
    ACCOUNT_SYNC,
    LAN_MDNS,
    QUICK_ASSIST,
}

/**
 * 主控台「设备」与「远程协助」局域网列表使用的设备卡片视图模型。
 *
 * 设计原因：完整保留内核上报的全部直连候选地址（`lanAddresses`）、单设备中继提示（`relayUrl`）与同账号免密标记
 * （`sameAccountTrusted`），同时提供 [lanAddress] 兼容只读属性，确保建连与工具目标透传不丢失多网卡/公网地址。
 */
@Immutable
data class DeviceCardUi(
    val deviceId: String,
    val endpointId: String,
    val name: String,
    val os: DeviceOsKind = DeviceOsKind.WINDOWS,
    val reachability: DeviceReachability = DeviceReachability.OFFLINE,
    val favorite: Boolean = false,
    val discoverySource: DiscoverySourceUi = DiscoverySourceUi.SAVED,
    val lanAddresses: List<String> = emptyList(),
    val relayUrl: String? = null,
    val sameAccountTrusted: Boolean = false,
    val macAddress: String? = null,
    val broadcastAddr: String? = null,
    val wolPort: Int = 9,
    val lastSeenEpochSecs: Long? = null,
    val activeSessionOpen: Boolean = false,
) {
    /**
     * 兼容首选直连地址属性，取 [lanAddresses] 中首个非空白候选地址。
     */
    val lanAddress: String?
        get() = lanAddresses.firstOrNull { it.isNotBlank() }

    /**
     * 判断当前设备是否具备同账号免密直连信任资格（兼容显式标记与账号同步来源）。
     */
    val isSameAccountTrusted: Boolean
        get() = sameAccountTrusted || discoverySource == DiscoverySourceUi.ACCOUNT_SYNC

    /**
     * 生成紧凑节点公钥短标签，避免长字符串挤压移动端布局。
     */
    fun shortEndpointLabel(): String = shortenEndpointId(endpointId)

    /**
     * 判断当前设备是否已配置可用的局域网唤醒 MAC 地址。
     */
    val canWakeOnLan: Boolean
        get() = !macAddress.isNullOrBlank()

    /** 已建立的本机链路优先于滞后的发现心跳。 */
    fun reachable(activeSessionForThisPeer: Boolean): Boolean =
        reachability == DeviceReachability.ONLINE || activeSessionForThisPeer

    /** 设备快照可能晚于断开通知，操作门禁只采用本机当前的会话端点。 */
    fun ownsSession(activeEndpoint: String?): Boolean =
        !activeEndpoint.isNullOrBlank() && activeEndpoint.equals(endpointId, ignoreCase = true)
}

/**
 * 远程协助页「最近连接」快捷胶囊模型。
 */
@Immutable
data class RecentPeerUi(
    val endpointId: String,
    val displayName: String,
    val ticketOrId: String,
    val os: DeviceOsKind = DeviceOsKind.UNKNOWN,
    val favorite: Boolean = false,
    val lastConnectedEpochSecs: Long = 0L,
)

/**
 * 协助口令/剪贴板文本智能拆填结果。
 */
@Immutable
data class ParsedAssistInputUi(
    val targetTicketOrEndpoint: String = "",
    val endpointId: String? = null,
    val pin: String = "",
    val deviceHint: String? = null,
    val osHint: DeviceOsKind = DeviceOsKind.UNKNOWN,
    val validTarget: Boolean = false,
)

/**
 * Iroh 中继访问策略模型。
 */
enum class RelayStrategyUi {
    DEFAULT_N0,
    CUSTOM_RELAY,
    LAN_ONLY,
}

/**
 * 自建 `nndesk-server` 账号登录、连通探测与设备同步状态。
 */
@Immutable
data class AccountStateUi(
    val loggedIn: Boolean = false,
    val serverUrl: String = "",
    val username: String = "",
    val syncedDeviceCount: Int = 0,
    val syncSummary: String = "",
    val lastSyncEpochSecs: Long? = null,
    val probing: Boolean = false,
    val probeLatencyMs: Int? = null,
    val probeRelayReady: Boolean? = null,
    val probeMessage: String? = null,
    val authenticating: Boolean = false,
    val syncing: Boolean = false,
    val errorMessage: String? = null,
) {
    /**
     * 是否处于旧版自建服只读降级模式（服务端拒绝移动端 `controller` 注册，无法下发同账号免密白名单）。
     */
    val isLegacyServerMode: Boolean
        get() = loggedIn && syncSummary.contains("兼容旧服")

    /**
     * 面向「我的」账号卡片展示的去重同步状态文案，直接透出内核真实模式而非硬编码免密就绪。
     */
    val displaySyncStatusLine: String
        get() {
            val trimmed = syncSummary.trim()
            return when {
                trimmed.startsWith("已同步") -> trimmed
                trimmed.isNotEmpty() -> "已同步 $syncedDeviceCount 台电脑 · $trimmed"
                else -> "已同步 $syncedDeviceCount 台电脑 · 同账号免密已就绪"
            }
        }
}

/**
 * 移动端实时持久化偏好设置模型（零假开关，每项均绑定真实行为）。
 */
@Immutable
data class MobilePreferencesUi(
    val revision: Long = 0L,
    val themeMode: NnDeskThemeMode = NnDeskThemeMode.SYSTEM,
    val reduceMotion: Boolean = false,
    val defaultInteractionMode: SessionInteractionMode = SessionInteractionMode.POINTER,
    val defaultLandscape: Boolean = true,
    val defaultAudioEnabled: Boolean = true,
    val autoReadClipboardTicket: Boolean = true,
    val enableLanDiscovery: Boolean = true,
    val relayStrategy: RelayStrategyUi = RelayStrategyUi.DEFAULT_N0,
    val customRelayUrl: String = "",
    val serverUrl: String = "",
)

/**
 * 三栏主控台完整响应式视图状态。
 */
@Immutable
data class ConsoleUiState(
    val localEndpointId: String = "",
    val devices: List<DeviceCardUi> = emptyList(),
    val lanPeers: List<DeviceCardUi> = emptyList(),
    val recentPeers: List<RecentPeerUi> = emptyList(),
    val expandedDeviceId: String? = null,
    val activeSessionPeerName: String? = null,
    val activeSessionEndpointId: String? = null,
    val refreshingDevices: Boolean = false,
    val lanDiscoveryActive: Boolean = false,
    val account: AccountStateUi = AccountStateUi(),
    val preferences: MobilePreferencesUi = MobilePreferencesUi(),
    val deviceApps: Map<String, DeviceAppsSectionUi> = emptyMap(),
    val localLinkDiagnosis: LinkDiagnosisUi? = null,
    val localLinkDiagnosing: Boolean = false,
    val bannerMessage: String? = null,
    val bannerIsError: Boolean = false,
    internal val bannerFromInitialization: Boolean = false,
)

/**
 * 按 Unicode 安全字符边界生成前 6 位 + `…` + 后 4 位紧凑节点标识。
 */
fun shortenEndpointId(raw: String): String {
    val trimmed = raw.trim()
    val codePoints = trimmed.codePoints().toArray()
    if (codePoints.size <= 12) return trimmed
    val head = String(codePoints, 0, 6)
    val tail = String(codePoints, codePoints.size - 4, 4)
    return "$head…$tail"
}

/**
 * 设备直连地址归属范围分类：私网/局域网地址 vs 公网直连地址。
 */
enum class DirectAddressScope {
    PRIVATE_LAN,
    PUBLIC_DIRECT,
}

/**
 * 判断设备直连地址属于私网/局域网（`PRIVATE_LAN`）还是公网直连（`PUBLIC_DIRECT`）。
 *
 * 设计原因：云端同步或直连发现上报的地址既可能是局域网私网 IP，也可能是公网穿透 IP；
 * 通过纯字符串/位段解析而非 `InetAddress.getByName`，避免触发 DNS 阻塞并保证 JVM 单测确定性。
 * 覆盖私网/本地范围：
 * - IPv4 RFC1918（`10.0.0.0/8`、`172.16.0.0/12`、`192.168.0.0/16`）
 * - IPv4 CGNAT（`100.64.0.0/10`）
 * - IPv4 链路本地（`169.254.0.0/16`）、回环（`127.0.0.0/8`）与未指定（`0.0.0.0/8`）
 * - IPv6 ULA（`fc00::/7`，含 `fc00::`–`fdff::`）、链路本地（`fe80::/10`）、回环（`::1`）、未指定（`::`）与 IPv4 映射地址（`::ffff:...`）
 */
fun classifyDirectAddress(rawAddress: String): DirectAddressScope =
    if (isPrivateOrLocalDirectAddress(rawAddress)) {
        DirectAddressScope.PRIVATE_LAN
    } else {
        DirectAddressScope.PUBLIC_DIRECT
    }

/**
 * 判断给定地址（支持 `ip`、`ip:port`、`[ipv6]:port`、`fe80::1%zone`）是否属于私网、CGNAT、链路本地、ULA 或回环地址。
 *
 * 约束：非法或空白字符串返回 `false`，由调用方决定回退显示节点短标识。
 */
fun isPrivateOrLocalDirectAddress(rawAddress: String): Boolean {
    val host = extractHostFromDirectAddress(rawAddress)
    if (host.isEmpty()) return false
    if (host == "localhost" || host.endsWith(".local")) return true

    // IPv4-mapped IPv6（::ffff:192.168.1.1 或 ::ffff:c0a8:0101）按映射的 IPv4 段分类
    if (host.startsWith("::ffff:")) {
        val mapped = host.removePrefix("::ffff:")
        if ('.' in mapped) {
            return isPrivateIpv4Host(mapped)
        }
        val hexParts = mapped.split(':')
        if (hexParts.size == 2) {
            val hi = hexParts[0].toIntOrNull(16)
            val lo = hexParts[1].toIntOrNull(16)
            if (hi != null && lo != null && hi in 0..0xFFFF && lo in 0..0xFFFF) {
                return isPrivateIpv4Octets(
                    (hi shr 8) and 0xFF,
                    hi and 0xFF,
                    (lo shr 8) and 0xFF,
                    lo and 0xFF,
                )
            }
        }
    }

    if (':' in host) {
        return isPrivateIpv6Host(host)
    }
    return isPrivateIpv4Host(host)
}

/**
 * 为设备卡片生成带网络范围前缀的地址展示标签：私网/本地显示 `LAN <addr>`，公网显示 `直连 <addr>`。
 *
 * 取舍：保留原地址文本（含可能附带的端口），仅按主地址分类补齐前缀；空白地址返回空串。
 */
fun formatDeviceAddressLabel(rawAddress: String): String {
    val trimmed = rawAddress.trim()
    if (trimmed.isEmpty()) return ""
    val prefix = when (classifyDirectAddress(trimmed)) {
        DirectAddressScope.PRIVATE_LAN -> "LAN"
        DirectAddressScope.PUBLIC_DIRECT -> "直连"
    }
    return "$prefix $trimmed"
}

/**
 * 判断对目标设备执行「快速启动」应用前是否必须弹出密码/验证码底部抽屉。
 *
 * 设计原因：非同账号且无缓存凭据、无活跃可复用会话的设备，严禁盲发空密码走 `TRUSTED_PEER` 免密握手导致必败；
 * 集中为纯函数后，设备详情 UI 与 JVM 单测共用同一判定口径。
 * 约束：
 * - 同账号受信任设备（`sameAccountTrusted == true` 或 `discoverySource == ACCOUNT_SYNC`）保持直启；
 * - 已有指向该设备的活跃会话（`hasActiveSession == true`）保持直启；
 * - 已有非空白缓存凭据（`!cachedCredential.isNullOrBlank()`）保持直启；
 * - 其余情况返回 `true`，弹出凭据输入抽屉。
 */
fun requiresCredentialForQuickLaunch(
    device: DeviceCardUi,
    cachedCredential: String? = null,
    hasActiveSession: Boolean = device.activeSessionOpen,
): Boolean {
    if (device.isSameAccountTrusted) return false
    if (hasActiveSession) return false
    if (!cachedCredential.isNullOrBlank()) return false
    return true
}

/**
 * 从 `host`、`ipv4:port`、`[ipv6]:port`、`ipv6%zone` 中剥离端口与作用域后缀并转小写。
 */
internal fun extractHostFromDirectAddress(rawAddress: String): String {
    val trimmed = rawAddress.trim()
    if (trimmed.isEmpty()) return ""
    val hostOnly = when {
        trimmed.startsWith("[") -> {
            val closeIdx = trimmed.indexOf(']')
            if (closeIdx > 1) trimmed.substring(1, closeIdx) else trimmed.removePrefix("[")
        }
        trimmed.indexOf(':') != trimmed.lastIndexOf(':') -> trimmed
        ':' in trimmed -> trimmed.substringBefore(':')
        else -> trimmed
    }
    return hostOnly.substringBefore('%').trim().lowercase()
}

private fun isPrivateIpv4Host(host: String): Boolean {
    val parts = host.split('.')
    if (parts.size != 4) return false
    val octets = IntArray(4)
    for (i in 0..3) {
        val value = parts[i].toIntOrNull() ?: return false
        if (value !in 0..255) return false
        octets[i] = value
    }
    return isPrivateIpv4Octets(octets[0], octets[1], octets[2], octets[3])
}

private fun isPrivateIpv4Octets(a: Int, b: Int, c: Int, d: Int): Boolean {
    if (c !in 0..255 || d !in 0..255) return false
    return a == 10 || // RFC1918 10.0.0.0/8
        (a == 172 && b in 16..31) || // RFC1918 172.16.0.0/12
        (a == 192 && b == 168) || // RFC1918 192.168.0.0/16
        (a == 100 && b in 64..127) || // CGNAT 100.64.0.0/10
        (a == 169 && b == 254) || // Link-Local 169.254.0.0/16
        a == 127 || // Loopback 127.0.0.0/8
        a == 0 // Unspecified 0.0.0.0/8
}

private fun isPrivateIpv6Host(host: String): Boolean {
    if (host == "::1" || host == "::") return true
    val segments = host.split(':')
    if (segments.all { it.isEmpty() || it.toIntOrNull(16) == 0 }) return true
    if (
        segments.size == 8 &&
        segments.take(7).all { it.toIntOrNull(16) == 0 } &&
        segments[7].toIntOrNull(16) == 1
    ) {
        return true
    }
    val firstSegment = segments.firstOrNull().orEmpty()
    if (firstSegment.isEmpty()) return false
    val firstHextet = firstSegment.toIntOrNull(16) ?: return false
    if (firstHextet !in 0..0xFFFF) return false
    // ULA fc00::/7 (fc00..fdff) 与链路本地 fe80::/10 (fe80..febf)
    return (firstHextet and 0xFE00) == 0xFC00 || (firstHextet and 0xFFC0) == 0xFE80
}
