// @author kongweiguang
package com.nndesk.mobile.ui.session

import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.widthIn
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.outlined.Add
import androidx.compose.material.icons.outlined.Close
import androidx.compose.material3.Icon
import androidx.compose.material3.Switch
import androidx.compose.material3.SwitchDefaults
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import com.nndesk.mobile.bridge.DeviceOsKind
import com.nndesk.mobile.bridge.RemoteDisplayInfo
import com.nndesk.mobile.bridge.RemoteSessionController
import com.nndesk.mobile.bridge.RemoteSessionUiState
import com.nndesk.mobile.theme.NnDeskTheme
import kotlin.math.roundToInt
import kotlinx.coroutines.delay

/**
 * 监听横竖屏/折叠屏净画布宽高变化（排除软键盘临时遮挡），在具备写权限（[canMutate]）、开启「单窗就地自适应」
 * 且未被远端手动接管时，经 `120ms` 防抖自动通知内核重算远端活动窗口比例；观看或只读模式下严格阻断转屏改窗。
 */
@Composable
internal fun SessionWindowFitAutoSyncEffect(
    enabled: Boolean,
    supportsMobileViewportFit: Boolean,
    canMutate: Boolean,
    userOverridden: Boolean,
    fullWidthPx: Float,
    fullHeightPx: Float,
    controller: RemoteSessionController,
) {
    val density = LocalDensity.current.density.coerceAtLeast(1f)
    val widthPt = (fullWidthPx / density).roundToInt().coerceAtLeast(320)
    val heightPt = (fullHeightPx / density).roundToInt().coerceAtLeast(240)
    val dprX100 = (density * 100f).roundToInt().coerceIn(100, 500)
    val isTablet = minOf(widthPt, heightPt) >= 600
    var lastSyncedDims by remember { mutableStateOf<Pair<Int, Int>?>(null) }

    LaunchedEffect(enabled, supportsMobileViewportFit, canMutate, userOverridden, widthPt, heightPt) {
        if (!enabled || !supportsMobileViewportFit || !canMutate || userOverridden) {
            lastSyncedDims = null
            return@LaunchedEffect
        }
        val current = widthPt to heightPt
        val prev = lastSyncedDims
        lastSyncedDims = current
        // 首次记录当前尺寸，仅在尺寸真正变化（如横竖屏旋转/折叠屏展开）时 120ms 防抖重发
        if (prev != null && prev != current) {
            delay(120L)
            controller.setMobileWindowFit(true, widthPt, heightPt, dprX100, isTablet)
        }
    }
}

/**
 * 监听横竖屏/折叠屏内外屏画布尺寸变化：当「自适应手机屏幕比例」（扩展或独占超级屏）处于激活且非过渡态时，
 * 经 `350ms` 防抖自动按最新屏幕比例重同步虚拟屏分辨率（宿主机优先原地秒切，不卸载虚拟屏）。
 */
@Composable
internal fun SessionAdaptiveDisplayAutoSyncEffect(
    enabled: Boolean,
    exclusive: Boolean,
    pending: Boolean,
    supportsVirtualDisplay: Boolean,
    canMutate: Boolean,
    landscapeLocked: Boolean,
    fullWidthPx: Float,
    fullHeightPx: Float,
    deviceMaxRefreshHz: Float,
    controller: RemoteSessionController,
) {
    val rawW = fullWidthPx.roundToInt()
    val rawH = fullHeightPx.roundToInt()
    val hasValidSize = rawW >= 100 && rawH >= 100
    val (targetW, targetH) = if (hasValidSize) {
        SessionViewportGeometry.computeAdaptiveMobileResolution(
            screenWidthPx = rawW,
            screenHeightPx = rawH,
            isLandscape = landscapeLocked || rawW > rawH,
        )
    } else {
        0 to 0
    }
    val targetHz = deviceMaxRefreshHz.roundToInt().coerceIn(30, 120)
    var lastSyncedTarget by remember { mutableStateOf<Triple<Int, Int, Boolean>?>(null) }

    LaunchedEffect(enabled, exclusive, pending, supportsVirtualDisplay, canMutate, hasValidSize, targetW, targetH, targetHz) {
        if (!enabled || !supportsVirtualDisplay || !canMutate) {
            lastSyncedTarget = null
            return@LaunchedEffect
        }
        if (pending || !hasValidSize) {
            return@LaunchedEffect
        }
        val current = Triple(targetW, targetH, exclusive)
        val prev = lastSyncedTarget
        if (prev == null) {
            lastSyncedTarget = current
            return@LaunchedEffect
        }
        if (prev != current && prev.third == exclusive) {
            delay(350L)
            lastSyncedTarget = current
            controller.setPhoneAspectVirtualDisplay(
                enabled = true,
                widthPx = targetW,
                heightPx = targetH,
                refreshHz = targetHz,
                exclusive = exclusive,
            )
        } else {
            lastSyncedTarget = current
        }
    }
}

/**
 * 控制中心「屏幕管理」分区与抽屉通用高对比开关/胶囊控件（`ControlCenterDisplaySection.kt`）：
 * - 采用 `FlowRow` 流式自动换行承载多显示器型号胶囊与 `+ 虚拟屏` 按钮，彻底消除长型号名横向腰斩裁切（`qa_08` 修复）；
 * - 完整闭环多屏切换、单独销毁/新建虚拟屏、「自适应手机屏幕比例」开关与远端系统 DPI 缩放档位。
 */
@OptIn(ExperimentalLayoutApi::class)
@Composable
internal fun DisplayManagementSection(
    uiState: RemoteSessionUiState,
    containerWidthPx: Float,
    containerHeightPx: Float,
    deviceMaxRefreshHz: Float,
    controller: RemoteSessionController,
) {
    val colors = NnDeskTheme.colors
    val typography = NnDeskTheme.typography
    val shapes = NnDeskTheme.shapes
    val metrics = NnDeskTheme.metrics
    val density = LocalDensity.current.density.coerceAtLeast(1f)
    val activeDisplay = uiState.displays.find { it.id == uiState.activeDisplayId }
        ?: uiState.displays.firstOrNull()
    val canMutate = uiState.canMutateRemote

    Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
        Text(text = "屏幕管理", style = typography.smMedium, color = colors.muted)

        FlowRow(
            modifier = Modifier.fillMaxWidth(),
            horizontalArrangement = Arrangement.spacedBy(6.dp),
            verticalArrangement = Arrangement.spacedBy(6.dp),
        ) {
            uiState.displays.forEach { disp ->
                DisplayTabPill(
                    display = disp,
                    selected = disp.id == uiState.activeDisplayId,
                    onSelect = { controller.switchDisplay(disp.id) },
                    onRemoveVirtual = if (disp.isVirtual && canMutate) {
                        { controller.detachVirtualDisplay(disp.id) }
                    } else {
                        null
                    },
                )
            }

            if (uiState.capabilities.supportsVirtualDisplay && uiState.displays.size < 5) {
                Row(
                    modifier = Modifier
                        .heightIn(min = metrics.minTouchTarget)
                        .clip(shapes.ctrl)
                        .background(colors.surfaceSubtle)
                        .border(metrics.hairline, if (canMutate) colors.borderStrong else colors.border, shapes.ctrl)
                        .clickable(enabled = canMutate, role = Role.Button) {
                            controller.attachVirtualDisplay(1920, 1080, 60)
                        }
                        .padding(horizontal = 12.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(4.dp),
                ) {
                    Icon(
                        imageVector = Icons.Outlined.Add,
                        contentDescription = null,
                        tint = if (canMutate) colors.accent else colors.subtle,
                        modifier = Modifier.size(16.dp),
                    )
                    Text(text = "虚拟屏", style = typography.smMedium, color = if (canMutate) colors.accent else colors.subtle)
                }
            }
        }

        val supportsWindowFit = uiState.capabilities.supportsMobileViewportFit
        val canWindowFit = supportsWindowFit && canMutate
        val invokeWindowFit: (Boolean) -> Unit = { enable ->
            val widthPt = (containerWidthPx / density).roundToInt().coerceAtLeast(320)
            val heightPt = (containerHeightPx / density).roundToInt().coerceAtLeast(240)
            val dprX100 = (density * 100f).roundToInt().coerceIn(100, 500)
            val isTablet = minOf(widthPt, heightPt) >= 600
            controller.setMobileWindowFit(
                enabled = enable,
                canvasWidthPt = widthPt,
                canvasHeightPt = heightPt,
                devicePixelRatioX100 = dprX100,
                isTablet = isTablet,
            )
        }

        ControlSwitchRow(
            title = "单窗就地自适应（免驱动）",
            subtitle = when {
                !supportsWindowFit -> "升级远端电脑至新版后可用"
                !canMutate -> "观看模式下已锁定远端窗口与分辨率调整"
                uiState.mobileWindowFitUserOverridden -> "远端已手动调整窗口，可点下方按钮一键重新接管"
                !uiState.mobileWindowFitDetail.isNullOrBlank() -> uiState.mobileWindowFitDetail
                uiState.mobileWindowFitActive -> "正将远端活动窗口贴合至手机画布比例"
                else -> "跨平台在原物理屏就地缩放活动窗口，无需安装虚拟屏驱动"
            },
            checked = supportsWindowFit && uiState.mobileWindowFitEnabled,
            enabled = canWindowFit,
            onCheckedChange = invokeWindowFit,
        )

        if (canWindowFit && uiState.mobileWindowFitUserOverridden) {
            SelectableChipButton(
                text = "重新接管适配",
                selected = true,
                enabled = canWindowFit,
                modifier = Modifier.fillMaxWidth(),
                onClick = { invokeWindowFit(true) },
            )
        }

        // 远端活动窗口字号缩放快捷条：仅具备操控权且开启「单窗就地自适应」后启用
        val canFontZoom = canWindowFit && uiState.mobileWindowFitEnabled
        Row(
            modifier = Modifier.fillMaxWidth(),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(6.dp),
        ) {
            SelectableChipButton(
                text = "A-",
                selected = false,
                enabled = canFontZoom,
                modifier = Modifier.weight(1f),
                onClick = { controller.adjustRemoteFontZoom(-1) },
            )
            val zoomResetLabel = when {
                uiState.remoteFontZoomSteps > 0 -> "100% (+${uiState.remoteFontZoomSteps})"
                uiState.remoteFontZoomSteps < 0 -> "100% (${uiState.remoteFontZoomSteps})"
                else -> "100%"
            }
            SelectableChipButton(
                text = zoomResetLabel,
                selected = canFontZoom && uiState.remoteFontZoomSteps == 0,
                enabled = canFontZoom,
                modifier = Modifier.weight(1.2f),
                onClick = { controller.adjustRemoteFontZoom(0) },
            )
            SelectableChipButton(
                text = "A+",
                selected = false,
                enabled = canFontZoom,
                modifier = Modifier.weight(1f),
                onClick = { controller.adjustRemoteFontZoom(1) },
            )
        }

        if (supportsWindowFit && (uiState.mobileWindowFitEnabled || uiState.mobileWindowFitActive || uiState.remoteFontZoomSteps != 0)) {
            SelectableChipButton(
                text = "还原全部远端窗口与字号",
                selected = false,
                enabled = canWindowFit,
                modifier = Modifier.fillMaxWidth(),
                onClick = { controller.restoreAllRemoteWindows() },
            )
        }

        val computeAdaptiveParams = {
            val rawW = containerWidthPx.roundToInt().coerceAtLeast(360)
            val rawH = containerHeightPx.roundToInt().coerceAtLeast(360)
            val (targetW, targetH) = SessionViewportGeometry.computeAdaptiveMobileResolution(
                screenWidthPx = rawW,
                screenHeightPx = rawH,
                isLandscape = uiState.landscapeLocked || rawW > rawH,
            )
            val targetHz = deviceMaxRefreshHz.roundToInt().coerceIn(30, 120)
            Triple(targetW, targetH, targetHz)
        }

        ControlSwitchRow(
            title = "自适应手机屏幕比例",
            subtitle = when {
                uiState.phoneAspectVirtualDisplayPending && uiState.phoneAspectVirtualDisplayExclusive ->
                    "正在切换独占虚拟屏并收拢窗口…"
                uiState.phoneAspectVirtualDisplayPending && !uiState.phoneAspectVirtualDisplayEnabled ->
                    "正在卸载独占虚拟屏并恢复物理显示器…"
                uiState.phoneAspectVirtualDisplayPending ->
                    "正在挂载自适应虚拟屏…"
                uiState.phoneAspectVirtualDisplayEnabled && uiState.phoneAspectVirtualDisplayExclusive ->
                    if (uiState.peerOs == DeviceOsKind.MACOS) {
                        "已独占虚拟屏：物理屏已镜像至贴合手机比例的虚拟屏"
                    } else {
                        "已独占虚拟屏：物理屏已关闭，全部窗口已收拢至此屏幕"
                    }
                else ->
                    "自动创建贴合本机全面屏比例的无黑边专属桌面"
            },
            checked = uiState.phoneAspectVirtualDisplayEnabled,
            enabled = uiState.capabilities.supportsVirtualDisplay && canMutate && !uiState.phoneAspectVirtualDisplayPending,
            onCheckedChange = { enable ->
                val (targetW, targetH, targetHz) = computeAdaptiveParams()
                controller.setPhoneAspectVirtualDisplay(
                    enabled = enable,
                    widthPx = targetW,
                    heightPx = targetH,
                    refreshHz = targetHz,
                    exclusive = if (enable) uiState.phoneAspectVirtualDisplayExclusive else false,
                )
            },
        )

        if (uiState.capabilities.supportsVirtualDisplay &&
            (uiState.peerOs == DeviceOsKind.WINDOWS || uiState.peerOs == DeviceOsKind.MACOS)
        ) {
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                SelectableChipButton(
                    text = "扩展副屏",
                    selected = uiState.phoneAspectVirtualDisplayEnabled && !uiState.phoneAspectVirtualDisplayExclusive,
                    enabled = canMutate && !uiState.phoneAspectVirtualDisplayPending,
                    modifier = Modifier.weight(1f),
                    onClick = {
                        val (targetW, targetH, targetHz) = computeAdaptiveParams()
                        controller.setPhoneAspectVirtualDisplay(
                            enabled = true,
                            widthPx = targetW,
                            heightPx = targetH,
                            refreshHz = targetHz,
                            exclusive = false,
                        )
                    },
                )
                SelectableChipButton(
                    text = if (uiState.phoneAspectVirtualDisplayPending && uiState.phoneAspectVirtualDisplayExclusive) {
                        "独占切换中…"
                    } else {
                        "独占超级屏"
                    },
                    selected = uiState.phoneAspectVirtualDisplayEnabled && uiState.phoneAspectVirtualDisplayExclusive,
                    enabled = canMutate && !uiState.phoneAspectVirtualDisplayPending,
                    modifier = Modifier.weight(1f),
                    onClick = {
                        val (targetW, targetH, targetHz) = computeAdaptiveParams()
                        controller.setPhoneAspectVirtualDisplay(
                            enabled = true,
                            widthPx = targetW,
                            heightPx = targetH,
                            refreshHz = targetHz,
                            exclusive = true,
                        )
                    },
                )
            }
            Text(
                text = if (uiState.peerOs == DeviceOsKind.MACOS) {
                    "macOS 独占模式会将物理屏镜像到贴合手机比例的虚拟屏并收拢全部窗口，退出时自动解除镜像恢复原分辨率。"
                } else {
                    "Windows 独占模式会关闭物理显示器并将窗口收拢到虚拟屏，折叠/转屏优先原地改分辨率；退出时自动恢复物理屏。"
                },
                style = typography.micro,
                color = colors.subtle,
            )
        }

        if (uiState.capabilities.supportsDpiScale && activeDisplay != null) {
            Text(text = "远端系统缩放 (DPI)", style = typography.xs, color = colors.subtle)
            val scales = listOf(100, 125, 150, 175, 200)
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.spacedBy(6.dp),
            ) {
                scales.forEach { pct ->
                    val selected = activeDisplay.dpiScalePercent == pct
                    SelectableChipButton(
                        text = "$pct%",
                        selected = selected,
                        enabled = canMutate,
                        modifier = Modifier.weight(1f),
                        onClick = { controller.setDisplayDpiScale(activeDisplay.id, pct) },
                    )
                }
            }
        }
    }
}

@Composable
private fun DisplayTabPill(
    display: RemoteDisplayInfo,
    selected: Boolean,
    onSelect: () -> Unit,
    onRemoveVirtual: (() -> Unit)?,
) {
    val colors = NnDeskTheme.colors
    val typography = NnDeskTheme.typography
    val shapes = NnDeskTheme.shapes
    val metrics = NnDeskTheme.metrics

    Row(
        modifier = Modifier
            .heightIn(min = metrics.minTouchTarget)
            .widthIn(max = 296.dp)
            .clip(shapes.ctrl)
            .background(if (selected) colors.selected else colors.surfaceSubtle)
            .border(
                width = metrics.hairline,
                color = if (selected) colors.accent else colors.border,
                shape = shapes.ctrl,
            )
            .clickable(role = Role.Tab, onClick = onSelect)
            .padding(start = 12.dp, end = if (onRemoveVirtual != null) 4.dp else 12.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(4.dp),
    ) {
        Text(
            text = display.displayTitle(),
            style = typography.smMedium,
            color = if (selected) colors.accent else colors.foreground,
            maxLines = 1,
            overflow = TextOverflow.Ellipsis,
            modifier = Modifier.weight(1f, fill = false),
        )
        if (onRemoveVirtual != null) {
            Box(
                modifier = Modifier
                    .size(36.dp)
                    .clip(shapes.pill)
                    .clickable(role = Role.Button, onClick = onRemoveVirtual),
                contentAlignment = Alignment.Center,
            ) {
                Icon(
                    imageVector = Icons.Outlined.Close,
                    contentDescription = "移除虚拟屏",
                    tint = colors.muted,
                    modifier = Modifier.size(15.dp),
                )
            }
        }
    }
}

@Composable
internal fun SelectableChipButton(
    text: String,
    selected: Boolean,
    modifier: Modifier = Modifier,
    enabled: Boolean = true,
    onClick: () -> Unit,
) {
    val colors = NnDeskTheme.colors
    val typography = NnDeskTheme.typography
    val shapes = NnDeskTheme.shapes
    val metrics = NnDeskTheme.metrics

    Box(
        modifier = modifier
            .heightIn(min = metrics.minTouchTarget)
            .clip(shapes.ctrl)
            .background(if (enabled && selected) colors.selected else colors.surfaceSubtle)
            .border(
                width = metrics.hairline,
                color = if (enabled && selected) colors.accent else colors.border,
                shape = shapes.ctrl,
            )
            .clickable(enabled = enabled, role = Role.Button, onClick = onClick)
            .padding(horizontal = 6.dp),
        contentAlignment = Alignment.Center,
    ) {
        Text(
            text = text,
            style = typography.xs,
            color = when {
                !enabled -> colors.subtle
                selected -> colors.accent
                else -> colors.foreground
            },
            maxLines = 1,
        )
    }
}

@Composable
internal fun ControlSwitchRow(
    title: String,
    subtitle: String? = null,
    checked: Boolean,
    enabled: Boolean = true,
    onCheckedChange: (Boolean) -> Unit,
) {
    val colors = NnDeskTheme.colors
    val typography = NnDeskTheme.typography
    val shapes = NnDeskTheme.shapes
    val metrics = NnDeskTheme.metrics

    Row(
        modifier = Modifier
            .fillMaxWidth()
            .heightIn(min = metrics.minTouchTarget)
            .clip(shapes.ctrl)
            .clickable(enabled = enabled, role = Role.Switch) { onCheckedChange(!checked) }
            .padding(vertical = 4.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.SpaceBetween,
    ) {
        Column(modifier = Modifier.weight(1f).padding(end = 10.dp)) {
            Text(
                text = title,
                style = typography.bodyMedium,
                color = if (enabled) colors.foreground else colors.subtle,
            )
            if (!subtitle.isNullOrBlank()) {
                Text(
                    text = subtitle,
                    style = typography.micro,
                    color = colors.muted,
                )
            }
        }
        Switch(
            checked = checked,
            onCheckedChange = if (enabled) onCheckedChange else null,
            enabled = enabled,
            colors = SwitchDefaults.colors(
                checkedThumbColor = colors.primaryForeground,
                checkedTrackColor = colors.accent,
                uncheckedThumbColor = colors.muted,
                uncheckedTrackColor = colors.hover,
                uncheckedBorderColor = colors.borderStrong,
            ),
        )
    }
}
