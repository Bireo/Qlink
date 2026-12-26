package io.qlink.viewer.remote

import android.content.Context
import android.os.Build
import android.os.VibrationEffect
import android.os.Vibrator
import android.os.VibratorManager
import androidx.compose.animation.animateColorAsState
import androidx.compose.animation.core.Spring
import androidx.compose.animation.core.animateDpAsState
import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.animation.core.spring
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.gestures.detectHorizontalDragGestures
import androidx.compose.foundation.gestures.detectTapGestures
import androidx.compose.foundation.interaction.MutableInteractionSource
import androidx.compose.foundation.interaction.collectIsPressedAsState
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.BasicTextField
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.rounded.KeyboardArrowLeft
import androidx.compose.material.icons.automirrored.rounded.KeyboardArrowRight
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.shadow
import androidx.compose.ui.focus.onFocusChanged
import androidx.compose.ui.geometry.CornerRadius
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.RoundRect
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.Path
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.graphics.StrokeJoin
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.graphics.drawscope.clipPath
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.layout.onSizeChanged
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.VisualTransformation
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.compose.ui.window.Dialog
import androidx.compose.ui.window.DialogProperties
import java.util.concurrent.atomic.AtomicInteger

/**
 * Qlink Remote Control Design System (Android)
 * Strictly mirrors iOS visual geometry, spacing, micro-indicators, and icon hierarchy
 * without iOS Liquid Glass translucency — crisp opaque dark console & clean light sheets.
 */
object RemoteHaptics {
    @Volatile
    var globalEnabled: Boolean = true

    @Suppress("DEPRECATION")
    private fun vibrator(context: Context): Vibrator? {
        return runCatching {
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
                (context.getSystemService(Context.VIBRATOR_MANAGER_SERVICE) as? VibratorManager)?.defaultVibrator
            } else {
                context.getSystemService(Context.VIBRATOR_SERVICE) as? Vibrator
            }
        }.getOrNull()
    }

    @Suppress("DEPRECATION")
    fun tick(context: Context, enabled: Boolean = globalEnabled) {
        if (!enabled) return
        val v = vibrator(context) ?: return
        runCatching {
            if (!v.hasVibrator()) return
            when {
                Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q ->
                    v.vibrate(VibrationEffect.createPredefined(VibrationEffect.EFFECT_TICK))
                Build.VERSION.SDK_INT >= Build.VERSION_CODES.O ->
                    v.vibrate(VibrationEffect.createOneShot(8L, 48))
                else -> v.vibrate(8L)
            }
        }
    }

    @Suppress("DEPRECATION")
    fun click(context: Context, enabled: Boolean = globalEnabled) {
        if (!enabled) return
        val v = vibrator(context) ?: return
        runCatching {
            if (!v.hasVibrator()) return
            when {
                Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q ->
                    v.vibrate(VibrationEffect.createPredefined(VibrationEffect.EFFECT_CLICK))
                Build.VERSION.SDK_INT >= Build.VERSION_CODES.O ->
                    v.vibrate(VibrationEffect.createOneShot(12L, 90))
                else -> v.vibrate(12L)
            }
        }
    }

    @Suppress("DEPRECATION")
    fun medium(context: Context, enabled: Boolean = globalEnabled) {
        if (!enabled) return
        val v = vibrator(context) ?: return
        runCatching {
            if (!v.hasVibrator()) return
            when {
                Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q ->
                    v.vibrate(VibrationEffect.createPredefined(VibrationEffect.EFFECT_HEAVY_CLICK))
                Build.VERSION.SDK_INT >= Build.VERSION_CODES.O ->
                    v.vibrate(VibrationEffect.createOneShot(20L, 165))
                else -> v.vibrate(20L)
            }
        }
    }

    @Suppress("DEPRECATION")
    fun connectSuccess(context: Context, enabled: Boolean = globalEnabled) {
        if (!enabled) return
        val v = vibrator(context) ?: return
        runCatching {
            if (!v.hasVibrator()) return
            when {
                Build.VERSION.SDK_INT >= Build.VERSION_CODES.O && v.hasAmplitudeControl() ->
                    v.vibrate(
                        VibrationEffect.createWaveform(
                            longArrayOf(0L, 18L, 45L, 24L),
                            intArrayOf(0, 140, 0, 190),
                            -1,
                        )
                    )
                Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q ->
                    v.vibrate(VibrationEffect.createPredefined(VibrationEffect.EFFECT_CLICK))
                Build.VERSION.SDK_INT >= Build.VERSION_CODES.O ->
                    v.vibrate(VibrationEffect.createWaveform(longArrayOf(0L, 18L, 45L, 24L), -1))
                else -> v.vibrate(longArrayOf(0L, 18L, 45L, 24L), -1)
            }
        }
    }
}

object RemoteColors {
    val CanvasBlack = Color(0xFF000000)
    val DrawerBg = Color(0xFF16181D)
    val SheetBg = Color(0xFF16181D)
    val RailBg = Color(0xFF13151A)
    val CardSurface = Color(0xFF21242C)
    val CardSurfaceAlt = Color(0xFF2A2E37)
    val SegmentTrack = Color(0xFF1B1E25)
    val Divider = Color(0x18FFFFFF)
    val BorderGlass = Color(0x24FFFFFF)
    val PrimaryBlue = Color(0xFF386AF7)
    val WarningOrange = Color(0xFFFF8A3D)
    val OnlineGreen = Color(0xFF22C55E)
    val DangerRed = Color(0xFFEF4444)
    val TextPrimary = Color(0xFFFFFFFF)
    val TextSecondary = Color(0xA6FFFFFF)
    val TextMuted = Color(0x6BFFFFFF)
    val LightBg = Color(0xFFF2F4F8)
    val LightCard = Color(0xFFFFFFFF)
    val LightTextPrimary = Color(0xFF111827)
    val LightTextSecondary = Color(0xFF6B7280)
    val LightDivider = Color(0xFFE5E7EB)
}

@Composable
fun RemoteDrawerHeader(
    title: String,
    onBack: () -> Unit,
    trailing: (@Composable () -> Unit)? = null,
) {
    val context = LocalContext.current
    Box(
        modifier = Modifier
            .fillMaxWidth()
            .height(46.dp)
            .clickable(
                interactionSource = remember { MutableInteractionSource() },
                indication = null,
                onClick = {},
            )
            .padding(horizontal = 4.dp),
    ) {
        IconButton(
            onClick = {
                RemoteHaptics.tick(context)
                onBack()
            },
            modifier = Modifier
                .widthIn(min = 48.dp)
                .height(44.dp)
                .align(Alignment.CenterStart),
        ) {
            Icon(
                Icons.AutoMirrored.Rounded.KeyboardArrowLeft,
                contentDescription = "返回",
                tint = RemoteColors.TextPrimary,
                modifier = Modifier.size(24.dp),
            )
        }
        Text(
            text = title,
            color = RemoteColors.TextPrimary,
            fontSize = 15.sp,
            fontWeight = FontWeight.SemiBold,
            maxLines = 1,
            overflow = TextOverflow.Ellipsis,
            modifier = Modifier
                .align(Alignment.Center)
                .padding(horizontal = 52.dp),
        )
        if (trailing != null) {
            Box(modifier = Modifier.align(Alignment.CenterEnd).padding(end = 4.dp)) {
                trailing()
            }
        }
    }
}

@Composable
fun RemoteSectionTitle(text: String, modifier: Modifier = Modifier) {
    Text(
        text = text,
        color = RemoteColors.TextSecondary,
        fontSize = 11.sp,
        fontWeight = FontWeight.Medium,
        modifier = modifier.padding(start = 3.dp, top = 5.dp, bottom = 3.dp),
    )
}

/**
 * Pure Apple iOS Cupertino Switch — replaces chunky native Material3 Switch everywhere on Android.
 */
@Composable
fun AppleCupertinoSwitch(
    checked: Boolean,
    onCheckedChange: (Boolean) -> Unit,
    modifier: Modifier = Modifier,
    activeColor: Color = Color(0xFF34C759),
    inactiveTrackColor: Color = Color(0xFF343844),
) {
    val context = LocalContext.current
    val trackColor by animateColorAsState(
        targetValue = if (checked) activeColor else inactiveTrackColor,
        label = "ios_switch_track",
    )
    val thumbOffset by animateDpAsState(
        targetValue = if (checked) 20.dp else 2.dp,
        animationSpec = spring(dampingRatio = 0.78f, stiffness = Spring.StiffnessMedium),
        label = "ios_switch_thumb",
    )
    Box(
        modifier = modifier
            .size(width = 46.dp, height = 28.dp)
            .clip(CircleShape)
            .background(trackColor)
            .clickable(
                interactionSource = remember { MutableInteractionSource() },
                indication = null,
            ) {
                RemoteHaptics.tick(context)
                onCheckedChange(!checked)
            },
        contentAlignment = Alignment.CenterStart,
    ) {
        Box(
            modifier = Modifier
                .offset(x = thumbOffset)
                .size(24.dp)
                .shadow(3.dp, CircleShape, clip = false)
                .clip(CircleShape)
                .background(Color.White),
        )
    }
}

/**
 * Pure Apple iOS Cupertino Slider — crisp 4dp pill track & 22dp floating white thumb, zero Material clipping.
 */
@Composable
fun AppleCupertinoSlider(
    value: Float,
    onValueChange: (Float) -> Unit,
    valueRange: ClosedFloatingPointRange<Float> = 0f..1f,
    modifier: Modifier = Modifier,
    activeTrackColor: Color = RemoteColors.PrimaryBlue,
    inactiveTrackColor: Color = Color(0xFF2D313B),
) {
    val curOnChange by rememberUpdatedState(onValueChange)
    val curRange by rememberUpdatedState(valueRange)
    var trackWidthPx by remember { mutableFloatStateOf(1f) }
    val span = (valueRange.endInclusive - valueRange.start).coerceAtLeast(0.0001f)
    val fraction = ((value - valueRange.start) / span).coerceIn(0f, 1f)

    fun updateFromX(xPx: Float) {
        val f = (xPx / trackWidthPx.coerceAtLeast(1f)).coerceIn(0f, 1f)
        val r = curRange
        curOnChange(r.start + f * (r.endInclusive - r.start))
    }

    Box(
        modifier = modifier
            .fillMaxWidth()
            .height(34.dp)
            .onSizeChanged { trackWidthPx = it.width.toFloat().coerceAtLeast(1f) }
            .pointerInput(Unit) {
                detectTapGestures { offset -> updateFromX(offset.x) }
            }
            .pointerInput(Unit) {
                detectHorizontalDragGestures { change, _ ->
                    change.consume()
                    updateFromX(change.position.x)
                }
            },
        contentAlignment = Alignment.CenterStart,
    ) {
        Canvas(
            modifier = Modifier
                .fillMaxWidth()
                .height(24.dp),
        ) {
            val h = 4.5.dp.toPx()
            val cy = size.height * 0.5f
            val r = h * 0.5f
            val thumbR = 10.5.dp.toPx()
            val usableW = (size.width - thumbR * 2f).coerceAtLeast(1f)
            val thumbX = thumbR + fraction * usableW

            drawRoundRect(
                color = inactiveTrackColor,
                topLeft = Offset(0f, cy - r),
                size = Size(size.width, h),
                cornerRadius = CornerRadius(r, r),
            )
            drawRoundRect(
                color = activeTrackColor,
                topLeft = Offset(0f, cy - r),
                size = Size(thumbX.coerceIn(h, size.width), h),
                cornerRadius = CornerRadius(r, r),
            )
            // Soft drop shadow + crisp white Apple thumb
            drawCircle(
                color = Color(0x38000000),
                radius = thumbR + 1.2.dp.toPx(),
                center = Offset(thumbX, cy + 1.dp.toPx()),
            )
            drawCircle(
                color = Color.White,
                radius = thumbR,
                center = Offset(thumbX, cy),
            )
        }
    }
}

/**
 * Tracks whether any local Compose text field (e.g. AppleTextField inside modals/drawers)
 * currently holds input focus so external hardware keyboards are not hijacked by remote passthrough.
 */
internal object LocalTextInputFocusGuard {
    private val focusedCount = AtomicInteger(0)

    fun setFocused(wasFocused: Boolean, nowFocused: Boolean) {
        if (!wasFocused && nowFocused) {
            focusedCount.incrementAndGet()
        } else if (wasFocused && !nowFocused) {
            focusedCount.updateAndGet { prev -> if (prev > 0) prev - 1 else 0 }
        }
    }

    fun isFocused(): Boolean = focusedCount.get() > 0
}

/**
 * Pure Apple iOS Rounded Input Field — replaces bulky Material3 OutlinedTextField on Android.
 */
@Composable
fun AppleTextField(
    value: String,
    onValueChange: (String) -> Unit,
    placeholder: String,
    modifier: Modifier = Modifier,
    darkTheme: Boolean = false,
    singleLine: Boolean = true,
    visualTransformation: VisualTransformation = VisualTransformation.None,
    keyboardOptions: KeyboardOptions = KeyboardOptions.Default,
    keyboardActions: KeyboardActions = KeyboardActions.Default,
    leadingIcon: (@Composable () -> Unit)? = null,
    trailingIcon: (@Composable () -> Unit)? = null,
) {
    var focused by remember { mutableStateOf(false) }
    DisposableEffect(Unit) {
        onDispose {
            if (focused) {
                LocalTextInputFocusGuard.setFocused(wasFocused = true, nowFocused = false)
                focused = false
            }
        }
    }
    val bgColor = if (darkTheme) Color(0xFF232630) else Color(0xFFF2F4F8)
    val textColor = if (darkTheme) Color.White else Color(0xFF1D1D1F)
    val placeholderColor = if (darkTheme) Color(0x7AFFFFFF) else Color(0xFF8E8E93)
    val borderColor by animateColorAsState(
        targetValue = if (focused) Color(0xFF007AFF) else if (darkTheme) Color(0x22FFFFFF) else Color(0x14000000),
        label = "apple_tf_border",
    )

    Row(
        modifier = modifier
            .fillMaxWidth()
            .heightIn(min = 46.dp)
            .clip(RoundedCornerShape(14.dp))
            .background(bgColor)
            .border(if (focused) 1.4.dp else 0.8.dp, borderColor, RoundedCornerShape(14.dp))
            .padding(horizontal = 13.dp, vertical = 10.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(8.dp),
    ) {
        if (leadingIcon != null) leadingIcon()
        Box(modifier = Modifier.weight(1f), contentAlignment = Alignment.CenterStart) {
            if (value.isEmpty()) {
                Text(
                    text = placeholder,
                    color = placeholderColor,
                    fontSize = 14.5.sp,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
            }
            BasicTextField(
                value = value,
                onValueChange = onValueChange,
                singleLine = singleLine,
                visualTransformation = visualTransformation,
                keyboardOptions = keyboardOptions,
                keyboardActions = keyboardActions,
                textStyle = TextStyle(
                    color = textColor,
                    fontSize = 14.5.sp,
                    fontWeight = FontWeight.Normal,
                ),
                cursorBrush = SolidColor(Color(0xFF007AFF)),
                modifier = Modifier
                    .fillMaxWidth()
                    .onFocusChanged {
                        val now = it.isFocused
                        LocalTextInputFocusGuard.setFocused(wasFocused = focused, nowFocused = now)
                        focused = now
                    },
            )
        }
        if (trailingIcon != null) trailingIcon()
    }
}

/**
 * Pure Apple iOS Floating Sheet Dialog — replaces native Material3 AlertDialog everywhere on Android.
 */
@Composable
fun AppleModalSheetDialog(
    onDismiss: () -> Unit,
    title: String,
    subtitle: String? = null,
    darkTheme: Boolean = false,
    dismissOnClickOutside: Boolean = true,
    primaryLabel: String? = null,
    primaryEnabled: Boolean = true,
    primaryDestructive: Boolean = false,
    onPrimary: (() -> Unit)? = null,
    secondaryLabel: String? = "取消",
    onSecondary: (() -> Unit)? = onDismiss,
    content: (@Composable ColumnScope.() -> Unit)? = null,
) {
    val cardBg = if (darkTheme) Color(0xF51C1F26) else Color(0xFFFFFFFF)
    val titleColor = if (darkTheme) Color.White else Color(0xFF1D1D1F)
    val subColor = if (darkTheme) Color(0xA6FFFFFF) else Color(0xFF6E6E73)
    val secBg = if (darkTheme) Color(0xFF2B2F3A) else Color(0xFFF0F2F6)
    val secFg = if (darkTheme) Color.White else Color(0xFF1D1D1F)
    val priBg = if (primaryDestructive) Color(0xFFFF3B30) else Color(0xFF007AFF)

    Dialog(
        onDismissRequest = onDismiss,
        properties = DialogProperties(
            usePlatformDefaultWidth = false,
            dismissOnClickOutside = dismissOnClickOutside,
            dismissOnBackPress = dismissOnClickOutside,
        ),
    ) {
        Surface(
            modifier = Modifier
                .fillMaxWidth()
                .padding(horizontal = 24.dp),
            shape = RoundedCornerShape(24.dp),
            color = cardBg,
            border = BorderStroke(0.8.dp, if (darkTheme) Color(0x26FFFFFF) else Color(0x14000000)),
            shadowElevation = 20.dp,
        ) {
            Column(
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(horizontal = 20.dp, vertical = 20.dp),
                verticalArrangement = Arrangement.spacedBy(12.dp),
            ) {
                Column(verticalArrangement = Arrangement.spacedBy(5.dp)) {
                    Text(
                        text = title,
                        color = titleColor,
                        fontSize = 17.5.sp,
                        fontWeight = FontWeight.Bold,
                    )
                    if (!subtitle.isNullOrBlank()) {
                        Text(
                            text = subtitle,
                            color = subColor,
                            fontSize = 13.5.sp,
                            lineHeight = 19.sp,
                        )
                    }
                }
                if (content != null) {
                    Column(verticalArrangement = Arrangement.spacedBy(10.dp), content = content)
                }
                if (primaryLabel != null || secondaryLabel != null) {
                    Spacer(Modifier.height(2.dp))
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.spacedBy(10.dp),
                    ) {
                        if (secondaryLabel != null && onSecondary != null) {
                            Surface(
                                onClick = onSecondary,
                                shape = CircleShape,
                                color = secBg,
                                modifier = Modifier.weight(1f).height(44.dp),
                            ) {
                                Box(modifier = Modifier.fillMaxSize(), contentAlignment = Alignment.Center) {
                                    Text(
                                        text = secondaryLabel,
                                        color = secFg,
                                        fontSize = 14.5.sp,
                                        fontWeight = FontWeight.SemiBold,
                                        textAlign = androidx.compose.ui.text.style.TextAlign.Center,
                                        maxLines = 1,
                                    )
                                }
                            }
                        }
                        if (primaryLabel != null && onPrimary != null) {
                            Surface(
                                onClick = { if (primaryEnabled) onPrimary() },
                                shape = CircleShape,
                                color = if (primaryEnabled) priBg else priBg.copy(alpha = 0.42f),
                                modifier = Modifier.weight(1f).height(44.dp),
                            ) {
                                Box(modifier = Modifier.fillMaxSize(), contentAlignment = Alignment.Center) {
                                    Text(
                                        text = primaryLabel,
                                        color = Color.White,
                                        fontSize = 14.5.sp,
                                        fontWeight = FontWeight.SemiBold,
                                        textAlign = androidx.compose.ui.text.style.TextAlign.Center,
                                        maxLines = 1,
                                    )
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

/**
 * Pure Apple iOS Capsule Button — crisp rounded pill with non-clipping single-line text and smooth press scale.
 */
@Composable
fun AppleCapsuleButton(
    text: String,
    onClick: () -> Unit,
    modifier: Modifier = Modifier,
    enabled: Boolean = true,
    containerColor: Color = Color(0xFF007AFF),
    contentColor: Color = Color.White,
    height: Dp = 44.dp,
    horizontalPadding: Dp = 16.dp,
    fontSizeSp: Float = 14.5f,
    border: BorderStroke? = null,
    leadingIcon: (@Composable () -> Unit)? = null,
) {
    val context = LocalContext.current
    Surface(
        onClick = {
            if (enabled) {
                RemoteHaptics.tick(context)
                onClick()
            }
        },
        shape = CircleShape,
        color = if (enabled) containerColor else containerColor.copy(alpha = 0.42f),
        border = border,
        modifier = modifier.height(height),
    ) {
        Row(
            modifier = Modifier.padding(horizontal = horizontalPadding),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.Center,
        ) {
            if (leadingIcon != null) {
                leadingIcon()
                Spacer(Modifier.width(5.dp))
            }
            Text(
                text = text,
                color = if (enabled) contentColor else contentColor.copy(alpha = 0.7f),
                fontSize = fontSizeSp.sp,
                fontWeight = FontWeight.SemiBold,
                textAlign = androidx.compose.ui.text.style.TextAlign.Center,
                maxLines = 1,
                softWrap = false,
                overflow = TextOverflow.Ellipsis,
            )
        }
    }
}

@Composable
fun RemoteCardGroup(
    modifier: Modifier = Modifier,
    backgroundColor: Color = RemoteColors.CardSurface,
    content: @Composable ColumnScope.() -> Unit,
) {
    Surface(
        modifier = modifier.fillMaxWidth(),
        shape = RoundedCornerShape(16.dp),
        color = backgroundColor,
        border = BorderStroke(0.6.dp, RemoteColors.Divider),
    ) {
        Column(content = content)
    }
}

@Composable
fun RemoteRowDivider() {
    HorizontalDivider(
        color = RemoteColors.Divider,
        thickness = 0.6.dp,
        modifier = Modifier.padding(horizontal = 14.dp),
    )
}

@Composable
fun RemoteNavRow(
    title: String,
    icon: ImageVector? = null,
    subtitle: String? = null,
    valueText: String? = null,
    highlightColor: Color? = null,
    onClick: () -> Unit,
) {
    val fg = highlightColor ?: RemoteColors.TextPrimary
    Row(
        modifier = Modifier
            .fillMaxWidth()
            .clickable(onClick = onClick)
            .padding(horizontal = 14.dp, vertical = 13.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        if (icon != null) {
            Icon(
                icon,
                contentDescription = null,
                tint = fg,
                modifier = Modifier.size(20.dp),
            )
            Spacer(Modifier.width(11.dp))
        }
        Column(modifier = Modifier.weight(1f)) {
            Text(
                text = title,
                color = fg,
                fontSize = 14.5.sp,
                fontWeight = FontWeight.Medium,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
            if (!subtitle.isNullOrBlank()) {
                Spacer(Modifier.height(2.dp))
                Text(
                    text = subtitle,
                    color = RemoteColors.TextSecondary,
                    fontSize = 11.5.sp,
                    lineHeight = 15.sp,
                )
            }
        }
        if (!valueText.isNullOrBlank()) {
            Text(
                text = valueText,
                color = RemoteColors.TextSecondary,
                fontSize = 13.sp,
                maxLines = 1,
            )
            Spacer(Modifier.width(4.dp))
        }
        Icon(
            Icons.AutoMirrored.Rounded.KeyboardArrowRight,
            contentDescription = null,
            tint = RemoteColors.TextSecondary,
            modifier = Modifier.size(18.dp),
        )
    }
}

@Composable
fun RemoteSwitchRow(
    title: String,
    checked: Boolean,
    onCheckedChange: (Boolean) -> Unit,
    icon: ImageVector? = null,
    subtitle: String? = null,
    actionLinkText: String? = null,
    onActionLinkClick: (() -> Unit)? = null,
) {
    val context = LocalContext.current
    Row(
        modifier = Modifier
            .fillMaxWidth()
            .clickable {
                RemoteHaptics.tick(context)
                onCheckedChange(!checked)
            }
            .padding(horizontal = 14.dp, vertical = 12.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        if (icon != null) {
            Icon(
                icon,
                contentDescription = null,
                tint = RemoteColors.TextPrimary,
                modifier = Modifier.size(20.dp),
            )
            Spacer(Modifier.width(11.dp))
        }
        Column(modifier = Modifier.weight(1f)) {
            Text(
                text = title,
                color = RemoteColors.TextPrimary,
                fontSize = 14.5.sp,
                fontWeight = FontWeight.Medium,
            )
            if (!subtitle.isNullOrBlank()) {
                Spacer(Modifier.height(3.dp))
                Text(
                    text = subtitle,
                    color = RemoteColors.TextSecondary,
                    fontSize = 11.5.sp,
                    lineHeight = 15.5.sp,
                )
            }
            if (!actionLinkText.isNullOrBlank() && onActionLinkClick != null) {
                Spacer(Modifier.height(2.dp))
                Text(
                    text = actionLinkText,
                    color = RemoteColors.PrimaryBlue,
                    fontSize = 11.5.sp,
                    fontWeight = FontWeight.Medium,
                    modifier = Modifier.clickable(onClick = onActionLinkClick),
                )
            }
        }
        Spacer(Modifier.width(10.dp))
        AppleCupertinoSwitch(
            checked = checked,
            onCheckedChange = onCheckedChange,
            activeColor = RemoteColors.PrimaryBlue,
            inactiveTrackColor = Color(0xFF2D313B),
        )
    }
}

/**
 * Signature segmented bar with crisp white 10x2dp bottom indicator inside active `#386AF7` pill.
 */
@Composable
fun RemoteSegmentedBar(
    options: List<Pair<String, String?>>,
    selectedIndex: Int,
    onSelect: (Int) -> Unit,
    modifier: Modifier = Modifier,
    height: Dp = 34.dp,
) {
    val context = LocalContext.current
    Surface(
        modifier = modifier
            .fillMaxWidth()
            .height(height),
        shape = RoundedCornerShape(10.dp),
        color = RemoteColors.SegmentTrack,
        border = BorderStroke(0.6.dp, RemoteColors.Divider),
    ) {
        Row(
            modifier = Modifier
                .fillMaxSize()
                .padding(3.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            options.forEachIndexed { idx, (label, sub) ->
                val selected = idx == selectedIndex
                val bg by animateColorAsState(
                    targetValue = if (selected) RemoteColors.PrimaryBlue else Color.Transparent,
                    label = "seg_bg_$idx",
                )
                Box(
                    modifier = Modifier
                        .weight(1f)
                        .fillMaxHeight()
                        .clip(RoundedCornerShape(8.dp))
                        .background(bg)
                        .clickable(
                            interactionSource = remember { MutableInteractionSource() },
                            indication = null,
                        ) {
                            if (idx != selectedIndex) RemoteHaptics.tick(context)
                            onSelect(idx)
                        },
                    contentAlignment = Alignment.Center,
                ) {
                    Column(
                        horizontalAlignment = Alignment.CenterHorizontally,
                        verticalArrangement = Arrangement.Center,
                    ) {
                        Text(
                            text = label,
                            color = if (selected) Color.White else Color(0xCCFFFFFF),
                            fontSize = 13.sp,
                            fontWeight = if (selected) FontWeight.SemiBold else FontWeight.Medium,
                            maxLines = 1,
                        )
                        if (!sub.isNullOrBlank()) {
                            Text(
                                text = sub,
                                color = if (selected) Color(0xDDFFFFFF) else RemoteColors.TextMuted,
                                fontSize = 10.sp,
                                maxLines = 1,
                            )
                        }
                    }
                    if (selected) {
                        Box(
                            modifier = Modifier
                                .align(Alignment.BottomCenter)
                                .padding(bottom = 3.dp)
                                .width(10.dp)
                                .height(2.dp)
                                .clip(CircleShape)
                                .background(Color.White),
                        )
                    }
                }
                if (idx < options.lastIndex && !selected && idx + 1 != selectedIndex) {
                    Box(
                        modifier = Modifier
                            .width(0.6.dp)
                            .height(18.dp)
                            .background(RemoteColors.Divider),
                    )
                }
            }
        }
    }
}

/**
 * Pure Apple iOS Capsule Button — crisp rounded pill with non-clipping single-line text and smooth press scale.
 */
@Composable
fun RemoteQuickTile(
    icon: ImageVector,
    label: String,
    active: Boolean = false,
    onClick: () -> Unit,
) {
    val context = LocalContext.current
    val interactionSource = remember { MutableInteractionSource() }
    val pressed by interactionSource.collectIsPressedAsState()
    val scale by animateFloatAsState(
        targetValue = if (pressed) 0.96f else 1f,
        animationSpec = spring(dampingRatio = 0.72f, stiffness = Spring.StiffnessMediumLow),
        label = "tile_scale",
    )
    val bg by animateColorAsState(
        targetValue = if (active) RemoteColors.PrimaryBlue else RemoteColors.CardSurfaceAlt,
        label = "tile_bg",
    )
    Surface(
        onClick = {
            RemoteHaptics.tick(context)
            onClick()
        },
        interactionSource = interactionSource,
        shape = RoundedCornerShape(14.dp),
        color = bg,
        border = BorderStroke(0.7.dp, if (active) Color(0x40FFFFFF) else RemoteColors.Divider),
        modifier = Modifier
            .size(width = 64.dp, height = 58.dp)
            .graphicsLayer {
                scaleX = scale
                scaleY = scale
            },
    ) {
        Column(
            modifier = Modifier
                .fillMaxSize()
                .padding(horizontal = 4.dp, vertical = 6.dp),
            horizontalAlignment = Alignment.CenterHorizontally,
            verticalArrangement = Arrangement.Center,
        ) {
            Icon(
                icon,
                contentDescription = label,
                tint = Color.White,
                modifier = Modifier.size(19.dp),
            )
            Spacer(Modifier.height(5.dp))
            Text(
                text = label,
                color = if (active) Color.White else Color(0xE6FFFFFF),
                fontSize = 10.5.sp,
                fontWeight = FontWeight.Medium,
                maxLines = 1,
                softWrap = false,
                overflow = TextOverflow.Ellipsis,
            )
        }
    }
}

@Composable
fun RemoteSliderCardRow(
    title: String,
    value: Float,
    valueRange: ClosedFloatingPointRange<Float> = 0f..1f,
    valueLabel: String? = null,
    onValueChange: (Float) -> Unit,
) {
    Column(
        modifier = Modifier
            .fillMaxWidth()
            .padding(horizontal = 14.dp, vertical = 10.dp),
    ) {
        Row(
            modifier = Modifier.fillMaxWidth(),
            horizontalArrangement = Arrangement.SpaceBetween,
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Text(
                text = title,
                color = RemoteColors.TextPrimary,
                fontSize = 14.sp,
                fontWeight = FontWeight.Medium,
            )
            if (valueLabel != null) {
                Text(
                    text = valueLabel,
                    color = RemoteColors.TextSecondary,
                    fontSize = 12.5.sp,
                )
            }
        }
        Spacer(Modifier.height(4.dp))
        AppleCupertinoSlider(
            value = value.coerceIn(valueRange.start, valueRange.endInclusive),
            onValueChange = onValueChange,
            valueRange = valueRange,
        )
    }
}

enum class MouseHighlightZone { LEFT, MIDDLE, RIGHT }

/**
 * Precision-sculpted mouse silhouette for floating mouse buttons & keymap mouse icons.
 * Uses dp.toPx() geometry, symmetric 0.72:1 capsule body with safe stroke inset, and
 * clipPath-masked 44% upper-left / upper-right highlight quadrants.
 */
@Composable
fun SculptedMouseIcon(
    zone: MouseHighlightZone,
    modifier: Modifier = Modifier,
    sizeDp: Dp = 26.dp,
) {
    Canvas(modifier = modifier.size(sizeDp)) {
        val outerStrokePx = (sizeDp * 0.062f).coerceAtLeast(1.3.dp).toPx()
        val seamStrokePx = 1.2.dp.toPx()
        val wheelRimPx = 0.85.dp.toPx()
        val wheelGlowPx = 1.3.dp.toPx()
        val safePad = outerStrokePx / 2f + 0.4.dp.toPx()

        val bodyH = (size.height - safePad * 2f).coerceAtLeast(1.dp.toPx())
        val bodyW = (bodyH * 0.72f).coerceAtMost((size.width - safePad * 2f).coerceAtLeast(1.dp.toPx()))
        val left = (size.width - bodyW) / 2f
        val top = (size.height - bodyH) / 2f
        val cornerR = bodyW * 0.48f
        val centerX = left + bodyW / 2f
        val waistY = top + bodyH * 0.44f

        val bodyPath = Path().apply {
            addRoundRect(
                RoundRect(
                    left = left,
                    top = top,
                    right = left + bodyW,
                    bottom = top + bodyH,
                    cornerRadius = CornerRadius(cornerR, cornerR),
                )
            )
        }

        val bodyFill = Color(0xFFDCE2EC)
        val seamColor = Color(0xFF1F2329)
        val skyBlue = Color(0xFF38BDFF)
        val primaryBlue = RemoteColors.PrimaryBlue
        val activeBrush = Brush.verticalGradient(
            colors = listOf(skyBlue, primaryBlue),
            startY = top,
            endY = waistY,
        )

        // Base symmetric body fill
        drawPath(path = bodyPath, color = bodyFill)

        // Clip quadrant highlights and seam lines cleanly to the exact mouse silhouette
        clipPath(bodyPath) {
            val halfSeam = seamStrokePx / 2f
            when (zone) {
                MouseHighlightZone.LEFT -> {
                    drawRect(
                        brush = activeBrush,
                        topLeft = Offset(left, top),
                        size = Size((centerX - left - halfSeam).coerceAtLeast(0f), waistY - top),
                    )
                }
                MouseHighlightZone.RIGHT -> {
                    drawRect(
                        brush = activeBrush,
                        topLeft = Offset(centerX + halfSeam, top),
                        size = Size((left + bodyW - (centerX + halfSeam)).coerceAtLeast(0f), waistY - top),
                    )
                }
                MouseHighlightZone.MIDDLE -> Unit
            }

            // Centered upper vertical seam (1.2dp)
            drawLine(
                color = seamColor,
                start = Offset(centerX, top),
                end = Offset(centerX, waistY),
                strokeWidth = seamStrokePx,
            )
            // Full-width horizontal waist divider at 44% height
            drawLine(
                color = seamColor,
                start = Offset(left, waistY),
                end = Offset(left + bodyW, waistY),
                strokeWidth = seamStrokePx,
            )
        }

        // Centered vertical capsule scroll wheel (0.20w x 0.23h)
        val wheelW = bodyW * 0.20f
        val wheelH = bodyH * 0.23f
        val wheelX = centerX - wheelW / 2f
        val wheelY = top + bodyH * 0.135f
        val wheelCr = CornerRadius(wheelW / 2f, wheelW / 2f)

        if (zone == MouseHighlightZone.MIDDLE) {
            drawRoundRect(
                color = primaryBlue.copy(alpha = 0.34f),
                topLeft = Offset(wheelX - wheelGlowPx, wheelY - wheelGlowPx),
                size = Size(wheelW + wheelGlowPx * 2f, wheelH + wheelGlowPx * 2f),
                cornerRadius = CornerRadius((wheelW + wheelGlowPx * 2f) / 2f, (wheelW + wheelGlowPx * 2f) / 2f),
            )
            drawRoundRect(
                brush = Brush.verticalGradient(
                    colors = listOf(skyBlue, primaryBlue),
                    startY = wheelY,
                    endY = wheelY + wheelH,
                ),
                topLeft = Offset(wheelX, wheelY),
                size = Size(wheelW, wheelH),
                cornerRadius = wheelCr,
            )
            drawRoundRect(
                color = Color.White.copy(alpha = 0.85f),
                topLeft = Offset(wheelX, wheelY),
                size = Size(wheelW, wheelH),
                cornerRadius = wheelCr,
                style = Stroke(width = wheelRimPx),
            )
        } else {
            drawRoundRect(
                color = Color(0xFF252A33),
                topLeft = Offset(wheelX, wheelY),
                size = Size(wheelW, wheelH),
                cornerRadius = wheelCr,
            )
            drawRoundRect(
                color = Color.White.copy(alpha = 0.62f),
                topLeft = Offset(wheelX, wheelY),
                size = Size(wheelW, wheelH),
                cornerRadius = wheelCr,
                style = Stroke(width = wheelRimPx),
            )
        }

        // Crisp outer rim (never clipped at top/bottom thanks to safePad)
        drawPath(
            path = bodyPath,
            color = Color(0xFF1A1D22),
            style = Stroke(width = outerStrokePx, cap = StrokeCap.Round, join = StrokeJoin.Round),
        )
    }
}
