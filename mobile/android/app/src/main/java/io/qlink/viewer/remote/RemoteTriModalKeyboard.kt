package io.qlink.viewer.remote

import android.content.ClipboardManager
import android.content.Context
import android.graphics.Color as AndroidColor
import android.text.InputType
import android.text.Selection
import android.util.TypedValue
import android.view.Gravity
import android.view.KeyEvent
import android.view.inputmethod.BaseInputConnection
import android.view.inputmethod.EditorInfo
import android.view.inputmethod.InputConnection
import android.view.inputmethod.InputConnectionWrapper
import android.view.inputmethod.InputMethodManager
import android.widget.EditText
import androidx.activity.compose.BackHandler
import androidx.compose.animation.AnimatedContent
import androidx.compose.animation.core.Spring
import androidx.compose.animation.core.animateDpAsState
import androidx.compose.animation.core.spring
import androidx.compose.animation.core.tween
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.animation.slideInHorizontally
import androidx.compose.animation.slideOutHorizontally
import androidx.compose.animation.togetherWith
import androidx.compose.foundation.ExperimentalFoundationApi
import androidx.compose.foundation.combinedClickable
import androidx.compose.foundation.pager.HorizontalPager
import androidx.compose.foundation.pager.rememberPagerState
import androidx.compose.ui.viewinterop.AndroidView
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.BasicTextField
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.rounded.*
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.draw.clip
import androidx.compose.ui.focus.FocusRequester
import androidx.compose.ui.focus.focusRequester
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalSoftwareKeyboardController
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import io.qlink.viewer.QlinkIconClipboard
import io.qlink.viewer.QlinkIconClose
import io.qlink.viewer.QlinkNative
import io.qlink.viewer.QlinkRemoteKeyboardIcon
import kotlinx.coroutines.launch
import org.json.JSONArray
import org.json.JSONObject

data class ShortcutTileDef(
    val id: String,
    val topLabel: String,
    val subLabel: String,
    val vks: List<Int>,
    val customName: String? = null,
) {
    val displayTitle: String
        get() {
            val c = customName?.trim().orEmpty()
            return if (c.isNotEmpty()) c else topLabel
        }
    val displaySubtitle: String
        get() {
            val c = customName?.trim().orEmpty()
            return if (c.isNotEmpty()) topLabel else subLabel
        }
}

val DefaultShortcutTiles = listOf(
    ShortcutTileDef("caps", "Caps", "大小写", listOf(0x14)),
    ShortcutTileDef("copy", "Ctrl+C", "复制", listOf(0x11, 0x43)),
    ShortcutTileDef("paste", "Ctrl+V", "粘贴", listOf(0x11, 0x56)),
    ShortcutTileDef("cut", "Ctrl+X", "剪切", listOf(0x11, 0x58)),
    ShortcutTileDef("all", "Ctrl+A", "全选", listOf(0x11, 0x41)),
    ShortcutTileDef("undo", "Ctrl+Z", "撤销", listOf(0x11, 0x5A)),
    ShortcutTileDef("save", "Ctrl+S", "保存", listOf(0x11, 0x53)),
    ShortcutTileDef("alt_tab", "Alt+Tab", "切应用", listOf(0x12, 0x09)),
    ShortcutTileDef("desk", "Win+D", "桌面", listOf(0x5B, 0x44)),
    ShortcutTileDef("task", "Ctrl+Shift+Esc", "任务管理", listOf(0x11, 0x10, 0x1B)),
    ShortcutTileDef("cad", "Ctrl+Alt+Del", "安全菜单", listOf(0x11, 0x12, 0x2E)),
)

private val ExtraShortcutPresets = listOf(
    ShortcutTileDef("find", "Ctrl+F", "查找", listOf(0x11, 0x46)),
    ShortcutTileDef("redo", "Ctrl+Y", "重做", listOf(0x11, 0x59)),
    ShortcutTileDef("close_w", "Alt+F4", "关闭窗口", listOf(0x12, 0x73)),
    ShortcutTileDef("run", "Win+R", "运行", listOf(0x5B, 0x52)),
    ShortcutTileDef("exp", "Win+E", "资源管理", listOf(0x5B, 0x45)),
    ShortcutTileDef("snip", "Win+Shift+S", "截图", listOf(0x5B, 0x10, 0x53)),
)

private const val PREF_CUSTOM_SHORTCUTS_KEY = "custom_shortcuts_v1"
private const val PREF_CUSTOM_SHORTCUTS_EDITED_KEY = "custom_shortcuts_edited_v2"

private fun loadPersistedShortcuts(context: Context): List<ShortcutTileDef> {
    val sp = context.getSharedPreferences("qlink_remote_prefs", Context.MODE_PRIVATE)
    val wasEdited = sp.getBoolean(PREF_CUSTOM_SHORTCUTS_EDITED_KEY, false)
    val raw = sp.getString(PREF_CUSTOM_SHORTCUTS_KEY, null)?.trim().orEmpty()
    if (raw.isEmpty()) return DefaultShortcutTiles
    return runCatching {
        val arr = JSONArray(raw)
        val out = mutableListOf<ShortcutTileDef>()
        for (i in 0 until arr.length()) {
            val o = arr.getJSONObject(i)
            val vkArr = o.getJSONArray("vks")
            val vks = List(vkArr.length()) { vkArr.getInt(it) }.take(4)
            if (vks.isNotEmpty()) {
                val cName = o.optString("customName", "").trim().ifEmpty { null }
                out.add(
                    ShortcutTileDef(
                        id = o.optString("id", "sc_$i"),
                        topLabel = o.optString("topLabel", ""),
                        subLabel = o.optString("subLabel", "自定义"),
                        vks = vks,
                        customName = cName,
                    )
                )
            }
        }
        if (out.isEmpty() && !wasEdited) DefaultShortcutTiles else out
    }.getOrDefault(DefaultShortcutTiles)
}

private fun savePersistedShortcuts(context: Context, list: List<ShortcutTileDef>) {
    val arr = JSONArray()
    list.forEach { t ->
        val obj = JSONObject()
        obj.put("id", t.id)
        obj.put("topLabel", t.topLabel)
        obj.put("subLabel", t.subLabel)
        if (!t.customName.isNullOrBlank()) {
            obj.put("customName", t.customName)
        }
        val vkArr = JSONArray()
        t.vks.take(4).forEach { vkArr.put(it) }
        obj.put("vks", vkArr)
        arr.put(obj)
    }
    context.getSharedPreferences("qlink_remote_prefs", Context.MODE_PRIVATE)
        .edit()
        .putBoolean(PREF_CUSTOM_SHORTCUTS_EDITED_KEY, true)
        .putString(PREF_CUSTOM_SHORTCUTS_KEY, arr.toString())
        .apply()
}

private fun isModifierVk(vk: Int): Boolean = vk == 0x11 || vk == 0x10 || vk == 0x12 || vk == 0x5B

private fun orderedChordVks(vks: List<Int>): List<Int> =
    vks.filter(::isModifierVk) + vks.filterNot(::isModifierVk)

/**
 * Compact Flat Tri-Modal Keyboard Panel:
 * - Enforces `viewOnly` guard
 * - One-shot sticky modifiers (`Ctrl/Shift/Alt/Win`) by default + optional lock mode (`锁定`)
 * - Shifted keycap labels (`!@#$%^&*()` & `_+{}|:"<>?~`)
 * - Clipboard paste + custom shortcut presets + `imePadding()`
 */
@OptIn(ExperimentalFoundationApi::class)
@Composable
fun TriModalKeyboardPanel(
    controller: RemoteSessionController,
    onClose: () -> Unit,
    onActiveTabChanged: (Int) -> Unit = {},
    onInteraction: () -> Unit = {},
    modifier: Modifier = Modifier,
) {
    val context = LocalContext.current
    val scope = rememberCoroutineScope()
    var activeTab by remember { mutableIntStateOf(0) } // 0=输入法 1=快捷键 2=电脑键盘
    var composingPreview by remember { mutableStateOf("") }
    var sentinelRef by remember { mutableStateOf<SentinelImeEditText?>(null) }
    LaunchedEffect(activeTab) {
        controller.keyboardActiveTab = activeTab
        if (activeTab != 0) sentinelRef?.clearFocus()
        onActiveTabChanged(activeTab)
    }
    var editingShortcuts by remember { mutableStateOf(false) }
    var showAddShortcut by remember { mutableStateOf(false) }
    val shortcuts = remember { mutableStateListOf<ShortcutTileDef>().apply { addAll(loadPersistedShortcuts(context)) } }
    var customPickMode by remember { mutableStateOf(false) }
    val pickedKeys = remember { mutableStateListOf<Pair<String, Int>>() }
    var customShortcutName by remember { mutableStateOf("") }
    var renamingTile by remember { mutableStateOf<ShortcutTileDef?>(null) }
    var renameDraft by remember { mutableStateOf("") }
    var showSaveCustomDialog by remember { mutableStateOf(false) }

    var lockModifiers by remember { mutableStateOf(false) }
    var fnPage by remember { mutableStateOf(false) }
    var ctrlHeld by remember { mutableStateOf(false) }
    var shiftHeld by remember { mutableStateOf(false) }
    var altHeld by remember { mutableStateOf(false) }
    var winHeld by remember { mutableStateOf(false) }

    fun ensureControllable(): Boolean = !controller.viewOnly && controller.showKeyboard && !controller.isPipMode

    fun releaseStickyModifiers() {
        if (ctrlHeld) { controller.nativeClient.sendKey(0x11, 0, false); ctrlHeld = false }
        if (shiftHeld) { controller.nativeClient.sendKey(0x10, 0, false); shiftHeld = false }
        if (altHeld) { controller.nativeClient.sendKey(0x12, 0, false); altHeld = false }
        if (winHeld) { controller.nativeClient.sendKey(0x5B, 0, false); winHeld = false }
    }

    fun pasteLocalText() {
        if (!ensureControllable()) return
        onInteraction()
        val cm = context.getSystemService(Context.CLIPBOARD_SERVICE) as? ClipboardManager
        var oversize = false
        val text = cm?.readClipboardText(context, onOversize = { oversize = true })
        if (oversize) {
            controller.inlineToast = "文字超过 128 KB，请分段粘贴"
            return
        }
        if (text.isNullOrEmpty()) {
            controller.inlineToast = "剪贴板没有可用文字，请检查粘贴权限"
            return
        }
        releaseStickyModifiers()
        controller.inlineToast = when (controller.nativeClient.sendText(text)) {
            1 -> "已发送剪贴板文字"
            -1 -> "文字超过 128 KB，请分段粘贴"
            else -> "文字未发送，请检查连接后重试"
        }
    }
    fun toggleModifier(vk: Int, currentlyHeld: Boolean, setHeld: (Boolean) -> Unit) {
        if (!ensureControllable()) return
        onInteraction()
        val next = !currentlyHeld
        setHeld(next)
        controller.nativeClient.sendKey(vk, 0, next)
    }

    fun togglePickedKey(label: String, vk: Int) {
        val existingIdx = pickedKeys.indexOfFirst { it.second == vk }
        if (existingIdx >= 0) {
            pickedKeys.removeAt(existingIdx)
        } else if (pickedKeys.size < 4) {
            pickedKeys.add(label to vk)
        }
    }

    fun pickedBadge(vk: Int): Int? {
        if (!customPickMode) return null
        val idx = pickedKeys.indexOfFirst { it.second == vk }
        return if (idx >= 0) idx + 1 else null
    }

    fun savePickedCustomShortcut(): Int {
        if (pickedKeys.isEmpty()) return 0
        val ordered = pickedKeys.filter { isModifierVk(it.second) } + pickedKeys.filterNot { isModifierVk(it.second) }
        val comboLabel = ordered.joinToString("+") { it.first }
        val trimmed = customShortcutName.trim()
        val customDisplay = trimmed.take(10).ifEmpty { null }
        val tile = ShortcutTileDef(
            id = "custom_${System.currentTimeMillis()}",
            topLabel = comboLabel,
            subLabel = customDisplay ?: "自定义",
            vks = ordered.map { it.second },
            customName = customDisplay,
        )
        shortcuts.add(tile)
        savePersistedShortcuts(context, shortcuts.toList())
        val perPage = if (controller.isLandscape) 18 else 12
        val targetPage = ((shortcuts.size - 1).coerceAtLeast(0)) / perPage
        pickedKeys.clear()
        customShortcutName = ""
        customPickMode = false
        editingShortcuts = false
        activeTab = 1
        return targetPage
    }

    fun commitRename() {
        val target = renamingTile ?: return
        val idx = shortcuts.indexOfFirst { it.id == target.id }
        if (idx >= 0) {
            val trimmed = renameDraft.trim().take(10).ifEmpty { null }
            shortcuts[idx] = shortcuts[idx].copy(customName = trimmed)
            savePersistedShortcuts(context, shortcuts.toList())
        }
        renamingTile = null
        renameDraft = ""
    }

    fun executeShortcutTile(tile: ShortcutTileDef) {
        if (!ensureControllable()) return
        onInteraction()
        val vkSet = tile.vks.toSet()
        if (vkSet == setOf(0x11, 0x12, 0x2E)) {
            controller.nativeClient.sendHostCommand(QlinkNative.HOST_ACTION_QUALITY, true, "sys:cad")
            return
        }
        val ordered = orderedChordVks(tile.vks)
        if (ordered.isEmpty()) return
        val transient = ordered.filterNot { vk ->
            (vk == 0x11 && ctrlHeld) || (vk == 0x10 && shiftHeld) ||
                (vk == 0x12 && altHeld) || (vk == 0x5B && winHeld)
        }
        controller.sendChord(*transient.toIntArray())
    }

    fun tapPcKey(vk: Int) {
        if (!ensureControllable()) return
        onInteraction()
        controller.nativeClient.sendKey(vk, 0, true)
        controller.nativeClient.sendKey(vk, 0, false)
        if (!lockModifiers && (ctrlHeld || shiftHeld || altHeld || winHeld)) {
            releaseStickyModifiers()
        }
    }

    fun handlePcKeyTap(label: String, vk: Int) {
        if (customPickMode) {
            togglePickedKey(if (label == "⌫") "Back" else label, vk)
        } else {
            tapPcKey(vk)
        }
    }

    BackHandler {
        releaseStickyModifiers()
        onClose()
    }

    LaunchedEffect(controller.inputEpoch, controller.showKeyboard) {
        releaseStickyModifiers()
        if (!controller.showKeyboard) {
            sentinelRef?.clearFocus()
            controller.keyboardLocalDialogOpen = false
        }
    }
    LaunchedEffect(renamingTile, showSaveCustomDialog) {
        controller.keyboardLocalDialogOpen = (renamingTile != null || showSaveCustomDialog)
    }
    DisposableEffect(Unit) {
        onDispose {
            releaseStickyModifiers()
            controller.keyboardLocalDialogOpen = false
        }
    }

    if (activeTab == 0) {
        // Android IME Dock: hidden 1dp SentinelImeEditText with full Chinese Pinyin/swipe support,
        // live local composing preview chip, and explicit "唤起输入法 / 快捷键 / 电脑键盘 / 收起" bar.
        val isLand = controller.isLandscape
        val kbCtrl = LocalSoftwareKeyboardController.current
        val pillH = if (isLand) 26.dp else 30.dp

        fun showSystemIme() {
            val v = sentinelRef ?: return
            v.post {
                if (!ensureControllable() || activeTab != 0 || sentinelRef !== v || !v.isAttachedToWindow) return@post
                v.requestFocus()
                val imm = context.getSystemService(Context.INPUT_METHOD_SERVICE) as? InputMethodManager
                if (imm?.showSoftInput(v, InputMethodManager.SHOW_IMPLICIT) != true) kbCtrl?.show()
            }
        }

        Column(
            modifier = modifier
                .fillMaxWidth()
                .windowInsetsPadding(WindowInsets.ime.union(WindowInsets.navigationBars))
                .padding(horizontal = if (isLand) 8.dp else 6.dp, vertical = if (isLand) 2.dp else 4.dp),
            horizontalAlignment = Alignment.End,
            verticalArrangement = Arrangement.spacedBy(if (isLand) 0.dp else 4.dp),
        ) {
            // Fixed-slot preview container so AndroidView's tree position NEVER shifts when composing starts/stops;
            // in landscape, collapse completely when empty to maximize visible remote desktop height!
            Box(
                modifier = Modifier.fillMaxWidth(),
                contentAlignment = Alignment.CenterStart,
            ) {
                if (composingPreview.isNotEmpty() && !isLand) {
                    Surface(
                        color = Color(0xEC161B26),
                        shape = RoundedCornerShape(10.dp),
                        border = BorderStroke(0.8.dp, RemoteColors.PrimaryBlue.copy(alpha = 0.75f)),
                        shadowElevation = 6.dp,
                    ) {
                        Row(
                            modifier = Modifier.padding(horizontal = 10.dp, vertical = 4.dp),
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.spacedBy(6.dp),
                        ) {
                            Box(
                                modifier = Modifier
                                    .size(6.dp)
                                    .clip(CircleShape)
                                    .background(RemoteColors.PrimaryBlue),
                            )
                            Text(
                                text = composingPreview,
                                color = Color.White,
                                fontSize = 12.5.sp,
                                fontWeight = FontWeight.Medium,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis,
                            )
                        }
                    }
                }
            }

            Box(
                modifier = Modifier.fillMaxWidth(),
                contentAlignment = Alignment.CenterEnd,
            ) {
                AndroidView(
                    factory = { ctx ->
                        SentinelImeEditText(
                            context = ctx,
                            hintText = "",
                            textSizeSp = 12f,
                            onCommitText = { text ->
                                if (ensureControllable() && text.isNotEmpty()) {
                                    onInteraction()
                                    when (controller.nativeClient.sendText(text)) {
                                        -1 -> controller.inlineToast = "文字超过 128 KB，请分段粘贴"
                                        0 -> controller.inlineToast = "文字未发送，请检查连接"
                                        else -> Unit
                                    }
                                }
                            },
                            onComposingTextChanged = { comp ->
                                composingPreview = comp
                            },
                            onBackspace = { tapPcKey(0x08) },
                            onEnter = { tapPcKey(0x0D) },
                        ).apply {
                            alpha = 0.01f
                            sentinelRef = this
                            showSystemIme()
                        }
                    },
                    onRelease = { old ->
                        old.clearFocus()
                        if (sentinelRef === old) sentinelRef = null
                    },
                    // Valid non-zero frame so OEM Android IMEs & Voice Dictation never reject focus
                    modifier = Modifier.size(48.dp, if (isLand) 24.dp else 30.dp),
                )
                Surface(
                    color = RemoteColors.DrawerBg.copy(alpha = 0.90f),
                    shape = CircleShape,
                    border = BorderStroke(0.7.dp, RemoteColors.Divider),
                    shadowElevation = 6.dp,
                ) {
                    Row(
                        modifier = Modifier
                            .horizontalScroll(rememberScrollState())
                            .padding(horizontal = if (isLand) 5.dp else 6.dp, vertical = if (isLand) 2.dp else 3.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(4.dp),
                    ) {
                        if (isLand && composingPreview.isNotEmpty()) {
                            Text(
                                text = composingPreview,
                                color = RemoteColors.PrimaryBlue,
                                fontSize = 11.sp,
                                fontWeight = FontWeight.Medium,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis,
                                modifier = Modifier.widthIn(max = 120.dp).padding(horizontal = 4.dp),
                            )
                        }
                        Surface(
                            onClick = { onInteraction(); showSystemIme() },
                            shape = CircleShape,
                            color = RemoteColors.PrimaryBlue.copy(alpha = 0.24f),
                            modifier = Modifier.height(pillH),
                        ) {
                            Row(
                                modifier = Modifier.padding(horizontal = 9.dp),
                                verticalAlignment = Alignment.CenterVertically,
                                horizontalArrangement = Arrangement.spacedBy(4.dp),
                            ) {
                                QlinkRemoteKeyboardIcon(tint = RemoteColors.PrimaryBlue, size = 13.dp)
                                Text("唤起输入法", color = Color.White, fontSize = 11.sp, fontWeight = FontWeight.SemiBold, maxLines = 1)
                            }
                        }
                        Surface(
                            onClick = ::pasteLocalText,
                            shape = CircleShape,
                            color = Color.White.copy(alpha = 0.10f),
                            modifier = Modifier.size(pillH).semantics { contentDescription = "粘贴本机剪贴板文字" },
                        ) {
                            Box(contentAlignment = Alignment.Center) {
                                QlinkIconClipboard(tint = Color.White, size = 17.dp)
                            }
                        }
                        Surface(
                            onClick = { tapPcKey(0x1B) },
                            shape = CircleShape,
                            color = Color.White.copy(alpha = 0.10f),
                            modifier = Modifier.height(pillH),
                        ) {
                            Box(contentAlignment = Alignment.Center, modifier = Modifier.padding(horizontal = 8.dp)) {
                                Text("Esc", color = Color.White, fontSize = 11.sp, fontWeight = FontWeight.SemiBold, maxLines = 1)
                            }
                        }
                        Surface(
                            onClick = {
                                onInteraction()
                                composingPreview = ""
                                sentinelRef?.clearFocus()
                                kbCtrl?.hide()
                                activeTab = 1
                            },
                            shape = CircleShape,
                            color = Color.White.copy(alpha = 0.10f),
                            modifier = Modifier.height(pillH),
                        ) {
                            Box(contentAlignment = Alignment.Center, modifier = Modifier.padding(horizontal = 8.dp)) {
                                Text("快捷键", color = Color.White, fontSize = 11.sp, fontWeight = FontWeight.Medium, maxLines = 1)
                            }
                        }
                        Surface(
                            onClick = {
                                onInteraction()
                                composingPreview = ""
                                sentinelRef?.clearFocus()
                                kbCtrl?.hide()
                                activeTab = 2
                            },
                            shape = CircleShape,
                            color = Color.White.copy(alpha = 0.10f),
                            modifier = Modifier.height(pillH),
                        ) {
                            Box(contentAlignment = Alignment.Center, modifier = Modifier.padding(horizontal = 8.dp)) {
                                Text("电脑键盘", color = Color.White, fontSize = 11.sp, fontWeight = FontWeight.Medium, maxLines = 1)
                            }
                        }
                        Surface(
                            onClick = {
                                onInteraction()
                                composingPreview = ""
                                kbCtrl?.hide()
                                releaseStickyModifiers()
                                onClose()
                            },
                            shape = CircleShape,
                            color = Color.White.copy(alpha = 0.12f),
                            modifier = Modifier.height(pillH),
                        ) {
                            Row(
                                modifier = Modifier.padding(horizontal = 8.dp),
                                verticalAlignment = Alignment.CenterVertically,
                                horizontalArrangement = Arrangement.spacedBy(2.dp),
                            ) {
                                Icon(Icons.Rounded.KeyboardArrowDown, contentDescription = "收起", tint = Color.White, modifier = Modifier.size(14.dp))
                                Text("收起", color = Color.White, fontSize = 11.sp, fontWeight = FontWeight.Medium, maxLines = 1)
                            }
                        }
                    }
                }
            }
        }
        return
    }

    val isLand = controller.isLandscape
    val fixedHeaderH = if (isLand) 34.dp else 38.dp
    val fixedBodyH = if (isLand) 174.dp else 184.dp
    val perPage = if (isLand) 18 else 12
    val shortcutPages = remember(shortcuts.toList(), perPage) {
        if (shortcuts.isEmpty()) listOf(emptyList()) else shortcuts.chunked(perPage)
    }
    val pagerState = rememberPagerState(initialPage = 0, pageCount = { shortcutPages.size.coerceAtLeast(1) })

    if (renamingTile != null) {
        AlertDialog(
            onDismissRequest = { renamingTile = null },
            containerColor = RemoteColors.DrawerBg,
            titleContentColor = Color.White,
            textContentColor = Color(0xCCFFFFFF),
            title = { Text("重命名快捷键", fontSize = 15.sp, fontWeight = FontWeight.SemiBold) },
            text = {
                OutlinedTextField(
                    value = renameDraft,
                    onValueChange = { if (it.length <= 10) renameDraft = it },
                    placeholder = { Text("留空恢复默认", color = Color(0x66FFFFFF), fontSize = 12.sp) },
                    singleLine = true,
                    textStyle = TextStyle(color = Color.White, fontSize = 13.sp),
                )
            },
            confirmButton = {
                TextButton(onClick = { commitRename() }) {
                    Text("保存", color = RemoteColors.PrimaryBlue, fontWeight = FontWeight.SemiBold)
                }
            },
            dismissButton = {
                TextButton(onClick = { renamingTile = null }) {
                    Text("取消", color = Color(0xBBFFFFFF))
                }
            },
        )
    }

    if (showSaveCustomDialog) {
        AlertDialog(
            onDismissRequest = { showSaveCustomDialog = false },
            containerColor = RemoteColors.DrawerBg,
            titleContentColor = Color.White,
            textContentColor = Color(0xCCFFFFFF),
            title = { Text("命名快捷键", fontSize = 15.sp, fontWeight = FontWeight.SemiBold) },
            text = {
                OutlinedTextField(
                    value = customShortcutName,
                    onValueChange = { if (it.length <= 10) customShortcutName = it },
                    placeholder = { Text("自定义名称（可选）", color = Color(0x66FFFFFF), fontSize = 12.sp) },
                    singleLine = true,
                    textStyle = TextStyle(color = Color.White, fontSize = 13.sp),
                )
            },
            confirmButton = {
                TextButton(onClick = {
                    showSaveCustomDialog = false
                    val targetPage = savePickedCustomShortcut()
                    scope.launch { pagerState.animateScrollToPage(targetPage.coerceIn(0, (shortcutPages.size - 1).coerceAtLeast(0))) }
                }) {
                    Text("保存", color = RemoteColors.PrimaryBlue, fontWeight = FontWeight.SemiBold)
                }
            },
            dismissButton = {
                TextButton(onClick = { showSaveCustomDialog = false }) {
                    Text("取消", color = Color(0xBBFFFFFF))
                }
            },
        )
    }

    Box(
        modifier = modifier
            .fillMaxWidth()
            .windowInsetsPadding(WindowInsets.navigationBars)
            .padding(horizontal = if (isLand) 14.dp else 6.dp, vertical = 2.dp),
        contentAlignment = Alignment.BottomCenter,
    ) {
        Surface(
            modifier = Modifier
                .widthIn(max = if (isLand) 680.dp else 900.dp)
                .fillMaxWidth(),
            color = RemoteColors.DrawerBg,
            shape = RoundedCornerShape(16.dp),
            border = BorderStroke(0.6.dp, RemoteColors.Divider),
        ) {
            Column(modifier = Modifier.fillMaxWidth()) {
            // Unified Fixed Header: Morphs cleanly in-place into compact 1-4 key picker bar (0dp height jump!)
            if (customPickMode && activeTab == 2) {
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .height(fixedHeaderH)
                        .background(RemoteColors.RailBg)
                        .padding(horizontal = 10.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(6.dp),
                ) {
                    Text(
                        "${pickedKeys.size}/4",
                        color = RemoteColors.PrimaryBlue,
                        fontSize = 11.sp,
                        fontWeight = FontWeight.Bold,
                    )
                    Row(
                        modifier = Modifier.weight(1f).horizontalScroll(rememberScrollState()),
                        horizontalArrangement = Arrangement.spacedBy(4.dp),
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        if (pickedKeys.isEmpty()) {
                            Text("点选按键", color = Color(0x80FFFFFF), fontSize = 11.sp)
                        } else {
                            pickedKeys.forEachIndexed { idx, (lbl, vk) ->
                                Surface(
                                    onClick = { pickedKeys.removeAll { it.second == vk } },
                                    shape = CircleShape,
                                    color = RemoteColors.PrimaryBlue,
                                ) {
                                    Row(
                                        modifier = Modifier.padding(horizontal = 7.dp, vertical = 2.5.dp),
                                        verticalAlignment = Alignment.CenterVertically,
                                        horizontalArrangement = Arrangement.spacedBy(2.5.dp),
                                    ) {
                                        Text("${idx + 1}.$lbl", color = Color.White, fontSize = 10.sp, fontWeight = FontWeight.SemiBold)
                                        Icon(Icons.Rounded.Close, contentDescription = null, tint = Color.White, modifier = Modifier.size(10.dp))
                                    }
                                }
                            }
                        }
                    }
                    Surface(
                        onClick = {
                            pickedKeys.clear()
                            customShortcutName = ""
                            customPickMode = false
                            activeTab = 1
                        },
                        shape = CircleShape,
                        color = RemoteColors.CardSurface,
                        modifier = Modifier.height(24.dp),
                    ) {
                        Box(contentAlignment = Alignment.Center, modifier = Modifier.padding(horizontal = 9.dp)) {
                            Text("取消", color = Color(0xCCFFFFFF), fontSize = 11.sp)
                        }
                    }
                    Surface(
                        onClick = {
                            if (pickedKeys.isNotEmpty()) {
                                customShortcutName = ""
                                showSaveCustomDialog = true
                            }
                        },
                        shape = CircleShape,
                        color = if (pickedKeys.isEmpty()) RemoteColors.CardSurfaceAlt.copy(alpha = 0.55f) else RemoteColors.PrimaryBlue,
                        modifier = Modifier.height(24.dp),
                    ) {
                        Box(contentAlignment = Alignment.Center, modifier = Modifier.padding(horizontal = 10.dp)) {
                            Text("保存", color = Color.White, fontSize = 11.sp, fontWeight = FontWeight.SemiBold)
                        }
                    }
                }
            } else {
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .height(fixedHeaderH)
                        .background(RemoteColors.RailBg)
                        .padding(horizontal = 10.dp),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    val tabs = listOf("输入法", "快捷键", "电脑键盘")
                    tabs.forEachIndexed { idx, label ->
                        val sel = activeTab == idx
                        Box(
                            modifier = Modifier
                                .weight(1f)
                                .fillMaxHeight()
                                .clickable {
                                    releaseStickyModifiers()
                                    customPickMode = false
                                    activeTab = idx
                                },
                            contentAlignment = Alignment.Center,
                        ) {
                            Text(
                                text = label,
                                color = if (sel) RemoteColors.PrimaryBlue else Color(0xCCFFFFFF),
                                fontSize = 12.5.sp,
                                fontWeight = if (sel) FontWeight.SemiBold else FontWeight.Medium,
                            )
                            if (sel) {
                                Box(
                                    modifier = Modifier
                                        .align(Alignment.BottomCenter)
                                        .width(28.dp)
                                        .height(2.dp)
                                        .clip(CircleShape)
                                        .background(RemoteColors.PrimaryBlue),
                                )
                            }
                        }
                    }

                    Surface(
                        onClick = ::pasteLocalText,
                        shape = CircleShape,
                        color = RemoteColors.CardSurfaceAlt,
                        modifier = Modifier.padding(end = 6.dp).height(24.dp),
                    ) {
                        Row(
                            modifier = Modifier.padding(horizontal = 7.dp),
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.spacedBy(3.dp),
                        ) {
                            QlinkIconClipboard(tint = Color.White, size = 14.dp)
                            Text("粘贴", color = Color.White, fontSize = 11.sp, fontWeight = FontWeight.Medium)
                        }
                    }

                    Surface(
                        onClick = {
                            releaseStickyModifiers()
                            onClose()
                        },
                        shape = CircleShape,
                        color = RemoteColors.CardSurfaceAlt,
                        modifier = Modifier.size(26.dp),
                    ) {
                        Box(contentAlignment = Alignment.Center) {
                            Icon(
                                Icons.Rounded.KeyboardArrowDown,
                                contentDescription = "关闭键盘",
                                tint = Color.White,
                                modifier = Modifier.size(16.dp),
                            )
                        }
                    }
                }
            }

            AnimatedContent(
                targetState = activeTab,
                transitionSpec = {
                    if (targetState > initialState) {
                        (slideInHorizontally(tween(200)) { it / 5 } + fadeIn(tween(180))) togetherWith
                            (slideOutHorizontally(tween(160)) { -it / 6 } + fadeOut(tween(140)))
                    } else {
                        (slideInHorizontally(tween(200)) { -it / 5 } + fadeIn(tween(180))) togetherWith
                            (slideOutHorizontally(tween(160)) { it / 6 } + fadeOut(tween(140)))
                    }
                },
                modifier = Modifier.fillMaxWidth().height(fixedBodyH),
                label = "kb_tab_body",
            ) { tab ->
            when (tab) {
                1 -> {
                    val colCount = if (isLand) 6 else 4
                    val tileH = if (isLand) 38.dp else 41.dp
                    Column(
                        modifier = Modifier.fillMaxSize().padding(horizontal = 8.dp, vertical = 6.dp),
                        verticalArrangement = Arrangement.spacedBy(5.dp),
                    ) {
                        Row(
                            modifier = Modifier.fillMaxWidth(),
                            horizontalArrangement = Arrangement.spacedBy(6.dp),
                            verticalAlignment = Alignment.CenterVertically,
                        ) {
                            Surface(
                                onClick = {
                                    editingShortcuts = !editingShortcuts
                                    if (!editingShortcuts) showAddShortcut = false
                                },
                                shape = CircleShape,
                                color = RemoteColors.CardSurface,
                                modifier = Modifier.height(24.dp),
                            ) {
                                Row(
                                    modifier = Modifier.padding(horizontal = 9.dp),
                                    verticalAlignment = Alignment.CenterVertically,
                                    horizontalArrangement = Arrangement.spacedBy(3.5.dp),
                                ) {
                                    Icon(
                                        if (editingShortcuts) Icons.Rounded.Check else Icons.Rounded.Edit,
                                        contentDescription = "管理",
                                        tint = RemoteColors.PrimaryBlue,
                                        modifier = Modifier.size(12.dp),
                                    )
                                    Text(
                                        if (editingShortcuts) "完成" else "管理",
                                        color = RemoteColors.PrimaryBlue,
                                        fontSize = 11.sp,
                                        fontWeight = FontWeight.Medium,
                                    )
                                }
                            }

                            Surface(
                                onClick = {
                                    releaseStickyModifiers()
                                    pickedKeys.clear()
                                    customShortcutName = ""
                                    customPickMode = true
                                    editingShortcuts = false
                                    showAddShortcut = false
                                    activeTab = 2
                                },
                                shape = CircleShape,
                                color = RemoteColors.PrimaryBlue,
                                modifier = Modifier.height(24.dp),
                            ) {
                                Row(
                                    modifier = Modifier.padding(horizontal = 10.dp),
                                    verticalAlignment = Alignment.CenterVertically,
                                    horizontalArrangement = Arrangement.spacedBy(3.5.dp),
                                ) {
                                    Icon(
                                        Icons.Rounded.Add,
                                        contentDescription = null,
                                        tint = Color.White,
                                        modifier = Modifier.size(13.dp),
                                    )
                                    Text(
                                        "新建",
                                        color = Color.White,
                                        fontSize = 11.sp,
                                        fontWeight = FontWeight.SemiBold,
                                    )
                                }
                            }

                            if (editingShortcuts) {
                                Surface(
                                    onClick = { showAddShortcut = !showAddShortcut },
                                    shape = CircleShape,
                                    color = RemoteColors.CardSurfaceAlt,
                                    modifier = Modifier.height(24.dp),
                                ) {
                                    Box(contentAlignment = Alignment.Center, modifier = Modifier.padding(horizontal = 8.dp)) {
                                        Text(if (showAddShortcut) "返回" else "预设", color = Color.White, fontSize = 10.5.sp, fontWeight = FontWeight.Medium)
                                    }
                                }
                                if (shortcuts.toList() != DefaultShortcutTiles) {
                                    Surface(
                                        onClick = {
                                            shortcuts.clear()
                                            shortcuts.addAll(DefaultShortcutTiles)
                                            savePersistedShortcuts(context, shortcuts.toList())
                                            scope.launch { pagerState.animateScrollToPage(0) }
                                        },
                                        shape = CircleShape,
                                        color = RemoteColors.CardSurface,
                                        modifier = Modifier.height(24.dp),
                                    ) {
                                        Box(contentAlignment = Alignment.Center, modifier = Modifier.padding(horizontal = 8.dp)) {
                                            Text("重置", color = Color(0xDDFFFFFF), fontSize = 10.5.sp, fontWeight = FontWeight.Medium)
                                        }
                                    }
                                }
                            }

                            Spacer(Modifier.weight(1f))

                            if (shortcutPages.size > 1 && !showAddShortcut) {
                                Row(
                                    horizontalArrangement = Arrangement.spacedBy(4.dp),
                                    verticalAlignment = Alignment.CenterVertically,
                                ) {
                                    repeat(shortcutPages.size) { pIdx ->
                                        val isCur = pagerState.currentPage == pIdx
                                        val dotW by animateDpAsState(
                                            targetValue = if (isCur) 14.dp else 5.dp,
                                            animationSpec = spring(dampingRatio = 0.82f, stiffness = Spring.StiffnessMedium),
                                            label = "sc_page_dot",
                                        )
                                        Box(
                                            modifier = Modifier
                                                .width(dotW)
                                                .height(5.dp)
                                                .clip(CircleShape)
                                                .background(if (isCur) RemoteColors.PrimaryBlue else Color(0x48FFFFFF))
                                                .clickable { scope.launch { pagerState.animateScrollToPage(pIdx) } },
                                        )
                                    }
                                }
                            }
                        }

                        if (editingShortcuts && showAddShortcut) {
                            val avail = ExtraShortcutPresets.filter { p -> shortcuts.none { it.id == p.id } }
                            if (avail.isEmpty()) {
                                Box(Modifier.fillMaxSize(), contentAlignment = Alignment.Center) {
                                    Text("已添加全部常用预设", color = Color(0x88FFFFFF), fontSize = 11.5.sp)
                                }
                            } else {
                                Column(
                                    modifier = Modifier.fillMaxSize(),
                                    verticalArrangement = Arrangement.spacedBy(5.dp),
                                ) {
                                    avail.chunked(colCount).forEach { rowPresets ->
                                        Row(modifier = Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.spacedBy(5.dp)) {
                                            rowPresets.forEach { preset ->
                                                Surface(
                                                    onClick = {
                                                        shortcuts.add(preset)
                                                        savePersistedShortcuts(context, shortcuts.toList())
                                                    },
                                                    shape = RoundedCornerShape(8.dp),
                                                    color = RemoteColors.CardSurfaceAlt,
                                                    modifier = Modifier.weight(1f).height(tileH),
                                                ) {
                                                    Column(
                                                        modifier = Modifier.fillMaxSize().padding(horizontal = 3.dp),
                                                        horizontalAlignment = Alignment.CenterHorizontally,
                                                        verticalArrangement = Arrangement.Center,
                                                    ) {
                                                        Text("+ ${preset.subLabel}", color = Color.White, fontSize = 10.sp, fontWeight = FontWeight.SemiBold, maxLines = 1)
                                                        Text(preset.topLabel, color = Color(0xAAFFFFFF), fontSize = 8.5.sp, maxLines = 1)
                                                    }
                                                }
                                            }
                                            repeat(colCount - rowPresets.size) { Spacer(Modifier.weight(1f)) }
                                        }
                                    }
                                }
                            }
                        } else {
                            HorizontalPager(
                                state = pagerState,
                                modifier = Modifier.fillMaxSize(),
                            ) { pageIdx ->
                                val pageTiles = shortcutPages.getOrElse(pageIdx) { emptyList() }
                                val chunkedRows = pageTiles.chunked(colCount)
                                Column(
                                    modifier = Modifier.fillMaxSize(),
                                    verticalArrangement = Arrangement.spacedBy(5.dp),
                                ) {
                                    chunkedRows.forEach { rowTiles ->
                                        Row(modifier = Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.spacedBy(5.dp)) {
                                            rowTiles.forEach { tile ->
                                                ShortcutGridTile(
                                                    tile = tile,
                                                    editing = editingShortcuts,
                                                    tileHeight = tileH,
                                                    onTap = {
                                                        if (editingShortcuts) {
                                                            renameDraft = tile.customName ?: tile.subLabel
                                                            renamingTile = tile
                                                        } else {
                                                            executeShortcutTile(tile)
                                                        }
                                                    },
                                                    onLongPress = {
                                                        renameDraft = tile.customName ?: tile.subLabel
                                                        renamingTile = tile
                                                    },
                                                    onDelete = {
                                                        shortcuts.remove(tile)
                                                        savePersistedShortcuts(context, shortcuts.toList())
                                                    },
                                                    modifier = Modifier.weight(1f),
                                                )
                                            }
                                            repeat(colCount - rowTiles.size) {
                                                Spacer(Modifier.weight(1f))
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }

                2 -> {
                    val numRow = if (shiftHeld && !customPickMode) {
                        listOf("!" to 0x31, "@" to 0x32, "#" to 0x33, "$" to 0x34, "%" to 0x35, "^" to 0x36, "&" to 0x37, "*" to 0x38, "(" to 0x39, ")" to 0x30)
                    } else {
                        listOf("1" to 0x31, "2" to 0x32, "3" to 0x33, "4" to 0x34, "5" to 0x35, "6" to 0x36, "7" to 0x37, "8" to 0x38, "9" to 0x39, "0" to 0x30)
                    }
                    val symRow = if (shiftHeld && !customPickMode) {
                        listOf("_" to 0xBD, "+" to 0xBB, "{" to 0xDB, "}" to 0xDD, "|" to 0xDC, ":" to 0xBA, "\"" to 0xDE, "<" to 0xBC, ">" to 0xBE, "?" to 0xBF)
                    } else {
                        listOf("-" to 0xBD, "=" to 0xBB, "[" to 0xDB, "]" to 0xDD, "\\" to 0xDC, ";" to 0xBA, "'" to 0xDE, "," to 0xBC, "." to 0xBE, "/" to 0xBF)
                    }

                    Column(
                        modifier = Modifier.fillMaxSize().padding(horizontal = 6.dp, vertical = 6.dp),
                        verticalArrangement = Arrangement.spacedBy(4.dp, Alignment.CenterVertically),
                    ) {
                        Row(
                            modifier = Modifier.fillMaxWidth(),
                            horizontalArrangement = Arrangement.spacedBy(4.dp),
                            verticalAlignment = Alignment.CenterVertically,
                        ) {
                            PcKeyCap("Esc", pickedBadge(0x1B) != null, Modifier.weight(0.95f), badge = pickedBadge(0x1B)) { handlePcKeyTap("Esc", 0x1B) }
                            PcKeyCap("Tab", pickedBadge(0x09) != null, Modifier.weight(0.95f), badge = pickedBadge(0x09)) { handlePcKeyTap("Tab", 0x09) }
                            PcKeyCap("Ctrl", if (customPickMode) pickedBadge(0x11) != null else ctrlHeld, Modifier.weight(1f), badge = pickedBadge(0x11)) {
                                if (customPickMode) togglePickedKey("Ctrl", 0x11) else toggleModifier(0x11, ctrlHeld) { ctrlHeld = it }
                            }
                            PcKeyCap("Shift", if (customPickMode) pickedBadge(0x10) != null else shiftHeld, Modifier.weight(1.05f), badge = pickedBadge(0x10)) {
                                if (customPickMode) togglePickedKey("Shift", 0x10) else toggleModifier(0x10, shiftHeld) { shiftHeld = it }
                            }
                            PcKeyCap("Alt", if (customPickMode) pickedBadge(0x12) != null else altHeld, Modifier.weight(0.95f), badge = pickedBadge(0x12)) {
                                if (customPickMode) togglePickedKey("Alt", 0x12) else toggleModifier(0x12, altHeld) { altHeld = it }
                            }
                            PcKeyCap("Win", if (customPickMode) pickedBadge(0x5B) != null else winHeld, Modifier.weight(0.95f), badge = pickedBadge(0x5B)) {
                                if (customPickMode) togglePickedKey("Win", 0x5B) else toggleModifier(0x5B, winHeld) { winHeld = it }
                            }
                            if (!customPickMode) {
                                Surface(
                                    onClick = {
                                        lockModifiers = !lockModifiers
                                        if (!lockModifiers) releaseStickyModifiers()
                                    },
                                    shape = RoundedCornerShape(6.dp),
                                    color = if (lockModifiers) RemoteColors.PrimaryBlue else RemoteColors.CardSurface,
                                    modifier = Modifier.weight(1.0f).height(29.dp),
                                ) {
                                    Row(
                                        modifier = Modifier.fillMaxSize().padding(horizontal = 3.dp),
                                        verticalAlignment = Alignment.CenterVertically,
                                        horizontalArrangement = Arrangement.Center,
                                    ) {
                                        Icon(
                                            if (lockModifiers) Icons.Rounded.Lock else Icons.Rounded.LockOpen,
                                            contentDescription = null,
                                            tint = if (lockModifiers) Color.White else RemoteColors.TextSecondary,
                                            modifier = Modifier.size(10.dp),
                                        )
                                        Spacer(Modifier.width(2.dp))
                                        Text("锁定", color = Color.White, fontSize = 9.5.sp, maxLines = 1)
                                    }
                                }
                                Surface(
                                    onClick = {
                                        releaseStickyModifiers()
                                        pickedKeys.clear()
                                        customShortcutName = ""
                                        customPickMode = true
                                    },
                                    shape = RoundedCornerShape(6.dp),
                                    color = RemoteColors.PrimaryBlue,
                                    modifier = Modifier.weight(1.0f).height(29.dp),
                                ) {
                                    Box(contentAlignment = Alignment.Center) {
                                        Text("+快捷", color = Color.White, fontSize = 9.5.sp, fontWeight = FontWeight.SemiBold, maxLines = 1)
                                    }
                                }
                            }
                        }

                        if (!fnPage) {
                            PcKeyRow(numRow, ::pickedBadge, ::handlePcKeyTap)
                            PcKeyRow(listOf("Q" to 0x51, "W" to 0x57, "E" to 0x45, "R" to 0x52, "T" to 0x54, "Y" to 0x59, "U" to 0x55, "I" to 0x49, "O" to 0x4F, "P" to 0x50), ::pickedBadge, ::handlePcKeyTap)
                            PcKeyRow(listOf("A" to 0x41, "S" to 0x53, "D" to 0x44, "F" to 0x46, "G" to 0x47, "H" to 0x48, "J" to 0x4A, "K" to 0x4B, "L" to 0x4C, "⌫" to 0x08), ::pickedBadge, ::handlePcKeyTap)
                            Row(modifier = Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.spacedBy(3.5.dp)) {
                                listOf("Z" to 0x5A, "X" to 0x58, "C" to 0x43, "V" to 0x56, "B" to 0x42, "N" to 0x4E, "M" to 0x4D).forEach { (l, vk) ->
                                    PcKeyCap(l, pickedBadge(vk) != null, Modifier.weight(1f), badge = pickedBadge(vk)) { handlePcKeyTap(l, vk) }
                                }
                                PcKeyCap("Space", pickedBadge(0x20) != null, Modifier.weight(1.6f), badge = pickedBadge(0x20)) { handlePcKeyTap("Space", 0x20) }
                                PcKeyCap("↵", pickedBadge(0x0D) != null, Modifier.weight(1.2f), badge = pickedBadge(0x0D)) { handlePcKeyTap("Enter", 0x0D) }
                                PcKeyCap("Fn/符", false, Modifier.weight(1.3f), accent = true) { fnPage = true }
                            }
                        } else {
                            PcKeyRow(listOf("F1" to 0x70, "F2" to 0x71, "F3" to 0x72, "F4" to 0x73, "F5" to 0x74, "F6" to 0x75, "F7" to 0x76, "F8" to 0x77, "F9" to 0x78, "F10" to 0x79, "F11" to 0x7A, "F12" to 0x7B), ::pickedBadge, ::handlePcKeyTap)
                            PcKeyRow(listOf("Caps" to 0x14, "Ins" to 0x2D, "Del" to 0x2E, "Home" to 0x24, "End" to 0x23, "PgUp" to 0x21, "PgDn" to 0x22, "Prt" to 0x2C, "ScrLk" to 0x91, "Pause" to 0x13), ::pickedBadge, ::handlePcKeyTap)
                            PcKeyRow(symRow, ::pickedBadge, ::handlePcKeyTap)
                            Row(modifier = Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.spacedBy(3.5.dp)) {
                                PcKeyCap(if (shiftHeld && !customPickMode) "~" else "`", pickedBadge(0xC0) != null, Modifier.weight(0.9f), badge = pickedBadge(0xC0)) { handlePcKeyTap("`", 0xC0) }
                                PcKeyCap("←", pickedBadge(0x25) != null, Modifier.weight(1f), badge = pickedBadge(0x25)) { handlePcKeyTap("←", 0x25) }
                                PcKeyCap("↑", pickedBadge(0x26) != null, Modifier.weight(1f), badge = pickedBadge(0x26)) { handlePcKeyTap("↑", 0x26) }
                                PcKeyCap("↓", pickedBadge(0x28) != null, Modifier.weight(1f), badge = pickedBadge(0x28)) { handlePcKeyTap("↓", 0x28) }
                                PcKeyCap("→", pickedBadge(0x27) != null, Modifier.weight(1f), badge = pickedBadge(0x27)) { handlePcKeyTap("→", 0x27) }
                                PcKeyCap("Space", pickedBadge(0x20) != null, Modifier.weight(1.7f), badge = pickedBadge(0x20)) { handlePcKeyTap("Space", 0x20) }
                                PcKeyCap("↵", pickedBadge(0x0D) != null, Modifier.weight(1.1f), badge = pickedBadge(0x0D)) { handlePcKeyTap("Enter", 0x0D) }
                                PcKeyCap("ABC", false, Modifier.weight(1.3f), accent = true) { fnPage = false }
                            }
                        }
                    }
                }
            }
            }
        }
    }
    }
}

@OptIn(ExperimentalFoundationApi::class)
@Composable
private fun ShortcutGridTile(
    tile: ShortcutTileDef,
    editing: Boolean,
    tileHeight: androidx.compose.ui.unit.Dp,
    onTap: () -> Unit,
    onLongPress: () -> Unit,
    onDelete: () -> Unit,
    modifier: Modifier = Modifier,
) {
    Box(modifier = modifier.height(tileHeight)) {
        Surface(
            shape = RoundedCornerShape(8.dp),
            color = RemoteColors.CardSurface,
            border = BorderStroke(0.7.dp, if (editing) RemoteColors.PrimaryBlue.copy(alpha = 0.78f) else RemoteColors.Divider),
            modifier = Modifier
                .fillMaxSize()
                .clip(RoundedCornerShape(8.dp))
                .combinedClickable(
                    onClick = onTap,
                    onLongClick = onLongPress,
                ),
        ) {
            Column(
                modifier = Modifier.fillMaxSize().padding(horizontal = 3.dp),
                horizontalAlignment = Alignment.CenterHorizontally,
                verticalArrangement = Arrangement.Center,
            ) {
                Text(
                    text = tile.displayTitle,
                    color = Color.White,
                    fontSize = if (tile.displayTitle.length > 10) 9.sp else 10.sp,
                    fontWeight = FontWeight.SemiBold,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
                Spacer(Modifier.height(1.dp))
                Text(
                    text = tile.displaySubtitle,
                    color = Color(0xAAFFFFFF),
                    fontSize = 8.5.sp,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
            }
        }
        if (editing) {
            Icon(
                Icons.Rounded.Cancel,
                contentDescription = "删除",
                tint = RemoteColors.DangerRed,
                modifier = Modifier
                    .align(Alignment.TopEnd)
                    .padding(1.dp)
                    .size(14.dp)
                    .clickable(onClick = onDelete),
            )
        }
    }
}

@Composable
private fun PcKeyRow(
    keys: List<Pair<String, Int>>,
    badgeForVk: (Int) -> Int?,
    onTap: (String, Int) -> Unit,
) {
    Row(
        modifier = Modifier.fillMaxWidth(),
        horizontalArrangement = Arrangement.spacedBy(3.5.dp),
    ) {
        keys.forEach { (label, vk) ->
            val b = badgeForVk(vk)
            PcKeyCap(label, b != null, Modifier.weight(1f), badge = b) { onTap(label, vk) }
        }
    }
}

@Composable
internal fun PcKeyCap(
    label: String,
    active: Boolean,
    modifier: Modifier = Modifier,
    accent: Boolean = false,
    badge: Int? = null,
    onClick: () -> Unit,
) {
    Surface(
        onClick = onClick,
        shape = RoundedCornerShape(6.dp),
        color = when {
            active -> RemoteColors.PrimaryBlue
            accent -> RemoteColors.CardSurfaceAlt
            else -> RemoteColors.CardSurface
        },
        border = BorderStroke(0.6.dp, if (active) Color(0x66FFFFFF) else RemoteColors.Divider),
        modifier = modifier.height(29.dp),
    ) {
        Box(modifier = Modifier.fillMaxSize().padding(horizontal = 2.dp)) {
            Text(
                text = label,
                color = Color.White,
                fontSize = if (label.length > 3) 9.5.sp else 11.5.sp,
                fontWeight = FontWeight.Medium,
                textAlign = TextAlign.Center,
                maxLines = 1,
                modifier = Modifier.align(Alignment.Center),
            )
            if (badge != null) {
                Box(
                    modifier = Modifier
                        .align(Alignment.TopEnd)
                        .padding(top = 1.dp, end = 1.dp)
                        .size(12.dp)
                        .background(Color.White, CircleShape),
                    contentAlignment = Alignment.Center,
                ) {
                    Text(
                        text = "$badge",
                        color = RemoteColors.PrimaryBlue,
                        fontSize = 8.sp,
                        fontWeight = FontWeight.Bold,
                    )
                }
            }
        }
    }
}

/**
 * Delta-Diff Streaming Android IME proxy backed by a native [EditText] + [InputConnectionWrapper]:
 * - Lets `super.setComposingText` / `super.commitText` / `super.finishComposingText` run natively
 *   on the real [Editable] buffer WITHOUT clearing mid-sentence, so system voice dictation,
 *   Chinese/Japanese/Korean continuous Pinyin, swipe typing, and OEM IMEs (Gboard, Sogou, Baidu,
 *   WeType, Huawei, Xiaomi, Samsung) NEVER abort or lose state after the first character.
 * - Computes minimal common-prefix delta diffs against [syncedText], cleanly forwarding both
 *   appends and live dictation/autocorrect revisions (`VK_BACK` + replacement) to Host PC.
 * - Reliably forwards `VK_BACK (0x08)` even when empty and `VK_RETURN (0x0D)` without closing IME.
 */
internal const val SENTINEL_IME_TAG = "qlink_sentinel_ime"

private class SentinelImeEditText(
    context: Context,
    hintText: String,
    textSizeSp: Float,
    private val onCommitText: (String) -> Unit,
    private val onComposingTextChanged: (String) -> Unit,
    private val onBackspace: () -> Unit,
    private val onEnter: () -> Unit,
) : EditText(context) {

    private var syncedText: String = ""
    private var batchDepth: Int = 0
    private var compacting: Boolean = false

    private val idleCompactRunnable = Runnable {
        if (batchDepth == 0 && !isComposingNow() && syncedText.length >= 160) {
            resetBufferCleanly()
        }
    }

    init {
        tag = SENTINEL_IME_TAG
        background = null
        setTextColor(AndroidColor.WHITE)
        setHintTextColor(AndroidColor.argb(120, 255, 255, 255))
        hint = hintText
        setTextSize(TypedValue.COMPLEX_UNIT_SP, textSizeSp)
        gravity = Gravity.CENTER_VERTICAL
        setPadding(0, 0, 0, 0)
        isSingleLine = false
        maxLines = 4
        // Full system language, Chinese Pinyin candidates, glide typing & voice dictation support
        inputType = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_FLAG_MULTI_LINE
        imeOptions = EditorInfo.IME_ACTION_NONE or EditorInfo.IME_FLAG_NO_EXTRACT_UI or EditorInfo.IME_FLAG_NO_FULLSCREEN
    }

    override fun onDetachedFromWindow() {
        removeCallbacks(idleCompactRunnable)
        super.onDetachedFromWindow()
    }

    private fun isComposingNow(): Boolean {
        val ed = editableText ?: return false
        val cs = BaseInputConnection.getComposingSpanStart(ed)
        val ce = BaseInputConnection.getComposingSpanEnd(ed)
        return cs >= 0 && ce > cs
    }

    private fun emitTextWithNewlines(raw: String) {
        if (raw.isEmpty()) return
        val parts = raw.split('\n')
        parts.forEachIndexed { idx, part ->
            if (part.isNotEmpty()) onCommitText(part)
            if (idx + 1 < parts.size) onEnter()
        }
    }

    private fun diffAndSync(target: String, allowDeletes: Boolean) {
        if (target == syncedText) return
        val minLen = minOf(syncedText.length, target.length)
        var common = 0
        while (common < minLen) {
            val c1 = Character.codePointAt(syncedText, common)
            val c2 = Character.codePointAt(target, common)
            if (c1 != c2) break
            common += Character.charCount(c1)
        }
        val deleteCount = if (common < syncedText.length) {
            Character.codePointCount(syncedText, common, syncedText.length)
        } else {
            0
        }
        if (deleteCount > 0 && !allowDeletes) {
            return
        }
        if (deleteCount > 0) {
            repeat(deleteCount.coerceAtMost(64)) { onBackspace() }
        }
        if (common < target.length) {
            emitTextWithNewlines(target.substring(common))
        }
        syncedText = target
    }

    private fun syncFromEditable() {
        if (compacting) return
        val ed = editableText ?: return
        val full = ed.toString()
        val cs = BaseInputConnection.getComposingSpanStart(ed)
        val ce = BaseInputConnection.getComposingSpanEnd(ed)
        if (cs >= 0 && ce > cs && ce <= full.length) {
            val comp = full.substring(cs, ce)
            onComposingTextChanged(comp)
            // Stream any finalized prefix committed before the active composing span without interrupting IME!
            val committedPrefix = full.substring(0, cs.coerceAtMost(full.length))
            if (committedPrefix.length > syncedText.length && committedPrefix.startsWith(syncedText)) {
                diffAndSync(committedPrefix, allowDeletes = false)
            }
            removeCallbacks(idleCompactRunnable)
        } else {
            onComposingTextChanged("")
            diffAndSync(full, allowDeletes = true)
            removeCallbacks(idleCompactRunnable)
            if (syncedText.length >= 160) {
                postDelayed(idleCompactRunnable, 1800L)
            }
        }
    }

    private fun compactAfterEnter() {
        val committed = syncedText
        post {
            if (isAttachedToWindow && !isComposingNow() && batchDepth == 0 &&
                syncedText == committed && editableText.toString() == committed
            ) resetBufferCleanly()
        }
    }

    private fun resetBufferCleanly() {
        compacting = true
        try {
            syncedText = ""
            onComposingTextChanged("")
            editableText?.let { ed ->
                BaseInputConnection.removeComposingSpans(ed)
                ed.clear()
                Selection.setSelection(ed, 0)
            }
            val imm = context.getSystemService(Context.INPUT_METHOD_SERVICE) as? InputMethodManager
            imm?.updateSelection(this, 0, 0, -1, -1)
        } finally {
            compacting = false
        }
    }

    override fun onKeyDown(keyCode: Int, event: KeyEvent?): Boolean {
        if (keyCode == KeyEvent.KEYCODE_DEL && !isComposingNow() && editableText.isNullOrEmpty()) {
            onBackspace()
            return true
        }
        if (keyCode == KeyEvent.KEYCODE_ENTER || keyCode == KeyEvent.KEYCODE_NUMPAD_ENTER) {
            syncFromEditable()
            onEnter()
            compactAfterEnter()
            return true
        }
        val handled = super.onKeyDown(keyCode, event)
        if (handled && batchDepth == 0) syncFromEditable()
        return handled
    }

    override fun onCreateInputConnection(outAttrs: EditorInfo): InputConnection? {
        val base = super.onCreateInputConnection(outAttrs) ?: return null
        outAttrs.imeOptions = outAttrs.imeOptions and EditorInfo.IME_MASK_ACTION.inv()
        outAttrs.imeOptions = outAttrs.imeOptions or EditorInfo.IME_ACTION_NONE or EditorInfo.IME_FLAG_NO_EXTRACT_UI
        return object : InputConnectionWrapper(base, true) {
            override fun beginBatchEdit(): Boolean {
                batchDepth += 1
                return super.beginBatchEdit()
            }

            override fun endBatchEdit(): Boolean {
                val res = super.endBatchEdit()
                if (batchDepth > 0) batchDepth -= 1
                if (batchDepth == 0) {
                    syncFromEditable()
                }
                return res
            }

            override fun setComposingText(text: CharSequence?, newCursorPosition: Int): Boolean {
                val res = super.setComposingText(text, newCursorPosition)
                if (batchDepth == 0) syncFromEditable()
                return res
            }

            override fun setComposingRegion(start: Int, end: Int): Boolean {
                val res = super.setComposingRegion(start, end)
                if (batchDepth == 0) syncFromEditable()
                return res
            }

            override fun commitText(text: CharSequence?, newCursorPosition: Int): Boolean {
                val res = super.commitText(text, newCursorPosition)
                if (batchDepth == 0) syncFromEditable()
                return res
            }

            override fun finishComposingText(): Boolean {
                val res = super.finishComposingText()
                if (batchDepth == 0) syncFromEditable()
                return res
            }

            override fun deleteSurroundingText(beforeLength: Int, afterLength: Int): Boolean {
                if (!isComposingNow() && this@SentinelImeEditText.editableText.isNullOrEmpty()) {
                    if (beforeLength > 0) {
                        repeat(beforeLength.coerceAtMost(8)) { onBackspace() }
                    }
                    return true
                }
                val res = super.deleteSurroundingText(beforeLength, afterLength)
                if (batchDepth == 0) syncFromEditable()
                return res
            }

            override fun deleteSurroundingTextInCodePoints(beforeLength: Int, afterLength: Int): Boolean {
                if (!isComposingNow() && this@SentinelImeEditText.editableText.isNullOrEmpty()) {
                    if (beforeLength > 0) {
                        repeat(beforeLength.coerceAtMost(8)) { onBackspace() }
                    }
                    return true
                }
                val res = super.deleteSurroundingTextInCodePoints(beforeLength, afterLength)
                if (batchDepth == 0) syncFromEditable()
                return res
            }

            override fun sendKeyEvent(event: KeyEvent): Boolean {
                if (event.action == KeyEvent.ACTION_DOWN) {
                    if (event.keyCode == KeyEvent.KEYCODE_DEL) {
                        if (!isComposingNow() && this@SentinelImeEditText.editableText.isNullOrEmpty()) {
                            onBackspace()
                            return true
                        }
                        val res = super.sendKeyEvent(event)
                        post { syncFromEditable() }
                        return res
                    }
                    if (event.keyCode == KeyEvent.KEYCODE_ENTER || event.keyCode == KeyEvent.KEYCODE_NUMPAD_ENTER) {
                        super.finishComposingText()
                        syncFromEditable()
                        onEnter()
                        compactAfterEnter()
                        return true
                    }
                }
                return super.sendKeyEvent(event)
            }

            override fun performEditorAction(editorAction: Int): Boolean {
                super.finishComposingText()
                syncFromEditable()
                onEnter()
                compactAfterEnter()
                return true
            }
        }
    }
}

internal const val MAX_CLIPBOARD_UTF8_BYTES = 128 * 1024

internal fun exceedsClipboardUtf8Cap(
    text: CharSequence,
    maxUtf8Bytes: Int = MAX_CLIPBOARD_UTF8_BYTES,
): Boolean {
    if (maxUtf8Bytes <= 0) return text.isNotEmpty()
    if (text.length > maxUtf8Bytes) return true
    if (text.length <= maxUtf8Bytes / 3) return false
    var bytes = 0
    var i = 0
    val len = text.length
    while (i < len) {
        val cp = Character.codePointAt(text, i)
        bytes += when {
            cp <= 0x7F -> 1
            cp <= 0x7FF -> 2
            cp <= 0xFFFF -> 3
            else -> 4
        }
        if (bytes > maxUtf8Bytes) return true
        i += Character.charCount(cp)
    }
    return false
}

internal fun ClipboardManager.readClipboardText(
    context: Context,
    maxUtf8Bytes: Int = MAX_CLIPBOARD_UTF8_BYTES,
    onOversize: (() -> Unit)? = null,
): String? {
    val clip = runCatching { primaryClip }.getOrNull() ?: return null
    for (index in 0 until clip.itemCount) {
        var itemOversize = false
        val extracted = runCatching {
            val item = clip.getItemAt(index) ?: return@runCatching null
            // Prefer direct plain text; never call coerceToText() on content:// URIs on the main thread
            // (avoids ContentResolver ANRs and leaking "content://media/..." strings into remote clipboard).
            val candidate: CharSequence = item.text?.takeIf { it.isNotEmpty() }
                ?: (if (item.uri == null) item.coerceToText(context)?.takeIf { it.isNotEmpty() } else null)
                ?: return@runCatching null
            if (exceedsClipboardUtf8Cap(candidate, maxUtf8Bytes)) {
                itemOversize = true
                return@runCatching null
            }
            candidate.toString().takeIf { it.isNotEmpty() }
        }.getOrNull()
        if (itemOversize) {
            onOversize?.invoke()
            return null
        }
        if (extracted != null) return extracted
    }
    return null
}
