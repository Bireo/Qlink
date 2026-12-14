package io.qlink.viewer

import android.graphics.RenderEffect
import android.graphics.RuntimeShader
import android.graphics.Shader
import android.os.Build
import androidx.annotation.RequiresApi
import androidx.compose.animation.animateColorAsState
import androidx.compose.animation.core.Spring
import androidx.compose.animation.core.animateDpAsState
import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.animation.core.spring
import androidx.compose.animation.core.tween
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.gestures.detectHorizontalDragGestures
import androidx.compose.foundation.interaction.MutableInteractionSource
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.Text
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.drawBehind
import androidx.compose.ui.draw.drawWithContent
import androidx.compose.ui.draw.scale
import androidx.compose.ui.geometry.CornerRadius
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.RoundRect
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.ClipOp
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.Path
import androidx.compose.ui.graphics.asComposeRenderEffect
import androidx.compose.ui.graphics.drawscope.clipPath
import androidx.compose.ui.graphics.drawscope.clipRect
import androidx.compose.ui.graphics.drawscope.withTransform
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.graphics.layer.GraphicsLayer
import androidx.compose.ui.graphics.layer.drawLayer
import androidx.compose.ui.hapticfeedback.HapticFeedbackType
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.layout.onGloballyPositioned
import androidx.compose.ui.layout.positionInRoot
import androidx.compose.ui.platform.LocalHapticFeedback
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp

/**
 * Kyant0/AndroidLiquidGlass-aligned AGSL RuntimeShader (Android 13+ / API 33+):
 * - Alpha-safe backdrop compositing over bright light canvas (never turns black/gray on empty regions)
 * - Signed-distance-field (SDF) convex lens refraction along the capsule bevel
 * - Subtle prismatic RGB chromatic aberration along the curved optical rim
 * - Crisp iOS 26 Fresnel top-left specular highlight & clean luminous glass vibrancy
 */
private const val LIQUID_GLASS_CAPSULE_AGSL = """
uniform shader content;
uniform float2 size;
uniform float cornerRadius;
uniform float refractionHeight;
uniform float refractionAmount;
uniform float chromaticAberration;

float sdRoundBox(float2 p, float2 b, float r) {
    float2 q = abs(p) - b + r;
    return min(max(q.x, q.y), 0.0) + length(max(q, 0.0)) - r;
}

float2 sdfNormal(float2 p, float2 b, float r) {
    float eps = 1.0;
    float dx = sdRoundBox(p + float2(eps, 0.0), b, r) - sdRoundBox(p - float2(eps, 0.0), b, r);
    float dy = sdRoundBox(p + float2(0.0, eps), b, r) - sdRoundBox(p - float2(0.0, eps), b, r);
    float2 g = float2(dx, dy);
    float len = max(length(g), 0.0001);
    return g / len;
}

half3 compositeOverCanvas(half4 s) {
    half3 pageCanvas = half3(0.955, 0.962, 0.978);
    return mix(pageCanvas, s.rgb / max(s.a, half(0.001)), clamp(s.a, half(0.0), half(1.0)));
}

half4 main(float2 fragCoord) {
    float2 halfSize = size * 0.5;
    float2 p = fragCoord - halfSize;
    float r = min(cornerRadius, min(halfSize.x, halfSize.y));
    float d = sdRoundBox(p, halfSize, r);

    // Distance inward from capsule edge (0 at rim -> positive inside)
    float depth = max(0.0, -d);
    float rimT = clamp(1.0 - depth / max(refractionHeight, 1.0), 0.0, 1.0);
    // Optical convex meniscus profile: steep refraction at rim, clear flat center
    float lensCurve = rimT * rimT * (3.0 - 2.0 * rimT);
    float2 n = sdfNormal(p, halfSize, r);

    // Refract sampling inward along curved capsule normal
    float2 refractOffset = -n * (lensCurve * refractionAmount);
    float2 samplePos = clamp(fragCoord + refractOffset, float2(0.0), size - float2(1.0));

    // Prismatic RGB dispersion along curved glass bevel
    float2 disp = n * (lensCurve * chromaticAberration);
    float2 posR = clamp(samplePos + disp, float2(0.0), size - float2(1.0));
    float2 posB = clamp(samplePos - disp, float2(0.0), size - float2(1.0));

    half3 cR = compositeOverCanvas(content.eval(posR));
    half3 cG = compositeOverCanvas(content.eval(samplePos));
    half3 cB = compositeOverCanvas(content.eval(posB));
    half3 refracted = half3(cR.r, cG.g, cB.b);

    // Optical vibrancy lift + crystal-clear bright light glass veil (never muddy gray!)
    half lum = dot(refracted, half3(0.299, 0.587, 0.114));
    half3 vibrant = mix(half3(lum), refracted, half(1.22));
    half3 glassBase = mix(vibrant, half3(0.985, 0.992, 1.0), half(0.36));

    // Directional Fresnel specular rim reflection (top-left bright caustic + bottom-right soft bounce)
    float innerRim = smoothstep(4.5, 0.0, depth);
    float topLeftLight = clamp(dot(-n, normalize(float2(-0.45, -0.89))), 0.0, 1.0);
    float bottomRightBounce = clamp(dot(-n, normalize(float2(0.45, 0.89))), 0.0, 1.0);
    half spec = half(innerRim * (0.48 * topLeftLight + 0.24 * bottomRightBounce) + 0.05 * lensCurve);

    // Subtle cool-blue optical depth tint right at the inner bevel
    half3 rimTint = half3(0.90, 0.95, 1.0) * half(0.06 * lensCurve);
    half3 finalRgb = clamp(glassBase + half3(spec) + rimTint, half(0.0), half(1.0));
    return half4(finalRgb, half(1.0));
}
"""

@RequiresApi(Build.VERSION_CODES.TIRAMISU)
private fun buildLiquidGlassRenderEffect(
    widthPx: Float,
    heightPx: Float,
    blurRadius: Float = 10f,
    refractionScale: Float = 0.22f,
    chromaticPx: Float = 2.6f,
): androidx.compose.ui.graphics.RenderEffect? {
    if (widthPx < 4f || heightPx < 4f) return null
    return runCatching {
        val shader = RuntimeShader(LIQUID_GLASS_CAPSULE_AGSL).apply {
            setFloatUniform("size", widthPx, heightPx)
            setFloatUniform("cornerRadius", heightPx * 0.5f)
            setFloatUniform("refractionHeight", (heightPx * 0.34f).coerceIn(14f, 44f))
            setFloatUniform("refractionAmount", (heightPx * refractionScale).coerceIn(8f, 26f))
            setFloatUniform("chromaticAberration", chromaticPx)
        }
        val blur = RenderEffect.createBlurEffect(blurRadius, blurRadius, Shader.TileMode.CLAMP)
        val refract = RenderEffect.createRuntimeShaderEffect(shader, "content")
        RenderEffect.createChainEffect(refract, blur).asComposeRenderEffect()
    }.getOrNull()
}

/**
 * Records the main screen content (including its opaque BgCanvas background) into a real-time
 * Compose GraphicsLayer so the floating LiquidGlassDockBar optically blurs and refracts scrolled
 * cards passing directly underneath it.
 */
fun Modifier.liquidGlassBackdropSource(
    backdropLayer: GraphicsLayer,
    onOriginCaptured: (Offset) -> Unit,
): Modifier = this
    .onGloballyPositioned { coords -> onOriginCaptured(coords.positionInRoot()) }
    .drawWithContent {
        backdropLayer.record {
            this@drawWithContent.drawContent()
        }
        drawLayer(backdropLayer)
    }

/**
 * Draws a soft outer-only drop shadow strictly OUTSIDE the glass capsule silhouette
 * (`ClipOp.Difference`), preventing Android RenderNode's built-in `.shadow()` from bleeding
 * opaque gray underneath a translucent Liquid Glass container.
 */
private fun Modifier.outerCapsuleGlassShadow(): Modifier = this.drawBehind {
    val radius = size.height * 0.5f
    val innerPath = Path().apply {
        addRoundRect(
            RoundRect(
                left = 0f,
                top = 0f,
                right = size.width,
                bottom = size.height,
                cornerRadius = CornerRadius(radius, radius),
            )
        )
    }
    clipPath(innerPath, clipOp = ClipOp.Difference) {
        val layers = listOf(
            Triple(2.dp.toPx(), 4.dp.toPx(), Color(0x160E1F3D)),
            Triple(5.dp.toPx(), 7.dp.toPx(), Color(0x100E1F3D)),
            Triple(9.dp.toPx(), 10.dp.toPx(), Color(0x090E1F3D)),
        )
        for ((spread, yOff, col) in layers) {
            drawRoundRect(
                color = col,
                topLeft = Offset(-spread, yOff - spread * 0.65f),
                size = Size(size.width + spread * 2f, size.height + spread * 1.4f),
                cornerRadius = CornerRadius(radius + spread, radius + spread),
            )
        }
    }
}

/**
 * Authentic iOS 26 / Kyant0-style Liquid Glass floating bottom Dock Bar:
 * - Android 13+ (API 33+): Real-time backdrop capture + crisp optical blur + AGSL SDF lens
 *   refraction & RGB chromatic rim dispersion + elastic liquid droplet lens indicator.
 * - Android 8-12 (API 26-32): Bright frosted translucent capsule with crisp specular border.
 */
@Composable
fun LiquidGlassDockBar(
    activeTab: Int,
    onSelectTab: (Int) -> Unit,
    backdropLayer: GraphicsLayer,
    backdropOrigin: Offset,
    brandBlue: Color,
    textPrimary: Color,
    iconContent: @Composable (index: Int, tint: Color) -> Unit,
    modifier: Modifier = Modifier,
) {
    val tabs = remember {
        listOf(
            0 to "设备",
            1 to "协助",
            2 to "文件",
            3 to "我的",
        )
    }
    val haptic = LocalHapticFeedback.current
    var dragIndex by remember { mutableStateOf<Int?>(null) }
    var dragFraction by remember { mutableStateOf<Float?>(null) }
    var dockOrigin by remember { mutableStateOf(Offset.Zero) }
    var dockSizePx by remember { mutableStateOf(Offset.Zero) }

    val visualIdx = (dragIndex ?: activeTab).coerceIn(0, tabs.lastIndex)
    val capsuleShape = RoundedCornerShape(999.dp)

    val agslEffect = remember(dockSizePx.x, dockSizePx.y) {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU && dockSizePx.x > 4f && dockSizePx.y > 4f) {
            buildLiquidGlassRenderEffect(dockSizePx.x, dockSizePx.y)
        } else {
            null
        }
    }

    Box(
        modifier = modifier
            .fillMaxWidth()
            .height(66.dp)
            .outerCapsuleGlassShadow()
            .onGloballyPositioned { coords ->
                dockOrigin = coords.positionInRoot()
                dockSizePx = Offset(coords.size.width.toFloat(), coords.size.height.toFloat())
            }
    ) {
        // 1. Live Refracted Crystal-Clear Backdrop Layer (clipped inside capsule)
        Box(
            modifier = Modifier
                .matchParentSize()
                .clip(capsuleShape)
        ) {
            if (agslEffect != null) {
                Box(
                    modifier = Modifier
                        .matchParentSize()
                        .graphicsLayer {
                            renderEffect = agslEffect
                            clip = true
                            shape = capsuleShape
                        }
                        .drawBehind {
                            val relX = backdropOrigin.x - dockOrigin.x
                            val relY = backdropOrigin.y - dockOrigin.y
                            clipRect {
                                withTransform({
                                    translate(left = relX, top = relY)
                                }) {
                                    drawLayer(backdropLayer)
                                }
                            }
                        }
                )
                // Bright specular top-edge sheen + multi-stop iridescent hairline rim
                Box(
                    modifier = Modifier
                        .matchParentSize()
                        .background(
                            Brush.verticalGradient(
                                colors = listOf(
                                    Color(0x66FFFFFF),
                                    Color(0x24FFFFFF),
                                    Color(0x38EBF3FF),
                                )
                            )
                        )
                        .border(
                            width = 1.25.dp,
                            brush = Brush.linearGradient(
                                colors = listOf(
                                    Color(0xFAFFFFFF),
                                    Color(0x66FFFFFF),
                                    Color(0xCCDFECFF),
                                )
                            ),
                            shape = capsuleShape,
                        )
                )
            } else {
                Box(
                    modifier = Modifier
                        .matchParentSize()
                        .background(
                            Brush.verticalGradient(
                                colors = listOf(
                                    Color(0xE8FFFFFF),
                                    Color(0xD8F2F6FC),
                                )
                            )
                        )
                        .border(
                            width = 1.2.dp,
                            brush = Brush.linearGradient(
                                colors = listOf(Color(0xFAFFFFFF), Color(0x88FFFFFF), Color(0xD8E2ECFA))
                            ),
                            shape = capsuleShape,
                        )
                )
            }
        }

        // 2. Interactive Elastic Liquid Droplet Thumb + Tab Items
        BoxWithConstraints(
            modifier = Modifier
                .fillMaxSize()
                .padding(horizontal = 5.dp, vertical = 5.dp)
                .pointerInput(tabs.size) {
                    detectHorizontalDragGestures(
                        onDragEnd = {
                            val chosen = dragIndex
                            dragIndex = null
                            dragFraction = null
                            if (chosen != null) {
                                onSelectTab(chosen)
                            }
                        },
                        onDragCancel = {
                            dragIndex = null
                            dragFraction = null
                        },
                        onHorizontalDrag = { change, _ ->
                            val w = size.width.toFloat().coerceAtLeast(1f)
                            val itemW = w / tabs.size
                            val clampedFrac = ((change.position.x - itemW * 0.5f) / itemW)
                                .coerceIn(0f, tabs.lastIndex.toFloat())
                            val idx = (change.position.x / itemW).toInt().coerceIn(0, tabs.lastIndex)
                            if (dragIndex != idx) {
                                haptic.performHapticFeedback(HapticFeedbackType.TextHandleMove)
                            }
                            dragFraction = clampedFrac
                            dragIndex = idx
                        }
                    )
                }
        ) {
            val isDragging = dragIndex != null
            val itemWidth = maxWidth / tabs.size
            val targetOffset = if (dragFraction != null) {
                itemWidth * (dragFraction ?: 0f)
            } else {
                itemWidth * visualIdx
            }
            val thumbOffset by animateDpAsState(
                targetValue = targetOffset,
                animationSpec = if (dragFraction != null) {
                    spring(dampingRatio = 0.86f, stiffness = Spring.StiffnessHigh)
                } else {
                    spring(dampingRatio = 0.70f, stiffness = Spring.StiffnessMediumLow)
                },
                label = "liquid_thumb_x",
            )
            val thumbScaleX by animateFloatAsState(
                targetValue = if (isDragging) 1.11f else 1f,
                animationSpec = spring(dampingRatio = 0.62f, stiffness = Spring.StiffnessMedium),
                label = "liquid_thumb_sx",
            )
            val thumbScaleY by animateFloatAsState(
                targetValue = if (isDragging) 1.06f else 1f,
                animationSpec = spring(dampingRatio = 0.62f, stiffness = Spring.StiffnessMedium),
                label = "liquid_thumb_sy",
            )

            // Luminous Liquid Glass Droplet Pill (turns clearer & magnified like a water droplet while dragging)
            Box(
                modifier = Modifier
                    .offset(x = thumbOffset)
                    .width(itemWidth)
                    .fillMaxHeight()
                    .scale(scaleX = thumbScaleX, scaleY = thumbScaleY)
                    .clip(capsuleShape)
                    .background(
                        Brush.verticalGradient(
                            colors = if (isDragging) {
                                listOf(
                                    Color(0x9EFFFFFF),
                                    Color(0x52E6F2FF),
                                    Color(0x88FFFFFF),
                                )
                            } else {
                                listOf(
                                    Color(0xDCFFFFFF),
                                    Color(0xA6EDF4FF),
                                    Color(0xCEFFFFFF),
                                )
                            }
                        )
                    )
                    .border(
                        width = if (isDragging) 1.35.dp else 1.05.dp,
                        brush = Brush.verticalGradient(
                            colors = listOf(Color(0xFFFFFFFF), Color(0x66FFFFFF), Color(0xD6DCEBFF))
                        ),
                        shape = capsuleShape,
                    )
            )

            Row(modifier = Modifier.fillMaxSize(), verticalAlignment = Alignment.CenterVertically) {
                tabs.forEach { (idx, label) ->
                    val selected = visualIdx == idx
                    val tint by animateColorAsState(
                        if (selected) brandBlue else textPrimary.copy(alpha = 0.80f),
                        animationSpec = tween(180),
                        label = "liquid_tab_tint",
                    )
                    val iconScale by animateFloatAsState(
                        if (selected) 1.08f else 1f,
                        animationSpec = spring(dampingRatio = 0.72f, stiffness = Spring.StiffnessMedium),
                        label = "liquid_tab_scale",
                    )
                    Box(
                        modifier = Modifier
                            .weight(1f)
                            .fillMaxHeight()
                            .clip(capsuleShape)
                            .clickable(
                                interactionSource = remember { MutableInteractionSource() },
                                indication = null,
                            ) {
                                if (activeTab != idx) {
                                    haptic.performHapticFeedback(HapticFeedbackType.TextHandleMove)
                                }
                                onSelectTab(idx)
                            },
                        contentAlignment = Alignment.Center,
                    ) {
                        Column(
                            horizontalAlignment = Alignment.CenterHorizontally,
                            verticalArrangement = Arrangement.Center,
                        ) {
                            Box(modifier = Modifier.scale(iconScale)) {
                                iconContent(idx, tint)
                            }
                            Spacer(Modifier.height(2.dp))
                            Text(
                                text = label,
                                fontSize = 10.5.sp,
                                fontWeight = if (selected) FontWeight.SemiBold else FontWeight.Medium,
                                color = tint,
                                maxLines = 1,
                                softWrap = false,
                            )
                        }
                    }
                }
            }
        }
    }
}
