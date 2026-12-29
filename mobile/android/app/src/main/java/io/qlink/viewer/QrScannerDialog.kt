package io.qlink.viewer

import android.Manifest
import android.content.Context
import android.content.pm.PackageManager
import android.media.AudioManager
import android.media.ToneGenerator
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.os.VibrationEffect
import android.os.Vibrator
import android.util.Size
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.camera.core.Camera
import androidx.camera.core.CameraSelector
import androidx.camera.core.ImageAnalysis
import androidx.camera.core.ImageProxy
import androidx.camera.core.Preview
import androidx.camera.lifecycle.ProcessCameraProvider
import androidx.camera.view.PreviewView
import androidx.compose.animation.animateColorAsState
import androidx.compose.animation.core.LinearEasing
import androidx.compose.animation.core.RepeatMode
import androidx.compose.animation.core.animateFloat
import androidx.compose.animation.core.infiniteRepeatable
import androidx.compose.animation.core.rememberInfiniteTransition
import androidx.compose.animation.core.tween
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.rounded.ArrowBack
import androidx.compose.material.icons.rounded.CheckCircle
import androidx.compose.material.icons.rounded.FlashlightOff
import androidx.compose.material.icons.rounded.FlashlightOn
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.geometry.CornerRadius
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size as ComposeSize
import androidx.compose.ui.graphics.BlendMode
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.CompositingStrategy
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.compose.ui.viewinterop.AndroidView
import androidx.core.content.ContextCompat
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.LifecycleEventObserver
import androidx.lifecycle.compose.LocalLifecycleOwner
import com.google.zxing.BarcodeFormat
import com.google.zxing.BinaryBitmap
import com.google.zxing.DecodeHintType
import com.google.zxing.MultiFormatReader
import com.google.zxing.PlanarYUVLuminanceSource
import com.google.zxing.common.HybridBinarizer
import com.google.zxing.multi.qrcode.QRCodeMultiReader
import io.qlink.viewer.remote.AppleCapsuleButton
import io.qlink.viewer.remote.AppleModalSheetDialog
import io.qlink.viewer.remote.AppleTextField
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import java.util.concurrent.Executors
import java.util.concurrent.atomic.AtomicBoolean

private fun playQrSuccessFeedback(context: Context) {
    runCatching {
        val vib = context.getSystemService(Context.VIBRATOR_SERVICE) as? Vibrator
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            vib?.vibrate(VibrationEffect.createOneShot(36L, VibrationEffect.DEFAULT_AMPLITUDE))
        } else {
            @Suppress("DEPRECATION")
            vib?.vibrate(36L)
        }
    }
    runCatching {
        val tg = ToneGenerator(AudioManager.STREAM_NOTIFICATION, 88)
        tg.startTone(ToneGenerator.TONE_PROP_BEEP, 115)
        Handler(Looper.getMainLooper()).postDelayed({ runCatching { tg.release() } }, 240L)
    }
}

/**
 * Pure-local CameraX + ZXing QR code scanner (no Google Play Services required, works on all China Android phones).
 * Features darkened vignette cutout, animated laser scan beam, corner brackets, torch toggle,
 * and crisp audio + haptic + green lock-on feedback on detection.
 */
@Composable
fun QrScannerScreen(
    onVerify: suspend (String) -> Result<Unit>,
    onClose: () -> Unit,
    permissionController: AndroidPermissionController? = null,
) {
    val context = LocalContext.current
    val activity = remember(context) { AndroidPermissionController.findActivity(context) }
    val permController = permissionController ?: remember(context) { AndroidPermissionController(context) }
    val lifecycleOwner = LocalLifecycleOwner.current
    val scope = rememberCoroutineScope()
    val cameraPermState = permController.snapshot.camera
    val hasPermission = cameraPermState == PermissionState.GRANTED
    var showCameraSettingsDialog by remember { mutableStateOf(false) }
    var manualInput by remember { mutableStateOf("") }
    var showManual by remember { mutableStateOf(false) }
    var torchOn by remember { mutableStateOf(false) }
    var hasTorch by remember { mutableStateOf(false) }
    var boundCamera by remember { mutableStateOf<Camera?>(null) }
    var lockedSuccess by remember { mutableStateOf(false) }
    var verifyingText by remember { mutableStateOf<String?>(null) }
    var verifyError by remember { mutableStateOf<String?>(null) }
    var ignoredOtherQr by remember { mutableStateOf(false) }
    val detectedOnce = remember { AtomicBoolean(false) }

    fun triggerVerify(raw: String) {
        torchOn = false
        runCatching { boundCamera?.cameraControl?.enableTorch(false) }
        lockedSuccess = true
        verifyError = null
        verifyingText = "已识别 Qlink 二维码"
        playQrSuccessFeedback(context)
        scope.launch {
            val started = System.currentTimeMillis()
            delay(240L)
            verifyingText = "正在校验登录会话..."
            val res = onVerify(raw)
            val elapsed = System.currentTimeMillis() - started
            if (elapsed < 680L) delay(680L - elapsed)
            res.onSuccess {
                verifyingText = "识别成功"
                delay(220L)
                onClose()
            }.onFailure { err ->
                lockedSuccess = false
                verifyingText = null
                verifyError = err.message ?: "二维码已失效，请刷新后重试"
            }
        }
    }

    DisposableEffect(lifecycleOwner, activity) {
        val observer = LifecycleEventObserver { _, event ->
            if (event == Lifecycle.Event.ON_RESUME) {
                permController.refresh(activity)
            }
        }
        lifecycleOwner.lifecycle.addObserver(observer)
        onDispose { lifecycleOwner.lifecycle.removeObserver(observer) }
    }

    val launcher = rememberLauncherForActivityResult(ActivityResultContracts.RequestPermission()) { granted ->
        val nextState = permController.onPermissionResult(activity, Manifest.permission.CAMERA, granted)
        if (!granted && nextState == PermissionState.PERMANENTLY_DENIED) {
            showCameraSettingsDialog = true
        }
    }

    fun requestCameraOrOpenSettings() {
        val state = permController.getCameraState(activity)
        if (state == PermissionState.PERMANENTLY_DENIED) {
            showCameraSettingsDialog = true
        } else {
            permController.preparePermissionRequest(Manifest.permission.CAMERA)
            launcher.launch(Manifest.permission.CAMERA)
        }
    }

    LaunchedEffect(Unit) {
        if (!hasPermission) {
            requestCameraOrOpenSettings()
        }
    }

    val laserTransition = rememberInfiniteTransition(label = "qr_laser_beam")
    val laserProgress by laserTransition.animateFloat(
        initialValue = 0f,
        targetValue = 1f,
        animationSpec = infiniteRepeatable(
            animation = tween(durationMillis = 1900, easing = LinearEasing),
            repeatMode = RepeatMode.Reverse,
        ),
        label = "qr_laser_progress",
    )
    val accentColor by animateColorAsState(
        targetValue = if (lockedSuccess) Color(0xFF34C759) else Color(0xFF0A84FF),
        label = "qr_accent_color",
    )

    Box(modifier = Modifier.fillMaxSize().background(Color.Black)) {
        if (hasPermission && !showManual) {
            val executor = remember { Executors.newSingleThreadExecutor() }
            DisposableEffect(Unit) {
                onDispose {
                    runCatching { boundCamera?.cameraControl?.enableTorch(false) }
                    executor.shutdown()
                }
            }
            AndroidView(
                modifier = Modifier.fillMaxSize(),
                factory = { ctx ->
                    val previewView = PreviewView(ctx)
                    val providerFuture = ProcessCameraProvider.getInstance(ctx)
                    providerFuture.addListener({
                        runCatching {
                            val provider = providerFuture.get()
                            val preview = Preview.Builder().build().also {
                                it.surfaceProvider = previewView.surfaceProvider
                            }
                            val hints = mapOf(
                                DecodeHintType.POSSIBLE_FORMATS to listOf(BarcodeFormat.QR_CODE),
                                DecodeHintType.TRY_HARDER to true,
                            )
                            val multiReader = QRCodeMultiReader()
                            val singleReader = MultiFormatReader().apply { setHints(hints) }
                            val analysis = ImageAnalysis.Builder()
                                .setTargetResolution(Size(1280, 720))
                                .setBackpressureStrategy(ImageAnalysis.STRATEGY_KEEP_ONLY_LATEST)
                                .build()
                            analysis.setAnalyzer(executor) { image: ImageProxy ->
                                try {
                                    if (!detectedOnce.get()) {
                                        val (validQr, sawIgnored) = decodeBestQlinkQrFromYuv(multiReader, singleReader, hints, image)
                                        if (validQr != null && detectedOnce.compareAndSet(false, true)) {
                                            previewView.post {
                                                ignoredOtherQr = false
                                                triggerVerify(validQr)
                                            }
                                        } else {
                                            previewView.post { ignoredOtherQr = sawIgnored }
                                        }
                                    }
                                } finally {
                                    image.close()
                                }
                            }
                            provider.unbindAll()
                            val cam = provider.bindToLifecycle(
                                lifecycleOwner,
                                CameraSelector.DEFAULT_BACK_CAMERA,
                                preview,
                                analysis
                            )
                            boundCamera = cam
                            hasTorch = cam.cameraInfo.hasFlashUnit()
                        }
                    }, ContextCompat.getMainExecutor(ctx))
                    previewView
                }
            )

            // Darkened vignette cutout + corner brackets + smooth sweeping laser beam
            Canvas(
                modifier = Modifier
                    .fillMaxSize()
                    .graphicsLayer(compositingStrategy = CompositingStrategy.Offscreen)
            ) {
                val frameSide = minOf(size.width * 0.66f, 260.dp.toPx())
                val left = (size.width - frameSide) * 0.5f
                val top = (size.height - frameSide) * 0.44f
                val cornerRad = 22.dp.toPx()

                // Scrim + rounded transparent cutout
                drawRect(color = Color(0x9A000000))
                drawRoundRect(
                    color = Color.Transparent,
                    topLeft = Offset(left, top),
                    size = ComposeSize(frameSide, frameSide),
                    cornerRadius = CornerRadius(cornerRad, cornerRad),
                    blendMode = BlendMode.Clear,
                )

                // Subtle glass border
                drawRoundRect(
                    color = accentColor.copy(alpha = if (lockedSuccess) 0.9f else 0.35f),
                    topLeft = Offset(left, top),
                    size = ComposeSize(frameSide, frameSide),
                    cornerRadius = CornerRadius(cornerRad, cornerRad),
                    style = androidx.compose.ui.graphics.drawscope.Stroke(width = if (lockedSuccess) 3.dp.toPx() else 1.2.dp.toPx()),
                )

                // 4 glowing corner brackets
                val bracketLen = 28.dp.toPx()
                val strokeW = 4.dp.toPx()
                val pad = 2.dp.toPx()
                val bx0 = left - pad
                val by0 = top - pad
                val bx1 = left + frameSide + pad
                val by1 = top + frameSide + pad
                val corners = listOf(
                    Triple(Offset(bx0, by0 + bracketLen), Offset(bx0, by0), Offset(bx0 + bracketLen, by0)),
                    Triple(Offset(bx1 - bracketLen, by0), Offset(bx1, by0), Offset(bx1, by0 + bracketLen)),
                    Triple(Offset(bx0, by1 - bracketLen), Offset(bx0, by1), Offset(bx0 + bracketLen, by1)),
                    Triple(Offset(bx1 - bracketLen, by1), Offset(bx1, by1), Offset(bx1, by1 - bracketLen)),
                )
                corners.forEach { (a, b, c) ->
                    drawLine(accentColor, a, b, strokeWidth = strokeW, cap = StrokeCap.Round)
                    drawLine(accentColor, b, c, strokeWidth = strokeW, cap = StrokeCap.Round)
                }

                // Animated laser scan beam (hides cleanly on green lock-on)
                if (!lockedSuccess) {
                    val beamInset = 14.dp.toPx()
                    val beamY = top + beamInset + (frameSide - beamInset * 2f) * laserProgress
                    val glowH = 26.dp.toPx()
                    drawRect(
                        brush = Brush.verticalGradient(
                            colors = listOf(Color.Transparent, accentColor.copy(alpha = 0.28f), Color.Transparent),
                            startY = beamY - glowH * 0.5f,
                            endY = beamY + glowH * 0.5f,
                        ),
                        topLeft = Offset(left + 10.dp.toPx(), beamY - glowH * 0.5f),
                        size = ComposeSize(frameSide - 20.dp.toPx(), glowH),
                    )
                    drawLine(
                        brush = Brush.horizontalGradient(
                            colors = listOf(Color.Transparent, accentColor, Color.White, accentColor, Color.Transparent),
                            startX = left + 10.dp.toPx(),
                            endX = left + frameSide - 10.dp.toPx(),
                        ),
                        start = Offset(left + 10.dp.toPx(), beamY),
                        end = Offset(left + frameSide - 10.dp.toPx(), beamY),
                        strokeWidth = 2.6.dp.toPx(),
                        cap = StrokeCap.Round,
                    )
                }
            }

            // Center green lock-on indicator + bottom status & torch control
            Column(
                modifier = Modifier
                    .align(Alignment.BottomCenter)
                    .navigationBarsPadding()
                    .padding(bottom = 52.dp, start = 24.dp, end = 24.dp),
                horizontalAlignment = Alignment.CenterHorizontally,
                verticalArrangement = Arrangement.spacedBy(18.dp),
            ) {
                Surface(
                    shape = CircleShape,
                    color = if (lockedSuccess) Color(0xD91A6BFF) else Color(0x99121620),
                ) {
                    Row(
                        modifier = Modifier.padding(horizontal = 16.dp, vertical = 9.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(7.dp),
                    ) {
                        if (lockedSuccess) {
                            Icon(
                                Icons.Rounded.CheckCircle,
                                contentDescription = null,
                                tint = Color.White,
                                modifier = Modifier.size(16.dp),
                            )
                        }
                        Text(
                            text = when {
                                lockedSuccess -> verifyingText ?: "已识别二维码，正在验证..."
                                verifyError != null -> "二维码校验未通过"
                                ignoredOtherQr -> "已过滤无关二维码，请对准 Qlink 登录码"
                                else -> "将电脑端 Qlink 登录二维码置于框内"
                            },
                            color = Color.White,
                            fontSize = 13.5.sp,
                            fontWeight = FontWeight.Medium,
                        )
                    }
                }

                if (hasTorch) {
                    Column(
                        horizontalAlignment = Alignment.CenterHorizontally,
                        verticalArrangement = Arrangement.spacedBy(6.dp),
                        modifier = Modifier
                            .clip(RoundedCornerShape(16.dp))
                            .clickable {
                                val next = !torchOn
                                torchOn = next
                                runCatching { boundCamera?.cameraControl?.enableTorch(next) }
                            }
                            .padding(horizontal = 14.dp, vertical = 6.dp),
                    ) {
                        Box(
                            modifier = Modifier
                                .size(50.dp)
                                .clip(CircleShape)
                                .background(if (torchOn) Color(0xFF0A84FF) else Color(0x88181C24))
                                .border(1.dp, if (torchOn) Color(0x88FFFFFF) else Color(0x38FFFFFF), CircleShape),
                            contentAlignment = Alignment.Center,
                        ) {
                            Icon(
                                if (torchOn) Icons.Rounded.FlashlightOn else Icons.Rounded.FlashlightOff,
                                contentDescription = "手电筒",
                                tint = Color.White,
                                modifier = Modifier.size(22.dp),
                            )
                        }
                        Text(
                            text = if (torchOn) "关闭照明" else "轻触照亮",
                            color = Color(0xD9FFFFFF),
                            fontSize = 12.sp,
                        )
                    }
                }
            }
        } else {
            Column(
                modifier = Modifier
                    .align(Alignment.Center)
                    .padding(horizontal = 28.dp)
                    .fillMaxWidth()
                    .clip(RoundedCornerShape(22.dp))
                    .background(Color(0xFF1A1F2C))
                    .padding(22.dp),
                horizontalAlignment = Alignment.CenterHorizontally
            ) {
                Text(
                    if (hasPermission) "手动输入二维码内容" else "需要相机权限以扫码授权",
                    color = Color.White,
                    fontSize = 17.sp,
                    fontWeight = FontWeight.SemiBold
                )
                Spacer(Modifier.height(10.dp))
                Text(
                    "可点击下方授权相机，或直接粘贴电脑端二维码口令（qlink://qr-login?id=...）",
                    color = Color(0xFFAAB4C8),
                    fontSize = 13.sp
                )
                Spacer(Modifier.height(14.dp))
                AppleTextField(
                    value = manualInput,
                    onValueChange = { manualInput = it },
                    placeholder = "qlink://qr-login?id=...",
                    darkTheme = true,
                )
                Spacer(Modifier.height(14.dp))
                Row(horizontalArrangement = Arrangement.spacedBy(10.dp), modifier = Modifier.fillMaxWidth()) {
                    if (!hasPermission) {
                        AppleCapsuleButton(
                            text = if (cameraPermState == PermissionState.PERMANENTLY_DENIED) "前往系统设置" else "授权相机",
                            onClick = { requestCameraOrOpenSettings() },
                            containerColor = Color(0xFF2D374B),
                            height = 44.dp,
                            modifier = Modifier.weight(1f),
                        )
                    }
                    AppleCapsuleButton(
                        text = if (verifyingText != null) "校验中..." else "继续授权",
                        onClick = {
                            val trimmed = manualInput.trim()
                            if (trimmed.isNotBlank() && verifyingText == null) {
                                if (hasPermission) showManual = false
                                detectedOnce.set(true)
                                triggerVerify(trimmed)
                            }
                        },
                        enabled = manualInput.isNotBlank() && verifyingText == null,
                        containerColor = Color(0xFF2F78FF),
                        height = 44.dp,
                        modifier = Modifier.weight(1f),
                    )
                }
            }
        }

        // Post-scan frosted verification / error card (rendered above BOTH camera and manual views!)
        if (verifyingText != null || verifyError != null) {
            Surface(
                modifier = Modifier.align(Alignment.Center).offset(y = (-42).dp).padding(horizontal = 36.dp),
                shape = RoundedCornerShape(22.dp),
                color = Color(0xE6121620),
            ) {
                Column(
                    modifier = Modifier.padding(horizontal = 24.dp, vertical = 20.dp),
                    horizontalAlignment = Alignment.CenterHorizontally,
                    verticalArrangement = Arrangement.spacedBy(12.dp),
                ) {
                    if (verifyingText != null) {
                        CircularProgressIndicator(
                            color = Color(0xFF4CA8FF),
                            strokeWidth = 3.dp,
                            modifier = Modifier.size(34.dp),
                        )
                        Text(verifyingText ?: "", color = Color.White, fontSize = 14.5.sp, fontWeight = FontWeight.SemiBold)
                        Text("安全加密校验中", color = Color(0xB3FFFFFF), fontSize = 11.5.sp)
                    } else if (verifyError != null) {
                        Text(verifyError ?: "", color = Color.White, fontSize = 13.sp)
                        AppleCapsuleButton(
                            text = if (hasPermission && !showManual) "重新扫码" else "关闭提示",
                            onClick = {
                                verifyError = null
                                lockedSuccess = false
                                detectedOnce.set(false)
                            },
                            containerColor = Color(0xFF0A84FF),
                            height = 38.dp,
                        )
                    }
                }
            }
        }

        // Top Bar
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .statusBarsPadding()
                .padding(horizontal = 16.dp, vertical = 12.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.SpaceBetween
        ) {
            IconButton(
                onClick = onClose,
                modifier = Modifier.size(40.dp).clip(CircleShape).background(Color(0x88000000))
            ) {
                Icon(Icons.AutoMirrored.Rounded.ArrowBack, contentDescription = "返回", tint = Color.White)
            }
            Text("扫码授权电脑登录", color = Color.White, fontSize = 16.sp, fontWeight = FontWeight.SemiBold)
            TextButton(
                enabled = verifyingText == null,
                onClick = {
                    val nextManual = !showManual
                    showManual = nextManual
                    if (!nextManual) {
                        verifyError = null
                        lockedSuccess = false
                        detectedOnce.set(false)
                    }
                }
            ) {
                Text(if (showManual) "扫码" else "手动", color = Color(0xFF8BB8FF))
            }
        }
    }

    if (showCameraSettingsDialog) {
        AppleModalSheetDialog(
            onDismiss = { showCameraSettingsDialog = false },
            title = "需要相机权限",
            subtitle = "相机权限已被拒绝，请前往系统设置手动开启相机权限以扫描登录二维码。",
            darkTheme = true,
            primaryLabel = "前往系统设置",
            onPrimary = {
                showCameraSettingsDialog = false
                permController.openAppDetailsSettings(context)
            },
            secondaryLabel = "取消",
            onSecondary = { showCameraSettingsDialog = false },
        )
    }
}

private fun decodeBestQlinkQrFromYuv(
    multiReader: QRCodeMultiReader,
    singleReader: MultiFormatReader,
    hints: Map<DecodeHintType, Any>,
    image: ImageProxy,
): Pair<String?, Boolean> {
    val plane = image.planes.firstOrNull() ?: return null to false
    val buf = plane.buffer
    val bytes = ByteArray(buf.remaining())
    buf.get(bytes)
    val src = PlanarYUVLuminanceSource(
        bytes,
        plane.rowStride,
        image.height,
        0,
        0,
        image.width,
        image.height,
        false
    )
    val bitmap = BinaryBitmap(HybridBinarizer(src))
    val results = runCatching { multiReader.decodeMultiple(bitmap, hints).toList() }
        .getOrElse {
            runCatching { listOf(singleReader.decodeWithState(bitmap)) }
                .getOrDefault(emptyList())
                .also { singleReader.reset() }
        }
    if (results.isEmpty()) return null to false
    val cx = image.width * 0.5f
    val cy = image.height * 0.5f
    val valid = results.filter { !it.text.isNullOrBlank() && HubAccountClient.isValidQlinkLoginQr(it.text) }
    if (valid.isEmpty()) return null to true
    val best = valid.minByOrNull { r ->
        val pts = r.resultPoints
        if (pts.isNullOrEmpty()) Float.MAX_VALUE
        else {
            val mx = pts.map { it.x }.average().toFloat()
            val my = pts.map { it.y }.average().toFloat()
            (mx - cx) * (mx - cx) + (my - cy) * (my - cy)
        }
    }
    return best?.text to false
}
