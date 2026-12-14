package io.qlink.viewer

import android.app.DownloadManager
import android.content.ContentUris
import android.content.ContentValues
import android.content.Context
import android.content.Intent
import android.net.Uri
import android.os.Build
import android.os.Environment
import android.provider.MediaStore
import android.provider.OpenableColumns
import android.webkit.MimeTypeMap
import io.qlink.viewer.remote.FileTransferProgress
import io.qlink.viewer.remote.RemoteSessionController
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.BasicTextField
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.rounded.ArrowBack
import androidx.compose.material.icons.automirrored.rounded.KeyboardArrowRight
import androidx.compose.material.icons.rounded.*
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalFocusManager
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import org.json.JSONObject
import java.io.File

private data class RemoteFileEntry(
    val name: String,
    val isDir: Boolean,
    val size: Long,
    val modifiedUnixS: Long,
)

private data class DownloadedLocalFile(
    val key: String,
    val name: String,
    val size: Long,
    val modifiedMs: Long,
    val mediaUri: Uri? = null,
    val file: File? = null,
    val locationLabel: String = "Download/Qlink",
)

private data class PausedAndroidTransfer(
    val direction: String, // "download" | "upload"
    val targetId: String,
    val name: String,
    val remotePath: String,
    val localPath: String,
    val doneBytes: Long,
    val totalBytes: Long,
)

private val FtBgCanvas = Color(0xFFF5F5F7)
private val FtBrandBlue = Color(0xFF007AFF)
private val FtTextPrimary = Color(0xFF1D1D1F)
private val FtTextSecondary = Color(0xFF6E6E73)

/**
 * Apple-minimalist Android File Transfer view (matches iOS IOSFileTransferView 1:1).
 * Works both as Dock Tab 2 ("文件") and as an in-session modal overlay.
 */
@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun AndroidFileTransferScreen(
    nativeClient: QlinkNative,
    hubHttp: String,
    devices: List<AccountDevice>,
    localDeviceId: String,
    lockedTargetId: String? = null,
    lockedTargetName: String? = null,
    activeTransfer: FileTransferProgress? = null,
    onClearActiveTransfer: () -> Unit = {},
    onClose: (() -> Unit)? = null,
    onToast: (String) -> Unit,
) {
    val ctx = LocalContext.current
    val focusManager = LocalFocusManager.current
    val scope = rememberCoroutineScope()

    val onlineComputers = remember(devices, localDeviceId) {
        devices.filter { it.deviceId != localDeviceId && it.online }
    }

    var selectedTargetId by remember { mutableStateOf(lockedTargetId ?: "") }
    val activeDeviceId = remember(lockedTargetId, selectedTargetId, onlineComputers) {
        when {
            !lockedTargetId.isNullOrBlank() -> lockedTargetId
            selectedTargetId.isNotBlank() && onlineComputers.any { it.deviceId == selectedTargetId } -> selectedTargetId
            else -> ""
        }
    }
    val activeDeviceName = remember(lockedTargetName, activeDeviceId, devices) {
        lockedTargetName?.takeIf { it.isNotBlank() }
            ?: devices.firstOrNull { it.deviceId == activeDeviceId }?.label
            ?: activeDeviceId
    }

    var subTab by remember { mutableIntStateOf(0) } // 0=远程电脑 1=本地已下载
    var currentPath by remember { mutableStateOf("DESKTOP") }
    var resolvedPath by remember { mutableStateOf("") }
    var searchQuery by remember { mutableStateOf("") }
    var entries by remember { mutableStateOf<List<RemoteFileEntry>>(emptyList()) }
    var loading by remember { mutableStateOf(false) }
    var loadSeq by remember { mutableIntStateOf(0) }
    var busyText by remember { mutableStateOf<String?>(null) }
    var pausedTransfer by remember { mutableStateOf<PausedAndroidTransfer?>(null) }
    var lastCompletedDownload by remember { mutableStateOf<Pair<String, Uri?>?>(null) }
    var errorMsg by remember { mutableStateOf<String?>(null) }
    var localFiles by remember { mutableStateOf<List<DownloadedLocalFile>>(emptyList()) }

    val legacyDownloadsDir = remember(ctx) {
        File(ctx.getExternalFilesDir(null) ?: ctx.filesDir, "QlinkDownloads").apply { mkdirs() }
    }
    val partialsDir = remember(ctx) {
        File(ctx.cacheDir, "qlink_partials").apply { mkdirs() }
    }

    fun refreshLocalFiles() {
        localFiles = queryDownloadedFiles(ctx, legacyDownloadsDir)
    }

    fun joinWinPath(base: String, name: String): String {
        if (base == "DRIVES" || base.isBlank()) return name
        return if (base.endsWith("\\") || base.endsWith("/")) base + name else "$base\\$name"
    }

    fun loadDir(path: String, clearExisting: Boolean = false, overrideTargetId: String? = null) {
        val targetId = overrideTargetId ?: activeDeviceId
        if (targetId.isBlank()) return
        val reqSeq = ++loadSeq
        if (clearExisting) {
            entries = emptyList()
            resolvedPath = ""
        }
        scope.launch {
            loading = true
            errorMsg = null
            val wsUrl = HubAccountClient.httpToWs(hubHttp)
            val raw = withContext(Dispatchers.IO) {
                nativeClient.fileList(wsUrl, targetId, path, false)
            }
            if (loadSeq != reqSeq || activeDeviceId != targetId) {
                return@launch
            }
            runCatching {
                val obj = JSONObject(raw)
                if (obj.has("error")) {
                    errorMsg = obj.optString("error", "读取目录失败")
                } else {
                    resolvedPath = obj.optString("path", path)
                    val arr = obj.optJSONArray("entries")
                    val list = mutableListOf<RemoteFileEntry>()
                    if (arr != null) {
                        for (i in 0 until arr.length()) {
                            val it = arr.getJSONObject(i)
                            list.add(
                                RemoteFileEntry(
                                    name = it.optString("name"),
                                    isDir = it.optBoolean("is_dir"),
                                    size = it.optLong("size"),
                                    modifiedUnixS = it.optLong("modified_unix_s"),
                                )
                            )
                        }
                    }
                    entries = list
                }
            }.onFailure {
                errorMsg = it.message ?: "解析目录失败"
            }
            loading = false
        }
    }

    fun resolveSearchPath(raw: String): String? {
        val q = raw.trim().replace('/', '\\')
        if (q.isEmpty()) return null
        return when (q.uppercase()) {
            "DESKTOP", "桌面" -> "DESKTOP"
            "DOWNLOADS", "下载" -> "DOWNLOADS"
            "DOCUMENTS", "文档" -> "DOCUMENTS"
            "DRIVES", "磁盘", "此电脑" -> "DRIVES"
            else -> when {
                q.length == 2 && q[0].isLetter() && q[1] == ':' -> "${q.uppercase()}\\"
                q.length >= 3 && q[0].isLetter() && q[1] == ':' && q[2] == '\\' -> q
                q.contains('\\') -> joinWinPath(resolvedPath, q.trimStart('\\'))
                else -> null
            }
        }
    }

    fun submitPathSearch() {
        val q = searchQuery.trim()
        if (q.isEmpty() || activeDeviceId.isBlank()) {
            focusManager.clearFocus()
            return
        }
        val directPath = resolveSearchPath(q)
        if (directPath != null) {
            focusManager.clearFocus()
            currentPath = directPath
            searchQuery = ""
            loadDir(directPath, clearExisting = true)
            return
        }
        val exactDir = entries.firstOrNull { it.isDir && it.name.equals(q, ignoreCase = true) }
        if (exactDir != null) {
            focusManager.clearFocus()
            val next = joinWinPath(resolvedPath, exactDir.name)
            currentPath = next
            searchQuery = ""
            loadDir(next, clearExisting = true)
            return
        }
        focusManager.clearFocus()
    }

    val filteredEntries = remember(entries, searchQuery, resolvedPath) {
        val q = searchQuery.trim()
        if (q.isEmpty()) {
            entries
        } else {
            val normQ = q.replace('/', '\\')
            entries.filter { e ->
                e.name.contains(q, ignoreCase = true) ||
                    joinWinPath(resolvedPath, e.name).contains(normQ, ignoreCase = true)
            }
        }
    }

    fun navigateUp() {
        val p = resolvedPath.trimEnd('\\', '/')
        if (p.length <= 2 && p.endsWith(":")) {
            currentPath = "DRIVES"
            loadDir("DRIVES")
            return
        }
        val idx = p.lastIndexOf('\\')
        val next = if (idx > 0) {
            val parent = p.substring(0, idx)
            if (parent.endsWith(":")) "$parent\\" else parent
        } else {
            "DRIVES"
        }
        currentPath = next
        loadDir(next)
    }

    fun runDownload(
        targetId: String,
        name: String,
        remote: String,
        partFile: File,
        expectedSize: Long,
    ) {
        if (targetId.isBlank()) return
        scope.launch {
            pausedTransfer = null
            lastCompletedDownload = null
            busyText = "正在下载 $name..."
            val wsUrl = HubAccountClient.httpToWs(hubHttp)
            val res = withContext(Dispatchers.IO) {
                nativeClient.fileDownload(wsUrl, targetId, remote, partFile.absolutePath, false)
            }
            res.onSuccess { bytes ->
                if (bytes == -2L) {
                    val doneNow = activeTransfer?.doneBytes?.takeIf { it > 0L } ?: partFile.length()
                    val totalNow = maxOf(expectedSize, activeTransfer?.totalBytes ?: 0L)
                    pausedTransfer = PausedAndroidTransfer(
                        direction = "download",
                        targetId = targetId,
                        name = name,
                        remotePath = remote,
                        localPath = partFile.absolutePath,
                        doneBytes = doneNow,
                        totalBytes = totalNow,
                    )
                    onToast("已暂停下载，已保留进度（可随时继续）")
                } else {
                    val publishedUri = withContext(Dispatchers.IO) {
                        publishFileToPublicDownloads(ctx, partFile, name, legacyDownloadsDir)
                    }
                    onClearActiveTransfer()
                    refreshLocalFiles()
                    lastCompletedDownload = name to publishedUri
                    onToast("已保存到 Download/Qlink/$name")
                }
            }.onFailure { err ->
                val doneNow = partFile.length()
                if (doneNow > 0L) {
                    pausedTransfer = PausedAndroidTransfer(
                        direction = "download",
                        targetId = targetId,
                        name = name,
                        remotePath = remote,
                        localPath = partFile.absolutePath,
                        doneBytes = doneNow,
                        totalBytes = maxOf(expectedSize, activeTransfer?.totalBytes ?: 0L),
                    )
                }
                onToast("下载中断（已保留断点）: ${err.message ?: "未知错误"}")
            }
            busyText = null
        }
    }

    fun downloadEntry(entry: RemoteFileEntry) {
        if (activeDeviceId.isBlank()) return
        val remote = joinWinPath(resolvedPath, entry.name)
        val safeName = entry.name.substringAfterLast('/').substringAfterLast('\\').ifBlank { "download.bin" }
        val partFile = File(partialsDir, "$safeName.qlinkpart")
        runDownload(activeDeviceId, safeName, remote, partFile, entry.size)
    }

    fun runUpload(
        targetId: String,
        name: String,
        localFile: File,
        remoteTarget: String,
        expectedSize: Long,
    ) {
        if (targetId.isBlank()) return
        scope.launch {
            pausedTransfer = null
            busyText = "正在上传 $name..."
            val wsUrl = HubAccountClient.httpToWs(hubHttp)
            val res = withContext(Dispatchers.IO) {
                nativeClient.fileUpload(wsUrl, targetId, localFile.absolutePath, remoteTarget, false)
            }
            res.onSuccess { bytes ->
                if (bytes == -2L) {
                    pausedTransfer = PausedAndroidTransfer(
                        direction = "upload",
                        targetId = targetId,
                        name = name,
                        remotePath = remoteTarget,
                        localPath = localFile.absolutePath,
                        doneBytes = activeTransfer?.doneBytes ?: 0L,
                        totalBytes = maxOf(expectedSize, activeTransfer?.totalBytes ?: 0L),
                    )
                    onToast("已暂停上传，点击继续可断点续传")
                } else {
                    withContext(Dispatchers.IO) { runCatching { localFile.delete() } }
                    onClearActiveTransfer()
                    onToast("已上传 $name")
                    loadDir(currentPath)
                }
            }.onFailure { err ->
                pausedTransfer = PausedAndroidTransfer(
                    direction = "upload",
                    targetId = targetId,
                    name = name,
                    remotePath = remoteTarget,
                    localPath = localFile.absolutePath,
                    doneBytes = activeTransfer?.doneBytes ?: 0L,
                    totalBytes = maxOf(expectedSize, activeTransfer?.totalBytes ?: 0L),
                )
                onToast("上传中断（可继续续传）: ${err.message ?: "未知错误"}")
            }
            busyText = null
        }
    }

    val uploadLauncher = rememberLauncherForActivityResult(ActivityResultContracts.OpenDocument()) { uri: Uri? ->
        if (uri == null || activeDeviceId.isBlank()) return@rememberLauncherForActivityResult
        scope.launch {
            val name = queryDisplayName(ctx, uri) ?: "upload_${System.currentTimeMillis()}"
            busyText = "正在读取 $name..."
            val tmpFile = File(partialsDir, "up_${name.replace(Regex("[^A-Za-z0-9._-]"), "_")}")
            val copyOk = withContext(Dispatchers.IO) {
                runCatching {
                    ctx.contentResolver.openInputStream(uri)?.use { input ->
                        tmpFile.outputStream().use { output -> input.copyTo(output) }
                    }
                }.isSuccess
            }
            if (!copyOk) {
                busyText = null
                onToast("读取本地文件失败")
                return@launch
            }
            val targetDir = if (resolvedPath.isBlank() || resolvedPath == "DRIVES") "DESKTOP" else resolvedPath
            val remoteTarget = joinWinPath(targetDir, name)
            runUpload(activeDeviceId, name, tmpFile, remoteTarget, tmpFile.length())
        }
    }

    LaunchedEffect(activeDeviceId) {
        refreshLocalFiles()
        if (activeDeviceId.isNotBlank()) {
            loadDir(currentPath, clearExisting = true, overrideTargetId = activeDeviceId)
        } else {
            loadSeq += 1
            entries = emptyList()
            resolvedPath = ""
            errorMsg = null
            searchQuery = ""
            loading = false
        }
    }

    Column(
        modifier = Modifier
            .fillMaxSize()
            .background(FtBgCanvas)
            .let { if (onClose != null) it.statusBarsPadding().navigationBarsPadding() else it }
            .padding(horizontal = 16.dp)
    ) {
        // Header
        Row(
            modifier = Modifier.fillMaxWidth().padding(top = 12.dp, bottom = 10.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.SpaceBetween
        ) {
            Text(
                "文件传输",
                fontSize = if (onClose == null) 26.sp else 20.sp,
                fontWeight = FontWeight.Bold,
                color = FtTextPrimary
            )
            Row(horizontalArrangement = Arrangement.spacedBy(8.dp), verticalAlignment = Alignment.CenterVertically) {
                if (subTab == 0 && activeDeviceId.isNotBlank()) {
                    Surface(
                        onClick = { if (busyText == null) uploadLauncher.launch(arrayOf("*/*")) },
                        shape = CircleShape,
                        color = if (busyText == null) FtBrandBlue else FtBrandBlue.copy(alpha = 0.45f),
                        modifier = Modifier.height(36.dp),
                    ) {
                        Row(
                            modifier = Modifier.padding(horizontal = 14.dp),
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.spacedBy(4.dp),
                        ) {
                            Icon(Icons.Rounded.UploadFile, contentDescription = null, tint = Color.White, modifier = Modifier.size(15.dp))
                            Text("上传", color = Color.White, fontSize = 12.5.sp, fontWeight = FontWeight.SemiBold, maxLines = 1, softWrap = false)
                        }
                    }
                }
                if (onClose != null) {
                    Surface(
                        onClick = onClose,
                        shape = CircleShape,
                        color = Color.White,
                        shadowElevation = 1.dp,
                        modifier = Modifier.size(36.dp),
                    ) {
                        Box(contentAlignment = Alignment.Center) {
                            Icon(Icons.Rounded.Close, contentDescription = "关闭", tint = FtTextPrimary, modifier = Modifier.size(18.dp))
                        }
                    }
                } else {
                    Surface(
                        onClick = { if (subTab == 0) loadDir(currentPath) else refreshLocalFiles() },
                        shape = CircleShape,
                        color = Color.White,
                        shadowElevation = 1.dp,
                        modifier = Modifier.size(36.dp),
                    ) {
                        Box(contentAlignment = Alignment.Center) {
                            Icon(Icons.Rounded.Refresh, contentDescription = "刷新", tint = FtTextPrimary, modifier = Modifier.size(18.dp))
                        }
                    }
                }
            }
        }

        // Sub-Tab Switch: 远程电脑 | 本地文件
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .clip(RoundedCornerShape(12.dp))
                .background(Color(0x14000000))
                .padding(3.dp)
        ) {
            listOf(0 to "远程电脑", 1 to "本地文件 (${localFiles.size})").forEach { (idx, label) ->
                val sel = subTab == idx
                Box(
                    modifier = Modifier
                        .weight(1f)
                        .clip(RoundedCornerShape(9.dp))
                        .background(if (sel) Color.White else Color.Transparent)
                        .clickable {
                            subTab = idx
                            if (idx == 1) refreshLocalFiles()
                        }
                        .padding(vertical = 7.dp),
                    contentAlignment = Alignment.Center
                ) {
                    Text(
                        label,
                        fontSize = 13.sp,
                        fontWeight = if (sel) FontWeight.SemiBold else FontWeight.Medium,
                        color = if (sel) FtTextPrimary else FtTextSecondary
                    )
                }
            }
        }

        Spacer(Modifier.height(10.dp))

        val liveProg = activeTransfer?.takeIf { it.state == "running" || busyText != null }
        if (liveProg != null) {
            Surface(
                shape = RoundedCornerShape(14.dp),
                color = Color.White,
                shadowElevation = 2.dp,
                modifier = Modifier.fillMaxWidth(),
            ) {
                Column(
                    modifier = Modifier.padding(horizontal = 14.dp, vertical = 10.dp),
                    verticalArrangement = Arrangement.spacedBy(6.dp),
                ) {
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(8.dp),
                    ) {
                        CircularProgressIndicator(modifier = Modifier.size(15.dp), strokeWidth = 2.dp, color = FtBrandBlue)
                        Text(
                            text = "${if (liveProg.direction == "upload") "上传中" else "下载中"} · ${liveProg.name.ifBlank { busyText.orEmpty() }}",
                            color = FtTextPrimary,
                            fontSize = 13.sp,
                            fontWeight = FontWeight.SemiBold,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                            modifier = Modifier.weight(1f),
                        )
                        Surface(
                            onClick = { nativeClient.pauseFileTransfer() },
                            shape = CircleShape,
                            color = Color(0xFFFF9500),
                        ) {
                            Row(
                                modifier = Modifier.padding(horizontal = 10.dp, vertical = 4.dp),
                                verticalAlignment = Alignment.CenterVertically,
                                horizontalArrangement = Arrangement.spacedBy(3.dp),
                            ) {
                                Icon(Icons.Rounded.Pause, contentDescription = "暂停", tint = Color.White, modifier = Modifier.size(13.dp))
                                Text("暂停", color = Color.White, fontSize = 11.5.sp, fontWeight = FontWeight.SemiBold, maxLines = 1, softWrap = false)
                            }
                        }
                    }
                    LinearProgressIndicator(
                        progress = { liveProg.fraction },
                        modifier = Modifier.fillMaxWidth().height(5.dp).clip(CircleShape),
                        color = FtBrandBlue,
                        trackColor = Color(0x18007AFF),
                    )
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.SpaceBetween,
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        val pct = (liveProg.fraction * 100f).toInt().coerceIn(0, 100)
                        val totalText = if (liveProg.totalBytes > 0L) formatFileSize(liveProg.totalBytes) else "..."
                        Text(
                            text = "$pct% · ${formatFileSize(liveProg.doneBytes)} / $totalText",
                            color = FtTextSecondary,
                            fontSize = 11.5.sp,
                        )
                        if (liveProg.speedBps > 0L) {
                            Text(
                                text = "${formatFileSize(liveProg.speedBps)}/s",
                                color = FtBrandBlue,
                                fontSize = 11.5.sp,
                                fontWeight = FontWeight.SemiBold,
                            )
                        }
                    }
                }
            }
            Spacer(Modifier.height(8.dp))
        } else if (pausedTransfer != null) {
            val paused = pausedTransfer!!
            val frac = if (paused.totalBytes > 0L) (paused.doneBytes.toFloat() / paused.totalBytes.toFloat()).coerceIn(0f, 1f) else 0f
            Surface(
                shape = RoundedCornerShape(14.dp),
                color = Color.White,
                shadowElevation = 2.dp,
                modifier = Modifier.fillMaxWidth(),
            ) {
                Column(
                    modifier = Modifier.padding(horizontal = 14.dp, vertical = 10.dp),
                    verticalArrangement = Arrangement.spacedBy(6.dp),
                ) {
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(8.dp),
                    ) {
                        Icon(Icons.Rounded.PauseCircle, contentDescription = null, tint = Color(0xFFFF9500), modifier = Modifier.size(18.dp))
                        Text(
                            text = "已暂停 · ${paused.name}",
                            color = FtTextPrimary,
                            fontSize = 13.sp,
                            fontWeight = FontWeight.SemiBold,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                            modifier = Modifier.weight(1f),
                        )
                        Surface(
                            onClick = {
                                if (paused.direction == "download") {
                                    runDownload(paused.targetId, paused.name, paused.remotePath, File(paused.localPath), paused.totalBytes)
                                } else {
                                    runUpload(paused.targetId, paused.name, File(paused.localPath), paused.remotePath, paused.totalBytes)
                                }
                            },
                            shape = CircleShape,
                            color = FtBrandBlue,
                        ) {
                            Row(
                                modifier = Modifier.padding(horizontal = 10.dp, vertical = 4.dp),
                                verticalAlignment = Alignment.CenterVertically,
                                horizontalArrangement = Arrangement.spacedBy(3.dp),
                            ) {
                                Icon(Icons.Rounded.PlayArrow, contentDescription = "继续", tint = Color.White, modifier = Modifier.size(13.dp))
                                Text("继续", color = Color.White, fontSize = 11.5.sp, fontWeight = FontWeight.SemiBold, maxLines = 1, softWrap = false)
                            }
                        }
                        IconButton(
                            onClick = {
                                runCatching { File(paused.localPath).delete() }
                                pausedTransfer = null
                                onClearActiveTransfer()
                            },
                            modifier = Modifier.size(26.dp),
                        ) {
                            Icon(Icons.Rounded.Close, contentDescription = "取消", tint = FtTextSecondary, modifier = Modifier.size(16.dp))
                        }
                    }
                    LinearProgressIndicator(
                        progress = { frac },
                        modifier = Modifier.fillMaxWidth().height(5.dp).clip(CircleShape),
                        color = Color(0xFFFF9500),
                        trackColor = Color(0x1FFF9500),
                    )
                    Text(
                        text = "已保留进度 ${(frac * 100f).toInt()}%（${formatFileSize(paused.doneBytes)} / ${if (paused.totalBytes > 0L) formatFileSize(paused.totalBytes) else "..."}），点击继续断点续传",
                        color = FtTextSecondary,
                        fontSize = 11.5.sp,
                    )
                }
            }
            Spacer(Modifier.height(8.dp))
        } else if (busyText != null) {
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .clip(RoundedCornerShape(12.dp))
                    .background(Color(0x1A007AFF))
                    .padding(horizontal = 12.dp, vertical = 9.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(8.dp)
            ) {
                CircularProgressIndicator(modifier = Modifier.size(16.dp), strokeWidth = 2.dp, color = FtBrandBlue)
                Text(busyText ?: "", color = FtBrandBlue, fontSize = 12.5.sp, fontWeight = FontWeight.Medium)
            }
            Spacer(Modifier.height(8.dp))
        }

        lastCompletedDownload?.let { (doneName, doneUri) ->
            Surface(
                shape = RoundedCornerShape(12.dp),
                color = Color(0x1434C759),
                modifier = Modifier.fillMaxWidth(),
            ) {
                Row(
                    modifier = Modifier.padding(horizontal = 12.dp, vertical = 8.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    Icon(Icons.Rounded.CheckCircle, contentDescription = null, tint = Color(0xFF34C759), modifier = Modifier.size(17.dp))
                    Text(
                        text = "已下载 $doneName",
                        color = FtTextPrimary,
                        fontSize = 12.5.sp,
                        fontWeight = FontWeight.Medium,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                        modifier = Modifier.weight(1f),
                    )
                    Surface(
                        onClick = { openSystemFileManagerForDownloads(ctx, doneUri, onToast) },
                        shape = CircleShape,
                        color = FtBrandBlue,
                    ) {
                        Text(
                            "在文件管理器中查看",
                            color = Color.White,
                            fontSize = 11.sp,
                            fontWeight = FontWeight.SemiBold,
                            maxLines = 1,
                            softWrap = false,
                            modifier = Modifier.padding(horizontal = 10.dp, vertical = 5.dp),
                        )
                    }
                }
            }
            Spacer(Modifier.height(8.dp))
        }

        if (subTab == 1) {
            Row(
                modifier = Modifier.fillMaxWidth().padding(bottom = 8.dp),
                horizontalArrangement = Arrangement.SpaceBetween,
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Text("保存目录：Download/Qlink", color = FtTextSecondary, fontSize = 12.sp)
                Surface(
                    onClick = { openSystemFileManagerForDownloads(ctx, null, onToast) },
                    shape = CircleShape,
                    color = Color.White,
                    border = BorderStroke(0.5.dp, Color(0x1A007AFF)),
                ) {
                    Row(
                        modifier = Modifier.padding(horizontal = 11.dp, vertical = 5.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(4.dp),
                    ) {
                        Icon(Icons.Rounded.FolderOpen, contentDescription = null, tint = FtBrandBlue, modifier = Modifier.size(14.dp))
                        Text("打开文件管理器", color = FtBrandBlue, fontSize = 11.5.sp, fontWeight = FontWeight.SemiBold, maxLines = 1, softWrap = false)
                    }
                }
            }
            if (localFiles.isEmpty()) {
                Surface(
                    shape = RoundedCornerShape(18.dp),
                    color = Color.White,
                    modifier = Modifier.fillMaxWidth()
                ) {
                    Column(
                        modifier = Modifier.padding(32.dp),
                        horizontalAlignment = Alignment.CenterHorizontally,
                        verticalArrangement = Arrangement.spacedBy(8.dp)
                    ) {
                        Icon(Icons.Rounded.Inbox, contentDescription = null, tint = FtTextSecondary, modifier = Modifier.size(34.dp))
                        Text("暂无已下载文件", color = FtTextSecondary, fontSize = 13.5.sp)
                    }
                }
            } else {
                Surface(shape = RoundedCornerShape(18.dp), color = Color.White, modifier = Modifier.fillMaxWidth()) {
                    LazyColumn(modifier = Modifier.fillMaxWidth()) {
                        items(localFiles, key = { it.key }) { item ->
                            val dismissState = rememberSwipeToDismissBoxState(
                                confirmValueChange = { value ->
                                    if (value == SwipeToDismissBoxValue.EndToStart) {
                                        val ok = deleteDownloadedFile(ctx, item)
                                        if (ok) {
                                            localFiles = localFiles.filterNot { it.key == item.key }
                                            onToast("已删除 ${item.name}")
                                            true
                                        } else {
                                            onToast("删除失败")
                                            false
                                        }
                                    } else {
                                        false
                                    }
                                }
                            )
                            SwipeToDismissBox(
                                state = dismissState,
                                enableDismissFromStartToEnd = false,
                                backgroundContent = {
                                    Box(
                                        modifier = Modifier
                                            .fillMaxSize()
                                            .background(Color(0xFFFF3B30))
                                            .padding(horizontal = 20.dp),
                                        contentAlignment = Alignment.CenterEnd,
                                    ) {
                                        Row(
                                            verticalAlignment = Alignment.CenterVertically,
                                            horizontalArrangement = Arrangement.spacedBy(6.dp),
                                        ) {
                                            Icon(Icons.Rounded.Delete, contentDescription = "删除", tint = Color.White, modifier = Modifier.size(18.dp))
                                            Text("删除", color = Color.White, fontSize = 13.sp, fontWeight = FontWeight.SemiBold)
                                        }
                                    }
                                },
                                content = {
                                    Row(
                                        modifier = Modifier
                                            .fillMaxWidth()
                                            .background(Color.White)
                                            .clickable { openSystemFileManagerForDownloads(ctx, item.mediaUri, onToast) }
                                            .padding(horizontal = 14.dp, vertical = 12.dp),
                                        verticalAlignment = Alignment.CenterVertically,
                                        horizontalArrangement = Arrangement.spacedBy(12.dp)
                                    ) {
                                        Icon(Icons.Rounded.InsertDriveFile, contentDescription = null, tint = FtBrandBlue, modifier = Modifier.size(22.dp))
                                        Column(modifier = Modifier.weight(1f)) {
                                            Text(item.name, color = FtTextPrimary, fontSize = 14.sp, fontWeight = FontWeight.Medium, maxLines = 1, overflow = TextOverflow.Ellipsis)
                                            Text("${formatFileSize(item.size)} · ${item.locationLabel}", color = FtTextSecondary, fontSize = 11.5.sp)
                                        }
                                        Surface(
                                            onClick = { openSystemFileManagerForDownloads(ctx, item.mediaUri, onToast) },
                                            shape = CircleShape,
                                            color = Color(0x14007AFF),
                                        ) {
                                            Text(
                                                "查看",
                                                color = FtBrandBlue,
                                                fontSize = 11.5.sp,
                                                fontWeight = FontWeight.SemiBold,
                                                modifier = Modifier.padding(horizontal = 10.dp, vertical = 5.dp),
                                            )
                                        }
                                    }
                                }
                            )
                            HorizontalDivider(color = Color(0x12000000), modifier = Modifier.padding(start = 48.dp))
                        }
                    }
                }
            }
        } else if (lockedTargetId == null && onlineComputers.isEmpty()) {
            Surface(shape = RoundedCornerShape(20.dp), color = Color.White, modifier = Modifier.fillMaxWidth()) {
                Column(
                    modifier = Modifier.padding(28.dp),
                    horizontalAlignment = Alignment.CenterHorizontally,
                    verticalArrangement = Arrangement.spacedBy(10.dp)
                ) {
                    Icon(Icons.Rounded.FolderOff, contentDescription = null, tint = FtBrandBlue, modifier = Modifier.size(38.dp))
                    Text("暂无在线电脑", color = FtTextPrimary, fontSize = 16.sp, fontWeight = FontWeight.SemiBold)
                    Text("请先在电脑端登录 Qlink，即可在手机与电脑间高速互传文件", color = FtTextSecondary, fontSize = 12.5.sp)
                }
            }
        } else {
            // Device Selector Chips: click computer name to select & browse, click again to deselect
            if (lockedTargetId == null && onlineComputers.isNotEmpty()) {
                Row(
                    modifier = Modifier.fillMaxWidth().horizontalScroll(rememberScrollState()),
                    horizontalArrangement = Arrangement.spacedBy(8.dp)
                ) {
                    onlineComputers.forEach { dev ->
                        val sel = dev.deviceId == activeDeviceId
                        Surface(
                            onClick = {
                                focusManager.clearFocus()
                                if (sel) {
                                    loadSeq += 1
                                    selectedTargetId = ""
                                    searchQuery = ""
                                    entries = emptyList()
                                    resolvedPath = ""
                                    errorMsg = null
                                    loading = false
                                } else {
                                    currentPath = "DESKTOP"
                                    searchQuery = ""
                                    entries = emptyList()
                                    resolvedPath = ""
                                    errorMsg = null
                                    selectedTargetId = dev.deviceId
                                }
                            },
                            shape = RoundedCornerShape(999.dp),
                            color = if (sel) FtBrandBlue else Color.White,
                            border = if (sel) null else BorderStroke(0.5.dp, Color(0x16000000)),
                        ) {
                            Row(
                                modifier = Modifier.padding(horizontal = 12.dp, vertical = 6.dp),
                                verticalAlignment = Alignment.CenterVertically,
                                horizontalArrangement = Arrangement.spacedBy(6.dp),
                            ) {
                                Box(
                                    modifier = Modifier
                                        .size(6.dp)
                                        .clip(CircleShape)
                                        .background(if (sel) Color(0xFF86EFAC) else Color(0xFF34C759))
                                )
                                Text(
                                    dev.label,
                                    color = if (sel) Color.White else FtTextPrimary,
                                    fontSize = 12.sp,
                                    fontWeight = FontWeight.SemiBold,
                                )
                            }
                        }
                    }
                }
                Spacer(Modifier.height(8.dp))
            }

            if (activeDeviceId.isBlank()) {
                Surface(shape = RoundedCornerShape(20.dp), color = Color.White, modifier = Modifier.fillMaxWidth()) {
                    Column(
                        modifier = Modifier.padding(28.dp),
                        horizontalAlignment = Alignment.CenterHorizontally,
                        verticalArrangement = Arrangement.spacedBy(8.dp)
                    ) {
                        Icon(Icons.Rounded.Computer, contentDescription = null, tint = FtBrandBlue, modifier = Modifier.size(34.dp))
                        Text("请选择一台在线电脑", color = FtTextPrimary, fontSize = 15.5.sp, fontWeight = FontWeight.SemiBold)
                        Text("点击上方电脑名称选中查看文件，再次点击可取消选择", color = FtTextSecondary, fontSize = 12.5.sp)
                    }
                }
            } else {
                // Compact Capsule Search Bar (filter files or jump directly to remote PC path)
                val looksLikePath = remember(searchQuery) { resolveSearchPath(searchQuery) != null }
                Surface(
                    shape = CircleShape,
                    color = Color.White,
                    border = BorderStroke(0.5.dp, Color(0x18000000)),
                    modifier = Modifier.fillMaxWidth().height(36.dp),
                ) {
                    Row(
                        modifier = Modifier.fillMaxSize().padding(start = 12.dp, end = 6.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(6.dp),
                    ) {
                        Icon(
                            Icons.Rounded.Search,
                            contentDescription = null,
                            tint = FtTextSecondary,
                            modifier = Modifier.size(16.dp),
                        )
                        Box(
                            modifier = Modifier.weight(1f),
                            contentAlignment = Alignment.CenterStart,
                        ) {
                            if (searchQuery.isEmpty()) {
                                Text(
                                    "搜索文件或输入路径 (如 D:\\Work)",
                                    color = Color(0x996E6E73),
                                    fontSize = 12.5.sp,
                                    maxLines = 1,
                                    overflow = TextOverflow.Ellipsis,
                                )
                            }
                            BasicTextField(
                                value = searchQuery,
                                onValueChange = { searchQuery = it },
                                singleLine = true,
                                textStyle = TextStyle(
                                    color = FtTextPrimary,
                                    fontSize = 12.5.sp,
                                ),
                                cursorBrush = SolidColor(FtBrandBlue),
                                keyboardOptions = KeyboardOptions(imeAction = ImeAction.Search),
                                keyboardActions = KeyboardActions(onSearch = { submitPathSearch() }),
                                modifier = Modifier.fillMaxWidth(),
                            )
                        }
                        if (looksLikePath) {
                            Surface(
                                onClick = { submitPathSearch() },
                                shape = CircleShape,
                                color = FtBrandBlue,
                            ) {
                                Text(
                                    "前往",
                                    color = Color.White,
                                    fontSize = 11.sp,
                                    fontWeight = FontWeight.SemiBold,
                                    modifier = Modifier.padding(horizontal = 9.dp, vertical = 3.dp),
                                )
                            }
                        }
                        if (searchQuery.isNotEmpty()) {
                            IconButton(
                                onClick = { searchQuery = "" },
                                modifier = Modifier.size(24.dp),
                            ) {
                                Icon(
                                    Icons.Rounded.Cancel,
                                    contentDescription = "清除",
                                    tint = Color(0x886E6E73),
                                    modifier = Modifier.size(16.dp),
                                )
                            }
                        }
                    }
                }

                Spacer(Modifier.height(8.dp))

                // Quick Locations
                Row(
                    modifier = Modifier.fillMaxWidth().horizontalScroll(rememberScrollState()),
                    horizontalArrangement = Arrangement.spacedBy(8.dp)
                ) {
                    listOf("桌面" to "DESKTOP", "下载" to "DOWNLOADS", "文档" to "DOCUMENTS", "磁盘" to "DRIVES").forEach { (title, key) ->
                        val sel = currentPath.equals(key, ignoreCase = true)
                        Surface(
                            onClick = {
                                focusManager.clearFocus()
                                searchQuery = ""
                                currentPath = key
                                loadDir(key, clearExisting = true)
                            },
                            shape = RoundedCornerShape(999.dp),
                            color = if (sel) FtBrandBlue else Color.White,
                        ) {
                            Text(
                                title,
                                color = if (sel) Color.White else FtTextPrimary,
                                fontSize = 12.sp,
                                fontWeight = FontWeight.SemiBold,
                                modifier = Modifier.padding(horizontal = 12.dp, vertical = 6.dp)
                            )
                        }
                    }
                }

                Spacer(Modifier.height(8.dp))

                // Breadcrumb & Back
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(8.dp)
                ) {
                    IconButton(
                        onClick = {
                            searchQuery = ""
                            navigateUp()
                        },
                        enabled = resolvedPath.isNotBlank() && resolvedPath != "DRIVES",
                        modifier = Modifier.size(28.dp).clip(CircleShape).background(Color(0x1A007AFF))
                    ) {
                        Icon(Icons.AutoMirrored.Rounded.ArrowBack, contentDescription = "上级", tint = FtBrandBlue, modifier = Modifier.size(15.dp))
                    }
                    Text(
                        resolvedPath.ifBlank { activeDeviceName },
                        color = FtTextSecondary,
                        fontSize = 11.5.sp,
                        fontFamily = FontFamily.Monospace,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                        modifier = Modifier.weight(1f)
                    )
                }

                Spacer(Modifier.height(8.dp))

                when {
                    loading && entries.isEmpty() -> {
                        Box(modifier = Modifier.fillMaxWidth().weight(1f), contentAlignment = Alignment.Center) {
                            Column(horizontalAlignment = Alignment.CenterHorizontally, verticalArrangement = Arrangement.spacedBy(8.dp)) {
                                CircularProgressIndicator(color = FtBrandBlue)
                                Text("正在读取 $activeDeviceName...", color = FtTextSecondary, fontSize = 12.5.sp)
                            }
                        }
                    }
                    errorMsg != null && entries.isEmpty() -> {
                        Surface(shape = RoundedCornerShape(18.dp), color = Color.White, modifier = Modifier.fillMaxWidth()) {
                            Column(
                                modifier = Modifier.padding(24.dp),
                                horizontalAlignment = Alignment.CenterHorizontally,
                                verticalArrangement = Arrangement.spacedBy(10.dp)
                            ) {
                                Icon(Icons.Rounded.Warning, contentDescription = null, tint = Color(0xFFFF9500), modifier = Modifier.size(30.dp))
                                Text(errorMsg ?: "", color = FtTextSecondary, fontSize = 12.5.sp)
                                Button(
                                    onClick = { loadDir(currentPath) },
                                    shape = RoundedCornerShape(999.dp),
                                    colors = ButtonDefaults.buttonColors(containerColor = FtBrandBlue)
                                ) { Text("重试") }
                            }
                        }
                    }
                    else -> {
                        Surface(
                            shape = RoundedCornerShape(18.dp),
                            color = Color.White,
                            modifier = Modifier.fillMaxWidth().weight(1f)
                        ) {
                            if (filteredEntries.isEmpty()) {
                                Box(Modifier.fillMaxSize().padding(20.dp), contentAlignment = Alignment.Center) {
                                    Column(
                                        horizontalAlignment = Alignment.CenterHorizontally,
                                        verticalArrangement = Arrangement.spacedBy(8.dp),
                                    ) {
                                        Text(
                                            if (searchQuery.isBlank()) "此文件夹为空" else "未找到匹配「${searchQuery.trim()}」的文件",
                                            color = FtTextSecondary,
                                            fontSize = 13.sp,
                                        )
                                        val directJump = resolveSearchPath(searchQuery)
                                        if (directJump != null) {
                                            TextButton(onClick = {
                                                focusManager.clearFocus()
                                                currentPath = directJump
                                                searchQuery = ""
                                                loadDir(directJump, clearExisting = true)
                                            }) {
                                                Text("按路径直接打开", color = FtBrandBlue, fontSize = 12.5.sp, fontWeight = FontWeight.SemiBold)
                                            }
                                        }
                                    }
                                }
                            } else {
                                LazyColumn(
                                    modifier = Modifier.fillMaxSize(),
                                    contentPadding = PaddingValues(bottom = if (onClose == null) 96.dp else 16.dp),
                                ) {
                                    items(filteredEntries, key = { "${it.isDir}:${it.name}" }) { entry ->
                                        Row(
                                            modifier = Modifier
                                                .fillMaxWidth()
                                                .clickable(enabled = busyText == null) {
                                                    if (entry.isDir) {
                                                        val next = joinWinPath(resolvedPath, entry.name)
                                                        searchQuery = ""
                                                        currentPath = next
                                                        loadDir(next)
                                                    } else {
                                                        downloadEntry(entry)
                                                    }
                                                }
                                                .padding(horizontal = 14.dp, vertical = 11.dp),
                                            verticalAlignment = Alignment.CenterVertically,
                                            horizontalArrangement = Arrangement.spacedBy(12.dp)
                                        ) {
                                            Icon(
                                                if (entry.isDir) Icons.Rounded.Folder else Icons.Rounded.InsertDriveFile,
                                                contentDescription = null,
                                                tint = if (entry.isDir) FtBrandBlue else FtTextSecondary,
                                                modifier = Modifier.size(22.dp)
                                            )
                                            Column(modifier = Modifier.weight(1f)) {
                                                Text(entry.name, color = FtTextPrimary, fontSize = 14.sp, fontWeight = FontWeight.Medium, maxLines = 1, overflow = TextOverflow.Ellipsis)
                                                if (!entry.isDir) {
                                                    Text(formatFileSize(entry.size), color = FtTextSecondary, fontSize = 11.5.sp)
                                                }
                                            }
                                            Icon(
                                                if (entry.isDir) Icons.AutoMirrored.Rounded.KeyboardArrowRight else Icons.Rounded.DownloadForOffline,
                                                contentDescription = null,
                                                tint = if (entry.isDir) Color(0x886E6E73) else FtBrandBlue,
                                                modifier = Modifier.size(18.dp)
                                            )
                                        }
                                        HorizontalDivider(color = Color(0x10000000), modifier = Modifier.padding(start = 48.dp))
                                    }
                                }
                            }
                        }
                    }
                }
                Spacer(Modifier.height(10.dp))
            }
        }
    }
}

private fun queryDisplayName(context: Context, uri: Uri): String? {
    return runCatching {
        context.contentResolver.query(uri, arrayOf(OpenableColumns.DISPLAY_NAME), null, null, null)?.use { c ->
            if (c.moveToFirst()) c.getString(0) else null
        }
    }.getOrNull()
}

private fun formatFileSize(bytes: Long): String =
    RemoteSessionController.formatTrafficBytes(bytes)

internal fun publishFileToPublicDownloads(
    ctx: Context,
    partFile: File,
    displayName: String,
    fallbackDir: File,
): Uri? {
    val safeName = displayName.substringAfterLast('/').substringAfterLast('\\').ifBlank { "download.bin" }
    val ext = safeName.substringAfterLast('.', "").lowercase()
    val mime = MimeTypeMap.getSingleton().getMimeTypeFromExtension(ext) ?: "application/octet-stream"
    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
        val uri = runCatching {
            val resolver = ctx.contentResolver
            val values = ContentValues().apply {
                put(MediaStore.Downloads.DISPLAY_NAME, safeName)
                put(MediaStore.Downloads.MIME_TYPE, mime)
                put(MediaStore.Downloads.RELATIVE_PATH, "${Environment.DIRECTORY_DOWNLOADS}/Qlink")
                put(MediaStore.Downloads.IS_PENDING, 1)
            }
            val inserted = resolver.insert(MediaStore.Downloads.EXTERNAL_CONTENT_URI, values) ?: return@runCatching null
            resolver.openOutputStream(inserted)?.use { out ->
                partFile.inputStream().use { inp -> inp.copyTo(out, 64 * 1024) }
            }
            val doneVals = ContentValues().apply { put(MediaStore.Downloads.IS_PENDING, 0) }
            resolver.update(inserted, doneVals, null, null)
            runCatching { partFile.delete() }
            inserted
        }.getOrNull()
        if (uri != null) return uri
    }
    // Legacy Android 8-9 or MediaStore fallback: move cleanly to local downloads dir
    val dst = File(fallbackDir, safeName)
    runCatching {
        if (dst.exists()) dst.delete()
        if (!partFile.renameTo(dst)) {
            partFile.copyTo(dst, overwrite = true)
            partFile.delete()
        }
    }
    return null
}

private fun queryDownloadedFiles(ctx: Context, legacyDir: File): List<DownloadedLocalFile> {
    val out = mutableListOf<DownloadedLocalFile>()
    val seenNames = mutableSetOf<String>()
    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
        runCatching {
            val proj = arrayOf(
                MediaStore.Downloads._ID,
                MediaStore.Downloads.DISPLAY_NAME,
                MediaStore.Downloads.SIZE,
                MediaStore.Downloads.DATE_MODIFIED,
                MediaStore.Downloads.RELATIVE_PATH,
            )
            val sel = "${MediaStore.Downloads.RELATIVE_PATH} LIKE ?"
            val args = arrayOf("%Download/Qlink%")
            ctx.contentResolver.query(
                MediaStore.Downloads.EXTERNAL_CONTENT_URI,
                proj,
                sel,
                args,
                "${MediaStore.Downloads.DATE_MODIFIED} DESC",
            )?.use { c ->
                val idIdx = c.getColumnIndexOrThrow(MediaStore.Downloads._ID)
                val nameIdx = c.getColumnIndexOrThrow(MediaStore.Downloads.DISPLAY_NAME)
                val sizeIdx = c.getColumnIndexOrThrow(MediaStore.Downloads.SIZE)
                val modIdx = c.getColumnIndexOrThrow(MediaStore.Downloads.DATE_MODIFIED)
                while (c.moveToNext()) {
                    val id = c.getLong(idIdx)
                    val name = c.getString(nameIdx) ?: continue
                    val uri = ContentUris.withAppendedId(MediaStore.Downloads.EXTERNAL_CONTENT_URI, id)
                    seenNames.add(name)
                    out.add(
                        DownloadedLocalFile(
                            key = "ms:$id",
                            name = name,
                            size = c.getLong(sizeIdx),
                            modifiedMs = c.getLong(modIdx) * 1000L,
                            mediaUri = uri,
                            locationLabel = "Download/Qlink",
                        )
                    )
                }
            }
        }
    }
    legacyDir.listFiles()?.filter { it.isFile && !it.name.endsWith(".qlinkpart") }?.forEach { f ->
        if (seenNames.add(f.name)) {
            out.add(
                DownloadedLocalFile(
                    key = "fs:${f.absolutePath}",
                    name = f.name,
                    size = f.length(),
                    modifiedMs = f.lastModified(),
                    file = f,
                    locationLabel = "应用下载目录",
                )
            )
        }
    }
    return out.sortedByDescending { it.modifiedMs }
}

private fun deleteDownloadedFile(ctx: Context, item: DownloadedLocalFile): Boolean {
    return runCatching {
        if (item.mediaUri != null) {
            ctx.contentResolver.delete(item.mediaUri, null, null) > 0
        } else {
            item.file?.delete() ?: false
        }
    }.getOrDefault(false)
}

internal fun openSystemFileManagerForDownloads(
    ctx: Context,
    fileUri: Uri?,
    onToast: (String) -> Unit,
) {
    // 1. If a specific public MediaStore file Uri is provided, offer direct open/view first; fallback to Downloads folder.
    if (fileUri != null) {
        val openFileIntent = Intent(Intent.ACTION_VIEW).apply {
            setDataAndType(fileUri, ctx.contentResolver.getType(fileUri) ?: "*/*")
            addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION or Intent.FLAG_ACTIVITY_NEW_TASK)
        }
        if (runCatching { ctx.startActivity(openFileIntent) }.isSuccess) {
            return
        }
    }
    // 2. Open system File Manager / Downloads directly to Download/Qlink (works on HyperOS / MIUI / AOSP / Android 17).
    val dirUri = Uri.parse("content://com.android.externalstorage.documents/document/primary%3ADownload%2FQlink")
    val intents = listOf(
        Intent(Intent.ACTION_VIEW).apply {
            setDataAndType(dirUri, "vnd.android.document/directory")
            addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
        },
        Intent(DownloadManager.ACTION_VIEW_DOWNLOADS).apply {
            addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
        },
        Intent(Intent.ACTION_GET_CONTENT).apply {
            type = "*/*"
            addCategory(Intent.CATEGORY_OPENABLE)
            addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
        },
    )
    for (intent in intents) {
        if (runCatching { ctx.startActivity(intent) }.isSuccess) {
            return
        }
    }
    onToast("文件已保存在 系统文件管理 -> Download/Qlink")
}
