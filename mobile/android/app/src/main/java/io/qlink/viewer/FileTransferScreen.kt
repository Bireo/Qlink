package io.qlink.viewer

import android.content.Context
import android.net.Uri
import android.provider.OpenableColumns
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
    var errorMsg by remember { mutableStateOf<String?>(null) }
    var localFiles by remember { mutableStateOf<List<File>>(emptyList()) }

    val downloadsDir = remember(ctx) {
        File(ctx.getExternalFilesDir(null) ?: ctx.filesDir, "QlinkDownloads").apply { mkdirs() }
    }

    fun refreshLocalFiles() {
        localFiles = downloadsDir.listFiles()?.filter { it.isFile }?.sortedByDescending { it.lastModified() } ?: emptyList()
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

    fun sanitizeBaseName(raw: String): String {
        val base = raw.substringAfterLast('/').substringAfterLast('\\')
            .replace("..", "_")
            .trim()
        return base.ifEmpty { "file_${System.currentTimeMillis()}" }
    }

    fun downloadEntry(entry: RemoteFileEntry) {
        if (activeDeviceId.isBlank()) return
        scope.launch {
            val safeName = sanitizeBaseName(entry.name)
            busyText = "正在下载 $safeName..."
            val remote = joinWinPath(resolvedPath, entry.name)
            val local = File(downloadsDir, safeName)
            val wsUrl = HubAccountClient.httpToWs(hubHttp)
            val res = withContext(Dispatchers.IO) {
                nativeClient.fileDownload(wsUrl, activeDeviceId, remote, local.absolutePath, false)
            }
            res.onSuccess {
                refreshLocalFiles()
                onToast("已下载到 QlinkDownloads/$safeName")
            }.onFailure {
                onToast("下载失败: ${it.message ?: "未知错误"}")
            }
            busyText = null
        }
    }

    val uploadLauncher = rememberLauncherForActivityResult(ActivityResultContracts.OpenDocument()) { uri: Uri? ->
        if (uri == null || activeDeviceId.isBlank()) return@rememberLauncherForActivityResult
        scope.launch {
            val name = sanitizeBaseName(queryDisplayName(ctx, uri) ?: "upload_${System.currentTimeMillis()}")
            busyText = "正在上传 $name..."
            val tmpFile = File(ctx.cacheDir, "up_${System.currentTimeMillis()}_$name")
            val copyOk = withContext(Dispatchers.IO) {
                runCatching {
                    val stream = ctx.contentResolver.openInputStream(uri)
                        ?: throw IllegalStateException("无法打开所选文件")
                    stream.use { input ->
                        tmpFile.outputStream().use { output -> input.copyTo(output) }
                    }
                    true
                }.getOrDefault(false)
            }
            if (!copyOk) {
                tmpFile.delete()
                busyText = null
                onToast("读取本地文件失败")
                return@launch
            }
            val targetDir = if (resolvedPath.isBlank() || resolvedPath == "DRIVES") "DESKTOP" else resolvedPath
            val remoteTarget = joinWinPath(targetDir, name)
            val wsUrl = HubAccountClient.httpToWs(hubHttp)
            val res = withContext(Dispatchers.IO) {
                try {
                    nativeClient.fileUpload(wsUrl, activeDeviceId, tmpFile.absolutePath, remoteTarget, false)
                } finally {
                    tmpFile.delete()
                }
            }
            res.onSuccess {
                onToast("已上传 $name")
                loadDir(currentPath)
            }.onFailure {
                onToast("上传失败: ${it.message ?: "未知错误"}")
            }
            busyText = null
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

        if (busyText != null) {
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

        if (subTab == 1) {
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
                        items(localFiles, key = { it.absolutePath }) { f ->
                            // Req 1: Android native SwipeToDismissBox left-swipe-to-delete
                            val dismissState = rememberSwipeToDismissBoxState(
                                confirmValueChange = { value ->
                                    if (value == SwipeToDismissBoxValue.EndToStart) {
                                        val ok = runCatching { f.delete() }.getOrDefault(false)
                                        if (ok) {
                                            localFiles = localFiles.filterNot { it.absolutePath == f.absolutePath }
                                            onToast("已删除 ${f.name}")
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
                                            .padding(horizontal = 14.dp, vertical = 12.dp),
                                        verticalAlignment = Alignment.CenterVertically,
                                        horizontalArrangement = Arrangement.spacedBy(12.dp)
                                    ) {
                                        Icon(Icons.Rounded.InsertDriveFile, contentDescription = null, tint = FtBrandBlue, modifier = Modifier.size(22.dp))
                                        Column(modifier = Modifier.weight(1f)) {
                                            Text(f.name, color = FtTextPrimary, fontSize = 14.sp, fontWeight = FontWeight.Medium, maxLines = 1, overflow = TextOverflow.Ellipsis)
                                            Text(formatFileSize(f.length()), color = FtTextSecondary, fontSize = 11.5.sp)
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

private fun formatFileSize(bytes: Long): String {
    if (bytes < 1024L) return "$bytes B"
    val kb = bytes / 1024.0
    if (kb < 1024.0) return String.format("%.1f KB", kb)
    val mb = kb / 1024.0
    if (mb < 1024.0) return String.format("%.1f MB", mb)
    return String.format("%.2f GB", mb / 1024.0)
}
