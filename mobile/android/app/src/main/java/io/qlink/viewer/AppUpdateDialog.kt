package io.qlink.viewer

import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.rounded.SystemUpdate
import androidx.compose.material3.Button
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.Card
import androidx.compose.material3.CardDefaults
import androidx.compose.material3.Icon
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.compose.ui.window.Dialog
import androidx.compose.ui.window.DialogProperties
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.LifecycleEventObserver
import androidx.lifecycle.compose.LocalLifecycleOwner
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Job
import kotlinx.coroutines.launch

private val UpdateBrandBlue = Color(0xFF007AFF)
private val UpdateBrandBlueSoft = Color(0xFFE8F2FF)
private val UpdateCardWhite = Color(0xFFFFFFFF)
private val UpdateTextPrimary = Color(0xFF1D1D1F)
private val UpdateTextSecondary = Color(0xFF6E6E73)
private val UpdateNotesBg = Color(0xFFF5F5F7)
private val UpdateDangerRed = Color(0xFFFF3B30)

@Composable
fun AppUpdateDialog(
    manifest: UpdateManifest,
    currentVersion: String,
    onDismiss: () -> Unit,
    onSkipVersion: (String) -> Unit,
    onToast: (String) -> Unit,
) {
    val context = LocalContext.current
    val lifecycleOwner = LocalLifecycleOwner.current
    val scope = rememberCoroutineScope()

    var downloadState by remember(manifest.version) { mutableStateOf<UpdateDownloadState>(UpdateDownloadState.Idle) }
    var downloadJob by remember { mutableStateOf<Job?>(null) }

    fun triggerInstall(apkFile: java.io.File) {
        when (val res = AppUpdater.launchApkInstaller(context, apkFile)) {
            ApkInstallLaunchResult.Launched -> {
                downloadState = UpdateDownloadState.ReadyToInstall(apkFile)
            }
            ApkInstallLaunchResult.NeedsUnknownSourcesPermission -> {
                downloadState = UpdateDownloadState.NeedsInstallPermission(apkFile)
            }
            is ApkInstallLaunchResult.Failed -> {
                downloadState = UpdateDownloadState.Error(res.message)
            }
        }
    }

    fun startDownloadAndInstall() {
        val asset = manifest.android
        if (asset == null || asset.url.isBlank()) {
            downloadState = UpdateDownloadState.Error("未配置 Android 安装包下载地址")
            return
        }
        downloadJob?.cancel()
        downloadJob = scope.launch {
            try {
                val apkFile = AppUpdater.downloadAndVerifyApk(
                    context = context,
                    asset = asset,
                    version = manifest.version,
                    onState = { st -> downloadState = st },
                )
                triggerInstall(apkFile)
            } catch (_: CancellationException) {
                downloadState = UpdateDownloadState.Idle
            } catch (err: Throwable) {
                downloadState = UpdateDownloadState.Error(err.message ?: "下载更新失败，请检查网络后重试")
            }
        }
    }

    // Automatically resume APK installation when returning from Android "Install unknown apps" settings
    DisposableEffect(lifecycleOwner, downloadState) {
        val observer = LifecycleEventObserver { _, event ->
            if (event == Lifecycle.Event.ON_RESUME) {
                val st = downloadState
                if (st is UpdateDownloadState.NeedsInstallPermission && AppUpdater.canInstallPackages(context)) {
                    triggerInstall(st.apkFile)
                }
            }
        }
        lifecycleOwner.lifecycle.addObserver(observer)
        onDispose { lifecycleOwner.lifecycle.removeObserver(observer) }
    }

    DisposableEffect(Unit) {
        onDispose { downloadJob?.cancel() }
    }

    val isDownloading = downloadState is UpdateDownloadState.Downloading || downloadState is UpdateDownloadState.Verifying

    Dialog(
        onDismissRequest = {
            if (!manifest.mandatory && !isDownloading) {
                onDismiss()
            }
        },
        properties = DialogProperties(
            dismissOnBackPress = !manifest.mandatory && !isDownloading,
            dismissOnClickOutside = !manifest.mandatory && !isDownloading,
        ),
    ) {
        Card(
            shape = RoundedCornerShape(24.dp),
            colors = CardDefaults.cardColors(containerColor = UpdateCardWhite),
            elevation = CardDefaults.cardElevation(defaultElevation = 10.dp),
            modifier = Modifier.fillMaxWidth(),
        ) {
            Column(
                modifier = Modifier.padding(22.dp),
                verticalArrangement = Arrangement.spacedBy(14.dp),
            ) {
                Row(
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(12.dp),
                ) {
                    Box(
                        modifier = Modifier
                            .size(44.dp)
                            .clip(CircleShape)
                            .background(UpdateBrandBlueSoft),
                        contentAlignment = Alignment.Center,
                    ) {
                        Icon(
                            imageVector = Icons.Rounded.SystemUpdate,
                            contentDescription = null,
                            tint = UpdateBrandBlue,
                            modifier = Modifier.size(24.dp),
                        )
                    }
                    Column {
                        Text(
                            text = if (manifest.mandatory) "发现重要安全更新" else "发现 Qlink 新版本",
                            color = UpdateTextPrimary,
                            fontSize = 18.sp,
                            fontWeight = FontWeight.Bold,
                        )
                        Text(
                            text = "v$currentVersion → v${manifest.version}",
                            color = UpdateBrandBlue,
                            fontSize = 13.sp,
                            fontWeight = FontWeight.SemiBold,
                        )
                    }
                }

                Box(
                    modifier = Modifier
                        .fillMaxWidth()
                        .heightIn(min = 56.dp, max = 160.dp)
                        .clip(RoundedCornerShape(14.dp))
                        .background(UpdateNotesBg)
                        .padding(14.dp)
                        .verticalScroll(rememberScrollState()),
                ) {
                    Text(
                        text = manifest.notes.ifBlank { "性能优化与稳定性提升" },
                        color = UpdateTextPrimary,
                        fontSize = 13.sp,
                        lineHeight = 19.sp,
                    )
                }

                when (val st = downloadState) {
                    is UpdateDownloadState.Downloading -> {
                        Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
                            val pct = st.progress
                            if (pct != null) {
                                LinearProgressIndicator(
                                    progress = { pct },
                                    modifier = Modifier
                                        .fillMaxWidth()
                                        .height(6.dp)
                                        .clip(RoundedCornerShape(999.dp)),
                                    color = UpdateBrandBlue,
                                    trackColor = UpdateBrandBlueSoft,
                                )
                                val pctInt = (pct * 100).toInt()
                                Text(
                                    text = "正在下载更新包 $pctInt%（${AppUpdater.formatByteSize(st.downloadedBytes)} / ${AppUpdater.formatByteSize(st.totalBytes)}）",
                                    color = UpdateTextSecondary,
                                    fontSize = 12.sp,
                                )
                            } else {
                                LinearProgressIndicator(
                                    modifier = Modifier
                                        .fillMaxWidth()
                                        .height(6.dp)
                                        .clip(RoundedCornerShape(999.dp)),
                                    color = UpdateBrandBlue,
                                    trackColor = UpdateBrandBlueSoft,
                                )
                                Text(
                                    text = "正在下载更新包（已下载 ${AppUpdater.formatByteSize(st.downloadedBytes)}）",
                                    color = UpdateTextSecondary,
                                    fontSize = 12.sp,
                                )
                            }
                        }
                    }

                    UpdateDownloadState.Verifying -> {
                        Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
                            LinearProgressIndicator(
                                modifier = Modifier
                                    .fillMaxWidth()
                                    .height(6.dp)
                                    .clip(RoundedCornerShape(999.dp)),
                                color = UpdateBrandBlue,
                                trackColor = UpdateBrandBlueSoft,
                            )
                            Text(
                                text = "正在校验安装包完整性...",
                                color = UpdateTextSecondary,
                                fontSize = 12.sp,
                            )
                        }
                    }

                    is UpdateDownloadState.NeedsInstallPermission -> {
                        Text(
                            text = "安装包已下载完成。请先在系统设置中开启“允许安装来自此来源的应用”，返回后将自动继续安装。",
                            color = UpdateBrandBlue,
                            fontSize = 12.5.sp,
                            lineHeight = 18.sp,
                        )
                    }

                    is UpdateDownloadState.ReadyToInstall -> {
                        Text(
                            text = "安装包已准备就绪，请在系统弹窗中点击“安装”完成覆盖升级。",
                            color = UpdateTextSecondary,
                            fontSize = 12.5.sp,
                            lineHeight = 18.sp,
                        )
                    }

                    is UpdateDownloadState.Error -> {
                        Text(
                            text = st.message,
                            color = UpdateDangerRed,
                            fontSize = 12.5.sp,
                            lineHeight = 18.sp,
                        )
                    }

                    UpdateDownloadState.Idle -> {
                        val sizeBytes = manifest.android?.size ?: 0L
                        if (sizeBytes > 0L) {
                            Text(
                                text = "安装包大小：约 ${AppUpdater.formatByteSize(sizeBytes)}",
                                color = UpdateTextSecondary,
                                fontSize = 12.sp,
                            )
                        }
                    }
                }

                Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
                    when (val st = downloadState) {
                        is UpdateDownloadState.Downloading, UpdateDownloadState.Verifying -> {
                            OutlinedButton(
                                onClick = {
                                    downloadJob?.cancel()
                                    downloadState = UpdateDownloadState.Idle
                                },
                                shape = RoundedCornerShape(14.dp),
                                modifier = Modifier
                                    .fillMaxWidth()
                                    .height(44.dp),
                            ) {
                                Text("取消下载", color = UpdateTextPrimary, fontWeight = FontWeight.Medium)
                            }
                        }

                        is UpdateDownloadState.NeedsInstallPermission -> {
                            Button(
                                onClick = {
                                    runCatching {
                                        context.startActivity(AppUpdater.createUnknownSourcesSettingsIntent(context))
                                    }.onFailure {
                                        onToast("无法打开安装权限设置，请手动前往系统设置开启")
                                    }
                                },
                                shape = RoundedCornerShape(14.dp),
                                colors = ButtonDefaults.buttonColors(containerColor = UpdateBrandBlue),
                                modifier = Modifier
                                    .fillMaxWidth()
                                    .height(46.dp),
                            ) {
                                Text("去开启安装权限", color = Color.White, fontWeight = FontWeight.SemiBold)
                            }
                        }

                        is UpdateDownloadState.ReadyToInstall -> {
                            Button(
                                onClick = { triggerInstall(st.apkFile) },
                                shape = RoundedCornerShape(14.dp),
                                colors = ButtonDefaults.buttonColors(containerColor = UpdateBrandBlue),
                                modifier = Modifier
                                    .fillMaxWidth()
                                    .height(46.dp),
                            ) {
                                Text("立即安装 v${manifest.version}", color = Color.White, fontWeight = FontWeight.SemiBold)
                            }
                        }

                        else -> {
                            Button(
                                onClick = { startDownloadAndInstall() },
                                shape = RoundedCornerShape(14.dp),
                                colors = ButtonDefaults.buttonColors(containerColor = UpdateBrandBlue),
                                modifier = Modifier
                                    .fillMaxWidth()
                                    .height(46.dp),
                            ) {
                                Text(
                                    text = if (downloadState is UpdateDownloadState.Error) "重新下载更新" else "立即下载并升级",
                                    color = Color.White,
                                    fontWeight = FontWeight.SemiBold,
                                )
                            }
                        }
                    }

                    if (!manifest.mandatory && !isDownloading) {
                        Row(
                            modifier = Modifier.fillMaxWidth(),
                            horizontalArrangement = Arrangement.SpaceBetween,
                            verticalAlignment = Alignment.CenterVertically,
                        ) {
                            TextButton(onClick = { onSkipVersion(manifest.version) }) {
                                Text("忽略此版本", color = UpdateTextSecondary, fontSize = 13.sp)
                            }
                            Spacer(Modifier.height(1.dp))
                            TextButton(onClick = onDismiss) {
                                Text("稍后再说", color = UpdateTextSecondary, fontSize = 13.sp)
                            }
                        }
                    }
                }
            }
        }
    }
}
