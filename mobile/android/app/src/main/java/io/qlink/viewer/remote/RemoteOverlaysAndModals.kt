package io.qlink.viewer.remote

import android.content.Context
import android.provider.OpenableColumns
import androidx.activity.compose.BackHandler
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.core.LinearEasing
import androidx.compose.animation.core.RepeatMode
import androidx.compose.animation.core.animateFloat
import androidx.compose.animation.core.infiniteRepeatable
import androidx.compose.animation.core.rememberInfiniteTransition
import androidx.compose.animation.core.tween
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.gestures.awaitEachGesture
import androidx.compose.foundation.gestures.awaitFirstDown
import androidx.compose.foundation.gestures.detectDragGestures
import androidx.compose.foundation.gestures.detectTapGestures
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.layout.onSizeChanged
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.unit.IntSize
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
import kotlin.math.roundToInt
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import org.json.JSONObject
import java.io.File

/**
 * Req 2: Exact Image-2 pure-black connecting overlay with animated white dual-arc spinner,
 * real-time connection status text, and dark-gray capsule "退出远控" button.
 */
@Composable
fun BlackConnectingOverlay(
    statusText: String,
    showReconnect: Boolean = false,
    onReconnect: (() -> Unit)? = null,
    onExit: () -> Unit,
    modifier: Modifier = Modifier,
) {
    val inf = rememberInfiniteTransition(label = "connect_spin")
    val angle by inf.animateFloat(
        initialValue = 0f,
        targetValue = 360f,
        animationSpec = infiniteRepeatable(
            animation = tween(durationMillis = 1000, easing = LinearEasing),
            repeatMode = RepeatMode.Restart,
        ),
        label = "connect_angle",
    )

    Box(
        modifier = modifier
            .fillMaxSize()
            .background(Color.Black),
    ) {
        Column(
            modifier = Modifier.align(Alignment.Center),
            horizontalAlignment = Alignment.CenterHorizontally,
        ) {
            Canvas(modifier = Modifier.size(34.dp)) {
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
            Spacer(Modifier.height(14.dp))
            Text(
                text = statusText.ifBlank { "优化连接路径..." },
                color = Color(0xDCFFFFFF),
                fontSize = 13.sp,
                fontWeight = FontWeight.Medium,
                textAlign = TextAlign.Center,
                modifier = Modifier.padding(horizontal = 28.dp),
            )
        }

        Column(
            modifier = Modifier
                .align(Alignment.BottomCenter)
                .navigationBarsPadding()
                .padding(bottom = 68.dp),
            horizontalAlignment = Alignment.CenterHorizontally,
            verticalArrangement = Arrangement.spacedBy(10.dp),
        ) {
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
 * Top-left stacked monospace telemetry HUD matching Image 6 (tap to toggle compact/full).
 */
@Composable
fun RemoteNetworkHudOverlay(
    controller: RemoteSessionController,
    modifier: Modifier = Modifier,
) {
    val t = controller.telemetry
    val relayWarn = t.isRelayOnly
    var compact by remember { mutableStateOf(false) }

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
                    )
                }
                Text(
                    text = "${t.rttMs.toInt()}ms · ${t.fps.toInt()}fps",
                    color = if (relayWarn) Color(0xFFFFE68C) else Color(0xEEFFFFFF),
                    fontSize = 10.sp,
                    fontFamily = FontFamily.Monospace,
                )
            }
        } else {
            val bwText = if (t.kbps >= 1000f) String.format("%.1f Mbps", t.kbps / 1000f) else String.format("%.1f Kbps", t.kbps)
            val lines = listOf(
                controller.formattedDuration,
                t.routeName,
                "${t.fps.toInt()} fps",
                bwText,
                "${t.rttMs.toInt()} ms",
                "${t.frameDelayMs.toInt()} ms frm.",
                String.format("%.1f%% loss", t.lossPct),
                t.resolutionLabel,
            )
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
    onCollapse: () -> Unit,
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
 * Compact Landscape far-right 44dp vertical rail.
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
    onCollapse: () -> Unit,
    modifier: Modifier = Modifier,
) {
    Column(
        modifier = modifier
            .fillMaxHeight()
            .width(44.dp)
            .background(Color(0xEB000000))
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

@Composable
private fun CustomBarNavItem(
    label: String,
    active: Boolean,
    onClick: () -> Unit,
    modifier: Modifier = Modifier,
    iconContent: @Composable (Color) -> Unit,
) {
    val tint = if (active) RemoteColors.PrimaryBlue else Color(0xDCFFFFFF)
    Column(
        modifier = modifier
            .clip(RoundedCornerShape(6.dp))
            .clickable(onClick = onClick)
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
 * Req 6: Fixed Mouse Buttons + Draggable Visual Scroll Slider matching Image 6 red boxes:
 * - Lower-right: Middle mouse circular button + vertical draggable scroll slider track (NO arrows!)
 * - Bottom-center: Left mouse circular button + Right mouse circular button
 */
@Composable
fun FloatingMouseOrbsBar(
    isLandscape: Boolean = false,
    onButton: (button: Int, pressed: Boolean) -> Unit,
    onScroll: (dy: Int) -> Unit = {},
    modifier: Modifier = Modifier,
) {
    var boxSize by remember { mutableStateOf(IntSize(1, 1)) }
    val density = LocalDensity.current

    Box(
        modifier = modifier
            .fillMaxSize()
            .onSizeChanged { boxSize = it },
    ) {
        val bw = boxSize.width.coerceAtLeast(1).toFloat()
        val bh = boxSize.height.coerceAtLeast(1).toFloat()

        // Lower-right group: Middle button + Slim draggable scroll slider (24dp from right edge to avoid OS back gesture)
        val rightGroupW = with(density) { 84.dp.toPx() }
        val rightGroupH = with(density) { 104.dp.toPx() }
        val rightX = (bw - rightGroupW - with(density) { 24.dp.toPx() }).coerceAtLeast(0f)
        val rightY = ((if (isLandscape) bh * 0.56f else bh * 0.68f) - rightGroupH * 0.5f).coerceIn(0f, (bh - rightGroupH).coerceAtLeast(0f))

        Row(
            modifier = Modifier.offset { IntOffset(rightX.roundToInt(), rightY.roundToInt()) },
            horizontalArrangement = Arrangement.spacedBy(10.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            FixedMouseCircleOrb(zone = MouseHighlightZone.MIDDLE, btn = 3, onButton = onButton)
            VisualScrollSliderTrack(onScroll = onScroll)
        }

        // Bottom-center group: Exact 44 + 42 + 44 = 130dp width, 44dp height
        val botGroupW = with(density) { 130.dp.toPx() }
        val botGroupH = with(density) { 44.dp.toPx() }
        val botX = ((if (isLandscape) bw * 0.62f else bw * 0.48f) - botGroupW * 0.5f).coerceIn(0f, (bw - botGroupW).coerceAtLeast(0f))
        val botY = ((if (isLandscape) bh - with(density) { 48.dp.toPx() } else bh * 0.84f) - botGroupH * 0.5f).coerceIn(0f, (bh - botGroupH).coerceAtLeast(0f))

        Row(
            modifier = Modifier.offset { IntOffset(botX.roundToInt(), botY.roundToInt()) },
            horizontalArrangement = Arrangement.spacedBy(42.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            FixedMouseCircleOrb(zone = MouseHighlightZone.LEFT, btn = 1, onButton = onButton)
            FixedMouseCircleOrb(zone = MouseHighlightZone.RIGHT, btn = 2, onButton = onButton)
        }
    }
}

@Composable
private fun FixedMouseCircleOrb(
    zone: MouseHighlightZone,
    btn: Int,
    onButton: (button: Int, pressed: Boolean) -> Unit,
) {
    val context = LocalContext.current
    val curOnButton by rememberUpdatedState(onButton)
    var pressed by remember { mutableStateOf(false) }
    Surface(
        shape = CircleShape,
        color = if (pressed) Color(0xDC3A3D45) else Color(0xC4202227),
        border = BorderStroke(0.9.dp, if (pressed) RemoteColors.PrimaryBlue.copy(alpha = 0.78f) else Color(0x20FFFFFF)),
        modifier = Modifier
            .size(44.dp)
            .pointerInput(btn) {
                detectTapGestures(
                    onPress = {
                        val downAt = android.os.SystemClock.uptimeMillis()
                        pressed = true
                        runCatching {
                            val vib = context.getSystemService(Context.VIBRATOR_SERVICE) as? android.os.Vibrator
                            if (android.os.Build.VERSION.SDK_INT >= android.os.Build.VERSION_CODES.O) {
                                vib?.vibrate(android.os.VibrationEffect.createOneShot(10L, 65))
                            }
                        }
                        curOnButton(btn, true)
                        try {
                            tryAwaitRelease()
                            val elapsed = android.os.SystemClock.uptimeMillis() - downAt
                            if (elapsed < 12L) {
                                delay(12L - elapsed)
                            }
                        } finally {
                            curOnButton(btn, false)
                            pressed = false
                        }
                    }
                )
            },
    ) {
        Box(contentAlignment = Alignment.Center) {
            SculptedMouseIcon(zone = zone, sizeDp = 21.dp)
        }
    }
}

@Composable
private fun VisualScrollSliderTrack(
    onScroll: (dy: Int) -> Unit,
) {
    val density = LocalDensity.current
    val scope = rememberCoroutineScope()
    val curOnScroll by rememberUpdatedState(onScroll)
    val trackH = 104.dp
    val thumbH = 36.dp
    val maxTravelPx = with(density) { ((trackH - thumbH) * 0.5f - 3.dp).toPx() }
    val edgeMarginPx = with(density) { 3.dp.toPx() }
    var thumbOffsetY by remember { mutableFloatStateOf(0f) }
    val animatedThumbY by androidx.compose.animation.core.animateFloatAsState(
        targetValue = thumbOffsetY,
        animationSpec = androidx.compose.animation.core.spring(dampingRatio = 0.72f, stiffness = androidx.compose.animation.core.Spring.StiffnessMedium),
        label = "scroll_thumb_y",
    )

    Box(
        modifier = Modifier
            .width(28.dp)
            .height(trackH)
            .clip(RoundedCornerShape(8.dp))
            .background(Color(0xCC202227))
            .pointerInput(Unit) {
                var accumY = 0f
                val stepPx = with(density) { 8.dp.toPx() }
                var edgeJob: Job? = null
                var edgeDir = 0
                fun updateEdge(dir: Int) {
                    if (dir == edgeDir) return
                    edgeJob?.cancel()
                    edgeJob = null
                    edgeDir = dir
                    if (dir != 0) {
                        edgeJob = scope.launch {
                            delay(140L)
                            while (true) {
                                curOnScroll(dir * 90)
                                delay(65L)
                            }
                        }
                    }
                }
                detectDragGestures(
                    onDragStart = { accumY = 0f },
                    onDragEnd = {
                        updateEdge(0)
                        thumbOffsetY = 0f
                        accumY = 0f
                    },
                    onDragCancel = {
                        updateEdge(0)
                        thumbOffsetY = 0f
                        accumY = 0f
                    },
                ) { change, dragAmount ->
                    change.consume()
                    val nextY = (thumbOffsetY + dragAmount.y).coerceIn(-maxTravelPx, maxTravelPx)
                    thumbOffsetY = nextY
                    accumY += dragAmount.y
                    if (abs(accumY) >= stepPx) {
                        val ticks = (accumY / stepPx).toInt()
                        curOnScroll(-ticks * 90)
                        accumY -= ticks * stepPx
                    }
                    when {
                        nextY >= maxTravelPx - edgeMarginPx -> updateEdge(-1)
                        nextY <= -maxTravelPx + edgeMarginPx -> updateEdge(1)
                        else -> updateEdge(0)
                    }
                }
            },
        contentAlignment = Alignment.Center,
    ) {
        Surface(
            shape = RoundedCornerShape(6.dp),
            color = Color(0xFFDCDEE4),
            modifier = Modifier
                .offset { IntOffset(0, animatedThumbY.roundToInt()) }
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

/**
 * Req 6: Pure Circular Floating Toolbar Button (NO capsule, NO × close button!):
 * - Long-press (260ms) unlocks drag-to-move with persisted position memory per orientation
 * - Short tap immediately opens toolbar with zero gesture conflict!
 */
@Composable
fun FloatingControlOrb(
    isLandscape: Boolean = false,
    avoidKeyboardBottom: Boolean = false,
    onExpandToolbar: () -> Unit,
    onQuickExit: () -> Unit,
    modifier: Modifier = Modifier,
) {
    val context = LocalContext.current
    val scope = rememberCoroutineScope()
    val prefs = remember(context) { context.getSharedPreferences("qlink_orb_pos_v2", android.content.Context.MODE_PRIVATE) }
    val keyX = if (isLandscape) "land_x" else "port_x"
    val keyY = if (isLandscape) "land_y" else "port_y"
    val defaultX = if (isLandscape) 0.93f else 0.91f
    val defaultY = if (isLandscape) 0.84f else 0.14f

    var posXNorm by remember(isLandscape) { mutableFloatStateOf(prefs.getFloat(keyX, defaultX).coerceIn(0.06f, 0.94f)) }
    var posYNorm by remember(isLandscape) { mutableFloatStateOf(prefs.getFloat(keyY, defaultY).coerceIn(0.08f, 0.92f)) }
    val targetYNorm = if (avoidKeyboardBottom) posYNorm.coerceAtMost(if (isLandscape) 0.20f else 0.26f) else posYNorm
    val animatedXNorm by androidx.compose.animation.core.animateFloatAsState(
        targetValue = posXNorm,
        animationSpec = androidx.compose.animation.core.spring(dampingRatio = 0.78f, stiffness = androidx.compose.animation.core.Spring.StiffnessMediumLow),
        label = "orb_snap_x",
    )
    val animatedYNorm by androidx.compose.animation.core.animateFloatAsState(
        targetValue = targetYNorm,
        animationSpec = androidx.compose.animation.core.spring(dampingRatio = 0.82f, stiffness = androidx.compose.animation.core.Spring.StiffnessMediumLow),
        label = "orb_kb_dodge_y",
    )
    var containerSize by remember { mutableStateOf(IntSize(1, 1)) }
    var dragging by remember { mutableStateOf(false) }
    var idleDimmed by remember { mutableStateOf(false) }
    var lastInteractTick by remember { mutableIntStateOf(0) }
    LaunchedEffect(lastInteractTick, dragging) {
        if (dragging) {
            idleDimmed = false
        } else {
            idleDimmed = false
            delay(3000L)
            idleDimmed = true
        }
    }
    val orbAlpha by androidx.compose.animation.core.animateFloatAsState(
        targetValue = if (dragging) 1f else if (idleDimmed) 0.45f else 0.94f,
        animationSpec = androidx.compose.animation.core.tween(300),
        label = "orb_idle_alpha",
    )
    val density = LocalDensity.current
    val hitSizePx = with(density) { 48.dp.toPx() }
    val edgePadPx = with(density) { 14.dp.toPx() }
    val dragSlopPx = with(density) { 8.dp.toPx() }
    val tapSlopPx = with(density) { 10.dp.toPx() }
    val curOnExpand by rememberUpdatedState(onExpandToolbar)

    Box(
        modifier = modifier
            .fillMaxSize()
            .onSizeChanged { containerSize = it },
    ) {
        val w = containerSize.width.coerceAtLeast(1).toFloat()
        val h = containerSize.height.coerceAtLeast(1).toFloat()
        val drawX = if (dragging) posXNorm else animatedXNorm
        val leftPx = (drawX * w - hitSizePx * 0.5f).coerceIn(edgePadPx, (w - hitSizePx - edgePadPx).coerceAtLeast(edgePadPx))
        val topPx = (animatedYNorm * h - hitSizePx * 0.5f).coerceIn(edgePadPx, (h - hitSizePx - edgePadPx).coerceAtLeast(edgePadPx))

        Box(
            contentAlignment = Alignment.Center,
            modifier = Modifier
                .offset { IntOffset(leftPx.roundToInt(), topPx.roundToInt()) }
                .size(48.dp)
                .pointerInput(isLandscape, containerSize) {
                    awaitEachGesture {
                        val down = awaitFirstDown(requireUnconsumed = false)
                        lastInteractTick++
                        var movedDist = 0f
                        var didDrag = false
                        var prev = down.position
                        try {
                            while (true) {
                                val event = awaitPointerEvent()
                                val pt = event.changes.firstOrNull { it.pressed } ?: break
                                val dx = pt.position.x - prev.x
                                val dy = pt.position.y - prev.y
                                movedDist += hypot(dx, dy)
                                prev = pt.position
                                if (movedDist > dragSlopPx) {
                                    if (!didDrag) {
                                        didDrag = true
                                        dragging = true
                                    }
                                    posXNorm = ((posXNorm * w + dx) / w).coerceIn(0.05f, 0.95f)
                                    posYNorm = ((posYNorm * h + dy) / h).coerceIn(0.08f, 0.92f)
                                    pt.consume()
                                }
                            }
                        } finally {
                            dragging = false
                            lastInteractTick++
                        }
                        if (didDrag) {
                            // Magnetic snap to nearest left/right safe edge
                            val snapX = if (posXNorm < 0.5f) {
                                ((edgePadPx + hitSizePx * 0.5f) / w).coerceIn(0.05f, 0.25f)
                            } else {
                                ((w - edgePadPx - hitSizePx * 0.5f) / w).coerceIn(0.75f, 0.95f)
                            }
                            posXNorm = snapX
                            prefs.edit().putFloat(keyX, snapX).putFloat(keyY, posYNorm).apply()
                        } else if (movedDist <= tapSlopPx) {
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
 * 3-Step Interactive Onboarding Guide Overlay matching screenshots 25, 26, 27.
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
            .clickable(enabled = false) {},
    ) {
        when (step) {
            0 -> {
                Column(
                    modifier = Modifier.align(Alignment.Center).padding(horizontal = 24.dp),
                    horizontalAlignment = Alignment.CenterHorizontally,
                    verticalArrangement = Arrangement.spacedBy(24.dp),
                ) {
                    Text("鼠标模式手势操作", color = Color.White, fontSize = 18.sp, fontWeight = FontWeight.Bold)
                    Row(horizontalArrangement = Arrangement.spacedBy(28.dp)) {
                        GuideGestureBadge(Icons.Rounded.TouchApp, "按下滑动")
                        GuideGestureBadge(Icons.Rounded.Pinch, "双指放大")
                        GuideGestureBadge(Icons.Rounded.SwipeVertical, "双指滚动")
                    }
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
                Column(modifier = Modifier.fillMaxSize()) {
                    Row(modifier = Modifier.fillMaxWidth().height(92.dp)) {
                        HotZoneBanner(Color(0xCCEA580C), "快捷操作-3", "切换操作", Modifier.weight(1f))
                        HotZoneBanner(Color(0xCC16A34A), "快捷操作-2", "呼出键盘", Modifier.weight(1f))
                        HotZoneBanner(Color(0xCC2563EB), "右键操作方式", "快捷点击，左键同时替换为右键", Modifier.weight(1f))
                    }
                    Spacer(Modifier.weight(1f))
                    Row(
                        modifier = Modifier.align(Alignment.CenterHorizontally).padding(bottom = 36.dp),
                        horizontalArrangement = Arrangement.spacedBy(12.dp),
                    ) {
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
                    Icon(Icons.Rounded.SportsEsports, contentDescription = null, tint = RemoteColors.PrimaryBlue, modifier = Modifier.size(42.dp))
                    Text("控制中心开启按键映射", color = Color.White, fontSize = 18.sp, fontWeight = FontWeight.Bold)
                    Text(
                        "内置办公效率轮盘与 FPS/ARPG 3D 视角方案，并支持完全自由拖拽自定义按键、组合键与滚轮，实现精准操控体验。",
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
private fun GuideGestureBadge(icon: ImageVector, label: String) {
    Column(horizontalAlignment = Alignment.CenterHorizontally, verticalArrangement = Arrangement.spacedBy(10.dp)) {
        Surface(shape = CircleShape, color = Color(0xFF282B34), modifier = Modifier.size(58.dp)) {
            Box(contentAlignment = Alignment.Center) {
                Icon(icon, contentDescription = label, tint = Color.White, modifier = Modifier.size(28.dp))
            }
        }
        Text(label, color = Color.White, fontSize = 13.sp, fontWeight = FontWeight.Medium)
    }
}

@Composable
private fun HotZoneBanner(bg: Color, title: String, desc: String, modifier: Modifier) {
    Column(
        modifier = modifier.fillMaxHeight().background(bg).padding(10.dp),
        horizontalAlignment = Alignment.CenterHorizontally,
        verticalArrangement = Arrangement.Center,
    ) {
        Text(title, color = Color.White, fontSize = 12.5.sp, fontWeight = FontWeight.Bold)
        Spacer(Modifier.height(3.dp))
        Text(desc, color = Color(0xEEFFFFFF), fontSize = 10.5.sp, textAlign = TextAlign.Center, lineHeight = 13.sp)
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
    var showRemoteBrowser by remember { mutableStateOf(false) }
    var remotePath by remember { mutableStateOf("") }
    var entries by remember { mutableStateOf<List<Pair<String, Boolean>>>(emptyList()) }
    var loading by remember { mutableStateOf(false) }
    var statusBanner by remember { mutableStateOf<String?>(null) }

    val inProgress = remember { mutableStateListOf<String>() }
    val received = remember { mutableStateListOf<String>() }
    val sent = remember { mutableStateListOf<String>() }
    var expandedGroup by remember { mutableIntStateOf(0) } // 0=none,1=inProgress,2=received,3=sent

    fun loadRemoteDir(path: String) {
        scope.launch {
            loading = true
            statusBanner = null
            val json = withContext(Dispatchers.IO) {
                controller.nativeClient.fileList(hubWsUrl, targetId, path, forceRelay)
            }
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

    val pickUploadLauncher = rememberLauncherForActivityResult(ActivityResultContracts.GetContent()) { uri ->
        if (uri == null) return@rememberLauncherForActivityResult
        scope.launch {
            val resolvedName = runCatching {
                context.contentResolver.query(uri, arrayOf(OpenableColumns.DISPLAY_NAME), null, null, null)?.use { c ->
                    if (c.moveToFirst()) c.getString(0) else null
                }
            }.getOrNull()
            val safeName = (resolvedName ?: "upload_${System.currentTimeMillis()}.bin")
                .replace('\\', '_')
                .replace('/', '_')
                .ifBlank { "upload_${System.currentTimeMillis()}.bin" }
            inProgress.add("上传中：$safeName")
            val res = withContext(Dispatchers.IO) {
                val tmp = File(context.cacheDir, safeName)
                context.contentResolver.openInputStream(uri)?.use { inp -> tmp.outputStream().use { inp.copyTo(it) } }
                val canPutHere = remotePath.isNotBlank() && remotePath != "DRIVES" && remotePath != "此电脑"
                val remoteDest = if (canPutHere) joinRemotePath(remotePath, safeName) else safeName
                controller.nativeClient.fileUpload(hubWsUrl, targetId, tmp.absolutePath, remoteDest, forceRelay)
            }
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
                                onClick = { controller.nativeClient.pauseFileTransfer() },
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
                    ) { pickUploadLauncher.launch("image/*") }

                    FileBigCircleAction(
                        icon = Icons.Rounded.Folder,
                        iconTint = RemoteColors.PrimaryBlue,
                        label = "发送文件",
                    ) { pickUploadLauncher.launch("*/*") }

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
                            text = "PC 端文件默认接收路径：当前用户 Downloads\\Qlink\n所有传输经 QUIC E2EE + BLAKE3 断点续传校验。",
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
                                                val partFile = File(partials, "$safeName.qlinkpart")
                                                val fallbackDir = File(context.getExternalFilesDir(null) ?: context.filesDir, "QlinkDownloads").apply { mkdirs() }
                                                val res = withContext(Dispatchers.IO) {
                                                    controller.nativeClient.fileDownload(hubWsUrl, targetId, nextPath, partFile.absolutePath, forceRelay)
                                                }
                                                inProgress.remove("下载中：$name")
                                                res.onSuccess { b ->
                                                    if (b == -2L) {
                                                        statusBanner = "已暂停下载：$name（再次点击自动断点续传）"
                                                    } else {
                                                        withContext(Dispatchers.IO) {
                                                            io.qlink.viewer.publishFileToPublicDownloads(context, partFile, safeName, fallbackDir)
                                                        }
                                                        controller.activeFileTransfer = null
                                                        received.add(0, "$name (${RemoteSessionController.formatTrafficBytes(b)})")
                                                        statusBanner = "已保存到 Download/Qlink/$safeName"
                                                        showRemoteBrowser = false
                                                    }
                                                }.onFailure {
                                                    statusBanner = "下载失败（已保留断点）：${it.message}"
                                                }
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
    var cmdInput by remember { mutableStateOf("") }
    val scroll = rememberScrollState()

    var connectNonce by remember { mutableStateOf(0) }
    BackHandler {
        controller.nativeClient.ptyClose()
        controller.ptyConnected = false
        controller.ptyError = null
        onDismiss()
    }
    LaunchedEffect(connectNonce) {
        controller.ptyConnected = false
        controller.ptyError = null
        controller.ptyOutput = ""
        val rc = withContext(Dispatchers.IO) {
            controller.nativeClient.ptyOpen(hubWsUrl, targetId, "android-main", 90, 28, forceRelay)
        }
        if (rc != 0 && controller.ptyError == null) {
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
                    else -> "远程终端 (连接中...)"
                },
                onBack = {
                    controller.nativeClient.ptyClose()
                    controller.ptyConnected = false
                    controller.ptyError = null
                    onDismiss()
                },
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
                    text = controller.ptyOutput.ifEmpty { "正在连接 Windows ConPTY 持久化终端..." },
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
                        onClick = { controller.nativeClient.ptyWrite(seq) },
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
                    onClick = {
                        val line = "$cmdInput\r\n"
                        cmdInput = ""
                        scope.launch(Dispatchers.IO) { controller.nativeClient.ptyWrite(line) }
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
                                        controller.nativeClient.portForwardStart(hubWsUrl, targetId, lp, remoteHost, rp, forceRelay)
                                    }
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
                                    controller.nativeClient.portForwardStop(pf.localPort)
                                    controller.portForwards.remove(pf)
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
