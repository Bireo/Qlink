package io.qlink.viewer

import androidx.compose.foundation.Canvas
import androidx.compose.foundation.layout.size
import androidx.compose.runtime.Composable
import androidx.compose.ui.Modifier
import androidx.compose.ui.geometry.CornerRadius
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.Path
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.graphics.StrokeJoin
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp

/**
 * Custom smooth, plump, Apple-grade vector icons for Android UI (combining native & handcrafted SVG paths).
 */

@Composable
fun QlinkTabDevicesIcon(tint: Color, size: Dp = 22.dp, modifier: Modifier = Modifier) {
    Canvas(modifier = modifier.size(size)) {
        val w = this.size.width
        val h = this.size.height
        val sw = w * 0.085f
        // Laptop screen body
        drawRoundRect(
            color = tint,
            topLeft = Offset(w * 0.10f, h * 0.18f),
            size = Size(w * 0.62f, h * 0.48f),
            cornerRadius = CornerRadius(w * 0.10f, w * 0.10f),
            style = Stroke(width = sw, cap = StrokeCap.Round, join = StrokeJoin.Round),
        )
        // Laptop base bar
        drawLine(
            color = tint,
            start = Offset(w * 0.04f, h * 0.76f),
            end = Offset(w * 0.56f, h * 0.76f),
            strokeWidth = sw * 1.15f,
            cap = StrokeCap.Round,
        )
        // Overlapping plump phone silhouette on bottom-right
        drawRoundRect(
            color = tint,
            topLeft = Offset(w * 0.62f, h * 0.34f),
            size = Size(w * 0.30f, h * 0.48f),
            cornerRadius = CornerRadius(w * 0.08f, w * 0.08f),
        )
        // Phone subtle inner screen cutout dot/bar
        drawLine(
            color = Color.White.copy(alpha = 0.85f),
            start = Offset(w * 0.73f, h * 0.74f),
            end = Offset(w * 0.81f, h * 0.74f),
            strokeWidth = sw * 0.7f,
            cap = StrokeCap.Round,
        )
    }
}

@Composable
fun QlinkTabAssistIcon(tint: Color, size: Dp = 21.dp, modifier: Modifier = Modifier) {
    Canvas(modifier = modifier.size(size)) {
        val w = this.size.width
        val h = this.size.height
        val gap = w * 0.10f
        val pad = w * 0.10f
        val cell = (w - pad * 2 - gap) / 2f
        val r = CornerRadius(cell * 0.34f, cell * 0.34f)
        for (row in 0..1) {
            for (col in 0..1) {
                drawRoundRect(
                    color = tint,
                    topLeft = Offset(pad + col * (cell + gap), pad + row * (cell + gap)),
                    size = Size(cell, cell),
                    cornerRadius = r,
                )
            }
        }
    }
}

@Composable
fun QlinkTabFolderIcon(tint: Color, size: Dp = 22.dp, modifier: Modifier = Modifier) {
    Canvas(modifier = modifier.size(size)) {
        val w = this.size.width
        val h = this.size.height
        // Back folder tab
        val tab = Path().apply {
            moveTo(w * 0.12f, h * 0.32f)
            lineTo(w * 0.12f, h * 0.24f)
            quadraticBezierTo(w * 0.12f, h * 0.16f, w * 0.21f, h * 0.16f)
            lineTo(w * 0.40f, h * 0.16f)
            quadraticBezierTo(w * 0.45f, h * 0.16f, w * 0.49f, h * 0.22f)
            lineTo(w * 0.54f, h * 0.28f)
            lineTo(w * 0.82f, h * 0.28f)
            quadraticBezierTo(w * 0.90f, h * 0.28f, w * 0.90f, h * 0.37f)
            lineTo(w * 0.90f, h * 0.76f)
            quadraticBezierTo(w * 0.90f, h * 0.85f, w * 0.80f, h * 0.85f)
            lineTo(w * 0.20f, h * 0.85f)
            quadraticBezierTo(w * 0.10f, h * 0.85f, w * 0.10f, h * 0.76f)
            close()
        }
        drawPath(tab, color = tint)
        // Subtle glossy top crease line
        drawLine(
            color = Color.White.copy(alpha = 0.28f),
            start = Offset(w * 0.18f, h * 0.38f),
            end = Offset(w * 0.82f, h * 0.38f),
            strokeWidth = w * 0.045f,
            cap = StrokeCap.Round,
        )
    }
}

@Composable
fun QlinkTabProfileIcon(tint: Color, size: Dp = 22.dp, modifier: Modifier = Modifier) {
    Canvas(modifier = modifier.size(size)) {
        val w = this.size.width
        val h = this.size.height
        // Smooth round head
        drawCircle(
            color = tint,
            radius = w * 0.20f,
            center = Offset(w * 0.50f, h * 0.31f),
        )
        // Plump smooth shoulders dome
        val body = Path().apply {
            moveTo(w * 0.16f, h * 0.84f)
            cubicTo(w * 0.16f, h * 0.62f, w * 0.31f, h * 0.56f, w * 0.50f, h * 0.56f)
            cubicTo(w * 0.69f, h * 0.56f, w * 0.84f, h * 0.62f, w * 0.84f, h * 0.84f)
            quadraticBezierTo(w * 0.84f, h * 0.88f, w * 0.78f, h * 0.88f)
            lineTo(w * 0.22f, h * 0.88f)
            quadraticBezierTo(w * 0.16f, h * 0.88f, w * 0.16f, h * 0.84f)
            close()
        }
        drawPath(body, color = tint)
    }
}

@Composable
fun QlinkScanQrIcon(tint: Color, size: Dp = 18.dp, modifier: Modifier = Modifier) {
    Canvas(modifier = modifier.size(size)) {
        val w = this.size.width
        val h = this.size.height
        val sw = w * 0.11f
        val p = w * 0.14f
        val arm = w * 0.22f
        val stroke = Stroke(width = sw, cap = StrokeCap.Round, join = StrokeJoin.Round)
        // Top-left bracket
        drawPath(Path().apply {
            moveTo(p, p + arm); lineTo(p, p + w * 0.08f)
            quadraticBezierTo(p, p, p + w * 0.08f, p); lineTo(p + arm, p)
        }, tint, style = stroke)
        // Top-right bracket
        drawPath(Path().apply {
            moveTo(w - p - arm, p); lineTo(w - p - w * 0.08f, p)
            quadraticBezierTo(w - p, p, w - p, p + w * 0.08f); lineTo(w - p, p + arm)
        }, tint, style = stroke)
        // Bottom-left bracket
        drawPath(Path().apply {
            moveTo(p, h - p - arm); lineTo(p, h - p - w * 0.08f)
            quadraticBezierTo(p, h - p, p + w * 0.08f, h - p); lineTo(p + arm, h - p)
        }, tint, style = stroke)
        // Bottom-right bracket
        drawPath(Path().apply {
            moveTo(w - p - arm, h - p); lineTo(w - p - w * 0.08f, h - p)
            quadraticBezierTo(w - p, h - p, w - p, h - p - w * 0.08f); lineTo(w - p, h - p - arm)
        }, tint, style = stroke)
        // Center scan line
        drawLine(
            color = tint,
            start = Offset(w * 0.22f, h * 0.50f),
            end = Offset(w * 0.78f, h * 0.50f),
            strokeWidth = sw * 0.95f,
            cap = StrokeCap.Round,
        )
    }
}

@Composable
fun QlinkRefreshIcon(tint: Color, size: Dp = 18.dp, modifier: Modifier = Modifier) {
    Canvas(modifier = modifier.size(size)) {
        val w = this.size.width
        val h = this.size.height
        val sw = w * 0.11f
        val pad = w * 0.18f
        drawArc(
            color = tint,
            startAngle = -55f,
            sweepAngle = 295f,
            useCenter = false,
            topLeft = Offset(pad, pad),
            size = Size(w - pad * 2, h - pad * 2),
            style = Stroke(width = sw, cap = StrokeCap.Round),
        )
        // Plump rounded arrowhead at top-right
        val arrow = Path().apply {
            moveTo(w * 0.67f, h * 0.12f)
            lineTo(w * 0.82f, h * 0.28f)
            lineTo(w * 0.62f, h * 0.33f)
        }
        drawPath(arrow, color = tint, style = Stroke(width = sw, cap = StrokeCap.Round, join = StrokeJoin.Round))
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
        val w = this.size.width
        val h = this.size.height
        val cr = CornerRadius(w * 0.28f, w * 0.28f)
        if (checked) {
            drawRoundRect(
                color = if (disabled) accentColor.copy(alpha = 0.42f) else accentColor,
                topLeft = Offset(1f, 1f),
                size = Size(w - 2f, h - 2f),
                cornerRadius = cr,
            )
            val check = Path().apply {
                moveTo(w * 0.27f, h * 0.52f)
                lineTo(w * 0.43f, h * 0.68f)
                lineTo(w * 0.74f, h * 0.34f)
            }
            drawPath(
                check,
                color = Color.White,
                style = Stroke(width = w * 0.115f, cap = StrokeCap.Round, join = StrokeJoin.Round),
            )
        } else {
            drawRoundRect(
                color = Color(0xFFC5C9D2),
                topLeft = Offset(1.5f, 1.5f),
                size = Size(w - 3f, h - 3f),
                cornerRadius = cr,
                style = Stroke(width = w * 0.085f),
            )
        }
    }
}

@Composable
fun QlinkRemoteWindowsIcon(tint: Color, size: Dp = 18.dp, modifier: Modifier = Modifier) {
    Canvas(modifier = modifier.size(size)) {
        val w = this.size.width
        val h = this.size.height
        val sw = w * 0.085f
        val stroke = Stroke(width = sw, cap = StrokeCap.Round, join = StrokeJoin.Round)
        drawRoundRect(tint, Offset(w * 0.10f, h * 0.16f), Size(w * 0.80f, h * 0.68f), CornerRadius(w * 0.12f, w * 0.12f), style = stroke)
        drawLine(tint, Offset(w * 0.12f, h * 0.50f), Offset(w * 0.88f, h * 0.50f), sw)
        drawLine(tint, Offset(w * 0.50f, h * 0.18f), Offset(w * 0.50f, h * 0.50f), sw)
        drawLine(tint, Offset(w * 0.37f, h * 0.50f), Offset(w * 0.37f, h * 0.82f), sw)
        drawLine(tint, Offset(w * 0.63f, h * 0.50f), Offset(w * 0.63f, h * 0.82f), sw)
    }
}

@Composable
fun QlinkRemoteDesktopIcon(tint: Color, size: Dp = 18.dp, modifier: Modifier = Modifier) {
    Canvas(modifier = modifier.size(size)) {
        val w = this.size.width
        val h = this.size.height
        val sw = w * 0.085f
        val stroke = Stroke(width = sw, cap = StrokeCap.Round, join = StrokeJoin.Round)
        drawRoundRect(tint, Offset(w * 0.10f, h * 0.14f), Size(w * 0.80f, h * 0.56f), CornerRadius(w * 0.12f, w * 0.12f), style = stroke)
        drawLine(tint, Offset(w * 0.34f, h * 0.84f), Offset(w * 0.66f, h * 0.84f), sw, cap = StrokeCap.Round)
        // Mini desktop icon dots inside screen (matching Image 3)
        val dotR = w * 0.045f
        drawCircle(tint, dotR, Offset(w * 0.26f, h * 0.30f))
        drawCircle(tint, dotR, Offset(w * 0.40f, h * 0.30f))
        drawCircle(tint, dotR, Offset(w * 0.26f, h * 0.44f))
        drawCircle(tint, dotR, Offset(w * 0.40f, h * 0.44f))
        drawCircle(tint, dotR, Offset(w * 0.26f, h * 0.57f))
    }
}

@Composable
fun QlinkRemoteKeyboardIcon(tint: Color, size: Dp = 18.dp, modifier: Modifier = Modifier) {
    Canvas(modifier = modifier.size(size)) {
        val w = this.size.width
        val h = this.size.height
        val sw = w * 0.085f
        val stroke = Stroke(width = sw, cap = StrokeCap.Round, join = StrokeJoin.Round)
        drawRoundRect(tint, Offset(w * 0.08f, h * 0.22f), Size(w * 0.84f, h * 0.56f), CornerRadius(w * 0.12f, w * 0.12f), style = stroke)
        val dotR = w * 0.042f
        for (i in 0..4) {
            val x = w * (0.24f + i * 0.13f)
            drawCircle(tint, dotR, Offset(x, h * 0.39f))
        }
        for (i in 0..3) {
            val x = w * (0.29f + i * 0.14f)
            drawCircle(tint, dotR, Offset(x, h * 0.52f))
        }
        drawLine(tint, Offset(w * 0.32f, h * 0.65f), Offset(w * 0.68f, h * 0.65f), sw * 0.85f, cap = StrokeCap.Round)
    }
}

@Composable
fun QlinkRemoteControlsIcon(tint: Color, size: Dp = 18.dp, modifier: Modifier = Modifier) {
    Canvas(modifier = modifier.size(size)) {
        val w = this.size.width
        val h = this.size.height
        val sw = w * 0.085f
        val stroke = Stroke(width = sw, cap = StrokeCap.Round, join = StrokeJoin.Round)
        // Top toggle pill (thumb left)
        drawRoundRect(tint, Offset(w * 0.12f, h * 0.18f), Size(w * 0.76f, h * 0.26f), CornerRadius(h * 0.13f, h * 0.13f), style = stroke)
        drawCircle(tint, h * 0.065f, Offset(w * 0.28f, h * 0.31f))
        // Bottom toggle pill (thumb right)
        drawRoundRect(tint, Offset(w * 0.12f, h * 0.56f), Size(w * 0.76f, h * 0.26f), CornerRadius(h * 0.13f, h * 0.13f), style = stroke)
        drawCircle(tint, h * 0.065f, Offset(w * 0.72f, h * 0.69f))
    }
}
