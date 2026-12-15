package io.qlink.viewer.remote

import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.gestures.awaitEachGesture
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.systemGestureExclusion
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.rounded.*
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Rect
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.input.pointer.PointerEventType
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.layout.onSizeChanged
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.IntSize
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import io.qlink.viewer.QlinkNative
import java.util.Locale
import kotlin.math.abs

enum class RemoteTargetProfile {
    DESKTOP_WIN,
    MOBILE_CONTROL,
    MOBILE_ASSIST_VIEW,
}

enum class MobileOrientationLock(val label: String) {
    AUTO_FOLLOW("自动跟随被控端"),
    LOCK_PORTRAIT("锁定竖屏"),
    LOCK_LANDSCAPE("锁定横屏"),
}

object MobileWireCodec {
    private const val ACTION_DOWN = 0
    private const val ACTION_MOVE = 1
    private const val ACTION_UP = 2
    private const val ACTION_CANCEL = 3

    fun sendMobileAction(nativeClient: QlinkNative, actionName: String, enabled: Boolean = true) {
        val wire = if (actionName.startsWith("mobile:")) actionName else "mobile:$actionName"
        nativeClient.sendHostCommand(QlinkNative.HOST_ACTION_QUALITY, enabled, wire)
    }

    fun sendMultiTouch(
        nativeClient: QlinkNative,
        action: Int,
        actionIndex: Int,
        seq: Int,
        pointers: List<TouchPointNorm>,
    ) {
        if (pointers.isEmpty()) return
        val sb = StringBuilder(96)
        sb.append("mobile:touch:").append(action).append(',').append(actionIndex).append(',').append(seq).append('|')
        val n = pointers.size.coerceAtMost(10)
        for (i in 0 until n) {
            if (i > 0) sb.append(';')
            val p = pointers[i]
            sb.append(p.id).append(',')
                .append(String.format(Locale.US, "%.4f", p.x.coerceIn(0f, 1f))).append(',')
                .append(String.format(Locale.US, "%.4f", p.y.coerceIn(0f, 1f))).append(',')
                .append(String.format(Locale.US, "%.2f", p.pressure.coerceIn(0f, 1f)))
        }
        nativeClient.sendHostCommand(QlinkNative.HOST_ACTION_QUALITY, true, sb.toString())
    }

    fun actionDown() = ACTION_DOWN
    fun actionMove() = ACTION_MOVE
    fun actionUp() = ACTION_UP
    fun actionCancel() = ACTION_CANCEL
}

data class TouchPointNorm(
    val id: Int,
    val x: Float,
    val y: Float,
    val pressure: Float = 1f,
)

/**
 * Direct 1:1 multi-touch passthrough layer for Mobile-to-Mobile control (`MOBILE_CONTROL`).
 *
 * - Maps touch pointers cleanly into the fitted remote mobile video rect (0..1 normalized).
 * - Excludes middle left/right edges from Android system back-swipe (`systemGestureExclusion`)
 *   so users never accidentally exit Qlink when swiping inside the remote phone.
 * - Passes 2-finger pinch/zoom straight through to the remote phone by default.
 * - Supports optional 2-finger quick navigation gestures (2-finger swipe left=Back, up=Home, down=Notifications).
 */
@Composable
fun MobileDirectTouchOverlay(
    controller: RemoteSessionController,
    videoAspect: Float,
    onUserActivity: () -> Unit,
    modifier: Modifier = Modifier,
) {
    var boxSize by remember { mutableStateOf(IntSize(1, 1)) }
    val seqRef = remember { intArrayOf(0) }
    val density = LocalDensity.current

    fun fittedRect(size: IntSize, aspect: Float): FloatArray {
        val bw = size.width.toFloat().coerceAtLeast(1f)
        val bh = size.height.toFloat().coerceAtLeast(1f)
        val safeAspect = aspect.coerceIn(0.3f, 3.5f)
        val boxAspect = bw / bh
        return if (boxAspect > safeAspect) {
            val h = bh
            val w = h * safeAspect
            floatArrayOf((bw - w) / 2f, 0f, w, h)
        } else {
            val w = bw
            val h = w / safeAspect
            floatArrayOf(0f, (bh - h) / 2f, w, h)
        }
    }

    fun toNorm(pt: Offset): Pair<Float, Float> {
        val r = fittedRect(boxSize, videoAspect)
        val nx = ((pt.x - r[0]) / r[2].coerceAtLeast(1f)).coerceIn(0f, 1f)
        val ny = ((pt.y - r[1]) / r[3].coerceAtLeast(1f)).coerceIn(0f, 1f)
        return nx to ny
    }

    // Android enforces a 200dp vertical exclusion cap per edge; anchor two 196dp bands along left & right edges.
    val exclusionMod = Modifier
        .systemGestureExclusion { coords ->
            val w = coords.size.width.toFloat()
            val h = coords.size.height.toFloat()
            val edge = with(density) { 26.dp.toPx() }.coerceAtMost(w * 0.14f)
            val bandH = with(density) { 196.dp.toPx() }.coerceAtMost(h * 0.85f)
            val top = ((h - bandH) * 0.55f).coerceIn(0f, (h - bandH).coerceAtLeast(0f))
            Rect(0f, top, edge, (top + bandH).coerceAtMost(h))
        }
        .systemGestureExclusion { coords ->
            val w = coords.size.width.toFloat()
            val h = coords.size.height.toFloat()
            val edge = with(density) { 26.dp.toPx() }.coerceAtMost(w * 0.14f)
            val bandH = with(density) { 196.dp.toPx() }.coerceAtMost(h * 0.85f)
            val top = ((h - bandH) * 0.55f).coerceIn(0f, (h - bandH).coerceAtLeast(0f))
            Rect((w - edge).coerceAtLeast(0f), top, w, (top + bandH).coerceAtMost(h))
        }

    Box(
        modifier = modifier
            .fillMaxSize()
            .onSizeChanged { boxSize = it }
            .then(exclusionMod)
            .pointerInput(controller.nativeClient, videoAspect, controller.mobileTwoFingerNav) {
                val twoFingerThresholdPx = with(density) { 86.dp.toPx() }
                val pinchTolerancePx = with(density) { 42.dp.toPx() }
                var lastMoveSendMs = 0L

                awaitEachGesture {
                    val pointerIdMap = LinkedHashMap<Long, Int>()
                    var nextSlot = 0
                    var twoFingerStartCenter: Offset? = null
                    var twoFingerStartDist = 0f
                    var twoFingerNavFired = false

                    while (true) {
                        val event = awaitPointerEvent()
                        val changes = event.changes
                        if (changes.isEmpty()) break

                        onUserActivity()

                        val activeChanges = changes.filter { it.pressed }
                        val allIds = changes.map { ch ->
                            val sid = pointerIdMap.getOrPut(ch.id.value) { nextSlot++ }
                            val (nx, ny) = toNorm(ch.position)
                            TouchPointNorm(sid, nx, ny, ch.pressure.coerceIn(0.1f, 1f))
                        }

                        // Optional 2-finger parallel swipe shortcut (never interferes with pinch-zoom)
                        if (controller.mobileTwoFingerNav && activeChanges.size == 2 && !twoFingerNavFired) {
                            val p0 = activeChanges[0].position
                            val p1 = activeChanges[1].position
                            val center = Offset((p0.x + p1.x) * 0.5f, (p0.y + p1.y) * 0.5f)
                            val dist = (p0 - p1).getDistance()
                            if (twoFingerStartCenter == null) {
                                twoFingerStartCenter = center
                                twoFingerStartDist = dist
                            } else {
                                val distDelta = abs(dist - twoFingerStartDist)
                                val dx = center.x - twoFingerStartCenter!!.x
                                val dy = center.y - twoFingerStartCenter!!.y
                                if (distDelta < pinchTolerancePx) {
                                    val triggerAct = when {
                                        dx < -twoFingerThresholdPx && abs(dx) > abs(dy) * 1.4f -> "nav_back"
                                        dy < -twoFingerThresholdPx && abs(dy) > abs(dx) * 1.4f -> "nav_home"
                                        dy > twoFingerThresholdPx && abs(dy) > abs(dx) * 1.4f -> "notifications"
                                        else -> null
                                    }
                                    if (triggerAct != null) {
                                        twoFingerNavFired = true
                                        MobileWireCodec.sendMultiTouch(
                                            controller.nativeClient,
                                            MobileWireCodec.actionCancel(),
                                            0,
                                            ++seqRef[0],
                                            allIds,
                                        )
                                        MobileWireCodec.sendMobileAction(controller.nativeClient, triggerAct)
                                        changes.forEach { it.consume() }
                                        continue
                                    }
                                }
                            }
                        } else if (activeChanges.size != 2) {
                            twoFingerStartCenter = null
                        }

                        if (!twoFingerNavFired) {
                            when (event.type) {
                                PointerEventType.Press -> {
                                    MobileWireCodec.sendMultiTouch(
                                        controller.nativeClient,
                                        MobileWireCodec.actionDown(),
                                        0,
                                        ++seqRef[0],
                                        allIds,
                                    )
                                }
                                PointerEventType.Move -> {
                                    val nowMs = System.currentTimeMillis()
                                    if (nowMs - lastMoveSendMs >= 16L) {
                                        lastMoveSendMs = nowMs
                                        MobileWireCodec.sendMultiTouch(
                                            controller.nativeClient,
                                            MobileWireCodec.actionMove(),
                                            0,
                                            ++seqRef[0],
                                            allIds.filterIndexed { idx, _ -> changes.getOrNull(idx)?.pressed == true }
                                                .ifEmpty { allIds },
                                        )
                                    }
                                }
                                PointerEventType.Release -> {
                                    val anyStillDown = changes.any { it.pressed }
                                    MobileWireCodec.sendMultiTouch(
                                        controller.nativeClient,
                                        if (anyStillDown) MobileWireCodec.actionMove() else MobileWireCodec.actionUp(),
                                        0,
                                        ++seqRef[0],
                                        allIds,
                                    )
                                }
                                else -> {}
                            }
                        }

                        changes.forEach { it.consume() }
                        if (changes.none { it.pressed }) break
                    }
                }
            },
    )
}

/**
 * Floating translucent virtual navigation & collaboration capsule for Mobile-to-Mobile sessions.
 * - Portrait: sleek bottom pill
 * - Landscape: vertical right-edge translucent rail
 * - Adapts automatically between `MOBILE_CONTROL` (Android Host) and `MOBILE_ASSIST_VIEW` (iOS/WatchOnly)
 */
@Composable
fun MobileNavCapsuleBar(
    controller: RemoteSessionController,
    isLandscape: Boolean,
    micActive: Boolean,
    onToggleMic: () -> Unit,
    onOpenDrawer: () -> Unit,
    onOpenFiles: () -> Unit,
    onClearAnnotations: () -> Unit,
    onUserActivity: () -> Unit,
    modifier: Modifier = Modifier,
) {
    val isAssistView = controller.targetProfile == RemoteTargetProfile.MOBILE_ASSIST_VIEW
    val highlightAssist = isAssistView || controller.isAssistSession

    if (controller.mobileNavCollapsed) {
        // Compact edge grabber pill when collapsed
        Surface(
            modifier = modifier
                .clip(CircleShape)
                .clickable {
                    onUserActivity()
                    controller.mobileNavCollapsed = false
                },
            shape = CircleShape,
            color = Color(0xCC151B28),
            border = androidx.compose.foundation.BorderStroke(1.dp, Color(0x44FFFFFF)),
            shadowElevation = 8.dp,
        ) {
            Row(
                modifier = Modifier.padding(horizontal = 12.dp, vertical = 8.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(5.dp),
            ) {
                Icon(
                    imageVector = if (isAssistView) Icons.Rounded.Draw else Icons.Rounded.Smartphone,
                    contentDescription = "展开导航",
                    tint = Color(0xFF4DA3FF),
                    modifier = Modifier.size(16.dp),
                )
                Text("导航", color = Color.White, fontSize = 11.5.sp, fontWeight = FontWeight.Medium)
            }
        }
        return
    }

    val capsuleBg = Color(0xD6141925)
    val capsuleBorder = Color(0x3DFFFFFF)

    val buttons: @Composable () -> Unit = {
        if (isAssistView) {
            NavCapsuleIcon(
                icon = Icons.Rounded.Draw,
                label = "标注",
                active = controller.annotateMode,
                accent = Color(0xFFFF6B57),
                onClick = {
                    onUserActivity()
                    controller.annotateMode = !controller.annotateMode
                },
            )
            if (controller.annotateMode) {
                NavCapsuleIcon(
                    icon = Icons.Rounded.DeleteSweep,
                    label = "清屏",
                    onClick = {
                        onUserActivity()
                        onClearAnnotations()
                    },
                )
            }
            NavCapsuleIcon(
                icon = if (micActive) Icons.Rounded.Mic else Icons.Rounded.MicOff,
                label = if (micActive) "通话中" else "语音",
                active = micActive,
                accent = Color(0xFF34C759),
                onClick = {
                    onUserActivity()
                    onToggleMic()
                },
            )
            NavCapsuleIcon(
                icon = Icons.Rounded.FolderOpen,
                label = "文件",
                onClick = {
                    onUserActivity()
                    onOpenFiles()
                },
            )
            NavCapsuleIcon(
                icon = Icons.Rounded.Tune,
                label = "更多",
                onClick = {
                    onUserActivity()
                    onOpenDrawer()
                },
            )
            NavCapsuleIcon(
                icon = Icons.Rounded.KeyboardArrowDown,
                label = "收起",
                onClick = {
                    onUserActivity()
                    controller.mobileNavCollapsed = true
                },
            )
        } else {
            NavCapsuleIcon(
                icon = Icons.Rounded.ArrowBackIosNew,
                label = "返回",
                onClick = {
                    onUserActivity()
                    MobileWireCodec.sendMobileAction(controller.nativeClient, "nav_back")
                },
            )
            NavCapsuleIcon(
                icon = Icons.Rounded.RadioButtonUnchecked,
                label = "主页",
                onClick = {
                    onUserActivity()
                    MobileWireCodec.sendMobileAction(controller.nativeClient, "nav_home")
                },
            )
            NavCapsuleIcon(
                icon = Icons.Rounded.CropSquare,
                label = "多任务",
                onClick = {
                    onUserActivity()
                    MobileWireCodec.sendMobileAction(controller.nativeClient, "nav_recents")
                },
            )
            NavCapsuleIcon(
                icon = Icons.Rounded.Notifications,
                label = "通知栏",
                onClick = {
                    onUserActivity()
                    MobileWireCodec.sendMobileAction(controller.nativeClient, "notifications")
                },
            )
            NavCapsuleIcon(
                icon = Icons.Rounded.Keyboard,
                label = "输入",
                active = controller.mobileTextBarOpen,
                onClick = {
                    onUserActivity()
                    controller.mobileTextBarOpen = !controller.mobileTextBarOpen
                },
            )
            if (highlightAssist) {
                NavCapsuleIcon(
                    icon = if (micActive) Icons.Rounded.Mic else Icons.Rounded.MicOff,
                    label = "语音",
                    active = micActive,
                    accent = Color(0xFF34C759),
                    onClick = {
                        onUserActivity()
                        onToggleMic()
                    },
                )
                NavCapsuleIcon(
                    icon = Icons.Rounded.Draw,
                    label = "标注",
                    active = controller.annotateMode,
                    accent = Color(0xFFFF6B57),
                    onClick = {
                        onUserActivity()
                        controller.annotateMode = !controller.annotateMode
                    },
                )
            }
            NavCapsuleIcon(
                icon = Icons.Rounded.Tune,
                label = "更多",
                onClick = {
                    onUserActivity()
                    onOpenDrawer()
                },
            )
            NavCapsuleIcon(
                icon = if (isLandscape) Icons.Rounded.KeyboardArrowRight else Icons.Rounded.KeyboardArrowDown,
                label = "收起",
                onClick = {
                    onUserActivity()
                    controller.mobileNavCollapsed = true
                },
            )
        }
    }

    Surface(
        modifier = modifier,
        shape = RoundedCornerShape(26.dp),
        color = capsuleBg,
        border = androidx.compose.foundation.BorderStroke(1.dp, capsuleBorder),
        shadowElevation = 12.dp,
    ) {
        if (isLandscape) {
            Column(
                modifier = Modifier.padding(horizontal = 6.dp, vertical = 10.dp),
                horizontalAlignment = Alignment.CenterHorizontally,
                verticalArrangement = Arrangement.spacedBy(6.dp),
            ) {
                buttons()
            }
        } else {
            Row(
                modifier = Modifier.padding(horizontal = 10.dp, vertical = 7.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(4.dp),
            ) {
                buttons()
            }
        }
    }
}

@Composable
private fun NavCapsuleIcon(
    icon: ImageVector,
    label: String,
    active: Boolean = false,
    accent: Color = Color(0xFF3B8BFF),
    onClick: () -> Unit,
) {
    val bg = if (active) accent.copy(alpha = 0.24f) else Color.Transparent
    val fg = if (active) accent else Color(0xFFEAF0FB)
    Column(
        modifier = Modifier
            .clip(RoundedCornerShape(14.dp))
            .background(bg)
            .clickable(onClick = onClick)
            .padding(horizontal = 7.dp, vertical = 5.dp),
        horizontalAlignment = Alignment.CenterHorizontally,
    ) {
        Icon(imageVector = icon, contentDescription = label, tint = fg, modifier = Modifier.size(18.dp))
        Text(text = label, color = fg.copy(alpha = 0.92f), fontSize = 9.5.sp, maxLines = 1)
    }
}

/**
 * Lightweight native-IME text passthrough bar for Mobile-to-Mobile typing (replaces bulky PC keyboard).
 */
@Composable
fun MobileInlineTextBar(
    controller: RemoteSessionController,
    onDismiss: () -> Unit,
    modifier: Modifier = Modifier,
) {
    var draft by remember { mutableStateOf("") }

    fun sendDraft() {
        val text = draft
        if (text.isNotEmpty()) {
            controller.nativeClient.sendText(text)
            draft = ""
        }
    }

    Surface(
        modifier = modifier
            .fillMaxWidth()
            .imePadding()
            .padding(horizontal = 12.dp, vertical = 8.dp),
        shape = RoundedCornerShape(18.dp),
        color = Color(0xEB151B28),
        border = androidx.compose.foundation.BorderStroke(1.dp, Color(0x38FFFFFF)),
        shadowElevation = 12.dp,
    ) {
        Row(
            modifier = Modifier.padding(horizontal = 10.dp, vertical = 8.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            IconButton(
                onClick = { MobileWireCodec.sendMobileAction(controller.nativeClient, "key_backspace") },
                modifier = Modifier.size(34.dp),
            ) {
                Icon(Icons.Rounded.Backspace, contentDescription = "退格", tint = Color(0xFFD0D9EA), modifier = Modifier.size(18.dp))
            }
            OutlinedTextField(
                value = draft,
                onValueChange = { draft = it },
                placeholder = { Text("输入文字直接发送到对方手机…", color = Color(0x88FFFFFF), fontSize = 13.sp) },
                singleLine = true,
                keyboardOptions = KeyboardOptions(imeAction = ImeAction.Send),
                keyboardActions = KeyboardActions(onSend = { sendDraft() }),
                colors = OutlinedTextFieldDefaults.colors(
                    focusedTextColor = Color.White,
                    unfocusedTextColor = Color.White,
                    focusedBorderColor = Color(0xFF3B8BFF),
                    unfocusedBorderColor = Color(0x33FFFFFF),
                    focusedContainerColor = Color(0x44000000),
                    unfocusedContainerColor = Color(0x33000000),
                ),
                shape = RoundedCornerShape(12.dp),
                modifier = Modifier.weight(1f),
            )
            Button(
                onClick = { sendDraft() },
                enabled = draft.isNotEmpty(),
                shape = RoundedCornerShape(12.dp),
                contentPadding = PaddingValues(horizontal = 14.dp, vertical = 8.dp),
                colors = ButtonDefaults.buttonColors(containerColor = Color(0xFF2F80FF)),
            ) {
                Text("发送", fontSize = 13.sp, fontWeight = FontWeight.SemiBold)
            }
            IconButton(onClick = onDismiss, modifier = Modifier.size(32.dp)) {
                Icon(Icons.Rounded.Close, contentDescription = "关闭", tint = Color(0xAAFFFFFF), modifier = Modifier.size(18.dp))
            }
        }
    }
}

/**
 * Compact top status pill showing target phone name, latency/route, WatchOnly indicator, and local-zoom banner.
 */
@Composable
fun MobileRemoteTopHud(
    targetName: String,
    controller: RemoteSessionController,
    onExitLocalZoom: () -> Unit,
    onOpenDrawer: () -> Unit,
    onExit: () -> Unit,
    modifier: Modifier = Modifier,
) {
    val isAssistView = controller.targetProfile == RemoteTargetProfile.MOBILE_ASSIST_VIEW
    val rtt = controller.telemetry.rttMs.toInt()
    val route = controller.telemetry.routeName

    Column(
        modifier = modifier.fillMaxWidth().padding(horizontal = 12.dp, vertical = 6.dp),
        horizontalAlignment = Alignment.CenterHorizontally,
        verticalArrangement = Arrangement.spacedBy(6.dp),
    ) {
        Surface(
            shape = CircleShape,
            color = Color(0xB8111622),
            border = androidx.compose.foundation.BorderStroke(1.dp, Color(0x30FFFFFF)),
        ) {
            Row(
                modifier = Modifier.padding(horizontal = 12.dp, vertical = 6.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                Box(
                    Modifier
                        .size(7.dp)
                        .clip(CircleShape)
                        .background(if (rtt in 1..85) Color(0xFF34C759) else Color(0xFFFFB020)),
                )
                Text(
                    text = targetName,
                    color = Color.White,
                    fontSize = 12.sp,
                    fontWeight = FontWeight.SemiBold,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                    modifier = Modifier.widthIn(max = 120.dp),
                )
                Text(
                    text = if (rtt > 0) "${rtt}ms · $route" else route,
                    color = Color(0xBBDAE5F8),
                    fontSize = 11.sp,
                )
                if (isAssistView) {
                    Text(
                        text = "观看协作",
                        color = Color(0xFF7AC0FF),
                        fontSize = 10.5.sp,
                        fontWeight = FontWeight.SemiBold,
                        modifier = Modifier
                            .clip(CircleShape)
                            .background(Color(0x333B8BFF))
                            .padding(horizontal = 7.dp, vertical = 2.dp),
                    )
                }
                Icon(
                    imageVector = Icons.Rounded.MoreHoriz,
                    contentDescription = "菜单",
                    tint = Color.White,
                    modifier = Modifier.size(18.dp).clickable(onClick = onOpenDrawer),
                )
                Icon(
                    imageVector = Icons.Rounded.PowerSettingsNew,
                    contentDescription = "断开",
                    tint = Color(0xFFFF6B57),
                    modifier = Modifier.size(17.dp).clickable(onClick = onExit),
                )
            }
        }

        if (controller.mobileLocalZoomMode) {
            Surface(
                shape = CircleShape,
                color = Color(0xDE1D4ED8),
                modifier = Modifier.clickable(onClick = onExitLocalZoom),
            ) {
                Row(
                    modifier = Modifier.padding(horizontal = 12.dp, vertical = 5.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(6.dp),
                ) {
                    Icon(Icons.Rounded.ZoomIn, contentDescription = null, tint = Color.White, modifier = Modifier.size(14.dp))
                    Text("局部放大视角已开启 · 双指缩放本地画面 · 点此恢复直触", color = Color.White, fontSize = 11.sp)
                }
            }
        }
    }
}

/**
 * Friendly frosted privacy banner shown when the hosted phone taps "暂停画面" or opens a FLAG_SECURE bank/password page.
 */
@Composable
fun MobilePrivacyStatusOverlay(
    privacyPaused: Boolean,
    secureBlocked: Boolean,
    modifier: Modifier = Modifier,
) {
    AnimatedVisibility(
        visible = privacyPaused || secureBlocked,
        enter = fadeIn(),
        exit = fadeOut(),
        modifier = modifier,
    ) {
        Box(
            modifier = Modifier
                .fillMaxSize()
                .background(Color(0xD90E131F)),
            contentAlignment = Alignment.Center,
        ) {
            Surface(
                shape = RoundedCornerShape(22.dp),
                color = Color(0xFF1A2233),
                border = androidx.compose.foundation.BorderStroke(1.dp, Color(0x33FFFFFF)),
                modifier = Modifier.padding(horizontal = 28.dp),
            ) {
                Column(
                    modifier = Modifier.padding(horizontal = 24.dp, vertical = 22.dp),
                    horizontalAlignment = Alignment.CenterHorizontally,
                    verticalArrangement = Arrangement.spacedBy(10.dp),
                ) {
                    Icon(
                        imageVector = if (privacyPaused) Icons.Rounded.VisibilityOff else Icons.Rounded.VerifiedUser,
                        contentDescription = null,
                        tint = Color(0xFFFFD166),
                        modifier = Modifier.size(34.dp),
                    )
                    Text(
                        text = if (privacyPaused) "对方已暂时隐藏屏幕" else "对方正在隐私安全界面",
                        color = Color.White,
                        fontSize = 16.sp,
                        fontWeight = FontWeight.Bold,
                    )
                    Text(
                        text = if (privacyPaused) {
                            "被控手机主动开启了隐私遮罩，待对方点击恢复后画面将自动继续。"
                        } else {
                            "系统已自动保护密码/支付等敏感页面，待对方离开该界面后画面自动恢复。"
                        },
                        color = Color(0xB8D6E1F5),
                        fontSize = 13.sp,
                    )
                }
            }
        }
    }
}

/**
 * Target-Adaptive Mobile Action Sheet (replaces PC-heavy RemoteActionDrawerHost when controlling a phone).
 * Cleanly hides all PC-only controls (virtual display, task manager, shutdown/reboot, keymap, mouse orbs).
 */
@Composable
fun MobileRemoteActionSheet(
    controller: RemoteSessionController,
    micActive: Boolean,
    onToggleSound: () -> Unit,
    onToggleMic: () -> Unit,
    onOpenFiles: () -> Unit,
    onResetLocalZoom: () -> Unit,
    onExitRemote: () -> Unit,
    onClose: () -> Unit,
    modifier: Modifier = Modifier,
) {
    val isControl = controller.targetProfile == RemoteTargetProfile.MOBILE_CONTROL

    Surface(
        modifier = modifier,
        color = RemoteColors.DrawerBg,
        shape = RoundedCornerShape(topStart = 22.dp, topEnd = 22.dp),
    ) {
        Column(
            modifier = Modifier
                .fillMaxWidth()
                .verticalScroll(rememberScrollState())
                .padding(horizontal = 18.dp, vertical = 14.dp),
            verticalArrangement = Arrangement.spacedBy(14.dp),
        ) {
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.SpaceBetween,
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Text(
                    text = if (isControl) "手机远控设置" else "协助观看设置",
                    color = Color.White,
                    fontSize = 16.5.sp,
                    fontWeight = FontWeight.Bold,
                )
                IconButton(onClick = onClose, modifier = Modifier.size(32.dp)) {
                    Icon(Icons.Rounded.Close, contentDescription = "关闭", tint = Color(0xAAFFFFFF))
                }
            }

            // Quick Action Tiles
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                MobileSheetTile(
                    icon = if (controller.soundEnabled) Icons.Rounded.VolumeUp else Icons.Rounded.VolumeOff,
                    label = if (controller.soundEnabled) "声音开" else "已静音",
                    active = controller.soundEnabled,
                    onClick = onToggleSound,
                    modifier = Modifier.weight(1f),
                )
                MobileSheetTile(
                    icon = if (micActive) Icons.Rounded.Mic else Icons.Rounded.MicOff,
                    label = if (micActive) "通话中" else "语音对讲",
                    active = micActive,
                    onClick = onToggleMic,
                    modifier = Modifier.weight(1f),
                )
                MobileSheetTile(
                    icon = Icons.Rounded.Draw,
                    label = if (controller.annotateMode) "退出标注" else "画笔标注",
                    active = controller.annotateMode,
                    onClick = {
                        controller.annotateMode = !controller.annotateMode
                        onClose()
                    },
                    modifier = Modifier.weight(1f),
                )
                MobileSheetTile(
                    icon = Icons.Rounded.ZoomIn,
                    label = if (controller.mobileLocalZoomMode) "恢复直触" else "局部放大",
                    active = controller.mobileLocalZoomMode,
                    onClick = {
                        controller.mobileLocalZoomMode = !controller.mobileLocalZoomMode
                        if (!controller.mobileLocalZoomMode) onResetLocalZoom()
                        onClose()
                    },
                    modifier = Modifier.weight(1f),
                )
            }

            // Mobile-only hardware/system shortcuts (Android Host only)
            if (isControl) {
                Text("手机快捷按键", color = Color(0x99FFFFFF), fontSize = 12.sp, fontWeight = FontWeight.Medium)
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    MobileSheetTile(
                        icon = Icons.Rounded.VolumeUp,
                        label = "音量+",
                        active = false,
                        onClick = { MobileWireCodec.sendMobileAction(controller.nativeClient, "vol_up") },
                        modifier = Modifier.weight(1f),
                    )
                    MobileSheetTile(
                        icon = Icons.Rounded.VolumeDown,
                        label = "音量-",
                        active = false,
                        onClick = { MobileWireCodec.sendMobileAction(controller.nativeClient, "vol_down") },
                        modifier = Modifier.weight(1f),
                    )
                    MobileSheetTile(
                        icon = Icons.Rounded.Screenshot,
                        label = "截屏",
                        active = false,
                        onClick = {
                            MobileWireCodec.sendMobileAction(controller.nativeClient, "screenshot")
                            onClose()
                        },
                        modifier = Modifier.weight(1f),
                    )
                    MobileSheetTile(
                        icon = Icons.Rounded.Lock,
                        label = "锁屏",
                        active = false,
                        onClick = {
                            MobileWireCodec.sendMobileAction(controller.nativeClient, "lock")
                            onClose()
                        },
                        modifier = Modifier.weight(1f),
                    )
                }
            }

            // Orientation follow selector
            Text("画面方向", color = Color(0x99FFFFFF), fontSize = 12.sp, fontWeight = FontWeight.Medium)
            Row(modifier = Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                MobileOrientationLock.entries.forEach { mode ->
                    val selected = controller.mobileOrientationLock == mode
                    Surface(
                        modifier = Modifier
                            .weight(1f)
                            .clip(RoundedCornerShape(12.dp))
                            .clickable { controller.mobileOrientationLock = mode },
                        color = if (selected) Color(0x383B8BFF) else Color(0x18FFFFFF),
                        border = androidx.compose.foundation.BorderStroke(
                            1.dp,
                            if (selected) Color(0xFF3B8BFF) else Color(0x22FFFFFF),
                        ),
                        shape = RoundedCornerShape(12.dp),
                    ) {
                        Box(
                            modifier = Modifier.padding(vertical = 9.dp),
                            contentAlignment = Alignment.Center,
                        ) {
                            Text(
                                text = mode.label,
                                color = if (selected) Color(0xFF7AC0FF) else Color(0xDDFFFFFF),
                                fontSize = 11.5.sp,
                                fontWeight = if (selected) FontWeight.SemiBold else FontWeight.Normal,
                            )
                        }
                    }
                }
            }

            // Gesture & Utility switches
            if (isControl) {
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    horizontalArrangement = Arrangement.SpaceBetween,
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    Column(modifier = Modifier.weight(1f)) {
                        Text("双指快捷导航手势", color = Color.White, fontSize = 13.5.sp, fontWeight = FontWeight.Medium)
                        Text("双指左滑返回 · 双指上滑主页 · 双指下滑通知栏", color = Color(0x88FFFFFF), fontSize = 11.5.sp)
                    }
                    Switch(
                        checked = controller.mobileTwoFingerNav,
                        onCheckedChange = { controller.mobileTwoFingerNav = it },
                    )
                }
            }

            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.spacedBy(10.dp),
            ) {
                OutlinedButton(
                    onClick = {
                        onClose()
                        onOpenFiles()
                    },
                    shape = RoundedCornerShape(14.dp),
                    modifier = Modifier.weight(1f),
                ) {
                    Icon(Icons.Rounded.FolderOpen, contentDescription = null, modifier = Modifier.size(16.dp))
                    Spacer(Modifier.width(6.dp))
                    Text("文件互传", fontSize = 13.sp)
                }
                Button(
                    onClick = {
                        onClose()
                        onExitRemote()
                    },
                    colors = ButtonDefaults.buttonColors(containerColor = Color(0xFFE53935)),
                    shape = RoundedCornerShape(14.dp),
                    modifier = Modifier.weight(1f),
                ) {
                    Icon(Icons.Rounded.PowerSettingsNew, contentDescription = null, modifier = Modifier.size(16.dp))
                    Spacer(Modifier.width(6.dp))
                    Text("断开连接", fontSize = 13.sp, fontWeight = FontWeight.SemiBold)
                }
            }
            Spacer(Modifier.height(6.dp))
        }
    }
}

@Composable
private fun MobileSheetTile(
    icon: ImageVector,
    label: String,
    active: Boolean,
    onClick: () -> Unit,
    modifier: Modifier = Modifier,
) {
    Surface(
        modifier = modifier
            .clip(RoundedCornerShape(14.dp))
            .clickable(onClick = onClick),
        color = if (active) Color(0x333B8BFF) else Color(0x18FFFFFF),
        border = androidx.compose.foundation.BorderStroke(
            1.dp,
            if (active) Color(0xAA3B8BFF) else Color(0x20FFFFFF),
        ),
        shape = RoundedCornerShape(14.dp),
    ) {
        Column(
            modifier = Modifier.padding(vertical = 10.dp, horizontal = 4.dp),
            horizontalAlignment = Alignment.CenterHorizontally,
            verticalArrangement = Arrangement.spacedBy(4.dp),
        ) {
            Icon(
                imageVector = icon,
                contentDescription = label,
                tint = if (active) Color(0xFF7AC0FF) else Color(0xFFE8EFFB),
                modifier = Modifier.size(20.dp),
            )
            Text(
                text = label,
                color = if (active) Color(0xFF9CD0FF) else Color(0xDDE8EFFB),
                fontSize = 11.sp,
                maxLines = 1,
            )
        }
    }
}
