package io.qlink.viewer.host

import android.accessibilityservice.AccessibilityService
import android.accessibilityservice.GestureDescription
import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import android.graphics.Canvas
import android.graphics.Color
import android.graphics.Paint
import android.graphics.Path
import android.graphics.PixelFormat
import android.graphics.drawable.GradientDrawable
import android.media.AudioManager
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.util.DisplayMetrics
import android.util.Log
import android.view.Gravity
import android.view.MotionEvent
import android.view.View
import android.view.WindowManager
import android.view.accessibility.AccessibilityEvent
import android.view.accessibility.AccessibilityNodeInfo
import android.widget.LinearLayout
import android.widget.TextView
import org.json.JSONObject
import java.util.concurrent.ConcurrentHashMap

/**
 * Pure standard non-Root Android AccessibilityService for Qlink Mobile Host:
 * - Multi-touch gesture injection (tap, long press, drag, fling, 2-finger pinch/zoom)
 * - System navigation actions (Back, Home, Recents, Notifications, Quick Settings, Lock, Screenshot, Volume)
 * - UTF-8 text injection via AccessibilityNodeInfo with clipboard+paste fallback
 * - TYPE_ACCESSIBILITY_OVERLAY remote annotation drawing layer (no SYSTEM_ALERT_WINDOW needed)
 * - Always-visible draggable safety capsule during active sessions (Privacy Pause + Instant Disconnect)
 */
class QlinkAccessibilityService : AccessibilityService() {

    companion object {
        private const val TAG = "QlinkA11yHost"

        @Volatile
        var instance: QlinkAccessibilityService? = null
            private set
    }

    private val mainHandler = Handler(Looper.getMainLooper())
    private var wm: WindowManager? = null

    // Multi-touch stroke state tracking (pointerId -> last pixel point)
    private data class ActivePointer(var x: Float, var y: Float, var downMs: Long)
    private val activePointers = HashMap<Int, ActivePointer>()
    private val continuousStrokes = HashMap<Int, GestureDescription.StrokeDescription>()

    // Remote annotation overlay
    private data class DrawStroke(
        val id: Long,
        val color: Int,
        val widthPx: Float,
        val points: MutableList<Pair<Float, Float>>,
        var updatedAtMs: Long,
    )
    private val annotationStrokes = ConcurrentHashMap<Long, DrawStroke>()
    private var annotationView: AnnotationOverlayView? = null
    private var safetyCapsuleView: View? = null
    private var safetyTitleTv: TextView? = null
    private var safetyPauseBtn: TextView? = null
    private var safetyTimerRunnable: Runnable? = null

    override fun onServiceConnected() {
        super.onServiceConnected()
        instance = this
        wm = getSystemService(Context.WINDOW_SERVICE) as? WindowManager
        MobileHostStateStore.accessibilityEnabled = true
        QlinkHostService.onAccessibilityAvailabilityChanged(true)
        Log.i(TAG, "QlinkAccessibilityService connected")
    }

    override fun onAccessibilityEvent(event: AccessibilityEvent?) {
        if (event == null || MobileHostStateStore.activeSessionId == null) return
        val isPwd = event.isPassword || runCatching {
            rootInActiveWindow?.findFocus(AccessibilityNodeInfo.FOCUS_INPUT)?.isPassword == true
        }.getOrDefault(false)
        if (isPwd != MobileHostStateStore.secureBlocked) {
            MobileHostStateStore.secureBlocked = isPwd
            QlinkHostService.notifyStatusChanged()
        }
    }

    override fun onInterrupt() {}

    override fun onDestroy() {
        removeSafetyCapsule()
        removeAnnotationOverlay()
        instance = null
        MobileHostStateStore.accessibilityEnabled = false
        QlinkHostService.onAccessibilityAvailabilityChanged(false)
        super.onDestroy()
    }

    private fun screenSizePx(): Pair<Int, Int> {
        val manager = wm ?: return 1080 to 2400
        return if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            val b = manager.currentWindowMetrics.bounds
            b.width().coerceAtLeast(320) to b.height().coerceAtLeast(320)
        } else {
            val dm = DisplayMetrics()
            @Suppress("DEPRECATION")
            manager.defaultDisplay.getRealMetrics(dm)
            dm.widthPixels.coerceAtLeast(320) to dm.heightPixels.coerceAtLeast(320)
        }
    }

    /**
     * Dispatches multi-touch JSON from `QlinkHost` (`action`: 0=Down, 1=Move, 2=Up, 3=Cancel).
     */
    fun handleRemoteTouchJson(json: String) {
        mainHandler.post {
            runCatching {
                val obj = JSONObject(json)
                val action = obj.optInt("action", -1)
                val arr = obj.optJSONArray("pointers") ?: return@runCatching
                val (sw, sh) = screenSizePx()
                val now = System.currentTimeMillis()

                when (action) {
                    0 -> { // DOWN
                        continuousStrokes.clear()
                        activePointers.clear()
                        val builder = GestureDescription.Builder()
                        var added = 0
                        for (i in 0 until arr.length().coerceAtMost(10)) {
                            val p = arr.optJSONObject(i) ?: continue
                            val id = p.optInt("id", i)
                            val px = (p.optDouble("x", 0.5).toFloat().coerceIn(0f, 1f) * sw).coerceIn(1f, (sw - 1).toFloat())
                            val py = (p.optDouble("y", 0.5).toFloat().coerceIn(0f, 1f) * sh).coerceIn(1f, (sh - 1).toFloat())
                            activePointers[id] = ActivePointer(px, py, now)
                            val path = Path().apply { moveTo(px, py) }
                            val stroke = GestureDescription.StrokeDescription(path, 0L, 18L, true)
                            continuousStrokes[id] = stroke
                            builder.addStroke(stroke)
                            added++
                        }
                        if (added > 0) dispatchGesture(builder.build(), null, null)
                    }
                    1 -> { // MOVE
                        val builder = GestureDescription.Builder()
                        var added = 0
                        for (i in 0 until arr.length().coerceAtMost(10)) {
                            val p = arr.optJSONObject(i) ?: continue
                            val id = p.optInt("id", i)
                            val nx = (p.optDouble("x", 0.5).toFloat().coerceIn(0f, 1f) * sw).coerceIn(1f, (sw - 1).toFloat())
                            val ny = (p.optDouble("y", 0.5).toFloat().coerceIn(0f, 1f) * sh).coerceIn(1f, (sh - 1).toFloat())
                            val prev = activePointers[id] ?: ActivePointer(nx, ny, now).also { activePointers[id] = it }
                            val path = Path().apply {
                                moveTo(prev.x, prev.y)
                                lineTo(nx, ny)
                            }
                            prev.x = nx
                            prev.y = ny
                            val prevStroke = continuousStrokes[id]
                            val nextStroke = if (prevStroke != null) {
                                prevStroke.continueStroke(path, 0L, 22L, true)
                            } else {
                                GestureDescription.StrokeDescription(path, 0L, 22L, true)
                            }
                            continuousStrokes[id] = nextStroke
                            builder.addStroke(nextStroke)
                            added++
                        }
                        if (added > 0) dispatchGesture(builder.build(), null, null)
                    }
                    2, 3 -> { // UP / CANCEL
                        val builder = GestureDescription.Builder()
                        var added = 0
                        for (i in 0 until arr.length().coerceAtMost(10)) {
                            val p = arr.optJSONObject(i) ?: continue
                            val id = p.optInt("id", i)
                            val nx = (p.optDouble("x", 0.5).toFloat().coerceIn(0f, 1f) * sw).coerceIn(1f, (sw - 1).toFloat())
                            val ny = (p.optDouble("y", 0.5).toFloat().coerceIn(0f, 1f) * sh).coerceIn(1f, (sh - 1).toFloat())
                            val prev = activePointers.remove(id) ?: ActivePointer(nx, ny, now)
                            val path = Path().apply {
                                moveTo(prev.x, prev.y)
                                lineTo(nx, ny)
                            }
                            val prevStroke = continuousStrokes.remove(id)
                            val finalStroke = if (prevStroke != null) {
                                prevStroke.continueStroke(path, 0L, 16L, false)
                            } else {
                                GestureDescription.StrokeDescription(path, 0L, 35L, false)
                            }
                            builder.addStroke(finalStroke)
                            added++
                        }
                        activePointers.clear()
                        continuousStrokes.clear()
                        if (added > 0) dispatchGesture(builder.build(), null, null)
                    }
                }
            }.onFailure { Log.w(TAG, "dispatch touch failed", it) }
        }
    }

    fun handleMobileAction(action: String) {
        mainHandler.post {
            when (action) {
                "mobile:nav_back" -> performGlobalAction(GLOBAL_ACTION_BACK)
                "mobile:nav_home" -> performGlobalAction(GLOBAL_ACTION_HOME)
                "mobile:nav_recents" -> performGlobalAction(GLOBAL_ACTION_RECENTS)
                "mobile:notifications" -> performGlobalAction(GLOBAL_ACTION_NOTIFICATIONS)
                "mobile:quick_settings" -> performGlobalAction(GLOBAL_ACTION_QUICK_SETTINGS)
                "mobile:lock" -> {
                    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.P) {
                        performGlobalAction(GLOBAL_ACTION_LOCK_SCREEN)
                    }
                }
                "mobile:screenshot" -> {
                    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.P) {
                        performGlobalAction(GLOBAL_ACTION_TAKE_SCREENSHOT)
                    }
                }
                "mobile:vol_up" -> adjustVolume(AudioManager.ADJUST_RAISE)
                "mobile:vol_down" -> adjustVolume(AudioManager.ADJUST_LOWER)
                "mobile:scroll_up" -> dispatchVerticalSwipe(fromYFrac = 0.35f, toYFrac = 0.72f)
                "mobile:scroll_down" -> dispatchVerticalSwipe(fromYFrac = 0.72f, toYFrac = 0.35f)
                "mobile:key_backspace" -> deleteLastCharInFocusedInput()
                "mobile:key_enter" -> injectText("\n")
            }
        }
    }

    private fun adjustVolume(dir: Int) {
        runCatching {
            val am = getSystemService(Context.AUDIO_SERVICE) as? AudioManager
            am?.adjustStreamVolume(AudioManager.STREAM_MUSIC, dir, AudioManager.FLAG_SHOW_UI)
        }
    }

    private fun dispatchVerticalSwipe(fromYFrac: Float, toYFrac: Float) {
        val (sw, sh) = screenSizePx()
        val x = sw * 0.5f
        val path = Path().apply {
            moveTo(x, sh * fromYFrac)
            lineTo(x, sh * toYFrac)
        }
        val gesture = GestureDescription.Builder()
            .addStroke(GestureDescription.StrokeDescription(path, 0L, 180L))
            .build()
        dispatchGesture(gesture, null, null)
    }

    fun injectText(text: String) {
        mainHandler.post {
            runCatching {
                val root = rootInActiveWindow
                val focused = root?.findFocus(AccessibilityNodeInfo.FOCUS_INPUT)
                if (focused != null && focused.isEditable) {
                    val existing = focused.text?.toString().orEmpty()
                    val args = Bundle().apply {
                        putCharSequence(AccessibilityNodeInfo.ACTION_ARGUMENT_SET_TEXT_CHARSEQUENCE, existing + text)
                    }
                    if (focused.performAction(AccessibilityNodeInfo.ACTION_SET_TEXT, args)) {
                        return@runCatching
                    }
                }
                // Fallback: write to clipboard and trigger paste on focused node
                val cm = getSystemService(Context.CLIPBOARD_SERVICE) as? ClipboardManager
                cm?.setPrimaryClip(ClipData.newPlainText("qlink", text))
                focused?.performAction(AccessibilityNodeInfo.ACTION_PASTE)
            }.onFailure { Log.w(TAG, "injectText failed", it) }
        }
    }

    private fun deleteLastCharInFocusedInput() {
        runCatching {
            val focused = rootInActiveWindow?.findFocus(AccessibilityNodeInfo.FOCUS_INPUT) ?: return
            val existing = focused.text?.toString().orEmpty()
            if (existing.isNotEmpty()) {
                val args = Bundle().apply {
                    putCharSequence(
                        AccessibilityNodeInfo.ACTION_ARGUMENT_SET_TEXT_CHARSEQUENCE,
                        existing.dropLast(1),
                    )
                }
                focused.performAction(AccessibilityNodeInfo.ACTION_SET_TEXT, args)
            }
        }
    }

    /* ---- Remote Screen Annotation Layer (TYPE_ACCESSIBILITY_OVERLAY) ---- */

    fun handleAnnotationJson(json: String) {
        mainHandler.post {
            runCatching {
                val obj = JSONObject(json)
                when (obj.optString("op", "stroke")) {
                    "clear", "clear_sender" -> {
                        annotationStrokes.clear()
                        annotationView?.invalidate()
                        return@runCatching
                    }
                    "undo" -> {
                        val latest = annotationStrokes.values.maxByOrNull { it.updatedAtMs }
                        if (latest != null) annotationStrokes.remove(latest.id)
                        annotationView?.invalidate()
                        return@runCatching
                    }
                }
                val sid = obj.optLong("stroke_id", System.currentTimeMillis())
                val color = obj.optInt("color_argb", 0xFFFF3B30.toInt())
                val thickness = obj.optDouble("thickness", 6.0).toFloat().coerceIn(2f, 24f)
                val ptsArr = obj.optJSONArray("points") ?: return@runCatching
                val stroke = annotationStrokes.getOrPut(sid) {
                    DrawStroke(sid, color, thickness * resources.displayMetrics.density * 0.65f, mutableListOf(), System.currentTimeMillis())
                }
                stroke.updatedAtMs = System.currentTimeMillis()
                for (i in 0 until ptsArr.length()) {
                    val pair = ptsArr.optJSONArray(i) ?: continue
                    val nx = pair.optDouble(0, 0.0).toFloat().coerceIn(0f, 1f)
                    val ny = pair.optDouble(1, 0.0).toFloat().coerceIn(0f, 1f)
                    stroke.points.add(nx to ny)
                }
                ensureAnnotationOverlay()
                annotationView?.invalidate()
                scheduleAnnotationPrune()
            }
        }
    }

    private fun ensureAnnotationOverlay() {
        if (annotationView != null) return
        val manager = wm ?: return
        val view = AnnotationOverlayView(this)
        val lp = WindowManager.LayoutParams(
            WindowManager.LayoutParams.MATCH_PARENT,
            WindowManager.LayoutParams.MATCH_PARENT,
            WindowManager.LayoutParams.TYPE_ACCESSIBILITY_OVERLAY,
            WindowManager.LayoutParams.FLAG_NOT_FOCUSABLE or
                WindowManager.LayoutParams.FLAG_NOT_TOUCHABLE or
                WindowManager.LayoutParams.FLAG_LAYOUT_IN_SCREEN,
            PixelFormat.TRANSLUCENT,
        )
        runCatching {
            manager.addView(view, lp)
            annotationView = view
        }
    }

    private fun removeAnnotationOverlay() {
        annotationStrokes.clear()
        annotationView?.let { v -> runCatching { wm?.removeView(v) } }
        annotationView = null
    }

    private fun scheduleAnnotationPrune() {
        mainHandler.postDelayed({
            val cutoff = System.currentTimeMillis() - 8_000L
            val removed = annotationStrokes.entries.removeIf { it.value.updatedAtMs < cutoff }
            if (removed) {
                annotationView?.invalidate()
            }
        }, 8_200L)
    }

    private inner class AnnotationOverlayView(ctx: Context) : View(ctx) {
        private val paint = Paint(Paint.ANTI_ALIAS_FLAG).apply {
            style = Paint.Style.STROKE
            strokeCap = Paint.Cap.ROUND
            strokeJoin = Paint.Join.ROUND
        }

        override fun onDraw(canvas: Canvas) {
            super.onDraw(canvas)
            val w = width.toFloat().coerceAtLeast(1f)
            val h = height.toFloat().coerceAtLeast(1f)
            for (s in annotationStrokes.values) {
                if (s.points.size < 2) continue
                paint.color = s.color
                paint.strokeWidth = s.widthPx
                val path = Path()
                path.moveTo(s.points[0].first * w, s.points[0].second * h)
                for (i in 1 until s.points.size) {
                    path.lineTo(s.points[i].first * w, s.points[i].second * h)
                }
                canvas.drawPath(path, paint)
            }
        }
    }

    /* ---- Always-Visible Draggable Safety Capsule (Privacy Pause + Instant Disconnect) ---- */

    fun showSafetyCapsule(viewerName: String, isController: Boolean) {
        mainHandler.post {
            removeSafetyCapsule()
            val manager = wm ?: return@post
            val density = resources.displayMetrics.density
            fun dp(v: Int) = (v * density).toInt()

            val container = LinearLayout(this).apply {
                orientation = LinearLayout.HORIZONTAL
                gravity = Gravity.CENTER_VERTICAL
                setPadding(dp(12), dp(7), dp(8), dp(7))
                background = GradientDrawable().apply {
                    setColor(Color.argb(228, 22, 26, 36))
                    cornerRadius = dp(24).toFloat()
                    setStroke(dp(1), Color.argb(110, 255, 80, 72))
                }
                elevation = dp(8).toFloat()
            }

            val roleText = if (isController) "控制中" else "观看中"
            val titleTv = TextView(this).apply {
                text = "● ${viewerName.take(10)} $roleText · 00:00"
                setTextColor(Color.WHITE)
                textSize = 12f
                setPadding(0, 0, dp(8), 0)
            }

            val pauseBtn = TextView(this).apply {
                text = "暂停画面"
                setTextColor(Color.parseColor("#FFD166"))
                textSize = 11.5f
                setPadding(dp(8), dp(4), dp(8), dp(4))
                background = GradientDrawable().apply {
                    setColor(Color.argb(48, 255, 209, 102))
                    cornerRadius = dp(12).toFloat()
                }
                setOnClickListener {
                    val next = !MobileHostStateStore.privacyPaused
                    QlinkHostService.setPrivacyPaused(next)
                    text = if (next) "恢复画面" else "暂停画面"
                }
            }

            val spacer = View(this).apply {
                layoutParams = LinearLayout.LayoutParams(dp(6), 1)
            }

            val kickBtn = TextView(this).apply {
                text = "断开"
                setTextColor(Color.WHITE)
                textSize = 11.5f
                setPadding(dp(9), dp(4), dp(9), dp(4))
                background = GradientDrawable().apply {
                    setColor(Color.parseColor("#FF3B30"))
                    cornerRadius = dp(12).toFloat()
                }
                setOnClickListener { QlinkHostService.kickActiveSession() }
            }

            container.addView(titleTv)
            container.addView(pauseBtn)
            container.addView(spacer)
            container.addView(kickBtn)

            val lp = WindowManager.LayoutParams(
                WindowManager.LayoutParams.WRAP_CONTENT,
                WindowManager.LayoutParams.WRAP_CONTENT,
                WindowManager.LayoutParams.TYPE_ACCESSIBILITY_OVERLAY,
                WindowManager.LayoutParams.FLAG_NOT_FOCUSABLE,
                PixelFormat.TRANSLUCENT,
            ).apply {
                gravity = Gravity.TOP or Gravity.CENTER_HORIZONTAL
                y = dp(42)
            }

            // Allow dragging the safety capsule anywhere on screen
            var startX = 0
            var startY = 0
            var touchX = 0f
            var touchY = 0f
            titleTv.setOnTouchListener { _, ev ->
                when (ev.actionMasked) {
                    MotionEvent.ACTION_DOWN -> {
                        startX = lp.x
                        startY = lp.y
                        touchX = ev.rawX
                        touchY = ev.rawY
                        true
                    }
                    MotionEvent.ACTION_MOVE -> {
                        lp.x = startX + (ev.rawX - touchX).toInt()
                        lp.y = startY + (ev.rawY - touchY).toInt()
                        runCatching { manager.updateViewLayout(container, lp) }
                        true
                    }
                    else -> false
                }
            }

            runCatching {
                manager.addView(container, lp)
                safetyCapsuleView = container
                safetyTitleTv = titleTv
                safetyPauseBtn = pauseBtn
                startSafetyTimer(viewerName, roleText)
            }
        }
    }

    private fun startSafetyTimer(viewerName: String, roleText: String) {
        safetyTimerRunnable?.let { mainHandler.removeCallbacks(it) }
        val started = System.currentTimeMillis()
        val r = object : Runnable {
            override fun run() {
                val tv = safetyTitleTv ?: return
                val secs = ((System.currentTimeMillis() - started) / 1000L).coerceAtLeast(0L)
                val mm = secs / 60
                val ss = secs % 60
                val prefix = if (MobileHostStateStore.privacyPaused) "⏸ 已暂停" else "● ${viewerName.take(10)} $roleText"
                tv.text = String.format("%s · %02d:%02d", prefix, mm, ss)
                safetyPauseBtn?.text = if (MobileHostStateStore.privacyPaused) "恢复画面" else "暂停画面"
                mainHandler.postDelayed(this, 1000L)
            }
        }
        safetyTimerRunnable = r
        mainHandler.postDelayed(r, 1000L)
    }

    fun removeSafetyCapsule() {
        mainHandler.post {
            safetyTimerRunnable?.let { mainHandler.removeCallbacks(it) }
            safetyTimerRunnable = null
            safetyCapsuleView?.let { v -> runCatching { wm?.removeView(v) } }
            safetyCapsuleView = null
            safetyTitleTv = null
            safetyPauseBtn = null
            removeAnnotationOverlay()
        }
    }
}
