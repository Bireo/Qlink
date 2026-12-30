package io.qlink.viewer

import android.Manifest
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
import io.qlink.viewer.remote.AppleModalSheetDialog
import io.qlink.viewer.remote.FileTransferProgress
import io.qlink.viewer.remote.RemoteSessionController
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.core.content.FileProvider
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.LifecycleEventObserver
import androidx.lifecycle.compose.LocalLifecycleOwner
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
    val deleteLocalAfterUpload: Boolean = true,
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
    authToken: String = "",
    lockedTargetId: String? = null,
    lockedTargetName: String? = null,
    activeTransfer: FileTransferProgress? = null,
    onClearActiveTransfer: () -> Unit = {},
    onClose: (() -> Unit)? = null,
    permissionController: AndroidPermissionController? = null,
    remoteController: RemoteSessionController? = null,
    onToast: (String) -> Unit,
) {
    val ctx = LocalContext.current
    val activity = remember(ctx) { AndroidPermissionController.findActivity(ctx) }
    val permController = permissionController ?: remember(ctx) { AndroidPermissionController(ctx) }
    val lifecycleOwner = LocalLifecycleOwner.current
    val focusManager = LocalFocusManager.current
    val scope = rememberCoroutineScope()
    val toolFence = remoteController?.toolAccount ?: remember { ToolAccountFence() }
    val fileTicket = remember(remoteController, hubHttp, localDeviceId, remoteController?.transferAccountKey) { toolFence.capture() }
    val nativeToolsGeneration = remember(toolFence, fileTicket, nativeClient) { toolFence.bindNative(fileTicket, nativeClient::toolsGeneration) }
    val fileOwner = remoteController?.transferAccountKey ?: remember { "guest:" + java.util.UUID.randomUUID() }
    fun currentOwner() = toolFence.current(fileTicket) && scope.coroutineContext[kotlinx.coroutines.Job]?.isActive != false

    val onlineDevices = remember(devices, localDeviceId) {
        devices.filter { it.deviceId != localDeviceId && it.online }
    }

    var selectedTargetId by remember { mutableStateOf(lockedTargetId ?: "") }
    val activeDeviceId = remember(lockedTargetId, selectedTargetId, onlineDevices) {
        when {
            !lockedTargetId.isNullOrBlank() -> lockedTargetId
            selectedTargetId.isNotBlank() && onlineDevices.any { it.deviceId == selectedTargetId } -> selectedTargetId
            else -> ""
        }
    }
    val activeDevice = remember(activeDeviceId, devices) {
        devices.firstOrNull { it.deviceId == activeDeviceId }
    }
    val isTargetMobile = remember(activeDevice) {
        activeDevice != null && MobileFileAgent.isMobileDevice(activeDevice.osName)
    }
    val isTargetIos = remember(activeDevice) {
        val os = activeDevice?.osName?.lowercase().orEmpty()
        os.contains("ios") || os.contains("iphone") || os.contains("ipad")
    }
    val activeDeviceName = remember(lockedTargetName, activeDeviceId, devices) {
        lockedTargetName?.takeIf { it.isNotBlank() }
            ?: devices.firstOrNull { it.deviceId == activeDeviceId }?.label
            ?: activeDeviceId
    }

    fun isMobileTarget(targetId: String): Boolean {
        val dev = devices.firstOrNull { it.deviceId == targetId } ?: return false
        return MobileFileAgent.isMobileDevice(dev.osName)
    }

    var subTab by remember { mutableIntStateOf(0) } // 0=远程设备 1=本地文件
    var currentPath by remember {
        mutableStateOf(
            if (lockedTargetId != null && isMobileTarget(lockedTargetId)) "" else "DESKTOP"
        )
    }
    var resolvedPath by remember { mutableStateOf("") }
    var searchQuery by remember { mutableStateOf("") }
    var entries by remember { mutableStateOf<List<RemoteFileEntry>>(emptyList()) }
    var remotePermissionNeeded by remember { mutableStateOf(false) }
    var loading by remember { mutableStateOf(false) }
    var loadingMore by remember { mutableStateOf(false) }
    var loadMoreError by remember { mutableStateOf<String?>(null) }
    var nextCursor by remember { mutableIntStateOf(0) }
    var hasMorePages by remember { mutableStateOf(false) }
    var skippedCount by remember { mutableIntStateOf(0) }
    var errorKind by remember { mutableStateOf("") }
    var loadSeq by remember { mutableIntStateOf(0) }
    var busyText by remember { mutableStateOf<String?>(null) }
    var pausedTransfer by remember(fileTicket) { mutableStateOf<PausedAndroidTransfer?>(null) }
    var lastCompletedDownload by remember(fileTicket) { mutableStateOf<Pair<String, Uri?>?>(null) }
    var errorMsg by remember { mutableStateOf<String?>(null) }
    var localFiles by remember { mutableStateOf<List<DownloadedLocalFile>>(emptyList()) }

    var showMkdirDialog by remember { mutableStateOf(false) }
    var mkdirDraft by remember { mutableStateOf("") }
    var pendingDeleteRemote by remember { mutableStateOf<RemoteFileEntry?>(null) }
    var showStorageSettingsDialog by remember { mutableStateOf(false) }
    var notifPromptedForTransfer by remember { mutableStateOf(false) }

    val legacyDownloadsDir = remember(ctx) {
        File(ctx.getExternalFilesDir(null) ?: ctx.filesDir, "QlinkDownloads").apply { mkdirs() }
    }
    val partialsDir = remember(ctx) {
        File(ctx.cacheDir, "qlink_partials").apply { mkdirs() }
    }

    // Local phone full-storage browsing state
    val externalRootDir = remember { Environment.getExternalStorageDirectory() }
    val publicDownloadDir = remember {
        Environment.getExternalStoragePublicDirectory(Environment.DIRECTORY_DOWNLOADS)
    }
    var hasAllFilesPermission by remember { mutableStateOf(MobileFileAgent.hasAllFilesAccess(ctx)) }
    var localBrowseMode by remember { mutableStateOf(hasAllFilesPermission) }
    var localCurrentDir by remember {
        mutableStateOf(
            if (publicDownloadDir != null && publicDownloadDir.exists() && publicDownloadDir.isDirectory) {
                publicDownloadDir
            } else {
                externalRootDir
            }
        )
    }
    var localDirEntries by remember { mutableStateOf<List<File>>(emptyList()) }

    fun refreshLocalDirEntries(dir: File? = localCurrentDir) {
        val target = dir ?: externalRootDir
        localDirEntries = if (target != null && target.exists() && target.isDirectory && target.canRead()) {
            target.listFiles()
                ?.filterNot { it.name.startsWith(".qlink_pull_") || it.name.endsWith(".qlinkpart") }
                ?.sortedWith(compareByDescending<File> { it.isDirectory }.thenBy { it.name.lowercase() })
                ?: emptyList()
        } else {
            emptyList()
        }
    }

    fun openLocalDir(dir: File) {
        localBrowseMode = true
        localCurrentDir = dir
        refreshLocalDirEntries(dir)
    }

    fun refreshLocalFiles() {
        localFiles = queryDownloadedFiles(ctx, legacyDownloadsDir)
        if (hasAllFilesPermission && localBrowseMode) {
            refreshLocalDirEntries(localCurrentDir)
        }
    }

    val legacyStorageLauncher = rememberLauncherForActivityResult(
        ActivityResultContracts.RequestMultiplePermissions(),
    ) { results ->
        val snap = permController.onMultiplePermissionsResult(activity, remoteController, results)
        val granted = snap.isStorageGranted || MobileFileAgent.hasAllFilesAccess(ctx)
        val newlyGranted = granted && !hasAllFilesPermission
        hasAllFilesPermission = granted
        if (newlyGranted) {
            localBrowseMode = true
            val startDir = if (publicDownloadDir != null && publicDownloadDir.exists()) publicDownloadDir else externalRootDir
            if (startDir != null) openLocalDir(startDir)
        } else if (!granted) {
            if (snap.storage == PermissionState.PERMANENTLY_DENIED) {
                showStorageSettingsDialog = true
            } else {
                onToast("未授予存储权限，当前仅显示应用下载目录")
            }
        }
    }

    val notifPermLauncher = rememberLauncherForActivityResult(ActivityResultContracts.RequestPermission()) { granted ->
        permController.onPermissionResult(activity, Manifest.permission.POST_NOTIFICATIONS, granted, remoteController)
    }

    LaunchedEffect(busyText) {
        val activeLabel = busyText
        if (!activeLabel.isNullOrBlank()) {
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU && !notifPromptedForTransfer) {
                if (permController.getNotificationState(activity) == PermissionState.NOT_REQUESTED) {
                    notifPromptedForTransfer = true
                    permController.preparePermissionRequest(Manifest.permission.POST_NOTIFICATIONS, remoteController)
                    notifPermLauncher.launch(Manifest.permission.POST_NOTIFICATIONS)
                }
            }
            QlinkKeepAliveService.setFileTransferActive(
                context = ctx,
                active = true,
                label = activeLabel,
                source = QlinkKeepAliveService.FILE_SOURCE_SCREEN,
            )
        } else {
            QlinkKeepAliveService.setFileTransferActive(
                context = ctx,
                active = false,
                source = QlinkKeepAliveService.FILE_SOURCE_SCREEN,
            )
        }
    }

    DisposableEffect(Unit) {
        onDispose {
            QlinkKeepAliveService.setFileTransferActive(
                context = ctx,
                active = false,
                source = QlinkKeepAliveService.FILE_SOURCE_SCREEN,
            )
        }
    }

    DisposableEffect(lifecycleOwner, ctx) {
        val observer = LifecycleEventObserver { _, event ->
            if (event == Lifecycle.Event.ON_RESUME) {
                permController.refresh(activity)
                val granted = MobileFileAgent.hasAllFilesAccess(ctx)
                val newlyGranted = granted && !hasAllFilesPermission
                hasAllFilesPermission = granted
                if (newlyGranted) {
                    localBrowseMode = true
                    val startDir = if (publicDownloadDir != null && publicDownloadDir.exists()) publicDownloadDir else externalRootDir
                    if (startDir != null) openLocalDir(startDir)
                } else if (granted && localBrowseMode) {
                    refreshLocalDirEntries(localCurrentDir)
                }
            }
        }
        lifecycleOwner.lifecycle.addObserver(observer)
        onDispose { lifecycleOwner.lifecycle.removeObserver(observer) }
    }

    fun joinWinPath(base: String, name: String): String {
        if (base == "DRIVES" || base.isBlank()) return name
        return if (base.endsWith("\\") || base.endsWith("/")) base + name else "$base\\$name"
    }

    fun joinMobilePath(base: String, name: String): String {
        val cleanBase = base.trim().replace('\\', '/').trim('/')
        val cleanName = name.trim().replace('\\', '/').trim('/')
        return if (cleanBase.isEmpty()) cleanName else "$cleanBase/$cleanName"
    }

    fun joinRemotePath(base: String, name: String, mobile: Boolean): String =
        if (mobile) joinMobilePath(base, name) else joinWinPath(base, name)

    fun friendlyDirError(kind: String, raw: String): String = when (kind) {
        "permission_denied" -> "无访问权限（需管理员或系统服务）"
        "timeout" -> "读取超时，点击重试"
        else -> raw
    }

    fun parseDirEntries(arr: org.json.JSONArray?): List<RemoteFileEntry> {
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
        return list
    }

    fun loadDir(path: String, clearExisting: Boolean = false, overrideTargetId: String? = null) {
        val targetId = overrideTargetId ?: activeDeviceId
        if (targetId.isBlank()) return
        val mobile = isMobileTarget(targetId)
        val reqPath = if (mobile && (path == "DESKTOP" || path == "DRIVES" || path.isEmpty())) "/" else path
        val reqSeq = ++loadSeq
        if (clearExisting) {
            entries = emptyList()
            resolvedPath = ""
            remotePermissionNeeded = false
        }
        scope.launch {
            loading = true
            loadingMore = false
            loadMoreError = null
            nextCursor = 0
            hasMorePages = false
            skippedCount = 0
            errorMsg = null
            errorKind = ""
            val wsUrl = HubAccountClient.httpToWs(hubHttp)
            val raw = withContext(Dispatchers.IO) {
                nativeClient.listDirPage(wsUrl, targetId, reqPath, 0, 500, "", false, nativeToolsGeneration)
            }
            if (!currentOwner() || loadSeq != reqSeq || activeDeviceId != targetId) {
                return@launch
            }
            var p2pOk = false
            runCatching {
                val obj = JSONObject(raw)
                val kind = obj.optString("error_kind", "")
                val parsedEntries = parseDirEntries(obj.optJSONArray("entries"))
                if (obj.has("error") && obj.optString("error").isNotBlank() && parsedEntries.isEmpty()) {
                    errorKind = kind
                    errorMsg = friendlyDirError(kind, obj.optString("error", "读取目录失败"))
                } else {
                    resolvedPath = obj.optString("path", reqPath).ifBlank { reqPath }
                    remotePermissionNeeded = false
                    entries = parsedEntries
                    nextCursor = obj.optInt("next_cursor", 0)
                    hasMorePages = obj.optBoolean("has_more", false)
                    skippedCount = obj.optInt("skipped_count", 0)
                    errorKind = kind
                    p2pOk = true
                }
            }.onFailure {
                errorKind = "io_error"
                errorMsg = it.message ?: "解析目录失败"
            }
            // Fallback to lightweight metadata-only mobile listing only for legacy mobile peers
            // that have not yet enabled native pure-P2P file_host (file bodies stay 100% P2P).
            if (currentOwner() && !p2pOk && errorKind != "scope_changed" && mobile && authToken.isNotBlank()) {
                val res = runCatching {
                    MobileFileAgent.listRemoteMobileDir(hubHttp, authToken, targetId, reqPath, ::currentOwner)
                }
                if (!currentOwner() || loadSeq != reqSeq || activeDeviceId != targetId) return@launch
                res.onSuccess { listRes ->
                    errorMsg = null
                    errorKind = ""
                    resolvedPath = listRes.path
                    remotePermissionNeeded = listRes.permissionNeeded
                    entries = listRes.entries.map {
                        RemoteFileEntry(
                            name = it.name,
                            isDir = it.isDir,
                            size = it.size,
                            modifiedUnixS = it.modifiedUnixS,
                        )
                    }
                }
            }
            loading = false
        }
    }

    fun loadNextPage() {
        if (!hasMorePages || loading || loadingMore || activeDeviceId.isBlank()) return
        val targetId = activeDeviceId
        val reqSeq = loadSeq
        val reqPath = resolvedPath.ifBlank { currentPath }
        val cursor = nextCursor
        scope.launch {
            loadingMore = true
            loadMoreError = null
            val wsUrl = HubAccountClient.httpToWs(hubHttp)
            val raw = withContext(Dispatchers.IO) {
                nativeClient.listDirPage(wsUrl, targetId, reqPath, cursor, 500, "", false, nativeToolsGeneration)
            }
            if (!currentOwner() || loadSeq != reqSeq || activeDeviceId != targetId) {
                loadingMore = false
                return@launch
            }
            runCatching {
                val obj = JSONObject(raw)
                val kind = obj.optString("error_kind", "")
                val errStr = obj.optString("error", "")
                val parsedEntries = parseDirEntries(obj.optJSONArray("entries"))
                if (errStr.isNotBlank() && parsedEntries.isEmpty()) {
                    val friendly = friendlyDirError(kind, errStr)
                    loadMoreError = friendly
                    onToast(friendly)
                } else {
                    val seen = entries.map { "${it.isDir}:${it.name}" }.toHashSet()
                    val merged = entries.toMutableList()
                    for (item in parsedEntries) {
                        if (seen.add("${item.isDir}:${item.name}")) {
                            merged.add(item)
                        }
                    }
                    entries = merged
                    nextCursor = obj.optInt("next_cursor", cursor)
                    hasMorePages = obj.optBoolean("has_more", false)
                    skippedCount = maxOf(skippedCount, obj.optInt("skipped_count", 0))
                    if (errStr.isNotBlank()) {
                        val friendly = friendlyDirError(kind, errStr)
                        loadMoreError = friendly
                        onToast(friendly)
                    }
                }
            }.onFailure { err ->
                val msg = err.message?.takeIf { it.isNotBlank() } ?: "加载更多文件失败"
                loadMoreError = msg
                onToast(msg)
            }
            loadingMore = false
        }
    }

    fun resolveSearchPath(raw: String): String? {
        val trimmed = raw.trim()
        if (trimmed.isEmpty()) return null
        if (isTargetMobile) {
            return when (trimmed.uppercase()) {
                "/", "ROOT", "根目录" -> ""
                "DOWNLOAD", "DOWNLOADS", "下载" -> "Download"
                "DCIM", "相册" -> "DCIM"
                "DOCUMENTS", "文档" -> "Documents"
                else -> if (trimmed.contains('/')) trimmed.trimStart('/') else null
            }
        }
        val q = trimmed.replace('/', '\\')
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
            val next = joinRemotePath(resolvedPath, exactDir.name, isTargetMobile)
            currentPath = next
            searchQuery = ""
            loadDir(next, clearExisting = true)
            return
        }
        focusManager.clearFocus()
    }

    val filteredEntries = remember(entries, searchQuery, resolvedPath, isTargetMobile) {
        val q = searchQuery.trim()
        if (q.isEmpty()) {
            entries
        } else {
            val normQ = if (isTargetMobile) q.replace('\\', '/') else q.replace('/', '\\')
            entries.filter { e ->
                e.name.contains(q, ignoreCase = true) ||
                    joinRemotePath(resolvedPath, e.name, isTargetMobile).contains(normQ, ignoreCase = true)
            }
        }
    }

    fun navigateUp() {
        if (isTargetMobile) {
            val clean = resolvedPath.trim().replace('\\', '/').trim('/')
            val idx = clean.lastIndexOf('/')
            val next = if (idx > 0) clean.substring(0, idx) else ""
            currentPath = next
            loadDir(next)
            return
        }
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
        if (targetId.isBlank() || !currentOwner()) return
        scope.launch {
            val writer = IsolatedTransferFiles.acquire(partFile)
            if (writer == null) { onToast("正在下载此文件"); return@launch }
            try {
            pausedTransfer = null
            lastCompletedDownload = null
            busyText = "正在下载 $name..."
            val wsUrl = HubAccountClient.httpToWs(hubHttp)
            val res = withContext(Dispatchers.IO) {
                if (currentOwner()) nativeClient.fileDownload(wsUrl, targetId, remote, partFile.absolutePath, false, nativeToolsGeneration)
                else Result.failure(IllegalStateException("传输已取消"))
            }
            if (!currentOwner()) return@launch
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
                    val published = withContext(Dispatchers.IO) { runCatching {
                        check(currentOwner()) { "传输已取消" }
                        publishFileToPublicDownloads(ctx, partFile, name, legacyDownloadsDir)
                    } }
                    if (!currentOwner()) return@launch
                    onClearActiveTransfer()
                    published.onSuccess { item ->
                        refreshLocalFiles()
                        lastCompletedDownload = item.name to item.uri
                        onToast("已保存到 ${item.location}")
                    }.onFailure { onToast("保存失败，已保留断点") }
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
            } finally { writer.close() }
        }
    }

    fun downloadEntry(entry: RemoteFileEntry) {
        if (activeDeviceId.isBlank()) return
        val remote = joinRemotePath(resolvedPath, entry.name, isTargetMobile)
        val safeName = entry.name.substringAfterLast('/').substringAfterLast('\\').ifBlank { "download.bin" }
        val partFile = IsolatedTransferFiles.partial(partialsDir, fileOwner, HubAccountClient.httpToWs(hubHttp), activeDeviceId, remote)
        runDownload(activeDeviceId, safeName, remote, partFile, entry.size)
    }

    fun runUpload(
        targetId: String,
        name: String,
        localFile: File,
        remoteTarget: String,
        expectedSize: Long,
        deleteLocalAfterUpload: Boolean = true,
        mobileRemoteDir: String = "",
    ) {
        if (!currentOwner() || targetId.isBlank()) { if (deleteLocalAfterUpload) IsolatedTransferFiles.discardUpload(localFile); return }
        val mobile = isMobileTarget(targetId)
        val effectiveRemote = if (mobile) joinMobilePath(mobileRemoteDir, name) else remoteTarget
        scope.launch {
            pausedTransfer = null
            busyText = "正在上传 $name..."
            val wsUrl = HubAccountClient.httpToWs(hubHttp)
            val res = withContext(Dispatchers.IO) {
                if (currentOwner()) nativeClient.fileUpload(wsUrl, targetId, localFile.absolutePath, effectiveRemote, false, nativeToolsGeneration)
                else Result.failure(IllegalStateException("传输已取消"))
            }
            if (!currentOwner()) { if (deleteLocalAfterUpload) IsolatedTransferFiles.discardUpload(localFile); return@launch }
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
                        deleteLocalAfterUpload = deleteLocalAfterUpload,
                    )
                    onToast("已暂停上传，点击继续可断点续传")
                } else {
                    if (deleteLocalAfterUpload) {
                        withContext(Dispatchers.IO) { IsolatedTransferFiles.discardUpload(localFile) }
                    }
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
                    deleteLocalAfterUpload = deleteLocalAfterUpload,
                )
                onToast("上传中断（可继续续传）: ${err.message ?: "未知错误"}")
            }
            busyText = null
        }
    }

    fun deleteRemoteEntry(entry: RemoteFileEntry) {
        if (activeDeviceId.isBlank() || !isTargetMobile) return
        val remote = joinMobilePath(resolvedPath, entry.name)
        if (!currentOwner()) return
        val targetAtTap = activeDeviceId
        val tokenAtTap = authToken
        scope.launch {
            busyText = "正在删除 ${entry.name}..."
            runCatching {
                MobileFileAgent.deleteRemoteMobileFile(hubHttp, tokenAtTap, targetAtTap, remote, ::currentOwner)
            }.onSuccess {
                if (!currentOwner()) return@launch
                onToast("已删除 ${entry.name}")
                loadDir(currentPath)
            }.onFailure { err ->
                if (!currentOwner()) return@launch
                onToast("删除失败: ${err.message ?: "未知错误"}")
            }
            busyText = null
        }
    }

    fun createRemoteFolder(folderName: String) {
        val clean = folderName.trim().replace('/', '_').replace('\\', '_')
        if (clean.isEmpty() || clean == "." || clean == ".." || activeDeviceId.isBlank() || !isTargetMobile) return
        val targetPath = joinMobilePath(resolvedPath, clean)
        if (!currentOwner()) return
        val targetAtTap = activeDeviceId
        val tokenAtTap = authToken
        scope.launch {
            busyText = "正在创建文件夹..."
            runCatching {
                MobileFileAgent.mkdirRemoteMobile(hubHttp, tokenAtTap, targetAtTap, targetPath, ::currentOwner)
            }.onSuccess {
                if (!currentOwner()) return@launch
                onToast("已创建 $clean")
                loadDir(currentPath)
            }.onFailure { err ->
                if (!currentOwner()) return@launch
                onToast("创建失败: ${err.message ?: "未知错误"}")
            }
            busyText = null
        }
    }

    val uploadPickerFence = remember { UploadPickerFence() }
    fun uploadSelection() = UploadSelection(fileTicket, hubHttp, activeDeviceId, resolvedPath, isTargetMobile)
    val uploadLauncher = rememberLauncherForActivityResult(ActivityResultContracts.OpenDocument()) { uri: Uri? ->
        val selection = uploadPickerFence.take(uploadSelection())
        if (selection == null) {
            if (uri != null) onToast("上传位置已变更，请重新选文件")
            return@rememberLauncherForActivityResult
        }
        if (uri == null || !currentOwner()) return@rememberLauncherForActivityResult
        val chosenTarget = selection.target
        val chosenDir = selection.directory
        val chosenMobile = selection.mobile
        scope.launch {
            val name = IsolatedTransferFiles.leaf(withContext(Dispatchers.IO) { queryDisplayName(ctx, uri) } ?: "upload_${System.currentTimeMillis()}")
            busyText = "正在读取 $name..."
            val tmpFile = withContext(Dispatchers.IO) {
                IsolatedTransferFiles.stage(partialsDir, ::currentOwner, providerLength(ctx, uri)) { ctx.contentResolver.openInputStream(uri) }
            }.getOrElse {
                busyText = null
                if (currentOwner()) onToast("读取本地文件失败")
                return@launch
            }
            if (chosenMobile) {
                val mobileDir = chosenDir.trim().replace('\\', '/').trim('/')
                runUpload(
                    targetId = chosenTarget,
                    name = name,
                    localFile = tmpFile,
                    remoteTarget = joinMobilePath(mobileDir, name),
                    expectedSize = tmpFile.length(),
                    deleteLocalAfterUpload = true,
                    mobileRemoteDir = mobileDir,
                )
            } else {
                val targetDir = if (chosenDir.isBlank() || chosenDir == "DRIVES") "DESKTOP" else chosenDir
                val remoteTarget = joinWinPath(targetDir, name)
                runUpload(
                    targetId = chosenTarget,
                    name = name,
                    localFile = tmpFile,
                    remoteTarget = remoteTarget,
                    expectedSize = tmpFile.length(),
                    deleteLocalAfterUpload = true,
                )
            }
        }
    }

    LaunchedEffect(activeDeviceId) {
        refreshLocalFiles()
        if (activeDeviceId.isNotBlank()) {
            val initPath = if (isMobileTarget(activeDeviceId)) {
                if (currentPath == "DESKTOP" || currentPath == "DRIVES") "" else currentPath
            } else {
                if (currentPath.isBlank()) "DESKTOP" else currentPath
            }
            currentPath = initPath
            loadDir(initPath, clearExisting = true, overrideTargetId = activeDeviceId)
        } else {
            loadSeq += 1
            entries = emptyList()
            resolvedPath = ""
            remotePermissionNeeded = false
            errorMsg = null
            searchQuery = ""
            loading = false
        }
    }

    val navBarBottomPad = WindowInsets.navigationBars.asPaddingValues().calculateBottomPadding()
    val listBottomPad = if (onClose == null) 124.dp + navBarBottomPad else 16.dp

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
                        onClick = {
                            if (busyText == null && currentOwner() && uploadPickerFence.begin(uploadSelection())) {
                                runCatching { uploadLauncher.launch(arrayOf("*/*")) }.onFailure { uploadPickerFence.cancel(); onToast("无法打开文件选择器") }
                            }
                        },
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
                            QlinkIconClose(tint = FtTextPrimary, size = 18.dp)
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
                            QlinkRefreshIcon(tint = FtTextPrimary, size = 18.dp)
                        }
                    }
                }
            }
        }

        // Sub-Tab Switch: 远程设备 | 本地文件
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .clip(RoundedCornerShape(12.dp))
                .background(Color(0x14000000))
                .padding(3.dp)
        ) {
            val localTabLabel = if (hasAllFilesPermission && localBrowseMode) {
                "本地存储"
            } else {
                "本地文件 (${localFiles.size})"
            }
            listOf(0 to "远程设备", 1 to localTabLabel).forEach { (idx, label) ->
                val sel = subTab == idx
                Box(
                    modifier = Modifier
                        .weight(1f)
                        .clip(RoundedCornerShape(9.dp))
                        .background(if (sel) Color.White else Color.Transparent)
                        .clickable {
                            subTab = idx
                            if (idx == 1) {
                                hasAllFilesPermission = MobileFileAgent.hasAllFilesAccess(ctx)
                                refreshLocalFiles()
                            }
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
                            onClick = { if (currentOwner()) nativeClient.pauseFileTransfer(nativeToolsGeneration) },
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
                                    runUpload(
                                        targetId = paused.targetId,
                                        name = paused.name,
                                        localFile = File(paused.localPath),
                                        remoteTarget = paused.remotePath,
                                        expectedSize = paused.totalBytes,
                                        deleteLocalAfterUpload = paused.deleteLocalAfterUpload,
                                    )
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
                                if (paused.direction == "download" || paused.deleteLocalAfterUpload) {
                                    runCatching { File(paused.localPath).delete() }
                                }
                                pausedTransfer = null
                                onClearActiveTransfer()
                            },
                            modifier = Modifier.size(26.dp),
                        ) {
                            QlinkIconClose(tint = FtTextSecondary, size = 15.dp)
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
                    QlinkIconCheck(tint = Color(0xFF34C759), size = 17.dp)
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
            if (!hasAllFilesPermission) {
                val isApi30Plus = Build.VERSION.SDK_INT >= Build.VERSION_CODES.R
                val legacyStorageState = permController.snapshot.storage
                val legacyPermanentlyDenied = !isApi30Plus && legacyStorageState == PermissionState.PERMANENTLY_DENIED
                Surface(
                    onClick = {
                        if (isApi30Plus) {
                            if (!permController.openAllFilesAccessSettings(ctx, remoteController)) {
                                onToast("请前往系统设置手动授予全部文件访问权限")
                            }
                        } else if (legacyPermanentlyDenied) {
                            showStorageSettingsDialog = true
                        } else {
                            permController.preparePermissionRequests(
                                AndroidPermissionController.LEGACY_STORAGE_PERMISSIONS,
                                remoteController,
                            )
                            legacyStorageLauncher.launch(AndroidPermissionController.LEGACY_STORAGE_PERMISSIONS)
                        }
                    },
                    shape = RoundedCornerShape(16.dp),
                    color = Color.White,
                    border = BorderStroke(1.dp, Color(0x2E007AFF)),
                    shadowElevation = 1.dp,
                    modifier = Modifier.fillMaxWidth().padding(bottom = 10.dp),
                ) {
                    Row(
                        modifier = Modifier.padding(horizontal = 14.dp, vertical = 12.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(12.dp),
                    ) {
                        Box(
                            modifier = Modifier
                                .size(36.dp)
                                .clip(CircleShape)
                                .background(Color(0x14007AFF)),
                            contentAlignment = Alignment.Center,
                        ) {
                            QlinkTabFolderIcon(tint = FtBrandBlue, size = 19.dp)
                        }
                        Column(modifier = Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(2.dp)) {
                            Text(
                                if (isApi30Plus) "授予手机全部文件访问权限" else "授予手机存储读写权限",
                                color = FtTextPrimary,
                                fontSize = 13.5.sp,
                                fontWeight = FontWeight.SemiBold,
                            )
                            Text(
                                when {
                                    isApi30Plus -> "开启后可浏览手机全部文件夹，并允许电脑读取手机文件"
                                    legacyPermanentlyDenied -> "存储权限已被系统拒绝，请前往系统设置手动开启"
                                    else -> "开启后可浏览手机本地目录，并允许电脑读取手机文件"
                                },
                                color = FtTextSecondary,
                                fontSize = 11.5.sp,
                            )
                        }
                        Surface(
                            shape = CircleShape,
                            color = FtBrandBlue,
                        ) {
                            Text(
                                if (legacyPermanentlyDenied) "去设置" else "去授权",
                                color = Color.White,
                                fontSize = 11.5.sp,
                                fontWeight = FontWeight.SemiBold,
                                maxLines = 1,
                                softWrap = false,
                                modifier = Modifier.padding(horizontal = 11.dp, vertical = 6.dp),
                            )
                        }
                    }
                }
            }

            if (hasAllFilesPermission && externalRootDir != null) {
                val quickLocalChips = remember(externalRootDir, publicDownloadDir, legacyDownloadsDir) {
                    buildList<Pair<String, File?>> {
                        if (publicDownloadDir != null) add("下载" to publicDownloadDir)
                        add("全部存储" to externalRootDir)
                        add("相册" to File(externalRootDir, "DCIM"))
                        add("文档" to File(externalRootDir, "Documents"))
                        add("Qlink下载" to null)
                    }
                }
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .horizontalScroll(rememberScrollState())
                        .padding(bottom = 8.dp),
                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    quickLocalChips.forEach { (title, targetDir) ->
                        val isQlinkChip = targetDir == null
                        val sel = if (isQlinkChip) {
                            !localBrowseMode
                        } else {
                            localBrowseMode && localCurrentDir?.absolutePath == targetDir?.absolutePath
                        }
                        Surface(
                            onClick = {
                                if (isQlinkChip) {
                                    localBrowseMode = false
                                    refreshLocalFiles()
                                } else if (targetDir != null) {
                                    if (!targetDir.exists()) targetDir.mkdirs()
                                    openLocalDir(targetDir)
                                }
                            },
                            shape = RoundedCornerShape(999.dp),
                            color = if (sel) FtBrandBlue else Color.White,
                            border = if (sel) null else BorderStroke(0.5.dp, Color(0x16000000)),
                        ) {
                            Text(
                                title,
                                color = if (sel) Color.White else FtTextPrimary,
                                fontSize = 12.sp,
                                fontWeight = FontWeight.SemiBold,
                                modifier = Modifier.padding(horizontal = 12.dp, vertical = 6.dp),
                            )
                        }
                    }
                }
            }

            if (hasAllFilesPermission && localBrowseMode && externalRootDir != null) {
                val curDir = localCurrentDir ?: externalRootDir
                val rootCanon = remember(externalRootDir) { runCatching { externalRootDir.canonicalPath }.getOrDefault(externalRootDir.absolutePath) }
                val curCanon = runCatching { curDir.canonicalPath }.getOrDefault(curDir.absolutePath)
                val canGoUp = curCanon != rootCanon && curCanon.startsWith("$rootCanon${File.separator}")
                val relLabel = if (curCanon == rootCanon) {
                    "/"
                } else {
                    "/" + curCanon.removePrefix("$rootCanon${File.separator}").replace('\\', '/')
                }

                Row(
                    modifier = Modifier.fillMaxWidth().padding(bottom = 8.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    Box(
                        modifier = Modifier
                            .size(28.dp)
                            .clip(CircleShape)
                            .background(Color(0x1A007AFF))
                            .clickable(enabled = canGoUp) {
                                val parent = curDir.parentFile
                                if (canGoUp && parent != null) openLocalDir(parent)
                            },
                        contentAlignment = Alignment.Center,
                    ) {
                        Icon(
                            Icons.AutoMirrored.Rounded.ArrowBack,
                            contentDescription = "上级",
                            tint = if (canGoUp) FtBrandBlue else Color(0x66007AFF),
                            modifier = Modifier.size(15.dp),
                        )
                    }
                    Text(
                        relLabel,
                        color = FtTextSecondary,
                        fontSize = 11.5.sp,
                        fontFamily = FontFamily.Monospace,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                        modifier = Modifier.weight(1f),
                    )
                    Surface(
                        onClick = { openSystemFileManagerForDownloads(ctx, null, onToast) },
                        shape = CircleShape,
                        color = Color.White,
                        border = BorderStroke(0.5.dp, Color(0x1A007AFF)),
                    ) {
                        Row(
                            modifier = Modifier.padding(horizontal = 10.dp, vertical = 5.dp),
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.spacedBy(4.dp),
                        ) {
                            Icon(Icons.Rounded.FolderOpen, contentDescription = null, tint = FtBrandBlue, modifier = Modifier.size(13.dp))
                            Text("文件管理", color = FtBrandBlue, fontSize = 11.sp, fontWeight = FontWeight.SemiBold, maxLines = 1, softWrap = false)
                        }
                    }
                }

                Surface(
                    shape = RoundedCornerShape(18.dp),
                    color = Color.White,
                    modifier = Modifier.fillMaxWidth().weight(1f),
                ) {
                    if (localDirEntries.isEmpty()) {
                        Box(Modifier.fillMaxSize().padding(28.dp), contentAlignment = Alignment.Center) {
                            Column(
                                horizontalAlignment = Alignment.CenterHorizontally,
                                verticalArrangement = Arrangement.spacedBy(8.dp),
                            ) {
                                Icon(Icons.Rounded.Inbox, contentDescription = null, tint = FtTextSecondary, modifier = Modifier.size(34.dp))
                                Text("此文件夹为空", color = FtTextSecondary, fontSize = 13.5.sp)
                            }
                        }
                    } else {
                        LazyColumn(
                            modifier = Modifier.fillMaxSize(),
                            contentPadding = PaddingValues(bottom = listBottomPad),
                        ) {
                            items(localDirEntries, key = { it.absolutePath }) { f ->
                                Row(
                                    modifier = Modifier
                                        .fillMaxWidth()
                                        .clickable {
                                            if (f.isDirectory) {
                                                openLocalDir(f)
                                            } else {
                                                openLocalStorageFile(ctx, f, onToast)
                                            }
                                        }
                                        .padding(horizontal = 14.dp, vertical = 11.dp),
                                    verticalAlignment = Alignment.CenterVertically,
                                    horizontalArrangement = Arrangement.spacedBy(12.dp),
                                ) {
                                    if (f.isDirectory) {
                                        QlinkTabFolderIcon(tint = FtBrandBlue, size = 21.dp)
                                    } else {
                                        Icon(
                                            Icons.Rounded.InsertDriveFile,
                                            contentDescription = null,
                                            tint = FtTextSecondary,
                                            modifier = Modifier.size(22.dp),
                                        )
                                    }
                                    Column(modifier = Modifier.weight(1f)) {
                                        Text(
                                            f.name,
                                            color = FtTextPrimary,
                                            fontSize = 14.sp,
                                            fontWeight = FontWeight.Medium,
                                            maxLines = 1,
                                            overflow = TextOverflow.Ellipsis,
                                        )
                                        if (!f.isDirectory) {
                                            Text(formatFileSize(f.length()), color = FtTextSecondary, fontSize = 11.5.sp)
                                        }
                                    }
                                    if (!f.isDirectory && activeDeviceId.isNotBlank() && busyText == null) {
                                        Surface(
                                            onClick = {
                                                if (isTargetMobile) {
                                                    val mobileDir = resolvedPath.trim().replace('\\', '/').trim('/')
                                                    runUpload(
                                                        targetId = activeDeviceId,
                                                        name = f.name,
                                                        localFile = f,
                                                        remoteTarget = joinMobilePath(mobileDir, f.name),
                                                        expectedSize = f.length(),
                                                        deleteLocalAfterUpload = false,
                                                        mobileRemoteDir = mobileDir,
                                                    )
                                                } else {
                                                    val targetDir = if (resolvedPath.isBlank() || resolvedPath == "DRIVES") "DESKTOP" else resolvedPath
                                                    runUpload(
                                                        targetId = activeDeviceId,
                                                        name = f.name,
                                                        localFile = f,
                                                        remoteTarget = joinWinPath(targetDir, f.name),
                                                        expectedSize = f.length(),
                                                        deleteLocalAfterUpload = false,
                                                    )
                                                }
                                            },
                                            shape = CircleShape,
                                            color = Color(0x14007AFF),
                                        ) {
                                            Text(
                                                "发送",
                                                color = FtBrandBlue,
                                                fontSize = 11.5.sp,
                                                fontWeight = FontWeight.SemiBold,
                                                modifier = Modifier.padding(horizontal = 10.dp, vertical = 5.dp),
                                            )
                                        }
                                    } else if (f.isDirectory) {
                                        Icon(
                                            Icons.AutoMirrored.Rounded.KeyboardArrowRight,
                                            contentDescription = null,
                                            tint = Color(0x886E6E73),
                                            modifier = Modifier.size(18.dp),
                                        )
                                    }
                                }
                                HorizontalDivider(color = Color(0x10000000), modifier = Modifier.padding(start = 48.dp))
                            }
                        }
                    }
                }
            } else {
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
                        LazyColumn(
                            modifier = Modifier.fillMaxWidth(),
                            contentPadding = PaddingValues(bottom = listBottomPad),
                        ) {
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
                                                QlinkIconTrash(tint = Color.White, size = 18.dp)
                                                Text("删除", color = Color.White, fontSize = 13.sp, fontWeight = FontWeight.SemiBold)
                                            }
                                        }
                                    },
                                    content = {
                                        Row(
                                            modifier = Modifier
                                                .fillMaxWidth()
                                                .background(Color.White)
                                                .clickable {
                                                    if (item.mediaUri != null) {
                                                        openSystemFileManagerForDownloads(ctx, item.mediaUri, onToast)
                                                    } else if (item.file != null) {
                                                        openLocalStorageFile(ctx, item.file, onToast)
                                                    } else {
                                                        openSystemFileManagerForDownloads(ctx, null, onToast)
                                                    }
                                                }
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
                                                onClick = {
                                                    if (item.mediaUri != null) {
                                                        openSystemFileManagerForDownloads(ctx, item.mediaUri, onToast)
                                                    } else if (item.file != null) {
                                                        openLocalStorageFile(ctx, item.file, onToast)
                                                    } else {
                                                        openSystemFileManagerForDownloads(ctx, null, onToast)
                                                    }
                                                },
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
            }
        } else if (lockedTargetId == null && onlineDevices.isEmpty()) {
            Surface(shape = RoundedCornerShape(20.dp), color = Color.White, modifier = Modifier.fillMaxWidth()) {
                Column(
                    modifier = Modifier.padding(28.dp),
                    horizontalAlignment = Alignment.CenterHorizontally,
                    verticalArrangement = Arrangement.spacedBy(10.dp)
                ) {
                    Icon(Icons.Rounded.FolderOff, contentDescription = null, tint = FtBrandBlue, modifier = Modifier.size(38.dp))
                    Text("暂无在线设备", color = FtTextPrimary, fontSize = 16.sp, fontWeight = FontWeight.SemiBold)
                    Text("请先在电脑或另一台手机上登录 Qlink，即可高速互传文件", color = FtTextSecondary, fontSize = 12.5.sp)
                }
            }
        } else {
            // Device Selector Chips: click device name to select & browse, click again to deselect
            if (lockedTargetId == null && onlineDevices.isNotEmpty()) {
                Row(
                    modifier = Modifier.fillMaxWidth().horizontalScroll(rememberScrollState()),
                    horizontalArrangement = Arrangement.spacedBy(8.dp)
                ) {
                    onlineDevices.forEach { dev ->
                        val sel = dev.deviceId == activeDeviceId
                        val devMobile = MobileFileAgent.isMobileDevice(dev.osName)
                        Surface(
                            onClick = {
                                focusManager.clearFocus()
                                if (sel) {
                                    loadSeq += 1
                                    selectedTargetId = ""
                                    searchQuery = ""
                                    entries = emptyList()
                                    resolvedPath = ""
                                    remotePermissionNeeded = false
                                    errorMsg = null
                                    loading = false
                                } else {
                                    currentPath = if (devMobile) "" else "DESKTOP"
                                    searchQuery = ""
                                    entries = emptyList()
                                    resolvedPath = ""
                                    remotePermissionNeeded = false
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
                                if (devMobile) {
                                    QlinkIconMobileDevice(tint = if (sel) Color.White else FtBrandBlue, size = 14.dp)
                                } else {
                                    QlinkIconDesktopDevice(tint = if (sel) Color.White else FtBrandBlue, size = 14.dp)
                                }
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
                        QlinkIconDesktopDevice(tint = FtBrandBlue, size = 34.dp)
                        Text("请选择一台在线设备", color = FtTextPrimary, fontSize = 15.5.sp, fontWeight = FontWeight.SemiBold)
                        Text("点击上方电脑或手机名称选中查看文件，再次点击可取消选择", color = FtTextSecondary, fontSize = 12.5.sp)
                    }
                }
            } else {
                // Compact Capsule Search Bar (filter files or jump directly to remote path)
                val looksLikePath = remember(searchQuery, isTargetMobile) { resolveSearchPath(searchQuery) != null }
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
                                    if (isTargetMobile) "搜索文件或输入路径 (如 Download)" else "搜索文件或输入路径 (如 D:\\Work)",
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
                                QlinkIconClose(tint = Color(0x886E6E73), size = 15.dp)
                            }
                        }
                    }
                }

                Spacer(Modifier.height(8.dp))

                // Quick Locations
                val quickLocations = remember(isTargetMobile, isTargetIos) {
                    when {
                        isTargetMobile && isTargetIos -> listOf("根目录" to "")
                        isTargetMobile -> listOf("根目录" to "", "下载" to "Download", "相册" to "DCIM", "文档" to "Documents")
                        else -> listOf("桌面" to "DESKTOP", "下载" to "DOWNLOADS", "文档" to "DOCUMENTS", "磁盘" to "DRIVES")
                    }
                }
                Row(
                    modifier = Modifier.fillMaxWidth().horizontalScroll(rememberScrollState()),
                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    quickLocations.forEach { (title, key) ->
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
                    if (isTargetMobile) {
                        Surface(
                            onClick = {
                                if (busyText == null) {
                                    mkdirDraft = ""
                                    showMkdirDialog = true
                                }
                            },
                            shape = RoundedCornerShape(999.dp),
                            color = Color.White,
                            border = BorderStroke(0.5.dp, Color(0x26007AFF)),
                        ) {
                            Row(
                                modifier = Modifier.padding(horizontal = 10.dp, vertical = 6.dp),
                                verticalAlignment = Alignment.CenterVertically,
                                horizontalArrangement = Arrangement.spacedBy(4.dp),
                            ) {
                                Icon(Icons.Rounded.CreateNewFolder, contentDescription = null, tint = FtBrandBlue, modifier = Modifier.size(14.dp))
                                Text("新建文件夹", color = FtBrandBlue, fontSize = 12.sp, fontWeight = FontWeight.SemiBold)
                            }
                        }
                    }
                }

                if (isTargetMobile && remotePermissionNeeded) {
                    Spacer(Modifier.height(6.dp))
                    Row(
                        modifier = Modifier
                            .fillMaxWidth()
                            .clip(RoundedCornerShape(10.dp))
                            .background(Color(0x1AFF9500))
                            .padding(horizontal = 10.dp, vertical = 6.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(6.dp),
                    ) {
                        Icon(Icons.Rounded.Info, contentDescription = null, tint = Color(0xFFD97706), modifier = Modifier.size(15.dp))
                        Text(
                            "对方手机尚未授予全部文件权限，当前仅显示应用共享目录",
                            color = Color(0xFF92400E),
                            fontSize = 11.5.sp,
                        )
                    }
                }

                Spacer(Modifier.height(8.dp))

                // Breadcrumb & Back
                val canNavigateUpRemote = if (isTargetMobile) {
                    resolvedPath.trim().replace('\\', '/').trim('/').isNotEmpty()
                } else {
                    resolvedPath.isNotBlank() && resolvedPath != "DRIVES"
                }
                val breadcrumbLabel = if (isTargetMobile) {
                    val clean = resolvedPath.trim().replace('\\', '/').trim('/')
                    if (clean.isEmpty()) "/" else "/$clean"
                } else {
                    resolvedPath.ifBlank { activeDeviceName }
                }
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(8.dp)
                ) {
                    Box(
                        modifier = Modifier
                            .size(28.dp)
                            .clip(CircleShape)
                            .background(Color(0x1A007AFF))
                            .clickable(enabled = canNavigateUpRemote) {
                                searchQuery = ""
                                navigateUp()
                            },
                        contentAlignment = Alignment.Center,
                    ) {
                        Icon(
                            Icons.AutoMirrored.Rounded.ArrowBack,
                            contentDescription = "上级",
                            tint = if (canNavigateUpRemote) FtBrandBlue else Color(0x66007AFF),
                            modifier = Modifier.size(15.dp)
                        )
                    }
                    Text(
                        breadcrumbLabel,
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
                                                        val next = joinRemotePath(resolvedPath, entry.name, isTargetMobile)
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
                                            if (entry.isDir) {
                                                QlinkTabFolderIcon(tint = FtBrandBlue, size = 21.dp)
                                            } else {
                                                Icon(
                                                    Icons.Rounded.InsertDriveFile,
                                                    contentDescription = null,
                                                    tint = FtTextSecondary,
                                                    modifier = Modifier.size(22.dp),
                                                )
                                            }
                                            Column(modifier = Modifier.weight(1f)) {
                                                Text(entry.name, color = FtTextPrimary, fontSize = 14.sp, fontWeight = FontWeight.Medium, maxLines = 1, overflow = TextOverflow.Ellipsis)
                                                if (!entry.isDir) {
                                                    Text(formatFileSize(entry.size), color = FtTextSecondary, fontSize = 11.5.sp)
                                                }
                                            }
                                            if (isTargetMobile) {
                                                IconButton(
                                                    onClick = { if (busyText == null) pendingDeleteRemote = entry },
                                                    modifier = Modifier.size(28.dp),
                                                ) {
                                                    QlinkIconTrash(tint = Color(0x99FF3B30), size = 17.dp)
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
                                    if (hasMorePages) {
                                        item(key = "__load_more__") {
                                            LaunchedEffect(nextCursor, loadMoreError) {
                                                if (loadMoreError == null) {
                                                    loadNextPage()
                                                }
                                            }
                                            Box(
                                                modifier = Modifier.fillMaxWidth().padding(vertical = 12.dp),
                                                contentAlignment = Alignment.Center,
                                            ) {
                                                if (loadingMore) {
                                                    Row(
                                                        verticalAlignment = Alignment.CenterVertically,
                                                        horizontalArrangement = Arrangement.spacedBy(8.dp),
                                                    ) {
                                                        CircularProgressIndicator(
                                                            modifier = Modifier.size(16.dp),
                                                            strokeWidth = 2.dp,
                                                            color = FtBrandBlue,
                                                        )
                                                        Text("加载更多文件...", color = FtTextSecondary, fontSize = 12.sp)
                                                    }
                                                } else if (loadMoreError != null) {
                                                    Text(
                                                        text = "${loadMoreError} · 点击重试",
                                                        color = Color(0xFFFF3B30),
                                                        fontSize = 12.sp,
                                                        modifier = Modifier
                                                            .clickable {
                                                                loadMoreError = null
                                                                loadNextPage()
                                                            }
                                                            .padding(horizontal = 12.dp, vertical = 4.dp),
                                                    )
                                                }
                                            }
                                        }
                                    }
                                    if (skippedCount > 0) {
                                        item(key = "__skipped_footnote__") {
                                            Text(
                                                text = "已跳过 $skippedCount 个受保护系统项",
                                                color = FtTextSecondary,
                                                fontSize = 11.5.sp,
                                                modifier = Modifier.fillMaxWidth().padding(horizontal = 16.dp, vertical = 10.dp),
                                            )
                                        }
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

    if (showMkdirDialog) {
        AlertDialog(
            onDismissRequest = { showMkdirDialog = false },
            title = { Text("新建文件夹") },
            text = {
                OutlinedTextField(
                    value = mkdirDraft,
                    onValueChange = { mkdirDraft = it },
                    singleLine = true,
                    placeholder = { Text("输入文件夹名称") },
                    modifier = Modifier.fillMaxWidth(),
                )
            },
            confirmButton = {
                TextButton(
                    onClick = {
                        val name = mkdirDraft.trim()
                        showMkdirDialog = false
                        if (name.isNotEmpty()) createRemoteFolder(name)
                    }
                ) { Text("创建", color = FtBrandBlue) }
            },
            dismissButton = {
                TextButton(onClick = { showMkdirDialog = false }) { Text("取消") }
            },
        )
    }

    pendingDeleteRemote?.let { target ->
        AlertDialog(
            onDismissRequest = { pendingDeleteRemote = null },
            title = { Text("确认删除") },
            text = { Text("确定要删除远端${if (target.isDir) "文件夹" else "文件"}「${target.name}」吗？") },
            confirmButton = {
                TextButton(
                    onClick = {
                        pendingDeleteRemote = null
                        deleteRemoteEntry(target)
                    }
                ) { Text("删除", color = Color(0xFFFF3B30)) }
            },
            dismissButton = {
                TextButton(onClick = { pendingDeleteRemote = null }) { Text("取消") }
            },
        )
    }

    if (showStorageSettingsDialog) {
        AppleModalSheetDialog(
            onDismiss = { showStorageSettingsDialog = false },
            title = "需要存储读写权限",
            subtitle = "存储权限已被系统拒绝，请前往系统设置开启后再浏览或共享手机本地文件。",
            primaryLabel = "前往系统设置",
            onPrimary = {
                showStorageSettingsDialog = false
                permController.openAppDetailsSettings(ctx, remoteController)
            },
            secondaryLabel = "取消",
            onSecondary = { showStorageSettingsDialog = false },
        )
    }
}

internal fun providerLength(ctx: Context, uri: Uri): Long? = runCatching {
    ctx.contentResolver.query(uri, arrayOf(android.provider.OpenableColumns.SIZE), null, null, null)?.use {
        if (it.moveToFirst() && !it.isNull(0)) it.getLong(0).takeIf { size -> size >= 0L } else null
    }
}.getOrNull()

private fun queryDisplayName(context: Context, uri: Uri): String? {
    return runCatching {
        context.contentResolver.query(uri, arrayOf(OpenableColumns.DISPLAY_NAME), null, null, null)?.use { c ->
            if (c.moveToFirst()) c.getString(0) else null
        }
    }.getOrNull()
}

private fun formatFileSize(bytes: Long): String =
    RemoteSessionController.formatTrafficBytes(bytes)

internal data class PublishedDownload(val name: String, val uri: Uri?, val location: String)

internal fun publishFileToPublicDownloads(
    ctx: Context, partFile: File, displayName: String, fallbackDir: File,
): PublishedDownload {
    val safeName = IsolatedTransferFiles.leaf(displayName)
    require(partFile.isFile) { "下载暂存文件不存在" }
    val mime = MimeTypeMap.getSingleton().getMimeTypeFromExtension(safeName.substringAfterLast('.', "").lowercase()) ?: "application/octet-stream"
    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
        val resolver = ctx.contentResolver
        var owned: Uri? = null
        val result = runCatching {
            val values = ContentValues().apply {
                put(MediaStore.Downloads.DISPLAY_NAME, safeName); put(MediaStore.Downloads.MIME_TYPE, mime)
                put(MediaStore.Downloads.RELATIVE_PATH, "${Environment.DIRECTORY_DOWNLOADS}/Qlink")
                put(MediaStore.Downloads.IS_PENDING, 1)
            }
            val row = resolver.insert(MediaStore.Downloads.EXTERNAL_CONTENT_URI, values) ?: error("无法创建下载")
            owned = row
            val expected = partFile.length()
            val out = resolver.openOutputStream(row) ?: error("下载目录不可写")
            val n = out.use { dest -> partFile.inputStream().use { it.copyTo(dest, 64 * 1024) } }
            check(n == expected) { "文件未完整保存" }
            check(resolver.update(row, ContentValues().apply { put(MediaStore.Downloads.IS_PENDING, 0) }, null, null) > 0)
            val actual = runCatching { queryDisplayName(ctx, row) }.getOrNull()?.takeIf { it.isNotBlank() } ?: safeName
            partFile.delete()
            PublishedDownload(actual, row, "Download/Qlink/$actual")
        }
        result.getOrNull()?.let { return it }
        owned?.let { row -> runCatching { resolver.delete(row, null, null) } }
    }
    val dst = IsolatedTransferFiles.publishLegacy(partFile, fallbackDir, safeName)
    val uri = runCatching { FileProvider.getUriForFile(ctx, "${ctx.packageName}.fileprovider", dst) }.getOrNull()
    return PublishedDownload(dst.name, uri, "应用下载/${dst.name}")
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
    legacyDir.listFiles()?.filter { it.isFile && !it.name.endsWith(".qlinkpart") && !it.name.startsWith(".qlink_pull_") }?.forEach { f ->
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

private fun openLocalStorageFile(
    ctx: Context,
    file: File,
    onToast: (String) -> Unit,
) {
    val ext = file.name.substringAfterLast('.', "").lowercase()
    val mime = MimeTypeMap.getSingleton().getMimeTypeFromExtension(ext) ?: "*/*"
    val uri = runCatching {
        FileProvider.getUriForFile(ctx, "${ctx.packageName}.fileprovider", file)
    }.getOrNull()
    if (uri != null) {
        val intent = Intent(Intent.ACTION_VIEW).apply {
            setDataAndType(uri, mime)
            addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION or Intent.FLAG_ACTIVITY_NEW_TASK)
        }
        if (runCatching { ctx.startActivity(intent) }.isSuccess) {
            return
        }
    }
    onToast("未找到可打开 ${file.name} 的应用")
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
