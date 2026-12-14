package io.qlink.viewer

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
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.ClipOp
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.Path
import androidx.compose.ui.graphics.TransformOrigin
import androidx.compose.ui.graphics.asComposeRenderEffect
import androidx.compose.ui.graphics.drawscope.clipPath
import androidx.compose.ui.graphics.drawscope.clipRect
import androidx.compose.ui.graphics.drawscope.withTransform
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.graphics.layer.GraphicsLayer
import androidx.compose.ui.graphics.layer.drawLayer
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
 * - Crystal-clear optical backdrop refraction (no milky whitewash!)
 * - Curved meniscus edge bending + subtle RGB chromatic dispersion along the bevel
 * - Directional Fresnel caustic rim light (top-left bright reflection + bottom-right soft bounce)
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
    half3 pageCanvas = half3(0.953, 0.960, 0.976);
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
    // Steep convex meniscus refraction right at the capsule edge, crystal-flat across the body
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

    // Optical vibrancy boost + ultra-light crystal glass veil (18%, preserving live backdrop clarity)
    half lum = dot(refracted, half3(0.299, 0.587, 0.114));
    half3 vibrant = mix(half3(lum), refracted, half(1.30));
    half3 glassBase = mix(vibrant, half3(0.985, 0.992, 1.0), half(0.18));

    // Crisp Fresnel rim specular highlight (bright top-left caustic + gentle bottom-right bounce)
    float innerRim = smoothstep(5.5, 0.0, depth);
    float topLeftLight = clamp(dot(-n, normalize(float2(-0.38, -0.92))), 0.0, 1.0);
    float bottomRightBounce = clamp(dot(-n, normalize(float2(0.38, 0.92))), 0.0, 1.0);
    half spec = half(innerRim * (0.58 * topLeftLight + 0.28 * bottomRightBounce) + 0.04 * lensCurve);

    // Delicate inner optical depth shading along bottom bevel
    float bottomShade = clamp(dot(n, float2(0.0, 1.0)), 0.0, 1.0) * innerRim;
    half3 coolRim = half3(0.86, 0.93, 1.0) * half(0.09 * lensCurve);
    half3 finalRgb = clamp(glassBase + half3(spec) + coolRim - half3(0.03 * bottomShade), half(0.0), half(1.0));
    return half4(finalRgb, half(1.0));
}
"""

/**
 * Interactive Liquid Droplet Lens AGSL shader (API 33+):
 * Real-time convex water-drop magnification + chromatic edge dispersion on the active tab pill!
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
    half3 pageCanvas = half3(0.96, 0.97, 0.985);
    half a = clamp(s.a, half(0.0), half(1.0));
    return mix(pageCanvas, s.rgb / max(a, half(0.001)), a);
}

half4 main(float2 fragCoord) {
    float2 halfSize = size * 0.5;
    float2 p = fragCoord - halfSize;
    float r = min(cornerRadius, min(halfSize.x, halfSize.y));
    float d = sdRoundBox(p, halfSize, r);

    float depth = max(0.0, -d);
    float rimT = clamp(1.0 - depth / max(min(halfSize.x, halfSize.y) * 0.52, 6.0), 0.0, 1.0);
    float rimCurve = rimT * rimT * (3.0 - 2.0 * rimT);
    float2 n = sdfNormal(p, halfSize, r);

    // Convex lens magnification pulling center outward + steep meniscus bending at droplet edge
    float2 magCoord = halfSize + p / max(magnify, 1.0);
    float2 samplePos = clamp(magCoord - n * (rimCurve * 9.0), float2(0.0), size - float2(1.0));

    float2 disp = n * (rimCurve * chromatic);
    half3 cR = compositeOverCanvas(content.eval(clamp(samplePos + disp, float2(0.0), size - float2(1.0))));
    half3 cG = compositeOverCanvas(content.eval(samplePos));
    half3 cB = compositeOverCanvas(content.eval(clamp(samplePos - disp, float2(0.0), size - float2(1.0))));
    half3 refracted = half3(cR.r, cG.g, cB.b);

    // Luminous glossy liquid dome highlight + crisp top specular arc
    half lum = dot(refracted, half3(0.299, 0.587, 0.114));
    half3 vibrant = mix(half3(lum), refracted, half(1.35));
    half3 dome = mix(vibrant, half3(0.99, 0.996, 1.0), half(0.32));

    float innerRim = smoothstep(5.0, 0.0, depth);
    float topGlint = clamp(dot(-n, normalize(float2(-0.25, -0.97))), 0.0, 1.0);
    float bottomGlint = clamp(dot(-n, normalize(float2(0.25, 0.97))), 0.0, 1.0);
    half spec = half(innerRim * (0.68 * topGlint + 0.30 * bottomGlint));

    half3 finalRgb = clamp(dome + half3(spec) + half3(0.03, 0.06, 0.11) * half(rimCurve), half(0.0), half(1.0));
    return half4(finalRgb, half(1.0));
}
"""

@RequiresApi(Build.VERSION_CODES.TIRAMISU)
private fun buildLiquidGlassRenderEffect(
    widthPx: Float,
    heightPx: Float,
    blurRadius: Float = 16f,
    refractionScale: Float = 0.28f,
    chromaticPx: Float = 3.2f,
): androidx.compose.ui.graphics.RenderEffect? {
    if (widthPx < 4f || heightPx < 4f) return null
    return runCatching {
        val shader = RuntimeShader(LIQUID_GLASS_CAPSULE_AGSL).apply {
            setFloatUniform("size", widthPx, heightPx)
            setFloatUniform("cornerRadius", heightPx * 0.5f)
            setFloatUniform("refractionHeight", (heightPx * 0.38f).coerceIn(16f, 48f))
            setFloatUniform("refractionAmount", (heightPx * refractionScale).coerceIn(10f, 30f))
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
        val lightBlur = RenderEffect.createBlurEffect(6f, 6f, Shader.TileMode.CLAMP)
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
 * Draws a clean, ambient outer-only drop shadow strictly OUTSIDE the glass capsule silhouette
 * (`ClipOp.Difference`), never muddying the translucent crystal interior.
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
            Triple(2.dp.toPx(), 4.dp.toPx(), Color(0x140E1F3D)),
            Triple(6.dp.toPx(), 8.dp.toPx(), Color(0x0D0E1F3D)),
            Triple(11.dp.toPx(), 12.dp.toPx(), Color(0x070E1F3D)),
        )
        for ((spread, yOff, col) in layers) {
            drawRoundRect(
                color = col,
                topLeft = Offset(-spread, yOff - spread * 0.55f),
                size = Size(size.width + spread * 2f, size.height + spread * 1.25f),
                cornerRadius = CornerRadius(radius + spread, radius + spread),
            )
        }
    }
}

/**
 * Authentic Apple iOS 26 Liquid Glass Floating Dock Bar:
 * - Real-time AGSL frosted meniscus refraction + chromatic bevel dispersion (Android 13+)
 * - Interactive Q-elastic water-droplet lens with velocity-coupled squash & stretch on BOTH tap AND drag
 * - Press-down droplet magnification swell + smooth rubber-band scrubbing across tabs + crisp haptics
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

    // Continuous elastic index (0f..3f) driven by juicy Q-elastic spring on tap & live tracking on drag
    val thumbPos = remember { Animatable(activeTab.toFloat()) }
    var isTouching by remember { mutableStateOf(false) }
    var isDragging by remember { mutableStateOf(false) }
    var previewTab by remember { mutableStateOf<Int?>(null) }

    // Sync external tab changes with bouncy Q-elastic spring
    LaunchedEffect(activeTab) {
        if (!isTouching) {
            thumbPos.animateTo(
                targetValue = activeTab.toFloat(),
                animationSpec = spring(
                    dampingRatio = 0.54f,
                    stiffness = 320f,
                ),
            )
        }
    }

    val visualIdx = (previewTab ?: activeTab).coerceIn(0, tabs.lastIndex)
    val capsuleShape = RoundedCornerShape(999.dp)

    // Dock-wide outer glass AGSL effect
    val dockAgslEffect = remember(dockSizePx.x, dockSizePx.y) {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU && dockSizePx.x > 4f && dockSizePx.y > 4f) {
            buildLiquidGlassRenderEffect(dockSizePx.x, dockSizePx.y)
        } else {
            null
        }
    }

    // Whole-dock micro-elastic press response (subtle iOS 26 dock swell when scrubbing)
    val dockScale by animateFloatAsState(
        targetValue = if (isDragging) 1.018f else if (isTouching) 1.008f else 1f,
        animationSpec = spring(dampingRatio = 0.52f, stiffness = 420f),
        label = "liquid_dock_scale",
    )

    Box(
        modifier = modifier
            .fillMaxWidth()
            .height(64.dp)
            .graphicsLayer {
                scaleX = dockScale
                scaleY = dockScale
                transformOrigin = TransformOrigin.Center
            }
            .outerCapsuleGlassShadow()
            .onGloballyPositioned { coords ->
                dockOrigin = coords.positionInRoot()
                dockSizePx = Offset(coords.size.width.toFloat(), coords.size.height.toFloat())
            }
    ) {
        // 1. Crystal-Clear Refracted Backdrop Layer (clipped inside capsule)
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
                // Ultra-delicate top caustic sheen + crisp Fresnel hairline rim (zero milky veil!)
                Box(
                    modifier = Modifier
                        .matchParentSize()
                        .background(
                            Brush.verticalGradient(
                                0.0f to Color(0x4CFFFFFF),
                                0.24f to Color(0x0EFFFFFF),
                                0.78f to Color(0x06FFFFFF),
                                1.0f to Color(0x22DCEBFF),
                            )
                        )
                        .border(
                            width = 1.15.dp,
                            brush = Brush.linearGradient(
                                colors = listOf(
                                    Color(0xF5FFFFFF),
                                    Color(0x48FFFFFF),
                                    Color(0xB8D8EAFF),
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
                                    Color(0xD6FFFFFF),
                                    Color(0xC2F1F6FD),
                                )
                            )
                        )
                        .border(
                            width = 1.1.dp,
                            brush = Brush.linearGradient(
                                colors = listOf(Color(0xFAFFFFFF), Color(0x66FFFFFF), Color(0xC8DCEBFF))
                            ),
                            shape = capsuleShape,
                        )
                )
            }
        }

        // 2. Unified Interactive Q-Elastic Droplet Lens + Tab Items
        val padH = 5.dp
        val padV = 5.dp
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

                        // Immediately spring-glide droplet toward pressed tab for tactile responsiveness
                        val glideJob = scope.launch {
                            thumbPos.animateTo(
                                targetValue = initialIdx.toFloat(),
                                animationSpec = spring(dampingRatio = 0.56f, stiffness = 420f),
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
                                // Soft iOS-style rubber-band overscroll at left/right capsule boundaries
                                val elasticFrac = when {
                                    rawFrac < 0f -> rawFrac * 0.22f
                                    rawFrac > tabs.lastIndex.toFloat() ->
                                        tabs.lastIndex.toFloat() + (rawFrac - tabs.lastIndex.toFloat()) * 0.22f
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
                        // Elastic bounce-settle onto target tab
                        scope.launch {
                            thumbPos.animateTo(
                                targetValue = chosenIdx.toFloat(),
                                animationSpec = spring(
                                    dampingRatio = 0.50f,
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

            // Velocity-coupled Q-elastic squash & stretch: droplet stretches horizontally mid-flight
            // and gently squashes vertically to conserve liquid volume, then bounces cleanly!
            val speed = abs(thumbPos.velocity)
            val velocityStretchX = (speed * 0.028f).coerceIn(0f, 0.22f)
            val velocitySquashY = (speed * 0.011f).coerceIn(0f, 0.09f)

            val pressSwellX by animateFloatAsState(
                targetValue = if (isDragging) 0.13f else if (isTouching) 0.08f else 0f,
                animationSpec = spring(dampingRatio = 0.46f, stiffness = 460f),
                label = "droplet_swell_x",
            )
            val pressSwellY by animateFloatAsState(
                targetValue = if (isDragging) 0.09f else if (isTouching) 0.06f else 0f,
                animationSpec = spring(dampingRatio = 0.46f, stiffness = 460f),
                label = "droplet_swell_y",
            )

            val finalScaleX = (1f + velocityStretchX + pressSwellX).coerceIn(0.92f, 1.32f)
            val finalScaleY = (1f - velocitySquashY + pressSwellY).coerceIn(0.88f, 1.14f)

            // Live AGSL optical magnifying droplet effect (stronger magnification when pressed/dragging!)
            val dropletMagnify = if (isDragging) 1.15f else if (isTouching) 1.10f else 1.05f
            val dropletChromatic = if (isDragging) 3.8f else if (isTouching) 2.8f else 1.8f
            val dropletAgsl = remember(itemWidthPx.roundToInt(), itemHeightPx.roundToInt(), isDragging, isTouching) {
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU && itemWidthPx > 4f && itemHeightPx > 4f) {
                    buildLiquidDropletRenderEffect(itemWidthPx, itemHeightPx, dropletMagnify, dropletChromatic)
                } else {
                    null
                }
            }

            // Active Liquid Glass Droplet Pill (optically refracts & magnifies backdrop with Q-elastic stretch!)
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
                // Glossy water-drop dome sheen + bright specular caustic rim
                Box(
                    modifier = Modifier
                        .matchParentSize()
                        .background(
                            Brush.verticalGradient(
                                colors = if (isDragging || isTouching) {
                                    listOf(
                                        Color(0x5AFFFFFF),
                                        Color(0x1EDCEEFF),
                                        Color(0x46FFFFFF),
                                    )
                                } else {
                                    listOf(
                                        Color(0x88FFFFFF),
                                        Color(0x3EEAF3FF),
                                        Color(0x6EFFFFFF),
                                    )
                                }
                            )
                        )
                        .border(
                            width = if (isDragging || isTouching) 1.35.dp else 1.05.dp,
                            brush = Brush.linearGradient(
                                colors = listOf(
                                    Color(0xFFFFFFFF),
                                    Color(0x4CFFFFFF),
                                    Color(0xCBD4E7FF),
                                )
                            ),
                            shape = capsuleShape,
                        )
                )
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
                            selected -> 1.06f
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
