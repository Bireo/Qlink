package io.qlink.viewer.remote

import android.content.Context
import android.os.Build
import android.os.VibrationEffect
import android.os.Vibrator
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.interaction.MutableInteractionSource
import androidx.compose.foundation.gestures.awaitEachGesture
import androidx.compose.foundation.gestures.awaitFirstDown
import androidx.compose.foundation.gestures.detectDragGestures
import androidx.compose.foundation.gestures.detectTapGestures
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.rounded.*
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.alpha
import androidx.compose.ui.draw.clip
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.IntOffset
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import org.json.JSONArray
import org.json.JSONObject
import kotlin.math.PI
import kotlin.math.atan2
import kotlin.math.cos
import kotlin.math.hypot
import kotlin.math.roundToInt
import kotlin.math.sin

enum class KeymapWidgetType { SINGLE_KEY, COMBO_KEY, RADIAL_WHEEL, MOUSE_BUTTON, SCROLL_WHEEL, KEYBOARD_TRIGGER }
enum class Camera3DTriggerMode(val label: String) {
    FOLLOW_MOUSE("跟随鼠标移动"),
    HOLD_LEFT("左键按住拖拽"),
    HOLD_RIGHT("右键按住拖拽"),
    HOLD_MIDDLE("中键按住拖拽"),
}
enum class Camera3DZone(val label: String) { FULLSCREEN("全屏"), RIGHT_HALF("右半屏") }

data class RadialSectorItem(
    val label: String,
    val vks: List<Int>,
)

data class KeymapWidget(
    val id: String,
    val type: KeymapWidgetType,
    val label: String,
    val xNorm: Float, // Landscape 0..1
    val yNorm: Float, // Landscape 0..1
    val sizeDp: Float = 54f,
    val vks: List<Int> = emptyList(),
    val mouseButton: Int = 1, // 1=left, 2=right, 3=middle
    val sectors: List<RadialSectorItem> = emptyList(),
    val portraitXNorm: Float? = null, // Independent Portrait 0..1 (Req 7)
    val portraitYNorm: Float? = null,
) {
    fun posX(isLandscape: Boolean): Float = if (isLandscape) xNorm else (portraitXNorm ?: xNorm.coerceIn(0.10f, 0.90f))
    fun posY(isLandscape: Boolean): Float = if (isLandscape) yNorm else (portraitYNorm ?: yNorm.coerceIn(0.14f, 0.86f))
    fun withPosition(nx: Float, ny: Float, isLandscape: Boolean): KeymapWidget {
        val cx = nx.coerceIn(0.06f, 0.94f)
        val cy = ny.coerceIn(0.12f, 0.90f)
        return if (isLandscape) copy(xNorm = cx, yNorm = cy) else copy(portraitXNorm = cx, portraitYNorm = cy)
    }
}

data class Camera3DConfig(
    val enabled: Boolean = false,
    val triggerMode: Camera3DTriggerMode = Camera3DTriggerMode.FOLLOW_MOUSE,
    val zone: Camera3DZone = Camera3DZone.FULLSCREEN,
    val sensitivityX: Float = 1.0f,
    val sensitivityY: Float = 1.0f,
    val autoHideVirtualKeys: Boolean = false,
    val disableGameCanvasClick: Boolean = false,
)

data class KeymapProfile(
    val id: String,
    val name: String,
    val widgets: List<KeymapWidget>,
    val camera3D: Camera3DConfig = Camera3DConfig(),
)

/**
 * Modular Keymap Store with built-in `codex` (matches video!) and `FPS 通用` profiles + JSON persistence.
 */
class KeymapProfileStore(context: Context) {
    private val prefs = context.getSharedPreferences("qlink_keymap_profiles_v1", Context.MODE_PRIVATE)
    val profiles = mutableStateListOf<KeymapProfile>()
    var activeProfileId by mutableStateOf("codex")

    init {
        load()
    }

    val activeProfile: KeymapProfile
        get() = profiles.firstOrNull { it.id == activeProfileId } ?: profiles.first()

    fun saveProfile(updated: KeymapProfile) {
        val idx = profiles.indexOfFirst { it.id == updated.id }
        if (idx >= 0) profiles[idx] = updated else profiles.add(updated)
        activeProfileId = updated.id
        persist()
    }

    fun selectProfile(id: String) {
        if (profiles.any { it.id == id }) {
            activeProfileId = id
            persist()
        }
    }

    private fun load() {
        profiles.clear()
        val raw = prefs.getString("profiles_json", null)
        if (!raw.isNullOrBlank()) {
            runCatching {
                val arr = JSONArray(raw)
                for (i in 0 until arr.length()) {
                    profiles.add(decodeProfile(arr.getJSONObject(i)))
                }
            }
        }
        if (profiles.isEmpty()) {
            profiles.addAll(defaultProfiles())
        }
        activeProfileId = prefs.getString("active_id", profiles.first().id) ?: profiles.first().id
    }

    private fun persist() {
        val arr = JSONArray()
        profiles.forEach { arr.put(encodeProfile(it)) }
        prefs.edit()
            .putString("profiles_json", arr.toString())
            .putString("active_id", activeProfileId)
            .apply()
    }

    companion object {
        fun defaultProfiles(): List<KeymapProfile> = listOf(
            KeymapProfile(
                id = "codex",
                name = "codex",
                widgets = listOf(
                    KeymapWidget(
                        id = "wheel_edit",
                        type = KeymapWidgetType.RADIAL_WHEEL,
                        label = "效率轮盘",
                        xNorm = 0.19f,
                        yNorm = 0.41f,
                        sizeDp = 156f,
                        sectors = listOf(
                            RadialSectorItem("复制", listOf(0x11, 0x43)),
                            RadialSectorItem("全选", listOf(0x11, 0x41)),
                            RadialSectorItem("截屏", listOf(0x5B, 0x10, 0x53)),
                            RadialSectorItem("撤回", listOf(0x11, 0x5A)),
                            RadialSectorItem("粘贴", listOf(0x11, 0x56)),
                        ),
                    ),
                    KeymapWidget(
                        id = "wheel_confirm",
                        type = KeymapWidgetType.RADIAL_WHEEL,
                        label = "确认轮盘",
                        xNorm = 0.17f,
                        yNorm = 0.68f,
                        sizeDp = 122f,
                        sectors = listOf(
                            RadialSectorItem("Enter", listOf(0x0D)),
                            RadialSectorItem("Esc", listOf(0x1B)),
                        ),
                    ),
                    KeymapWidget("m_left", KeymapWidgetType.MOUSE_BUTTON, "左键", 0.35f, 0.80f, 54f, mouseButton = 1),
                    KeymapWidget("m_mid", KeymapWidgetType.MOUSE_BUTTON, "中键", 0.43f, 0.80f, 54f, mouseButton = 3),
                    KeymapWidget("m_right", KeymapWidgetType.MOUSE_BUTTON, "右键", 0.55f, 0.82f, 54f, mouseButton = 2),
                    KeymapWidget("k_back", KeymapWidgetType.SINGLE_KEY, "Back", 0.79f, 0.32f, 54f, vks = listOf(0x08)),
                    KeymapWidget("k_kb", KeymapWidgetType.KEYBOARD_TRIGGER, "键盘", 0.86f, 0.32f, 54f),
                    KeymapWidget("k_scroll", KeymapWidgetType.SCROLL_WHEEL, "滚轮", 0.84f, 0.54f, 64f),
                ),
                camera3D = Camera3DConfig(enabled = false),
            ),
            KeymapProfile(
                id = "fps_default",
                name = "FPS / 3D 通用",
                widgets = listOf(
                    KeymapWidget("w", KeymapWidgetType.SINGLE_KEY, "W", 0.16f, 0.56f, 50f, vks = listOf(0x57)),
                    KeymapWidget("a", KeymapWidgetType.SINGLE_KEY, "A", 0.09f, 0.68f, 50f, vks = listOf(0x41)),
                    KeymapWidget("s", KeymapWidgetType.SINGLE_KEY, "S", 0.16f, 0.80f, 50f, vks = listOf(0x53)),
                    KeymapWidget("d", KeymapWidgetType.SINGLE_KEY, "D", 0.23f, 0.68f, 50f, vks = listOf(0x44)),
                    KeymapWidget("space", KeymapWidgetType.SINGLE_KEY, "跳", 0.86f, 0.74f, 58f, vks = listOf(0x20)),
                    KeymapWidget("shift", KeymapWidgetType.SINGLE_KEY, "跑", 0.78f, 0.80f, 50f, vks = listOf(0x10)),
                    KeymapWidget("fire", KeymapWidgetType.MOUSE_BUTTON, "开火", 0.84f, 0.54f, 58f, mouseButton = 1),
                    KeymapWidget("aim", KeymapWidgetType.MOUSE_BUTTON, "瞄准", 0.75f, 0.58f, 52f, mouseButton = 2),
                ),
                camera3D = Camera3DConfig(enabled = true, triggerMode = Camera3DTriggerMode.FOLLOW_MOUSE, zone = Camera3DZone.RIGHT_HALF),
            ),
        )

        private fun encodeProfile(p: KeymapProfile): JSONObject {
            val wArr = JSONArray()
            p.widgets.forEach { w ->
                val vArr = JSONArray().apply { w.vks.forEach { put(it) } }
                val sArr = JSONArray().apply {
                    w.sectors.forEach { s ->
                        put(JSONObject().apply {
                            put("label", s.label)
                            put("vks", JSONArray().apply { s.vks.forEach { put(it) } })
                        })
                    }
                }
                wArr.put(JSONObject().apply {
                    put("id", w.id)
                    put("type", w.type.name)
                    put("label", w.label)
                    put("x", w.xNorm.toDouble())
                    put("y", w.yNorm.toDouble())
                    if (w.portraitXNorm != null) put("px", w.portraitXNorm.toDouble())
                    if (w.portraitYNorm != null) put("py", w.portraitYNorm.toDouble())
                    put("size", w.sizeDp.toDouble())
                    put("vks", vArr)
                    put("mouse", w.mouseButton)
                    put("sectors", sArr)
                })
            }
            return JSONObject().apply {
                put("id", p.id)
                put("name", p.name)
                put("widgets", wArr)
                put("cam", JSONObject().apply {
                    put("enabled", p.camera3D.enabled)
                    put("mode", p.camera3D.triggerMode.name)
                    put("zone", p.camera3D.zone.name)
                    put("sx", p.camera3D.sensitivityX.toDouble())
                    put("sy", p.camera3D.sensitivityY.toDouble())
                    put("hide", p.camera3D.autoHideVirtualKeys)
                    put("noClick", p.camera3D.disableGameCanvasClick)
                })
            }
        }

        private fun decodeProfile(o: JSONObject): KeymapProfile {
            val widgets = mutableListOf<KeymapWidget>()
            val wArr = o.optJSONArray("widgets") ?: JSONArray()
            for (i in 0 until wArr.length()) {
                val wo = wArr.getJSONObject(i)
                val vks = mutableListOf<Int>()
                val vArr = wo.optJSONArray("vks") ?: JSONArray()
                for (j in 0 until vArr.length()) vks.add(vArr.getInt(j))
                val sectors = mutableListOf<RadialSectorItem>()
                val sArr = wo.optJSONArray("sectors") ?: JSONArray()
                for (j in 0 until sArr.length()) {
                    val so = sArr.getJSONObject(j)
                    val sv = mutableListOf<Int>()
                    val svArr = so.optJSONArray("vks") ?: JSONArray()
                    for (k in 0 until svArr.length()) sv.add(svArr.getInt(k))
                    sectors.add(RadialSectorItem(so.optString("label"), sv))
                }
                widgets.add(
                    KeymapWidget(
                        id = wo.optString("id", "w_$i"),
                        type = runCatching { KeymapWidgetType.valueOf(wo.optString("type")) }.getOrDefault(KeymapWidgetType.SINGLE_KEY),
                        label = wo.optString("label", "K"),
                        xNorm = wo.optDouble("x", 0.5).toFloat().coerceIn(0.05f, 0.95f),
                        yNorm = wo.optDouble("y", 0.5).toFloat().coerceIn(0.08f, 0.92f),
                        sizeDp = wo.optDouble("size", 54.0).toFloat().coerceIn(40f, 180f),
                        vks = vks,
                        mouseButton = wo.optInt("mouse", 1),
                        sectors = sectors,
                        portraitXNorm = if (wo.has("px")) wo.optDouble("px", 0.5).toFloat().coerceIn(0.05f, 0.95f) else null,
                        portraitYNorm = if (wo.has("py")) wo.optDouble("py", 0.5).toFloat().coerceIn(0.08f, 0.92f) else null,
                    )
                )
            }
            val camObj = o.optJSONObject("cam")
            val cam = if (camObj != null) {
                Camera3DConfig(
                    enabled = camObj.optBoolean("enabled", false),
                    triggerMode = runCatching { Camera3DTriggerMode.valueOf(camObj.optString("mode")) }.getOrDefault(Camera3DTriggerMode.FOLLOW_MOUSE),
                    zone = runCatching { Camera3DZone.valueOf(camObj.optString("zone")) }.getOrDefault(Camera3DZone.FULLSCREEN),
                    sensitivityX = camObj.optDouble("sx", 1.0).toFloat(),
                    sensitivityY = camObj.optDouble("sy", 1.0).toFloat(),
                    autoHideVirtualKeys = camObj.optBoolean("hide", false),
                    disableGameCanvasClick = camObj.optBoolean("noClick", false),
                )
            } else Camera3DConfig()
            return KeymapProfile(o.optString("id", "custom"), o.optString("name", "自定义"), widgets, cam)
        }
    }
}

private fun triggerLightHaptic(context: Context, enabled: Boolean) {
    if (!enabled) return
    val vib = context.getSystemService(Context.VIBRATOR_SERVICE) as? Vibrator ?: return
    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
        vib.vibrate(VibrationEffect.createOneShot(16L, 90))
    } else {
        @Suppress("DEPRECATION")
        vib.vibrate(16L)
    }
}

/**
 * Runtime virtual keymap overlay + 3D relative camera drag surface.
 */
@Composable
fun KeymapRuntimeOverlay(
    controller: RemoteSessionController,
    profile: KeymapProfile,
    onOpenKeyboard: () -> Unit,
    modifier: Modifier = Modifier,
) {
    val context = LocalContext.current
    BoxWithConstraints(modifier = modifier.fillMaxSize()) {
        val widthPx = constraints.maxWidth.toFloat().coerceAtLeast(1f)
        val heightPx = constraints.maxHeight.toFloat().coerceAtLeast(1f)

        // 3D Camera Control relative drag zone (Fullscreen or Right-half)
        if (profile.camera3D.enabled && !controller.viewOnly) {
            val cam = profile.camera3D
            Box(
                modifier = Modifier
                    .fillMaxHeight()
                    .fillMaxWidth(if (cam.zone == Camera3DZone.RIGHT_HALF) 0.5f else 1f)
                    .align(Alignment.CenterEnd)
                    .pointerInput(cam, controller.cameraSensitivity) {
                        var holdBtn = 0
                        detectDragGestures(
                            onDragStart = {
                                holdBtn = when (cam.triggerMode) {
                                    Camera3DTriggerMode.HOLD_LEFT -> 1
                                    Camera3DTriggerMode.HOLD_RIGHT -> 2
                                    Camera3DTriggerMode.HOLD_MIDDLE -> 3
                                    Camera3DTriggerMode.FOLLOW_MOUSE -> 0
                                }
                                if (holdBtn > 0) controller.nativeClient.sendMouseButton(holdBtn, true)
                            },
                            onDragEnd = {
                                if (holdBtn > 0) controller.nativeClient.sendMouseButton(holdBtn, false)
                                holdBtn = 0
                            },
                            onDragCancel = {
                                if (holdBtn > 0) controller.nativeClient.sendMouseButton(holdBtn, false)
                                holdBtn = 0
                            },
                            onDrag = { change, dragAmount ->
                                change.consume()
                                val dx = (dragAmount.x * cam.sensitivityX * controller.cameraSensitivity * 1.4f).roundToInt()
                                val dy = (dragAmount.y * cam.sensitivityY * controller.cameraSensitivity * 1.4f).roundToInt()
                                if (dx != 0 || dy != 0) {
                                    controller.nativeClient.sendMouseRel(dx, dy)
                                }
                            },
                        )
                    }
            )
        }

        // Virtual key widgets with independent Portrait/Landscape coordinates (Req 7)
        val isLandscapeLayout = widthPx > heightPx
        var keysHidden by remember { mutableStateOf(false) }

        if (!keysHidden) {
            profile.widgets.forEach { w ->
                val scaledSize = (w.sizeDp * controller.keymapScale).dp
                val xPx = (w.posX(isLandscapeLayout) * widthPx).roundToInt()
                val yPx = (w.posY(isLandscapeLayout) * heightPx).roundToInt()
                Box(
                    modifier = Modifier
                        .offset {
                            val sizePx = scaledSize.toPx()
                            IntOffset(
                                x = (xPx - (sizePx / 2f).roundToInt()).coerceIn(0, (widthPx - sizePx).roundToInt().coerceAtLeast(0)),
                                y = (yPx - (sizePx / 2f).roundToInt()).coerceIn(0, (heightPx - sizePx).roundToInt().coerceAtLeast(0)),
                            )
                        }
                        .alpha(controller.keymapOpacity.coerceIn(0.25f, 1f)),
                ) {
                    KeymapWidgetRuntimeItem(
                        widget = w,
                        sizeDp = scaledSize.value,
                        onClickHaptic = { triggerLightHaptic(context, controller.keyClickHaptic) },
                        controller = controller,
                        onOpenKeyboard = onOpenKeyboard,
                    )
                }
            }
        }

        // Req 7: Quick Hide/Show keys toggle — ONLY eye icon, NO text!
        if (profile.camera3D.autoHideVirtualKeys) {
            Surface(
                onClick = { keysHidden = !keysHidden },
                shape = CircleShape,
                color = Color(0xB0000000),
                border = BorderStroke(0.8.dp, Color(0x28FFFFFF)),
                modifier = Modifier
                    .align(Alignment.TopEnd)
                    .padding(top = 8.dp, end = 10.dp)
                    .size(34.dp),
            ) {
                Box(contentAlignment = Alignment.Center) {
                    Icon(
                        if (keysHidden) Icons.Rounded.Visibility else Icons.Rounded.VisibilityOff,
                        contentDescription = if (keysHidden) "显示键位" else "隐藏键位",
                        tint = Color.White,
                        modifier = Modifier.size(16.dp),
                    )
                }
            }
        }
    }
}

@Composable
private fun KeymapWidgetRuntimeItem(
    widget: KeymapWidget,
    sizeDp: Float,
    onClickHaptic: () -> Unit,
    controller: RemoteSessionController,
    onOpenKeyboard: () -> Unit,
) {
    when (widget.type) {
        KeymapWidgetType.RADIAL_WHEEL -> {
            // Req 7: Collapsed compact circular button at rest; press & hold expands radial wheel,
            // drag selects wedge, release triggers action & collapses back to button!
            var expanded by remember { mutableStateOf(false) }
            var activeSector by remember { mutableIntStateOf(-1) }
            val compactDp = 46f

            Box(
                modifier = Modifier
                    .size(sizeDp.dp)
                    .pointerInput(widget, controller.viewOnly) {
                        awaitEachGesture {
                            val down = awaitFirstDown(requireUnconsumed = false)
                            if (controller.viewOnly) return@awaitEachGesture
                            val cx = size.width * 0.5f
                            val cy = size.height * 0.5f
                            val hitR = (compactDp * 0.65f) * density
                            if (kotlin.math.hypot(down.position.x - cx, down.position.y - cy) > hitR) {
                                return@awaitEachGesture
                            }
                            down.consume()
                            expanded = true
                            activeSector = -1
                            onClickHaptic()
                            try {
                                while (true) {
                                    val event = awaitPointerEvent()
                                    val pt = event.changes.firstOrNull { it.pressed } ?: break
                                    pt.consume()
                                    activeSector = hitRadialSector(pt.position, size.width.toFloat(), size.height.toFloat(), widget.sectors.size)
                                }
                            } finally {
                                val sec = widget.sectors.getOrNull(activeSector)
                                if (sec != null) {
                                    onClickHaptic()
                                    controller.sendChord(*sec.vks.toIntArray())
                                }
                                expanded = false
                                activeSector = -1
                            }
                        }
                    },
                contentAlignment = Alignment.Center,
            ) {
                if (expanded) {
                    RadialWheelGraphic(sectors = widget.sectors, highlightedIndex = activeSector, sizeDp = sizeDp)
                } else {
                    Surface(
                        shape = CircleShape,
                        color = Color(0xAA181B22),
                        border = BorderStroke(1.dp, Color(0x38FFFFFF)),
                        modifier = Modifier.size(compactDp.dp),
                    ) {
                        Column(
                            modifier = Modifier.fillMaxSize(),
                            horizontalAlignment = Alignment.CenterHorizontally,
                            verticalArrangement = Arrangement.Center,
                        ) {
                            Icon(
                                Icons.Rounded.Widgets,
                                contentDescription = widget.label,
                                tint = Color.White,
                                modifier = Modifier.size(16.dp),
                            )
                            Text(
                                text = widget.label.ifBlank { widget.sectors.firstOrNull()?.label ?: "轮盘" },
                                color = Color(0xDDFFFFFF),
                                fontSize = 8.5.sp,
                                maxLines = 1,
                            )
                        }
                    }
                }
            }
        }

        KeymapWidgetType.MOUSE_BUTTON -> {
            val zone = when (widget.mouseButton) {
                2 -> MouseHighlightZone.RIGHT
                3 -> MouseHighlightZone.MIDDLE
                else -> MouseHighlightZone.LEFT
            }
            var pressed by remember { mutableStateOf(false) }
            Surface(
                shape = CircleShape,
                color = if (pressed) RemoteColors.PrimaryBlue.copy(alpha = 0.72f) else Color(0xAA4A4E57),
                border = BorderStroke(1.2.dp, Color.White.copy(alpha = 0.55f)),
                modifier = Modifier
                    .size(sizeDp.dp)
                    .pointerInput(widget, controller.viewOnly) {
                        detectTapGestures(
                            onPress = {
                                if (controller.viewOnly) return@detectTapGestures
                                pressed = true
                                onClickHaptic()
                                controller.nativeClient.sendMouseButton(widget.mouseButton, true)
                                try {
                                    tryAwaitRelease()
                                } finally {
                                    controller.nativeClient.sendMouseButton(widget.mouseButton, false)
                                    pressed = false
                                }
                            }
                        )
                    },
            ) {
                Box(contentAlignment = Alignment.Center) {
                    SculptedMouseIcon(zone = zone, sizeDp = (sizeDp * 0.56f).dp)
                }
            }
        }

        KeymapWidgetType.SCROLL_WHEEL -> {
            // Req 6: Visible movable slider thumb inside vertical track (NO arrow buttons!)
            val density = LocalDensity.current
            val trackW = (sizeDp * 0.54f).coerceAtLeast(32f).dp
            val trackH = (sizeDp * 1.45f).coerceAtLeast(112f).dp
            val thumbH = (trackH.value * 0.36f).coerceAtLeast(38f).dp
            val maxTravelPx = with(density) { ((trackH - thumbH) * 0.5f - 4.dp).toPx() }
            var thumbY by remember { mutableFloatStateOf(0f) }

            Box(
                modifier = Modifier
                    .width(trackW)
                    .height(trackH)
                    .clip(RoundedCornerShape(10.dp))
                    .background(Color(0xD820232A))
                    .pointerInput(widget, controller.viewOnly) {
                        var accum = 0f
                        detectDragGestures(
                            onDragStart = { accum = 0f },
                            onDragEnd = { thumbY = 0f; accum = 0f },
                            onDragCancel = { thumbY = 0f; accum = 0f },
                        ) { change, drag ->
                            change.consume()
                            if (controller.viewOnly) return@detectDragGestures
                            thumbY = (thumbY + drag.y).coerceIn(-maxTravelPx, maxTravelPx)
                            accum += drag.y
                            if (kotlin.math.abs(accum) >= 12f) {
                                val step = if (accum > 0) -120 else 120
                                controller.nativeClient.sendMouseWheel(0, step)
                                accum = 0f
                            }
                        }
                    },
                contentAlignment = Alignment.Center,
            ) {
                Surface(
                    shape = RoundedCornerShape(7.dp),
                    color = Color(0xFFDCDEE4),
                    modifier = Modifier
                        .offset { IntOffset(0, thumbY.roundToInt()) }
                        .width((trackW.value - 6f).dp)
                        .height(thumbH),
                ) {
                    Column(
                        modifier = Modifier.fillMaxSize(),
                        horizontalAlignment = Alignment.CenterHorizontally,
                        verticalArrangement = Arrangement.SpaceEvenly,
                    ) {
                        Icon(Icons.Rounded.ArrowDropUp, contentDescription = null, tint = RemoteColors.PrimaryBlue, modifier = Modifier.size(14.dp))
                        Box(Modifier.size(5.dp).clip(CircleShape).background(RemoteColors.PrimaryBlue))
                        Icon(Icons.Rounded.ArrowDropDown, contentDescription = null, tint = RemoteColors.PrimaryBlue, modifier = Modifier.size(14.dp))
                    }
                }
            }
        }

        KeymapWidgetType.KEYBOARD_TRIGGER -> {
            Surface(
                onClick = { onClickHaptic(); onOpenKeyboard() },
                shape = CircleShape,
                color = Color(0xBB1E2026),
                border = BorderStroke(1.2.dp, Color.White.copy(alpha = 0.55f)),
                modifier = Modifier.size(sizeDp.dp),
            ) {
                Box(contentAlignment = Alignment.Center) {
                    Icon(Icons.Rounded.Keyboard, contentDescription = "键盘", tint = Color.White, modifier = Modifier.size((sizeDp * 0.45f).dp))
                }
            }
        }

        KeymapWidgetType.SINGLE_KEY, KeymapWidgetType.COMBO_KEY -> {
            var pressed by remember { mutableStateOf(false) }
            Surface(
                shape = CircleShape,
                color = if (pressed) RemoteColors.PrimaryBlue.copy(alpha = 0.85f) else Color(0xBB20232B),
                border = BorderStroke(1.2.dp, Color.White.copy(alpha = 0.55f)),
                modifier = Modifier
                    .size(sizeDp.dp)
                    .pointerInput(widget, controller.viewOnly) {
                        detectTapGestures(
                            onPress = {
                                if (controller.viewOnly) return@detectTapGestures
                                pressed = true
                                onClickHaptic()
                                widget.vks.forEach { controller.nativeClient.sendKey(it, 0, true) }
                                try {
                                    tryAwaitRelease()
                                } finally {
                                    widget.vks.reversed().forEach { controller.nativeClient.sendKey(it, 0, false) }
                                    pressed = false
                                }
                            }
                        )
                    },
            ) {
                Box(contentAlignment = Alignment.Center, modifier = Modifier.padding(4.dp)) {
                    Text(
                        text = widget.label,
                        color = Color.White,
                        fontSize = if (widget.label.length > 4) 10.sp else 12.5.sp,
                        fontWeight = FontWeight.SemiBold,
                        textAlign = TextAlign.Center,
                        maxLines = 2,
                    )
                }
            }
        }
    }
}

private fun hitRadialSector(pos: Offset, w: Float, h: Float, count: Int): Int {
    if (count <= 0) return -1
    val cx = w / 2f
    val cy = h / 2f
    val dx = pos.x - cx
    val dy = pos.y - cy
    val dist = hypot(dx, dy)
    if (dist < (minOf(w, h) * 0.18f)) return -1 // Center X cancel zone
    var deg = Math.toDegrees(atan2(dy.toDouble(), dx.toDouble())).toFloat() + 90f
    if (deg < 0f) deg += 360f
    val step = 360f / count
    return ((deg / step).toInt()).coerceIn(0, count - 1)
}

@Composable
private fun RadialWheelGraphic(
    sectors: List<RadialSectorItem>,
    highlightedIndex: Int,
    sizeDp: Float,
) {
    val count = sectors.size.coerceAtLeast(1)
    val sweep = 360f / count
    Box(modifier = Modifier.size(sizeDp.dp), contentAlignment = Alignment.Center) {
        Canvas(modifier = Modifier.fillMaxSize()) {
            val r = size.minDimension / 2f
            drawCircle(color = Color(0xBF12141A), radius = r)
            if (highlightedIndex in sectors.indices) {
                drawArc(
                    color = RemoteColors.PrimaryBlue.copy(alpha = 0.65f),
                    startAngle = -90f + highlightedIndex * sweep,
                    sweepAngle = sweep,
                    useCenter = true,
                )
            }
            for (i in 0 until count) {
                val rad = (-90f + i * sweep) * PI / 180.0
                drawLine(
                    color = Color.White.copy(alpha = 0.35f),
                    start = Offset(center.x + (r * 0.34f * cos(rad)).toFloat(), center.y + (r * 0.34f * sin(rad)).toFloat()),
                    end = Offset(center.x + (r * cos(rad)).toFloat(), center.y + (r * sin(rad)).toFloat()),
                    strokeWidth = 1.4f,
                )
            }
            drawCircle(color = Color.White.copy(alpha = 0.48f), radius = r, style = Stroke(1.6f))
            drawCircle(color = Color(0xE6181B22), radius = r * 0.33f)
            drawCircle(color = Color.White.copy(alpha = 0.55f), radius = r * 0.33f, style = Stroke(1.4f))
        }
        // Sector labels positioned radially
        sectors.forEachIndexed { idx, sec ->
            val midAngle = (-90f + (idx + 0.5f) * sweep) * PI / 180.0
            val labelR = sizeDp * 0.32f
            Text(
                text = sec.label,
                color = Color.White,
                fontSize = 11.5.sp,
                fontWeight = FontWeight.SemiBold,
                modifier = Modifier.offset(
                    x = (labelR * cos(midAngle)).dp,
                    y = (labelR * sin(midAngle)).dp,
                ),
            )
        }
        Icon(Icons.Rounded.Close, contentDescription = null, tint = Color.White, modifier = Modifier.size(16.dp))
    }
}

private enum class EditorSubModal { NONE, ADD_SINGLE, ADD_COMBO, CAMERA_3D }

/**
 * Full-screen Immersive Keymap Editor matching video:
 * Collapsible top bar + draggable widgets with X delete + Single/Combo/3D Camera subpages.
 */
@Composable
fun KeymapEditorScreen(
    store: KeymapProfileStore,
    onDismiss: () -> Unit,
) {
    val initial = store.activeProfile
    var profileName by remember(initial.id) { mutableStateOf(initial.name) }
    val draftWidgets = remember(initial.id) { mutableStateListOf<KeymapWidget>().apply { addAll(initial.widgets) } }
    var draftCam by remember(initial.id) { mutableStateOf(initial.camera3D) }
    var topBarCollapsed by remember { mutableStateOf(false) }
    var subModal by remember { mutableStateOf(EditorSubModal.NONE) }
    var renameDialog by remember { mutableStateOf(false) }
    var selectedWidgetId by remember { mutableStateOf<String?>(null) }
    var draggingWidgetId by remember { mutableStateOf<String?>(null) }

    BoxWithConstraints(
        modifier = Modifier
            .fillMaxSize()
            .background(Color(0x88000000))
            .clickable(
                interactionSource = remember { MutableInteractionSource() },
                indication = null,
            ) { selectedWidgetId = null },
    ) {
        val wPx = constraints.maxWidth.toFloat().coerceAtLeast(1f)
        val hPx = constraints.maxHeight.toFloat().coerceAtLeast(1f)
        val editorIsLandscape = wPx > hPx

        // Editable draggable widgets
        draftWidgets.forEach { w ->
            val sz = w.sizeDp.dp
            val isSelected = selectedWidgetId == w.id
            Box(
                modifier = Modifier
                    .offset {
                        IntOffset(
                            (w.posX(editorIsLandscape) * wPx - sz.toPx() / 2f).roundToInt(),
                            (w.posY(editorIsLandscape) * hPx - sz.toPx() / 2f).roundToInt(),
                        )
                    }
                    .clickable(
                        interactionSource = remember { MutableInteractionSource() },
                        indication = null,
                    ) { selectedWidgetId = w.id }
                    .pointerInput(w.id, editorIsLandscape) {
                        detectDragGestures(
                            onDragStart = {
                                selectedWidgetId = w.id
                                draggingWidgetId = w.id
                            },
                            onDragEnd = { draggingWidgetId = null },
                            onDragCancel = { draggingWidgetId = null },
                        ) { change, drag ->
                            change.consume()
                            val curIdx = draftWidgets.indexOfFirst { it.id == w.id }
                            if (curIdx < 0) return@detectDragGestures
                            val cur = draftWidgets[curIdx]
                            draftWidgets[curIdx] = cur.withPosition(
                                cur.posX(editorIsLandscape) + drag.x / wPx,
                                cur.posY(editorIsLandscape) + drag.y / hPx,
                                editorIsLandscape,
                            )
                        }
                    },
            ) {
                Box {
                    if (w.type == KeymapWidgetType.RADIAL_WHEEL) {
                        RadialWheelGraphic(w.sectors, -1, w.sizeDp)
                    } else {
                        Surface(
                            shape = CircleShape,
                            color = Color(0xCC242833),
                            border = BorderStroke(if (isSelected) 2.2.dp else 1.4.dp, if (isSelected) Color.White else RemoteColors.PrimaryBlue),
                            modifier = Modifier.size(sz),
                        ) {
                            Box(contentAlignment = Alignment.Center) {
                                Text(w.label, color = Color.White, fontSize = 11.5.sp, fontWeight = FontWeight.SemiBold, textAlign = TextAlign.Center)
                            }
                        }
                    }
                    if (isSelected) {
                        Surface(
                            onClick = {
                                draftWidgets.removeAll { it.id == w.id }
                                if (selectedWidgetId == w.id) selectedWidgetId = null
                            },
                            shape = CircleShape,
                            color = RemoteColors.DangerRed,
                            modifier = Modifier.size(20.dp).align(Alignment.TopEnd),
                        ) {
                            Box(contentAlignment = Alignment.Center) {
                                Icon(Icons.Rounded.Close, contentDescription = "删除", tint = Color.White, modifier = Modifier.size(13.dp))
                            }
                        }
                    }
                }
            }
        }

        // Item 1: Smart Auto-Dodge Selected Widget Property Inspector
        // Hides while dragging; docks at TOP if selected widget is near bottom, or BOTTOM if near top — NEVER blocks button adjustment!
        val selIdx = selectedWidgetId?.let { sid -> draftWidgets.indexOfFirst { it.id == sid } } ?: -1
        if (selIdx >= 0 && draggingWidgetId == null) {
            val selW = draftWidgets[selIdx]
            val dockAtTop = selW.posY(editorIsLandscape) > 0.52f
            val minSz = if (selW.type == KeymapWidgetType.RADIAL_WHEEL) 96f else 38f
            val maxSz = if (selW.type == KeymapWidgetType.RADIAL_WHEEL) 186f else 92f
            Surface(
                shape = RoundedCornerShape(18.dp),
                color = Color(0xEC1A1D25),
                border = BorderStroke(0.8.dp, RemoteColors.Divider),
                shadowElevation = 12.dp,
                modifier = Modifier
                    .align(if (dockAtTop) Alignment.TopCenter else Alignment.BottomCenter)
                    .then(
                        if (dockAtTop) {
                            Modifier.statusBarsPadding().padding(top = if (topBarCollapsed) 34.dp else 66.dp, start = 14.dp, end = 14.dp)
                        } else {
                            Modifier.navigationBarsPadding().padding(bottom = 12.dp, start = 14.dp, end = 14.dp)
                        }
                    )
                    .widthIn(max = 420.dp)
                    .fillMaxWidth(),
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
                            text = "已选中：${selW.label}",
                            color = Color.White,
                            fontSize = 12.5.sp,
                            fontWeight = FontWeight.Bold,
                            modifier = Modifier.weight(1f),
                            maxLines = 1,
                        )
                        Surface(
                            onClick = {
                                draftWidgets.removeAll { it.id == selW.id }
                                selectedWidgetId = null
                            },
                            shape = CircleShape,
                            color = RemoteColors.DangerRed,
                        ) {
                            Text("删除", color = Color.White, fontSize = 11.sp, fontWeight = FontWeight.SemiBold, modifier = Modifier.padding(horizontal = 10.dp, vertical = 4.dp))
                        }
                        Surface(
                            onClick = { selectedWidgetId = null },
                            shape = CircleShape,
                            color = RemoteColors.CardSurfaceAlt,
                            modifier = Modifier.size(24.dp),
                        ) {
                            Box(contentAlignment = Alignment.Center) {
                                Icon(Icons.Rounded.Close, contentDescription = "收起", tint = RemoteColors.TextSecondary, modifier = Modifier.size(14.dp))
                            }
                        }
                    }
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(10.dp),
                    ) {
                        Text("大小 ${selW.sizeDp.roundToInt()}", color = RemoteColors.TextSecondary, fontSize = 11.5.sp)
                        AppleCupertinoSlider(
                            value = selW.sizeDp.coerceIn(minSz, maxSz),
                            valueRange = minSz..maxSz,
                            onValueChange = { nv ->
                                val idxNow = draftWidgets.indexOfFirst { it.id == selW.id }
                                if (idxNow >= 0) {
                                    draftWidgets[idxNow] = draftWidgets[idxNow].copy(sizeDp = nv)
                                }
                            },
                            modifier = Modifier.weight(1f),
                        )
                    }
                }
            }
        }

        // Top immersive editor bar (collapsible via center chevron)
        Column(
            modifier = Modifier
                .align(Alignment.TopCenter)
                .fillMaxWidth()
                .statusBarsPadding(),
            horizontalAlignment = Alignment.CenterHorizontally,
        ) {
            if (!topBarCollapsed) {
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .background(Color(0xE614161C))
                        .horizontalScroll(rememberScrollState())
                        .padding(horizontal = 10.dp, vertical = 8.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(6.dp),
                ) {
                    Row(
                        modifier = Modifier.clickable { renameDialog = true }.padding(horizontal = 6.dp, vertical = 4.dp),
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        Text(profileName, color = Color.White, fontSize = 13.5.sp, fontWeight = FontWeight.SemiBold)
                        Spacer(Modifier.width(4.dp))
                        Icon(Icons.Rounded.Edit, contentDescription = "重命名", tint = RemoteColors.TextSecondary, modifier = Modifier.size(14.dp))
                    }
                    EditorTopChip("+ 单个按键") { subModal = EditorSubModal.ADD_SINGLE }
                    EditorTopChip("+ 组合键") { subModal = EditorSubModal.ADD_COMBO }
                    EditorTopChip("3D视角控制", highlighted = draftCam.enabled) { subModal = EditorSubModal.CAMERA_3D }
                    EditorTopChip("清空") { draftWidgets.clear() }
                    EditorTopChip("取消") { onDismiss() }
                    Surface(
                        onClick = {
                            store.saveProfile(
                                KeymapProfile(initial.id, profileName, draftWidgets.toList(), draftCam)
                            )
                            onDismiss()
                        },
                        shape = RoundedCornerShape(8.dp),
                        color = RemoteColors.PrimaryBlue,
                    ) {
                        Text("保存", color = Color.White, fontSize = 12.sp, fontWeight = FontWeight.SemiBold, modifier = Modifier.padding(horizontal = 12.dp, vertical = 6.dp))
                    }
                }
            }
            Surface(
                onClick = { topBarCollapsed = !topBarCollapsed },
                shape = RoundedCornerShape(bottomStart = 10.dp, bottomEnd = 10.dp),
                color = Color(0xD914161C),
            ) {
                Icon(
                    if (topBarCollapsed) Icons.Rounded.KeyboardArrowDown else Icons.Rounded.KeyboardArrowUp,
                    contentDescription = "折叠工具栏",
                    tint = Color.White,
                    modifier = Modifier.padding(horizontal = 16.dp, vertical = 2.dp).size(18.dp),
                )
            }
        }

        // Sub-modals: Single Key / Combo Key / 3D Camera Control
        when (subModal) {
            EditorSubModal.CAMERA_3D -> {
                Camera3DSettingsModal(
                    config = draftCam,
                    onChange = { draftCam = it },
                    onBack = { subModal = EditorSubModal.NONE },
                )
            }
            EditorSubModal.ADD_SINGLE -> {
                KeyPickerSubModal(
                    isCombo = false,
                    onAddWidget = { w ->
                        draftWidgets.add(w)
                        subModal = EditorSubModal.NONE
                    },
                    onBack = { subModal = EditorSubModal.NONE },
                )
            }
            EditorSubModal.ADD_COMBO -> {
                KeyPickerSubModal(
                    isCombo = true,
                    onAddWidget = { w ->
                        draftWidgets.add(w)
                        subModal = EditorSubModal.NONE
                    },
                    onBack = { subModal = EditorSubModal.NONE },
                )
            }
            EditorSubModal.NONE -> {}
        }

        if (renameDialog) {
            var tmp by remember { mutableStateOf(profileName) }
            AppleModalSheetDialog(
                onDismiss = { renameDialog = false },
                title = "重命名按键方案",
                darkTheme = true,
                primaryLabel = "确定",
                onPrimary = {
                    if (tmp.isNotBlank()) profileName = tmp.trim()
                    renameDialog = false
                },
                secondaryLabel = "取消",
                onSecondary = { renameDialog = false },
            ) {
                AppleTextField(
                    value = tmp,
                    onValueChange = { tmp = it },
                    placeholder = "输入按键方案名称",
                    darkTheme = true,
                )
            }
        }
    }
}

@Composable
private fun EditorTopChip(label: String, highlighted: Boolean = false, onClick: () -> Unit) {
    Surface(
        onClick = onClick,
        shape = RoundedCornerShape(8.dp),
        color = if (highlighted) RemoteColors.PrimaryBlue.copy(alpha = 0.3f) else Color(0xFF2B2E38),
        border = if (highlighted) BorderStroke(1.dp, RemoteColors.PrimaryBlue) else null,
    ) {
        Text(
            text = label,
            color = Color.White,
            fontSize = 11.5.sp,
            fontWeight = FontWeight.Medium,
            modifier = Modifier.padding(horizontal = 9.dp, vertical = 6.dp),
        )
    }
}

@Composable
private fun Camera3DSettingsModal(
    config: Camera3DConfig,
    onChange: (Camera3DConfig) -> Unit,
    onBack: () -> Unit,
) {
    Surface(modifier = Modifier.fillMaxSize(), color = RemoteColors.DrawerBg) {
        Column(modifier = Modifier.fillMaxSize().statusBarsPadding()) {
            RemoteDrawerHeader(title = "视角控制", onBack = onBack)
            Column(
                modifier = Modifier
                    .fillMaxSize()
                    .verticalScroll(rememberScrollState())
                    .padding(horizontal = 16.dp, vertical = 8.dp),
                verticalArrangement = Arrangement.spacedBy(12.dp),
            ) {
                RemoteCardGroup {
                    RemoteSwitchRow(
                        title = "开启 3D 视角控制",
                        icon = Icons.Rounded.TrackChanges,
                        checked = config.enabled,
                        onCheckedChange = { onChange(config.copy(enabled = it)) },
                    )
                }
                RemoteSectionTitle("基础设置")
                RemoteCardGroup {
                    Box(modifier = Modifier.padding(12.dp)) {
                        RemoteSegmentedBar(
                            options = Camera3DTriggerMode.entries.map { it.label to null },
                            selectedIndex = config.triggerMode.ordinal,
                            onSelect = { onChange(config.copy(triggerMode = Camera3DTriggerMode.entries[it])) },
                            height = 42.dp,
                        )
                    }
                    RemoteRowDivider()
                    Row(
                        modifier = Modifier.fillMaxWidth().padding(horizontal = 14.dp, vertical = 10.dp),
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        Text("控制区域", color = RemoteColors.TextPrimary, fontSize = 14.sp, modifier = Modifier.weight(1f))
                        Box(modifier = Modifier.width(180.dp)) {
                            RemoteSegmentedBar(
                                options = Camera3DZone.entries.map { it.label to null },
                                selectedIndex = config.zone.ordinal,
                                onSelect = { onChange(config.copy(zone = Camera3DZone.entries[it])) },
                                height = 36.dp,
                            )
                        }
                    }
                    RemoteRowDivider()
                    RemoteSliderCardRow(
                        title = "X轴灵敏度",
                        value = config.sensitivityX,
                        valueRange = 0.2f..3.0f,
                        valueLabel = String.format("%.1fx", config.sensitivityX),
                        onValueChange = { onChange(config.copy(sensitivityX = it)) },
                    )
                    RemoteRowDivider()
                    RemoteSliderCardRow(
                        title = "Y轴灵敏度",
                        value = config.sensitivityY,
                        valueRange = 0.2f..3.0f,
                        valueLabel = String.format("%.1fx", config.sensitivityY),
                        onValueChange = { onChange(config.copy(sensitivityY = it)) },
                    )
                }
                RemoteSectionTitle("按键隐藏")
                RemoteCardGroup {
                    RemoteSwitchRow(
                        title = "自动隐藏虚拟按键",
                        subtitle = "游戏锁定鼠标时，自动隐藏虚拟按键，恢复触控/指针操作模式。",
                        checked = config.autoHideVirtualKeys,
                        onCheckedChange = { onChange(config.copy(autoHideVirtualKeys = it)) },
                    )
                }
                RemoteSectionTitle("其他设置")
                RemoteCardGroup {
                    RemoteSwitchRow(
                        title = "禁用游戏画面点击",
                        subtitle = "游戏锁定鼠标时，禁用非虚拟按键区域点击效果，此功能可避免误操作。",
                        checked = config.disableGameCanvasClick,
                        onCheckedChange = { onChange(config.copy(disableGameCanvasClick = it)) },
                    )
                }
                Spacer(Modifier.height(24.dp))
            }
        }
    }
}

@Composable
private fun KeyPickerSubModal(
    isCombo: Boolean,
    onAddWidget: (KeymapWidget) -> Unit,
    onBack: () -> Unit,
) {
    var tab by remember { mutableIntStateOf(0) } // 0=主键盘, 1=鼠标按键与轮盘, 2=功能键(single only)
    val comboPicked = remember { mutableStateListOf<Pair<String, Int>>() }

    val mainKeys = listOf(
        "Esc" to 0x1B, "F1" to 0x70, "F2" to 0x71, "F3" to 0x72, "F4" to 0x73, "F5" to 0x74, "F6" to 0x75,
        "F7" to 0x76, "F8" to 0x77, "F9" to 0x78, "F10" to 0x79, "F11" to 0x7A, "F12" to 0x7B, "Del" to 0x2E,
        "1" to 0x31, "2" to 0x32, "3" to 0x33, "4" to 0x34, "5" to 0x35, "6" to 0x36, "7" to 0x37,
        "8" to 0x38, "9" to 0x39, "0" to 0x30, "-" to 0xBD, "=" to 0xBB, "Tab" to 0x09, "Caps" to 0x14,
        "Q" to 0x51, "W" to 0x57, "E" to 0x45, "R" to 0x52, "T" to 0x54, "Y" to 0x59, "U" to 0x55,
        "I" to 0x49, "O" to 0x4F, "P" to 0x50, "A" to 0x41, "S" to 0x53, "D" to 0x44, "F" to 0x46,
        "G" to 0x47, "H" to 0x48, "J" to 0x4A, "K" to 0x4B, "L" to 0x4C, "Z" to 0x5A, "X" to 0x58,
        "C" to 0x43, "V" to 0x56, "B" to 0x42, "N" to 0x4E, "M" to 0x4D, "↑" to 0x26, "↓" to 0x28,
        "←" to 0x25, "→" to 0x27, "Home" to 0x24, "End" to 0x23, "PgUp" to 0x21, "PgDn" to 0x22, "Ins" to 0x2D,
        "Ctrl" to 0x11, "Shift" to 0x10, "Alt" to 0x12, "Win" to 0x5B, "Space" to 0x20, "Enter" to 0x0D, "Back" to 0x08,
    )

    Surface(modifier = Modifier.fillMaxSize(), color = RemoteColors.DrawerBg) {
        Column(modifier = Modifier.fillMaxSize().statusBarsPadding()) {
            RemoteDrawerHeader(
                title = if (isCombo) "添加组合键 (2-4键)" else "添加单个按键到主屏",
                onBack = onBack,
                trailing = {
                    if (isCombo) {
                        Row(horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                            EditorTopChip("清空") { comboPicked.clear() }
                            Surface(
                                onClick = {
                                    if (comboPicked.size >= 2) {
                                        onAddWidget(
                                            KeymapWidget(
                                                id = "combo_${System.currentTimeMillis()}",
                                                type = KeymapWidgetType.COMBO_KEY,
                                                label = comboPicked.joinToString("+") { it.first },
                                                xNorm = 0.5f,
                                                yNorm = 0.5f,
                                                sizeDp = 58f,
                                                vks = comboPicked.map { it.second },
                                            )
                                        )
                                    }
                                },
                                shape = RoundedCornerShape(8.dp),
                                color = if (comboPicked.size >= 2) RemoteColors.PrimaryBlue else Color(0xFF343844),
                            ) {
                                Text("保存", color = Color.White, fontSize = 12.sp, modifier = Modifier.padding(horizontal = 12.dp, vertical = 6.dp))
                            }
                        }
                    }
                },
            )

            if (isCombo) {
                Row(
                    modifier = Modifier.fillMaxWidth().padding(horizontal = 16.dp, vertical = 8.dp),
                    horizontalArrangement = Arrangement.Center,
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    val slotCount = maxOf(2, comboPicked.size.coerceAtMost(4))
                    for (i in 0 until slotCount) {
                        val item = comboPicked.getOrNull(i)
                        Surface(
                            shape = RoundedCornerShape(8.dp),
                            color = if (item != null) RemoteColors.PrimaryBlue.copy(alpha = 0.25f) else RemoteColors.CardSurface,
                            border = BorderStroke(1.dp, if (item != null) RemoteColors.PrimaryBlue else RemoteColors.Divider),
                        ) {
                            Text(
                                text = item?.first ?: "请添加",
                                color = if (item != null) Color.White else RemoteColors.TextSecondary,
                                fontSize = 13.sp,
                                modifier = Modifier.padding(horizontal = 14.dp, vertical = 8.dp),
                            )
                        }
                        if (i < slotCount - 1) {
                            Text(" + ", color = RemoteColors.TextSecondary, fontSize = 14.sp)
                        }
                    }
                }
            }

            // Tabs
            Row(
                modifier = Modifier.fillMaxWidth().padding(horizontal = 16.dp, vertical = 4.dp),
                horizontalArrangement = Arrangement.spacedBy(16.dp),
            ) {
                val tabs = if (isCombo) listOf("主键盘") else listOf("主键盘", "鼠标按键与轮盘", "功能键")
                tabs.forEachIndexed { idx, label ->
                    val sel = tab == idx
                    Text(
                        text = label,
                        color = if (sel) RemoteColors.PrimaryBlue else RemoteColors.TextSecondary,
                        fontSize = 14.sp,
                        fontWeight = if (sel) FontWeight.SemiBold else FontWeight.Medium,
                        modifier = Modifier.clickable { tab = idx }.padding(vertical = 6.dp),
                    )
                }
            }

            Column(
                modifier = Modifier
                    .fillMaxSize()
                    .verticalScroll(rememberScrollState())
                    .padding(horizontal = 14.dp, vertical = 8.dp),
                verticalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                when (tab) {
                    0 -> {
                        mainKeys.chunked(7).forEach { row ->
                            Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                                row.forEach { (label, vk) ->
                                    PcKeyCap(label, false, Modifier.weight(1f)) {
                                        if (isCombo) {
                                            if (comboPicked.size < 4) comboPicked.add(label to vk)
                                        } else {
                                            onAddWidget(
                                                KeymapWidget(
                                                    id = "k_${label}_${System.currentTimeMillis()}",
                                                    type = KeymapWidgetType.SINGLE_KEY,
                                                    label = label,
                                                    xNorm = 0.5f,
                                                    yNorm = 0.5f,
                                                    vks = listOf(vk),
                                                )
                                            )
                                        }
                                    }
                                }
                            }
                        }
                    }
                    1 -> {
                        Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                            listOf("左键" to 1, "右键" to 2, "中键" to 3).forEach { (lbl, btn) ->
                                Surface(
                                    onClick = {
                                        onAddWidget(
                                            KeymapWidget("m_${btn}_${System.currentTimeMillis()}", KeymapWidgetType.MOUSE_BUTTON, lbl, 0.5f, 0.5f, 54f, mouseButton = btn)
                                        )
                                    },
                                    shape = RoundedCornerShape(10.dp),
                                    color = RemoteColors.CardSurface,
                                    modifier = Modifier.weight(1f).height(54.dp),
                                ) {
                                    Box(contentAlignment = Alignment.Center) { Text(lbl, color = Color.White, fontSize = 13.5.sp) }
                                }
                            }
                        }
                        if (!isCombo) {
                            Surface(
                                onClick = {
                                    onAddWidget(
                                        KeymapWidget("scroll_${System.currentTimeMillis()}", KeymapWidgetType.SCROLL_WHEEL, "双向滚轮", 0.78f, 0.55f, 64f)
                                    )
                                },
                                shape = RoundedCornerShape(10.dp),
                                color = RemoteColors.CardSurface,
                                modifier = Modifier.fillMaxWidth().height(50.dp),
                            ) {
                                Box(contentAlignment = Alignment.Center) { Text("双向滚轮胶囊", color = Color.White, fontSize = 13.5.sp) }
                            }
                        }
                    }
                    2 -> {
                        RemoteCardGroup {
                            RemoteNavRow(
                                title = "列表功能夹 (扇形轮盘)",
                                subtitle = "一键添加 复制 / 粘贴 / 全选 / 撤回 / 截屏 扇形轮盘",
                                icon = Icons.Rounded.DonutLarge,
                            ) {
                                onAddWidget(
                                    KeymapWidget(
                                        id = "wheel_${System.currentTimeMillis()}",
                                        type = KeymapWidgetType.RADIAL_WHEEL,
                                        label = "效率轮盘",
                                        xNorm = 0.25f,
                                        yNorm = 0.5f,
                                        sizeDp = 148f,
                                        sectors = listOf(
                                            RadialSectorItem("复制", listOf(0x11, 0x43)),
                                            RadialSectorItem("全选", listOf(0x11, 0x41)),
                                            RadialSectorItem("截屏", listOf(0x5B, 0x10, 0x53)),
                                            RadialSectorItem("撤回", listOf(0x11, 0x5A)),
                                            RadialSectorItem("粘贴", listOf(0x11, 0x56)),
                                        ),
                                    )
                                )
                            }
                            RemoteRowDivider()
                            RemoteNavRow(
                                title = "呼出键盘快捷键",
                                subtitle = "画布常驻快速拉起底部三模态键盘",
                                icon = Icons.Rounded.Keyboard,
                            ) {
                                onAddWidget(
                                    KeymapWidget("kb_${System.currentTimeMillis()}", KeymapWidgetType.KEYBOARD_TRIGGER, "键盘", 0.85f, 0.35f, 54f)
                                )
                            }
                        }
                    }
                }
            }
        }
    }
}
