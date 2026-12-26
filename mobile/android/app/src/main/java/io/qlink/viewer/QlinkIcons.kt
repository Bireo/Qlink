package io.qlink.viewer

import androidx.compose.foundation.Canvas
import androidx.compose.foundation.layout.size
import androidx.compose.runtime.Composable
import androidx.compose.ui.Modifier
import androidx.compose.ui.geometry.CornerRadius
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.BlendMode
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.CompositingStrategy
import androidx.compose.ui.graphics.Path
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.graphics.StrokeJoin
import androidx.compose.ui.graphics.drawscope.DrawScope
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.graphics.drawscope.rotate
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import kotlin.math.PI
import kotlin.math.cos
import kotlin.math.sin

/**
 * Qlink Android Unified Native Vector Icon System (Jetpack Compose Canvas).
 * - Standardized 24dp optical grid with consistent visual weight & safe stroke insets.
 * - All stroke widths, radii, and offsets are computed via dp.toPx() (zero bare px constants).
 */

private fun DrawScope.u(v: Float): Float = (size.minDimension / 24f) * v

private fun DrawScope.iconStrokePx(baseDp: Dp = 1.85.dp): Float {
    val scale = (size.minDimension / 24.dp.toPx()).coerceAtLeast(0.5f)
    return (baseDp.toPx() * scale).coerceAtLeast(1.15.dp.toPx())
}

private fun DrawScope.roundStroke(baseDp: Dp = 1.85.dp): Stroke =
    Stroke(width = iconStrokePx(baseDp), cap = StrokeCap.Round, join = StrokeJoin.Round)

private fun DrawScope.drawTangentArrowHead(
    center: Offset,
    radius: Float,
    endAngleDeg: Float,
    clockwise: Boolean,
    armLength: Float,
    color: Color,
    stroke: Stroke,
) {
    val rad = endAngleDeg * (PI / 180.0)
    val cosA = cos(rad).toFloat()
    val sinA = sin(rad).toFloat()
    val tip = Offset(center.x + radius * cosA, center.y + radius * sinA)
    // Unit tangent along arc direction
    val dir = if (clockwise) 1f else -1f
    val tx = -sinA * dir
    val ty = cosA * dir
    // Unit inward normal
    val nx = -cosA
    val ny = -sinA
    val wingRad = 36.0 * (PI / 180.0)
    val cW = cos(wingRad).toFloat()
    val sW = sin(wingRad).toFloat()
    val p1 = Offset(
        tip.x + (-tx * cW + nx * sW) * armLength,
        tip.y + (-ty * cW + ny * sW) * armLength,
    )
    val p2 = Offset(
        tip.x + (-tx * cW - nx * sW) * armLength,
        tip.y + (-ty * cW - ny * sW) * armLength,
    )
    val path = Path().apply {
        moveTo(p1.x, p1.y)
        lineTo(tip.x, tip.y)
        lineTo(p2.x, p2.y)
    }
    drawPath(path, color = color, style = stroke)
}

// ---------------------------------------------------------------------------
// Core Navigation & Existing Public Icons (100% signature-compatible)
// ---------------------------------------------------------------------------

@Composable
fun QlinkTabDevicesIcon(tint: Color, size: Dp = 22.dp, modifier: Modifier = Modifier) {
    Canvas(
        modifier = modifier
            .size(size)
            .graphicsLayer(compositingStrategy = CompositingStrategy.Offscreen)
    ) {
        val sw = iconStrokePx(1.85.dp)
        val stroke = Stroke(width = sw, cap = StrokeCap.Round, join = StrokeJoin.Round)
        // Laptop screen frame
        drawRoundRect(
            color = tint,
            topLeft = Offset(u(2.6f), u(4.2f)),
            size = Size(u(14.8f), u(10.6f)),
            cornerRadius = CornerRadius(u(2.0f), u(2.0f)),
            style = stroke,
        )
        // Laptop base bar
        drawLine(
            color = tint,
            start = Offset(u(1.4f), u(17.6f)),
            end = Offset(u(13.0f), u(17.6f)),
            strokeWidth = sw * 1.05f,
            cap = StrokeCap.Round,
        )
        // Transparent offscreen cutout halo around phone so laptop border never bleeds through
        drawRoundRect(
            color = Color.Transparent,
            topLeft = Offset(u(13.7f), u(7.3f)),
            size = Size(u(9.1f), u(13.5f)),
            cornerRadius = CornerRadius(u(2.5f), u(2.5f)),
            blendMode = BlendMode.Clear,
        )
        // Plump bottom-right phone silhouette
        drawRoundRect(
            color = tint,
            topLeft = Offset(u(15.0f), u(8.6f)),
            size = Size(u(6.8f), u(11.0f)),
            cornerRadius = CornerRadius(u(1.7f), u(1.7f)),
        )
        // Transparent cutout home bar inside phone (no hardcoded white lines)
        drawLine(
            color = Color.Transparent,
            start = Offset(u(17.1f), u(17.8f)),
            end = Offset(u(19.7f), u(17.8f)),
            strokeWidth = iconStrokePx(1.2.dp),
            cap = StrokeCap.Round,
            blendMode = BlendMode.Clear,
        )
    }
}

@Composable
fun QlinkTabAssistIcon(tint: Color, size: Dp = 21.dp, modifier: Modifier = Modifier) {
    Canvas(modifier = modifier.size(size)) {
        val pad = u(3.0f)
        val gap = u(2.4f)
        val cell = (u(24f) - pad * 2f - gap) / 2f
        val cr = CornerRadius(cell * 0.30f, cell * 0.30f)
        for (row in 0..1) {
            for (col in 0..1) {
                drawRoundRect(
                    color = tint,
                    topLeft = Offset(pad + col * (cell + gap), pad + row * (cell + gap)),
                    size = Size(cell, cell),
                    cornerRadius = cr,
                )
            }
        }
    }
}

@Composable
fun QlinkTabFolderIcon(tint: Color, size: Dp = 22.dp, modifier: Modifier = Modifier) {
    Canvas(
        modifier = modifier
            .size(size)
            .graphicsLayer(compositingStrategy = CompositingStrategy.Offscreen)
    ) {
        val folder = Path().apply {
            moveTo(u(2.8f), u(7.6f))
            lineTo(u(2.8f), u(6.0f))
            quadraticBezierTo(u(2.8f), u(4.2f), u(4.8f), u(4.2f))
            lineTo(u(9.4f), u(4.2f))
            quadraticBezierTo(u(10.6f), u(4.2f), u(11.4f), u(5.3f))
            lineTo(u(12.6f), u(6.9f))
            lineTo(u(19.2f), u(6.9f))
            quadraticBezierTo(u(21.2f), u(6.9f), u(21.2f), u(8.9f))
            lineTo(u(21.2f), u(18.0f))
            quadraticBezierTo(u(21.2f), u(20.0f), u(19.2f), u(20.0f))
            lineTo(u(4.8f), u(20.0f))
            quadraticBezierTo(u(2.8f), u(20.0f), u(2.8f), u(18.0f))
            close()
        }
        drawPath(folder, color = tint)
        // Subtle cutout crease works cleanly on both light and dark surfaces
        drawLine(
            color = Color.Black.copy(alpha = 0.22f),
            start = Offset(u(5.2f), u(9.8f)),
            end = Offset(u(18.8f), u(9.8f)),
            strokeWidth = iconStrokePx(1.1.dp),
            cap = StrokeCap.Round,
            blendMode = BlendMode.DstOut,
        )
    }
}

@Composable
fun QlinkTabProfileIcon(tint: Color, size: Dp = 22.dp, modifier: Modifier = Modifier) {
    Canvas(modifier = modifier.size(size)) {
        drawCircle(
            color = tint,
            radius = u(4.2f),
            center = Offset(u(12.0f), u(7.4f)),
        )
        val body = Path().apply {
            moveTo(u(4.0f), u(19.6f))
            cubicTo(u(4.0f), u(14.8f), u(7.4f), u(13.2f), u(12.0f), u(13.2f))
            cubicTo(u(16.6f), u(13.2f), u(20.0f), u(14.8f), u(20.0f), u(19.6f))
            quadraticBezierTo(u(20.0f), u(20.8f), u(18.6f), u(20.8f))
            lineTo(u(5.4f), u(20.8f))
            quadraticBezierTo(u(4.0f), u(20.8f), u(4.0f), u(19.6f))
            close()
        }
        drawPath(body, color = tint)
    }
}

@Composable
fun QlinkScanQrIcon(tint: Color, size: Dp = 18.dp, modifier: Modifier = Modifier) {
    Canvas(modifier = modifier.size(size)) {
        val stroke = roundStroke(2.0.dp)
        val p = u(3.4f)
        val r = u(2.4f)
        val arm = u(5.2f)
        val e = u(20.6f)
        // Top-left
        drawPath(Path().apply {
            moveTo(p, p + arm); lineTo(p, p + r)
            quadraticBezierTo(p, p, p + r, p); lineTo(p + arm, p)
        }, tint, style = stroke)
        // Top-right
        drawPath(Path().apply {
            moveTo(e - arm, p); lineTo(e - r, p)
            quadraticBezierTo(e, p, e, p + r); lineTo(e, p + arm)
        }, tint, style = stroke)
        // Bottom-left
        drawPath(Path().apply {
            moveTo(p, e - arm); lineTo(p, e - r)
            quadraticBezierTo(p, e, p + r, e); lineTo(p + arm, e)
        }, tint, style = stroke)
        // Bottom-right
        drawPath(Path().apply {
            moveTo(e - arm, e); lineTo(e - r, e)
            quadraticBezierTo(e, e, e, e - r); lineTo(e, e - arm)
        }, tint, style = stroke)
        // Centered scan line
        drawLine(
            color = tint,
            start = Offset(u(5.4f), u(12.0f)),
            end = Offset(u(18.6f), u(12.0f)),
            strokeWidth = iconStrokePx(1.85.dp),
            cap = StrokeCap.Round,
        )
    }
}

@Composable
fun QlinkRefreshIcon(tint: Color, size: Dp = 18.dp, modifier: Modifier = Modifier) {
    Canvas(modifier = modifier.size(size)) {
        val stroke = roundStroke(2.0.dp)
        val radius = u(7.6f)
        val center = Offset(u(12f), u(12f))
        val topLeft = Offset(center.x - radius, center.y - radius)
        val startAngle = 32f
        val sweepAngle = 296f
        val endAngle = startAngle + sweepAngle // 328° (-32°)
        drawArc(
            color = tint,
            startAngle = startAngle,
            sweepAngle = sweepAngle,
            useCenter = false,
            topLeft = topLeft,
            size = Size(radius * 2f, radius * 2f),
            style = stroke,
        )
        drawTangentArrowHead(
            center = center,
            radius = radius,
            endAngleDeg = endAngle,
            clockwise = true,
            armLength = u(3.7f),
            color = tint,
            stroke = stroke,
        )
    }
}

@Composable
fun QlinkSmoothCheckbox(
    checked: Boolean,
    disabled: Boolean = false,
    accentColor: Color = Color(0xFF007AFF),
    size: Dp = 20.dp,
    modifier: Modifier = Modifier,
) {
    Canvas(modifier = modifier.size(size)) {
        val strokeW = iconStrokePx(1.8.dp)
        val inset = strokeW / 2f + 0.4.dp.toPx()
        val side = (this.size.minDimension - inset * 2f).coerceAtLeast(1f)
        val cr = CornerRadius(side * 0.28f, side * 0.28f)
        if (checked) {
            drawRoundRect(
                color = if (disabled) accentColor.copy(alpha = 0.42f) else accentColor,
                topLeft = Offset(inset, inset),
                size = Size(side, side),
                cornerRadius = cr,
            )
            val check = Path().apply {
                moveTo(u(6.4f), u(12.4f))
                lineTo(u(10.3f), u(16.2f))
                lineTo(u(17.7f), u(8.3f))
            }
            drawPath(
                check,
                color = Color.White,
                style = Stroke(width = iconStrokePx(2.2.dp), cap = StrokeCap.Round, join = StrokeJoin.Round),
            )
        } else {
            drawRoundRect(
                color = Color(0xFFC5C9D2),
                topLeft = Offset(inset, inset),
                size = Size(side, side),
                cornerRadius = cr,
                style = Stroke(width = strokeW, cap = StrokeCap.Round, join = StrokeJoin.Round),
            )
        }
    }
}

@Composable
fun QlinkRemoteWindowsIcon(tint: Color, size: Dp = 18.dp, modifier: Modifier = Modifier) {
    // Aligned with rectangle.3.group (3 clean grouped window cards)
    Canvas(modifier = modifier.size(size)) {
        val stroke = roundStroke(1.8.dp)
        val cr = CornerRadius(u(1.8f), u(1.8f))
        // Left vertical window
        drawRoundRect(
            color = tint,
            topLeft = Offset(u(2.6f), u(4.0f)),
            size = Size(u(8.0f), u(16.0f)),
            cornerRadius = cr,
            style = stroke,
        )
        // Top-right window
        drawRoundRect(
            color = tint,
            topLeft = Offset(u(13.4f), u(4.0f)),
            size = Size(u(8.0f), u(6.6f)),
            cornerRadius = cr,
            style = stroke,
        )
        // Bottom-right window
        drawRoundRect(
            color = tint,
            topLeft = Offset(u(13.4f), u(13.4f)),
            size = Size(u(8.0f), u(6.6f)),
            cornerRadius = cr,
            style = stroke,
        )
    }
}

@Composable
fun QlinkRemoteDesktopIcon(tint: Color, size: Dp = 18.dp, modifier: Modifier = Modifier) {
    // Aligned with desktopcomputer (monitor + neck column + stand base)
    Canvas(modifier = modifier.size(size)) {
        val sw = iconStrokePx(1.85.dp)
        val stroke = Stroke(width = sw, cap = StrokeCap.Round, join = StrokeJoin.Round)
        drawRoundRect(
            color = tint,
            topLeft = Offset(u(2.6f), u(3.6f)),
            size = Size(u(18.8f), u(12.8f)),
            cornerRadius = CornerRadius(u(2.2f), u(2.2f)),
            style = stroke,
        )
        // Neck column
        drawLine(
            color = tint,
            start = Offset(u(12.0f), u(16.4f)),
            end = Offset(u(12.0f), u(20.2f)),
            strokeWidth = sw,
            cap = StrokeCap.Round,
        )
        // Stand base
        drawLine(
            color = tint,
            start = Offset(u(7.6f), u(20.4f)),
            end = Offset(u(16.4f), u(20.4f)),
            strokeWidth = sw,
            cap = StrokeCap.Round,
        )
    }
}

@Composable
fun QlinkRemoteKeyboardIcon(tint: Color, size: Dp = 18.dp, modifier: Modifier = Modifier) {
    Canvas(modifier = modifier.size(size)) {
        val sw = iconStrokePx(1.8.dp)
        val stroke = Stroke(width = sw, cap = StrokeCap.Round, join = StrokeJoin.Round)
        drawRoundRect(
            color = tint,
            topLeft = Offset(u(2.2f), u(5.2f)),
            size = Size(u(19.6f), u(13.6f)),
            cornerRadius = CornerRadius(u(2.4f), u(2.4f)),
            style = stroke,
        )
        val dotR = u(0.95f)
        // Row 1 keys (5 symmetric)
        for (i in 0..4) {
            drawCircle(tint, dotR, Offset(u(5.8f + i * 3.1f), u(9.2f)))
        }
        // Row 2 keys (4 symmetric)
        for (i in 0..3) {
            drawCircle(tint, dotR, Offset(u(7.35f + i * 3.1f), u(12.4f)))
        }
        // Spacebar
        drawLine(
            color = tint,
            start = Offset(u(7.8f), u(15.6f)),
            end = Offset(u(16.2f), u(15.6f)),
            strokeWidth = iconStrokePx(1.65.dp),
            cap = StrokeCap.Round,
        )
    }
}

@Composable
fun QlinkRemoteControlsIcon(tint: Color, size: Dp = 18.dp, modifier: Modifier = Modifier) {
    Canvas(modifier = modifier.size(size)) {
        val stroke = roundStroke(1.8.dp)
        // Top toggle pill (thumb left)
        drawRoundRect(
            color = tint,
            topLeft = Offset(u(3.0f), u(4.2f)),
            size = Size(u(18.0f), u(6.2f)),
            cornerRadius = CornerRadius(u(3.1f), u(3.1f)),
            style = stroke,
        )
        drawCircle(tint, u(1.65f), Offset(u(6.8f), u(7.3f)))
        // Bottom toggle pill (thumb right)
        drawRoundRect(
            color = tint,
            topLeft = Offset(u(3.0f), u(13.6f)),
            size = Size(u(18.0f), u(6.2f)),
            cornerRadius = CornerRadius(u(3.1f), u(3.1f)),
            style = stroke,
        )
        drawCircle(tint, u(1.65f), Offset(u(17.2f), u(16.7f)))
    }
}

// ---------------------------------------------------------------------------
// Unified Android Vector Icon Library (24dp grid, consistent stroke & weight)
// ---------------------------------------------------------------------------

@Composable
fun QlinkIconMouse(tint: Color, size: Dp = 20.dp, modifier: Modifier = Modifier) {
    Canvas(modifier = modifier.size(size)) {
        val sw = iconStrokePx(1.85.dp)
        val stroke = Stroke(width = sw, cap = StrokeCap.Round, join = StrokeJoin.Round)
        drawRoundRect(
            color = tint,
            topLeft = Offset(u(5.8f), u(2.6f)),
            size = Size(u(12.4f), u(18.8f)),
            cornerRadius = CornerRadius(u(6.2f), u(6.2f)),
            style = stroke,
        )
        // Scroll wheel stem
        drawLine(
            color = tint,
            start = Offset(u(12.0f), u(6.4f)),
            end = Offset(u(12.0f), u(10.0f)),
            strokeWidth = sw,
            cap = StrokeCap.Round,
        )
    }
}

@Composable
fun QlinkIconTouchHand(tint: Color, size: Dp = 20.dp, modifier: Modifier = Modifier) {
    Canvas(modifier = modifier.size(size)) {
        val sw = iconStrokePx(1.8.dp)
        val stroke = Stroke(width = sw, cap = StrokeCap.Round, join = StrokeJoin.Round)
        // Subtle tap arc above fingertip
        drawArc(
            color = tint,
            startAngle = 210f,
            sweepAngle = 120f,
            useCenter = false,
            topLeft = Offset(u(6.4f), u(1.8f)),
            size = Size(u(8.2f), u(8.2f)),
            style = Stroke(width = iconStrokePx(1.5.dp), cap = StrokeCap.Round),
        )
        // Geometric pointing hand outline
        val hand = Path().apply {
            moveTo(u(9.0f), u(13.8f))
            lineTo(u(9.0f), u(6.8f))
            quadraticBezierTo(u(9.0f), u(5.2f), u(10.5f), u(5.2f))
            quadraticBezierTo(u(12.0f), u(5.2f), u(12.0f), u(6.8f))
            lineTo(u(12.0f), u(11.2f))
            lineTo(u(16.6f), u(11.8f))
            quadraticBezierTo(u(18.8f), u(12.1f), u(18.8f), u(14.5f))
            lineTo(u(18.4f), u(17.8f))
            quadraticBezierTo(u(18.0f), u(21.2f), u(14.4f), u(21.2f))
            lineTo(u(10.8f), u(21.2f))
            quadraticBezierTo(u(8.4f), u(21.2f), u(7.0f), u(19.0f))
            lineTo(u(4.9f), u(15.6f))
            quadraticBezierTo(u(4.1f), u(14.2f), u(5.4f), u(13.3f))
            quadraticBezierTo(u(6.7f), u(12.4f), u(7.8f), u(13.6f))
            lineTo(u(9.0f), u(14.8f))
        }
        drawPath(hand, color = tint, style = stroke)
    }
}

@Composable
fun QlinkIconPointerArrow(tint: Color, size: Dp = 20.dp, modifier: Modifier = Modifier) {
    Canvas(modifier = modifier.size(size)) {
        val stroke = roundStroke(1.85.dp)
        val arrow = Path().apply {
            moveTo(u(5.0f), u(3.4f))
            lineTo(u(5.0f), u(19.0f))
            lineTo(u(9.6f), u(14.8f))
            lineTo(u(13.0f), u(20.6f))
            lineTo(u(15.6f), u(19.2f))
            lineTo(u(12.2f), u(13.6f))
            lineTo(u(18.2f), u(13.6f))
            close()
        }
        drawPath(arrow, color = tint, style = stroke)
    }
}

@Composable
fun QlinkIconPower(tint: Color, size: Dp = 20.dp, modifier: Modifier = Modifier) {
    Canvas(modifier = modifier.size(size)) {
        val sw = iconStrokePx(1.95.dp)
        val stroke = Stroke(width = sw, cap = StrokeCap.Round)
        val pad = u(4.0f)
        drawArc(
            color = tint,
            startAngle = -52f,
            sweepAngle = 284f,
            useCenter = false,
            topLeft = Offset(pad, u(4.8f)),
            size = Size(u(16.0f), u(16.0f)),
            style = stroke,
        )
        drawLine(
            color = tint,
            start = Offset(u(12.0f), u(2.8f)),
            end = Offset(u(12.0f), u(11.4f)),
            strokeWidth = sw,
            cap = StrokeCap.Round,
        )
    }
}

@Composable
fun QlinkIconRotateScreen(tint: Color, size: Dp = 20.dp, modifier: Modifier = Modifier) {
    Canvas(modifier = modifier.size(size)) {
        val sw = iconStrokePx(1.8.dp)
        val stroke = Stroke(width = sw, cap = StrokeCap.Round, join = StrokeJoin.Round)
        // Portrait phone frame on left-bottom
        drawRoundRect(
            color = tint,
            topLeft = Offset(u(3.2f), u(8.6f)),
            size = Size(u(11.2f), u(12.0f)),
            cornerRadius = CornerRadius(u(2.0f), u(2.0f)),
            style = stroke,
        )
        // Curved clockwise rotation arc at top-right
        val center = Offset(u(13.0f), u(11.0f))
        val radius = u(7.8f)
        drawArc(
            color = tint,
            startAngle = -105f,
            sweepAngle = 92f,
            useCenter = false,
            topLeft = Offset(center.x - radius, center.y - radius),
            size = Size(radius * 2f, radius * 2f),
            style = stroke,
        )
        drawTangentArrowHead(
            center = center,
            radius = radius,
            endAngleDeg = -13f,
            clockwise = true,
            armLength = u(3.2f),
            color = tint,
            stroke = stroke,
        )
    }
}

@Composable
fun QlinkIconVolumeOn(tint: Color, size: Dp = 20.dp, modifier: Modifier = Modifier) {
    Canvas(modifier = modifier.size(size)) {
        val sw = iconStrokePx(1.85.dp)
        val stroke = Stroke(width = sw, cap = StrokeCap.Round, join = StrokeJoin.Round)
        val speaker = Path().apply {
            moveTo(u(3.0f), u(9.2f))
            lineTo(u(6.8f), u(9.2f))
            lineTo(u(11.8f), u(5.0f))
            lineTo(u(11.8f), u(19.0f))
            lineTo(u(6.8f), u(14.8f))
            lineTo(u(3.0f), u(14.8f))
            close()
        }
        drawPath(speaker, color = tint, style = stroke)
        // Inner wave
        drawArc(
            color = tint,
            startAngle = -45f,
            sweepAngle = 90f,
            useCenter = false,
            topLeft = Offset(u(11.6f), u(8.0f)),
            size = Size(u(6.0f), u(8.0f)),
            style = stroke,
        )
        // Outer wave
        drawArc(
            color = tint,
            startAngle = -48f,
            sweepAngle = 96f,
            useCenter = false,
            topLeft = Offset(u(12.2f), u(5.2f)),
            size = Size(u(9.0f), u(13.6f)),
            style = stroke,
        )
    }
}

@Composable
fun QlinkIconVolumeOff(tint: Color, size: Dp = 20.dp, modifier: Modifier = Modifier) {
    Canvas(modifier = modifier.size(size)) {
        val sw = iconStrokePx(1.85.dp)
        val stroke = Stroke(width = sw, cap = StrokeCap.Round, join = StrokeJoin.Round)
        val speaker = Path().apply {
            moveTo(u(3.0f), u(9.2f))
            lineTo(u(6.8f), u(9.2f))
            lineTo(u(11.8f), u(5.0f))
            lineTo(u(11.8f), u(19.0f))
            lineTo(u(6.8f), u(14.8f))
            lineTo(u(3.0f), u(14.8f))
            close()
        }
        drawPath(speaker, color = tint, style = stroke)
        // Mute X
        drawLine(tint, Offset(u(15.4f), u(9.2f)), Offset(u(20.8f), u(14.8f)), sw, cap = StrokeCap.Round)
        drawLine(tint, Offset(u(20.8f), u(9.2f)), Offset(u(15.4f), u(14.8f)), sw, cap = StrokeCap.Round)
    }
}

@Composable
fun QlinkIconMicOn(tint: Color, size: Dp = 20.dp, modifier: Modifier = Modifier) {
    Canvas(modifier = modifier.size(size)) {
        val sw = iconStrokePx(1.85.dp)
        val stroke = Stroke(width = sw, cap = StrokeCap.Round, join = StrokeJoin.Round)
        // Capsule body
        drawRoundRect(
            color = tint,
            topLeft = Offset(u(8.8f), u(3.0f)),
            size = Size(u(6.4f), u(10.6f)),
            cornerRadius = CornerRadius(u(3.2f), u(3.2f)),
            style = stroke,
        )
        // Cradle U-arc
        drawArc(
            color = tint,
            startAngle = 0f,
            sweepAngle = 180f,
            useCenter = false,
            topLeft = Offset(u(5.4f), u(6.2f)),
            size = Size(u(13.2f), u(11.0f)),
            style = stroke,
        )
        // Stand stem & base
        drawLine(tint, Offset(u(12.0f), u(17.2f)), Offset(u(12.0f), u(20.8f)), sw, cap = StrokeCap.Round)
        drawLine(tint, Offset(u(8.6f), u(20.8f)), Offset(u(15.4f), u(20.8f)), sw, cap = StrokeCap.Round)
    }
}

@Composable
fun QlinkIconMicOff(tint: Color, size: Dp = 20.dp, modifier: Modifier = Modifier) {
    Canvas(
        modifier = modifier
            .size(size)
            .graphicsLayer(compositingStrategy = CompositingStrategy.Offscreen)
    ) {
        val sw = iconStrokePx(1.85.dp)
        val stroke = Stroke(width = sw, cap = StrokeCap.Round, join = StrokeJoin.Round)
        drawRoundRect(
            color = tint,
            topLeft = Offset(u(8.8f), u(3.0f)),
            size = Size(u(6.4f), u(10.6f)),
            cornerRadius = CornerRadius(u(3.2f), u(3.2f)),
            style = stroke,
        )
        drawArc(
            color = tint,
            startAngle = 0f,
            sweepAngle = 180f,
            useCenter = false,
            topLeft = Offset(u(5.4f), u(6.2f)),
            size = Size(u(13.2f), u(11.0f)),
            style = stroke,
        )
        drawLine(tint, Offset(u(12.0f), u(17.2f)), Offset(u(12.0f), u(20.8f)), sw, cap = StrokeCap.Round)
        drawLine(tint, Offset(u(8.6f), u(20.8f)), Offset(u(15.4f), u(20.8f)), sw, cap = StrokeCap.Round)
        // Clean transparent cutout halo under diagonal slash
        drawLine(
            color = Color.Transparent,
            start = Offset(u(3.6f), u(3.6f)),
            end = Offset(u(20.4f), u(20.4f)),
            strokeWidth = sw * 2.1f,
            cap = StrokeCap.Round,
            blendMode = BlendMode.Clear,
        )
        drawLine(tint, Offset(u(3.6f), u(3.6f)), Offset(u(20.4f), u(20.4f)), sw, cap = StrokeCap.Round)
    }
}

@Composable
fun QlinkIconEye(tint: Color, size: Dp = 20.dp, modifier: Modifier = Modifier) {
    Canvas(modifier = modifier.size(size)) {
        val stroke = roundStroke(1.85.dp)
        val eye = Path().apply {
            moveTo(u(2.2f), u(12.0f))
            cubicTo(u(5.0f), u(6.4f), u(9.0f), u(5.2f), u(12.0f), u(5.2f))
            cubicTo(u(15.0f), u(5.2f), u(19.0f), u(6.4f), u(21.8f), u(12.0f))
            cubicTo(u(19.0f), u(17.6f), u(15.0f), u(18.8f), u(12.0f), u(18.8f))
            cubicTo(u(9.0f), u(18.8f), u(5.0f), u(17.6f), u(2.2f), u(12.0f))
            close()
        }
        drawPath(eye, color = tint, style = stroke)
        drawCircle(tint, radius = u(2.9f), center = Offset(u(12.0f), u(12.0f)), style = stroke)
    }
}

@Composable
fun QlinkIconEyeOff(tint: Color, size: Dp = 20.dp, modifier: Modifier = Modifier) {
    Canvas(
        modifier = modifier
            .size(size)
            .graphicsLayer(compositingStrategy = CompositingStrategy.Offscreen)
    ) {
        val sw = iconStrokePx(1.85.dp)
        val stroke = Stroke(width = sw, cap = StrokeCap.Round, join = StrokeJoin.Round)
        val eye = Path().apply {
            moveTo(u(2.2f), u(12.0f))
            cubicTo(u(5.0f), u(6.4f), u(9.0f), u(5.2f), u(12.0f), u(5.2f))
            cubicTo(u(15.0f), u(5.2f), u(19.0f), u(6.4f), u(21.8f), u(12.0f))
            cubicTo(u(19.0f), u(17.6f), u(15.0f), u(18.8f), u(12.0f), u(18.8f))
            cubicTo(u(9.0f), u(18.8f), u(5.0f), u(17.6f), u(2.2f), u(12.0f))
            close()
        }
        drawPath(eye, color = tint, style = stroke)
        drawCircle(tint, radius = u(2.9f), center = Offset(u(12.0f), u(12.0f)), style = stroke)
        // Cutout halo + slash
        drawLine(
            color = Color.Transparent,
            start = Offset(u(3.6f), u(3.6f)),
            end = Offset(u(20.4f), u(20.4f)),
            strokeWidth = sw * 2.1f,
            cap = StrokeCap.Round,
            blendMode = BlendMode.Clear,
        )
        drawLine(tint, Offset(u(3.6f), u(3.6f)), Offset(u(20.4f), u(20.4f)), sw, cap = StrokeCap.Round)
    }
}

@Composable
fun QlinkIconDisplays(tint: Color, size: Dp = 20.dp, modifier: Modifier = Modifier) {
    Canvas(
        modifier = modifier
            .size(size)
            .graphicsLayer(compositingStrategy = CompositingStrategy.Offscreen)
    ) {
        val sw = iconStrokePx(1.8.dp)
        val stroke = Stroke(width = sw, cap = StrokeCap.Round, join = StrokeJoin.Round)
        // Rear display (top-right offset)
        drawRoundRect(
            color = tint,
            topLeft = Offset(u(6.4f), u(3.0f)),
            size = Size(u(15.0f), u(10.6f)),
            cornerRadius = CornerRadius(u(2.0f), u(2.0f)),
            style = stroke,
        )
        // Clear cutout around front display so rear lines never bleed through
        drawRoundRect(
            color = Color.Transparent,
            topLeft = Offset(u(1.6f), u(6.4f)),
            size = Size(u(17.0f), u(12.6f)),
            cornerRadius = CornerRadius(u(2.4f), u(2.4f)),
            blendMode = BlendMode.Clear,
        )
        // Front display
        drawRoundRect(
            color = tint,
            topLeft = Offset(u(2.6f), u(7.4f)),
            size = Size(u(15.0f), u(10.6f)),
            cornerRadius = CornerRadius(u(2.0f), u(2.0f)),
            style = stroke,
        )
        // Stand under front display
        drawLine(tint, Offset(u(10.1f), u(18.0f)), Offset(u(10.1f), u(20.8f)), sw, cap = StrokeCap.Round)
        drawLine(tint, Offset(u(6.6f), u(20.8f)), Offset(u(13.6f), u(20.8f)), sw, cap = StrokeCap.Round)
    }
}

@Composable
fun QlinkIconGamepad(tint: Color, size: Dp = 20.dp, modifier: Modifier = Modifier) {
    Canvas(modifier = modifier.size(size)) {
        val sw = iconStrokePx(1.8.dp)
        val stroke = Stroke(width = sw, cap = StrokeCap.Round, join = StrokeJoin.Round)
        // Ergonomic controller silhouette
        val pad = Path().apply {
            moveTo(u(6.4f), u(6.6f))
            lineTo(u(17.6f), u(6.6f))
            cubicTo(u(20.6f), u(6.6f), u(21.8f), u(9.8f), u(21.2f), u(15.2f))
            cubicTo(u(20.8f), u(18.4f), u(18.6f), u(19.4f), u(16.8f), u(17.6f))
            lineTo(u(14.8f), u(15.6f))
            lineTo(u(9.2f), u(15.6f))
            lineTo(u(7.2f), u(17.6f))
            cubicTo(u(5.4f), u(19.4f), u(3.2f), u(18.4f), u(2.8f), u(15.2f))
            cubicTo(u(2.2f), u(9.8f), u(3.4f), u(6.6f), u(6.4f), u(6.6f))
            close()
        }
        drawPath(pad, color = tint, style = stroke)
        // Left D-pad cross
        val dSw = iconStrokePx(1.65.dp)
        drawLine(tint, Offset(u(6.2f), u(11.2f)), Offset(u(9.8f), u(11.2f)), dSw, cap = StrokeCap.Round)
        drawLine(tint, Offset(u(8.0f), u(9.4f)), Offset(u(8.0f), u(13.0f)), dSw, cap = StrokeCap.Round)
        // Right action buttons
        drawCircle(tint, radius = u(1.05f), center = Offset(u(15.4f), u(12.2f)))
        drawCircle(tint, radius = u(1.05f), center = Offset(u(17.8f), u(10.2f)))
    }
}

@Composable
fun QlinkIconKeymap(tint: Color, size: Dp = 20.dp, modifier: Modifier = Modifier) {
    Canvas(modifier = modifier.size(size)) {
        val sw = iconStrokePx(1.8.dp)
        val stroke = Stroke(width = sw, cap = StrokeCap.Round, join = StrokeJoin.Round)
        // Outer rounded keycap shell
        drawRoundRect(
            color = tint,
            topLeft = Offset(u(3.2f), u(3.2f)),
            size = Size(u(17.6f), u(17.6f)),
            cornerRadius = CornerRadius(u(4.0f), u(4.0f)),
            style = stroke,
        )
        // Inner "A" key glyph
        val glyph = Path().apply {
            moveTo(u(8.8f), u(15.4f))
            lineTo(u(12.0f), u(8.2f))
            lineTo(u(15.2f), u(15.4f))
        }
        drawPath(glyph, color = tint, style = stroke)
        drawLine(tint, Offset(u(9.9f), u(13.3f)), Offset(u(14.1f), u(13.3f)), iconStrokePx(1.6.dp), cap = StrokeCap.Round)
    }
}

@Composable
fun QlinkIconQuality(tint: Color, size: Dp = 20.dp, modifier: Modifier = Modifier) {
    Canvas(modifier = modifier.size(size)) {
        val sw = iconStrokePx(1.8.dp)
        val stroke = Stroke(width = sw, cap = StrokeCap.Round, join = StrokeJoin.Round)
        // Rounded video quality frame
        drawRoundRect(
            color = tint,
            topLeft = Offset(u(2.4f), u(4.6f)),
            size = Size(u(19.2f), u(14.8f)),
            cornerRadius = CornerRadius(u(3.0f), u(3.0f)),
            style = stroke,
        )
        // Crisp geometric "HD" strokes inside frame
        val letterSw = iconStrokePx(1.65.dp)
        // H
        drawLine(tint, Offset(u(6.4f), u(8.8f)), Offset(u(6.4f), u(15.2f)), letterSw, cap = StrokeCap.Round)
        drawLine(tint, Offset(u(10.6f), u(8.8f)), Offset(u(10.6f), u(15.2f)), letterSw, cap = StrokeCap.Round)
        drawLine(tint, Offset(u(6.4f), u(12.0f)), Offset(u(10.6f), u(12.0f)), letterSw, cap = StrokeCap.Round)
        // D
        val dPath = Path().apply {
            moveTo(u(13.6f), u(8.8f))
            lineTo(u(13.6f), u(15.2f))
            lineTo(u(15.4f), u(15.2f))
            cubicTo(u(18.0f), u(15.2f), u(18.0f), u(8.8f), u(15.4f), u(8.8f))
            close()
        }
        drawPath(dPath, color = tint, style = Stroke(width = letterSw, cap = StrokeCap.Round, join = StrokeJoin.Round))
    }
}

@Composable
fun QlinkIconShieldCheck(tint: Color, size: Dp = 20.dp, modifier: Modifier = Modifier) {
    Canvas(modifier = modifier.size(size)) {
        val stroke = roundStroke(1.85.dp)
        val shield = Path().apply {
            moveTo(u(12.0f), u(2.8f))
            lineTo(u(19.6f), u(5.8f))
            lineTo(u(19.6f), u(11.4f))
            cubicTo(u(19.6f), u(16.4f), u(16.2f), u(19.8f), u(12.0f), u(21.2f))
            cubicTo(u(7.8f), u(19.8f), u(4.4f), u(16.4f), u(4.4f), u(11.4f))
            lineTo(u(4.4f), u(5.8f))
            close()
        }
        drawPath(shield, color = tint, style = stroke)
        val check = Path().apply {
            moveTo(u(8.6f), u(12.0f))
            lineTo(u(11.0f), u(14.4f))
            lineTo(u(15.8f), u(9.4f))
        }
        drawPath(check, color = tint, style = stroke)
    }
}

@Composable
fun QlinkIconTools(tint: Color, size: Dp = 20.dp, modifier: Modifier = Modifier) {
    Canvas(modifier = modifier.size(size)) {
        val stroke = roundStroke(1.8.dp)
        rotate(degrees = 45f, pivot = Offset(u(12f), u(12f))) {
            val wrench = Path().apply {
                // Open-end jaw top-left tip -> inner U-notch -> top-right tip
                moveTo(u(9.6f), u(3.2f))
                lineTo(u(9.6f), u(6.6f))
                quadraticBezierTo(u(9.6f), u(8.0f), u(12.0f), u(8.0f))
                quadraticBezierTo(u(14.4f), u(8.0f), u(14.4f), u(6.6f))
                lineTo(u(14.4f), u(3.2f))
                // Outer right head curve down into shaft
                cubicTo(u(16.9f), u(4.2f), u(17.2f), u(8.4f), u(14.0f), u(10.4f))
                lineTo(u(14.0f), u(19.0f))
                // Rounded bottom handle end
                cubicTo(u(14.0f), u(21.2f), u(10.0f), u(21.2f), u(10.0f), u(19.0f))
                lineTo(u(10.0f), u(10.4f))
                // Outer left head curve back up to top-left tip
                cubicTo(u(6.8f), u(8.4f), u(7.1f), u(4.2f), u(9.6f), u(3.2f))
                close()
            }
            drawPath(wrench, color = tint, style = stroke)
        }
    }
}

@Composable
fun QlinkIconClipboard(tint: Color, size: Dp = 20.dp, modifier: Modifier = Modifier) {
    Canvas(modifier = modifier.size(size)) {
        val sw = iconStrokePx(1.8.dp)
        val stroke = Stroke(width = sw, cap = StrokeCap.Round, join = StrokeJoin.Round)
        // Top clasp
        drawRoundRect(
            color = tint,
            topLeft = Offset(u(8.4f), u(2.6f)),
            size = Size(u(7.2f), u(3.4f)),
            cornerRadius = CornerRadius(u(1.4f), u(1.4f)),
            style = stroke,
        )
        // Board outline (starting/ending cleanly at clasp sides)
        val board = Path().apply {
            moveTo(u(8.4f), u(4.6f))
            lineTo(u(6.0f), u(4.6f))
            quadraticBezierTo(u(4.4f), u(4.6f), u(4.4f), u(6.2f))
            lineTo(u(4.4f), u(19.4f))
            quadraticBezierTo(u(4.4f), u(21.0f), u(6.0f), u(21.0f))
            lineTo(u(18.0f), u(21.0f))
            quadraticBezierTo(u(19.6f), u(21.0f), u(19.6f), u(19.4f))
            lineTo(u(19.6f), u(6.2f))
            quadraticBezierTo(u(19.6f), u(4.6f), u(18.0f), u(4.6f))
            lineTo(u(15.6f), u(4.6f))
        }
        drawPath(board, color = tint, style = stroke)
        // Clean inner lines
        drawLine(tint, Offset(u(8.2f), u(11.0f)), Offset(u(15.8f), u(11.0f)), sw, cap = StrokeCap.Round)
        drawLine(tint, Offset(u(8.2f), u(15.0f)), Offset(u(13.8f), u(15.0f)), sw, cap = StrokeCap.Round)
    }
}

@Composable
fun QlinkIconLock(tint: Color, size: Dp = 20.dp, modifier: Modifier = Modifier) {
    Canvas(modifier = modifier.size(size)) {
        val sw = iconStrokePx(1.85.dp)
        val stroke = Stroke(width = sw, cap = StrokeCap.Round, join = StrokeJoin.Round)
        // Shackle arch
        drawArc(
            color = tint,
            startAngle = 180f,
            sweepAngle = 180f,
            useCenter = false,
            topLeft = Offset(u(7.6f), u(3.2f)),
            size = Size(u(8.8f), u(8.6f)),
            style = stroke,
        )
        drawLine(tint, Offset(u(7.6f), u(7.5f)), Offset(u(7.6f), u(10.4f)), sw, cap = StrokeCap.Round)
        drawLine(tint, Offset(u(16.4f), u(7.5f)), Offset(u(16.4f), u(10.4f)), sw, cap = StrokeCap.Round)
        // Lock body
        drawRoundRect(
            color = tint,
            topLeft = Offset(u(4.4f), u(10.4f)),
            size = Size(u(15.2f), u(10.4f)),
            cornerRadius = CornerRadius(u(2.6f), u(2.6f)),
            style = stroke,
        )
        // Keyhole dot
        drawCircle(tint, radius = u(1.3f), center = Offset(u(12.0f), u(15.6f)))
    }
}

@Composable
fun QlinkIconUnlock(tint: Color, size: Dp = 20.dp, modifier: Modifier = Modifier) {
    Canvas(modifier = modifier.size(size)) {
        val sw = iconStrokePx(1.85.dp)
        val stroke = Stroke(width = sw, cap = StrokeCap.Round, join = StrokeJoin.Round)
        // Open shackle arch (right side raised)
        drawArc(
            color = tint,
            startAngle = 180f,
            sweepAngle = 148f,
            useCenter = false,
            topLeft = Offset(u(7.6f), u(3.0f)),
            size = Size(u(8.8f), u(8.6f)),
            style = stroke,
        )
        drawLine(tint, Offset(u(7.6f), u(7.3f)), Offset(u(7.6f), u(10.4f)), sw, cap = StrokeCap.Round)
        // Lock body
        drawRoundRect(
            color = tint,
            topLeft = Offset(u(4.4f), u(10.4f)),
            size = Size(u(15.2f), u(10.4f)),
            cornerRadius = CornerRadius(u(2.6f), u(2.6f)),
            style = stroke,
        )
        // Keyhole dot
        drawCircle(tint, radius = u(1.3f), center = Offset(u(12.0f), u(15.6f)))
    }
}

@Composable
fun QlinkIconTerminal(tint: Color, size: Dp = 20.dp, modifier: Modifier = Modifier) {
    Canvas(modifier = modifier.size(size)) {
        val sw = iconStrokePx(1.85.dp)
        val stroke = Stroke(width = sw, cap = StrokeCap.Round, join = StrokeJoin.Round)
        drawRoundRect(
            color = tint,
            topLeft = Offset(u(2.6f), u(4.2f)),
            size = Size(u(18.8f), u(15.6f)),
            cornerRadius = CornerRadius(u(2.8f), u(2.8f)),
            style = stroke,
        )
        val chevron = Path().apply {
            moveTo(u(6.8f), u(9.4f))
            lineTo(u(10.0f), u(12.2f))
            lineTo(u(6.8f), u(15.0f))
        }
        drawPath(chevron, color = tint, style = stroke)
        drawLine(tint, Offset(u(12.2f), u(15.0f)), Offset(u(16.8f), u(15.0f)), sw, cap = StrokeCap.Round)
    }
}

@Composable
fun QlinkIconTrash(tint: Color, size: Dp = 20.dp, modifier: Modifier = Modifier) {
    Canvas(modifier = modifier.size(size)) {
        val sw = iconStrokePx(1.85.dp)
        val stroke = Stroke(width = sw, cap = StrokeCap.Round, join = StrokeJoin.Round)
        // Top handle
        val handle = Path().apply {
            moveTo(u(9.0f), u(6.2f))
            lineTo(u(9.0f), u(4.4f))
            quadraticBezierTo(u(9.0f), u(3.2f), u(10.2f), u(3.2f))
            lineTo(u(13.8f), u(3.2f))
            quadraticBezierTo(u(15.0f), u(3.2f), u(15.0f), u(4.4f))
            lineTo(u(15.0f), u(6.2f))
        }
        drawPath(handle, color = tint, style = stroke)
        // Lid bar
        drawLine(tint, Offset(u(3.8f), u(6.4f)), Offset(u(20.2f), u(6.4f)), sw, cap = StrokeCap.Round)
        // Tapered bin body
        val bin = Path().apply {
            moveTo(u(5.6f), u(6.4f))
            lineTo(u(6.7f), u(18.8f))
            quadraticBezierTo(u(6.9f), u(20.6f), u(8.7f), u(20.6f))
            lineTo(u(15.3f), u(20.6f))
            quadraticBezierTo(u(17.1f), u(20.6f), u(17.3f), u(18.8f))
            lineTo(u(18.4f), u(6.4f))
        }
        drawPath(bin, color = tint, style = stroke)
        // Inner vertical ribs
        drawLine(tint, Offset(u(10.0f), u(10.4f)), Offset(u(10.3f), u(16.8f)), iconStrokePx(1.65.dp), cap = StrokeCap.Round)
        drawLine(tint, Offset(u(14.0f), u(10.4f)), Offset(u(13.7f), u(16.8f)), iconStrokePx(1.65.dp), cap = StrokeCap.Round)
    }
}

@Composable
fun QlinkIconPip(tint: Color, size: Dp = 20.dp, modifier: Modifier = Modifier) {
    Canvas(modifier = modifier.size(size)) {
        val stroke = roundStroke(1.8.dp)
        drawRoundRect(
            color = tint,
            topLeft = Offset(u(2.6f), u(4.2f)),
            size = Size(u(18.8f), u(15.6f)),
            cornerRadius = CornerRadius(u(2.6f), u(2.6f)),
            style = stroke,
        )
        // Solid inset PiP window at bottom-right
        drawRoundRect(
            color = tint,
            topLeft = Offset(u(11.4f), u(11.4f)),
            size = Size(u(7.4f), u(5.8f)),
            cornerRadius = CornerRadius(u(1.4f), u(1.4f)),
        )
    }
}

@Composable
fun QlinkIconFullscreen(tint: Color, size: Dp = 20.dp, modifier: Modifier = Modifier) {
    Canvas(modifier = modifier.size(size)) {
        val stroke = roundStroke(1.9.dp)
        val p = u(3.6f)
        val e = u(20.4f)
        val r = u(1.8f)
        val arm = u(5.4f)
        // Top-left
        drawPath(Path().apply {
            moveTo(p, p + arm); lineTo(p, p + r)
            quadraticBezierTo(p, p, p + r, p); lineTo(p + arm, p)
        }, tint, style = stroke)
        // Top-right
        drawPath(Path().apply {
            moveTo(e - arm, p); lineTo(e - r, p)
            quadraticBezierTo(e, p, e, p + r); lineTo(e, p + arm)
        }, tint, style = stroke)
        // Bottom-left
        drawPath(Path().apply {
            moveTo(p, e - arm); lineTo(p, e - r)
            quadraticBezierTo(p, e, p + r, e); lineTo(p + arm, e)
        }, tint, style = stroke)
        // Bottom-right
        drawPath(Path().apply {
            moveTo(e - arm, e); lineTo(e - r, e)
            quadraticBezierTo(e, e, e, e - r); lineTo(e, e - arm)
        }, tint, style = stroke)
    }
}

@Composable
fun QlinkIconRefreshReset(tint: Color, size: Dp = 20.dp, modifier: Modifier = Modifier) {
    Canvas(modifier = modifier.size(size)) {
        val stroke = roundStroke(1.9.dp)
        val radius = u(7.6f)
        val center = Offset(u(12f), u(12f))
        val topLeft = Offset(center.x - radius, center.y - radius)
        // Counter-clockwise reset arc ending cleanly at upper-left (-148°)
        val startAngle = 148f
        val sweepAngle = -296f
        val endAngle = startAngle + sweepAngle // -148°
        drawArc(
            color = tint,
            startAngle = startAngle,
            sweepAngle = sweepAngle,
            useCenter = false,
            topLeft = topLeft,
            size = Size(radius * 2f, radius * 2f),
            style = stroke,
        )
        drawTangentArrowHead(
            center = center,
            radius = radius,
            endAngleDeg = endAngle,
            clockwise = false,
            armLength = u(3.6f),
            color = tint,
            stroke = stroke,
        )
    }
}

@Composable
fun QlinkIconSettings(tint: Color, size: Dp = 20.dp, modifier: Modifier = Modifier) {
    Canvas(modifier = modifier.size(size)) {
        val sw = iconStrokePx(1.8.dp)
        val stroke = Stroke(width = sw, cap = StrokeCap.Round, join = StrokeJoin.Round)
        val cx = u(12f)
        val cy = u(12f)
        // Inner axle ring
        drawCircle(tint, radius = u(3.0f), center = Offset(cx, cy), style = stroke)
        // Outer gear body ring
        drawCircle(tint, radius = u(6.4f), center = Offset(cx, cy), style = stroke)
        // 8 symmetric radial gear teeth
        for (i in 0 until 8) {
            val angle = i * (PI / 4.0)
            val cosA = cos(angle).toFloat()
            val sinA = sin(angle).toFloat()
            drawLine(
                color = tint,
                start = Offset(cx + cosA * u(6.6f), cy + sinA * u(6.6f)),
                end = Offset(cx + cosA * u(9.2f), cy + sinA * u(9.2f)),
                strokeWidth = iconStrokePx(2.15.dp),
                cap = StrokeCap.Round,
            )
        }
    }
}

@Composable
fun QlinkIconEdit(tint: Color, size: Dp = 20.dp, modifier: Modifier = Modifier) {
    Canvas(modifier = modifier.size(size)) {
        val sw = iconStrokePx(1.8.dp)
        val stroke = Stroke(width = sw, cap = StrokeCap.Round, join = StrokeJoin.Round)
        val pencil = Path().apply {
            moveTo(u(15.6f), u(3.6f))
            lineTo(u(20.4f), u(8.4f))
            lineTo(u(9.0f), u(19.8f))
            lineTo(u(4.0f), u(20.4f))
            lineTo(u(4.6f), u(15.4f))
            close()
        }
        drawPath(pencil, color = tint, style = stroke)
        drawLine(tint, Offset(u(13.2f), u(6.0f)), Offset(u(18.0f), u(10.8f)), sw, cap = StrokeCap.Round)
    }
}

@Composable
fun QlinkIconCheck(tint: Color, size: Dp = 20.dp, modifier: Modifier = Modifier) {
    Canvas(modifier = modifier.size(size)) {
        val stroke = roundStroke(2.1.dp)
        val check = Path().apply {
            moveTo(u(4.8f), u(12.6f))
            lineTo(u(9.8f), u(17.4f))
            lineTo(u(19.2f), u(7.2f))
        }
        drawPath(check, color = tint, style = stroke)
    }
}

@Composable
fun QlinkIconClose(tint: Color, size: Dp = 20.dp, modifier: Modifier = Modifier) {
    Canvas(modifier = modifier.size(size)) {
        val sw = iconStrokePx(2.0.dp)
        drawLine(tint, Offset(u(6.0f), u(6.0f)), Offset(u(18.0f), u(18.0f)), sw, cap = StrokeCap.Round)
        drawLine(tint, Offset(u(18.0f), u(6.0f)), Offset(u(6.0f), u(18.0f)), sw, cap = StrokeCap.Round)
    }
}

@Composable
fun QlinkIconDesktopDevice(tint: Color, size: Dp = 20.dp, modifier: Modifier = Modifier) {
    QlinkRemoteDesktopIcon(tint = tint, size = size, modifier = modifier)
}

@Composable
fun QlinkIconMobileDevice(tint: Color, size: Dp = 20.dp, modifier: Modifier = Modifier) {
    Canvas(modifier = modifier.size(size)) {
        val sw = iconStrokePx(1.85.dp)
        val stroke = Stroke(width = sw, cap = StrokeCap.Round, join = StrokeJoin.Round)
        drawRoundRect(
            color = tint,
            topLeft = Offset(u(6.0f), u(2.6f)),
            size = Size(u(12.0f), u(18.8f)),
            cornerRadius = CornerRadius(u(2.6f), u(2.6f)),
            style = stroke,
        )
        // Bottom home indicator bar
        drawLine(
            color = tint,
            start = Offset(u(9.6f), u(18.2f)),
            end = Offset(u(14.4f), u(18.2f)),
            strokeWidth = iconStrokePx(1.6.dp),
            cap = StrokeCap.Round,
        )
    }
}
