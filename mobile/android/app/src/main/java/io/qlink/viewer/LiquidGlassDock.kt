package io.qlink.viewer

import android.graphics.BlurMaskFilter
import android.graphics.Paint as AndroidPaint
import android.graphics.RenderEffect
import android.graphics.RuntimeShader
import android.graphics.Shader
import android.os.Build
import androidx.annotation.RequiresApi
import androidx.compose.animation.animateColorAsState
import androidx.compose.animation.core.Animatable
import androidx.compose.animation.core.Spring
import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.animation.core.spring
import androidx.compose.animation.core.tween
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.gestures.awaitEachGesture
import androidx.compose.foundation.gestures.awaitFirstDown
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
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.ClipOp
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.Path
import androidx.compose.ui.graphics.TransformOrigin
import androidx.compose.ui.graphics.asComposeRenderEffect
import androidx.compose.ui.graphics.drawscope.clipPath
import androidx.compose.ui.graphics.drawscope.clipRect
import androidx.compose.ui.graphics.drawscope.drawIntoCanvas
import androidx.compose.ui.graphics.drawscope.withTransform
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.graphics.layer.GraphicsLayer
import androidx.compose.ui.graphics.layer.drawLayer
import androidx.compose.ui.graphics.nativeCanvas
import androidx.compose.ui.graphics.toArgb
import androidx.compose.ui.hapticfeedback.HapticFeedbackType
import androidx.compose.ui.input.pointer.PointerEventPass
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.layout.onGloballyPositioned
import androidx.compose.ui.layout.positionInRoot
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalHapticFeedback
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.IntOffset
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import kotlinx.coroutines.launch
import kotlin.math.abs
import kotlin.math.roundToInt

/**
 * Apple iOS 26 Liquid Glass outer capsule AGSL shader (Android 13+ / API 33+):
 * Single-layer crystal-clear optical refraction with smooth edge meniscus bending,
 * subtle RGB chromatic bevel dispersion, and clean Fresnel specular rim — zero multi-layer artifacts.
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
    float eps = 1.25;
    float dx = sdRoundBox(p + float2(eps, 0.0), b, r) - sdRoundBox(p - float2(eps, 0.0), b, r);
    float dy = sdRoundBox(p + float2(0.0, eps), b, r) - sdRoundBox(p - float2(0.0, eps), b, r);
    float2 g = float2(dx, dy);
    return g / max(length(g), 0.0001);
}

half3 compositeOverCanvas(half4 s) {
    half3 pageCanvas = half3(0.961, 0.965, 0.976);
    half a = clamp(s.a, half(0.0), half(1.0));
    return mix(pageCanvas, s.rgb / max(a, half(0.001)), a);
}

half4 main(float2 fragCoord) {
    float2 halfSize = size * 0.5;
    float2 p = fragCoord - halfSize;
    float r = min(cornerRadius, min(halfSize.x, halfSize.y));
    float d = sdRoundBox(p, halfSize, r);

    float depth = max(0.0, -d);
    float rimT = clamp(1.0 - depth / max(refractionHeight, 1.0), 0.0, 1.0);
    float lensCurve = rimT * rimT * (3.0 - 2.0 * rimT);
    float2 n = sdfNormal(p, halfSize, r);

    float2 refractOffset = -n * (lensCurve * refractionAmount);
    float2 samplePos = clamp(fragCoord + refractOffset, float2(0.0), size - float2(1.0));

    float2 disp = n * (lensCurve * chromaticAberration);
    float2 posR = clamp(samplePos + disp, float2(0.0), size - float2(1.0));
    float2 posB = clamp(samplePos - disp, float2(0.0), size - float2(1.0));

    half3 cR = compositeOverCanvas(content.eval(posR));
    half3 cG = compositeOverCanvas(content.eval(samplePos));
    half3 cB = compositeOverCanvas(content.eval(posB));
    half3 refracted = half3(cR.r, cG.g, cB.b);

    // Pure crystal clarity: gentle vibrancy lift + ultra-light 15% glass luminance veil
    half lum = dot(refracted, half3(0.299, 0.587, 0.114));
    half3 vibrant = mix(half3(lum), refracted, half(1.22));
    half3 glassBase = mix(vibrant, half3(0.992, 0.996, 1.0), half(0.15));

    // Hairline Fresnel specular right on the 2px glass bevel (no thick inner ring)
    float innerRim = smoothstep(2.6, 0.0, depth);
    float topLight = clamp(dot(-n, normalize(float2(-0.30, -0.95))), 0.0, 1.0);
    float bottomBounce = clamp(dot(-n, normalize(float2(0.30, 0.95))), 0.0, 1.0);
    half spec = half(innerRim * (0.42 * topLight + 0.18 * bottomBounce));

    half3 finalRgb = clamp(glassBase + half3(spec), half(0.0), half(1.0));
    return half4(finalRgb, half(1.0));
}
"""

/**
 * Interactive Liquid Droplet Lens AGSL shader (API 33+):
 * Activates smoothly when touching, dragging, or bouncing across tabs to produce
 * Apple iOS 26's signature convex water-droplet optical magnification & chromatic rim.
 */
private const val LIQUID_DROPLET_LENS_AGSL = """
uniform shader content;
uniform float2 size;
uniform float cornerRadius;
uniform float magnify;
uniform float chromatic;

float sdRoundBox(float2 p, float2 b, float r) {
    float2 q = abs(p) - b + r;
    return min(max(q.x, q.y), 0.0) + length(max(q, 0.0)) - r;
}

float2 sdfNormal(float2 p, float2 b, float r) {
    float eps = 1.25;
    float dx = sdRoundBox(p + float2(eps, 0.0), b, r) - sdRoundBox(p - float2(eps, 0.0), b, r);
    float dy = sdRoundBox(p + float2(0.0, eps), b, r) - sdRoundBox(p - float2(0.0, eps), b, r);
    float2 g = float2(dx, dy);
    return g / max(length(g), 0.0001);
}

half3 compositeOverCanvas(half4 s) {
    half3 pageCanvas = half3(0.961, 0.965, 0.976);
    half a = clamp(s.a, half(0.0), half(1.0));
    return mix(pageCanvas, s.rgb / max(a, half(0.001)), a);
}

half4 main(float2 fragCoord) {
    float2 halfSize = size * 0.5;
    float2 p = fragCoord - halfSize;
    float r = min(cornerRadius, min(halfSize.x, halfSize.y));
    float d = sdRoundBox(p, halfSize, r);

    float depth = max(0.0, -d);
    float rimT = clamp(1.0 - depth / max(min(halfSize.x, halfSize.y) * 0.45, 5.0), 0.0, 1.0);
    float rimCurve = rimT * rimT * (3.0 - 2.0 * rimT);
    float2 n = sdfNormal(p, halfSize, r);

    float2 magCoord = halfSize + p / max(magnify, 1.0);
    float2 samplePos = clamp(magCoord - n * (rimCurve * 7.5), float2(0.0), size - float2(1.0));

    float2 disp = n * (rimCurve * chromatic);
    half3 cR = compositeOverCanvas(content.eval(clamp(samplePos + disp, float2(0.0), size - float2(1.0))));
    half3 cG = compositeOverCanvas(content.eval(samplePos));
    half3 cB = compositeOverCanvas(content.eval(clamp(samplePos - disp, float2(0.0), size - float2(1.0))));
    half3 refracted = half3(cR.r, cG.g, cB.b);

    half lum = dot(refracted, half3(0.299, 0.587, 0.114));
    half3 vibrant = mix(half3(lum), refracted, half(1.28));
    half3 dome = mix(vibrant, half3(1.0, 1.0, 1.0), half(0.22));

    float innerRim = smoothstep(3.0, 0.0, depth);
    float topGlint = clamp(dot(-n, normalize(float2(-0.22, -0.97))), 0.0, 1.0);
    float bottomGlint = clamp(dot(-n, normalize(float2(0.22, 0.97))), 0.0, 1.0);
    half spec = half(innerRim * (0.58 * topGlint + 0.24 * bottomGlint));

    half3 finalRgb = clamp(dome + half3(spec), half(0.0), half(1.0));
    return half4(finalRgb, half(1.0));
}
"""

@RequiresApi(Build.VERSION_CODES.TIRAMISU)
private fun buildLiquidGlassRenderEffect(
    widthPx: Float,
    heightPx: Float,
    blurRadius: Float = 14f,
    refractionScale: Float = 0.24f,
    chromaticPx: Float = 2.6f,
): androidx.compose.ui.graphics.RenderEffect? {
    if (widthPx < 4f || heightPx < 4f) return null
    return runCatching {
        val shader = RuntimeShader(LIQUID_GLASS_CAPSULE_AGSL).apply {
            setFloatUniform("size", widthPx, heightPx)
            setFloatUniform("cornerRadius", heightPx * 0.5f)
            setFloatUniform("refractionHeight", (heightPx * 0.32f).coerceIn(14f, 40f))
            setFloatUniform("refractionAmount", (heightPx * refractionScale).coerceIn(8f, 24f))
            setFloatUniform("chromaticAberration", chromaticPx)
        }
        val blur = RenderEffect.createBlurEffect(blurRadius, blurRadius, Shader.TileMode.CLAMP)
        val refract = RenderEffect.createRuntimeShaderEffect(shader, "content")
        RenderEffect.createChainEffect(refract, blur).asComposeRenderEffect()
    }.getOrNull()
}

@RequiresApi(Build.VERSION_CODES.TIRAMISU)
private fun buildLiquidDropletRenderEffect(
    widthPx: Float,
    heightPx: Float,
    magnify: Float,
    chromaticPx: Float,
): androidx.compose.ui.graphics.RenderEffect? {
    if (widthPx < 4f || heightPx < 4f) return null
    return runCatching {
        val shader = RuntimeShader(LIQUID_DROPLET_LENS_AGSL).apply {
            setFloatUniform("size", widthPx, heightPx)
            setFloatUniform("cornerRadius", heightPx * 0.5f)
            setFloatUniform("magnify", magnify)
            setFloatUniform("chromatic", chromaticPx)
        }
        val lightBlur = RenderEffect.createBlurEffect(4.5f, 4.5f, Shader.TileMode.CLAMP)
        val lens = RenderEffect.createRuntimeShaderEffect(shader, "content")
        RenderEffect.createChainEffect(lens, lightBlur).asComposeRenderEffect()
    }.getOrNull()
}

/**
 * Records the main screen content (including its BgCanvas background) into a real-time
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
 * Draws a single, true Gaussian-blurred ambient shadow strictly OUTSIDE the glass capsule
 * (`ClipOp.Difference` + Android `BlurMaskFilter`) — zero stepped rings or stacked layers.
 */
@Composable
private fun Modifier.singleSoftGlassShadow(): Modifier {
    val density = LocalDensity.current
    val shadowPaint = remember(density) {
        val blurPx = with(density) { 16.dp.toPx() }.coerceAtLeast(1f)
        AndroidPaint(AndroidPaint.ANTI_ALIAS_FLAG).apply {
            color = Color(0x1F0F1C36).toArgb()
            style = AndroidPaint.Style.FILL
            maskFilter = BlurMaskFilter(blurPx, BlurMaskFilter.Blur.NORMAL)
        }
    }
    return this.drawBehind {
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
        val yOffset = 5.dp.toPx()
        val insetX = 2.dp.toPx()
        clipPath(innerPath, clipOp = ClipOp.Difference) {
            drawIntoCanvas { canvas ->
                canvas.nativeCanvas.drawRoundRect(
                    insetX,
                    yOffset,
                    size.width - insetX,
                    size.height + yOffset,
                    radius,
                    radius,
                    shadowPaint,
                )
            }
        }
    }
}

/**
 * Authentic Apple iOS 26 Liquid Glass Floating Dock Bar:
 * - Single-layer crystal-clear AGSL backdrop refraction with one true Gaussian outer shadow
 * - Borderless subtle pill at rest that blooms into a live AGSL magnifying Q-elastic water droplet
 *   with velocity-coupled squash & stretch on tap and drag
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
    val density = LocalDensity.current
    val scope = rememberCoroutineScope()

    var dockOrigin by remember { mutableStateOf(Offset.Zero) }
    var dockSizePx by remember { mutableStateOf(Offset.Zero) }

    val thumbPos = remember { Animatable(activeTab.toFloat()) }
    var isTouching by remember { mutableStateOf(false) }
    var isDragging by remember { mutableStateOf(false) }
    var previewTab by remember { mutableStateOf<Int?>(null) }

    LaunchedEffect(activeTab) {
        if (!isTouching) {
            thumbPos.animateTo(
                targetValue = activeTab.toFloat(),
                animationSpec = spring(
                    dampingRatio = 0.52f,
                    stiffness = 320f,
                ),
            )
        }
    }

    val visualIdx = (previewTab ?: activeTab).coerceIn(0, tabs.lastIndex)
    val capsuleShape = RoundedCornerShape(999.dp)

    val dockAgslEffect = remember(dockSizePx.x, dockSizePx.y) {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU && dockSizePx.x > 4f && dockSizePx.y > 4f) {
            buildLiquidGlassRenderEffect(dockSizePx.x, dockSizePx.y)
        } else {
            null
        }
    }

    val dockScale by animateFloatAsState(
        targetValue = if (isDragging) 1.016f else if (isTouching) 1.007f else 1f,
        animationSpec = spring(dampingRatio = 0.52f, stiffness = 420f),
        label = "liquid_dock_scale",
    )

    Box(
        modifier = modifier
            .fillMaxWidth()
            .height(62.dp)
            .graphicsLayer {
                scaleX = dockScale
                scaleY = dockScale
                transformOrigin = TransformOrigin.Center
            }
            .singleSoftGlassShadow()
            .onGloballyPositioned { coords ->
                dockOrigin = coords.positionInRoot()
                dockSizePx = Offset(coords.size.width.toFloat(), coords.size.height.toFloat())
            }
    ) {
        // 1. Single-Layer Crystal-Clear Refracted Glass Capsule (NO redundant stacked overlays!)
        Box(
            modifier = Modifier
                .matchParentSize()
                .clip(capsuleShape)
        ) {
            if (dockAgslEffect != null) {
                Box(
                    modifier = Modifier
                        .matchParentSize()
                        .graphicsLayer {
                            renderEffect = dockAgslEffect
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
                // Single crisp 0.75dp hairline glass rim
                Box(
                    modifier = Modifier
                        .matchParentSize()
                        .border(
                            width = 0.75.dp,
                            brush = Brush.verticalGradient(
                                colors = listOf(
                                    Color(0xD8FFFFFF),
                                    Color(0x30FFFFFF),
                                    Color(0x90FFFFFF),
                                )
                            ),
                            shape = capsuleShape,
                        )
                )
            } else {
                Box(
                    modifier = Modifier
                        .matchParentSize()
                        .background(Color(0xE0FFFFFF))
                        .border(
                            width = 0.75.dp,
                            color = Color(0xCCFFFFFF),
                            shape = capsuleShape,
                        )
                )
            }
        }

        // 2. Unified Interactive Q-Elastic Droplet Lens + Tab Items
        val padH = 4.dp
        val padV = 4.dp
        val padHPx = with(density) { padH.toPx() }
        val padVPx = with(density) { padV.toPx() }

        BoxWithConstraints(
            modifier = Modifier
                .fillMaxSize()
                .padding(horizontal = padH, vertical = padV)
                .pointerInput(tabs.size, activeTab) {
                    val slopPx = with(density) { 8.dp.toPx() }
                    awaitEachGesture {
                        val down = awaitFirstDown(requireUnconsumed = false, pass = PointerEventPass.Main)
                        val w = size.width.toFloat().coerceAtLeast(1f)
                        val itemW = w / tabs.size
                        val downX = down.position.x
                        val initialIdx = (downX / itemW).toInt().coerceIn(0, tabs.lastIndex)

                        isTouching = true
                        isDragging = false
                        previewTab = initialIdx
                        haptic.performHapticFeedback(HapticFeedbackType.TextHandleMove)

                        val glideJob = scope.launch {
                            thumbPos.animateTo(
                                targetValue = initialIdx.toFloat(),
                                animationSpec = spring(dampingRatio = 0.54f, stiffness = 420f),
                            )
                        }

                        var currentIdx = initialIdx
                        while (true) {
                            val event = awaitPointerEvent(PointerEventPass.Main)
                            val change = event.changes.firstOrNull { it.id == down.id } ?: break
                            if (!change.pressed) {
                                change.consume()
                                break
                            }
                            val x = change.position.x
                            if (!isDragging && abs(x - downX) > slopPx) {
                                isDragging = true
                                glideJob.cancel()
                            }
                            if (isDragging) {
                                change.consume()
                                val rawFrac = (x - itemW * 0.5f) / itemW
                                val elasticFrac = when {
                                    rawFrac < 0f -> rawFrac * 0.20f
                                    rawFrac > tabs.lastIndex.toFloat() ->
                                        tabs.lastIndex.toFloat() + (rawFrac - tabs.lastIndex.toFloat()) * 0.20f
                                    else -> rawFrac
                                }
                                val idx = (x / itemW).toInt().coerceIn(0, tabs.lastIndex)
                                if (idx != currentIdx) {
                                    currentIdx = idx
                                    previewTab = idx
                                    haptic.performHapticFeedback(HapticFeedbackType.TextHandleMove)
                                }
                                scope.launch {
                                    thumbPos.snapTo(elasticFrac)
                                }
                            }
                        }

                        val chosenIdx = currentIdx.coerceIn(0, tabs.lastIndex)
                        isTouching = false
                        isDragging = false
                        previewTab = null
                        if (chosenIdx != activeTab) {
                            onSelectTab(chosenIdx)
                        }
                        scope.launch {
                            thumbPos.animateTo(
                                targetValue = chosenIdx.toFloat(),
                                animationSpec = spring(
                                    dampingRatio = 0.48f,
                                    stiffness = 310f,
                                ),
                            )
                        }
                    }
                }
        ) {
            val itemWidthPx = with(density) { (maxWidth / tabs.size).toPx() }
            val itemHeightPx = with(density) { maxHeight.toPx() }
            val thumbOffsetPx = thumbPos.value * itemWidthPx

            val speed = abs(thumbPos.velocity)
            val isAnimating = isTouching || isDragging || speed > 0.08f
            val velocityStretchX = (speed * 0.028f).coerceIn(0f, 0.22f)
            val velocitySquashY = (speed * 0.011f).coerceIn(0f, 0.09f)

            val pressSwellX by animateFloatAsState(
                targetValue = if (isDragging) 0.13f else if (isTouching) 0.08f else 0f,
                animationSpec = spring(dampingRatio = 0.45f, stiffness = 460f),
                label = "droplet_swell_x",
            )
            val pressSwellY by animateFloatAsState(
                targetValue = if (isDragging) 0.09f else if (isTouching) 0.06f else 0f,
                animationSpec = spring(dampingRatio = 0.45f, stiffness = 460f),
                label = "droplet_swell_y",
            )

            // Smooth crossfade from clean borderless iOS 26 resting pill -> live magnifying liquid droplet!
            val dropletAlpha by animateFloatAsState(
                targetValue = if (isAnimating) 1f else 0f,
                animationSpec = tween(durationMillis = if (isAnimating) 110 else 220),
                label = "droplet_lens_alpha",
            )

            val finalScaleX = (1f + velocityStretchX + pressSwellX).coerceIn(0.92f, 1.32f)
            val finalScaleY = (1f - velocitySquashY + pressSwellY).coerceIn(0.88f, 1.14f)

            val dropletAgsl = remember(itemWidthPx.roundToInt(), itemHeightPx.roundToInt()) {
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU && itemWidthPx > 4f && itemHeightPx > 4f) {
                    buildLiquidDropletRenderEffect(itemWidthPx, itemHeightPx, magnify = 1.14f, chromaticPx = 3.2f)
                } else {
                    null
                }
            }

            // Active Tab Indicator:
            // - At rest: ultra-clean, borderless Apple iOS 26 translucent tint pill (zero extra border/outline!)
            // - On tap/drag/bounce: blooms into a crystal-clear AGSL magnifying Q-elastic water droplet!
            Box(
                modifier = Modifier
                    .offset { IntOffset(thumbOffsetPx.roundToInt(), 0) }
                    .width(maxWidth / tabs.size)
                    .fillMaxHeight()
                    .graphicsLayer {
                        scaleX = finalScaleX
                        scaleY = finalScaleY
                        transformOrigin = TransformOrigin.Center
                    }
                    .clip(capsuleShape)
            ) {
                // Clean resting pill (borderless subtle tint, blends seamlessly inside the single glass bar)
                Box(
                    modifier = Modifier
                        .matchParentSize()
                        .background(Color(0x110F172A))
                )

                // Live optical magnifying water droplet (fades in smoothly during touch/drag/spring flight)
                if (dropletAlpha > 0.01f) {
                    Box(
                        modifier = Modifier
                            .matchParentSize()
                            .graphicsLayer { alpha = dropletAlpha }
                    ) {
                        if (dropletAgsl != null) {
                            Box(
                                modifier = Modifier
                                    .matchParentSize()
                                    .graphicsLayer {
                                        renderEffect = dropletAgsl
                                        clip = true
                                        shape = capsuleShape
                                    }
                                    .drawBehind {
                                        val thumbRootX = dockOrigin.x + padHPx + thumbOffsetPx
                                        val thumbRootY = dockOrigin.y + padVPx
                                        clipRect {
                                            withTransform({
                                                translate(
                                                    left = backdropOrigin.x - thumbRootX,
                                                    top = backdropOrigin.y - thumbRootY,
                                                )
                                            }) {
                                                drawLayer(backdropLayer)
                                            }
                                        }
                                    }
                            )
                        }
                        Box(
                            modifier = Modifier
                                .matchParentSize()
                                .border(
                                    width = 1.0.dp,
                                    brush = Brush.verticalGradient(
                                        colors = listOf(
                                            Color(0xF0FFFFFF),
                                            Color(0x38FFFFFF),
                                            Color(0xA0FFFFFF),
                                        )
                                    ),
                                    shape = capsuleShape,
                                )
                        )
                    }
                }
            }

            // 3. Tab Icons & Labels with per-tab Q-elastic micro-bounce
            Row(modifier = Modifier.fillMaxSize(), verticalAlignment = Alignment.CenterVertically) {
                tabs.forEach { (idx, label) ->
                    val selected = visualIdx == idx
                    val tint by animateColorAsState(
                        targetValue = if (selected) brandBlue else textPrimary.copy(alpha = 0.78f),
                        animationSpec = tween(160),
                        label = "liquid_tab_tint",
                    )
                    val iconScale by animateFloatAsState(
                        targetValue = when {
                            selected && (isTouching || isDragging) -> 1.14f
                            selected -> 1.05f
                            else -> 0.98f
                        },
                        animationSpec = spring(
                            dampingRatio = 0.45f,
                            stiffness = Spring.StiffnessMedium,
                        ),
                        label = "liquid_tab_scale",
                    )
                    Box(
                        modifier = Modifier
                            .weight(1f)
                            .fillMaxHeight(),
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
