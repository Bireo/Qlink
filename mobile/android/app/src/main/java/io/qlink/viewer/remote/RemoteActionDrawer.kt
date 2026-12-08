package io.qlink.viewer.remote

import androidx.activity.compose.BackHandler
import androidx.compose.animation.AnimatedVisibility
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.rounded.*
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalConfiguration
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp

enum class DrawerRoute(val allowsExpandedHeight: Boolean) {
    MAIN(true),
    KEYMAP_PROFILES(true),
    KEYMAP_OTHER(false),
    QUALITY(true),
    SCREEN(true),
    SCREEN_RESOLUTION(true),
    SCREEN_SCALE(false),
    PERIPHERALS(true),
    PERIPH_GAMEPAD(false),
    PERIPH_KEYBOARD(true),
    SECURITY(true),
    SECURITY_PRIVACY(true),
    TOOLS(true),
    MORE(true),
    MORE_NETWORK(true),
    MORE_AUTOHIDE(false),
    SYSTEM_ACTIONS(false),
}

/**
 * Responsive Action Drawer with full 2nd/3rd-level push stack:
 * - Portrait: BottomSheet
 * - Landscape: Right-side drawer docked beside the 68dp vertical quick rail
 */
@Composable
fun RemoteActionDrawerHost(
    controller: RemoteSessionController,
    keymapStore: KeymapProfileStore,
    onRotateScreen: () -> Unit,
    onToggleSound: () -> Unit,
    onToggleRelayReconnect: (Boolean) -> Unit,
    onEnterPip: () -> Unit,
    onExitRemote: () -> Unit,
    onCloseDrawer: () -> Unit,
    modifier: Modifier = Modifier,
    onRequestExpand: () -> Unit = {},
    onRouteCanExpandChanged: (Boolean) -> Unit = {},
) {
    val stack = remember { mutableStateListOf(DrawerRoute.MAIN) }
    val current = stack.lastOrNull() ?: DrawerRoute.MAIN
    LaunchedEffect(current) {
        onRouteCanExpandChanged(current.allowsExpandedHeight)
    }
    fun push(r: DrawerRoute) {
        if (r.allowsExpandedHeight) onRequestExpand()
        stack.add(r)
    }
    fun pop() {
        if (stack.size > 1) stack.removeAt(stack.lastIndex) else onCloseDrawer()
    }
    BackHandler { pop() }

    var confirmPowerAction by remember { mutableStateOf<String?>(null) }
    var showAutoUnlockPwdDialog by remember { mutableStateOf(false) }

    Surface(
        modifier = modifier,
        color = RemoteColors.DrawerBg,
        shape = if (controller.isLandscape) {
            RoundedCornerShape(topStart = 18.dp, bottomStart = 18.dp)
        } else {
            RoundedCornerShape(topStart = 20.dp, topEnd = 20.dp)
        },
    ) {
        when (current) {
            DrawerRoute.MAIN -> MainDrawerPage(
                controller = controller,
                keymapStore = keymapStore,
                onPush = ::push,
                onRotateScreen = onRotateScreen,
                onToggleSound = onToggleSound,
                onEnterPip = onEnterPip,
                onExitRemote = onExitRemote,
                onCloseDrawer = onCloseDrawer,
                onRequestExpand = onRequestExpand,
            )

            DrawerRoute.KEYMAP_PROFILES -> KeymapProfilesSubPage(
                store = keymapStore,
                onBack = ::pop,
            )

            DrawerRoute.KEYMAP_OTHER -> KeymapOtherSettingsSubPage(
                controller = controller,
                onBack = ::pop,
            )

            DrawerRoute.QUALITY -> QualitySubPage(
                controller = controller,
                onToggleRelayReconnect = onToggleRelayReconnect,
                onBack = ::pop,
            )

            DrawerRoute.SCREEN -> ScreenSubPage(
                controller = controller,
                onPush = ::push,
                onBack = ::pop,
            )

            DrawerRoute.SCREEN_RESOLUTION -> ScreenResolutionSubPage(
                controller = controller,
                onBack = ::pop,
            )

            DrawerRoute.SCREEN_SCALE -> ScreenScaleSubPage(
                controller = controller,
                onBack = ::pop,
            )

            DrawerRoute.PERIPHERALS -> PeripheralsSubPage(
                controller = controller,
                onPush = ::push,
                onBack = ::pop,
            )

            DrawerRoute.PERIPH_GAMEPAD -> PeripheralInfoSubPage(
                title = "手柄",
                emptyLabel = if (controller.connectedGamepadCount > 0) "已连接 ${controller.connectedGamepadCount} 个手柄" else "没有可连接手柄",
                detail = "关于手柄连接：最多支持 4 个 Xbox / 蓝牙手柄同时连接，由 Qlink ViGEmBus 虚拟手柄通道低延迟直通被控端。",
                onBack = ::pop,
            )

            DrawerRoute.PERIPH_KEYBOARD -> PeripheralInfoSubPage(
                title = "键盘",
                emptyLabel = if (controller.connectedKeyboardName != "无") "已连接：${controller.connectedKeyboardName}" else "没有可连接键盘",
                detail = "支持蓝牙 / USB-C 有线外接实体键盘，接入后自动直通标准物理键码与组合键。",
                onBack = ::pop,
            )

            DrawerRoute.SECURITY -> SecuritySubPage(
                controller = controller,
                onOpenAutoUnlockDialog = { showAutoUnlockPwdDialog = true },
                onPushPrivacy = { push(DrawerRoute.SECURITY_PRIVACY) },
                onBack = ::pop,
            )

            DrawerRoute.SECURITY_PRIVACY -> SecurityPrivacySubPage(
                controller = controller,
                onBack = ::pop,
            )

            DrawerRoute.TOOLS -> ToolsSubPage(
                controller = controller,
                onEnterPip = onEnterPip,
                onCloseDrawer = onCloseDrawer,
                onBack = ::pop,
            )

            DrawerRoute.MORE -> MoreSubPage(
                controller = controller,
                onPush = ::push,
                onCloseDrawer = onCloseDrawer,
                onBack = ::pop,
            )

            DrawerRoute.MORE_NETWORK -> NetworkStatusSubPage(
                controller = controller,
                onBack = ::pop,
            )

            DrawerRoute.MORE_AUTOHIDE -> AutoHideToolbarSubPage(
                controller = controller,
                onBack = ::pop,
            )

            DrawerRoute.SYSTEM_ACTIONS -> SystemActionsSubPage(
                controller = controller,
                onRequestPowerConfirm = { confirmPowerAction = it },
                onBack = ::pop,
            )
        }
    }

    if (confirmPowerAction != null) {
        val act = confirmPowerAction!!
        AppleModalSheetDialog(
            onDismiss = { confirmPowerAction = null },
            title = "确认$act？",
            subtitle = "该操作将直接下发至被控电脑并立即执行，请确认当前无未保存工作。",
            darkTheme = true,
            primaryLabel = "确认执行",
            primaryDestructive = true,
            onPrimary = {
                if (act == "重启电脑") controller.triggerReboot() else controller.triggerShutdown()
                confirmPowerAction = null
                controller.inlineToast = "已发送「$act」指令"
            },
            secondaryLabel = "取消",
            onSecondary = { confirmPowerAction = null },
        )
    }

    if (showAutoUnlockPwdDialog) {
        var pwdDraft by remember { mutableStateOf(controller.autoUnlockPassword) }
        AppleModalSheetDialog(
            onDismiss = { showAutoUnlockPwdDialog = false },
            title = "设置本地自动解锁密码",
            subtitle = "密码仅保存在手机本地，绝不上传至任何服务器。",
            darkTheme = true,
            primaryLabel = "保存",
            onPrimary = {
                controller.autoUnlockPassword = pwdDraft
                controller.autoUnlockEnabled = pwdDraft.isNotEmpty()
                controller.persist()
                showAutoUnlockPwdDialog = false
            },
            secondaryLabel = "取消",
            onSecondary = { showAutoUnlockPwdDialog = false },
        ) {
            AppleTextField(
                value = pwdDraft,
                onValueChange = { pwdDraft = it },
                placeholder = "Windows 锁屏密码 / PIN",
                darkTheme = true,
            )
        }
    }
}

@Composable
private fun MainDrawerPage(
    controller: RemoteSessionController,
    keymapStore: KeymapProfileStore,
    onPush: (DrawerRoute) -> Unit,
    onRotateScreen: () -> Unit,
    onToggleSound: () -> Unit,
    onEnterPip: () -> Unit,
    onExitRemote: () -> Unit,
    onCloseDrawer: () -> Unit,
    onRequestExpand: () -> Unit = {},
) {
    Column(
        modifier = Modifier
            .fillMaxSize()
            .verticalScroll(rememberScrollState())
            .padding(horizontal = 14.dp, vertical = 12.dp),
        verticalArrangement = Arrangement.spacedBy(10.dp),
    ) {
        // 1. Top Data Usage & Privacy Security Warning
        Column(verticalArrangement = Arrangement.spacedBy(5.dp)) {
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.SpaceBetween,
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                    Box(Modifier.size(7.dp).clip(CircleShape).background(RemoteColors.TextSecondary))
                    Text("本次连接已使用数据流量", color = RemoteColors.TextSecondary, fontSize = 11.5.sp)
                }
                Text(controller.formattedSessionDataMb, color = RemoteColors.TextSecondary, fontSize = 11.5.sp, fontWeight = FontWeight.Medium)
            }
            if (controller.privacyAttentionNeeded) {
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .clickable { onPush(DrawerRoute.SECURITY) }
                        .padding(vertical = 2.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(6.dp),
                ) {
                    Icon(Icons.Rounded.VerifiedUser, contentDescription = null, tint = RemoteColors.WarningOrange, modifier = Modifier.size(14.dp))
                    Text("隐私安全状态需关注", color = RemoteColors.WarningOrange, fontSize = 11.5.sp, fontWeight = FontWeight.Medium)
                }
            }
        }

        // 2. Horizontal Refined Quick Tiles Row (Item 2: sleek circular-halo icons & balanced layout)
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .horizontalScroll(rememberScrollState()),
            horizontalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            RemoteQuickTile(Icons.Rounded.PowerSettingsNew, "退出远控") { onExitRemote() }
            if (!controller.viewOnly) {
                RemoteQuickTile(Icons.Rounded.VisibilityOff, "隐藏底栏") {
                    onCloseDrawer()
                    controller.toolbarCollapsed = true
                }
            }
            RemoteQuickTile(Icons.Rounded.ScreenRotation, "旋转屏幕") { onRotateScreen() }
            RemoteQuickTile(
                icon = if (controller.soundEnabled) Icons.Rounded.VolumeUp else Icons.Rounded.VolumeOff,
                label = "声音",
                active = controller.soundEnabled,
            ) { onToggleSound() }
            RemoteQuickTile(
                icon = Icons.Rounded.Visibility,
                label = "仅观看",
                active = controller.viewOnly,
            ) {
                controller.viewOnly = !controller.viewOnly
                controller.inlineToast = if (controller.viewOnly) "已进入仅观看模式（禁止误触输入）" else "已恢复远程操控"
            }
            RemoteQuickTile(Icons.Rounded.PictureInPictureAlt, "小窗模式", active = controller.isPipMode) {
                onCloseDrawer()
                onEnterPip()
            }
            if (!controller.viewOnly) {
                RemoteQuickTile(Icons.Rounded.Fullscreen, "全屏窗口", active = controller.fullscreenWindowGuideActive) {
                    controller.fullscreenWindowGuideActive = !controller.fullscreenWindowGuideActive
                    onCloseDrawer()
                    controller.inlineToast = if (controller.fullscreenWindowGuideActive) {
                        "请将鼠标移至并点击需要全屏的窗口或再点取消全屏"
                    } else {
                        "已退出全屏窗口引导"
                    }
                }
                if (controller.quickSwitchScreenInTopBar) {
                    RemoteQuickTile(Icons.Rounded.Monitor, "切换屏幕") { controller.cycleNextDisplay() }
                }
                if (controller.micQuickBarVisible) {
                    RemoteQuickTile(Icons.Rounded.Mic, "麦克风", active = controller.micActive) {
                        controller.micActive = !controller.micActive
                        controller.inlineToast = if (controller.micActive) "远程麦克风已开启" else "远程麦克风已关闭"
                    }
                }
            }
        }

        // 3. Req 14 & Item 2: Removed redundant "操作" title; hide control sections in Watch-Only Mode
        if (!controller.viewOnly) {
            RemoteCardGroup {
                RemoteSwitchRow(
                    title = "启用按键映射",
                    icon = Icons.Rounded.KeyboardCommandKey,
                    checked = controller.keymapEnabled,
                    onCheckedChange = {
                        controller.keymapEnabled = it
                        if (it) onRequestExpand()
                        controller.persist()
                    },
                )
                AnimatedVisibility(visible = controller.keymapEnabled) {
                    Column {
                        RemoteRowDivider()
                        RemoteNavRow(
                            title = "切换操控方案",
                            subtitle = "当前方案：${keymapStore.activeProfile.name}",
                        ) { onPush(DrawerRoute.KEYMAP_PROFILES) }
                        RemoteRowDivider()
                        RemoteNavRow(title = "键位编辑") {
                            onCloseDrawer()
                            controller.showKeymapEditor = true
                        }
                        RemoteRowDivider()
                        RemoteNavRow(title = "其他设置") { onPush(DrawerRoute.KEYMAP_OTHER) }
                    }
                }
            }

            RemoteCardGroup {
                Box(modifier = Modifier.padding(10.dp)) {
                    RemoteSegmentedBar(
                        options = listOf("屏幕触控" to null, "鼠标指针" to null),
                        selectedIndex = if (controller.inputMode == ControlInputMode.TOUCH) 0 else 1,
                        onSelect = { idx ->
                            controller.inputMode = if (idx == 0) ControlInputMode.TOUCH else ControlInputMode.MOUSE_POINTER
                            controller.persist()
                        },
                    )
                }
                RemoteRowDivider()
                if (controller.inputMode == ControlInputMode.MOUSE_POINTER) {
                    RemoteSwitchRow(
                        title = "显示鼠标按键",
                        checked = controller.showMouseButtons,
                        onCheckedChange = {
                            controller.showMouseButtons = it
                            controller.persist()
                        },
                    )
                    RemoteRowDivider()
                    RemoteSliderCardRow(
                        title = "指针移动速度",
                        value = controller.pointerSpeed,
                        valueRange = 0.4f..2.5f,
                        valueLabel = String.format("%.1fx", controller.pointerSpeed),
                        onValueChange = {
                            controller.pointerSpeed = it
                            controller.persist()
                        },
                    )
                } else {
                    RemoteSwitchRow(
                        title = "平板触控模式",
                        subtitle = "支持多点触控，建议玩原神、杀戮尖塔等游戏触屏操作时开启。",
                        checked = controller.tabletTouchMode,
                        onCheckedChange = {
                            controller.tabletTouchMode = it
                            controller.persist()
                        },
                    )
                    RemoteRowDivider()
                    RemoteSwitchRow(
                        title = "虚拟鼠标",
                        checked = controller.virtualMouseInTouch,
                        onCheckedChange = {
                            controller.virtualMouseInTouch = it
                            controller.persist()
                        },
                    )
                }
            }
        } else {
            Text(
                "当前处于仅观看模式，已隐藏所有操控键位与输入功能；如需操作请关闭上方「仅观看」。",
                color = RemoteColors.TextSecondary,
                fontSize = 11.5.sp,
                modifier = Modifier.padding(vertical = 2.dp),
            )
        }

        // 4. Secondary Settings Entries
        RemoteCardGroup {
            RemoteNavRow("画质", icon = Icons.Rounded.HighQuality) { onPush(DrawerRoute.QUALITY) }
            RemoteRowDivider()
            RemoteNavRow("屏幕", icon = Icons.Rounded.DesktopWindows) { onPush(DrawerRoute.SCREEN) }
            if (!controller.viewOnly) {
                RemoteRowDivider()
                RemoteNavRow("外设", icon = Icons.Rounded.Usb) { onPush(DrawerRoute.PERIPHERALS) }
                RemoteRowDivider()
                RemoteNavRow(
                    title = "安全",
                    icon = Icons.Rounded.Shield,
                    highlightColor = if (controller.privacyAttentionNeeded) RemoteColors.WarningOrange else null,
                ) { onPush(DrawerRoute.SECURITY) }
                RemoteRowDivider()
                RemoteNavRow("工具", icon = Icons.Rounded.Build) { onPush(DrawerRoute.TOOLS) }
            }
            RemoteRowDivider()
            RemoteNavRow("更多", icon = Icons.Rounded.GridView) { onPush(DrawerRoute.MORE) }
        }

        // 5. System Quick Actions Card (hidden in Watch-Only mode)
        if (!controller.viewOnly) {
            RemoteCardGroup {
                RemoteNavRow("系统快捷操作", icon = Icons.Rounded.Window) { onPush(DrawerRoute.SYSTEM_ACTIONS) }
            }
        }

        Spacer(Modifier.height(10.dp))
    }
}

@Composable
private fun KeymapProfilesSubPage(store: KeymapProfileStore, onBack: () -> Unit) {
    Column(modifier = Modifier.fillMaxSize()) {
        RemoteDrawerHeader("切换操控方案", onBack)
        Column(
            modifier = Modifier.fillMaxSize().verticalScroll(rememberScrollState()).padding(14.dp),
            verticalArrangement = Arrangement.spacedBy(10.dp),
        ) {
            RemoteCardGroup {
                store.profiles.forEachIndexed { i, p ->
                    val active = p.id == store.activeProfileId
                    Row(
                        modifier = Modifier
                            .fillMaxWidth()
                            .background(if (active) RemoteColors.PrimaryBlue else Color.Transparent)
                            .clickable { store.selectProfile(p.id); onBack() }
                            .padding(horizontal = 14.dp, vertical = 14.dp),
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        Column(Modifier.weight(1f)) {
                            Text(p.name, color = Color.White, fontSize = 14.5.sp, fontWeight = FontWeight.Medium)
                            Text("${p.widgets.size} 个虚拟控件 · 3D视角${if (p.camera3D.enabled) "开" else "关"}", color = Color(0xCCFFFFFF), fontSize = 11.5.sp)
                        }
                        if (active) Icon(Icons.Rounded.Check, contentDescription = null, tint = Color.White)
                    }
                    if (i < store.profiles.lastIndex) RemoteRowDivider()
                }
            }
        }
    }
}

@Composable
private fun KeymapOtherSettingsSubPage(controller: RemoteSessionController, onBack: () -> Unit) {
    Column(modifier = Modifier.fillMaxSize()) {
        RemoteDrawerHeader("其他设置", onBack)
        Column(
            modifier = Modifier.fillMaxSize().verticalScroll(rememberScrollState()).padding(14.dp),
            verticalArrangement = Arrangement.spacedBy(10.dp),
        ) {
            RemoteSectionTitle("基础设置")
            RemoteCardGroup {
                RemoteSliderCardRow("按键透明度", controller.keymapOpacity, 0.25f..1.0f, "${(controller.keymapOpacity * 100).toInt()}%") {
                    controller.keymapOpacity = it; controller.persist()
                }
                RemoteRowDivider()
                RemoteSliderCardRow("按键放大", controller.keymapScale, 0.7f..1.4f, "${(controller.keymapScale * 100).toInt()}%") {
                    controller.keymapScale = it; controller.persist()
                }
                RemoteRowDivider()
                RemoteSliderCardRow("镜头灵敏度", controller.cameraSensitivity, 0.3f..2.5f, String.format("%.1fx", controller.cameraSensitivity)) {
                    controller.cameraSensitivity = it; controller.persist()
                }
                RemoteRowDivider()
                RemoteSwitchRow("双指缩放", controller.pinchZoomEnabled, { controller.pinchZoomEnabled = it; controller.persist() })
            }
            RemoteSectionTitle("操作反馈")
            RemoteCardGroup {
                RemoteSwitchRow("点击按键时震动", controller.keyClickHaptic, { controller.keyClickHaptic = it; controller.persist() })
                RemoteRowDivider()
                RemoteSwitchRow("模拟手柄震动反馈", controller.gamepadRumbleHaptic, { controller.gamepadRumbleHaptic = it; controller.persist() })
            }
        }
    }
}

@Composable
private fun QualitySubPage(
    controller: RemoteSessionController,
    onToggleRelayReconnect: (Boolean) -> Unit,
    onBack: () -> Unit,
) {
    val fpsOptions = listOf(30, 60, 90, 144)
    Column(modifier = Modifier.fillMaxSize()) {
        RemoteDrawerHeader("画质", onBack)
        Column(
            modifier = Modifier.fillMaxSize().verticalScroll(rememberScrollState()).padding(14.dp),
            verticalArrangement = Arrangement.spacedBy(12.dp),
        ) {
            RemoteSectionTitle("场景意图")
            RemoteSegmentedBar(
                options = listOf("智能" to null, "办公锐利" to null, "电竞极速" to null, "省电" to null),
                selectedIndex = controller.qualityIntentMode.coerceIn(0, 3),
                onSelect = {
                    controller.qualityIntentMode = it
                    when (it) {
                        1 -> if (controller.targetFps > 60) controller.targetFps = 60
                        2 -> if (controller.targetFps < 90) controller.targetFps = 90
                        3 -> controller.targetFps = 30
                        else -> if (controller.targetFps < 60) controller.targetFps = 60
                    }
                    controller.pushQualityToHost()
                },
            )

            RemoteSectionTitle("帧率与画面")
            RemoteSegmentedBar(
                options = fpsOptions.map { "${it}帧" to null },
                selectedIndex = fpsOptions.indexOf(controller.targetFps).coerceAtLeast(0),
                onSelect = {
                    controller.targetFps = fpsOptions[it]
                    controller.pushQualityToHost()
                },
            )

            RemoteCardGroup(backgroundColor = RemoteColors.SegmentTrack) {
                Column(modifier = Modifier.padding(4.dp), verticalArrangement = Arrangement.spacedBy(6.dp)) {
                    RemoteSegmentedBar(
                        options = listOf("预设画质" to null, "自定义码率" to null),
                        selectedIndex = if (controller.customBitrateMode) 1 else 0,
                        onSelect = {
                            controller.customBitrateMode = (it == 1)
                            controller.pushQualityToHost()
                        },
                    )
                    if (!controller.customBitrateMode) {
                        RemoteSegmentedBar(
                            options = QualityPreset.entries.map { it.label to it.subLabel },
                            selectedIndex = controller.qualityPreset.ordinal,
                            onSelect = {
                                controller.qualityPreset = QualityPreset.entries[it]
                                controller.pushQualityToHost()
                            },
                            height = 48.dp,
                        )
                    } else {
                        RemoteSliderCardRow(
                            title = "峰值码率",
                            value = controller.customBitrateKbps.toFloat(),
                            valueRange = 2000f..50000f,
                            valueLabel = "${controller.customBitrateKbps}Kbps",
                            onValueChange = {
                                controller.customBitrateKbps = (it / 500f).toInt() * 500
                                controller.pushQualityToHost()
                            },
                        )
                    }
                }
            }

            Text(
                text = "使用流量时，预估消耗：${controller.estimatedMbPerMin} MB/分钟",
                color = RemoteColors.TextSecondary,
                fontSize = 12.sp,
                modifier = Modifier.padding(start = 4.dp),
            )

            RemoteSegmentedBar(
                options = listOf("常规" to null, "真彩" to null),
                selectedIndex = if (controller.trueColor444) 1 else 0,
                onSelect = {
                    controller.trueColor444 = (it == 1)
                    controller.pushQualityToHost()
                },
            )

            RemoteCardGroup {
                RemoteSwitchRow(
                    title = "使用中转改善网络",
                    icon = Icons.Rounded.SwapHoriz,
                    subtitle = if (controller.allowPureRelay) {
                        "优先借助中转辅助 P2P 打洞降低延迟、提升帧率与画质；P2P 完全不可用时自动切换纯中转。仅本次远控生效，退出自动关闭。"
                    } else {
                        "优先借助中转辅助 P2P 打洞提速；中转服务维护中，暂不切换纯中转。仅本次远控生效，退出自动关闭。"
                    },
                    checked = controller.forceRelayBoost,
                    onCheckedChange = {
                        controller.forceRelayBoost = it
                        onToggleRelayReconnect(it)
                    },
                )
            }
        }
    }
}

@Composable
private fun ScreenSubPage(
    controller: RemoteSessionController,
    onPush: (DrawerRoute) -> Unit,
    onBack: () -> Unit,
) {
    val activeDisp = controller.displays.firstOrNull { it.index == controller.activeDisplayIndex }
    val curResText = if (activeDisp != null) "${activeDisp.width} × ${activeDisp.height}" else "1920 × 1080"

    Column(modifier = Modifier.fillMaxSize()) {
        RemoteDrawerHeader("屏幕", onBack)
        Column(
            modifier = Modifier.fillMaxSize().verticalScroll(rememberScrollState()).padding(14.dp),
            verticalArrangement = Arrangement.spacedBy(10.dp),
        ) {
            RemoteSectionTitle("多显示屏管理")
            RemoteCardGroup {
                val list = if (controller.displays.isNotEmpty()) controller.displays else listOf(
                    RemoteDisplayItem(0, "DISPLAY1", "主显示器 1", 1920, 1080, 60, 100, true, false)
                )
                list.forEachIndexed { idx, disp ->
                    val sel = disp.index == controller.activeDisplayIndex
                    Row(
                        modifier = Modifier
                            .fillMaxWidth()
                            .background(if (sel) Color(0xFF4B4E56) else Color.Transparent)
                            .clickable { controller.switchDisplay(disp.index) }
                            .padding(horizontal = 14.dp, vertical = 13.dp),
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        Box(
                            modifier = Modifier
                                .size(14.dp)
                                .clip(CircleShape)
                                .background(if (sel) RemoteColors.PrimaryBlue else Color(0xFF282B33)),
                            contentAlignment = Alignment.Center,
                        ) {
                            if (sel) Box(Modifier.size(5.dp).clip(CircleShape).background(Color.White))
                        }
                        Spacer(Modifier.width(10.dp))
                        Text(disp.friendlyName, color = Color.White, fontSize = 14.5.sp, fontWeight = FontWeight.Medium)
                        if (disp.isVirtual) {
                            Spacer(Modifier.width(6.dp))
                            Text("虚拟超级屏", color = RemoteColors.PrimaryBlue, fontSize = 11.sp)
                        }
                    }
                    RemoteRowDivider()
                }
                // Encoding scale FIRST (recommended): adapts stream size without touching Host physical resolution/Hz
                RemoteNavRow("编码缩放", valueText = if (controller.selectedScalePct == 100) "推荐 100% · 保高刷" else "${controller.selectedScalePct}% · 不改物理屏") {
                    onPush(DrawerRoute.SCREEN_SCALE)
                }
                RemoteRowDivider()
                RemoteNavRow("物理分辨率", valueText = curResText) { onPush(DrawerRoute.SCREEN_RESOLUTION) }
            }

            val ctx = androidx.compose.ui.platform.LocalContext.current
            val dm = ctx.resources.displayMetrics
            val devLong = maxOf(dm.widthPixels, dm.heightPixels)
            val devShort = minOf(dm.widthPixels, dm.heightPixels)
            val hostPhysHz = controller.hostPhysicalRefreshHz()
            val vddHzText = if (controller.vddRefreshHz <= 0) "继承主机 ${hostPhysHz}Hz" else "${controller.vddRefreshHz}Hz"
            val vddLabel = when {
                controller.vddStatus == "active" && controller.vddSoloActive -> "虚拟超级屏 · 独占熄屏中"
                controller.vddStatus == "active" -> "虚拟超级屏 · 运行中"
                controller.vddStatus == "ready" -> "虚拟超级屏 · 驱动就绪"
                else -> "虚拟超级屏 · 需安装驱动"
            }
            RemoteSectionTitle(vddLabel)
            RemoteCardGroup {
                Column(Modifier.fillMaxWidth().padding(horizontal = 14.dp, vertical = 10.dp)) {
                    Text("超级屏刷新率（默认继承被控电脑高刷）", color = Color(0xCCFFFFFF), fontSize = 12.sp)
                    Spacer(Modifier.height(6.dp))
                    Row(horizontalArrangement = Arrangement.spacedBy(5.dp), modifier = Modifier.fillMaxWidth()) {
                        listOf(0 to "跟随电脑", 60 to "60", 120 to "120", 144 to "144", 165 to "165", 240 to "240").forEach { (hz, lbl) ->
                            val sel = controller.vddRefreshHz == hz
                            Box(
                                modifier = Modifier
                                    .weight(if (hz == 0) 1.55f else 1f)
                                    .height(30.dp)
                                    .clip(RoundedCornerShape(8.dp))
                                    .background(if (sel) RemoteColors.PrimaryBlue else Color(0xFF282B33))
                                    .clickable {
                                        controller.vddRefreshHz = hz
                                        controller.persist()
                                    },
                                contentAlignment = Alignment.Center,
                            ) {
                                Text(lbl, color = Color.White, fontSize = 11.5.sp, fontWeight = if (sel) FontWeight.SemiBold else FontWeight.Normal)
                            }
                        }
                    }
                }
                RemoteRowDivider()
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .clickable { controller.createVirtualDisplay(devLong, devShort, controller.vddRefreshHz, solo = false) }
                        .padding(horizontal = 14.dp, vertical = 12.dp),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    Column(Modifier.weight(1f)) {
                        Text("开启扩展虚拟超级屏", color = Color.White, fontSize = 14.5.sp, fontWeight = FontWeight.Medium)
                        Text("按本机分辨率 (${devLong}×${devShort} · $vddHzText) 1:1 扩展无黑边", color = Color(0x99FFFFFF), fontSize = 11.5.sp)
                    }
                }
                RemoteRowDivider()
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .clickable { controller.createVirtualDisplay(devLong, devShort, controller.vddRefreshHz, solo = true) }
                        .padding(horizontal = 14.dp, vertical = 12.dp),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    Column(Modifier.weight(1f)) {
                        Text("独占虚拟屏（硬件熄屏防窥）", color = if (controller.vddSoloActive) RemoteColors.PrimaryBlue else Color.White, fontSize = 14.5.sp, fontWeight = FontWeight.Medium)
                        Text("断开远端实体显示器输出，断连/崩溃自动恢复", color = Color(0x99FFFFFF), fontSize = 11.5.sp)
                    }
                }
                if (controller.vddStatus == "active" || controller.displays.any { it.isVirtual }) {
                    RemoteRowDivider()
                    Row(
                        modifier = Modifier
                            .fillMaxWidth()
                            .clickable { controller.destroyVirtualDisplays() }
                            .padding(horizontal = 14.dp, vertical = 11.dp),
                        horizontalArrangement = Arrangement.Center,
                    ) {
                        Text("关闭虚拟超级屏 / 恢复实体屏", color = Color(0xFFFF6B6B), fontSize = 13.5.sp, fontWeight = FontWeight.Medium)
                    }
                }
            }

            RemoteCardGroup {
                RemoteSwitchRow(
                    title = "快速切换屏幕",
                    icon = Icons.Rounded.SwitchVideo,
                    subtitle = "开启后可在【操作】顶部快捷栏快速切换下一个屏幕。",
                    checked = controller.quickSwitchScreenInTopBar,
                    onCheckedChange = {
                        controller.quickSwitchScreenInTopBar = it
                        controller.persist()
                    },
                )
            }
            RemoteCardGroup {
                RemoteSwitchRow(
                    title = "自适应防遮挡",
                    icon = Icons.Rounded.StayCurrentLandscape,
                    subtitle = "开启后，底部露出显示屏分辨率的画面将会避开摄像头等遮挡区域。",
                    checked = controller.adaptiveNotchAvoidance,
                    onCheckedChange = {
                        controller.adaptiveNotchAvoidance = it
                        controller.persist()
                    },
                )
            }
        }
    }
}

@Composable
private fun ScreenResolutionSubPage(controller: RemoteSessionController, onBack: () -> Unit) {
    val cfg = LocalConfiguration.current
    val phoneW = (cfg.screenWidthDp * cfg.densityDpi / 160).coerceAtLeast(1080)
    val phoneH = (cfg.screenHeightDp * cfg.densityDpi / 160).coerceAtLeast(1920)
    val landW = maxOf(phoneW, phoneH)
    val landH = minOf(phoneW, phoneH)

    val activeDisp = controller.displays.firstOrNull { it.index == controller.activeDisplayIndex } ?: controller.displays.firstOrNull()
    val hostNativeW = activeDisp?.nativeWidth?.takeIf { it > 0 } ?: activeDisp?.width ?: 1920
    val hostNativeH = activeDisp?.nativeHeight?.takeIf { it > 0 } ?: activeDisp?.height ?: 1080
    val curSpec = activeDisp?.let { "${it.width}x${it.height}" } ?: controller.selectedResolution
    val hostModes = if (activeDisp != null && activeDisp.supportedModes.isNotEmpty()) {
        activeDisp.supportedModes.mapNotNull { m ->
            val p = m.split("x")
            if (p.size == 2) {
                val w = p[0].toIntOrNull()
                val h = p[1].toIntOrNull()
                if (w != null && h != null) Triple(m, "$w × $h", w to h) else null
            } else null
        }
    } else {
        listOf(
            Triple("2560x1600", "2560 × 1600", 2560 to 1600),
            Triple("2560x1440", "2560 × 1440", 2560 to 1440),
            Triple("1920x1200", "1920 × 1200", 1920 to 1200),
            Triple("1920x1080", "1920 × 1080", 1920 to 1080),
            Triple("1680x1050", "1680 × 1050", 1680 to 1050),
            Triple("1600x900", "1600 × 900", 1600 to 900),
            Triple("1280x720", "1280 × 720", 1280 to 720),
        )
    }
    val options = listOf(
        Triple("FOLLOW_HOST", "恢复被控端原生 ($hostNativeW × $hostNativeH)", hostNativeW to hostNativeH),
        Triple("FOLLOW_DEVICE", "适配手机屏幕比例 ($landW × $landH)", landW to landH),
    ) + hostModes

    Column(modifier = Modifier.fillMaxSize()) {
        RemoteDrawerHeader("分辨率", onBack)
        Column(modifier = Modifier.fillMaxSize().verticalScroll(rememberScrollState()).padding(14.dp)) {
            RemoteCardGroup {
                options.forEachIndexed { idx, (key, label, wh) ->
                    val sel = (key == "FOLLOW_HOST" && curSpec == "${hostNativeW}x${hostNativeH}" && controller.selectedResolution == "FOLLOW_HOST") ||
                        (key != "FOLLOW_HOST" && (curSpec == key || controller.selectedResolution == key))
                    Row(
                        modifier = Modifier
                            .fillMaxWidth()
                            .background(if (sel) RemoteColors.PrimaryBlue else Color.Transparent)
                            .clickable {
                                controller.applyResolution(key, wh.first, wh.second)
                                controller.inlineToast = if (key == "FOLLOW_HOST") "已恢复原生分辨率 ${wh.first}×${wh.second}" else "已切换分辨率至 ${wh.first}×${wh.second}"
                                onBack()
                            }
                            .padding(horizontal = 14.dp, vertical = 13.dp),
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        Text(label, color = Color.White, fontSize = 14.sp, modifier = Modifier.weight(1f))
                        if (sel) Icon(Icons.Rounded.Check, contentDescription = null, tint = Color.White, modifier = Modifier.size(18.dp))
                    }
                    if (idx < options.lastIndex) RemoteRowDivider()
                }
            }
        }
    }
}

@Composable
private fun ScreenScaleSubPage(controller: RemoteSessionController, onBack: () -> Unit) {
    val scales = listOf(100 to "100% (原生清晰)", 85 to "85% (均衡省流)", 75 to "75% (流畅优先)", 50 to "50% (弱网极速)")
    Column(modifier = Modifier.fillMaxSize()) {
        RemoteDrawerHeader("编码画面缩放", onBack)
        Column(modifier = Modifier.fillMaxSize().verticalScroll(rememberScrollState()).padding(12.dp)) {
            RemoteCardGroup {
                scales.forEachIndexed { idx, (pct, label) ->
                    val sel = controller.selectedScalePct == pct
                    Row(
                        modifier = Modifier
                            .fillMaxWidth()
                            .background(if (sel) RemoteColors.PrimaryBlue else Color.Transparent)
                            .clickable {
                                controller.selectedScalePct = pct
                                controller.pushQualityToHost()
                                controller.inlineToast = "已同步画面缩放比例 $pct%"
                                onBack()
                            }
                            .padding(horizontal = 12.dp, vertical = 11.dp),
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        Text(label, color = Color.White, fontSize = 13.5.sp, modifier = Modifier.weight(1f))
                        if (sel) Icon(Icons.Rounded.Check, contentDescription = null, tint = Color.White, modifier = Modifier.size(17.dp))
                    }
                    if (idx < scales.lastIndex) RemoteRowDivider()
                }
            }
        }
    }
}

@Composable
private fun PeripheralsSubPage(
    controller: RemoteSessionController,
    onPush: (DrawerRoute) -> Unit,
    onBack: () -> Unit,
) {
    Column(modifier = Modifier.fillMaxSize()) {
        RemoteDrawerHeader("外设", onBack)
        Column(
            modifier = Modifier.fillMaxSize().verticalScroll(rememberScrollState()).padding(12.dp),
            verticalArrangement = Arrangement.spacedBy(10.dp),
        ) {
            RemoteCardGroup {
                RemoteNavRow("手柄", icon = Icons.Rounded.SportsEsports, valueText = if (controller.connectedGamepadCount > 0) "${controller.connectedGamepadCount}个" else "无") {
                    onPush(DrawerRoute.PERIPH_GAMEPAD)
                }
                RemoteRowDivider()
                RemoteNavRow("键盘", icon = Icons.Rounded.Keyboard, valueText = controller.connectedKeyboardName) {
                    onPush(DrawerRoute.PERIPH_KEYBOARD)
                }
                RemoteRowDivider()
                RemoteNavRow("鼠标", icon = Icons.Rounded.Mouse, valueText = controller.connectedMouseName) {
                    controller.inlineToast = "接入蓝牙/OTG 鼠标后自动透传原生指针"
                }
            }
            RemoteCardGroup {
                RemoteSwitchRow(
                    title = "实时麦克风传声",
                    icon = Icons.Rounded.Mic,
                    subtitle = "将手机麦克风 48kHz 音频加密实时传输至被控电脑播放。",
                    checked = controller.micActive,
                    onCheckedChange = {
                        controller.micActive = it
                    },
                )
                RemoteRowDivider()
                RemoteSwitchRow(
                    title = "在顶部快捷栏显示麦克风",
                    icon = Icons.Rounded.MicNone,
                    checked = controller.micQuickBarVisible,
                    onCheckedChange = {
                        controller.micQuickBarVisible = it
                        controller.persist()
                    },
                )
            }
        }
    }
}

@Composable
private fun PeripheralInfoSubPage(title: String, emptyLabel: String, detail: String, onBack: () -> Unit) {
    Column(modifier = Modifier.fillMaxSize()) {
        RemoteDrawerHeader(title, onBack)
        Column(modifier = Modifier.fillMaxSize().padding(14.dp), verticalArrangement = Arrangement.spacedBy(12.dp)) {
            RemoteCardGroup {
                Row(
                    modifier = Modifier.fillMaxWidth().padding(20.dp),
                    horizontalArrangement = Arrangement.Center,
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    Icon(Icons.Rounded.Info, contentDescription = null, tint = RemoteColors.TextSecondary, modifier = Modifier.size(18.dp))
                    Spacer(Modifier.width(8.dp))
                    Text(emptyLabel, color = RemoteColors.TextSecondary, fontSize = 13.5.sp)
                }
            }
            Text(detail, color = RemoteColors.TextSecondary, fontSize = 12.sp, lineHeight = 17.sp)
        }
    }
}

@Composable
private fun SecuritySubPage(
    controller: RemoteSessionController,
    onOpenAutoUnlockDialog: () -> Unit,
    onPushPrivacy: () -> Unit,
    onBack: () -> Unit,
) {
    Column(modifier = Modifier.fillMaxSize()) {
        RemoteDrawerHeader("安全", onBack)
        Column(
            modifier = Modifier.fillMaxSize().verticalScroll(rememberScrollState()).padding(14.dp),
            verticalArrangement = Arrangement.spacedBy(10.dp),
        ) {
            RemoteCardGroup {
                RemoteSwitchRow(
                    title = "自动解锁被控端",
                    icon = Icons.Rounded.LockOpen,
                    subtitle = "输入 Windows 开机密码可快速解锁。Qlink 仅在本地保存锁屏密码，绝不上传至云端。",
                    actionLinkText = if (controller.autoUnlockPassword.isEmpty()) "设置密码" else "修改密码 / 立即解锁",
                    onActionLinkClick = onOpenAutoUnlockDialog,
                    checked = controller.autoUnlockEnabled,
                    onCheckedChange = {
                        if (it && controller.autoUnlockPassword.isEmpty()) {
                            onOpenAutoUnlockDialog()
                        } else {
                            controller.autoUnlockEnabled = it
                            controller.persist()
                            if (it) controller.triggerAutoUnlockIfConfigured()
                        }
                    },
                )
            }
            RemoteCardGroup {
                RemoteSwitchRow(
                    title = "远控结束后，被控端锁屏",
                    icon = Icons.Rounded.Lock,
                    checked = controller.lockOnDisconnect,
                    onCheckedChange = { controller.applyLockOnDisconnect(it) },
                )
            }
            // Host Mute card with seamless expanded child toggle!
            RemoteCardGroup {
                RemoteSwitchRow(
                    title = "被控端静音运行",
                    icon = Icons.Rounded.VolumeOff,
                    subtitle = if (controller.hostMuted) "被控端已静音。关闭后恢复被控端声音设置。" else "开启后被控电脑物理扬声器自动静音，手机端仍可正常听声。",
                    checked = controller.hostMuted,
                    onCheckedChange = { controller.applyHostMute(it) },
                )
                AnimatedVisibility(visible = controller.hostMuted) {
                    Column(modifier = Modifier.background(RemoteColors.CardSurfaceAlt)) {
                        RemoteRowDivider()
                        RemoteSwitchRow(
                            title = "远程结束后，恢复被控端声音设置",
                            checked = controller.restoreHostSoundOnExit,
                            onCheckedChange = { controller.applyRestoreMuteOnExit(it) },
                        )
                    }
                }
            }
            RemoteCardGroup {
                RemoteNavRow(
                    title = "被控端防窥模式",
                    icon = Icons.Rounded.VisibilityOff,
                    valueText = controller.privacyMode.label,
                ) { onPushPrivacy() }
            }
            RemoteCardGroup {
                RemoteSwitchRow(
                    title = "同步剪贴板",
                    icon = Icons.Rounded.ContentCopy,
                    subtitle = "开启后可与被控端通过 E2EE 通道互相复制粘贴文本。",
                    checked = controller.clipboardSyncEnabled,
                    onCheckedChange = {
                        controller.clipboardSyncEnabled = it
                        controller.persist()
                    },
                )
            }
        }
    }
}

@Composable
private fun SecurityPrivacySubPage(controller: RemoteSessionController, onBack: () -> Unit) {
    Column(modifier = Modifier.fillMaxSize()) {
        RemoteDrawerHeader("被控端防窥模式", onBack)
        Column(
            modifier = Modifier
                .fillMaxSize()
                .verticalScroll(rememberScrollState())
                .padding(14.dp),
            verticalArrangement = Arrangement.spacedBy(12.dp),
        ) {
            RemoteCardGroup {
                PrivacyMode.entries.forEachIndexed { idx, mode ->
                    val sel = controller.privacyMode == mode
                    Row(
                        modifier = Modifier
                            .fillMaxWidth()
                            .clickable {
                                controller.applyPrivacyMode(mode)
                                controller.inlineToast = "防窥模式已切换为：${mode.label}"
                            }
                            .padding(horizontal = 14.dp, vertical = 14.dp),
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        Box(
                            modifier = Modifier
                                .size(16.dp)
                                .clip(CircleShape)
                                .background(if (sel) RemoteColors.PrimaryBlue else Color(0xFF282B33)),
                            contentAlignment = Alignment.Center,
                        ) {
                            if (sel) Box(Modifier.size(6.dp).clip(CircleShape).background(Color.White))
                        }
                        Spacer(Modifier.width(12.dp))
                        Text(mode.label, color = Color.White, fontSize = 14.5.sp)
                    }
                    if (idx < PrivacyMode.entries.lastIndex) RemoteRowDivider()
                }
            }

            AnimatedVisibility(visible = controller.privacyMode == PrivacyMode.PRIVACY_SCREEN) {
                Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
                    Text(
                        "屏保壁纸风格",
                        color = RemoteColors.TextSecondary,
                        fontSize = 12.sp,
                        fontWeight = FontWeight.Medium,
                        modifier = Modifier.padding(start = 4.dp),
                    )
                    RemoteCardGroup {
                        PrivacyWallpaper.entries.chunked(2).forEachIndexed { rowIdx, pair ->
                            Row(
                                modifier = Modifier
                                    .fillMaxWidth()
                                    .padding(horizontal = 8.dp, vertical = 6.dp),
                                horizontalArrangement = Arrangement.spacedBy(8.dp),
                            ) {
                                pair.forEach { wp ->
                                    val selected = controller.privacyWallpaper == wp
                                    Row(
                                        modifier = Modifier
                                            .weight(1f)
                                            .clip(RoundedCornerShape(10.dp))
                                            .background(
                                                if (selected) RemoteColors.PrimaryBlue.copy(alpha = 0.22f)
                                                else RemoteColors.CardSurfaceAlt
                                            )
                                            .clickable {
                                                controller.applyPrivacyWallpaper(wp)
                                                controller.inlineToast = "隐私屏保已切换为「${wp.label}」"
                                            }
                                            .padding(horizontal = 10.dp, vertical = 10.dp),
                                        verticalAlignment = Alignment.CenterVertically,
                                        horizontalArrangement = Arrangement.spacedBy(8.dp),
                                    ) {
                                        Box(
                                            modifier = Modifier
                                                .size(12.dp)
                                                .clip(CircleShape)
                                                .background(Color(wp.accentHex))
                                        )
                                        Text(
                                            wp.label,
                                            color = if (selected) Color(0xFF60ACFF) else Color.White,
                                            fontSize = 13.sp,
                                            fontWeight = if (selected) FontWeight.SemiBold else FontWeight.Normal,
                                            modifier = Modifier.weight(1f),
                                        )
                                        if (selected) {
                                            Icon(
                                                Icons.Rounded.Check,
                                                contentDescription = null,
                                                tint = RemoteColors.PrimaryBlue,
                                                modifier = Modifier.size(15.dp),
                                            )
                                        }
                                    }
                                }
                                if (pair.size == 1) Spacer(Modifier.weight(1f))
                            }
                            if (rowIdx < (PrivacyWallpaper.entries.size + 1) / 2 - 1) {
                                RemoteRowDivider()
                            }
                        }
                    }
                }
            }
        }
    }
}

@Composable
private fun ToolsSubPage(
    controller: RemoteSessionController,
    onEnterPip: () -> Unit,
    onCloseDrawer: () -> Unit,
    onBack: () -> Unit,
) {
    Column(modifier = Modifier.fillMaxSize()) {
        RemoteDrawerHeader("工具", onBack)
        Column(
            modifier = Modifier.fillMaxSize().verticalScroll(rememberScrollState()).padding(14.dp),
            verticalArrangement = Arrangement.spacedBy(10.dp),
        ) {
            RemoteCardGroup {
                RemoteNavRow("文件传输", icon = Icons.Rounded.FolderCopy) {
                    onCloseDrawer()
                    controller.showFileTransferModal = true
                }
                RemoteRowDivider()
                RemoteSwitchRow(
                    title = "小窗模式",
                    icon = Icons.Rounded.PictureInPictureAlt,
                    checked = controller.isPipMode,
                    onCheckedChange = {
                        onCloseDrawer()
                        onEnterPip()
                    },
                )
            }
            RemoteSectionTitle("Qlink 原生效率套件 (QUIC 多流直通)")
            RemoteCardGroup {
                RemoteNavRow(
                    title = "远程终端 (ConPTY)",
                    icon = Icons.Rounded.Terminal,
                    subtitle = "复用当前加密隧道直连被控端持久化 PowerShell/CMD 终端",
                ) {
                    onCloseDrawer()
                    controller.showTerminalModal = true
                }
                RemoteRowDivider()
                RemoteNavRow(
                    title = "端口映射 / 内网穿透",
                    icon = Icons.Rounded.Lan,
                    subtitle = if (controller.portForwards.isEmpty()) "将电脑内网服务安全映射到手机本地端口" else "运行中 ${controller.portForwards.size} 条加密隧道",
                ) {
                    onCloseDrawer()
                    controller.showPortForwardModal = true
                }
            }
            RemoteSectionTitle("被控电脑快捷打开")
            RemoteCardGroup {
                val apps = listOf(
                    Triple("资源管理器", Icons.Rounded.Folder, "explorer.exe"),
                    Triple("记事本", Icons.Rounded.Description, "notepad.exe"),
                    Triple("计算器", Icons.Rounded.Calculate, "calc.exe"),
                    Triple("任务管理器", Icons.Rounded.DeveloperBoard, "taskmgr.exe"),
                    Triple("系统设置", Icons.Rounded.Settings, "ms-settings:"),
                )
                apps.forEachIndexed { idx, (label, icon, cmd) ->
                    RemoteNavRow(label, icon = icon) {
                        controller.nativeClient.sendHostCommand(io.qlink.viewer.QlinkNative.HOST_ACTION_LAUNCH_APP, true, cmd)
                        controller.inlineToast = "已在电脑启动 $label"
                    }
                    if (idx < apps.lastIndex) RemoteRowDivider()
                }
            }
        }
    }
}

@Composable
private fun MoreSubPage(
    controller: RemoteSessionController,
    onPush: (DrawerRoute) -> Unit,
    onCloseDrawer: () -> Unit,
    onBack: () -> Unit,
) {
    Column(modifier = Modifier.fillMaxSize()) {
        RemoteDrawerHeader("更多", onBack)
        Column(
            modifier = Modifier.fillMaxSize().verticalScroll(rememberScrollState()).padding(14.dp),
            verticalArrangement = Arrangement.spacedBy(10.dp),
        ) {
            RemoteCardGroup {
                RemoteNavRow(
                    title = "网络状态",
                    icon = Icons.Rounded.Language,
                    valueText = "${controller.telemetry.rttMs.toInt()} ms",
                ) { onPush(DrawerRoute.MORE_NETWORK) }
                RemoteRowDivider()
                RemoteNavRow(
                    title = "自动隐藏工具栏",
                    icon = Icons.Rounded.TouchApp,
                    valueText = controller.autoHideToolbar.label,
                ) { onPush(DrawerRoute.MORE_AUTOHIDE) }
                RemoteRowDivider()
                RemoteSwitchRow(
                    title = "智能鼠标",
                    icon = Icons.Rounded.Mouse,
                    subtitle = "自适应软件使用场景，部分老游戏出现漂移时可关闭此功能。",
                    checked = controller.smartMouseEnabled,
                    onCheckedChange = {
                        controller.smartMouseEnabled = it
                        controller.persist()
                    },
                )
                RemoteRowDivider()
                RemoteNavRow("操控指南", icon = Icons.Rounded.MenuBook) {
                    onCloseDrawer()
                    controller.guideStep = 0
                    controller.showGuideOverlay = true
                }
            }
        }
    }
}

@Composable
private fun NetworkStatusSubPage(controller: RemoteSessionController, onBack: () -> Unit) {
    val t = controller.telemetry
    Column(modifier = Modifier.fillMaxSize()) {
        RemoteDrawerHeader("网络状态", onBack)
        Column(
            modifier = Modifier.fillMaxSize().verticalScroll(rememberScrollState()).padding(14.dp),
            verticalArrangement = Arrangement.spacedBy(10.dp),
        ) {
            RemoteCardGroup {
                Column(modifier = Modifier.padding(14.dp), verticalArrangement = Arrangement.spacedBy(7.dp)) {
                    Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                        Icon(Icons.Rounded.SignalCellularAlt, contentDescription = null, tint = RemoteColors.OnlineGreen, modifier = Modifier.size(20.dp))
                        Text("网络延时：${t.rttMs.toInt()} ms", color = Color.White, fontSize = 15.5.sp, fontWeight = FontWeight.Bold)
                    }
                    Spacer(Modifier.height(4.dp))
                    NetKv("帧延时", "${t.frameDelayMs.toInt()} ms")
                    NetKv("帧率", "${t.fps.toInt()}")
                    NetKv("带宽占用", String.format("%.1f Mbps", t.kbps / 1000f))
                    NetKv("丢包率", String.format("%.1f%%", t.lossPct))
                    RemoteRowDivider()
                    NetKv("连接时间", controller.formattedDuration)
                    NetKv("加密通道", t.routeName)
                    NetKv("被控端 IP", t.hostIp)
                    NetKv("控制端 IP", t.clientIp)
                    NetKv("客户端版本", "Android v1.1.2")
                    NetKv("客户端系统", "Android ${android.os.Build.VERSION.RELEASE}")
                    RemoteRowDivider()
                    NetKv("编解码器", "硬编/硬解")
                    NetKv("编码格式", t.codecName)
                    NetKv("采集方式", t.captureMode)
                }
            }
            RemoteCardGroup {
                RemoteSwitchRow(
                    title = "桌面显示网络状态",
                    icon = Icons.Rounded.MonitorHeart,
                    checked = controller.showDesktopNetworkHud,
                    onCheckedChange = {
                        controller.showDesktopNetworkHud = it
                        controller.persist()
                    },
                )
            }
        }
    }
}

@Composable
private fun NetKv(k: String, v: String) {
    Row(modifier = Modifier.fillMaxWidth(), verticalAlignment = Alignment.Top) {
        Text(k, color = RemoteColors.TextSecondary, fontSize = 12.5.sp, modifier = Modifier.width(86.dp))
        Text(v, color = Color.White, fontSize = 12.5.sp, fontWeight = FontWeight.Medium, modifier = Modifier.weight(1f))
    }
}

@Composable
private fun AutoHideToolbarSubPage(controller: RemoteSessionController, onBack: () -> Unit) {
    Column(modifier = Modifier.fillMaxSize()) {
        RemoteDrawerHeader("自动隐藏工具栏", onBack)
        Column(modifier = Modifier.fillMaxSize().padding(14.dp)) {
            RemoteCardGroup {
                AutoHideToolbarMode.entries.forEachIndexed { idx, m ->
                    val sel = controller.autoHideToolbar == m
                    Row(
                        modifier = Modifier
                            .fillMaxWidth()
                            .background(if (sel) RemoteColors.PrimaryBlue else Color.Transparent)
                            .clickable {
                                controller.autoHideToolbar = m
                                if (m == AutoHideToolbarMode.NEVER) {
                                    controller.toolbarCollapsed = false
                                } else if (m == AutoHideToolbarMode.ALWAYS) {
                                    controller.toolbarCollapsed = true
                                }
                                controller.persist()
                                onBack()
                            }
                            .padding(horizontal = 14.dp, vertical = 14.dp),
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        Text(m.label, color = Color.White, fontSize = 14.sp, modifier = Modifier.weight(1f))
                        if (sel) Icon(Icons.Rounded.Check, contentDescription = null, tint = Color.White)
                    }
                    if (idx < AutoHideToolbarMode.entries.lastIndex) RemoteRowDivider()
                }
            }
        }
    }
}

@Composable
private fun SystemActionsSubPage(
    controller: RemoteSessionController,
    onRequestPowerConfirm: (String) -> Unit,
    onBack: () -> Unit,
) {
    Column(modifier = Modifier.fillMaxSize()) {
        RemoteDrawerHeader("系统快捷操作", onBack)
        Column(modifier = Modifier.fillMaxSize().padding(14.dp), verticalArrangement = Arrangement.spacedBy(12.dp)) {
            RemoteCardGroup {
                RemoteNavRow("锁定桌面", icon = Icons.Rounded.Lock) {
                    controller.triggerLockWorkstation()
                    controller.inlineToast = "已发送锁屏指令"
                }
                RemoteRowDivider()
                RemoteNavRow("重启电脑", icon = Icons.Rounded.RestartAlt) { onRequestPowerConfirm("重启电脑") }
                RemoteRowDivider()
                RemoteNavRow("关机", icon = Icons.Rounded.PowerSettingsNew) { onRequestPowerConfirm("关机") }
            }
            RemoteCardGroup {
                RemoteNavRow("任务管理器", icon = Icons.Rounded.DeveloperBoard) {
                    controller.triggerTaskManager()
                    controller.inlineToast = "已打开任务管理器"
                }
            }
        }
    }
}
