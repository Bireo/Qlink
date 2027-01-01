package io.qlink.viewer.remote

import android.app.Activity
import android.content.Context
import android.content.ContextWrapper
import android.provider.OpenableColumns
import androidx.compose.ui.platform.LocalView
import androidx.core.view.WindowCompat
import androidx.activity.compose.BackHandler
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.core.Animatable
import androidx.compose.animation.core.LinearEasing
import androidx.compose.animation.core.RepeatMode
import androidx.compose.animation.core.Spring
import androidx.compose.animation.core.animateFloat
import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.animation.core.infiniteRepeatable
import androidx.compose.animation.core.rememberInfiniteTransition
import androidx.compose.animation.core.spring
import androidx.compose.animation.core.tween
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.gestures.awaitEachGesture
import androidx.compose.foundation.gestures.awaitFirstDown
import androidx.compose.foundation.interaction.MutableInteractionSource
import androidx.compose.foundation.interaction.collectIsPressedAsState
import androidx.compose.ui.geometry.CornerRadius
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.PathEffect
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.hapticfeedback.HapticFeedbackType
import androidx.compose.ui.input.pointer.positionChange
import androidx.compose.ui.layout.Layout
import androidx.compose.ui.layout.onSizeChanged
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalHapticFeedback
import androidx.compose.ui.platform.LocalLayoutDirection
import androidx.compose.ui.draw.shadow
import androidx.compose.ui.unit.IntSize
import androidx.compose.ui.unit.LayoutDirection
import io.qlink.viewer.QlinkIconCheck
import io.qlink.viewer.QlinkIconGamepad
import io.qlink.viewer.QlinkIconMouse
import io.qlink.viewer.QlinkIconPointerArrow
import io.qlink.viewer.QlinkIconRefreshReset
import io.qlink.viewer.QlinkIconTouchHand
import io.qlink.viewer.QlinkRemoteControlsIcon
import io.qlink.viewer.QlinkRemoteDesktopIcon
import io.qlink.viewer.QlinkRemoteKeyboardIcon
import io.qlink.viewer.QlinkRemoteWindowsIcon
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlin.math.abs
import kotlin.math.hypot
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.rounded.ArrowBack
import androidx.compose.material.icons.automirrored.rounded.KeyboardArrowRight
import androidx.compose.material.icons.rounded.*
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.IntOffset
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import io.qlink.viewer.QlinkKeepAliveService
import kotlin.math.roundToInt
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import org.json.JSONObject
import java.io.File

// Measure both blocks against the same safe viewport. When the window is
// too short for both, scrolling keeps each action reachable.
@Composable
private fun WaitingViewport(
    modifier: Modifier,
    upwardPx: Int,
    content: @Composable () -> Unit,
) {
    BoxWithConstraints(
        modifier.windowInsetsPadding(WindowInsets.displayCutout.union(WindowInsets.systemBars)),
    ) {
        val viewport = maxHeight
        Layout(
            modifier = Modifier.fillMaxWidth().verticalScroll(rememberScrollState()).heightIn(min = viewport),
            content = content,
        ) { children, constraints ->
            val loose = constraints.copy(minWidth = 0, minHeight = 0)
            val status = children[0].measure(loose)
            val actions = children[1].measure(loose)
            val gap = 12.dp.roundToPx()
            val height = maxOf(constraints.minHeight, status.height + gap + actions.height)
            val width = constraints.maxWidth
            val statusY = ((height - status.height) / 2 - upwardPx)
                .coerceIn(0, height - actions.height - gap - status.height)
            val actionsY = maxOf(statusY + status.height + gap, height - actions.height - 68.dp.roundToPx())
            layout(width, height) {
                status.placeRelative((width - status.width) / 2, statusY)
                actions.placeRelative((width - actions.width) / 2, actionsY)
            }
        }
    }
}

/**
 * Req 2: Exact Image-2 pure-black connecting overlay with animated white dual-arc spinner,
 * real-time connection status text, and dark-gray capsule "退出远控" button.
 */
@Composable
fun BlackConnectingOverlay(
    statusText: String,
    showReconnect: Boolean = false,
    onReconnect: (() -> Unit)? = null,
    onUnlock: (() -> Unit)? = null,
    unlockLabel: String = "解锁电脑",
    onExit: () -> Unit,
    modifier: Modifier = Modifier,
    awaitingSurfaceFrame: Boolean = false,
) {
    val angle = if (showReconnect) 0f else {
        val inf = rememberInfiniteTransition(label = "connect_spin")
        val value by inf.animateFloat(
            initialValue = 0f,
            targetValue = 360f,
            animationSpec = infiniteRepeatable(
                animation = tween(durationMillis = 1000, easing = LinearEasing),
                repeatMode = RepeatMode.Restart,
            ),
            label = "connect_angle",
        )
        value
    }

    val spinnerSize = 34.dp
    val labelGap = 14.dp
    val dotsHeight = 4.dp
    val upwardPx = with(LocalDensity.current) {
        val above = spinnerSize.roundToPx() + labelGap.roundToPx()
        val below = if (showReconnect) 0 else labelGap.roundToPx() + dotsHeight.roundToPx()
        ((above - below) / 2f).roundToInt()
    }

    WaitingViewport(
        modifier = modifier.fillMaxSize()
            .background(Color.Black.copy(alpha = if (awaitingSurfaceFrame) 0.85f else 1f)),
        upwardPx = upwardPx,
    ) {
        Column(
            horizontalAlignment = Alignment.CenterHorizontally,
        ) {
            Canvas(modifier = Modifier.size(spinnerSize)) {
                val stroke = Stroke(width = 2.8.dp.toPx(), cap = StrokeCap.Round)
                val pad = 2.5.dp.toPx()
                val arcSize = Size(size.width - pad * 2, size.height - pad * 2)
                drawArc(
                    color = Color.White,
                    startAngle = angle,
                    sweepAngle = 135f,
                    useCenter = false,
                    topLeft = Offset(pad, pad),
                    size = arcSize,
                    style = stroke,
                )
                drawArc(
                    color = Color.White,
                    startAngle = angle + 180f,
                    sweepAngle = 135f,
                    useCenter = false,
                    topLeft = Offset(pad, pad),
                    size = arcSize,
                    style = stroke,
                )
            }
            Spacer(Modifier.height(labelGap))
            Text(
                text = statusText.trim().ifBlank { "连接信令服务..." },
                color = Color(0xDCFFFFFF),
                fontSize = 13.sp,
                fontWeight = FontWeight.Medium,
                textAlign = TextAlign.Center,
                modifier = Modifier.padding(horizontal = 28.dp),
            )
            if (!showReconnect) {
                val activeStep = when {
                    statusText.contains("同步") || statusText.contains("画面") || statusText.contains("已连接") -> 4
                    statusText.contains("加密") || statusText.contains("通道") || statusText.contains("握手") -> 3
                    statusText.contains("P2P") || statusText.contains("打洞") || statusText.contains("中转") -> 2
                    statusText.contains("验证") || statusText.contains("密钥") || statusText.contains("设备") -> 1
                    else -> 0
                }
                Spacer(Modifier.height(labelGap))
                Row(
                    horizontalArrangement = Arrangement.spacedBy(6.dp),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    repeat(5) { idx ->
                        val isCurrent = idx == activeStep
                        val isDone = idx < activeStep
                        Box(
                            modifier = Modifier
                                .height(dotsHeight)
                                .width(if (isCurrent) 14.dp else 4.dp)
                                .clip(CircleShape)
                                .background(
                                    when {
                                        isCurrent -> RemoteColors.PrimaryBlue
                                        isDone -> Color(0xB3FFFFFF)
                                        else -> Color(0x33FFFFFF)
                                    }
                                )
                        )
                    }
                }
            }
        }

        Column(
            horizontalAlignment = Alignment.CenterHorizontally,
            verticalArrangement = Arrangement.spacedBy(10.dp),
        ) {
            if (onUnlock != null) {
                Surface(
                    onClick = onUnlock,
                    shape = CircleShape,
                    color = Color(0x29FFFFFF),
                    border = BorderStroke(0.8.dp, Color(0x47FFFFFF)),
                    modifier = Modifier.width(136.dp).height(40.dp),
                ) {
                    Box(contentAlignment = Alignment.Center) {
                        Text(
                            text = unlockLabel,
                            color = Color.White,
                            fontSize = 13.5.sp,
                            fontWeight = FontWeight.SemiBold,
                        )
                    }
                }
            }
            if (showReconnect && onReconnect != null) {
                Surface(
                    onClick = onReconnect,
                    shape = CircleShape,
                    color = RemoteColors.PrimaryBlue,
                    modifier = Modifier.width(136.dp).height(40.dp),
                ) {
                    Box(contentAlignment = Alignment.Center) {
                        Text(
                            text = "重新连接",
                            color = Color.White,
                            fontSize = 14.sp,
                            fontWeight = FontWeight.SemiBold,
                        )
                    }
                }
            }
            Surface(
                onClick = onExit,
                shape = CircleShape,
                color = Color(0xFF363638),
                modifier = Modifier.width(136.dp).height(40.dp),
            ) {
                Box(contentAlignment = Alignment.Center) {
                    Text(
                        text = "退出远控",
                        color = Color.White,
                        fontSize = 14.sp,
                        fontWeight = FontWeight.SemiBold,
                    )
                }
            }
        }
    }
}

/**
 * Clean pure-black Remote Host Update progress overlay matching BlackConnectingOverlay aesthetic.
 */
@Composable
fun BlackHostUpdateOverlay(
    statusText: String,
    progress: Float,
    stageIndex: Int,
    failed: Boolean,
    onDismiss: () -> Unit,
    onExit: () -> Unit,
    modifier: Modifier = Modifier,
) {
    val inf = rememberInfiniteTransition(label = "host_upd_spin")
    val angle by inf.animateFloat(
        initialValue = 0f,
        targetValue = 360f,
        animationSpec = infiniteRepeatable(
            animation = tween(durationMillis = 1000, easing = LinearEasing),
            repeatMode = RepeatMode.Restart,
        ),
        label = "host_upd_angle",
    )
    val smoothProgress by animateFloatAsState(
        targetValue = progress.coerceIn(0.02f, 1f),
        animationSpec = tween(220),
        label = "host_upd_progress",
    )

    Box(
        modifier = modifier
            .fillMaxSize()
            .background(Color.Black),
    ) {
        Column(
            modifier = Modifier.align(Alignment.Center)
                // Use the visible canvas even when the video is full-bleed. Insets
                // consumed by the parent stage are not applied a second time.
                .windowInsetsPadding(WindowInsets.displayCutout.union(WindowInsets.systemBars)),
            horizontalAlignment = Alignment.CenterHorizontally,
        ) {
            Box(
                modifier = Modifier.size(40.dp),
                contentAlignment = Alignment.Center,
            ) {
                if (failed) {
                    Icon(
                        imageVector = Icons.Rounded.WarningAmber,
                        contentDescription = null,
                        tint = Color(0xFFFF7366),
                        modifier = Modifier.size(30.dp),
                    )
                } else {
                    Canvas(modifier = Modifier.fillMaxSize()) {
                        val stroke = Stroke(width = 2.8.dp.toPx(), cap = StrokeCap.Round)
                        val pad = 2.5.dp.toPx()
                        val arcSize = Size(size.width - pad * 2, size.height - pad * 2)
                        drawArc(
                            color = Color.White,
                            startAngle = angle,
                            sweepAngle = 135f,
                            useCenter = false,
                            topLeft = Offset(pad, pad),
                            size = arcSize,
                            style = stroke,
                        )
                        drawArc(
                            color = Color.White,
                            startAngle = angle + 180f,
                            sweepAngle = 135f,
                            useCenter = false,
                            topLeft = Offset(pad, pad),
                            size = arcSize,
                            style = stroke,
                        )
                    }
                    val stageIcon = when (stageIndex) {
                        0 -> Icons.Rounded.Search
                        1 -> Icons.Rounded.Download
                        2 -> Icons.Rounded.VerifiedUser
                        3 -> Icons.Rounded.Settings
                        else -> Icons.Rounded.Sync
                    }
                    Icon(
                        imageVector = stageIcon,
                        contentDescription = null,
                        tint = Color(0xEBFFFFFF),
                        modifier = Modifier.size(16.dp),
                    )
                }
            }

            Spacer(Modifier.height(16.dp))
            Text(
                text = statusText.ifBlank { "正在准备更新被控端..." },
                color = Color(0xE6FFFFFF),
                fontSize = 13.5.sp,
                fontWeight = FontWeight.Medium,
                textAlign = TextAlign.Center,
                modifier = Modifier.padding(horizontal = 30.dp),
            )

            if (!failed) {
                Spacer(Modifier.height(14.dp))
                Box(
                    modifier = Modifier
                        .width(176.dp)
                        .height(4.dp)
                        .clip(CircleShape)
                        .background(Color(0x29FFFFFF)),
                ) {
                    Box(
                        modifier = Modifier
                            .fillMaxHeight()
                            .fillMaxWidth(smoothProgress)
                            .clip(CircleShape)
                            .background(RemoteColors.PrimaryBlue),
                    )
                }

                Spacer(Modifier.height(12.dp))
                Row(
                    horizontalArrangement = Arrangement.spacedBy(6.dp),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    repeat(5) { idx ->
                        val isCurrent = idx == stageIndex
                        val isDone = idx < stageIndex
                        Box(
                            modifier = Modifier
                                .height(4.dp)
                                .width(if (isCurrent) 14.dp else 4.dp)
                                .clip(CircleShape)
                                .background(
                                    when {
                                        isCurrent -> RemoteColors.PrimaryBlue
                                        isDone -> Color(0xB3FFFFFF)
                                        else -> Color(0x33FFFFFF)
                                    }
                                )
                        )
                    }
                }
            }
        }

        Column(
            modifier = Modifier
                .align(Alignment.BottomCenter)
                .navigationBarsPadding()
                .padding(bottom = 68.dp),
            horizontalAlignment = Alignment.CenterHorizontally,
            verticalArrangement = Arrangement.spacedBy(10.dp),
        ) {
            if (failed) {
                Surface(
                    onClick = onDismiss,
                    shape = CircleShape,
                    color = RemoteColors.PrimaryBlue,
                    modifier = Modifier.width(136.dp).height(40.dp),
                ) {
                    Box(contentAlignment = Alignment.Center) {
                        Text(
                            text = "返回桌面",
                            color = Color.White,
                            fontSize = 14.sp,
                            fontWeight = FontWeight.SemiBold,
                        )
                    }
                }
            } else {
                Surface(
                    onClick = onExit,
                    shape = CircleShape,
                    color = Color(0xFF363638),
                    modifier = Modifier.width(136.dp).height(40.dp),
                ) {
                    Box(contentAlignment = Alignment.Center) {
                        Text(
                            text = "退出远控",
                            color = Color.White,
                            fontSize = 14.sp,
                            fontWeight = FontWeight.SemiBold,
                        )
                    }
                }
            }
        }
    }
}

/**
 * Top-left stacked monospace telemetry HUD matching Image 6 (tap to toggle compact/full).
 */
@Composable
internal fun RemoteSignalBars(
    controller: RemoteSessionController,
    showLatency: Boolean = false,
    modifier: Modifier = Modifier,
) {
    val stats = controller.telemetry
    val updated = controller.lastTelemetryAtMs
    var expired by remember(updated) { mutableStateOf(false) }
    LaunchedEffect(updated) {
        val age = System.currentTimeMillis() - updated
        if (age in 0L..3000L) delay(3001L - age)
        expired = true
    }
    val rtt = stats.rttMs
    val fresh = !expired && updated > 0L && System.currentTimeMillis() - updated in 0L..3000L &&
        rtt.isFinite() && rtt > 0f && rtt < 3_600_000f
    val loss = stats.lossPct.takeIf { it.isFinite() } ?: 0f
    val bars = when {
        !fresh -> 0
        rtt >= 160f || loss >= 8f -> 1
        rtt >= 85f || loss >= 3f -> 2
        rtt >= 35f || loss >= 1f -> 3
        else -> 4
    }
    val tint = when (bars) {
        4 -> RemoteColors.OnlineGreen
        3 -> Color(0xFF85D93D)
        2 -> Color(0xFFFF9E0A)
        else -> Color(0xFFFF453A)
    }
    val label = if (fresh) "网络延时 ${rtt.roundToInt()} ms" else "网络延时 —"
    Row(
        modifier = modifier.semantics(mergeDescendants = true) { contentDescription = label },
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(8.dp),
    ) {
        Canvas(Modifier.size(19.dp, 16.dp)) {
            val step = size.width / 5f
            for (i in 0 until 4) {
                val h = size.height * (7f + 3f * i) / 16f
                drawRoundRect(
                    color = if (i < bars) tint else Color.White.copy(alpha = 0.32f),
                    topLeft = Offset(i * step * 1.36f, size.height - h),
                    size = Size(step * 0.84f, h),
                    cornerRadius = CornerRadius(1.dp.toPx()),
                )
            }
        }
        if (showLatency) {
            Text(label, color = Color.White, fontSize = 15.5.sp, fontWeight = FontWeight.Bold)
        }
    }
}

@Composable
fun RemoteNetworkHudOverlay(
    controller: RemoteSessionController,
    isConnected: Boolean = true,
    modifier: Modifier = Modifier,
) {
    val t = controller.telemetry
    val relayWarn = t.isRelayOnly
    var compact by remember { mutableStateOf(false) }
    var stallCheckTick by remember { mutableIntStateOf(0) }
    LaunchedEffect(Unit) {
        while (true) {
            delay(1500L)
            stallCheckTick++
        }
    }
    val streamState = remember(
        isConnected,
        t.displayFps,
        t.rttMs,
        t.lossPct,
        t.fecUnrecFrames,
        controller.lastVideoFrameAtMs,
        controller.lastTelemetryAtMs,
        stallCheckTick,
    ) {
        evaluateHudStreamState(
            isConnected = isConnected,
            displayFps = t.displayFps,
            rttMs = t.rttMs,
            lossPct = t.lossPct,
            fecUnrecFrames = t.fecUnrecFrames,
            lastVideoFrameAtMs = controller.lastVideoFrameAtMs,
            lastTelemetryAtMs = controller.lastTelemetryAtMs,
            nowMs = System.currentTimeMillis(),
        )
    }
    val isRecovering = streamState == HudStreamState.RECOVERING
    val isStaticIdle = streamState == HudStreamState.STATIC_IDLE
    val netFresh = isConnected && controller.lastTelemetryAtMs > 0 &&
        System.currentTimeMillis() - controller.lastTelemetryAtMs in 0L..3000L
    val shownFps = if (netFresh) t.displayFpsText else "--"
    val rttCompact = if (!netFresh || !t.rttMs.isFinite() || t.rttMs <= 0f) "-- ms" else "${t.rttMs.toInt()}ms"

    Surface(
        onClick = { compact = !compact },
        shape = if (compact) CircleShape else RoundedCornerShape(7.dp),
        color = when {
            relayWarn && compact -> Color(0xDC3D1C0A)
            relayWarn -> Color(0xD23D1C0A)
            compact -> Color(0xB0000000)
            else -> Color(0x72000000)
        },
        border = if (relayWarn) BorderStroke(1.dp, Color(0xD9FFB800)) else null,
        modifier = modifier.padding(start = 8.dp, top = 6.dp),
    ) {
        if (compact) {
            Row(
                modifier = Modifier.padding(horizontal = 8.dp, vertical = 4.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(5.dp),
            ) {
                Box(
                    Modifier
                        .size(6.dp)
                        .clip(CircleShape)
                        .background(
                            when {
                                relayWarn -> Color(0xFFFF453A)
                                isRecovering -> RemoteColors.WarningOrange
                                streamState == HudStreamState.UNKNOWN || t.rttMs <= 0f -> Color.Gray
                                t.rttMs < 60f -> RemoteColors.OnlineGreen
                                else -> RemoteColors.WarningOrange
                            }
                        )
                )
                if (relayWarn) {
                    Text(
                        text = "纯中转",
                        color = Color(0xFFFFD60A),
                        fontSize = 9.5.sp,
                        fontWeight = FontWeight.Bold,
                        maxLines = 1,
                        softWrap = false,
                    )
                }
                Text(
                    text = when {
                        isRecovering -> "恢复中 · $rttCompact"
                        isStaticIdle -> "$rttCompact · 静止"
                        else -> "$rttCompact · ${shownFps}fps"
                    },
                    color = when {
                        relayWarn -> Color(0xFFFFE68C)
                        isRecovering -> RemoteColors.WarningOrange
                        else -> Color(0xEEFFFFFF)
                    },
                    fontSize = 10.sp,
                    fontFamily = FontFamily.Monospace,
                    maxLines = 1,
                    softWrap = false,
                )
            }
        } else {
            val bwText = if (t.kbps >= 1000f) String.format("%.1f Mbps", t.kbps / 1000f) else String.format("%.1f Kbps", t.kbps)
            val fpsText = when {
                isRecovering -> "$shownFps fps (恢复中)"
                isStaticIdle -> "${shownFps} fps (静止)"
                else -> "$shownFps fps"
            }
            val lines = buildList {
                add(controller.formattedDuration)
                add(t.routeName)
                add(fpsText)
                add(if (!netFresh || !t.kbps.isFinite()) "-- Kbps" else bwText)
                add(if (!netFresh || !t.rttMs.isFinite() || t.rttMs <= 0f) "-- ms" else "${t.rttMs.toInt()} ms")
                add(if (isRecovering) "-- ms frm." else "${t.estimatedFrameDelayText} frm.")
                if (!isRecovering && t.hasLatencyBreakdown) {
                    add(
                        String.format(
                            "c%.0f·e%.0f·n%.0f·d%.0f·p%.0f ms",
                            t.capP50Ms,
                            t.encP50Ms,
                            t.netFecP50Ms,
                            t.decP50Ms,
                            t.presentP50Ms,
                        )
                    )
                }
                add(if (isRecovering) "-- loss" else String.format("%.1f%% loss", t.lossPct))
                add(t.resolutionLabel)
            }
            Column(
                modifier = Modifier.padding(horizontal = 7.dp, vertical = 5.dp),
                verticalArrangement = Arrangement.spacedBy(1.dp),
            ) {
                if (relayWarn) {
                    Row(
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(4.dp),
                        modifier = Modifier.padding(bottom = 1.dp),
                    ) {
                        Box(
                            Modifier
                                .size(5.5.dp)
                                .clip(CircleShape)
                                .background(Color(0xFFFF453A))
                        )
                        Text(
                            text = "纯服务器中转",
                            color = Color(0xFFFFD60A),
                            fontSize = 10.sp,
                            fontWeight = FontWeight.Bold,
                            fontFamily = FontFamily.Monospace,
                        )
                    }
                }
                lines.forEach { line ->
                    Text(
                        text = line,
                        color = Color(0xD8FFFFFF),
                        fontSize = 10.sp,
                        lineHeight = 13.sp,
                        fontFamily = FontFamily.Monospace,
                    )
                }
            }
        }
    }
}

/**
 * Req 3: Exact Image-3 Mobile Pure-Black 4-Item Bottom Action Bar:
 * 展开所有窗口 / 显示桌面 / 键盘 / 操作.
 */
@Composable
fun PortraitBottomActionBar(
    drawerOpen: Boolean,
    keyboardOpen: Boolean,
    onExit: () -> Unit,
    onExpandWindows: () -> Unit,
    onShowDesktop: () -> Unit,
    onToggleKeyboard: () -> Unit,
    onToggleDrawer: () -> Unit,
    modifier: Modifier = Modifier,
) {
    Row(
        modifier = modifier
            .fillMaxWidth()
            .background(Color.Black)
            .navigationBarsPadding()
            .height(44.dp)
            .padding(horizontal = 6.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        CustomBarNavItem("展开所有窗口", false, onExpandWindows, Modifier.weight(1f)) { tint ->
            QlinkRemoteWindowsIcon(tint = tint, size = 16.5.dp)
        }
        CustomBarNavItem("显示桌面", false, onShowDesktop, Modifier.weight(1f)) { tint ->
            QlinkRemoteDesktopIcon(tint = tint, size = 16.5.dp)
        }
        CustomBarNavItem("键盘", keyboardOpen, onToggleKeyboard, Modifier.weight(1f)) { tint ->
            QlinkRemoteKeyboardIcon(tint = tint, size = 16.5.dp)
        }
        CustomBarNavItem("操作", drawerOpen, onToggleDrawer, Modifier.weight(1f)) { tint ->
            QlinkRemoteControlsIcon(tint = tint, size = 16.5.dp)
        }
    }
}

/**
 * Compact Landscape far-right 44dp vertical rail with cutout & navigation-bar safe insets.
 */
@Composable
fun LandscapeRightActionRail(
    drawerOpen: Boolean,
    keyboardOpen: Boolean,
    onExit: () -> Unit,
    onToggleDrawer: () -> Unit,
    onToggleKeyboard: () -> Unit,
    onShowDesktop: () -> Unit,
    onExpandWindows: () -> Unit,
    modifier: Modifier = Modifier,
) {
    Box(
        modifier = modifier
            .fillMaxHeight()
            .background(Color(0xEB000000))
            .displayCutoutPadding()
            .navigationBarsPadding(),
    ) {
        Column(
            modifier = Modifier
                .fillMaxHeight()
                .width(52.dp)
                .verticalScroll(rememberScrollState())
                .padding(vertical = 6.dp, horizontal = 2.dp),
            horizontalAlignment = Alignment.CenterHorizontally,
            verticalArrangement = Arrangement.SpaceEvenly,
        ) {
            CustomBarNavItem("操作", drawerOpen, onToggleDrawer) { tint -> QlinkRemoteControlsIcon(tint, 15.5.dp) }
            CustomBarNavItem("键盘", keyboardOpen, onToggleKeyboard) { tint -> QlinkRemoteKeyboardIcon(tint, 15.5.dp) }
            CustomBarNavItem("桌面", false, onShowDesktop) { tint -> QlinkRemoteDesktopIcon(tint, 15.5.dp) }
            CustomBarNavItem("窗口", false, onExpandWindows) { tint -> QlinkRemoteWindowsIcon(tint, 15.5.dp) }
        }
    }
}

@Composable
private fun CustomBarNavItem(
    label: String,
    active: Boolean,
    onClick: () -> Unit,
    modifier: Modifier = Modifier,
    iconContent: @Composable (Color) -> Unit,
) {
    val context = LocalContext.current
    val interactionSource = remember { MutableInteractionSource() }
    val pressed by interactionSource.collectIsPressedAsState()
    val scale by animateFloatAsState(
        targetValue = if (pressed) 0.94f else 1f,
        animationSpec = spring(dampingRatio = 0.72f, stiffness = Spring.StiffnessMediumLow),
        label = "bar_item_scale",
    )
    val tint = if (active) RemoteColors.PrimaryBlue else Color(0xDCFFFFFF)
    Column(
        modifier = modifier
            .graphicsLayer {
                scaleX = scale
                scaleY = scale
            }
            .clip(RoundedCornerShape(6.dp))
            .clickable(
                interactionSource = interactionSource,
                indication = null,
            ) {
                RemoteHaptics.tick(context)
                onClick()
            }
            .padding(vertical = 2.dp, horizontal = 2.dp),
        horizontalAlignment = Alignment.CenterHorizontally,
        verticalArrangement = Arrangement.Center,
    ) {
        iconContent(tint)
        Spacer(Modifier.height(2.dp))
        Text(
            text = label,
            color = tint,
            fontSize = 9.5.sp,
            lineHeight = 11.sp,
            textAlign = TextAlign.Center,
            maxLines = 1,
            overflow = TextOverflow.Ellipsis,
        )
    }
}

/**
 * Android Independent Floating Mouse Controls (Left / Right / Middle + Scroll Track):
 * - Coordinates persisted per orientation in `android_mouse_pos_v3_{p|l}_{id}_{x|y}`.
 * - Safe-area + Android toolbar avoidance (44dp bottom bar in portrait, 44dp right rail in landscape).
 * - Explicit `controller.mouseButtonsEditMode`:
 *   - Normal mode: 0ms instant press/release (`externalLeftButtonHeld` prevents canvas second-finger release).
 *   - Edit mode: blue dashed frame + top finish banner + 1:1 `positionChange()` drag with instant save.
 */
@Composable
fun FloatingMouseOrbsBar(
    mappedControls: Set<Int> = emptySet(),
    controller: RemoteSessionController,
    isLandscape: Boolean = false,
    actionBarVisible: Boolean = true,
    videoAspect: Float = 16f / 9f,
    onButton: (button: Int, pressed: Boolean) -> Unit,
    onScroll: (dy: Int) -> Unit = {},
    onInteraction: () -> Unit = {},
    modifier: Modifier = Modifier,
) {
    var boxSize by remember { mutableStateOf(IntSize(1, 1)) }
    val density = LocalDensity.current
    val layoutDirection = LocalLayoutDirection.current
    val context = LocalContext.current
    val opacity = controller.mouseButtonsOpacity.coerceIn(0.15f, 1.0f)
    val posVersion = controller.mouseButtonPosVersion
    val editMode = controller.mouseButtonsEditMode

    val safeInsets = WindowInsets.systemBars.union(WindowInsets.displayCutout)
    val safeLeftPx = safeInsets.getLeft(density, layoutDirection).toFloat()
    val safeRightPx = safeInsets.getRight(density, layoutDirection).toFloat()
    val safeTopPx = safeInsets.getTop(density).toFloat()
    val safeBottomPx = safeInsets.getBottom(density).toFloat()

    Box(
        modifier = modifier
            .fillMaxSize()
            .onSizeChanged { boxSize = it },
    ) {
        val bw = boxSize.width.coerceAtLeast(1).toFloat()
        val bh = boxSize.height.coerceAtLeast(1).toFloat()
        val orbSizePx = with(density) { 44.dp.toPx() }
        val scrollHitW = with(density) { 48.dp.toPx() }
        val scrollH = with(density) { 104.dp.toPx() }
        val edgePad = with(density) { 8.dp.toPx() }
        val bottomBarReservePx = with(density) { 44.dp.toPx() }
        val rightRailReservePx = with(density) { 52.dp.toPx() }
        // Only reserve space for the toolbar when it is visible (or will reappear after leaving editMode).
        val reserveToolbar = actionBarVisible || (editMode && !controller.toolbarCollapsed && !controller.viewOnly)
        val rightToolbarReservePx = if (isLandscape && reserveToolbar) rightRailReservePx else 0f
        val bottomToolbarReservePx = if (!isLandscape && reserveToolbar) bottomBarReservePx else 0f

        val leftReservePx = safeLeftPx + edgePad
        val topReservePx = safeTopPx + edgePad + if (editMode) with(density) { 48.dp.toPx() } else 0f
        val rightReservePx = safeRightPx + edgePad + rightToolbarReservePx
        val bottomReservePx = safeBottomPx + edgePad + bottomToolbarReservePx

        val orbHalf = orbSizePx * 0.5f
        val scrollHalfW = scrollHitW * 0.5f
        val scrollHalfH = scrollH * 0.5f

        // Compute the bottom edge of the centered fitted remote video in portrait so defaults sit cleanly
        // inside the bottom safe black bar below the 16:9 desktop without covering the Windows taskbar/icons.
        val stageW = (bw - safeLeftPx - safeRightPx - rightToolbarReservePx).coerceAtLeast(1f)
        val stageH = (bh - safeTopPx - safeBottomPx - bottomToolbarReservePx).coerceAtLeast(1f)
        val fittedVideoH = minOf(stageH, stageW / videoAspect.coerceIn(0.4f, 4f))
        val videoBottomPx = safeTopPx + (stageH + fittedVideoH) * 0.5f
        val availBottomPx = bh - bottomReservePx

        val defScrollCx = if (isLandscape) {
            bw - rightReservePx - scrollHalfW
        } else {
            bw - rightReservePx - scrollHalfW
        }
        val defScrollCy = if (isLandscape) {
            bh * 0.50f
        } else {
            val minSafeScrollY = videoBottomPx + scrollHalfH + with(density) { 8.dp.toPx() }
            val maxSafeScrollY = (availBottomPx - scrollHalfH - with(density) { 4.dp.toPx() }).coerceAtLeast(topReservePx + scrollHalfH)
            if (minSafeScrollY <= maxSafeScrollY) {
                (availBottomPx - scrollHalfH - with(density) { 14.dp.toPx() }).coerceIn(minSafeScrollY, maxSafeScrollY)
            } else {
                ((videoBottomPx + availBottomPx) * 0.5f).coerceIn(topReservePx + scrollHalfH, maxSafeScrollY)
            }
        }
        val portraitButtonsRightBound = (defScrollCx - scrollHalfW - with(density) { 12.dp.toPx() }).coerceAtLeast(leftReservePx + orbSizePx * 2f)
        val portraitButtonsSpan = (portraitButtonsRightBound - leftReservePx).coerceAtLeast(orbSizePx * 2f)
        val portraitRowCy = if (!isLandscape) {
            val preferredCy = availBottomPx - with(density) { 30.dp.toPx() }
            val minBlackBarCy = videoBottomPx + orbHalf + with(density) { 10.dp.toPx() }
            val maxBlackBarCy = (availBottomPx - orbHalf).coerceAtLeast(topReservePx + orbHalf)
            preferredCy.coerceAtLeast(minOf(minBlackBarCy, maxBlackBarCy)).coerceAtMost(maxBlackBarCy)
        } else {
            bh - bottomReservePx - with(density) { 34.dp.toPx() }
        }
        val defMidCx = if (isLandscape) {
            defScrollCx - with(density) { 56.dp.toPx() }
        } else {
            leftReservePx + portraitButtonsSpan * 0.52f
        }
        val defMidCy = if (isLandscape) defScrollCy else portraitRowCy
        val defLeftCx = if (isLandscape) {
            bw * 0.54f
        } else {
            leftReservePx + portraitButtonsSpan * 0.22f
        }
        val defLeftCy = portraitRowCy
        val defRightCx = if (isLandscape) {
            defLeftCx + with(density) { 82.dp.toPx() }
        } else {
            leftReservePx + portraitButtonsSpan * 0.82f
        }
        val defRightCy = defLeftCy

        fun clampCenter(rawX: Float, rawY: Float, halfW: Float, halfH: Float): Offset {
            val minX = leftReservePx + halfW
            val maxX = (bw - rightReservePx - halfW).coerceAtLeast(minX)
            val minY = topReservePx + halfH
            val maxY = (bh - bottomReservePx - halfH).coerceAtLeast(minY)
            return Offset(rawX.coerceIn(minX, maxX), rawY.coerceIn(minY, maxY))
        }

        fun resolveCenter(controlId: String, defCx: Float, defCy: Float, halfW: Float, halfH: Float): Offset {
            val saved = controller.getMouseButtonNormPos(controlId, isLandscape)
            val rawX = if (saved != null) saved.first * bw else defCx
            val rawY = if (saved != null) saved.second * bh else defCy
            return clampCenter(rawX, rawY, halfW, halfH)
        }

        if (boxSize.width > 1 && boxSize.height > 1) {

            if (editMode || 3 !in mappedControls) FixedMouseCircleOrb(
                controlId = "middle",
                zone = MouseHighlightZone.MIDDLE,
                btn = 3,
                controller = controller,
                isLandscape = isLandscape,
                editMode = editMode,
                posVersion = posVersion,
                containerW = bw,
                containerH = bh,
                minCx = leftReservePx + orbHalf,
                maxCx = (bw - rightReservePx - orbHalf).coerceAtLeast(leftReservePx + orbHalf),
                minCy = topReservePx + orbHalf,
                maxCy = (bh - bottomReservePx - orbHalf).coerceAtLeast(topReservePx + orbHalf),
                initialCenter = resolveCenter("middle", defMidCx, defMidCy, orbHalf, orbHalf),
                opacity = opacity,
                onButton = onButton,
                onInteraction = onInteraction,
            )
            if (editMode || 0 !in mappedControls) VisualScrollSliderTrack(
                controlId = "scroll",
                controller = controller,
                isLandscape = isLandscape,
                editMode = editMode,
                posVersion = posVersion,
                containerW = bw,
                containerH = bh,
                minCx = leftReservePx + scrollHalfW,
                maxCx = (bw - rightReservePx - scrollHalfW).coerceAtLeast(leftReservePx + scrollHalfW),
                minCy = topReservePx + scrollHalfH,
                maxCy = (bh - bottomReservePx - scrollHalfH).coerceAtLeast(topReservePx + scrollHalfH),
                initialCenter = resolveCenter("scroll", defScrollCx, defScrollCy, scrollHalfW, scrollHalfH),
                opacity = opacity,
                onScroll = onScroll,
                onInteraction = onInteraction,
            )
            if (editMode || 1 !in mappedControls) FixedMouseCircleOrb(
                controlId = "left",
                zone = MouseHighlightZone.LEFT,
                btn = 1,
                controller = controller,
                isLandscape = isLandscape,
                editMode = editMode,
                posVersion = posVersion,
                containerW = bw,
                containerH = bh,
                minCx = leftReservePx + orbHalf,
                maxCx = (bw - rightReservePx - orbHalf).coerceAtLeast(leftReservePx + orbHalf),
                minCy = topReservePx + orbHalf,
                maxCy = (bh - bottomReservePx - orbHalf).coerceAtLeast(topReservePx + orbHalf),
                initialCenter = resolveCenter("left", defLeftCx, defLeftCy, orbHalf, orbHalf),
                opacity = opacity,
                onButton = onButton,
                onInteraction = onInteraction,
            )
            if (editMode || 2 !in mappedControls) FixedMouseCircleOrb(
                controlId = "right",
                zone = MouseHighlightZone.RIGHT,
                btn = 2,
                controller = controller,
                isLandscape = isLandscape,
                editMode = editMode,
                posVersion = posVersion,
                containerW = bw,
                containerH = bh,
                minCx = leftReservePx + orbHalf,
                maxCx = (bw - rightReservePx - orbHalf).coerceAtLeast(leftReservePx + orbHalf),
                minCy = topReservePx + orbHalf,
                maxCy = (bh - bottomReservePx - orbHalf).coerceAtLeast(topReservePx + orbHalf),
                initialCenter = resolveCenter("right", defRightCx, defRightCy, orbHalf, orbHalf),
                opacity = opacity,
                onButton = onButton,
                onInteraction = onInteraction,
            )
        }

        if (editMode) {
            Surface(
                shape = CircleShape,
                color = Color(0xEB141822),
                border = BorderStroke(1.dp, RemoteColors.PrimaryBlue.copy(alpha = 0.85f)),
                shadowElevation = 10.dp,
                modifier = Modifier
                    .align(Alignment.TopCenter)
                    .statusBarsPadding()
                    .padding(top = 10.dp, start = 14.dp, end = 14.dp),
            ) {
                Row(
                    modifier = Modifier.padding(start = 14.dp, end = 6.dp, top = 5.dp, bottom = 5.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    Text(
                        text = "拖动调整鼠标按键位置",
                        color = Color.White,
                        fontSize = 12.sp,
                        fontWeight = FontWeight.SemiBold,
                        maxLines = 1,
                    )
                    Surface(
                        onClick = {
                            RemoteHaptics.click(context, controller.keyClickHaptic)
                            controller.resetMouseButtonPositions()
                            controller.inlineToast = "已重置鼠标按键位置"
                        },
                        shape = CircleShape,
                        color = Color(0x33FFFFFF),
                    ) {
                        Row(
                            modifier = Modifier.padding(horizontal = 9.dp, vertical = 4.dp),
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.spacedBy(3.dp),
                        ) {
                            QlinkIconRefreshReset(tint = Color.White, size = 12.dp)
                            Text("重置", color = Color.White, fontSize = 11.5.sp, fontWeight = FontWeight.Medium)
                        }
                    }
                    Surface(
                        onClick = {
                            RemoteHaptics.click(context, controller.keyClickHaptic)
                            controller.mouseButtonsEditMode = false
                            onInteraction()
                        },
                        shape = CircleShape,
                        color = RemoteColors.PrimaryBlue,
                    ) {
                        Row(
                            modifier = Modifier.padding(horizontal = 11.dp, vertical = 4.dp),
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.spacedBy(3.dp),
                        ) {
                            QlinkIconCheck(tint = Color.White, size = 12.dp)
                            Text("完成", color = Color.White, fontSize = 11.5.sp, fontWeight = FontWeight.SemiBold)
                        }
                    }
                }
            }
        }
    }
}

@Composable
private fun FixedMouseCircleOrb(
    controlId: String,
    zone: MouseHighlightZone,
    btn: Int,
    controller: RemoteSessionController,
    isLandscape: Boolean,
    editMode: Boolean,
    posVersion: Int,
    containerW: Float,
    containerH: Float,
    minCx: Float,
    maxCx: Float,
    minCy: Float,
    maxCy: Float,
    initialCenter: Offset,
    opacity: Float,
    onButton: (button: Int, pressed: Boolean) -> Unit,
    onInteraction: () -> Unit,
) {
    val context = LocalContext.current
    val density = LocalDensity.current
    val curOnButton by rememberUpdatedState(onButton)
    val curOnInteraction by rememberUpdatedState(onInteraction)
    val curEditMode by rememberUpdatedState(editMode)
    val curIsLandscape by rememberUpdatedState(isLandscape)
    val curContainerW by rememberUpdatedState(containerW)
    val curContainerH by rememberUpdatedState(containerH)
    val curMinCx by rememberUpdatedState(minCx)
    val curMaxCx by rememberUpdatedState(maxCx)
    val curMinCy by rememberUpdatedState(minCy)
    val curMaxCy by rememberUpdatedState(maxCy)

    val hitSizeDp = 50.dp
    val visualSizeDp = 44.dp
    val hitHalfPx = with(density) { hitSizeDp.toPx() } * 0.5f

    var centerX by remember(controlId, isLandscape) { mutableFloatStateOf(initialCenter.x) }
    var centerY by remember(controlId, isLandscape) { mutableFloatStateOf(initialCenter.y) }
    var pressed by remember { mutableStateOf(false) }
    var dragging by remember { mutableStateOf(false) }

    LaunchedEffect(controlId, isLandscape, posVersion, initialCenter.x, initialCenter.y) {
        if (!dragging) {
            centerX = initialCenter.x
            centerY = initialCenter.y
        }
    }

    val scale by animateFloatAsState(
        targetValue = when {
            dragging -> 1.12f
            pressed -> 0.93f
            else -> 1f
        },
        animationSpec = spring(dampingRatio = 0.75f, stiffness = Spring.StiffnessMedium),
        label = "mouse_orb_scale_$controlId",
    )

    val clampedCx = centerX.coerceIn(minCx, maxCx)
    val clampedCy = centerY.coerceIn(minCy, maxCy)
    val leftPx = clampedCx - hitHalfPx
    val topPx = clampedCy - hitHalfPx

    Box(
        contentAlignment = Alignment.Center,
        modifier = Modifier
            .offset { IntOffset(leftPx.roundToInt(), topPx.roundToInt()) }
            .size(hitSizeDp)
            .pointerInput(controlId, btn) {
                awaitEachGesture {
                    val down = awaitFirstDown(requireUnconsumed = false)
                    down.consume()
                    curOnInteraction()

                    if (curEditMode) {
                        dragging = true
                        RemoteHaptics.tick(context, controller.keyClickHaptic)
                        try {
                            while (true) {
                                val event = awaitPointerEvent()
                                val pt = event.changes.firstOrNull { it.id == down.id }
                                if (pt == null || !pt.pressed) break
                                val delta = pt.positionChange()
                                if (delta != Offset.Zero) {
                                    centerX = (centerX + delta.x).coerceIn(curMinCx, curMaxCx)
                                    centerY = (centerY + delta.y).coerceIn(curMinCy, curMaxCy)
                                }
                                pt.consume()
                            }
                        } finally {
                            dragging = false
                            val nx = (centerX / curContainerW.coerceAtLeast(1f)).coerceIn(0f, 1f)
                            val ny = (centerY / curContainerH.coerceAtLeast(1f)).coerceIn(0f, 1f)
                            controller.setMouseButtonNormPos(controlId, curIsLandscape, nx, ny)
                        }
                    } else {
                        pressed = true
                        RemoteHaptics.click(context, controller.keyClickHaptic)
                        curOnButton(btn, true)
                        try {
                            while (true) {
                                val event = awaitPointerEvent()
                                val pt = event.changes.firstOrNull { it.id == down.id }
                                if (pt == null || !pt.pressed) break
                                pt.consume()
                            }
                        } finally {
                            pressed = false
                            curOnButton(btn, false)
                        }
                    }
                }
            },
    ) {
        if (editMode) {
            Canvas(modifier = Modifier.matchParentSize()) {
                val strokePx = 1.5.dp.toPx()
                val dashPx = 4.dp.toPx()
                val gapPx = 3.dp.toPx()
                drawCircle(
                    color = RemoteColors.PrimaryBlue.copy(alpha = if (dragging) 1f else 0.85f),
                    radius = (size.minDimension - strokePx) * 0.5f,
                    style = Stroke(
                        width = strokePx,
                        pathEffect = PathEffect.dashPathEffect(floatArrayOf(dashPx, gapPx), 0f),
                    ),
                )
            }
        }
        Surface(
            shape = CircleShape,
            color = when {
                dragging -> Color(0xF0253A60)
                pressed -> Color(0xDC3A3D45)
                editMode -> Color(0xD8202636)
                else -> Color(0xC4202227)
            },
            border = BorderStroke(
                if (dragging) 2.dp else 0.9.dp,
                when {
                    dragging -> RemoteColors.PrimaryBlue
                    pressed -> RemoteColors.PrimaryBlue.copy(alpha = 0.85f)
                    editMode -> RemoteColors.PrimaryBlue.copy(alpha = 0.65f)
                    else -> Color(0x28FFFFFF)
                },
            ),
            modifier = Modifier
                .size(visualSizeDp)
                .graphicsLayer {
                    alpha = if (editMode || dragging) 1f else opacity
                    scaleX = scale
                    scaleY = scale
                }
                .then(
                    if (dragging) {
                        Modifier.shadow(
                            elevation = 10.dp,
                            shape = CircleShape,
                            ambientColor = RemoteColors.PrimaryBlue,
                            spotColor = RemoteColors.PrimaryBlue,
                        )
                    } else {
                        Modifier
                    }
                ),
        ) {
            Box(contentAlignment = Alignment.Center) {
                SculptedMouseIcon(zone = zone, sizeDp = 21.dp)
            }
        }
    }
}

@Composable
private fun VisualScrollSliderTrack(
    controlId: String,
    controller: RemoteSessionController,
    isLandscape: Boolean,
    editMode: Boolean,
    posVersion: Int,
    containerW: Float,
    containerH: Float,
    minCx: Float,
    maxCx: Float,
    minCy: Float,
    maxCy: Float,
    initialCenter: Offset,
    opacity: Float,
    onScroll: (dy: Int) -> Unit,
    onInteraction: () -> Unit,
) {
    val context = LocalContext.current
    val density = LocalDensity.current
    val haptics = LocalHapticFeedback.current
    val scope = rememberCoroutineScope()
    val curOnScroll by rememberUpdatedState(onScroll)
    val curOnInteraction by rememberUpdatedState(onInteraction)
    val curEditMode by rememberUpdatedState(editMode)
    val curIsLandscape by rememberUpdatedState(isLandscape)
    val curContainerW by rememberUpdatedState(containerW)
    val curContainerH by rememberUpdatedState(containerH)
    val curMinCx by rememberUpdatedState(minCx)
    val curMaxCx by rememberUpdatedState(maxCx)
    val curMinCy by rememberUpdatedState(minCy)
    val curMaxCy by rememberUpdatedState(maxCy)

    val trackW = 28.dp
    val trackH = 104.dp
    val hitW = 48.dp
    val hitH = 114.dp
    val thumbH = 36.dp
    val hitWPx = with(density) { hitW.toPx() }
    val hitHPx = with(density) { hitH.toPx() }
    val maxTravelPx = with(density) { ((trackH - thumbH) * 0.5f - 3.dp).toPx() }
    val edgeMarginPx = with(density) { 3.dp.toPx() }
    val scrollDeadzonePx = with(density) { 2.5.dp.toPx() }
    val hapticStepPx = with(density) { 24.dp.toPx() }

    var centerX by remember(controlId, isLandscape) { mutableFloatStateOf(initialCenter.x) }
    var centerY by remember(controlId, isLandscape) { mutableFloatStateOf(initialCenter.y) }
    var dragging by remember { mutableStateOf(false) }
    var scrolling by remember { mutableStateOf(false) }
    var thumbOffsetY by remember { mutableFloatStateOf(0f) }

    LaunchedEffect(controlId, isLandscape, posVersion, initialCenter.x, initialCenter.y) {
        if (!dragging) {
            centerX = initialCenter.x
            centerY = initialCenter.y
        }
    }

    val animatedThumbY by animateFloatAsState(
        targetValue = thumbOffsetY,
        animationSpec = spring(dampingRatio = 0.78f, stiffness = Spring.StiffnessMedium),
        label = "scroll_thumb_y",
    )
    val scale by animateFloatAsState(
        targetValue = if (dragging) 1.10f else 1f,
        animationSpec = spring(dampingRatio = 0.75f, stiffness = Spring.StiffnessMedium),
        label = "scroll_scale",
    )

    val clampedCx = centerX.coerceIn(minCx, maxCx)
    val clampedCy = centerY.coerceIn(minCy, maxCy)
    val leftPx = clampedCx - hitWPx * 0.5f
    val topPx = clampedCy - hitHPx * 0.5f
    val drawThumbY = if (scrolling) thumbOffsetY else animatedThumbY

    Box(
        contentAlignment = Alignment.Center,
        modifier = Modifier
            .offset { IntOffset(leftPx.roundToInt(), topPx.roundToInt()) }
            .width(hitW)
            .height(hitH)
            .pointerInput(controlId) {
                val stepPx = with(density) { 8.dp.toPx() }
                awaitEachGesture {
                    val down = awaitFirstDown(requireUnconsumed = false)
                    down.consume()
                    curOnInteraction()

                    if (curEditMode) {
                        dragging = true
                        RemoteHaptics.tick(context, controller.keyClickHaptic)
                        try {
                            while (true) {
                                val event = awaitPointerEvent()
                                val pt = event.changes.firstOrNull { it.id == down.id }
                                if (pt == null || !pt.pressed) break
                                val delta = pt.positionChange()
                                if (delta != Offset.Zero) {
                                    centerX = (centerX + delta.x).coerceIn(curMinCx, curMaxCx)
                                    centerY = (centerY + delta.y).coerceIn(curMinCy, curMaxCy)
                                }
                                pt.consume()
                            }
                        } finally {
                            dragging = false
                            val nx = (centerX / curContainerW.coerceAtLeast(1f)).coerceIn(0f, 1f)
                            val ny = (centerY / curContainerH.coerceAtLeast(1f)).coerceIn(0f, 1f)
                            controller.setMouseButtonNormPos(controlId, curIsLandscape, nx, ny)
                        }
                    } else {
                        var scrollUnlocked = false
                        var totalDy = 0f
                        var accumY = 0f
                        var hapticAccumY = 0f
                        var lastHapticMs = 0L
                        var edgeJob: Job? = null
                        var edgeDir = 0

                        fun updateEdge(dir: Int) {
                            if (dir == edgeDir) return
                            edgeJob?.cancel()
                            edgeJob = null
                            edgeDir = dir
                            if (dir != 0) {
                                if (controller.keyClickHaptic) {
                                    haptics.performHapticFeedback(HapticFeedbackType.TextHandleMove)
                                }
                                edgeJob = scope.launch {
                                    delay(140L)
                                    while (true) {
                                        curOnScroll(dir * 90)
                                        delay(65L)
                                    }
                                }
                            }
                        }

                        try {
                            while (true) {
                                val event = awaitPointerEvent()
                                val pt = event.changes.firstOrNull { it.id == down.id }
                                if (pt == null || !pt.pressed) break
                                pt.consume()
                                val delta = pt.positionChange()
                                totalDy += delta.y
                                if (!scrollUnlocked && abs(totalDy) >= scrollDeadzonePx) {
                                    scrollUnlocked = true
                                    scrolling = true
                                    accumY = totalDy
                                    thumbOffsetY = totalDy.coerceIn(-maxTravelPx, maxTravelPx)
                                } else if (scrollUnlocked) {
                                    val nextY = (thumbOffsetY + delta.y).coerceIn(-maxTravelPx, maxTravelPx)
                                    thumbOffsetY = nextY
                                    accumY += delta.y
                                }
                                if (scrollUnlocked) {
                                    hapticAccumY += abs(delta.y)
                                    if (abs(accumY) >= stepPx) {
                                        val ticks = (accumY / stepPx).toInt()
                                        // Downward drag (accumY > 0) -> negative wheel delta -> page scrolls down
                                        curOnScroll(-ticks * 90)
                                        accumY -= ticks * stepPx
                                    }
                                    val nowMs = System.currentTimeMillis()
                                    if (hapticAccumY >= hapticStepPx && nowMs - lastHapticMs >= 120L) {
                                        hapticAccumY = 0f
                                        lastHapticMs = nowMs
                                        if (controller.keyClickHaptic) {
                                            haptics.performHapticFeedback(HapticFeedbackType.TextHandleMove)
                                        }
                                    }
                                    when {
                                        thumbOffsetY >= maxTravelPx - edgeMarginPx -> updateEdge(-1)
                                        thumbOffsetY <= -maxTravelPx + edgeMarginPx -> updateEdge(1)
                                        else -> updateEdge(0)
                                    }
                                }
                            }
                        } finally {
                            updateEdge(0)
                            scrolling = false
                            thumbOffsetY = 0f
                            accumY = 0f
                        }
                    }
                }
            },
    ) {
        if (editMode) {
            Canvas(modifier = Modifier.matchParentSize()) {
                val strokePx = 1.5.dp.toPx()
                val dashPx = 4.dp.toPx()
                val gapPx = 3.dp.toPx()
                drawRoundRect(
                    color = RemoteColors.PrimaryBlue.copy(alpha = if (dragging) 1f else 0.85f),
                    topLeft = Offset(strokePx * 0.5f, strokePx * 0.5f),
                    size = Size(size.width - strokePx, size.height - strokePx),
                    cornerRadius = CornerRadius(10.dp.toPx(), 10.dp.toPx()),
                    style = Stroke(
                        width = strokePx,
                        pathEffect = PathEffect.dashPathEffect(floatArrayOf(dashPx, gapPx), 0f),
                    ),
                )
            }
        }
        Box(
            modifier = Modifier
                .width(trackW)
                .height(trackH)
                .graphicsLayer {
                    alpha = if (editMode || dragging) 1f else opacity
                    scaleX = scale
                    scaleY = scale
                }
                .then(
                    if (dragging) {
                        Modifier.shadow(
                            elevation = 10.dp,
                            shape = RoundedCornerShape(8.dp),
                            ambientColor = RemoteColors.PrimaryBlue,
                            spotColor = RemoteColors.PrimaryBlue,
                        )
                    } else {
                        Modifier
                    }
                )
                .clip(RoundedCornerShape(8.dp))
                .background(if (dragging) Color(0xF0253A60) else if (editMode) Color(0xD8202636) else Color(0xCC202227))
                .border(
                    width = if (dragging) 2.dp else 0.8.dp,
                    color = if (dragging) RemoteColors.PrimaryBlue else if (editMode) RemoteColors.PrimaryBlue.copy(alpha = 0.65f) else Color(0x24FFFFFF),
                    shape = RoundedCornerShape(8.dp),
                ),
            contentAlignment = Alignment.Center,
        ) {
            Surface(
                shape = RoundedCornerShape(6.dp),
                color = Color(0xFFDCDEE4),
                modifier = Modifier
                    .offset { IntOffset(0, drawThumbY.roundToInt()) }
                    .width(22.dp)
                    .height(thumbH),
            ) {
                Column(
                    modifier = Modifier.fillMaxSize(),
                    horizontalAlignment = Alignment.CenterHorizontally,
                    verticalArrangement = Arrangement.SpaceEvenly,
                ) {
                    Icon(Icons.Rounded.ArrowDropUp, contentDescription = null, tint = RemoteColors.PrimaryBlue, modifier = Modifier.size(11.dp))
                    Box(Modifier.size(4.dp).clip(CircleShape).background(RemoteColors.PrimaryBlue))
                    Icon(Icons.Rounded.ArrowDropDown, contentDescription = null, tint = RemoteColors.PrimaryBlue, modifier = Modifier.size(11.dp))
                }
            }
        }
    }
}

/**
 * Pure Circular Floating Toolbar Button:
 * - Zero 60Hz positive-feedback oscillation via `pt.positionChange()` & `rememberUpdatedState`.
 * - 1:1 immediate X/Y follow during drag (zero spring lag); magnetic edge snap spring ONLY on release.
 * - Strictly clamped inside safe systemBars + displayCutout bounds.
 */
@Composable
fun FloatingControlOrb(
    isLandscape: Boolean = false,
    keyboardOverlapPx: Int = 0,
    avoidKeyboardBottom: Boolean = false,
    onExpandToolbar: () -> Unit,
    onInteraction: () -> Unit = {},
    modifier: Modifier = Modifier,
) {
    val context = LocalContext.current
    val scope = rememberCoroutineScope()
    val density = LocalDensity.current
    val layoutDirection = LocalLayoutDirection.current
    val prefs = remember(context) { context.getSharedPreferences("qlink_orb_pos_v2", android.content.Context.MODE_PRIVATE) }
    val keyX = if (isLandscape) "land_x" else "port_x"
    val keyY = if (isLandscape) "land_y" else "port_y"
    val defaultX = if (isLandscape) 0.93f else 0.91f
    val defaultY = if (isLandscape) 0.84f else 0.14f

    fun saved(key: String, fallback: Float): Float {
        val value = runCatching { prefs.getFloat(key, fallback) }.getOrDefault(fallback)
        return if (value.isFinite()) value.coerceIn(0f, 1f) else fallback
    }
    var posXNorm by remember(isLandscape) { mutableFloatStateOf(saved(keyX, defaultX)) }
    var posYNorm by remember(isLandscape) { mutableFloatStateOf(saved(keyY, defaultY)) }
    var keyboardOverrideYNorm by remember(isLandscape) { mutableStateOf<Float?>(null) }
    LaunchedEffect(avoidKeyboardBottom) {
        if (!avoidKeyboardBottom) {
            keyboardOverrideYNorm = null
        }
    }
    val avoidCapY = if (isLandscape) 0.20f else 0.26f
    val targetYNorm = when {
        !avoidKeyboardBottom -> posYNorm
        keyboardOverrideYNorm != null -> keyboardOverrideYNorm!!
        else -> posYNorm.coerceAtMost(avoidCapY)
    }

    val animX = remember(isLandscape) { Animatable(posXNorm) }
    val animY = remember(isLandscape) { Animatable(targetYNorm) }
    var dragXNorm by remember(isLandscape) { mutableFloatStateOf(posXNorm) }
    var dragYNorm by remember(isLandscape) { mutableFloatStateOf(targetYNorm) }
    var containerSize by remember { mutableStateOf(IntSize(1, 1)) }
    var dragging by remember(isLandscape) { mutableStateOf(false) }
    var idleDimmed by remember { mutableStateOf(false) }
    var lastInteractTick by remember { mutableIntStateOf(0) }

    val safeInsets = WindowInsets.systemBars.union(WindowInsets.displayCutout)
    val safeLeftPx = safeInsets.getLeft(density, layoutDirection).toFloat()
    val safeRightPx = safeInsets.getRight(density, layoutDirection).toFloat()
    val safeTopPx = safeInsets.getTop(density).toFloat()
    val safeBottomPx = maxOf(safeInsets.getBottom(density), keyboardOverlapPx).toFloat()
    val hitSizePx = with(density) { 48.dp.toPx() }
    val edgePadPx = with(density) { 12.dp.toPx() }
    val dragSlopPx = with(density) { 8.dp.toPx() }
    val tapSlopPx = with(density) { 10.dp.toPx() }

    val curContainerSize by rememberUpdatedState(containerSize)
    val curSafeLeft by rememberUpdatedState(safeLeftPx)
    val curSafeRight by rememberUpdatedState(safeRightPx)
    val curSafeTop by rememberUpdatedState(safeTopPx)
    val curSafeBottom by rememberUpdatedState(safeBottomPx)
    val curKeyX by rememberUpdatedState(keyX)
    val curKeyY by rememberUpdatedState(keyY)
    val curAvoidKeyboardBottom by rememberUpdatedState(avoidKeyboardBottom)
    val curAnimX by rememberUpdatedState(animX.value)
    val curAnimY by rememberUpdatedState(animY.value)
    val curOnExpand by rememberUpdatedState(onExpandToolbar)
    val curOnInteraction by rememberUpdatedState(onInteraction)

    LaunchedEffect(isLandscape) {
        if (!dragging) {
            animX.snapTo(posXNorm)
            animY.snapTo(targetYNorm)
        }
    }

    LaunchedEffect(targetYNorm, dragging) {
        if (!dragging) {
            animY.animateTo(
                targetValue = targetYNorm,
                animationSpec = spring(dampingRatio = 0.82f, stiffness = Spring.StiffnessMediumLow),
            )
        }
    }

    LaunchedEffect(lastInteractTick, dragging) {
        if (dragging) {
            idleDimmed = false
        } else {
            idleDimmed = false
            delay(3000L)
            idleDimmed = true
        }
    }
    val orbAlpha by animateFloatAsState(
        targetValue = if (dragging) 1f else if (idleDimmed) 0.45f else 0.94f,
        animationSpec = tween(300),
        label = "orb_idle_alpha",
    )

    fun minLeft(w: Float, sL: Float): Float = minOf(sL + edgePadPx, (w - hitSizePx).coerceAtLeast(0f))
    fun maxLeft(w: Float, sL: Float, sR: Float): Float = (w - sR - hitSizePx - edgePadPx).coerceAtLeast(minLeft(w, sL))
    fun minTop(h: Float, sT: Float): Float = minOf(sT + edgePadPx, (h - hitSizePx).coerceAtLeast(0f))
    fun maxTop(h: Float, sT: Float, sB: Float): Float = (h - sB - hitSizePx - edgePadPx).coerceAtLeast(minTop(h, sT))

    Box(
        modifier = modifier
            .fillMaxSize()
            .onSizeChanged { containerSize = it },
    ) {
        val w = containerSize.width.coerceAtLeast(1).toFloat()
        val h = containerSize.height.coerceAtLeast(1).toFloat()
        val drawXNorm = if (dragging) dragXNorm else animX.value
        val drawYNorm = if (dragging) dragYNorm else animY.value
        val leftPx = (drawXNorm * w - hitSizePx * 0.5f).coerceIn(
            minLeft(w, safeLeftPx),
            maxLeft(w, safeLeftPx, safeRightPx),
        )
        val topPx = (drawYNorm * h - hitSizePx * 0.5f).coerceIn(
            minTop(h, safeTopPx),
            maxTop(h, safeTopPx, safeBottomPx),
        )

        Box(
            contentAlignment = Alignment.Center,
            modifier = Modifier
                .offset { IntOffset(leftPx.roundToInt(), topPx.roundToInt()) }
                .size(48.dp)
                .pointerInput(isLandscape, containerSize, avoidKeyboardBottom) {
                    awaitEachGesture {
                        val down = awaitFirstDown(requireUnconsumed = false)
                        val startKeyX = curKeyX
                        val startKeyY = curKeyY
                        lastInteractTick++
                        curOnInteraction()
                        var totalDelta = Offset.Zero
                        var movedDist = 0f
                        var didDrag = false
                        var liftedNormally = false
                        val cw0 = curContainerSize.width.coerceAtLeast(1).toFloat()
                        val ch0 = curContainerSize.height.coerceAtLeast(1).toFloat()
                        // Start dragging from the visually displayed (possibly keyboard-avoided) position, never raw posYNorm!
                        var liveLeft = (curAnimX * cw0 - hitSizePx * 0.5f).coerceIn(
                            minLeft(cw0, curSafeLeft),
                            maxLeft(cw0, curSafeLeft, curSafeRight),
                        )
                        var liveTop = (curAnimY * ch0 - hitSizePx * 0.5f).coerceIn(
                            minTop(ch0, curSafeTop),
                            maxTop(ch0, curSafeTop, curSafeBottom),
                        )
                        try {
                            while (true) {
                                val event = awaitPointerEvent()
                                val pt = event.changes.firstOrNull { it.id == down.id }
                                if (pt == null || !pt.pressed) {
                                    liftedNormally = true
                                    break
                                }
                                val delta = pt.positionChange()
                                totalDelta += delta
                                movedDist = totalDelta.getDistance()
                                if (didDrag || movedDist > dragSlopPx) {
                                    val cw = curContainerSize.width.coerceAtLeast(1).toFloat()
                                    val ch = curContainerSize.height.coerceAtLeast(1).toFloat()
                                    if (!didDrag) {
                                        didDrag = true
                                        RemoteHaptics.medium(context)
                                        liveLeft = (liveLeft + totalDelta.x).coerceIn(
                                            minLeft(cw, curSafeLeft),
                                            maxLeft(cw, curSafeLeft, curSafeRight),
                                        )
                                        liveTop = (liveTop + totalDelta.y).coerceIn(
                                            minTop(ch, curSafeTop),
                                            maxTop(ch, curSafeTop, curSafeBottom),
                                        )
                                        dragXNorm = ((liveLeft + hitSizePx * 0.5f) / cw).coerceIn(0f, 1f)
                                        dragYNorm = ((liveTop + hitSizePx * 0.5f) / ch).coerceIn(0f, 1f)
                                        dragging = true
                                    } else if (delta != Offset.Zero) {
                                        liveLeft = (liveLeft + delta.x).coerceIn(
                                            minLeft(cw, curSafeLeft),
                                            maxLeft(cw, curSafeLeft, curSafeRight),
                                        )
                                        liveTop = (liveTop + delta.y).coerceIn(
                                            minTop(ch, curSafeTop),
                                            maxTop(ch, curSafeTop, curSafeBottom),
                                        )
                                        dragXNorm = ((liveLeft + hitSizePx * 0.5f) / cw).coerceIn(0f, 1f)
                                        dragYNorm = ((liveTop + hitSizePx * 0.5f) / ch).coerceIn(0f, 1f)
                                    }
                                    pt.consume()
                                }
                            }
                        } finally {
                            lastInteractTick++
                            if (didDrag && liftedNormally) {
                                val cw = curContainerSize.width.coerceAtLeast(1).toFloat()
                                val ch = curContainerSize.height.coerceAtLeast(1).toFloat()
                                val minL = minLeft(cw, curSafeLeft)
                                val maxL = maxLeft(cw, curSafeLeft, curSafeRight)
                                val releaseXNorm = dragXNorm
                                val releaseYNorm = ((liveTop + hitSizePx * 0.5f) / ch).coerceIn(0f, 1f)
                                val snapLeft = if (liveLeft + hitSizePx * 0.5f < cw * 0.5f) minL else maxL
                                val snapXNorm = ((snapLeft + hitSizePx * 0.5f) / cw).coerceIn(0f, 1f)
                                posXNorm = snapXNorm
                                if (curAvoidKeyboardBottom) {
                                    // Keep orb where user dropped it during this keyboard session without corrupting persisted posYNorm.
                                    keyboardOverrideYNorm = releaseYNorm
                                    prefs.edit().putFloat(startKeyX, snapXNorm).apply()
                                } else {
                                    posYNorm = releaseYNorm
                                    prefs.edit().putFloat(startKeyX, snapXNorm).putFloat(startKeyY, releaseYNorm).apply()
                                }
                                scope.launch {
                                    animX.snapTo(releaseXNorm)
                                    animY.snapTo(releaseYNorm)
                                    dragging = false
                                    animX.animateTo(
                                        targetValue = snapXNorm,
                                        animationSpec = spring(dampingRatio = 0.78f, stiffness = Spring.StiffnessMediumLow),
                                    )
                                }
                            } else {
                                dragging = false
                            }
                        }
                        if (!didDrag && movedDist <= tapSlopPx) {
                            RemoteHaptics.tick(context)
                            curOnExpand()
                        }
                    }
                },
        ) {
            Surface(
                shape = CircleShape,
                color = (if (dragging) Color(0xEA3A3D47) else Color(0xCC202228)).copy(alpha = orbAlpha),
                border = BorderStroke(
                    if (dragging) 1.5.dp else 0.8.dp,
                    (if (dragging) RemoteColors.PrimaryBlue.copy(alpha = 0.85f) else Color(0x28FFFFFF)).copy(alpha = orbAlpha),
                ),
                modifier = Modifier.size(38.dp),
            ) {
                Box(contentAlignment = Alignment.Center) {
                    QlinkRemoteControlsIcon(
                        tint = Color.White.copy(alpha = orbAlpha),
                        size = 16.dp,
                    )
                }
            }
        }
    }
}

/**
 * 3-Step Interactive Onboarding Guide Overlay:
 * Truly consumes all pointer events so touches NEVER leak through to the remote canvas.
 */
@Composable
fun OnboardingGuideOverlay(
    step: Int,
    onStepChange: (Int) -> Unit,
    onDismiss: () -> Unit,
) {
    Box(
        modifier = Modifier
            .fillMaxSize()
            .background(Color(0xCC0A0B0F))
            .pointerInput(Unit) {
                awaitPointerEventScope {
                    while (true) {
                        val event = awaitPointerEvent()
                        event.changes.forEach { it.consume() }
                    }
                }
            },
    ) {
        when (step) {
            0 -> {
                Column(
                    modifier = Modifier.align(Alignment.Center).padding(horizontal = 24.dp),
                    horizontalAlignment = Alignment.CenterHorizontally,
                    verticalArrangement = Arrangement.spacedBy(20.dp),
                ) {
                    Text("触控与指针手势", color = Color.White, fontSize = 18.sp, fontWeight = FontWeight.Bold)
                    Row(horizontalArrangement = Arrangement.spacedBy(24.dp)) {
                        GuideGestureBadge("单指轻点左键") { QlinkIconTouchHand(tint = Color.White, size = 26.dp) }
                        GuideGestureBadge("双指轻点箭头") { QlinkIconPointerArrow(tint = Color.White, size = 26.dp) }
                        GuideGestureBadge("双指滚动缩放") { QlinkIconMouse(tint = Color.White, size = 26.dp) }
                    }
                    Text(
                        "直触模式：单指长按拖动 · 三指长按右键 · 三指轻点呼出/收起虚拟鼠标",
                        color = RemoteColors.TextSecondary,
                        fontSize = 12.5.sp,
                        textAlign = TextAlign.Center,
                    )
                    Button(
                        onClick = { onStepChange(1) },
                        shape = CircleShape,
                        colors = ButtonDefaults.buttonColors(containerColor = Color(0xFF3A3D47)),
                    ) {
                        Text("下一步 (1/3)", color = Color.White, modifier = Modifier.padding(horizontal = 16.dp, vertical = 4.dp))
                    }
                }
            }

            1 -> {
                Column(
                    modifier = Modifier.align(Alignment.Center).padding(horizontal = 32.dp),
                    horizontalAlignment = Alignment.CenterHorizontally,
                    verticalArrangement = Arrangement.spacedBy(16.dp),
                ) {
                    QlinkIconMouse(tint = RemoteColors.PrimaryBlue, size = 40.dp)
                    Text("悬浮鼠标按键", color = Color.White, fontSize = 18.sp, fontWeight = FontWeight.Bold)
                    Text(
                        "按下左键即刻生效，按住同时另一指滑动画面即可流畅框选与拖拽。\n在「操作」中开启「调整鼠标按键位置」可自由拖动摆放。",
                        color = RemoteColors.TextSecondary,
                        fontSize = 13.sp,
                        textAlign = TextAlign.Center,
                        lineHeight = 19.sp,
                    )
                    Row(horizontalArrangement = Arrangement.spacedBy(12.dp)) {
                        Surface(onClick = { onStepChange(0) }, shape = CircleShape, color = Color(0xFF3A3D47), modifier = Modifier.size(40.dp)) {
                            Box(contentAlignment = Alignment.Center) { Icon(Icons.AutoMirrored.Rounded.ArrowBack, null, tint = Color.White) }
                        }
                        Button(
                            onClick = { onStepChange(2) },
                            shape = CircleShape,
                            colors = ButtonDefaults.buttonColors(containerColor = Color(0xFF3A3D47)),
                        ) {
                            Text("下一步 (2/3)", color = Color.White, modifier = Modifier.padding(horizontal = 16.dp, vertical = 4.dp))
                        }
                    }
                }
            }

            else -> {
                Column(
                    modifier = Modifier.align(Alignment.Center).padding(horizontal = 32.dp),
                    horizontalAlignment = Alignment.CenterHorizontally,
                    verticalArrangement = Arrangement.spacedBy(16.dp),
                ) {
                    QlinkIconGamepad(tint = RemoteColors.PrimaryBlue, size = 40.dp)
                    Text("自定义按键映射", color = Color.White, fontSize = 18.sp, fontWeight = FontWeight.Bold)
                    Text(
                        "在「操作」中开启按键映射，可切换预设方案或自由摆放自定义键位。",
                        color = RemoteColors.TextSecondary,
                        fontSize = 13.sp,
                        textAlign = TextAlign.Center,
                        lineHeight = 19.sp,
                    )
                    Row(horizontalArrangement = Arrangement.spacedBy(12.dp)) {
                        Surface(onClick = { onStepChange(1) }, shape = CircleShape, color = Color(0xFF3A3D47), modifier = Modifier.size(40.dp)) {
                            Box(contentAlignment = Alignment.Center) { Icon(Icons.AutoMirrored.Rounded.ArrowBack, null, tint = Color.White) }
                        }
                        Button(
                            onClick = onDismiss,
                            shape = CircleShape,
                            colors = ButtonDefaults.buttonColors(containerColor = RemoteColors.PrimaryBlue),
                        ) {
                            Text("知道了 (3/3)", color = Color.White, modifier = Modifier.padding(horizontal = 18.dp, vertical = 4.dp))
                        }
                    }
                }
            }
        }
    }
}

@Composable
private fun GuideGestureBadge(label: String, iconContent: @Composable () -> Unit) {
    Column(horizontalAlignment = Alignment.CenterHorizontally, verticalArrangement = Arrangement.spacedBy(10.dp)) {
        Surface(shape = CircleShape, color = Color(0xFF282B34), modifier = Modifier.size(58.dp)) {
            Box(contentAlignment = Alignment.Center) {
                iconContent()
            }
        }
        Text(label, color = Color.White, fontSize = 13.sp, fontWeight = FontWeight.Medium)
    }
}

/**
 * Full-Screen Light File Transfer Sheet matching screenshot 22!
 * Wired directly to real Qlink BLAKE3 QUIC file transfer (`fileList` / `fileUpload` / `fileDownload`).
 */
@Composable
fun LightFileTransferModal(
    deviceName: String,
    hubWsUrl: String,
    targetId: String,
    forceRelay: Boolean,
    controller: RemoteSessionController,
    onDismiss: () -> Unit,
) {
    val context = LocalContext.current
    val scope = rememberCoroutineScope()
    val fileTicket = remember(controller, hubWsUrl, targetId) { controller.toolAccount.capture() }
    val nativeToolsGeneration = remember(controller, fileTicket) { controller.toolAccount.bindNative(fileTicket, controller.nativeClient::toolsGeneration) }
    val accountKey = remember(controller, hubWsUrl, targetId) { controller.transferAccountKey }
    fun allowed() = controller.toolAccount.current(fileTicket) && scope.coroutineContext[kotlinx.coroutines.Job]?.isActive != false
    var showRemoteBrowser by remember { mutableStateOf(false) }
    var remotePath by remember { mutableStateOf("") }
    var entries by remember { mutableStateOf<List<Pair<String, Boolean>>>(emptyList()) }
    var loading by remember { mutableStateOf(false) }
    var statusBanner by remember { mutableStateOf<String?>(null) }

    val inProgress = remember { mutableStateListOf<String>() }
    val received = remember { mutableStateListOf<String>() }
    val sent = remember { mutableStateListOf<String>() }
    var expandedGroup by remember { mutableIntStateOf(0) } // 0=none,1=inProgress,2=received,3=sent

    LaunchedEffect(inProgress.size) {
        val activeLabel = inProgress.firstOrNull().orEmpty()
        QlinkKeepAliveService.setFileTransferActive(
            context = context,
            active = inProgress.isNotEmpty(),
            label = activeLabel,
            source = QlinkKeepAliveService.FILE_SOURCE_MODAL,
        )
    }
    DisposableEffect(Unit) {
        onDispose {
            QlinkKeepAliveService.setFileTransferActive(
                context = context,
                active = false,
                source = QlinkKeepAliveService.FILE_SOURCE_MODAL,
            )
        }
    }

    fun loadRemoteDir(path: String) {
        scope.launch {
            loading = true
            statusBanner = null
            val json = withContext(Dispatchers.IO) {
                if (allowed()) controller.nativeClient.fileList(hubWsUrl, targetId, path, forceRelay, nativeToolsGeneration) else ""
            }
            if (!allowed()) return@launch
            loading = false
            val obj = runCatching { JSONObject(json) }.getOrNull()
            if (obj == null || obj.has("error")) {
                statusBanner = "目录加载失败：${obj?.optString("error") ?: "请确认被控端在线"}"
                return@launch
            }
            remotePath = obj.optString("path", path)
            val arr = obj.optJSONArray("entries")
            val parsed = mutableListOf<Pair<String, Boolean>>()
            if (arr != null) {
                for (i in 0 until arr.length()) {
                    val e = arr.optJSONObject(i) ?: continue
                    parsed.add(e.optString("name") to e.optBoolean("is_dir"))
                }
            }
            entries = parsed.sortedWith(compareByDescending<Pair<String, Boolean>> { it.second }.thenBy { it.first.lowercase() })
        }
    }

    fun navigateUpRemote() {
        val trimmed = remotePath.trimEnd('\\', '/')
        if (trimmed.isEmpty() || trimmed == "DRIVES" || trimmed == "此电脑") {
            loadRemoteDir("DRIVES")
            return
        }
        if (trimmed.length <= 3 && trimmed.contains(':')) {
            loadRemoteDir("DRIVES")
            return
        }
        val sepIdx = maxOf(trimmed.lastIndexOf('\\'), trimmed.lastIndexOf('/'))
        if (sepIdx > 0) {
            val parent = trimmed.substring(0, sepIdx)
            loadRemoteDir(if (parent.length == 2 && parent.endsWith(":")) "$parent\\" else parent)
        } else {
            loadRemoteDir("DRIVES")
        }
    }

    fun joinRemotePath(base: String, name: String): String {
        if (base.isBlank() || base == "DRIVES" || base == "此电脑") return name
        val sep = if (base.endsWith("\\") || base.endsWith("/")) "" else "\\"
        return "$base$sep$name"
    }

    BackHandler {
        if (showRemoteBrowser) showRemoteBrowser = false else onDismiss()
    }

    val uploadPickerFence = remember { io.qlink.viewer.UploadPickerFence() }
    fun uploadSelection() = io.qlink.viewer.UploadSelection(fileTicket, hubWsUrl, targetId, remotePath, false)
    val pickUploadLauncher = rememberLauncherForActivityResult(ActivityResultContracts.GetContent()) { uri ->
        val selection = uploadPickerFence.take(uploadSelection())
        if (selection == null) {
            if (uri != null) statusBanner = "上传位置已变更，请重新选文件"
            return@rememberLauncherForActivityResult
        }
        if (uri == null || !allowed()) return@rememberLauncherForActivityResult
        val destinationDirectory = selection.directory
        scope.launch {
            val resolvedName = withContext(Dispatchers.IO) { runCatching {
                context.contentResolver.query(uri, arrayOf(OpenableColumns.DISPLAY_NAME), null, null, null)?.use { c ->
                    if (c.moveToFirst()) c.getString(0) else null
                }
            }.getOrNull() }
            val safeName = (resolvedName ?: "upload_${System.currentTimeMillis()}.bin")
                .replace('\\', '_')
                .replace('/', '_')
                .let(io.qlink.viewer.IsolatedTransferFiles::leaf)
            inProgress.add("上传中：$safeName")
            val canPutHere = destinationDirectory.isNotBlank() && destinationDirectory != "DRIVES" && destinationDirectory != "此电脑"
            val remoteDest = if (canPutHere) joinRemotePath(destinationDirectory, safeName) else safeName
            val res = withContext(Dispatchers.IO) {
                io.qlink.viewer.IsolatedTransferFiles.upload(
                    context.cacheDir, ::allowed, { context.contentResolver.openInputStream(uri) }, io.qlink.viewer.providerLength(context, uri)
                ) { tmp -> controller.nativeClient.fileUpload(hubWsUrl, targetId, tmp.absolutePath, remoteDest, forceRelay, nativeToolsGeneration) }
            }
            if (!allowed()) return@launch
            inProgress.remove("上传中：$safeName")
            res.onSuccess { bytes ->
                if (bytes == -2L) {
                    statusBanner = "已暂停上传：$safeName（再次上传自动断点续传）"
                } else {
                    sent.add(0, "$safeName (${RemoteSessionController.formatTrafficBytes(bytes)})")
                    statusBanner = "上传成功：$safeName"
                    controller.activeFileTransfer = null
                }
            }.onFailure {
                statusBanner = "上传失败：${it.message}"
            }
        }
    }

    Surface(modifier = Modifier.fillMaxSize(), color = RemoteColors.LightBg) {
        Column(modifier = Modifier.fillMaxSize().statusBarsPadding().navigationBarsPadding()) {
            // Light Top Bar
            Box(
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(horizontal = 16.dp, vertical = 12.dp),
            ) {
                Surface(
                    onClick = {
                        if (showRemoteBrowser) showRemoteBrowser = false else onDismiss()
                    },
                    shape = CircleShape,
                    color = Color.White,
                    shadowElevation = 3.dp,
                    modifier = Modifier.size(40.dp).align(Alignment.CenterStart),
                ) {
                    Box(contentAlignment = Alignment.Center) {
                        Icon(
                            if (showRemoteBrowser) Icons.AutoMirrored.Rounded.ArrowBack else Icons.Rounded.Close,
                            contentDescription = "关闭",
                            tint = RemoteColors.LightTextPrimary,
                        )
                    }
                }
                Text(
                    text = if (showRemoteBrowser) "浏览电脑文件" else deviceName,
                    color = RemoteColors.LightTextPrimary,
                    fontSize = 18.sp,
                    fontWeight = FontWeight.Bold,
                    modifier = Modifier.align(Alignment.Center),
                )
            }

            // Live real-time progress bar (refreshes ~12Hz directly from Rust FFI file_progress events!)
            controller.activeFileTransfer?.takeIf { it.state == "running" }?.let { prog ->
                Surface(
                    shape = RoundedCornerShape(14.dp),
                    color = Color.White,
                    shadowElevation = 2.dp,
                    modifier = Modifier.fillMaxWidth().padding(horizontal = 16.dp, vertical = 4.dp),
                ) {
                    Column(
                        modifier = Modifier.padding(horizontal = 14.dp, vertical = 10.dp),
                        verticalArrangement = Arrangement.spacedBy(6.dp),
                    ) {
                        Row(
                            modifier = Modifier.fillMaxWidth(),
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.spacedBy(8.dp),
                        ) {
                            Text(
                                text = "${if (prog.direction == "upload") "上传中" else "下载中"} · ${prog.name}",
                                color = RemoteColors.LightTextPrimary,
                                fontSize = 13.sp,
                                fontWeight = FontWeight.SemiBold,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis,
                                modifier = Modifier.weight(1f),
                            )
                            Surface(
                                onClick = { if (allowed()) controller.nativeClient.pauseFileTransfer(nativeToolsGeneration) },
                                shape = CircleShape,
                                color = Color(0xFFFF9500),
                            ) {
                                Text(
                                    "暂停",
                                    color = Color.White,
                                    fontSize = 11.5.sp,
                                    fontWeight = FontWeight.SemiBold,
                                    modifier = Modifier.padding(horizontal = 10.dp, vertical = 4.dp),
                                )
                            }
                        }
                        LinearProgressIndicator(
                            progress = { prog.fraction },
                            modifier = Modifier.fillMaxWidth().height(5.dp).clip(CircleShape),
                            color = RemoteColors.PrimaryBlue,
                            trackColor = Color(0x18007AFF),
                        )
                        Row(
                            modifier = Modifier.fillMaxWidth(),
                            horizontalArrangement = Arrangement.SpaceBetween,
                        ) {
                            val pct = (prog.fraction * 100f).toInt().coerceIn(0, 100)
                            Text(
                                text = "$pct% · ${RemoteSessionController.formatTrafficBytes(prog.doneBytes)} / ${if (prog.totalBytes > 0L) RemoteSessionController.formatTrafficBytes(prog.totalBytes) else "..."}",
                                color = RemoteColors.LightTextSecondary,
                                fontSize = 11.5.sp,
                            )
                            if (prog.speedBps > 0L) {
                                Text(
                                    text = "${RemoteSessionController.formatTrafficBytes(prog.speedBps)}/s",
                                    color = RemoteColors.PrimaryBlue,
                                    fontSize = 11.5.sp,
                                    fontWeight = FontWeight.SemiBold,
                                )
                            }
                        }
                    }
                }
            }

            if (!showRemoteBrowser) {
                // 3 Big Colorful Action Circles matching screenshot 22
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .padding(horizontal = 16.dp, vertical = 18.dp),
                    horizontalArrangement = Arrangement.SpaceEvenly,
                ) {
                    FileBigCircleAction(
                        icon = Icons.Rounded.PhotoLibrary,
                        iconTint = Color(0xFFF97316),
                        label = "发送照片 & 视频",
                    ) { if (allowed() && uploadPickerFence.begin(uploadSelection())) {
                        runCatching { pickUploadLauncher.launch("image/*") }.onFailure { uploadPickerFence.cancel(); statusBanner = "无法打开文件选择器" }
                    } }

                    FileBigCircleAction(
                        icon = Icons.Rounded.Folder,
                        iconTint = RemoteColors.PrimaryBlue,
                        label = "发送文件",
                    ) { if (allowed() && uploadPickerFence.begin(uploadSelection())) {
                        runCatching { pickUploadLauncher.launch("*/*") }.onFailure { uploadPickerFence.cancel(); statusBanner = "无法打开文件选择器" }
                    } }

                    FileBigCircleAction(
                        icon = Icons.Rounded.DesktopWindows,
                        iconTint = Color(0xFF7C3AED),
                        label = "浏览电脑文件",
                    ) {
                        showRemoteBrowser = true
                        loadRemoteDir(remotePath.ifEmpty { "DRIVES" })
                    }
                }

                statusBanner?.let { msg ->
                    Text(
                        msg,
                        color = RemoteColors.PrimaryBlue,
                        fontSize = 12.5.sp,
                        modifier = Modifier.padding(horizontal = 18.dp, vertical = 4.dp),
                    )
                }

                // Vertical Accordion List (传输中 / 已接收 / 已发送)
                Surface(
                    modifier = Modifier.fillMaxWidth().weight(1f),
                    color = Color.White,
                ) {
                    Column(modifier = Modifier.fillMaxSize().verticalScroll(rememberScrollState())) {
                        FileAccordionRow("传输中 (${inProgress.size})", inProgress, expandedGroup == 1) {
                            expandedGroup = if (expandedGroup == 1) 0 else 1
                        }
                        HorizontalDivider(color = RemoteColors.LightDivider)
                        FileAccordionRow("已接收 (${received.size})", received, expandedGroup == 2) {
                            expandedGroup = if (expandedGroup == 2) 0 else 2
                        }
                        HorizontalDivider(color = RemoteColors.LightDivider)
                        FileAccordionRow("已发送 (${sent.size})", sent, expandedGroup == 3) {
                            expandedGroup = if (expandedGroup == 3) 0 else 3
                        }
                        HorizontalDivider(color = RemoteColors.LightDivider)
                        Spacer(Modifier.weight(1f))
                        Text(
                            text = "PC 端默认保存在 Downloads\\Qlink，支持断点续传。",
                            color = RemoteColors.LightTextSecondary,
                            fontSize = 11.5.sp,
                            textAlign = TextAlign.Center,
                            modifier = Modifier.fillMaxWidth().padding(24.dp),
                        )
                    }
                }
            } else {
                // Remote PC Directory Browser
                Row(
                    modifier = Modifier.fillMaxWidth().padding(horizontal = 16.dp, vertical = 6.dp),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    Text(
                        text = remotePath.ifEmpty { "此电脑" },
                        color = RemoteColors.LightTextSecondary,
                        fontSize = 12.sp,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                        modifier = Modifier.weight(1f),
                    )
                    TextButton(onClick = { navigateUpRemote() }) { Text("上一级") }
                    TextButton(onClick = { loadRemoteDir("DRIVES") }) { Text("盘符") }
                    TextButton(onClick = { loadRemoteDir("") }) { Text("主目录") }
                }
                if (loading) {
                    Box(Modifier.fillMaxSize(), contentAlignment = Alignment.Center) {
                        CircularProgressIndicator(color = RemoteColors.PrimaryBlue)
                    }
                } else {
                    LazyColumn(modifier = Modifier.fillMaxSize().background(Color.White)) {
                        items(entries) { (name, isDir) ->
                            Row(
                                modifier = Modifier
                                    .fillMaxWidth()
                                    .clickable {
                                        val nextPath = joinRemotePath(remotePath, name)
                                        if (isDir) {
                                            loadRemoteDir(nextPath)
                                        } else {
                                            scope.launch {
                                                inProgress.add("下载中：$name")
                                                val partials = File(context.cacheDir, "qlink_partials").apply { mkdirs() }
                                                val safeName = name.substringAfterLast('/').substringAfterLast('\\').ifBlank { "download.bin" }
                                                if (!allowed()) return@launch
                                                val partFile = io.qlink.viewer.IsolatedTransferFiles.partial(partials, accountKey, hubWsUrl, targetId, nextPath)
                                                val writer = io.qlink.viewer.IsolatedTransferFiles.acquire(partFile)
                                                if (writer == null) {
                                                    inProgress.remove("下载中：$name")
                                                    statusBanner = "正在下载此文件"
                                                    return@launch
                                                }
                                                try {
                                                val fallbackDir = File(context.getExternalFilesDir(null) ?: context.filesDir, "QlinkDownloads").apply { mkdirs() }
                                                val res = withContext(Dispatchers.IO) {
                                                    if (!allowed()) Result.failure(IllegalStateException("传输已取消"))
                                                    else controller.nativeClient.fileDownload(hubWsUrl, targetId, nextPath, partFile.absolutePath, forceRelay, nativeToolsGeneration)
                                                }
                                                if (!allowed()) return@launch
                                                inProgress.remove("下载中：$name")
                                                res.onSuccess { b ->
                                                    if (b == -2L) {
                                                        statusBanner = "已暂停下载：$name（再次点击自动断点续传）"
                                                    } else {
                                                        val saved = withContext(Dispatchers.IO) { runCatching {
                                                            check(allowed()) { "传输已取消" }
                                                            io.qlink.viewer.publishFileToPublicDownloads(context, partFile, safeName, fallbackDir)
                                                        } }
                                                        if (!allowed()) return@launch
                                                        controller.activeFileTransfer = null
                                                        saved.onSuccess { item ->
                                                            received.add(0, "${item.name} (${RemoteSessionController.formatTrafficBytes(b)})")
                                                            statusBanner = "已保存到 ${item.location}"
                                                            showRemoteBrowser = false
                                                        }.onFailure { statusBanner = "保存失败，已保留断点" }
                                                    }
                                                }.onFailure {
                                                    statusBanner = "下载失败（已保留断点）：${it.message}"
                                                }
                                                } finally { writer.close() }
                                            }
                                        }
                                    }
                                    .padding(horizontal = 18.dp, vertical = 14.dp),
                                verticalAlignment = Alignment.CenterVertically,
                            ) {
                                Icon(
                                    if (isDir) Icons.Rounded.Folder else Icons.Rounded.InsertDriveFile,
                                    contentDescription = null,
                                    tint = if (isDir) RemoteColors.PrimaryBlue else RemoteColors.LightTextSecondary,
                                )
                                Spacer(Modifier.width(12.dp))
                                Text(name, color = RemoteColors.LightTextPrimary, fontSize = 14.sp, modifier = Modifier.weight(1f))
                                if (!isDir) {
                                    Icon(Icons.Rounded.Download, contentDescription = "下载", tint = RemoteColors.PrimaryBlue, modifier = Modifier.size(18.dp))
                                }
                            }
                            HorizontalDivider(color = RemoteColors.LightDivider)
                        }
                    }
                }
            }
        }
    }
}

@Composable
private fun FileBigCircleAction(icon: ImageVector, iconTint: Color, label: String, onClick: () -> Unit) {
    Column(
        horizontalAlignment = Alignment.CenterHorizontally,
        modifier = Modifier.width(104.dp).clickable(onClick = onClick),
    ) {
        Surface(shape = CircleShape, color = Color.White, shadowElevation = 4.dp, modifier = Modifier.size(64.dp)) {
            Box(contentAlignment = Alignment.Center) {
                Icon(icon, contentDescription = label, tint = iconTint, modifier = Modifier.size(30.dp))
            }
        }
        Spacer(Modifier.height(8.dp))
        Text(label, color = RemoteColors.LightTextPrimary, fontSize = 11.5.sp, textAlign = TextAlign.Center, lineHeight = 15.sp)
    }
}

@Composable
private fun FileAccordionRow(title: String, items: List<String>, expanded: Boolean, onToggle: () -> Unit) {
    Column {
        Row(
            modifier = Modifier.fillMaxWidth().clickable(onClick = onToggle).padding(horizontal = 20.dp, vertical = 16.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Text(title, color = RemoteColors.LightTextPrimary, fontSize = 14.5.sp, fontWeight = FontWeight.Medium, modifier = Modifier.weight(1f))
            Icon(
                if (expanded) Icons.Rounded.KeyboardArrowUp else Icons.Rounded.KeyboardArrowDown,
                contentDescription = null,
                tint = RemoteColors.LightTextSecondary,
            )
        }
        AnimatedVisibility(visible = expanded && items.isNotEmpty()) {
            Column(modifier = Modifier.fillMaxWidth().background(RemoteColors.LightBg).padding(horizontal = 20.dp, vertical = 8.dp)) {
                items.forEach { Text(it, color = RemoteColors.LightTextSecondary, fontSize = 12.5.sp, modifier = Modifier.padding(vertical = 3.dp)) }
            }
        }
    }
}

/**
 * Real Persistent ConPTY Remote Terminal Modal wired to `qlink_client_pty_*`.
 */
@Composable
fun RemoteTerminalModal(
    hubWsUrl: String,
    targetId: String,
    forceRelay: Boolean,
    controller: RemoteSessionController,
    onDismiss: () -> Unit,
) {
    val scope = rememberCoroutineScope()
    val view = LocalView.current
    var cmdInput by remember { mutableStateOf("") }
    val scroll = rememberScrollState()

    // Ensure status bar clock/Wi-Fi/5G icons are crisp white over dark #0D1117 terminal canvas
    DisposableEffect(view) {
        val window = generateSequence(view.context) { (it as? ContextWrapper)?.baseContext }
            .filterIsInstance<Activity>()
            .firstOrNull()
            ?.window
        val insetsCtrl = window?.let { WindowCompat.getInsetsController(it, view) }
        val prevLight = insetsCtrl?.isAppearanceLightStatusBars ?: true
        insetsCtrl?.isAppearanceLightStatusBars = false
        onDispose {
            insetsCtrl?.isAppearanceLightStatusBars = prevLight
        }
    }

    var connectNonce by remember { mutableStateOf(0) }
    var ownerTicket by remember(controller, targetId) { mutableLongStateOf(0L) }
    // Captured by the UI that displays this terminal, never read from a later async callback.
    val actionTicket = ownerTicket
    DisposableEffect(controller, targetId) {
        onDispose {
            controller.endPtyEvents(ownerTicket)
        }
    }
    BackHandler { onDismiss() }
    LaunchedEffect(targetId, connectNonce) {
        val ticket = controller.beginPtyEvents()
        ownerTicket = ticket
        val rc = withContext(Dispatchers.IO) {
            if (!controller.currentPtyTicket(ticket)) -6
            else controller.nativeClient.ptyOpen(hubWsUrl, targetId, "android-main", 90, 28, forceRelay, ticket)
        }
        if (controller.currentPtyTicket(ticket) && rc != 0 && rc != -6 && controller.ptyError == null) {
            controller.endPtyEvents(ticket)
            controller.ptyError = "连接远程终端失败 (code=$rc)"
        }
    }
    LaunchedEffect(controller.ptyOutput.length) {
        scroll.animateScrollTo(scroll.maxValue)
    }

    Surface(modifier = Modifier.fillMaxSize(), color = Color(0xFF0D1117)) {
        Column(modifier = Modifier.fillMaxSize().statusBarsPadding().navigationBarsPadding()) {
            RemoteDrawerHeader(
                title = when {
                    controller.ptyConnected -> "远程终端 (已连接)"
                    controller.ptyError != null -> "远程终端 (连接失败)"
                    controller.ptyEnded -> "远程终端 (已退出)"
                    else -> "远程终端 (连接中...)"
                },
                onBack = onDismiss,
            )
            controller.ptyError?.let { err ->
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .background(Color(0xFF381417))
                        .padding(horizontal = 12.dp, vertical = 8.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    Text(
                        text = err,
                        color = Color(0xFFFF7A75),
                        fontSize = 11.5.sp,
                        maxLines = 2,
                        modifier = Modifier.weight(1f),
                    )
                    Surface(
                        shape = CircleShape,
                        color = RemoteColors.PrimaryBlue,
                        modifier = Modifier.clickable { connectNonce += 1 },
                    ) {
                        Text(
                            text = "重试连接",
                            color = Color.White,
                            fontSize = 11.5.sp,
                            fontWeight = FontWeight.SemiBold,
                            modifier = Modifier.padding(horizontal = 10.dp, vertical = 5.dp),
                        )
                    }
                }
            }
            Box(
                modifier = Modifier
                    .fillMaxWidth()
                    .weight(1f)
                    .verticalScroll(scroll)
                    .padding(12.dp),
            ) {
                Text(
                    text = controller.ptyOutput.ifEmpty {
                        if (controller.ptyConnected || controller.ptyEnded || controller.ptyError != null) "" else "正在连接远程终端..."
                    },
                    color = Color(0xFFE6EDF3),
                    fontFamily = FontFamily.Monospace,
                    fontSize = 12.sp,
                    lineHeight = 16.sp,
                )
            }
            Row(
                modifier = Modifier.fillMaxWidth().background(Color(0xFF161B22)).padding(horizontal = 10.dp, vertical = 6.dp),
                horizontalArrangement = Arrangement.spacedBy(6.dp),
            ) {
                listOf("Ctrl+C" to "\u0003", "Tab" to "\t", "Esc" to "\u001B", "Clear" to "cls\r\n").forEach { (lbl, seq) ->
                    Surface(
                        onClick = { if (controller.ptyCommandsReady(actionTicket)) controller.nativeClient.ptyWrite(seq, actionTicket) },
                        enabled = controller.ptyCommandsReady(actionTicket),
                        shape = RoundedCornerShape(6.dp),
                        color = Color(0xFF21262D),
                    ) {
                        Text(lbl, color = Color.White, fontSize = 11.5.sp, modifier = Modifier.padding(horizontal = 10.dp, vertical = 6.dp))
                    }
                }
            }
            Row(
                modifier = Modifier.fillMaxWidth().background(Color(0xFF161B22)).padding(10.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                AppleTextField(
                    value = cmdInput,
                    onValueChange = { cmdInput = it },
                    placeholder = "输入 PowerShell / CMD 命令...",
                    darkTheme = true,
                    modifier = Modifier.weight(1f),
                )
                AppleCapsuleButton(
                    text = "执行",
                    enabled = controller.ptyCommandsReady(actionTicket),
                    onClick = {
                        if (controller.ptyCommandsReady(actionTicket)) {
                            val line = "$cmdInput\r\n"
                            cmdInput = ""
                            scope.launch(Dispatchers.IO) { controller.nativeClient.ptyWrite(line, actionTicket) }
                        }
                    },
                    containerColor = RemoteColors.PrimaryBlue,
                    height = 44.dp,
                    horizontalPadding = 16.dp,
                )
            }
        }
    }
}

/**
 * Real QUIC Port Forward / Intranet Tunnel Modal wired to `qlink_client_port_forward_*`.
 */
@Composable
fun PortForwardModal(
    hubWsUrl: String,
    targetId: String,
    forceRelay: Boolean,
    controller: RemoteSessionController,
    onDismiss: () -> Unit,
) {
    val scope = rememberCoroutineScope()
    val tunnelTicket = remember(controller, hubWsUrl, targetId) { controller.toolAccount.capture() }
    val tunnelGeneration = remember(controller, tunnelTicket) { controller.toolAccount.bindNative(tunnelTicket, controller.nativeClient::toolsGeneration) }
    fun ownsTunnel() = controller.toolAccount.current(tunnelTicket)
    var localPortStr by remember { mutableStateOf("18080") }
    var remoteHost by remember { mutableStateOf("127.0.0.1") }
    var remotePortStr by remember { mutableStateOf("8080") }
    var feedback by remember { mutableStateOf<String?>(null) }

    BackHandler { onDismiss() }
    Surface(modifier = Modifier.fillMaxSize(), color = RemoteColors.DrawerBg) {
        Column(modifier = Modifier.fillMaxSize().statusBarsPadding().navigationBarsPadding()) {
            RemoteDrawerHeader("端口映射 / 内网穿透", onDismiss)
            Column(
                modifier = Modifier.fillMaxSize().verticalScroll(rememberScrollState()).padding(14.dp),
                verticalArrangement = Arrangement.spacedBy(12.dp),
            ) {
                RemoteCardGroup {
                    Column(modifier = Modifier.padding(14.dp), verticalArrangement = Arrangement.spacedBy(10.dp)) {
                        Text("新增加密端口隧道", color = Color.White, fontSize = 14.5.sp, fontWeight = FontWeight.SemiBold)
                        Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                            Column(modifier = Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(4.dp)) {
                                Text("手机本地端口", color = RemoteColors.TextSecondary, fontSize = 11.5.sp)
                                AppleTextField(
                                    value = localPortStr,
                                    onValueChange = { localPortStr = it.filter(Char::isDigit) },
                                    placeholder = "18080",
                                    darkTheme = true,
                                )
                            }
                            Column(modifier = Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(4.dp)) {
                                Text("电脑目标端口", color = RemoteColors.TextSecondary, fontSize = 11.5.sp)
                                AppleTextField(
                                    value = remotePortStr,
                                    onValueChange = { remotePortStr = it.filter(Char::isDigit) },
                                    placeholder = "8080",
                                    darkTheme = true,
                                )
                            }
                        }
                        Column(verticalArrangement = Arrangement.spacedBy(4.dp)) {
                            Text("目标主机", color = RemoteColors.TextSecondary, fontSize = 11.5.sp)
                            AppleTextField(
                                value = remoteHost,
                                onValueChange = { remoteHost = it },
                                placeholder = "默认 127.0.0.1",
                                darkTheme = true,
                            )
                        }
                        AppleCapsuleButton(
                            text = "启动映射隧道",
                            onClick = {
                                val lp = localPortStr.toIntOrNull() ?: 0
                                val rp = remotePortStr.toIntOrNull() ?: 0
                                if (rp !in 1..65535) {
                                    feedback = "请输入有效目标端口 (1-65535)"
                                    return@AppleCapsuleButton
                                }
                                scope.launch {
                                    val res = withContext(Dispatchers.IO) {
                                        if (ownsTunnel()) controller.nativeClient.portForwardStart(hubWsUrl, targetId, lp, remoteHost, rp, forceRelay, tunnelGeneration)
                                        else Result.failure(IllegalStateException("操作已取消"))
                                    }
                                    if (!ownsTunnel()) return@launch
                                    res.onSuccess { (boundPort, summary) ->
                                        controller.portForwards.add(ActivePortForward(boundPort, remoteHost, rp, summary))
                                        feedback = "隧道已建立：$summary"
                                    }.onFailure { feedback = "启动失败：${it.message}" }
                                }
                            },
                            containerColor = RemoteColors.PrimaryBlue,
                            modifier = Modifier.fillMaxWidth(),
                        )
                        feedback?.let { Text(it, color = RemoteColors.PrimaryBlue, fontSize = 12.sp) }
                    }
                }

                RemoteSectionTitle("运行中的隧道 (${controller.portForwards.size})")
                if (controller.portForwards.isEmpty()) {
                    RemoteCardGroup {
                        Text("暂无活跃端口映射", color = RemoteColors.TextSecondary, fontSize = 13.sp, modifier = Modifier.padding(16.dp))
                    }
                } else {
                    RemoteCardGroup {
                        controller.portForwards.forEachIndexed { idx, pf ->
                            Row(
                                modifier = Modifier.fillMaxWidth().padding(horizontal = 14.dp, vertical = 12.dp),
                                verticalAlignment = Alignment.CenterVertically,
                            ) {
                                Column(Modifier.weight(1f)) {
                                    Text(pf.summary, color = Color.White, fontSize = 13.5.sp, fontWeight = FontWeight.Medium)
                                    Text("本地浏览器访问 http://127.0.0.1:${pf.localPort}", color = RemoteColors.TextSecondary, fontSize = 11.5.sp)
                                }
                                TextButton(onClick = {
                                    if (!ownsTunnel()) return@TextButton
                                    if (controller.nativeClient.portForwardStop(pf.localPort, tunnelGeneration)) controller.portForwards.remove(pf)
                                    else feedback = "未确认停止，请重试"
                                }) { Text("停止", color = RemoteColors.DangerRed) }
                            }
                            if (idx < controller.portForwards.lastIndex) RemoteRowDivider()
                        }
                    }
                }
            }
        }
    }
}

/**
 * Light "更多工具" subpage matching screenshot 37 (Reorderable top tools + WoL / Reboot / Shutdown).
 */
@Composable
fun LightMoreToolsSheet(
    online: Boolean,
    toolOrder: MutableList<String>,
    onAction: (String) -> Unit,
    onDismiss: () -> Unit,
) {
    var reordering by remember { mutableStateOf(false) }
    val meta = mapOf(
        "files" to ("文件传输" to Icons.Rounded.FolderCopy),
        "viewOnly" to ("观看模式" to Icons.Rounded.PlayCircleOutline),
        "terminal" to ("终端" to Icons.Rounded.Terminal),
        "wol" to ("远程开机" to Icons.Rounded.PowerSettingsNew),
        "reboot" to ("重启" to Icons.Rounded.RestartAlt),
        "shutdown" to ("关机" to Icons.Rounded.PowerSettingsNew),
    )

    BackHandler { onDismiss() }
    Surface(modifier = Modifier.fillMaxSize(), color = RemoteColors.LightBg) {
        Column(modifier = Modifier.fillMaxSize().statusBarsPadding().navigationBarsPadding()) {
            Box(modifier = Modifier.fillMaxWidth().padding(horizontal = 16.dp, vertical = 12.dp)) {
                IconButton(onClick = onDismiss, modifier = Modifier.align(Alignment.CenterStart)) {
                    Icon(Icons.AutoMirrored.Rounded.ArrowBack, contentDescription = "返回", tint = RemoteColors.LightTextPrimary)
                }
                Text("更多工具", color = RemoteColors.LightTextPrimary, fontSize = 17.sp, fontWeight = FontWeight.Bold, modifier = Modifier.align(Alignment.Center))
                Surface(
                    onClick = { reordering = !reordering },
                    shape = CircleShape,
                    color = RemoteColors.PrimaryBlue.copy(alpha = 0.12f),
                    modifier = Modifier.align(Alignment.CenterEnd),
                ) {
                    Text(
                        if (reordering) "完成" else "调整顺序",
                        color = RemoteColors.PrimaryBlue,
                        fontSize = 12.5.sp,
                        fontWeight = FontWeight.Medium,
                        modifier = Modifier.padding(horizontal = 12.dp, vertical = 6.dp),
                    )
                }
            }

            Column(modifier = Modifier.fillMaxSize().verticalScroll(rememberScrollState())) {
                val topTools = toolOrder.take(3)
                val bottomTools = toolOrder.drop(3)

                Column(modifier = Modifier.fillMaxWidth().background(RemoteColors.LightBg)) {
                    topTools.forEachIndexed { idx, key ->
                        val (label, icon) = meta[key] ?: return@forEachIndexed
                        MoreToolRow(label, icon, enabled = true, reordering = reordering, canMoveUp = idx > 0, onMoveUp = {
                            val item = toolOrder.removeAt(idx)
                            toolOrder.add(idx - 1, item)
                        }) { onAction(key) }
                        HorizontalDivider(color = RemoteColors.LightDivider)
                    }
                }
                Spacer(Modifier.height(10.dp))
                Column(modifier = Modifier.fillMaxWidth().background(Color.White)) {
                    bottomTools.forEachIndexed { offset, key ->
                        val idx = offset + 3
                        val (label, icon) = meta[key] ?: return@forEachIndexed
                        val enabled = if (key == "wol") !online else online
                        MoreToolRow(label, icon, enabled = enabled, reordering = reordering, canMoveUp = idx > 0, onMoveUp = {
                            val item = toolOrder.removeAt(idx)
                            toolOrder.add(idx - 1, item)
                        }) { if (enabled) onAction(key) }
                        HorizontalDivider(color = RemoteColors.LightDivider)
                    }
                }
            }
        }
    }
}

@Composable
private fun MoreToolRow(
    label: String,
    icon: ImageVector,
    enabled: Boolean,
    reordering: Boolean,
    canMoveUp: Boolean,
    onMoveUp: () -> Unit,
    onClick: () -> Unit,
) {
    val fg = if (enabled) RemoteColors.LightTextPrimary else Color(0xFFB0B7C3)
    Row(
        modifier = Modifier
            .fillMaxWidth()
            .clickable(enabled = enabled && !reordering, onClick = onClick)
            .padding(horizontal = 18.dp, vertical = 16.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Icon(icon, contentDescription = null, tint = fg, modifier = Modifier.size(20.dp))
        Spacer(Modifier.width(12.dp))
        Text(label, color = fg, fontSize = 15.sp, fontWeight = FontWeight.Medium, modifier = Modifier.weight(1f))
        if (reordering && canMoveUp) {
            IconButton(onClick = onMoveUp, modifier = Modifier.size(28.dp)) {
                Icon(Icons.Rounded.ArrowUpward, contentDescription = "上移", tint = RemoteColors.PrimaryBlue)
            }
        } else {
            Icon(Icons.AutoMirrored.Rounded.KeyboardArrowRight, contentDescription = null, tint = Color(0xFF9CA3AF))
        }
    }
}
