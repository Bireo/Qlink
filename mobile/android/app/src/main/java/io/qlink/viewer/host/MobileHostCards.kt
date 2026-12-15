package io.qlink.viewer.host

import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import android.content.Intent
import android.net.Uri
import android.os.Build
import android.os.PowerManager
import android.provider.Settings
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.rounded.*
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp

/**
 * Top card inside the refactored "远程协助" tab (keeping the existing 3-Tab LiquidGlassDockBar intact).
 * Allows one-tap enabling of pure standard non-Root Android hosting, copying device/assist codes,
 * toggling same-account fast direct connect, and launching the 3-step permission wizard.
 */
@Composable
fun LocalMobileHostCard(
    localShortId: String,
    localDeviceId: String,
    onRequestStartHosting: () -> Unit,
    onStopHosting: () -> Unit,
    onOpenPermissionGuide: () -> Unit,
    onToast: (String) -> Unit,
    modifier: Modifier = Modifier,
) {
    val context = LocalContext.current
    LaunchedEffect(Unit) {
        MobileHostStateStore.refreshAccessibilityStatus(context)
        MobileHostStateStore.batteryOptIgnored = isBatteryOptIgnored(context)
    }

    val isEnabled = MobileHostStateStore.hostEnabled
    val a11yReady = MobileHostStateStore.accessibilityEnabled
    val activeViewer = MobileHostStateStore.activeViewerName
    val formattedId = remember(localShortId, localDeviceId) {
        val d = localShortId.filter { it.isDigit() }
        if (d.length == 9) "${d.substring(0, 3)} ${d.substring(3, 6)} ${d.substring(6, 9)}"
        else localShortId.ifBlank { localDeviceId }
    }
    val formattedCode = remember(MobileHostStateStore.assistCode) {
        val c = MobileHostStateStore.assistCode
        if (c.length == 6) "${c.substring(0, 3)} ${c.substring(3, 6)}" else c
    }

    Card(
        shape = RoundedCornerShape(20.dp),
        colors = CardDefaults.cardColors(containerColor = Color.White),
        modifier = modifier.fillMaxWidth(),
    ) {
        Column(
            modifier = Modifier.padding(18.dp),
            verticalArrangement = Arrangement.spacedBy(12.dp),
        ) {
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.SpaceBetween,
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Row(
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    Box(
                        Modifier
                            .size(9.dp)
                            .clip(CircleShape)
                            .background(
                                when {
                                    activeViewer.isNotBlank() -> Color(0xFFFF3B30)
                                    isEnabled -> Color(0xFF34C759)
                                    else -> Color(0xFFADB5C2)
                                },
                            ),
                    )
                    Column {
                        Text(
                            text = "本机允许被控",
                            fontSize = 16.sp,
                            fontWeight = FontWeight.SemiBold,
                            color = Color(0xFF141824),
                        )
                        Text(
                            text = MobileHostStateStore.hostStateDetail,
                            fontSize = 12.sp,
                            color = if (activeViewer.isNotBlank()) Color(0xFFE53935) else Color(0xFF6B7485),
                        )
                    }
                }
                Switch(
                    checked = isEnabled,
                    onCheckedChange = { checked ->
                        if (checked) onRequestStartHosting() else onStopHosting()
                    },
                )
            }

            // Device ID & Assist Code panel
            Surface(
                shape = RoundedCornerShape(14.dp),
                color = Color(0xFFF5F7FB),
                modifier = Modifier.fillMaxWidth(),
            ) {
                Column(
                    modifier = Modifier.padding(horizontal = 14.dp, vertical = 12.dp),
                    verticalArrangement = Arrangement.spacedBy(10.dp),
                ) {
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.SpaceBetween,
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        Column {
                            Text("本机设备码", fontSize = 11.5.sp, color = Color(0xFF6E7788))
                            Text(
                                text = formattedId,
                                fontSize = 20.sp,
                                fontWeight = FontWeight.Bold,
                                fontFamily = FontFamily.Monospace,
                                color = Color(0xFF111827),
                            )
                        }
                        TextButton(onClick = {
                            copyToClipboard(context, formattedId.replace(" ", ""))
                            onToast("已复制本机设备码")
                        }) {
                            Text("复制", color = Color(0xFF1677FF), fontWeight = FontWeight.SemiBold)
                        }
                    }

                    HorizontalDivider(color = Color(0x14000000))

                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.SpaceBetween,
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        Column {
                            Text("临时协助验证码", fontSize = 11.5.sp, color = Color(0xFF6E7788))
                            Text(
                                text = formattedCode,
                                fontSize = 18.sp,
                                fontWeight = FontWeight.Bold,
                                fontFamily = FontFamily.Monospace,
                                color = Color(0xFF1677FF),
                            )
                        }
                        Row(horizontalArrangement = Arrangement.spacedBy(2.dp)) {
                            IconButton(
                                onClick = {
                                    MobileHostStateStore.rotateAssistCode()
                                    onToast("已刷新协助验证码")
                                },
                                modifier = Modifier.size(34.dp),
                            ) {
                                Icon(Icons.Rounded.Refresh, contentDescription = "刷新", tint = Color(0xFF556070), modifier = Modifier.size(18.dp))
                            }
                            TextButton(onClick = {
                                val msg = "我正在使用 Qlink 请求远程协助\n设备码：$formattedId\n协助验证码：${MobileHostStateStore.assistCode}"
                                copyToClipboard(context, msg)
                                onToast("已复制求助口令，可直接粘贴发给对方")
                            }) {
                                Text("分享口令", color = Color(0xFF1677FF), fontWeight = FontWeight.SemiBold)
                            }
                        }
                    }
                }
            }

            // Permission health & Same-account fast connect
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.SpaceBetween,
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Surface(
                    shape = CircleShape,
                    color = if (a11yReady) Color(0x1A34C759) else Color(0x1AFF9500),
                    modifier = Modifier.clickable(onClick = onOpenPermissionGuide),
                ) {
                    Row(
                        modifier = Modifier.padding(horizontal = 11.dp, vertical = 6.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(5.dp),
                    ) {
                        Icon(
                            imageVector = if (a11yReady) Icons.Rounded.Verified else Icons.Rounded.WarningAmber,
                            contentDescription = null,
                            tint = if (a11yReady) Color(0xFF219653) else Color(0xFFD97706),
                            modifier = Modifier.size(15.dp),
                        )
                        Text(
                            text = if (a11yReady) "操控权限已就绪" else "需开启无障碍操控 · 点此配置",
                            fontSize = 12.sp,
                            fontWeight = FontWeight.Medium,
                            color = if (a11yReady) Color(0xFF1F7A47) else Color(0xFFB45309),
                        )
                    }
                }

                Row(
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(4.dp),
                    modifier = Modifier.clickable {
                        val next = !MobileHostStateStore.sameAccountAutoApprove
                        QlinkHostService.setSameAccountAutoApprove(next)
                    },
                ) {
                    Checkbox(
                        checked = MobileHostStateStore.sameAccountAutoApprove,
                        onCheckedChange = { QlinkHostService.setSameAccountAutoApprove(it) },
                        modifier = Modifier.size(20.dp),
                    )
                    Text("同账号免确认", fontSize = 12.sp, color = Color(0xFF4B5563))
                }
            }

            // Active session quick control bar inside the card
            if (activeViewer.isNotBlank()) {
                Surface(
                    shape = RoundedCornerShape(12.dp),
                    color = Color(0x16FF3B30),
                    modifier = Modifier.fillMaxWidth(),
                ) {
                    Row(
                        modifier = Modifier.padding(horizontal = 12.dp, vertical = 9.dp),
                        horizontalArrangement = Arrangement.SpaceBetween,
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        Text(
                            text = "正与 $activeViewer 连接中",
                            fontSize = 12.5.sp,
                            fontWeight = FontWeight.SemiBold,
                            color = Color(0xFFC62828),
                        )
                        Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                            TextButton(
                                onClick = { QlinkHostService.setPrivacyPaused(!MobileHostStateStore.privacyPaused) },
                                contentPadding = PaddingValues(horizontal = 8.dp, vertical = 2.dp),
                            ) {
                                Text(
                                    if (MobileHostStateStore.privacyPaused) "恢复画面" else "暂停画面",
                                    fontSize = 12.sp,
                                )
                            }
                            Button(
                                onClick = { QlinkHostService.kickActiveSession() },
                                colors = ButtonDefaults.buttonColors(containerColor = Color(0xFFE53935)),
                                shape = CircleShape,
                                contentPadding = PaddingValues(horizontal = 12.dp, vertical = 2.dp),
                            ) {
                                Text("立即断开", fontSize = 12.sp)
                            }
                        }
                    }
                }
            }
        }
    }
}

/**
 * 3-step foolproof permission checklist dialog for non-Root Android hosting.
 */
@Composable
fun HostPermissionGuideDialog(
    onRequestProjection: () -> Unit,
    onDismiss: () -> Unit,
) {
    val context = LocalContext.current
    var a11yOk by remember { mutableStateOf(MobileHostStateStore.refreshAccessibilityStatus(context)) }
    var battOk by remember { mutableStateOf(isBatteryOptIgnored(context)) }

    AlertDialog(
        onDismissRequest = onDismiss,
        title = {
            Text("开启手机被控 · 3 步权限引导", fontSize = 17.sp, fontWeight = FontWeight.Bold)
        },
        text = {
            Column(verticalArrangement = Arrangement.spacedBy(12.dp)) {
                Text(
                    text = "采用 Android 官方安全接口（无需 Root），完成后随时可在通知栏或悬浮胶囊一键断开。",
                    fontSize = 12.5.sp,
                    color = Color(0xFF5A6475),
                )

                PermissionStepRow(
                    step = "1",
                    title = "屏幕共享授权（必选）",
                    desc = "允许共享当前屏幕画面，系统弹窗请点「立即开始 / 整个屏幕」",
                    done = MobileHostStateStore.hasProjectionGrant,
                    actionLabel = if (MobileHostStateStore.hasProjectionGrant) "已开启" else "去授权",
                    onAction = {
                        onDismiss()
                        onRequestProjection()
                    },
                )

                PermissionStepRow(
                    step = "2",
                    title = "远程操控权限（无障碍）",
                    desc = "用于在授权后执行远程点击、滑动与返回导航；不开启也可仅观看与画笔标注",
                    done = a11yOk,
                    actionLabel = if (a11yOk) "已开启" else "去开启",
                    onAction = {
                        runCatching {
                            context.startActivity(
                                Intent(Settings.ACTION_ACCESSIBILITY_SETTINGS).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK),
                            )
                        }
                    },
                )

                PermissionStepRow(
                    step = "3",
                    title = "后台防断开保护（推荐）",
                    desc = "忽略电池优化，防止切到微信/设置时系统误杀远控服务",
                    done = battOk,
                    actionLabel = if (battOk) "已设置" else "去设置",
                    onAction = {
                        runCatching {
                            val intent = Intent(Settings.ACTION_REQUEST_IGNORE_BATTERY_OPTIMIZATIONS).apply {
                                data = Uri.parse("package:${context.packageName}")
                                addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
                            }
                            context.startActivity(intent)
                        }
                    },
                )
            }
        },
        confirmButton = {
            TextButton(onClick = {
                a11yOk = MobileHostStateStore.refreshAccessibilityStatus(context)
                battOk = isBatteryOptIgnored(context)
                if (!MobileHostStateStore.hostEnabled) {
                    onDismiss()
                    onRequestProjection()
                } else {
                    onDismiss()
                }
            }) {
                Text(if (MobileHostStateStore.hostEnabled) "完成" else "立即开启被控", fontWeight = FontWeight.SemiBold)
            }
        },
        dismissButton = {
            TextButton(onClick = onDismiss) { Text("稍后再说") }
        },
    )
}

@Composable
private fun PermissionStepRow(
    step: String,
    title: String,
    desc: String,
    done: Boolean,
    actionLabel: String,
    onAction: () -> Unit,
) {
    Surface(
        shape = RoundedCornerShape(14.dp),
        color = Color(0xFFF5F7FB),
        modifier = Modifier.fillMaxWidth(),
    ) {
        Row(
            modifier = Modifier.padding(12.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(10.dp),
        ) {
            Box(
                modifier = Modifier
                    .size(26.dp)
                    .clip(CircleShape)
                    .background(if (done) Color(0xFF34C759) else Color(0xFF1677FF)),
                contentAlignment = Alignment.Center,
            ) {
                Text(if (done) "✓" else step, color = Color.White, fontSize = 12.sp, fontWeight = FontWeight.Bold)
            }
            Column(modifier = Modifier.weight(1f)) {
                Text(title, fontSize = 13.5.sp, fontWeight = FontWeight.SemiBold, color = Color(0xFF141824))
                Text(desc, fontSize = 11.5.sp, color = Color(0xFF667085))
            }
            TextButton(onClick = onAction, contentPadding = PaddingValues(horizontal = 8.dp)) {
                Text(actionLabel, fontSize = 12.sp, fontWeight = FontWeight.SemiBold)
            }
        }
    }
}

/**
 * Graded approval dialog displayed when a partner connects via assist code.
 */
@Composable
fun IncomingHostApprovalDialog(
    request: PendingHostApproval,
    onApproveControl: () -> Unit,
    onApproveWatchOnly: () -> Unit,
    onReject: () -> Unit,
) {
    val canControl = MobileHostStateStore.accessibilityEnabled
    AlertDialog(
        onDismissRequest = onReject,
        title = {
            Text("收到远程协助连接请求", fontSize = 17.sp, fontWeight = FontWeight.Bold)
        },
        text = {
            Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
                Text(
                    text = "${request.viewerName}（${request.viewerPlatform.uppercase()}）正在请求连接本机。",
                    fontSize = 14.sp,
                    fontWeight = FontWeight.Medium,
                )
                Text(
                    text = if (canControl) {
                        "您可以选择「允许操控」让对方协助操作，或选择「仅允许观看」只共享画面与语音/标注。"
                    } else {
                        "当前未开启无障碍操控权限，本次将仅以「观看与标注」模式连接。"
                    },
                    fontSize = 12.5.sp,
                    color = Color(0xFF5F6B7C),
                )
            }
        },
        confirmButton = {
            Row(horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                OutlinedButton(onClick = onApproveWatchOnly, shape = CircleShape) {
                    Text("仅观看", fontSize = 12.5.sp)
                }
                if (canControl) {
                    Button(
                        onClick = onApproveControl,
                        shape = CircleShape,
                        colors = ButtonDefaults.buttonColors(containerColor = Color(0xFF1677FF)),
                    ) {
                        Text("允许操控", fontSize = 12.5.sp, fontWeight = FontWeight.SemiBold)
                    }
                }
            }
        },
        dismissButton = {
            TextButton(onClick = onReject) {
                Text("拒绝", color = Color(0xFFE53935))
            }
        },
    )
}

private fun copyToClipboard(context: Context, text: String) {
    runCatching {
        val cm = context.getSystemService(Context.CLIPBOARD_SERVICE) as? ClipboardManager
        cm?.setPrimaryClip(ClipData.newPlainText("qlink", text))
    }
}

private fun isBatteryOptIgnored(context: Context): Boolean {
    return if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.M) {
        val pm = context.getSystemService(Context.POWER_SERVICE) as? PowerManager
        pm?.isIgnoringBatteryOptimizations(context.packageName) == true
    } else true
}
