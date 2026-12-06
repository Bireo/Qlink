package io.qlink.viewer.remote

import android.content.ClipboardManager
import android.content.Context
import android.graphics.Color as AndroidColor
import android.text.InputType
import android.util.TypedValue
import android.view.Gravity
import android.view.KeyEvent
import android.view.inputmethod.EditorInfo
import android.view.inputmethod.InputConnection
import android.view.inputmethod.InputConnectionWrapper
import android.view.inputmethod.InputMethodManager
import android.widget.EditText
import androidx.activity.compose.BackHandler
import androidx.compose.ui.viewinterop.AndroidView
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.rounded.*
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.focus.FocusRequester
import androidx.compose.ui.focus.focusRequester
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalSoftwareKeyboardController
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp

data class ShortcutTileDef(
    val id: String,
    val topLabel: String,
    val subLabel: String,
    val vks: List<Int>,
)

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

/**
 * Compact Flat Tri-Modal Keyboard Panel:
 * - Enforces `viewOnly` guard
 * - One-shot sticky modifiers (`Ctrl/Shift/Alt/Win`) by default + optional lock mode (`锁定`)
 * - Shifted keycap labels (`!@#$%^&*()` & `_+{}|:"<>?~`)
 * - Clipboard paste + custom shortcut presets + `imePadding()`
 */
@Composable
fun TriModalKeyboardPanel(
    controller: RemoteSessionController,
    onClose: () -> Unit,
    modifier: Modifier = Modifier,
) {
    val context = LocalContext.current
    var activeTab by remember { mutableIntStateOf(0) } // 0=输入法 1=快捷键 2=电脑键盘
    var imeDraft by remember { mutableStateOf("") }
    var editingShortcuts by remember { mutableStateOf(false) }
    var showAddShortcut by remember { mutableStateOf(false) }
    val shortcuts = remember { mutableStateListOf<ShortcutTileDef>().apply { addAll(DefaultShortcutTiles) } }

    var lockModifiers by remember { mutableStateOf(false) }
    var fnPage by remember { mutableStateOf(false) }
    var ctrlHeld by remember { mutableStateOf(false) }
    var shiftHeld by remember { mutableStateOf(false) }
    var altHeld by remember { mutableStateOf(false) }
    var winHeld by remember { mutableStateOf(false) }

    fun ensureControllable(): Boolean {
        if (controller.viewOnly) {
            controller.inlineToast = "当前为仅观看模式，无法发送按键"
            return false
        }
        return true
    }

    fun releaseStickyModifiers() {
        if (ctrlHeld) { controller.nativeClient.sendKey(0x11, 0, false); ctrlHeld = false }
        if (shiftHeld) { controller.nativeClient.sendKey(0x10, 0, false); shiftHeld = false }
        if (altHeld) { controller.nativeClient.sendKey(0x12, 0, false); altHeld = false }
        if (winHeld) { controller.nativeClient.sendKey(0x5B, 0, false); winHeld = false }
    }

    fun toggleModifier(vk: Int, currentlyHeld: Boolean, setHeld: (Boolean) -> Unit) {
        if (!ensureControllable()) return
        val next = !currentlyHeld
        setHeld(next)
        controller.nativeClient.sendKey(vk, 0, next)
    }

    fun tapPcKey(vk: Int) {
        if (!ensureControllable()) return
        controller.nativeClient.sendKey(vk, 0, true)
        controller.nativeClient.sendKey(vk, 0, false)
        if (!lockModifiers && (ctrlHeld || shiftHeld || altHeld || winHeld)) {
            releaseStickyModifiers()
        }
    }

    BackHandler {
        releaseStickyModifiers()
        onClose()
    }

    DisposableEffect(Unit) {
        onDispose { releaseStickyModifiers() }
    }

    if (activeTab == 0) {
        // Zero-Obstruction IME Dock: invisible 1dp Sentinel EditText captures system typing/Backspace/Enter
        // while a slim right-aligned translucent mini pill stays completely out of the viewing area.
        val isLand = controller.isLandscape
        val kbCtrl = LocalSoftwareKeyboardController.current
        var dockCollapsed by remember { mutableStateOf(false) }
        val pillH = 30.dp
        Box(
            modifier = modifier
                .fillMaxWidth()
                .windowInsetsPadding(WindowInsets.ime.union(WindowInsets.navigationBars))
                .padding(horizontal = if (isLand) 10.dp else 6.dp, vertical = 2.dp),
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
                                controller.nativeClient.sendText(text)
                            }
                        },
                        onBackspace = { tapPcKey(0x08) },
                        onEnter = { tapPcKey(0x0D) },
                    ).apply {
                        alpha = 0.01f
                        post {
                            requestFocus()
                            val imm = ctx.getSystemService(Context.INPUT_METHOD_SERVICE) as? InputMethodManager
                            imm?.showSoftInput(this, InputMethodManager.SHOW_IMPLICIT)
                        }
                    }
                },
                modifier = Modifier.size(1.dp),
            )
            Surface(
                color = RemoteColors.DrawerBg.copy(alpha = if (dockCollapsed) 0.65f else 0.84f),
                shape = CircleShape,
                border = BorderStroke(0.7.dp, RemoteColors.Divider),
                shadowElevation = 6.dp,
            ) {
                Row(
                    modifier = Modifier.padding(horizontal = if (dockCollapsed) 4.dp else 6.dp, vertical = 3.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(4.dp),
                ) {
                    if (dockCollapsed) {
                        Surface(
                            onClick = { dockCollapsed = false },
                            shape = CircleShape,
                            color = Color.Transparent,
                            modifier = Modifier.size(pillH),
                        ) {
                            Box(contentAlignment = Alignment.Center) {
                                Icon(Icons.Rounded.Keyboard, contentDescription = "展开", tint = Color.White, modifier = Modifier.size(14.dp))
                            }
                        }
                    } else {
                        Surface(
                            onClick = {
                                if (!ensureControllable()) return@Surface
                                val cm = context.getSystemService(Context.CLIPBOARD_SERVICE) as? ClipboardManager
                                val clip = cm?.primaryClip?.getItemAt(0)?.coerceToText(context)?.toString().orEmpty()
                                if (clip.isNotEmpty()) {
                                    controller.nativeClient.sendText(clip)
                                    controller.inlineToast = "已粘贴剪贴板"
                                } else {
                                    controller.sendChord(0x11, 0x56)
                                }
                            },
                            shape = CircleShape,
                            color = Color.White.copy(alpha = 0.10f),
                            modifier = Modifier.size(pillH),
                        ) {
                            Box(contentAlignment = Alignment.Center) {
                                Icon(Icons.Rounded.ContentPaste, contentDescription = "粘贴", tint = Color.White, modifier = Modifier.size(14.dp))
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
                                kbCtrl?.hide()
                                activeTab = 2
                            },
                            shape = CircleShape,
                            color = Color.White.copy(alpha = 0.10f),
                            modifier = Modifier.size(pillH),
                        ) {
                            Box(contentAlignment = Alignment.Center) {
                                Icon(Icons.Rounded.Keyboard, contentDescription = "电脑键盘", tint = Color.White, modifier = Modifier.size(14.dp))
                            }
                        }
                        Surface(
                            onClick = {
                                kbCtrl?.hide()
                                releaseStickyModifiers()
                                onClose()
                            },
                            shape = CircleShape,
                            color = Color.White.copy(alpha = 0.10f),
                            modifier = Modifier.size(pillH),
                        ) {
                            Box(contentAlignment = Alignment.Center) {
                                Icon(Icons.Rounded.KeyboardArrowDown, contentDescription = "收起", tint = Color.White, modifier = Modifier.size(15.dp))
                            }
                        }
                        Surface(
                            onClick = { dockCollapsed = true },
                            shape = CircleShape,
                            color = Color.Transparent,
                            modifier = Modifier.size(22.dp, pillH),
                        ) {
                            Box(contentAlignment = Alignment.Center) {
                                Text("›", color = Color.White.copy(alpha = 0.7f), fontSize = 14.sp, fontWeight = FontWeight.Bold)
                            }
                        }
                    }
                }
            }
        }
        return
    }

    val isLand = controller.isLandscape
    Box(
        modifier = modifier
            .fillMaxWidth()
            .windowInsetsPadding(WindowInsets.ime.union(WindowInsets.navigationBars))
            .padding(horizontal = if (isLand) 14.dp else 0.dp),
        contentAlignment = Alignment.BottomCenter,
    ) {
        Surface(
            modifier = Modifier
                .widthIn(max = if (isLand) 680.dp else 900.dp)
                .fillMaxWidth(),
            color = RemoteColors.DrawerBg,
            shape = RoundedCornerShape(topStart = 18.dp, topEnd = 18.dp),
            border = BorderStroke(0.6.dp, RemoteColors.Divider),
        ) {
            Column(modifier = Modifier.fillMaxWidth()) {
            // Compact 38dp Header Tabs + Paste + Close Button
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .height(38.dp)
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
                    onClick = {
                        if (!ensureControllable()) return@Surface
                        val cm = context.getSystemService(Context.CLIPBOARD_SERVICE) as? ClipboardManager
                        val clip = cm?.primaryClip?.getItemAt(0)?.coerceToText(context)?.toString()
                        if (!clip.isNullOrEmpty()) {
                            controller.nativeClient.sendText(clip)
                            controller.inlineToast = "已粘贴手机剪贴板文本"
                        } else {
                            controller.sendChord(0x11, 0x56)
                        }
                    },
                    shape = CircleShape,
                    color = RemoteColors.CardSurfaceAlt,
                    modifier = Modifier.padding(end = 6.dp).height(24.dp),
                ) {
                    Box(contentAlignment = Alignment.Center, modifier = Modifier.padding(horizontal = 9.dp)) {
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

            when (activeTab) {
                1 -> {
                    Column(
                        modifier = Modifier.fillMaxWidth().padding(horizontal = 8.dp, vertical = 8.dp),
                        verticalArrangement = Arrangement.spacedBy(6.dp),
                    ) {
                        val row1 = shortcuts.take(5)
                        val row2 = shortcuts.drop(5).take(6)

                        Row(modifier = Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.spacedBy(5.dp)) {
                            Surface(
                                onClick = { editingShortcuts = !editingShortcuts },
                                shape = RoundedCornerShape(8.dp),
                                color = RemoteColors.CardSurface,
                                modifier = Modifier.weight(1f).height(44.dp),
                            ) {
                                Column(
                                    modifier = Modifier.fillMaxSize(),
                                    horizontalAlignment = Alignment.CenterHorizontally,
                                    verticalArrangement = Arrangement.Center,
                                ) {
                                    Icon(
                                        if (editingShortcuts) Icons.Rounded.Check else Icons.Rounded.Edit,
                                        contentDescription = "编辑",
                                        tint = RemoteColors.PrimaryBlue,
                                        modifier = Modifier.size(15.dp),
                                    )
                                    Text(
                                        if (editingShortcuts) "完成" else "编辑",
                                        color = RemoteColors.PrimaryBlue,
                                        fontSize = 10.sp,
                                        fontWeight = FontWeight.Medium,
                                    )
                                }
                            }
                            row1.forEach { tile ->
                                ShortcutGridTile(
                                    tile = tile,
                                    editing = editingShortcuts,
                                    onTap = {
                                        if (editingShortcuts) shortcuts.remove(tile)
                                        else if (ensureControllable()) controller.sendChord(*tile.vks.toIntArray())
                                    },
                                    modifier = Modifier.weight(1f),
                                )
                            }
                        }

                        Row(modifier = Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.spacedBy(5.dp)) {
                            row2.forEach { tile ->
                                ShortcutGridTile(
                                    tile = tile,
                                    editing = editingShortcuts,
                                    onTap = {
                                        if (editingShortcuts) shortcuts.remove(tile)
                                        else if (ensureControllable()) controller.sendChord(*tile.vks.toIntArray())
                                    },
                                    modifier = Modifier.weight(1f),
                                )
                            }
                            if (editingShortcuts) {
                                Surface(
                                    onClick = { showAddShortcut = !showAddShortcut },
                                    shape = RoundedCornerShape(8.dp),
                                    color = RemoteColors.PrimaryBlue,
                                    modifier = Modifier.weight(1f).height(44.dp),
                                ) {
                                    Box(contentAlignment = Alignment.Center) {
                                        Text("+ 新增", color = Color.White, fontSize = 10.5.sp, fontWeight = FontWeight.SemiBold)
                                    }
                                }
                                if (shortcuts.toList() != DefaultShortcutTiles) {
                                    Surface(
                                        onClick = {
                                            shortcuts.clear()
                                            shortcuts.addAll(DefaultShortcutTiles)
                                        },
                                        shape = RoundedCornerShape(8.dp),
                                        color = RemoteColors.CardSurfaceAlt,
                                        modifier = Modifier.weight(1f).height(44.dp),
                                    ) {
                                        Box(contentAlignment = Alignment.Center) {
                                            Text("恢复", color = Color.White, fontSize = 10.5.sp, fontWeight = FontWeight.Medium)
                                        }
                                    }
                                }
                            }
                        }

                        if (editingShortcuts && showAddShortcut) {
                            Row(
                                modifier = Modifier.fillMaxWidth().horizontalScroll(rememberScrollState()),
                                horizontalArrangement = Arrangement.spacedBy(6.dp),
                            ) {
                                ExtraShortcutPresets.filter { p -> shortcuts.none { it.id == p.id } }.forEach { preset ->
                                    Surface(
                                        onClick = { shortcuts.add(preset) },
                                        shape = CircleShape,
                                        color = RemoteColors.CardSurfaceAlt,
                                    ) {
                                        Text(
                                            "+ ${preset.subLabel} (${preset.topLabel})",
                                            color = Color.White,
                                            fontSize = 10.5.sp,
                                            modifier = Modifier.padding(horizontal = 9.dp, vertical = 5.dp),
                                        )
                                    }
                                }
                            }
                        }
                    }
                }

                2 -> {
                    val numRow = if (shiftHeld) {
                        listOf("!" to 0x31, "@" to 0x32, "#" to 0x33, "$" to 0x34, "%" to 0x35, "^" to 0x36, "&" to 0x37, "*" to 0x38, "(" to 0x39, ")" to 0x30)
                    } else {
                        listOf("1" to 0x31, "2" to 0x32, "3" to 0x33, "4" to 0x34, "5" to 0x35, "6" to 0x36, "7" to 0x37, "8" to 0x38, "9" to 0x39, "0" to 0x30)
                    }
                    val symRow = if (shiftHeld) {
                        listOf("_" to 0xBD, "+" to 0xBB, "{" to 0xDB, "}" to 0xDD, "|" to 0xDC, ":" to 0xBA, "\"" to 0xDE, "<" to 0xBC, ">" to 0xBE, "?" to 0xBF)
                    } else {
                        listOf("-" to 0xBD, "=" to 0xBB, "[" to 0xDB, "]" to 0xDD, "\\" to 0xDC, ";" to 0xBA, "'" to 0xDE, "," to 0xBC, "." to 0xBE, "/" to 0xBF)
                    }

                    Column(
                        modifier = Modifier.fillMaxWidth().padding(horizontal = 6.dp, vertical = 6.dp),
                        verticalArrangement = Arrangement.spacedBy(4.dp),
                    ) {
                        Row(
                            modifier = Modifier.fillMaxWidth(),
                            horizontalArrangement = Arrangement.spacedBy(4.dp),
                            verticalAlignment = Alignment.CenterVertically,
                        ) {
                            PcKeyCap("Esc", false, Modifier.weight(0.95f)) { tapPcKey(0x1B) }
                            PcKeyCap("Tab", false, Modifier.weight(0.95f)) { tapPcKey(0x09) }
                            PcKeyCap("Ctrl", ctrlHeld, Modifier.weight(1f)) { toggleModifier(0x11, ctrlHeld) { ctrlHeld = it } }
                            PcKeyCap("Shift", shiftHeld, Modifier.weight(1.05f)) { toggleModifier(0x10, shiftHeld) { shiftHeld = it } }
                            PcKeyCap("Alt", altHeld, Modifier.weight(0.95f)) { toggleModifier(0x12, altHeld) { altHeld = it } }
                            PcKeyCap("Win", winHeld, Modifier.weight(0.95f)) { toggleModifier(0x5B, winHeld) { winHeld = it } }
                            Surface(
                                onClick = {
                                    lockModifiers = !lockModifiers
                                    if (!lockModifiers) releaseStickyModifiers()
                                },
                                shape = RoundedCornerShape(6.dp),
                                color = if (lockModifiers) RemoteColors.PrimaryBlue else RemoteColors.CardSurface,
                                modifier = Modifier.weight(1.1f).height(29.dp),
                            ) {
                                Row(
                                    modifier = Modifier.fillMaxSize().padding(horizontal = 4.dp),
                                    verticalAlignment = Alignment.CenterVertically,
                                    horizontalArrangement = Arrangement.Center,
                                ) {
                                    Icon(
                                        if (lockModifiers) Icons.Rounded.Lock else Icons.Rounded.LockOpen,
                                        contentDescription = null,
                                        tint = if (lockModifiers) Color.White else RemoteColors.TextSecondary,
                                        modifier = Modifier.size(11.dp),
                                    )
                                    Spacer(Modifier.width(2.dp))
                                    Text("锁定", color = Color.White, fontSize = 10.sp, maxLines = 1)
                                }
                            }
                        }

                        if (!fnPage) {
                            PcKeyRow(numRow, ::tapPcKey)
                            PcKeyRow(listOf("Q" to 0x51, "W" to 0x57, "E" to 0x45, "R" to 0x52, "T" to 0x54, "Y" to 0x59, "U" to 0x55, "I" to 0x49, "O" to 0x4F, "P" to 0x50), ::tapPcKey)
                            PcKeyRow(listOf("A" to 0x41, "S" to 0x53, "D" to 0x44, "F" to 0x46, "G" to 0x47, "H" to 0x48, "J" to 0x4A, "K" to 0x4B, "L" to 0x4C, "⌫" to 0x08), ::tapPcKey)
                            Row(modifier = Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.spacedBy(3.5.dp)) {
                                listOf("Z" to 0x5A, "X" to 0x58, "C" to 0x43, "V" to 0x56, "B" to 0x42, "N" to 0x4E, "M" to 0x4D).forEach { (l, vk) ->
                                    PcKeyCap(l, false, Modifier.weight(1f)) { tapPcKey(vk) }
                                }
                                PcKeyCap("Space", false, Modifier.weight(1.6f)) { tapPcKey(0x20) }
                                PcKeyCap("↵", false, Modifier.weight(1.2f)) { tapPcKey(0x0D) }
                                PcKeyCap("Fn/符", false, Modifier.weight(1.3f), accent = true) { fnPage = true }
                            }
                        } else {
                            PcKeyRow(listOf("F1" to 0x70, "F2" to 0x71, "F3" to 0x72, "F4" to 0x73, "F5" to 0x74, "F6" to 0x75, "F7" to 0x76, "F8" to 0x77, "F9" to 0x78, "F10" to 0x79, "F11" to 0x7A, "F12" to 0x7B), ::tapPcKey)
                            PcKeyRow(listOf("Caps" to 0x14, "Ins" to 0x2D, "Del" to 0x2E, "Home" to 0x24, "End" to 0x23, "PgUp" to 0x21, "PgDn" to 0x22, "Prt" to 0x2C, "ScrLk" to 0x91, "Pause" to 0x13), ::tapPcKey)
                            PcKeyRow(symRow, ::tapPcKey)
                            Row(modifier = Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.spacedBy(3.5.dp)) {
                                PcKeyCap(if (shiftHeld) "~" else "`", false, Modifier.weight(0.9f)) { tapPcKey(0xC0) }
                                PcKeyCap("←", false, Modifier.weight(1f)) { tapPcKey(0x25) }
                                PcKeyCap("↑", false, Modifier.weight(1f)) { tapPcKey(0x26) }
                                PcKeyCap("↓", false, Modifier.weight(1f)) { tapPcKey(0x28) }
                                PcKeyCap("→", false, Modifier.weight(1f)) { tapPcKey(0x27) }
                                PcKeyCap("Space", false, Modifier.weight(1.7f)) { tapPcKey(0x20) }
                                PcKeyCap("↵", false, Modifier.weight(1.1f)) { tapPcKey(0x0D) }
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

@Composable
private fun ShortcutGridTile(
    tile: ShortcutTileDef,
    editing: Boolean,
    onTap: () -> Unit,
    modifier: Modifier = Modifier,
) {
    Surface(
        onClick = onTap,
        shape = RoundedCornerShape(8.dp),
        color = RemoteColors.CardSurface,
        border = BorderStroke(0.7.dp, if (editing) RemoteColors.DangerRed else RemoteColors.Divider),
        modifier = modifier.height(44.dp),
    ) {
        Box(modifier = Modifier.fillMaxSize()) {
            Column(
                modifier = Modifier.fillMaxSize().padding(horizontal = 3.dp),
                horizontalAlignment = Alignment.CenterHorizontally,
                verticalArrangement = Arrangement.Center,
            ) {
                Text(
                    text = tile.topLabel,
                    color = Color.White,
                    fontSize = 10.sp,
                    fontWeight = FontWeight.SemiBold,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
                Spacer(Modifier.height(1.dp))
                Text(
                    text = tile.subLabel,
                    color = Color(0xBBFFFFFF),
                    fontSize = 9.sp,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
            }
            if (editing) {
                Icon(
                    Icons.Rounded.RemoveCircle,
                    contentDescription = "删除",
                    tint = RemoteColors.DangerRed,
                    modifier = Modifier.align(Alignment.TopEnd).padding(2.dp).size(12.dp),
                )
            }
        }
    }
}

@Composable
private fun PcKeyRow(keys: List<Pair<String, Int>>, onTap: (Int) -> Unit) {
    Row(
        modifier = Modifier.fillMaxWidth(),
        horizontalArrangement = Arrangement.spacedBy(3.5.dp),
    ) {
        keys.forEach { (label, vk) ->
            PcKeyCap(label, false, Modifier.weight(1f)) { onTap(vk) }
        }
    }
}

@Composable
internal fun PcKeyCap(
    label: String,
    active: Boolean,
    modifier: Modifier = Modifier,
    accent: Boolean = false,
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
        border = BorderStroke(0.5.dp, RemoteColors.Divider),
        modifier = modifier.height(29.dp),
    ) {
        Box(contentAlignment = Alignment.Center, modifier = Modifier.padding(horizontal = 2.dp)) {
            Text(
                text = label,
                color = Color.White,
                fontSize = if (label.length > 3) 9.5.sp else 11.5.sp,
                fontWeight = FontWeight.Medium,
                textAlign = TextAlign.Center,
                maxLines = 1,
            )
        }
    }
}

/**
 * Real-time Android IME proxy backed by a custom [InputConnectionWrapper]:
 * - Preserves Chinese Pinyin / Gboard / Sogou composing text in the system candidate bar.
 * - Forwards committed text immediately to Host PC via `FastInputV2`.
 * - Intercepts native Backspace (`deleteSurroundingText` / `KEYCODE_DEL`) even when empty -> `VK_BACK (0x08)`.
 * - Intercepts native Return/Enter (`KEYCODE_ENTER` / `"\n"`) -> `VK_RETURN (0x0D)` without dismissing IME.
 */
private class SentinelImeEditText(
    context: Context,
    hintText: String,
    textSizeSp: Float,
    private val onCommitText: (String) -> Unit,
    private val onBackspace: () -> Unit,
    private val onEnter: () -> Unit,
) : EditText(context) {

    init {
        background = null
        setTextColor(AndroidColor.WHITE)
        setHintTextColor(AndroidColor.argb(120, 255, 255, 255))
        hint = hintText
        setTextSize(TypedValue.COMPLEX_UNIT_SP, textSizeSp)
        gravity = Gravity.CENTER_VERTICAL
        setPadding(0, 0, 0, 0)
        isSingleLine = true
        inputType = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS
        imeOptions = EditorInfo.IME_ACTION_NONE or EditorInfo.IME_FLAG_NO_EXTRACT_UI
    }

    override fun onKeyDown(keyCode: Int, event: KeyEvent?): Boolean {
        if (keyCode == KeyEvent.KEYCODE_DEL && text.isNullOrEmpty()) {
            onBackspace()
            return true
        }
        if (keyCode == KeyEvent.KEYCODE_ENTER || keyCode == KeyEvent.KEYCODE_NUMPAD_ENTER) {
            onEnter()
            return true
        }
        return super.onKeyDown(keyCode, event)
    }

    override fun onCreateInputConnection(outAttrs: EditorInfo): InputConnection? {
        val base = super.onCreateInputConnection(outAttrs) ?: return null
        outAttrs.imeOptions = outAttrs.imeOptions and EditorInfo.IME_MASK_ACTION.inv()
        outAttrs.imeOptions = outAttrs.imeOptions or EditorInfo.IME_ACTION_NONE or EditorInfo.IME_FLAG_NO_EXTRACT_UI
        return object : InputConnectionWrapper(base, true) {
            override fun commitText(text: CharSequence?, newCursorPosition: Int): Boolean {
                val s = text?.toString().orEmpty()
                if (s.isNotEmpty()) {
                    val parts = s.split('\n')
                    parts.forEachIndexed { idx, part ->
                        if (part.isNotEmpty()) onCommitText(part)
                        if (idx + 1 < parts.size) onEnter()
                    }
                    setText("")
                    return true
                }
                return super.commitText(text, newCursorPosition)
            }

            override fun deleteSurroundingText(beforeLength: Int, afterLength: Int): Boolean {
                if (this@SentinelImeEditText.text.isNullOrEmpty()) {
                    if (beforeLength > 0) {
                        repeat(beforeLength.coerceAtMost(8)) { onBackspace() }
                    }
                    return true
                }
                return super.deleteSurroundingText(beforeLength, afterLength)
            }

            override fun deleteSurroundingTextInCodePoints(beforeLength: Int, afterLength: Int): Boolean {
                if (this@SentinelImeEditText.text.isNullOrEmpty()) {
                    if (beforeLength > 0) {
                        repeat(beforeLength.coerceAtMost(8)) { onBackspace() }
                    }
                    return true
                }
                return super.deleteSurroundingTextInCodePoints(beforeLength, afterLength)
            }

            override fun sendKeyEvent(event: KeyEvent): Boolean {
                if (event.action == KeyEvent.ACTION_DOWN) {
                    if (event.keyCode == KeyEvent.KEYCODE_DEL && this@SentinelImeEditText.text.isNullOrEmpty()) {
                        onBackspace()
                        return true
                    }
                    if (event.keyCode == KeyEvent.KEYCODE_ENTER || event.keyCode == KeyEvent.KEYCODE_NUMPAD_ENTER) {
                        onEnter()
                        return true
                    }
                }
                return super.sendKeyEvent(event)
            }

            override fun performEditorAction(editorAction: Int): Boolean {
                onEnter()
                return true
            }
        }
    }
}
