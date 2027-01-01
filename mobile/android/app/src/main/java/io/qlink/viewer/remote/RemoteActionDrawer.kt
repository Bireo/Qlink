package io.qlink.viewer.remote

import android.content.Context
import android.os.Build
import android.view.WindowManager
import androidx.activity.compose.BackHandler
import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.animateColorAsState
import androidx.compose.animation.core.Spring
import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.animation.core.spring
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.ScrollState
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.interaction.MutableInteractionSource
import androidx.compose.foundation.interaction.collectIsPressedAsState
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.rounded.KeyboardArrowRight
import androidx.compose.material.icons.rounded.*
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.clipToBounds
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.platform.LocalConfiguration
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.text.input.PasswordVisualTransformation
import androidx.compose.ui.text.input.VisualTransformation
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import io.qlink.viewer.QlinkIconCheck
import io.qlink.viewer.QlinkIconDisplays
import io.qlink.viewer.QlinkIconEdit
import io.qlink.viewer.QlinkIconEye
import io.qlink.viewer.QlinkIconEyeOff
import io.qlink.viewer.QlinkIconFullscreen
import io.qlink.viewer.QlinkIconGamepad
import io.qlink.viewer.QlinkIconKeymap
import io.qlink.viewer.QlinkIconLock
import io.qlink.viewer.QlinkIconMicOff
import io.qlink.viewer.QlinkIconMicOn
import io.qlink.viewer.QlinkIconMouse
import io.qlink.viewer.QlinkIconPip
import io.qlink.viewer.QlinkIconPointerArrow
import io.qlink.viewer.QlinkIconPower
import io.qlink.viewer.QlinkIconQuality
import io.qlink.viewer.QlinkIconRefreshReset
import io.qlink.viewer.QlinkIconRotateScreen
import io.qlink.viewer.QlinkIconSettings
import io.qlink.viewer.QlinkIconShieldCheck
import io.qlink.viewer.QlinkIconTerminal
import io.qlink.viewer.QlinkIconTools
import io.qlink.viewer.QlinkIconTouchHand
import io.qlink.viewer.QlinkIconVolumeOff
import io.qlink.viewer.QlinkIconVolumeOn
import io.qlink.viewer.QlinkRemoteWindowsIcon

enum class DrawerRoute(val allowsExpandedHeight: Boolean) {
    MAIN(true),
    KEYMAP_PROFILES(true),
    KEYMAP_OTHER(false),
    QUALITY(true),
    SCREEN(true),
    SCREEN_RESOLUTION(true),
    SCREEN_SCALE(false),
    PERIPHERALS(true),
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
    topDragModifier: Modifier = Modifier,
    onRequestExpand: () -> Unit = {},
    onRouteCanExpandChanged: (Boolean) -> Unit = {},
    onAuthenticateSystemUnlock: (
        title: String,
        subtitle: String,
        cancelMessage: String,
        onVerified: () -> Unit,
    ) -> Unit = { _, _, _, onVerified -> onVerified() },
) {
    val stack = remember { mutableStateListOf(DrawerRoute.MAIN) }
    val current = stack.lastOrNull() ?: DrawerRoute.MAIN
    // Hoisted per-route ScrollStates so returning to any parent page restores its exact scroll pixel
    val scrollStates = remember { DrawerRoute.entries.associateWith { ScrollState(0) } }
    var lastPopAtMs by remember { mutableLongStateOf(0L) }
    LaunchedEffect(current) {
        onRouteCanExpandChanged(current.allowsExpandedHeight)
    }
    fun push(r: DrawerRoute) {
        if (stack.lastOrNull() == r) return
        if (r.allowsExpandedHeight) onRequestExpand()
        stack.add(r)
    }
    fun pop() {
        val now = android.os.SystemClock.elapsedRealtime()
        if (now - lastPopAtMs < 140L) return
        lastPopAtMs = now
        if (stack.size > 1) stack.removeAt(stack.lastIndex) else onCloseDrawer()
    }
    BackHandler { pop() }

    var confirmPowerAction by remember { mutableStateOf<String?>(null) }
    var showHostUpdateConfirm by remember { mutableStateOf(false) }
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
                scrollState = scrollStates.getValue(DrawerRoute.MAIN),
                topDragModifier = topDragModifier,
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
                scrollState = scrollStates.getValue(DrawerRoute.KEYMAP_PROFILES),
                onBack = ::pop,
            )

            DrawerRoute.KEYMAP_OTHER -> KeymapOtherSettingsSubPage(
                controller = controller,
                scrollState = scrollStates.getValue(DrawerRoute.KEYMAP_OTHER),
                onBack = ::pop,
            )

            DrawerRoute.QUALITY -> QualitySubPage(
                controller = controller,
                scrollState = scrollStates.getValue(DrawerRoute.QUALITY),
                onToggleRelayReconnect = onToggleRelayReconnect,
                onBack = ::pop,
            )

            DrawerRoute.SCREEN -> ScreenSubPage(
                controller = controller,
                scrollState = scrollStates.getValue(DrawerRoute.SCREEN),
                onPush = ::push,
                onBack = ::pop,
            )

            DrawerRoute.SCREEN_RESOLUTION -> ScreenResolutionSubPage(
                controller = controller,
                scrollState = scrollStates.getValue(DrawerRoute.SCREEN_RESOLUTION),
                onBack = ::pop,
            )

            DrawerRoute.SCREEN_SCALE -> ScreenScaleSubPage(
                controller = controller,
                scrollState = scrollStates.getValue(DrawerRoute.SCREEN_SCALE),
                onBack = ::pop,
            )

            DrawerRoute.PERIPHERALS -> PeripheralsSubPage(
                controller = controller,
                scrollState = scrollStates.getValue(DrawerRoute.PERIPHERALS),
                onBack = ::pop,
            )

            DrawerRoute.SECURITY -> SecuritySubPage(
                controller = controller,
                scrollState = scrollStates.getValue(DrawerRoute.SECURITY),
                onOpenAutoUnlockDialog = { showAutoUnlockPwdDialog = true },
                onEditAutoUnlockDialog = {
                    onAuthenticateSystemUnlock(
                        "验证身份以修改解锁密码",
                        "修改本地保存的电脑锁屏密码前需验证手机身份",
                        "已取消修改密码",
                    ) {
                        showAutoUnlockPwdDialog = true
                    }
                },
                onManualUnlockNow = {
                    val locked = controller.hostSessionLocked
                    val sub = if (locked) {
                        "通过手机验证后将立即向被控电脑发送解锁凭据"
                    } else {
                        "当前未检测到电脑处于锁屏状态，验证后仍可尝试发送解锁凭据"
                    }
                    onAuthenticateSystemUnlock(
                        "验证身份以立即解锁电脑",
                        sub,
                        "已取消自动解锁",
                    ) {
                        if (controller.triggerAutoUnlockNow()) {
                            controller.inlineToast = if (controller.hostSessionLocked) {
                                "验证通过，正在自动解锁电脑..."
                            } else {
                                "验证通过，已发送解锁指令"
                            }
                        }
                    }
                },
                onPushPrivacy = { push(DrawerRoute.SECURITY_PRIVACY) },
                onBack = ::pop,
            )

            DrawerRoute.SECURITY_PRIVACY -> SecurityPrivacySubPage(
                controller = controller,
                scrollState = scrollStates.getValue(DrawerRoute.SECURITY_PRIVACY),
                onBack = ::pop,
            )

            DrawerRoute.TOOLS -> ToolsSubPage(
                controller = controller,
                scrollState = scrollStates.getValue(DrawerRoute.TOOLS),
                onCloseDrawer = onCloseDrawer,
                onBack = ::pop,
            )

            DrawerRoute.MORE -> MoreSubPage(
                controller = controller,
                scrollState = scrollStates.getValue(DrawerRoute.MORE),
                onPush = ::push,
                onRequestHostUpdate = { showHostUpdateConfirm = true },
                onCloseDrawer = onCloseDrawer,
                onBack = ::pop,
            )

            DrawerRoute.MORE_NETWORK -> NetworkStatusSubPage(
                controller = controller,
                scrollState = scrollStates.getValue(DrawerRoute.MORE_NETWORK),
                onBack = ::pop,
            )

            DrawerRoute.MORE_AUTOHIDE -> AutoHideToolbarSubPage(
                controller = controller,
                scrollState = scrollStates.getValue(DrawerRoute.MORE_AUTOHIDE),
                onBack = ::pop,
            )

            DrawerRoute.SYSTEM_ACTIONS -> SystemActionsSubPage(
                controller = controller,
                scrollState = scrollStates.getValue(DrawerRoute.SYSTEM_ACTIONS),
                onRequestPowerConfirm = { confirmPowerAction = it },
                onRequestHostUpdate = { showHostUpdateConfirm = true },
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

    if (showHostUpdateConfirm) {
        AppleModalSheetDialog(
            onDismiss = { showHostUpdateConfirm = false },
            title = "一键更新被控端？",
            subtitle = "被控电脑将从官方发布源下载并安装最新版 Qlink，期间画面将显示更新进度，完成后自动恢复连接。",
            darkTheme = true,
            primaryLabel = "立即更新",
            onPrimary = {
                showHostUpdateConfirm = false
                onCloseDrawer()
                controller.startRemoteHostUpdate()
            },
            secondaryLabel = "取消",
            onSecondary = { showHostUpdateConfirm = false },
        )
    }

    if (showAutoUnlockPwdDialog) {
        var pwdDraft by remember { mutableStateOf(controller.autoUnlockPassword) }
        var showPwd by remember { mutableStateOf(false) }
        AppleModalSheetDialog(
            onDismiss = { showAutoUnlockPwdDialog = false },
            title = "设置本地自动解锁密码",
            subtitle = "密码采用 Android Keystore 加密仅保存在手机本地，绝不上传至任何服务器。",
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
                visualTransformation = if (showPwd) VisualTransformation.None else PasswordVisualTransformation(),
                keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Password),
                trailingIcon = {
                    Box(
                        modifier = Modifier
                            .size(28.dp)
                            .clip(CircleShape)
                            .clickable { showPwd = !showPwd },
                        contentAlignment = Alignment.Center,
                    ) {
                        if (showPwd) {
                            QlinkIconEye(tint = Color(0xCCFFFFFF), size = 18.dp)
                        } else {
                            QlinkIconEyeOff(tint = Color(0x99FFFFFF), size = 18.dp)
                        }
                    }
                },
            )
        }
    }
}

@Composable
private fun DrawerQuickTile(
    label: String,
    active: Boolean = false,
    onClick: () -> Unit,
    iconContent: @Composable (Color) -> Unit,
) {
    val context = LocalContext.current
    val interactionSource = remember { MutableInteractionSource() }
    val pressed by interactionSource.collectIsPressedAsState()
    val scale by animateFloatAsState(
        targetValue = if (pressed) 0.96f else 1f,
        animationSpec = spring(dampingRatio = 0.72f, stiffness = Spring.StiffnessMediumLow),
        label = "drawer_tile_scale",
    )
    val bg by animateColorAsState(
        targetValue = if (active) RemoteColors.PrimaryBlue else RemoteColors.CardSurfaceAlt,
        label = "drawer_tile_bg",
    )
    Surface(
        onClick = {
            RemoteHaptics.tick(context)
            onClick()
        },
        interactionSource = interactionSource,
        shape = RoundedCornerShape(14.dp),
        color = bg,
        border = BorderStroke(0.7.dp, if (active) Color(0x40FFFFFF) else RemoteColors.Divider),
        modifier = Modifier
            .size(width = 64.dp, height = 58.dp)
            .graphicsLayer {
                scaleX = scale
                scaleY = scale
            },
    ) {
        Column(
            modifier = Modifier
                .fillMaxSize()
                .padding(horizontal = 4.dp, vertical = 6.dp),
            horizontalAlignment = Alignment.CenterHorizontally,
            verticalArrangement = Arrangement.Center,
        ) {
            iconContent(Color.White)
            Spacer(Modifier.height(5.dp))
            Text(
                text = label,
                color = if (active) Color.White else Color(0xE6FFFFFF),
                fontSize = 10.5.sp,
                fontWeight = FontWeight.Medium,
                maxLines = 1,
                softWrap = false,
                overflow = TextOverflow.Ellipsis,
            )
        }
    }
}

@Composable
private fun DrawerNavRow(
    title: String,
    subtitle: String? = null,
    valueText: String? = null,
    highlightColor: Color? = null,
    iconContent: (@Composable (Color) -> Unit)? = null,
    onClick: () -> Unit,
) {
    val fg = highlightColor ?: RemoteColors.TextPrimary
    Row(
        modifier = Modifier
            .fillMaxWidth()
            .clickable(onClick = onClick)
            .padding(horizontal = 14.dp, vertical = 13.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        if (iconContent != null) {
            iconContent(fg)
            Spacer(Modifier.width(11.dp))
        }
        Column(modifier = Modifier.weight(1f)) {
            Text(
                text = title,
                color = fg,
                fontSize = 14.5.sp,
                fontWeight = FontWeight.Medium,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
            if (!subtitle.isNullOrBlank()) {
                Spacer(Modifier.height(2.dp))
                Text(
                    text = subtitle,
                    color = RemoteColors.TextSecondary,
                    fontSize = 11.5.sp,
                    lineHeight = 15.sp,
                )
            }
        }
        if (!valueText.isNullOrBlank()) {
            Text(
                text = valueText,
                color = RemoteColors.TextSecondary,
                fontSize = 13.sp,
                maxLines = 1,
            )
            Spacer(Modifier.width(4.dp))
        }
        Icon(
            Icons.AutoMirrored.Rounded.KeyboardArrowRight,
            contentDescription = null,
            tint = RemoteColors.TextSecondary,
            modifier = Modifier.size(18.dp),
        )
    }
}

@Composable
private fun DrawerSwitchRow(
    title: String,
    checked: Boolean,
    onCheckedChange: (Boolean) -> Unit,
    subtitle: String? = null,
    iconContent: (@Composable (Color) -> Unit)? = null,
) {
    val context = LocalContext.current
    Row(
        modifier = Modifier
            .fillMaxWidth()
            .clickable {
                RemoteHaptics.tick(context)
                onCheckedChange(!checked)
            }
            .padding(horizontal = 14.dp, vertical = 12.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        if (iconContent != null) {
            iconContent(RemoteColors.TextPrimary)
            Spacer(Modifier.width(11.dp))
        }
        Column(modifier = Modifier.weight(1f)) {
            Text(
                text = title,
                color = RemoteColors.TextPrimary,
                fontSize = 14.5.sp,
                fontWeight = FontWeight.Medium,
            )
            if (!subtitle.isNullOrBlank()) {
                Spacer(Modifier.height(3.dp))
                Text(
                    text = subtitle,
                    color = RemoteColors.TextSecondary,
                    fontSize = 11.5.sp,
                    lineHeight = 15.5.sp,
                )
            }
        }
        Spacer(Modifier.width(10.dp))
        AppleCupertinoSwitch(
            checked = checked,
            onCheckedChange = onCheckedChange,
            activeColor = RemoteColors.PrimaryBlue,
            inactiveTrackColor = Color(0xFF2D313B),
        )
    }
}

@OptIn(ExperimentalLayoutApi::class)
@Composable
private fun MainDrawerPage(
    controller: RemoteSessionController,
    keymapStore: KeymapProfileStore,
    scrollState: ScrollState,
    topDragModifier: Modifier = Modifier,
    onPush: (DrawerRoute) -> Unit,
    onRotateScreen: () -> Unit,
    onToggleSound: () -> Unit,
    onEnterPip: () -> Unit,
    onExitRemote: () -> Unit,
    onCloseDrawer: () -> Unit,
    onRequestExpand: () -> Unit = {},
) {
    val context = LocalContext.current
    Column(
        modifier = Modifier
            .fillMaxSize()
            .verticalScroll(scrollState)
            .padding(horizontal = 14.dp, vertical = 12.dp),
        verticalArrangement = Arrangement.spacedBy(10.dp),
    ) {
        // 1. Top Data Usage & Privacy Security Warning (participates in Portrait pull-down/expand drag hotzone)
        Column(
            modifier = Modifier
                .fillMaxWidth()
                .then(topDragModifier),
            verticalArrangement = Arrangement.spacedBy(5.dp),
        ) {
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.SpaceBetween,
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                    val isLan = controller.telemetry.routeName.contains("局域网")
                    Box(Modifier.size(7.dp).clip(CircleShape).background(if (isLan) RemoteColors.OnlineGreen else RemoteColors.TextSecondary))
                    Text(
                        text = if (isLan) "本次局域网已传输" else "本次连接已使用数据流量",
                        color = RemoteColors.TextSecondary,
                        fontSize = 11.5.sp,
                    )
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
                    QlinkIconShieldCheck(tint = RemoteColors.WarningOrange, size = 14.dp)
                    Text("隐私安全状态需关注", color = RemoteColors.WarningOrange, fontSize = 11.5.sp, fontWeight = FontWeight.Medium)
                }
            }
        }

        // Wrap quick actions so landscape dismissal cannot steal their scroll gesture.
        FlowRow(
            modifier = Modifier.fillMaxWidth(),
            horizontalArrangement = Arrangement.spacedBy(8.dp),
            verticalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            DrawerQuickTile("退出远控", onClick = onExitRemote) { tint -> QlinkIconPower(tint = tint, size = 19.dp) }
            if (!controller.viewOnly) {
                DrawerQuickTile(if (controller.isLandscape) "隐藏侧栏" else "隐藏底栏", onClick = {
                    onCloseDrawer()
                    controller.toolbarCollapsed = true
                }) { tint -> QlinkIconEyeOff(tint = tint, size = 19.dp) }
            }
            DrawerQuickTile("旋转屏幕", onClick = onRotateScreen) { tint -> QlinkIconRotateScreen(tint = tint, size = 19.dp) }
            DrawerQuickTile(
                label = "声音",
                active = controller.soundEnabled,
                onClick = onToggleSound,
            ) { tint ->
                if (controller.soundEnabled) QlinkIconVolumeOn(tint = tint, size = 19.dp)
                else QlinkIconVolumeOff(tint = tint, size = 19.dp)
            }
            DrawerQuickTile(
                label = "仅观看",
                active = controller.viewOnly,
                onClick = {
                    val next = !controller.viewOnly
                    controller.viewOnly = next
                    if (next) controller.releaseAllRemoteInput()
                },
            ) { tint -> QlinkIconEye(tint = tint, size = 19.dp) }
            DrawerQuickTile("小窗模式", active = controller.isPipMode, onClick = {
                onCloseDrawer()
                onEnterPip()
            }) { tint -> QlinkIconPip(tint = tint, size = 19.dp) }
            if (!controller.viewOnly) {
                DrawerQuickTile("全屏窗口", active = controller.fullscreenWindowGuideActive, onClick = {
                    controller.fullscreenWindowGuideActive = !controller.fullscreenWindowGuideActive
                    onCloseDrawer()
                    controller.inlineToast = if (controller.fullscreenWindowGuideActive) {
                        "请将鼠标移至并点击需要全屏的窗口或再点取消全屏"
                    } else {
                        "已退出全屏窗口引导"
                    }
                }) { tint -> QlinkIconFullscreen(tint = tint, size = 19.dp) }
                if (controller.quickSwitchScreenInTopBar) {
                    DrawerQuickTile("切换屏幕", onClick = { controller.cycleNextDisplay() }) { tint ->
                        QlinkIconDisplays(tint = tint, size = 19.dp)
                    }
                }
                if (controller.micQuickBarVisible) {
                    DrawerQuickTile("麦克风", active = controller.micActive, onClick = {
                        controller.micActive = !controller.micActive
                    }) { tint ->
                        if (controller.micActive) QlinkIconMicOn(tint = tint, size = 19.dp)
                        else QlinkIconMicOff(tint = tint, size = 19.dp)
                    }
                }
            }
        }

        // 3. Control sections (hidden in Watch-Only Mode)
        if (!controller.viewOnly) {
            RemoteCardGroup {
                DrawerSwitchRow(
                    title = "启用按键映射",
                    iconContent = { tint -> QlinkIconKeymap(tint = tint, size = 20.dp) },
                    checked = controller.keymapEnabled,
                    onCheckedChange = {
                        controller.keymapEnabled = it
                        if (it) onRequestExpand()
                        controller.persist()
                    },
                )
                AnimatedVisibility(
                    visible = controller.keymapEnabled,
                    modifier = Modifier.clipToBounds(),
                ) {
                    Column(modifier = Modifier.clipToBounds()) {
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
                            if (controller.inputMode == ControlInputMode.MOUSE_POINTER) {
                                controller.precisionPointerMode = false
                            } else if (!controller.precisionPointerMode) {
                                controller.mouseButtonsEditMode = false
                            }
                            controller.persist()
                        },
                    )
                }
                RemoteRowDivider()
                if (controller.inputMode == ControlInputMode.MOUSE_POINTER) {
                    DrawerSwitchRow(
                        title = "显示鼠标按键",
                        iconContent = { tint -> QlinkIconMouse(tint = tint, size = 19.dp) },
                        checked = controller.showMouseButtons,
                        onCheckedChange = {
                            controller.showMouseButtons = it
                            if (!it) controller.mouseButtonsEditMode = false
                            controller.persist()
                        },
                    )
                    if (controller.showMouseButtons) {
                        RemoteRowDivider()
                        DrawerSwitchRow(
                            title = "调整鼠标按键位置",
                            subtitle = "开启后可在画布自由拖动左/中/右键及滚轮条",
                            iconContent = { tint -> QlinkIconEdit(tint = tint, size = 18.dp) },
                            checked = controller.mouseButtonsEditMode,
                            onCheckedChange = { enabled ->
                                controller.mouseButtonsEditMode = enabled
                                if (enabled) {
                                    onCloseDrawer()
                                    controller.inlineToast = "拖动蓝框内鼠标按键调整位置，完成后点击顶部「完成」"
                                }
                            },
                        )
                    }
                    RemoteRowDivider()
                    var sliderMode by remember { mutableIntStateOf(if (controller.showMouseButtons) 0 else 1) }
                    LaunchedEffect(controller.showMouseButtons) {
                        if (!controller.showMouseButtons) {
                            sliderMode = 1
                        }
                    }
                    Column(
                        modifier = Modifier
                            .fillMaxWidth()
                            .padding(horizontal = 14.dp, vertical = 10.dp),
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
                                Text(
                                    text = if (sliderMode == 0) "按键透明度" else "指针移动速度",
                                    color = RemoteColors.TextPrimary,
                                    fontSize = 14.sp,
                                    fontWeight = FontWeight.Medium,
                                    maxLines = 1,
                                    softWrap = false,
                                )
                                Row(
                                    modifier = Modifier
                                        .height(24.dp)
                                        .clip(RoundedCornerShape(12.dp))
                                        .background(RemoteColors.PrimaryBlue.copy(alpha = 0.16f))
                                        .clickable {
                                            sliderMode = if (sliderMode == 0) 1 else 0
                                            RemoteHaptics.tick(context, controller.keyClickHaptic)
                                        }
                                        .padding(horizontal = 8.dp),
                                    verticalAlignment = Alignment.CenterVertically,
                                    horizontalArrangement = Arrangement.spacedBy(3.dp),
                                ) {
                                    Icon(
                                        imageVector = Icons.Rounded.SwapHoriz,
                                        contentDescription = null,
                                        tint = RemoteColors.PrimaryBlue,
                                        modifier = Modifier.size(13.dp),
                                    )
                                    Text(
                                        text = if (sliderMode == 0) "速度" else "透明度",
                                        color = RemoteColors.PrimaryBlue,
                                        fontSize = 11.5.sp,
                                        fontWeight = FontWeight.Medium,
                                        maxLines = 1,
                                        softWrap = false,
                                    )
                                }
                            }
                            Text(
                                text = if (sliderMode == 0) {
                                    "${(controller.mouseButtonsOpacity * 100).toInt()}%"
                                } else {
                                    String.format("%.1fx", controller.pointerSpeed)
                                },
                                color = RemoteColors.TextSecondary,
                                fontSize = 12.5.sp,
                                fontWeight = FontWeight.Medium,
                                maxLines = 1,
                            )
                        }
                        Spacer(Modifier.height(4.dp))
                        Row(
                            modifier = Modifier.fillMaxWidth(),
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.spacedBy(10.dp),
                        ) {
                            AppleCupertinoSlider(
                                value = if (sliderMode == 0) {
                                    controller.mouseButtonsOpacity.coerceIn(0.15f, 1.0f)
                                } else {
                                    controller.pointerSpeed.coerceIn(0.4f, 2.5f)
                                },
                                onValueChange = { next ->
                                    if (sliderMode == 0) {
                                        controller.mouseButtonsOpacity = next
                                    } else {
                                        controller.pointerSpeed = next
                                    }
                                    controller.persist()
                                },
                                valueRange = if (sliderMode == 0) 0.15f..1.0f else 0.4f..2.5f,
                                modifier = Modifier.weight(1f),
                            )
                            Row(
                                modifier = Modifier
                                    .height(32.dp)
                                    .clip(RoundedCornerShape(16.dp))
                                    .background(RemoteColors.CardSurfaceAlt)
                                    .clickable {
                                        RemoteHaptics.click(context, controller.keyClickHaptic)
                                        controller.resetMouseButtonPositions()
                                        controller.inlineToast = "已重置鼠标按键位置"
                                    }
                                    .padding(horizontal = 10.dp),
                                verticalAlignment = Alignment.CenterVertically,
                                horizontalArrangement = Arrangement.spacedBy(4.dp),
                            ) {
                                QlinkIconRefreshReset(tint = RemoteColors.PrimaryBlue, size = 14.dp)
                                Text(
                                    text = "重置位置",
                                    color = RemoteColors.TextPrimary,
                                    fontSize = 12.sp,
                                    fontWeight = FontWeight.Medium,
                                    maxLines = 1,
                                    softWrap = false,
                                )
                            }
                        }
                    }
                } else {
                    DrawerSwitchRow(
                        title = "平板触控模式",
                        subtitle = "原生触屏直传 Windows，双指缩放开启时捏合调整本地画面。关闭平板模式后长按可拖动",
                        iconContent = { tint -> QlinkIconTouchHand(tint = tint, size = 19.dp) },
                        checked = controller.tabletTouchMode,
                        onCheckedChange = {
                            controller.tabletTouchMode = it
                            if (it) controller.precisionPointerMode = false
                            controller.persist()
                        },
                    )
                    RemoteRowDivider()
                    DrawerSwitchRow(
                        title = "双指缩放画面",
                        iconContent = { tint -> QlinkIconFullscreen(tint = tint, size = 19.dp) },
                        checked = controller.pinchZoomEnabled,
                        onCheckedChange = {
                            controller.pinchZoomEnabled = it
                            controller.persist()
                        },
                    )
                    RemoteRowDivider()
                    DrawerSwitchRow(
                        title = "精准指针",
                        subtitle = "相对移动 · 轻点确认 · 三指轻点呼出/收起虚拟鼠标",
                        iconContent = { tint -> QlinkIconPointerArrow(tint = tint, size = 19.dp) },
                        checked = controller.precisionPointerMode,
                        onCheckedChange = { enabled ->
                            if (enabled) controller.tabletTouchMode = false
                            else controller.mouseButtonsEditMode = false
                            controller.precisionPointerMode = enabled
                            controller.persist()
                        },
                    )
                    AnimatedVisibility(
                        visible = controller.precisionPointerMode,
                        modifier = Modifier.clipToBounds(),
                    ) {
                        Column(modifier = Modifier.clipToBounds()) {
                            RemoteRowDivider()
                            DrawerSwitchRow(
                                title = "显示悬浮鼠标按键",
                                iconContent = { tint -> QlinkIconMouse(tint = tint, size = 19.dp) },
                                checked = controller.showMouseButtons,
                                onCheckedChange = {
                                    controller.showMouseButtons = it
                                    if (!it) controller.mouseButtonsEditMode = false
                                    controller.persist()
                                },
                            )
                            if (controller.showMouseButtons) {
                                RemoteRowDivider()
                                DrawerSwitchRow(
                                    title = "调整鼠标按键位置",
                                    subtitle = "开启后可在画布自由拖动左/中/右键及滚轮条",
                                    iconContent = { tint -> QlinkIconEdit(tint = tint, size = 18.dp) },
                                    checked = controller.mouseButtonsEditMode,
                                    onCheckedChange = { enabled ->
                                        controller.mouseButtonsEditMode = enabled
                                        if (enabled) {
                                            onCloseDrawer()
                                            controller.inlineToast = "拖动蓝框内鼠标按键调整位置，完成后点击顶部「完成」"
                                        }
                                    },
                                )
                                RemoteRowDivider()
                                Column(
                                    modifier = Modifier
                                        .fillMaxWidth()
                                        .padding(horizontal = 14.dp, vertical = 10.dp),
                                ) {
                                    Row(
                                        modifier = Modifier.fillMaxWidth(),
                                        horizontalArrangement = Arrangement.SpaceBetween,
                                        verticalAlignment = Alignment.CenterVertically,
                                    ) {
                                        Text(
                                            text = "按键透明度",
                                            color = RemoteColors.TextPrimary,
                                            fontSize = 14.sp,
                                            fontWeight = FontWeight.Medium,
                                            maxLines = 1,
                                            softWrap = false,
                                        )
                                        Text(
                                            text = "${(controller.mouseButtonsOpacity * 100).toInt()}%",
                                            color = RemoteColors.TextSecondary,
                                            fontSize = 12.5.sp,
                                            fontWeight = FontWeight.Medium,
                                            maxLines = 1,
                                        )
                                    }
                                    Spacer(Modifier.height(4.dp))
                                    Row(
                                        modifier = Modifier.fillMaxWidth(),
                                        verticalAlignment = Alignment.CenterVertically,
                                        horizontalArrangement = Arrangement.spacedBy(10.dp),
                                    ) {
                                        AppleCupertinoSlider(
                                            value = controller.mouseButtonsOpacity.coerceIn(0.15f, 1.0f),
                                            onValueChange = { next ->
                                                controller.mouseButtonsOpacity = next
                                                controller.persist()
                                            },
                                            valueRange = 0.15f..1.0f,
                                            modifier = Modifier.weight(1f),
                                        )
                                        Row(
                                            modifier = Modifier
                                                .height(32.dp)
                                                .clip(RoundedCornerShape(16.dp))
                                                .background(RemoteColors.CardSurfaceAlt)
                                                .clickable {
                                                    RemoteHaptics.click(context, controller.keyClickHaptic)
                                                    controller.resetMouseButtonPositions()
                                                    controller.inlineToast = "已重置鼠标按键位置"
                                                }
                                                .padding(horizontal = 10.dp),
                                            verticalAlignment = Alignment.CenterVertically,
                                            horizontalArrangement = Arrangement.spacedBy(4.dp),
                                        ) {
                                            QlinkIconRefreshReset(tint = RemoteColors.PrimaryBlue, size = 14.dp)
                                            Text(
                                                text = "重置位置",
                                                color = RemoteColors.TextPrimary,
                                                fontSize = 12.sp,
                                                fontWeight = FontWeight.Medium,
                                                maxLines = 1,
                                                softWrap = false,
                                            )
                                        }
                                    }
                                }
                            }
                        }
                    }
                    RemoteRowDivider()
                    if (!controller.precisionPointerMode) {
                        DrawerSwitchRow(
                            title = "长按触发右键",
                            subtitle = "默认单指长按为左键拖动；开启后改为右键（三指长按始终右键）",
                            iconContent = { tint -> QlinkIconMouse(tint = tint, size = 19.dp) },
                            checked = controller.touchLongPressRightClick,
                            onCheckedChange = {
                                controller.touchLongPressRightClick = it
                                controller.persist()
                            },
                        )
                    } else {
                        Row(
                            modifier = Modifier
                                .fillMaxWidth()
                                .padding(horizontal = 14.dp, vertical = 12.dp),
                            verticalAlignment = Alignment.CenterVertically,
                        ) {
                            QlinkIconMouse(tint = RemoteColors.TextSecondary, size = 19.dp)
                            Spacer(Modifier.width(11.dp))
                            Column(modifier = Modifier.weight(1f)) {
                                Text(
                                    text = "长按触发右键",
                                    color = RemoteColors.TextSecondary,
                                    fontSize = 14.5.sp,
                                    fontWeight = FontWeight.Medium,
                                )
                                Spacer(Modifier.height(3.dp))
                                Text(
                                    text = "精准指针模式下默认左键拖动，三指长按触发右键",
                                    color = RemoteColors.TextSecondary,
                                    fontSize = 11.5.sp,
                                    lineHeight = 15.5.sp,
                                )
                            }
                        }
                    }
                    RemoteRowDivider()
                    DrawerSwitchRow(
                        title = "显示虚拟光标",
                        subtitle = "在直触模式下显示点击位置",
                        iconContent = { tint -> QlinkIconPointerArrow(tint = tint, size = 19.dp) },
                        checked = controller.virtualMouseInTouch,
                        onCheckedChange = {
                            controller.virtualMouseInTouch = it
                            controller.persist()
                        },
                    )
                }
            }
        }

        // 4. Secondary Settings Entries using unified QlinkIcons
        RemoteCardGroup {
            DrawerNavRow("画质", iconContent = { tint -> QlinkIconQuality(tint = tint, size = 20.dp) }) {
                onPush(DrawerRoute.QUALITY)
            }
            RemoteRowDivider()
            DrawerNavRow("屏幕", iconContent = { tint -> QlinkIconDisplays(tint = tint, size = 20.dp) }) {
                onPush(DrawerRoute.SCREEN)
            }
            if (!controller.viewOnly) {
                RemoteRowDivider()
                DrawerNavRow("外设", iconContent = { tint -> QlinkIconGamepad(tint = tint, size = 20.dp) }) {
                    onPush(DrawerRoute.PERIPHERALS)
                }
                RemoteRowDivider()
                DrawerNavRow(
                    title = "安全",
                    highlightColor = if (controller.privacyAttentionNeeded) RemoteColors.WarningOrange else null,
                    iconContent = { tint -> QlinkIconShieldCheck(tint = tint, size = 20.dp) },
                ) { onPush(DrawerRoute.SECURITY) }
                RemoteRowDivider()
                DrawerNavRow("工具", iconContent = { tint -> QlinkIconTools(tint = tint, size = 20.dp) }) {
                    onPush(DrawerRoute.TOOLS)
                }
            }
            RemoteRowDivider()
            DrawerNavRow("更多", iconContent = { tint -> QlinkIconSettings(tint = tint, size = 20.dp) }) {
                onPush(DrawerRoute.MORE)
            }
        }

        // 5. System Quick Actions Card (hidden in Watch-Only mode)
        if (!controller.viewOnly) {
            RemoteCardGroup {
                DrawerNavRow(
                    title = "系统快捷操作",
                    iconContent = { tint -> QlinkRemoteWindowsIcon(tint = tint, size = 19.dp) },
                ) { onPush(DrawerRoute.SYSTEM_ACTIONS) }
            }
        }

        Spacer(Modifier.height(10.dp))
    }
}

@Composable
private fun KeymapProfilesSubPage(store: KeymapProfileStore, scrollState: ScrollState, onBack: () -> Unit) {
    Column(modifier = Modifier.fillMaxSize()) {
        RemoteDrawerHeader("切换操控方案", onBack)
        Column(
            modifier = Modifier.fillMaxSize().verticalScroll(scrollState).padding(14.dp),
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
private fun KeymapOtherSettingsSubPage(controller: RemoteSessionController, scrollState: ScrollState, onBack: () -> Unit) {
    Column(modifier = Modifier.fillMaxSize()) {
        RemoteDrawerHeader("其他设置", onBack)
        Column(
            modifier = Modifier.fillMaxSize().verticalScroll(scrollState).padding(14.dp),
            verticalArrangement = Arrangement.spacedBy(10.dp),
        ) {
            RemoteSectionTitle("基础设置")
            RemoteCardGroup {
                RemoteSliderCardRow("按键透明度", controller.keymapOpacity, 0.15f..1.0f, "${(controller.keymapOpacity * 100).toInt()}%") {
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
                RemoteSwitchRow("点击按键时震动", controller.keyClickHaptic, {
                    controller.keyClickHaptic = it
                    RemoteHaptics.globalEnabled = it
                    controller.persist()
                })
                RemoteRowDivider()
                RemoteSwitchRow("模拟手柄震动反馈", controller.gamepadRumbleHaptic, { controller.gamepadRumbleHaptic = it; controller.persist() })
            }
        }
    }
}

@Composable
private fun QualitySubPage(
    controller: RemoteSessionController,
    scrollState: ScrollState,
    onToggleRelayReconnect: (Boolean) -> Unit,
    onBack: () -> Unit,
) {
    val context = LocalContext.current
    val fpsOptions = listOf(30, 60, 90, 144)
    val deviceMaxHz = remember(context) {
        runCatching {
            val disp = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                context.display
            } else {
                @Suppress("DEPRECATION")
                (context.getSystemService(Context.WINDOW_SERVICE) as? WindowManager)?.defaultDisplay
            }
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.M) {
                disp?.supportedModes?.maxOfOrNull { it.refreshRate }?.toInt() ?: 60
            } else {
                @Suppress("DEPRECATION")
                disp?.refreshRate?.toInt() ?: 60
            }
        }.getOrDefault(60).coerceAtLeast(60)
    }
    val activeDisp = controller.displays.firstOrNull { it.index == controller.activeDisplayIndex }
        ?: controller.displays.firstOrNull()
    val hostDisplayRefreshHz = activeDisp?.refreshHz?.takeIf { it > 0 } ?: 0
    val effectiveMaxHz = if (hostDisplayRefreshHz > 0) minOf(deviceMaxHz, hostDisplayRefreshHz) else deviceMaxHz
    val hasFpsCapHint = fpsOptions.any { it > effectiveMaxHz + 2 }

    Column(modifier = Modifier.fillMaxSize()) {
        RemoteDrawerHeader("画质", onBack)
        Column(
            modifier = Modifier.fillMaxSize().verticalScroll(scrollState).padding(14.dp),
            verticalArrangement = Arrangement.spacedBy(12.dp),
        ) {
            RemoteSectionTitle("帧率与画面")
            RemoteSegmentedBar(
                options = fpsOptions.map { fps ->
                    val sub = when {
                        hostDisplayRefreshHz > 0 && fps > hostDisplayRefreshHz + 2 -> "主机${hostDisplayRefreshHz}Hz"
                        fps > deviceMaxHz + 2 -> "本机${deviceMaxHz}Hz"
                        else -> null
                    }
                    "${fps}帧" to sub
                },
                selectedIndex = fpsOptions.indexOf(controller.targetFps).coerceAtLeast(0),
                onSelect = {
                    controller.targetFps = fpsOptions[it]
                    controller.pushQualityToHost()
                },
                height = if (hasFpsCapHint) 44.dp else 36.dp,
            )
            if (hostDisplayRefreshHz > 0 && controller.targetFps > hostDisplayRefreshHz + 2) {
                Text(
                    text = "被控端当前显示器为 ${hostDisplayRefreshHz}Hz，实际帧率受主机刷新率上限约束",
                    color = RemoteColors.TextSecondary,
                    fontSize = 11.sp,
                    modifier = Modifier.padding(horizontal = 4.dp),
                )
            }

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
                            value = controller.customBitrateKbps.toFloat().coerceIn(2000f, 60000f),
                            valueRange = 2000f..60000f,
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
                text = "预估流量：${controller.formattedEstimatedUsage}",
                color = RemoteColors.TextSecondary,
                fontSize = 11.5.sp,
                maxLines = 1,
                softWrap = false,
                overflow = TextOverflow.Ellipsis,
                modifier = Modifier.padding(horizontal = 4.dp),
            )

            // Unified GPU Super-Resolution control bar (authoritative Host state + loading spinner)
            val isSrActive = controller.isSuperResConfirmedActive()
            val activeSrTier = controller.activeSuperResTierLabel()
            val srBusy = controller.superResPendingAction != null
            RemoteCardGroup {
                Column(
                    modifier = Modifier.fillMaxWidth().padding(10.dp),
                    verticalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        Text(
                            text = "GPU 无损超分",
                            color = Color.White,
                            fontSize = 13.sp,
                            fontWeight = FontWeight.SemiBold,
                            modifier = Modifier.weight(1f),
                        )
                        if (controller.superResLoadingLabel != null) {
                            Row(
                                verticalAlignment = Alignment.CenterVertically,
                                horizontalArrangement = Arrangement.spacedBy(5.dp),
                            ) {
                                CircularProgressIndicator(
                                    color = Color.White,
                                    strokeWidth = 1.8.dp,
                                    modifier = Modifier.size(12.dp),
                                )
                                Text(
                                    text = controller.superResLoadingLabel ?: "",
                                    color = Color(0xD9FFFFFF),
                                    fontSize = 11.sp,
                                )
                            }
                        } else {
                            Text(
                                text = activeSrTier?.let { "已开启 $it" } ?: "原生输出",
                                color = if (isSrActive) RemoteColors.PrimaryBlue else RemoteColors.TextSecondary,
                                fontSize = 11.sp,
                                fontWeight = if (isSrActive) FontWeight.SemiBold else FontWeight.Normal,
                            )
                        }
                    }
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.spacedBy(7.dp),
                    ) {
                        val pills = listOf(
                            Triple("原生", "off", !isSrActive),
                            Triple("2K 超分", "2k", activeSrTier == "2K"),
                            Triple("4K 超分", "4k", activeSrTier == "4K"),
                        )
                        pills.forEach { (label, mode, active) ->
                            val loading = controller.superResPendingAction == mode
                            Box(
                                modifier = Modifier
                                    .weight(1f)
                                    .clip(RoundedCornerShape(8.dp))
                                    .background(
                                        if (active) RemoteColors.PrimaryBlue.copy(alpha = 0.92f)
                                        else Color.White.copy(alpha = 0.08f)
                                    )
                                    .clickable(enabled = !srBusy) {
                                        val target = if (mode != "off" && active) "off" else mode
                                        controller.requestSuperRes(target)
                                    }
                                    .padding(vertical = 7.dp),
                                contentAlignment = Alignment.Center,
                            ) {
                                Row(
                                    verticalAlignment = Alignment.CenterVertically,
                                    horizontalArrangement = Arrangement.spacedBy(4.dp),
                                ) {
                                    if (loading) {
                                        CircularProgressIndicator(
                                            color = Color.White,
                                            strokeWidth = 1.6.dp,
                                            modifier = Modifier.size(11.dp),
                                        )
                                    }
                                    Text(
                                        text = label,
                                        color = if (active) Color.White else Color.White.copy(alpha = if (srBusy && !loading) 0.5f else 0.85f),
                                        fontSize = 11.5.sp,
                                        fontWeight = if (active) FontWeight.SemiBold else FontWeight.Medium,
                                    )
                                }
                            }
                        }
                    }
                }
            }

            RemoteCardGroup {
                RemoteSwitchRow(
                    title = "使用中转改善网络",
                    subtitle = if (controller.allowPureRelay) "弱网时借中转加速，仅本次连接生效" else "弱网时开启中转辅助优化，支持不断线热切换",
                    checked = controller.forceRelayBoost,
                    onCheckedChange = { enabled ->
                        controller.forceRelayBoost = enabled
                        if (controller.telemetry.connectedSecs > 0L && !controller.telemetry.isRelayOnly && !controller.allowPureRelay) {
                            controller.nativeClient.sendHostCommand(
                                io.qlink.viewer.QlinkNative.HOST_ACTION_QUALITY,
                                enabled,
                                if (enabled) "assist:on" else "assist:off",
                            )
                            controller.inlineToast =
                                if (enabled) "已开启中转辅助优化（不断线）" else "已关闭中转辅助优化（纯 P2P 直连）"
                        } else {
                            onToggleRelayReconnect(enabled)
                        }
                    },
                )
            }
        }
    }
}

@Composable
private fun ScreenSubPage(
    controller: RemoteSessionController,
    scrollState: ScrollState,
    onPush: (DrawerRoute) -> Unit,
    onBack: () -> Unit,
) {
    val activeDisp = controller.displays.firstOrNull { it.index == controller.activeDisplayIndex }
    val curResText = if (activeDisp != null) "${activeDisp.width} × ${activeDisp.height}" else "1920 × 1080"

    Column(modifier = Modifier.fillMaxSize()) {
        RemoteDrawerHeader("屏幕", onBack)
        Column(
            modifier = Modifier.fillMaxSize().verticalScroll(scrollState).padding(14.dp),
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
                        Text(disp.friendlyName, color = Color.White, fontSize = 14.5.sp, fontWeight = FontWeight.Medium, modifier = Modifier.weight(1f))
                        Text(
                            "${disp.width}×${disp.height} · ${if (disp.refreshHz > 0) disp.refreshHz else 60}Hz",
                            color = Color(0x99FFFFFF),
                            fontSize = 11.5.sp,
                        )
                    }
                    RemoteRowDivider()
                }
                // Encoding scale FIRST (recommended): adapts stream size without touching Host physical resolution/Hz
                RemoteNavRow("编码缩放", valueText = if (controller.selectedScalePct == 100) "100% 原生" else "${controller.selectedScalePct}%") {
                    onPush(DrawerRoute.SCREEN_SCALE)
                }
                RemoteRowDivider()
                RemoteNavRow("物理分辨率", valueText = curResText) { onPush(DrawerRoute.SCREEN_RESOLUTION) }
            }

            RemoteCardGroup {
                RemoteSwitchRow(
                    title = "快速切换屏幕",
                    subtitle = "在操作面板快捷栏显示切屏按钮",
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
                    subtitle = "画面自动避开摄像头与挖孔区域",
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
private fun ScreenResolutionSubPage(controller: RemoteSessionController, scrollState: ScrollState, onBack: () -> Unit) {
    val activeDisp = controller.displays.firstOrNull { it.index == controller.activeDisplayIndex } ?: controller.displays.firstOrNull()
    val hostNativeW = activeDisp?.nativeWidth?.takeIf { it > 0 } ?: activeDisp?.width ?: 1920
    val hostNativeH = activeDisp?.nativeHeight?.takeIf { it > 0 } ?: activeDisp?.height ?: 1080
    val curSpec = resolveActiveResolutionSpec(
        activeWidth = controller.telemetry.activeWidth,
        activeHeight = controller.telemetry.activeHeight,
        displayWidth = activeDisp?.width,
        displayHeight = activeDisp?.height,
        selectedScalePct = controller.selectedScalePct,
        superResActive = controller.isSuperResConfirmedActive(),
        selectedResolution = controller.selectedResolution,
    )
    val nativeSpec = "${hostNativeW}x${hostNativeH}"
    val hostModes = buildList {
        val base = if (activeDisp != null && activeDisp.supportedModes.isNotEmpty()) {
            activeDisp.supportedModes.mapNotNull { m ->
                val p = m.trim().lowercase().split("x")
                if (p.size == 2) {
                    val w = p[0].trim().toIntOrNull()
                    val h = p[1].trim().toIntOrNull()
                    if (w != null && h != null) Triple("${w}x${h}", "$w × $h", w to h) else null
                } else null
            }
        } else {
            listOf(
                Triple("1920x1080", "1920 × 1080", 1920 to 1080),
                Triple("1680x1050", "1680 × 1050", 1680 to 1050),
                Triple("1600x900", "1600 × 900", 1600 to 900),
                Triple("1280x720", "1280 × 720", 1280 to 720),
            )
        }
        if (base.none { it.third.first == 3840 && it.third.second == 2160 }) {
            add(Triple("3840x2160", "3840 × 2160 · 4K 超分", 3840 to 2160))
        }
        if (base.none { it.third.first == 2560 && it.third.second == 1440 }) {
            add(Triple("2560x1440", "2560 × 1440 · 2K 超分", 2560 to 1440))
        }
        addAll(base)
    }

    Column(modifier = Modifier.fillMaxSize()) {
        RemoteDrawerHeader("物理分辨率", onBack)
        Column(
            modifier = Modifier.fillMaxSize().verticalScroll(scrollState).padding(14.dp),
            verticalArrangement = Arrangement.spacedBy(10.dp),
        ) {
            RemoteCardGroup {
                val isNative = curSpec == nativeSpec
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .background(if (isNative) RemoteColors.PrimaryBlue else Color.Transparent)
                        .clickable {
                            controller.applyResolution("FOLLOW_HOST", hostNativeW, hostNativeH)
                            controller.inlineToast = "正在恢复原生分辨率 ${hostNativeW}×${hostNativeH}"
                            onBack()
                        }
                        .padding(horizontal = 14.dp, vertical = 13.dp),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    Text("恢复被控端原生", color = Color.White, fontSize = 14.sp, modifier = Modifier.weight(1f))
                    Text("${hostNativeW}×${hostNativeH}", color = if (isNative) Color.White else Color(0x99FFFFFF), fontSize = 12.5.sp)
                    if (isNative) {
                        Spacer(Modifier.width(6.dp))
                        Icon(Icons.Rounded.Check, contentDescription = null, tint = Color.White, modifier = Modifier.size(18.dp))
                    }
                }
            }
            RemoteSectionTitle("主机当前屏支持的模式")
            RemoteCardGroup {
                hostModes.forEachIndexed { idx, (key, label, wh) ->
                    val sel = curSpec == key
                    Row(
                        modifier = Modifier
                            .fillMaxWidth()
                            .background(if (sel) RemoteColors.PrimaryBlue else Color.Transparent)
                            .clickable {
                                when {
                                    label.contains("4K 超分") -> controller.requestSuperRes("4k")
                                    label.contains("2K 超分") -> controller.requestSuperRes("2k")
                                    else -> {
                                        controller.applyResolution(key, wh.first, wh.second)
                                        controller.inlineToast = "正在切换分辨率至 ${wh.first}×${wh.second}"
                                    }
                                }
                                onBack()
                            }
                            .padding(horizontal = 14.dp, vertical = 13.dp),
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        Text(label, color = Color.White, fontSize = 14.sp, modifier = Modifier.weight(1f))
                        if (sel) Icon(Icons.Rounded.Check, contentDescription = null, tint = Color.White, modifier = Modifier.size(18.dp))
                    }
                    if (idx < hostModes.lastIndex) RemoteRowDivider()
                }
            }
        }
    }
}

@Composable
private fun ScreenScaleSubPage(controller: RemoteSessionController, scrollState: ScrollState, onBack: () -> Unit) {
    val scales = listOf(100 to "100% (原生清晰)", 85 to "85% (均衡省流)", 75 to "75% (流畅优先)", 50 to "50% (弱网极速)")
    Column(modifier = Modifier.fillMaxSize()) {
        RemoteDrawerHeader("编码画面缩放", onBack)
        Column(modifier = Modifier.fillMaxSize().verticalScroll(scrollState).padding(12.dp)) {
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
    scrollState: ScrollState,
    onBack: () -> Unit,
) {
    val runtimeHint = when {
        controller.connectedMouseName == "无" -> controller.externalMouseMode.description
        controller.externalMouseMode == ExternalMouseMode.DISABLED -> "已停用外接鼠标直通（仅触控模式）"
        controller.externalMouseMode == ExternalMouseMode.GAME_RELATIVE_LOCKED ->
            if (controller.externalMousePointerCaptured) "指针捕获已激活 · 原始相对位移直通中"
            else "等待系统指针捕获（轻点远程画面激活；未捕获时自动按桌面绝对模式兜底）"
        else -> "桌面绝对零偏移模式 · 画布内隐藏系统指针并直通左右中侧键与滚轮"
    }
    Column(modifier = Modifier.fillMaxSize()) {
        RemoteDrawerHeader("外设", onBack)
        Column(
            modifier = Modifier.fillMaxSize().verticalScroll(scrollState).padding(12.dp),
            verticalArrangement = Arrangement.spacedBy(10.dp),
        ) {
            RemoteCardGroup {
                PeripheralStatusRow(
                    label = "手柄",
                    status = if (controller.connectedGamepadCount > 0) "已连接 ${controller.connectedGamepadCount} 个" else "未连接",
                )
                RemoteRowDivider()
                PeripheralStatusRow(
                    label = "外接键盘",
                    status = if (controller.connectedKeyboardName != "无") controller.connectedKeyboardName else "未连接",
                )
                RemoteRowDivider()
                PeripheralStatusRow(
                    label = "外接鼠标",
                    status = if (controller.connectedMouseName != "无") controller.connectedMouseName else "未连接",
                )
            }
            RemoteCardGroup {
                Column(
                    modifier = Modifier
                        .fillMaxWidth()
                        .padding(horizontal = 14.dp, vertical = 11.dp),
                    verticalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    Text("外接鼠标模式", color = RemoteColors.TextPrimary, fontSize = 14.5.sp, fontWeight = FontWeight.Medium)
                    Row(
                        modifier = Modifier
                            .fillMaxWidth()
                            .clip(RoundedCornerShape(9.dp))
                            .background(RemoteColors.SegmentTrack)
                            .padding(3.dp),
                        horizontalArrangement = Arrangement.spacedBy(3.dp),
                    ) {
                        for (mode in ExternalMouseMode.entries) {
                            val selected = controller.externalMouseMode == mode
                            Box(
                                modifier = Modifier
                                    .weight(1f)
                                    .clip(RoundedCornerShape(7.dp))
                                    .background(if (selected) RemoteColors.PrimaryBlue else Color.Transparent)
                                    .clickable {
                                        controller.externalMouseMode = mode
                                        if (mode != ExternalMouseMode.GAME_RELATIVE_LOCKED) {
                                            controller.externalMousePointerCaptured = false
                                        }
                                        if (mode == ExternalMouseMode.DISABLED) {
                                            controller.externalMousePointerActive = false
                                        }
                                        controller.persist()
                                    }
                                    .padding(vertical = 7.dp),
                                contentAlignment = Alignment.Center,
                            ) {
                                Text(
                                    text = mode.label,
                                    color = if (selected) Color.White else RemoteColors.TextSecondary,
                                    fontSize = 12.5.sp,
                                    fontWeight = if (selected) FontWeight.SemiBold else FontWeight.Medium,
                                )
                            }
                        }
                    }
                    Text(runtimeHint, color = RemoteColors.TextSecondary, fontSize = 11.5.sp, lineHeight = 16.sp)
                }
                RemoteRowDivider()
                RemoteSwitchRow(
                    title = "外接键盘直通",
                    subtitle = "关闭后仅使用虚拟键盘与系统输入法",
                    checked = controller.externalKeyboardEnabled,
                    onCheckedChange = {
                        controller.externalKeyboardEnabled = it
                        controller.persist()
                    },
                )
            }
            RemoteCardGroup {
                RemoteSwitchRow(
                    title = "实时麦克风传声",
                    subtitle = "将手机声音实时传至被控电脑",
                    checked = controller.micActive,
                    onCheckedChange = {
                        controller.micActive = it
                    },
                )
                RemoteRowDivider()
                RemoteSwitchRow(
                    title = "快捷栏显示麦克风",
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
private fun PeripheralStatusRow(label: String, status: String) {
    Row(
        modifier = Modifier
            .fillMaxWidth()
            .padding(horizontal = 14.dp, vertical = 13.dp),
        horizontalArrangement = Arrangement.SpaceBetween,
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Text(label, color = RemoteColors.TextPrimary, fontSize = 14.5.sp, fontWeight = FontWeight.Medium)
        Text(status, color = RemoteColors.TextSecondary, fontSize = 13.sp)
    }
}

@Composable
private fun SecuritySubPage(
    controller: RemoteSessionController,
    scrollState: ScrollState,
    onOpenAutoUnlockDialog: () -> Unit,
    onEditAutoUnlockDialog: () -> Unit,
    onManualUnlockNow: () -> Unit,
    onPushPrivacy: () -> Unit,
    onBack: () -> Unit,
) {
    Column(modifier = Modifier.fillMaxSize()) {
        RemoteDrawerHeader("安全", onBack)
        Column(
            modifier = Modifier.fillMaxSize().verticalScroll(scrollState).padding(14.dp),
            verticalArrangement = Arrangement.spacedBy(10.dp),
        ) {
            RemoteCardGroup {
                RemoteSwitchRow(
                    title = "自动解锁被控端",
                    subtitle = if (controller.hostSessionLocked) {
                        "检测到电脑已锁屏 · 仅保存在本地"
                    } else {
                        "锁屏时经手机验证自动解锁 · 仅保存在本地"
                    },
                    actionLinkText = if (controller.autoUnlockPassword.isEmpty()) "设置密码" else null,
                    onActionLinkClick = if (controller.autoUnlockPassword.isEmpty()) onOpenAutoUnlockDialog else null,
                    checked = controller.autoUnlockEnabled,
                    onCheckedChange = {
                        if (it && controller.autoUnlockPassword.isEmpty()) {
                            onOpenAutoUnlockDialog()
                        } else {
                            controller.autoUnlockEnabled = it
                            controller.persist()
                            if (it && !controller.hostSessionLocked) {
                                controller.inlineToast = "已开启自动解锁（电脑锁屏时自动触发）"
                            }
                        }
                    },
                )
                if (controller.autoUnlockPassword.isNotEmpty() || controller.hostSessionLocked) {
                    RemoteRowDivider()
                    Row(
                        modifier = Modifier
                            .fillMaxWidth()
                            .padding(horizontal = 14.dp, vertical = 10.dp),
                        horizontalArrangement = Arrangement.spacedBy(10.dp),
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        if (controller.autoUnlockPassword.isNotEmpty()) {
                            AppleCapsuleButton(
                                text = "修改密码",
                                onClick = onEditAutoUnlockDialog,
                                containerColor = RemoteColors.CardSurfaceAlt,
                                contentColor = RemoteColors.TextPrimary,
                                height = 34.dp,
                                horizontalPadding = 12.dp,
                                fontSizeSp = 12.5f,
                                modifier = Modifier.weight(1f),
                            )
                            AppleCapsuleButton(
                                text = "立即解锁",
                                onClick = onManualUnlockNow,
                                containerColor = RemoteColors.PrimaryBlue,
                                contentColor = Color.White,
                                height = 34.dp,
                                horizontalPadding = 12.dp,
                                fontSizeSp = 12.5f,
                                modifier = Modifier.weight(1f),
                            )
                        } else {
                            AppleCapsuleButton(
                                text = "设置密码并解锁",
                                onClick = onOpenAutoUnlockDialog,
                                containerColor = RemoteColors.PrimaryBlue,
                                contentColor = Color.White,
                                height = 34.dp,
                                horizontalPadding = 12.dp,
                                fontSizeSp = 12.5f,
                                modifier = Modifier.weight(1f),
                            )
                        }
                    }
                }
            }
            RemoteCardGroup {
                RemoteSwitchRow(
                    title = "远控结束后锁屏",
                    checked = controller.lockOnDisconnect,
                    onCheckedChange = { controller.applyLockOnDisconnect(it) },
                )
            }
            // Host Mute card with seamless expanded child toggle!
            RemoteCardGroup {
                RemoteSwitchRow(
                    title = "被控端静音运行",
                    subtitle = if (controller.hostMuted) "已静音，关闭后恢复" else "电脑扬声器静音，手机仍可听声",
                    checked = controller.hostMuted,
                    onCheckedChange = { controller.applyHostMute(it) },
                )
                AnimatedVisibility(visible = controller.hostMuted) {
                    Column(modifier = Modifier.background(RemoteColors.CardSurfaceAlt)) {
                        RemoteRowDivider()
                        RemoteSwitchRow(
                            title = "退出后恢复电脑声音",
                            checked = controller.restoreHostSoundOnExit,
                            onCheckedChange = { controller.applyRestoreMuteOnExit(it) },
                        )
                    }
                }
            }
            RemoteCardGroup {
                RemoteNavRow(
                    title = "被控端防窥模式",
                    valueText = controller.privacyMode.label,
                ) { onPushPrivacy() }
            }
            RemoteCardGroup {
                RemoteSwitchRow(
                    title = "同步剪贴板",
                    subtitle = "与被控电脑互通复制粘贴",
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
private fun SecurityPrivacySubPage(controller: RemoteSessionController, scrollState: ScrollState, onBack: () -> Unit) {
    Column(modifier = Modifier.fillMaxSize()) {
        RemoteDrawerHeader("被控端防窥模式", onBack)
        Column(
            modifier = Modifier
                .fillMaxSize()
                .verticalScroll(scrollState)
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
    scrollState: ScrollState,
    onCloseDrawer: () -> Unit,
    onBack: () -> Unit,
) {
    Column(modifier = Modifier.fillMaxSize()) {
        RemoteDrawerHeader("工具", onBack)
        Column(
            modifier = Modifier.fillMaxSize().verticalScroll(scrollState).padding(14.dp),
            verticalArrangement = Arrangement.spacedBy(10.dp),
        ) {
            RemoteCardGroup {
                RemoteNavRow("文件传输", icon = Icons.Rounded.FolderCopy) {
                    onCloseDrawer()
                    controller.showFileTransferModal = true
                }
                RemoteRowDivider()
                DrawerNavRow(
                    title = "远程终端",
                    iconContent = { tint -> QlinkIconTerminal(tint = tint, size = 20.dp) },
                    subtitle = "直连电脑命令行",
                ) {
                    onCloseDrawer()
                    controller.showTerminalModal = true
                }
                RemoteRowDivider()
                RemoteNavRow(
                    title = "端口映射",
                    icon = Icons.Rounded.Lan,
                    subtitle = if (controller.portForwards.isEmpty()) "映射电脑端口到手机本地" else "运行中 ${controller.portForwards.size} 条",
                ) {
                    onCloseDrawer()
                    controller.showPortForwardModal = true
                }
            }
            RemoteSectionTitle("被控电脑快捷打开")
            RemoteCardGroup {
                val apps = listOf(
                    "资源管理器" to "explorer.exe",
                    "记事本" to "notepad.exe",
                    "计算器" to "calc.exe",
                    "系统设置" to "ms-settings:",
                )
                apps.forEachIndexed { idx, (label, cmd) ->
                    RemoteNavRow(label) {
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
    scrollState: ScrollState,
    onPush: (DrawerRoute) -> Unit,
    onRequestHostUpdate: () -> Unit,
    onCloseDrawer: () -> Unit,
    onBack: () -> Unit,
) {
    Column(modifier = Modifier.fillMaxSize()) {
        RemoteDrawerHeader("更多", onBack)
        Column(
            modifier = Modifier.fillMaxSize().verticalScroll(scrollState).padding(14.dp),
            verticalArrangement = Arrangement.spacedBy(10.dp),
        ) {
            RemoteCardGroup {
                RemoteNavRow(
                    title = "网络状态",
                    valueText = "${controller.telemetry.rttMs.toInt()} ms",
                ) { onPush(DrawerRoute.MORE_NETWORK) }
                RemoteRowDivider()
                RemoteNavRow(
                    title = "自动隐藏工具栏",
                    valueText = controller.autoHideToolbar.label,
                ) { onPush(DrawerRoute.MORE_AUTOHIDE) }
                RemoteRowDivider()
                RemoteSwitchRow(
                    title = "智能指针加速",
                    subtitle = "开启触控板指针加速曲线：慢移精准微调、快滑大幅提速；关闭则 1:1 线性移动",
                    checked = controller.smartMouseEnabled,
                    onCheckedChange = {
                        controller.smartMouseEnabled = it
                        controller.persist()
                    },
                )
                RemoteRowDivider()
                RemoteNavRow("操控指南") {
                    onCloseDrawer()
                    controller.guideStep = 0
                    controller.showGuideOverlay = true
                }
                RemoteRowDivider()
                RemoteNavRow("一键更新被控端") {
                    onRequestHostUpdate()
                }
            }
        }
    }
}

@Composable
private fun NetworkStatusSubPage(controller: RemoteSessionController, scrollState: ScrollState, onBack: () -> Unit) {
    val t = controller.telemetry
    Column(modifier = Modifier.fillMaxSize()) {
        RemoteDrawerHeader("网络状态", onBack)
        Column(
            modifier = Modifier.fillMaxSize().verticalScroll(scrollState).padding(14.dp),
            verticalArrangement = Arrangement.spacedBy(10.dp),
        ) {
            RemoteCardGroup {
                Column(modifier = Modifier.padding(14.dp), verticalArrangement = Arrangement.spacedBy(7.dp)) {
                    Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                        RemoteSignalBars(controller, showLatency = true)
                    }
                    Spacer(Modifier.height(4.dp))
                    NetKv("帧延时", t.estimatedFrameDelayText)
                    if (t.hasLatencyBreakdown) {
                        NetKv(
                            "延迟分段",
                            String.format(
                                "采%.1f / 编%.1f / 网%.1f / 解%.1f / 显%.1f ms",
                                t.capP50Ms,
                                t.encP50Ms,
                                t.netFecP50Ms,
                                t.decP50Ms,
                                t.presentP50Ms,
                            ),
                        )
                    }
                    NetKv("帧率", "${t.displayFpsText} fps")
                    NetKv("带宽占用", String.format("%.1f Mbps", t.kbps / 1000f))
                    NetKv("丢包率", String.format("%.1f%%", t.lossPct))
                    RemoteRowDivider()
                    NetKv("连接时间", controller.formattedDuration)
                    NetKv("加密通道", t.routeName)
                    NetKv("被控端 IP", t.hostIp)
                    NetKv("控制端 IP", t.clientIp)
                    NetKv("客户端版本", "Android v${io.qlink.viewer.BuildConfig.VERSION_NAME}")
                    NetKv("客户端系统", "Android ${android.os.Build.VERSION.RELEASE}")
                    RemoteRowDivider()
                    NetKv("画面分辨率", t.resolutionLabel.ifBlank { "-" })
                    NetKv("编码格式", t.codecName.ifBlank { "-" })
                    NetKv("采集方式", t.captureMode.ifBlank { "-" })
                }
            }
            RemoteCardGroup {
                RemoteSwitchRow(
                    title = "桌面显示网络状态",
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
private fun AutoHideToolbarSubPage(controller: RemoteSessionController, scrollState: ScrollState, onBack: () -> Unit) {
    Column(modifier = Modifier.fillMaxSize()) {
        RemoteDrawerHeader("自动隐藏工具栏", onBack)
        Column(modifier = Modifier.fillMaxSize().verticalScroll(scrollState).padding(14.dp)) {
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
                        if (sel) QlinkIconCheck(tint = Color.White, size = 18.dp)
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
    scrollState: ScrollState,
    onRequestPowerConfirm: (String) -> Unit,
    onRequestHostUpdate: () -> Unit,
    onBack: () -> Unit,
) {
    Column(modifier = Modifier.fillMaxSize()) {
        RemoteDrawerHeader("系统快捷操作", onBack)
        Column(modifier = Modifier.fillMaxSize().verticalScroll(scrollState).padding(14.dp), verticalArrangement = Arrangement.spacedBy(12.dp)) {
            RemoteCardGroup {
                DrawerNavRow("锁定桌面", iconContent = { tint -> QlinkIconLock(tint = tint, size = 20.dp) }) {
                    controller.triggerLockWorkstation()
                    controller.inlineToast = "已发送锁屏指令"
                }
                RemoteRowDivider()
                DrawerNavRow("重启电脑", iconContent = { tint -> QlinkIconRefreshReset(tint = tint, size = 20.dp) }) { onRequestPowerConfirm("重启电脑") }
                RemoteRowDivider()
                DrawerNavRow("关机", iconContent = { tint -> QlinkIconPower(tint = tint, size = 20.dp) }) { onRequestPowerConfirm("关机") }
            }
            RemoteCardGroup {
                RemoteNavRow("任务管理器", icon = Icons.Rounded.DeveloperBoard) {
                    controller.triggerTaskManager()
                    controller.inlineToast = "已打开任务管理器"
                }
                RemoteRowDivider()
                RemoteNavRow("一键更新被控端", icon = Icons.Rounded.SystemUpdateAlt) {
                    onRequestHostUpdate()
                }
            }
        }
    }
}
