import React, { useEffect, useState } from "react";
import { getVersion } from "@tauri-apps/api/app";
import {
  Activity,
  BadgeCheck,
  Check,
  ChevronDown,
  ClipboardCheck,
  Command,
  Copy,
  EyeOff,
  FolderOpen,
  Gamepad2,
  Globe,
  HardDriveDownload,
  KeyRound,
  Keyboard,
  Lock,
  Mail,
  Monitor,
  MonitorCog,
  Moon,
  Pencil,
  Power,
  RefreshCw,
  RotateCcw,
  Shield,
  ShieldCheck,
  Smartphone,
  Sun,
  Trash2,
  UserCheck,
  VolumeX,
  Wifi,
  X,
} from "./AnimatedIcons";
import {
  AccountSessionInfo,
  AccountUser,
  DEFAULT_HUB_HTTP,
  hubChangePassword,
  hubHealth,
  HubHealth,
  hubLatestUpdate,
  hubListSessions,
  hubLogoutAll,
  hubRevokeSession,
  hubSendBindCode,
  hubSetRelayPolicy,
  hubTotpConfirm,
  hubTotpDisable,
  hubTotpSetup,
  hubUpdateDevice,
  hubUpdateProfile,
  hubVerifyBind,
  isAdminUser,
  LocalDeviceInfo,
  native,
  NetworkDiagReport,
  UpdateManifest,
  VddStatusSnapshot,
} from "../api/hub";
import {
  QLINK_LEGAL_META,
  QLINK_PRIVACY_POLICY,
  QLINK_USER_AGREEMENT,
} from "../data/legalDocs";
import {
  AssistAuthMode,
  buildDefaultFunctionShortcuts,
  CloseAction,
  DEFAULT_FUNCTION_SHORTCUT_DEFS,
  DEFAULT_MAC_KEY_MAPPING,
  DEFAULT_PREFS,
  MacModifierTarget,
  Prefs,
  ProxyMode,
  ThemeMode,
} from "../types/desktop";
import {
  buildSafeProxyUrl,
  compareVersionStrings,
  hashClientPin,
  normalizeKeyboardEventToShortcut,
  shortcutSignature,
  validateHubHttpUrl,
  validateLocalDirPath,
  validateMacAddress,
  validatePinFormat,
  validateProxyConfig,
  verifyClientPin,
} from "../utils/security";
import { AnimatedCheckSvg, AnimatedCountdownRing, ArcSpinnerSvg } from "./AnimatedIcons";
import {
  getPrivacyWallpaperLabel,
  PRIVACY_WALLPAPER_PRESETS,
} from "../assets/privacyWallpapers";

export { DEFAULT_PREFS };
export type { Prefs, ThemeMode, CloseAction };

interface SettingsViewProps {
  prefs: Prefs;
  user: AccountUser;
  token: string;
  localInfo: LocalDeviceInfo | null;
  allowPureRelay?: boolean;
  onAllowPureRelayChanged?: (allow: boolean) => void;
  initialTab?: SettingsTab;
  onUpdatePrefs: (patch: Partial<Prefs>, applyHost?: boolean) => Promise<void> | void;
  onToggleAllowHost: () => Promise<void>;
  onLockNow: () => void;
  onUserUpdated: (user: AccountUser, newToken?: string) => void;
  onLoggedOut: () => void;
  onResetDefaults: () => void;
  onRefreshLocal: () => Promise<LocalDeviceInfo | null>;
  onOpenUpdater?: (manifest: UpdateManifest, currentVer: string, autoStart?: boolean) => void;
  onToast: (msg: string) => void;
}

export type SettingsTab = "general" | "security" | "keyboard" | "network" | "media";

const QUALITY_INTENTS = [
  { id: "auto", label: "智能自适应", sub: "均衡" },
  { id: "office_text", label: "办公锐利", sub: "文字优先" },
  { id: "gaming", label: "电竞极速", sub: "帧率优先" },
  { id: "power_save", label: "省电模式", sub: "低功耗" },
] as const;

// Aligned 1:1 with PC Viewer Top Bar & Host QP/4K thresholds (12M HD, 22M UHD QP9, 35M Original QP6, 55M 4K QP4)
const QUALITY_PRESETS = [
  { id: "auto", label: "自动", sub: "智能", autoQuality: true, bitrateKbps: 12000 },
  { id: "hd", label: "高清", sub: "12M", autoQuality: false, bitrateKbps: 12000 },
  { id: "uhd", label: "超清", sub: "22M", autoQuality: false, bitrateKbps: 22000 },
  { id: "original", label: "原画", sub: "35M", autoQuality: false, bitrateKbps: 35000 },
  { id: "4k", label: "4K", sub: "55M", autoQuality: false, bitrateKbps: 55000 },
] as const;

// 0 represents PC-to-PC Unlimited FPS (bypasses capture rate-limiter & VSync for native 165/240/360Hz+)
const FPS_OPTIONS = [30, 60, 90, 120, 144, 0] as const;

const MAC_KEY_OPTIONS: { value: MacModifierTarget; label: string }[] = [
  { value: "command", label: "⌘ Command" },
  { value: "option", label: "⌥ Option" },
  { value: "control", label: "⌃ Control" },
];

export const SettingsView: React.FC<SettingsViewProps> = ({
  prefs,
  user,
  token,
  localInfo,
  allowPureRelay = true,
  onAllowPureRelayChanged,
  initialTab = "general",
  onUpdatePrefs,
  onToggleAllowHost,
  onLockNow,
  onUserUpdated,
  onLoggedOut,
  onResetDefaults,
  onRefreshLocal,
  onOpenUpdater,
  onToast,
}) => {
  const [tab, setTab] = useState<SettingsTab>(initialTab);
  const [autostart, setAutostart] = useState(false);

  // General helpers
  const [editingDownloadDir, setEditingDownloadDir] = useState(false);
  const [downloadDirDraft, setDownloadDirDraft] = useState(prefs.downloadDir);
  const [showWolAssist, setShowWolAssist] = useState(false);
  const [localMacs, setLocalMacs] = useState<string[]>([]);
  const [loadingMacs, setLoadingMacs] = useState(false);
  const [checkingUpdate, setCheckingUpdate] = useState(false);
  const [updateStatus, setUpdateStatus] = useState("");
  const [testingProxy, setTestingProxy] = useState(false);
  const [legalModal, setLegalModal] = useState<"terms" | "privacy" | null>(null);

  // Security & Account states
  const [showLockConfig, setShowLockConfig] = useState(false);
  const [showPrivacyWallpaperConfig, setShowPrivacyWallpaperConfig] = useState(false);
  const [lockCurPin, setLockCurPin] = useState("");
  const [lockNewPin, setLockNewPin] = useState("");
  const [lockConfirmPin, setLockConfirmPin] = useState("");
  const [lockBusy, setLockBusy] = useState(false);

  const [assistDraft, setAssistDraft] = useState("");
  const [showCustomAssist, setShowCustomAssist] = useState(false);

  const [displayDraft, setDisplayDraft] = useState(user.display_name);
  const [savingProfile, setSavingProfile] = useState(false);

  const [bindChannel, setBindChannel] = useState<null | "sms" | "email">(null);
  const [bindTarget, setBindTarget] = useState("");
  const [bindCode, setBindCode] = useState("");
  const [bindCooldown, setBindCooldown] = useState(0);
  const [bindBusy, setBindBusy] = useState(false);

  const [showPwForm, setShowPwForm] = useState(false);
  const [curPw, setCurPw] = useState("");
  const [newPw, setNewPw] = useState("");
  const [pwBusy, setPwBusy] = useState(false);

  const [totpSecret, setTotpSecret] = useState<string | null>(null);
  const [totpUri, setTotpUri] = useState<string | null>(null);
  const [totpCodeDraft, setTotpCodeDraft] = useState("");
  const [totpBusy, setTotpBusy] = useState(false);
  const [showTotpDisable, setShowTotpDisable] = useState(false);
  const [showSessions, setShowSessions] = useState(false);
  const [sessionsList, setSessionsList] = useState<AccountSessionInfo[]>([]);
  const [sessionsBusy, setSessionsBusy] = useState(false);

  // Keyboard states
  const [recordingLocalOnly, setRecordingLocalOnly] = useState(false);
  const [recordingFuncId, setRecordingFuncId] = useState<string | null>(null);

  // Network states
  const [proxyHostDraft, setProxyHostDraft] = useState(prefs.proxy.host);
  const [proxyPortDraft, setProxyPortDraft] = useState(prefs.proxy.port);
  const [proxyUserDraft, setProxyUserDraft] = useState(prefs.proxy.username);
  const [proxyPassDraft, setProxyPassDraft] = useState(prefs.proxy.password);
  const [serverDraft, setServerDraft] = useState(prefs.hubHttp);
  const [health, setHealth] = useState<HubHealth | null>(null);
  const [pinging, setPinging] = useState(false);
  const [netDiag, setNetDiag] = useState<NetworkDiagReport | null>(null);
  const [diagRunning, setDiagRunning] = useState(false);
  const [diagExporting, setDiagExporting] = useState(false);
  const [copiedId, setCopiedId] = useState(false);
  const [vddStatus, setVddStatus] = useState<VddStatusSnapshot | null>(null);
  const [vddBusy, setVddBusy] = useState(false);

  const refreshVddStatus = async () => {
    setVddBusy(true);
    try {
      const snap = await native.getVddStatus();
      setVddStatus(snap);
    } catch {
      setVddStatus(null);
    } finally {
      setVddBusy(false);
    }
  };

  useEffect(() => {
    if (tab === "security" || tab === "media") {
      void refreshVddStatus();
    }
  }, [tab]);

  useEffect(() => {
    setTab(initialTab);
  }, [initialTab]);

  useEffect(() => {
    setDisplayDraft(user.display_name);
  }, [user.display_name]);

  useEffect(() => {
    setServerDraft(prefs.hubHttp);
  }, [prefs.hubHttp]);

  useEffect(() => {
    setDownloadDirDraft(prefs.downloadDir);
  }, [prefs.downloadDir]);

  useEffect(() => {
    setProxyHostDraft(prefs.proxy.host);
    setProxyPortDraft(prefs.proxy.port);
    setProxyUserDraft(prefs.proxy.username);
    setProxyPassDraft(prefs.proxy.password);
  }, [prefs.proxy]);

  useEffect(() => {
    void native.getAutostart().then(setAutostart).catch(() => {});
  }, []);

  useEffect(() => {
    if (bindCooldown <= 0) return;
    const t = setTimeout(() => setBindCooldown((c) => Math.max(0, c - 1)), 1000);
    return () => clearTimeout(t);
  }, [bindCooldown]);

  const [relayPolicyBusy, setRelayPolicyBusy] = useState(false);

  const runHealthCheck = async (targetUrl?: string) => {
    setPinging(true);
    try {
      const h = await hubHealth(targetUrl || prefs.hubHttp);
      setHealth(h);
      if (typeof h.allow_pure_relay === "boolean") {
        onAllowPureRelayChanged?.(h.allow_pure_relay);
      }
    } catch {
      setHealth(null);
      onToast("无法连接到服务器");
    } finally {
      setPinging(false);
    }
  };

  useEffect(() => {
    if (tab === "network") {
      void runHealthCheck();
    }
  }, [tab]);

  // Global key capture while recording a shortcut
  useEffect(() => {
    if (!recordingLocalOnly && !recordingFuncId) return;
    const onKeyDown = (e: KeyboardEvent) => {
      e.preventDefault();
      e.stopPropagation();
      if (e.key === "Escape") {
        setRecordingLocalOnly(false);
        setRecordingFuncId(null);
        return;
      }
      const combo = normalizeKeyboardEventToShortcut(e);
      if (!combo) {
        onToast("请使用组合键（如 Ctrl+Alt+K）或 F1~F12");
        return;
      }
      const sig = shortcutSignature(combo);

      if (recordingLocalOnly) {
        const exists = prefs.localOnlyShortcuts.some((s) => shortcutSignature(s) === sig);
        if (exists) {
          onToast("该快捷键已在列表中");
        } else {
          void onUpdatePrefs({
            localOnlyShortcuts: [...prefs.localOnlyShortcuts, combo],
          });
          onToast(`已添加本地快捷键 ${combo.join(" + ")}`);
        }
        setRecordingLocalOnly(false);
        return;
      }

      if (recordingFuncId) {
        const conflictEntry = Object.entries(prefs.functionShortcuts).find(
          ([id, keys]) => id !== recordingFuncId && keys.length > 0 && shortcutSignature(keys) === sig
        );
        if (conflictEntry) {
          const conflictDef = DEFAULT_FUNCTION_SHORTCUT_DEFS.find((d) => d.id === conflictEntry[0]);
          onToast(`快捷键冲突：已被「${conflictDef?.label || conflictEntry[0]}」占用`);
          return;
        }
        void onUpdatePrefs({
          functionShortcuts: {
            ...prefs.functionShortcuts,
            [recordingFuncId]: combo,
          },
        });
        onToast(`已更新快捷键 ${combo.join(" + ")}`);
        setRecordingFuncId(null);
      }
    };
    window.addEventListener("keydown", onKeyDown, true);
    return () => window.removeEventListener("keydown", onKeyDown, true);
  }, [recordingLocalOnly, recordingFuncId, prefs.localOnlyShortcuts, prefs.functionShortcuts, onUpdatePrefs, onToast]);

  const activePreset = prefs.autoQuality
    ? "auto"
    : QUALITY_PRESETS.find((p) => !p.autoQuality && p.bitrateKbps === prefs.bitrateKbps)?.id;

  const handleToggleAutostart = async () => {
    const next = !autostart;
    try {
      await native.setAutostart(next);
      setAutostart(next);
      onToast(next ? "已开启开机自动启动" : "已关闭开机自动启动");
    } catch (e: unknown) {
      onToast(String(e));
    }
  };

  const handleTogglePreventSleep = async () => {
    const next = !prefs.preventSleep;
    try {
      await native.setPreventSleep(next);
      await onUpdatePrefs({ preventSleep: next });
      onToast(next ? "已开启防止电脑休眠" : "已关闭防止电脑休眠");
    } catch (e: unknown) {
      onToast(String(e));
    }
  };

  const handleOpenWolAssist = async () => {
    const next = !showWolAssist;
    setShowWolAssist(next);
    if (next && localMacs.length === 0) {
      setLoadingMacs(true);
      try {
        const macs = await native.getLocalMacAddresses();
        setLocalMacs(macs);
      } catch {
        setLocalMacs([]);
      } finally {
        setLoadingMacs(false);
      }
    }
  };

  const handleBindWolMac = async (rawMac: string) => {
    const check = validateMacAddress(rawMac);
    if (!check.ok || !check.value) {
      onToast("网卡 MAC 地址无效");
      return;
    }
    if (!token || !localInfo?.device_id) {
      onToast("请先登录账号后再绑定远程开机网卡");
      return;
    }
    try {
      await hubUpdateDevice(prefs.hubHttp, token, localInfo.device_id, {
        mac_address: check.value,
      });
      await onUpdatePrefs({ wolEnabled: true });
      onToast(`已将网卡 ${check.value} 绑定至云端远程开机`);
    } catch (e: unknown) {
      onToast(e instanceof Error ? e.message : "绑定网卡 MAC 失败");
    }
  };

  const handleToggleWolEnabled = async () => {
    const next = !prefs.wolEnabled;
    await onUpdatePrefs({ wolEnabled: next });
    if (next) {
      try {
        const macs = localMacs.length > 0 ? localMacs : await native.getLocalMacAddresses();
        if (localMacs.length === 0) setLocalMacs(macs);
        const preferred =
          macs.find((e) => e.includes("已连接") || e.toLowerCase().includes("up")) || macs[0];
        const mac = preferred?.split("|")[1]?.trim() || "";
        if (mac && token && localInfo?.device_id) {
          const check = validateMacAddress(mac);
          if (check.ok && check.value) {
            await hubUpdateDevice(prefs.hubHttp, token, localInfo.device_id, {
              mac_address: check.value,
            });
            onToast(`已开启远程开机并同步网卡 ${check.value}`);
            return;
          }
        }
      } catch {}
      onToast("已标记支持远程开机，可展开「开始协助」选择物理网卡绑定");
    } else {
      if (token && localInfo?.device_id) {
        await hubUpdateDevice(prefs.hubHttp, token, localInfo.device_id, {
          mac_address: "",
        }).catch(() => {});
      }
      onToast("已关闭远程开机");
    }
  };

  const [availableUpdate, setAvailableUpdate] = useState<{ manifest: UpdateManifest; currentVer: string } | null>(null);

  const handleCheckUpdate = async () => {
    setCheckingUpdate(true);
    try {
      const [manifest, clientVer] = await Promise.all([
        hubLatestUpdate(prefs.hubHttp),
        getVersion(),
      ]);
      const latest = (manifest.version || "").trim();
      if (latest && compareVersionStrings(latest, clientVer) > 0) {
        setAvailableUpdate({ manifest, currentVer: clientVer });
        setUpdateStatus(`发现新版本 v${latest}（当前 v${clientVer}），点击右侧「一键更新」立即升级`);
        onToast(`发现新版本 v${latest}`);
        onOpenUpdater?.(manifest, clientVer, false);
      } else if (latest) {
        setAvailableUpdate(null);
        setUpdateStatus(`当前客户端 v${clientVer} 已是最新版本`);
        onToast(`已是最新版本 v${clientVer}`);
      } else {
        setAvailableUpdate(null);
        setUpdateStatus(`当前客户端 v${clientVer} · 已连接更新服务`);
        onToast("当前已是最新版本");
      }
    } catch (e: unknown) {
      onToast(e instanceof Error ? e.message : "检查更新失败，请确认网络或服务器设置");
    } finally {
      setCheckingUpdate(false);
    }
  };

  const handleSaveDownloadDir = async () => {
    const check = validateLocalDirPath(downloadDirDraft);
    if (!check.ok) {
      onToast(check.error);
      return;
    }
    try {
      const ensured = await native.ensureLocalFolder(check.value);
      await onUpdatePrefs({ downloadDir: ensured }, true);
      setEditingDownloadDir(false);
      onToast("已更新并应用默认文件存储路径");
    } catch (e: unknown) {
      onToast(String(e));
    }
  };

  const handleToggleClientLock = async () => {
    if (prefs.clientLockEnabled) {
      setShowLockConfig(true);
    } else if (prefs.clientLockPinHash) {
      await onUpdatePrefs({ clientLockEnabled: true });
      onToast("已开启客户端锁定");
    } else {
      setShowLockConfig(true);
    }
  };

  const handleSaveClientPin = async () => {
    setLockBusy(true);
    try {
      if (prefs.clientLockPinHash) {
        const validCur = await verifyClientPin(lockCurPin, prefs.clientLockPinHash);
        if (!validCur) {
          onToast("当前锁屏密码错误");
          return;
        }
      }
      const fmt = validatePinFormat(lockNewPin);
      if (!fmt.ok) {
        onToast(fmt.error);
        return;
      }
      if (fmt.value !== lockConfirmPin.trim()) {
        onToast("两次输入的锁屏密码不一致");
        return;
      }
      const hashed = await hashClientPin(fmt.value);
      await onUpdatePrefs({ clientLockEnabled: true, clientLockPinHash: hashed });
      setLockCurPin("");
      setLockNewPin("");
      setLockConfirmPin("");
      setShowLockConfig(false);
      onToast("客户端锁屏密码已设置并启用");
    } finally {
      setLockBusy(false);
    }
  };

  const handleDisableClientLock = async () => {
    if (!prefs.clientLockPinHash) {
      await onUpdatePrefs({ clientLockEnabled: false });
      return;
    }
    setLockBusy(true);
    try {
      const ok = await verifyClientPin(lockCurPin, prefs.clientLockPinHash);
      if (!ok) {
        onToast("请输入正确的当前锁屏密码以关闭锁定");
        return;
      }
      await onUpdatePrefs({ clientLockEnabled: false });
      setLockCurPin("");
      setShowLockConfig(false);
      onToast("已关闭客户端锁定");
    } finally {
      setLockBusy(false);
    }
  };

  const handleSaveProfile = async () => {
    const name = displayDraft.trim();
    if (!name) return;
    setSavingProfile(true);
    try {
      const res = await hubUpdateProfile(prefs.hubHttp, token, name);
      onUserUpdated(res.user);
      onToast("昵称已更新");
    } catch (e: unknown) {
      onToast(e instanceof Error ? e.message : "保存失败");
    } finally {
      setSavingProfile(false);
    }
  };

  const handleSendBindOtp = async () => {
    if (!bindChannel || !bindTarget.trim()) return;
    setBindBusy(true);
    try {
      const res = await hubSendBindCode(prefs.hubHttp, token, bindTarget.trim(), bindChannel);
      setBindCooldown(60);
      onToast(`验证码已发送至 ${res.masked_target || bindTarget.trim()}`);
    } catch (e: unknown) {
      onToast(e instanceof Error ? e.message : "发送失败");
    } finally {
      setBindBusy(false);
    }
  };

  const handleVerifyBind = async () => {
    if (!bindChannel || !bindTarget.trim() || bindCode.trim().length !== 6) return;
    setBindBusy(true);
    try {
      const res = await hubVerifyBind(
        prefs.hubHttp,
        token,
        bindTarget.trim(),
        bindCode.trim(),
        bindChannel
      );
      onUserUpdated(res.user);
      setBindChannel(null);
      setBindTarget("");
      setBindCode("");
      onToast(bindChannel === "sms" ? "手机号已验证绑定" : "邮箱已验证绑定");
    } catch (e: unknown) {
      onToast(e instanceof Error ? e.message : "验证失败");
    } finally {
      setBindBusy(false);
    }
  };

  const handleChangePassword = async () => {
    if (!curPw || newPw.length < 6) {
      onToast("新密码至少 6 位");
      return;
    }
    setPwBusy(true);
    try {
      const res = await hubChangePassword(prefs.hubHttp, token, curPw, newPw);
      onUserUpdated(res.user, res.token);
      setCurPw("");
      setNewPw("");
      setShowPwForm(false);
      onToast("密码已修改，其他设备已自动下线");
    } catch (e: unknown) {
      onToast(e instanceof Error ? e.message : "修改失败");
    } finally {
      setPwBusy(false);
    }
  };

  const handleToggleLocalHub = async () => {
    try {
      if (localInfo?.local_hub_running) {
        await native.stopLocalHub();
        onToast("已停止本地中继服务");
      } else {
        const url = await native.startLocalHub();
        onToast(`本地服务已运行于 ${url}`);
      }
      await onRefreshLocal();
    } catch (e: unknown) {
      onToast(String(e));
    }
  };

  const handleSaveProxy = async (nextMode: ProxyMode) => {
    if (nextMode === "none") {
      await onUpdatePrefs(
        {
          proxy: { ...prefs.proxy, mode: "none" },
        },
        true
      );
      onToast("已关闭网络代理");
      return;
    }
    const v = validateProxyConfig(nextMode, proxyHostDraft, proxyPortDraft);
    if (!v.ok) {
      onToast(v.error);
      return;
    }
    await onUpdatePrefs(
      {
        proxy: {
          mode: nextMode,
          host: proxyHostDraft.trim(),
          port: proxyPortDraft.trim(),
          username: proxyUserDraft.trim(),
          password: proxyPassDraft,
        },
      },
      true
    );
    onToast(`已保存并应用 ${nextMode.toUpperCase()} 代理配置`);
  };

  const handleTestProxy = async () => {
    const mode = prefs.proxy.mode;
    const v = validateProxyConfig(mode, proxyHostDraft, proxyPortDraft);
    if (!v.ok) {
      onToast(v.error);
      return;
    }
    const candidateUrl = buildSafeProxyUrl({
      mode,
      host: proxyHostDraft.trim(),
      port: proxyPortDraft.trim(),
      username: proxyUserDraft.trim(),
      password: proxyPassDraft,
    });
    if (!candidateUrl) {
      onToast("请输入有效的代理地址与端口");
      return;
    }
    setTestingProxy(true);
    try {
      const report = await native.testProxyConnectivity(candidateUrl, prefs.hubHttp);
      onToast(report.detail);
    } catch (e: unknown) {
      onToast(String(e));
    } finally {
      setTestingProxy(false);
    }
  };

  const handleRunNetDiag = async () => {
    setDiagRunning(true);
    try {
      const report = await native.runNetworkDiag(buildSafeProxyUrl(prefs.proxy));
      setNetDiag(report);
      onToast("P2P 网络诊断完成");
    } catch (e: unknown) {
      onToast(String(e));
    } finally {
      setDiagRunning(false);
    }
  };

  const handleExportDiag = async () => {
    setDiagExporting(true);
    try {
      const res = await native.exportDiagnosticsBundle(buildSafeProxyUrl(prefs.proxy));
      onToast(`已导出黑匣子诊断包（${res.host_events} 条事件）：${res.path}`);
    } catch (e: unknown) {
      onToast(String(e));
    } finally {
      setDiagExporting(false);
    }
  };

  const tabs: { id: SettingsTab; label: string }[] = [
    { id: "general", label: "常规" },
    { id: "security", label: "安全" },
    { id: "keyboard", label: "键盘" },
    { id: "network", label: "网络" },
    { id: "media", label: "画面" },
  ];

  return (
    <div className="stage-anim">
      <div className="settings-sticky-head">
        <div className="stage-title-row" style={{ marginBottom: 14 }}>
          <h1>设置</h1>
        </div>

        <div className="uu-tabs" role="tablist">
          {tabs.map((t) => (
            <button
              key={t.id}
              role="tab"
              aria-selected={tab === t.id}
              className={`uu-tab-btn ${tab === t.id ? "active" : ""}`}
              onClick={() => setTab(t.id)}
            >
              {t.label}
              {tab === t.id && <span className="uu-tab-indicator" />}
            </button>
          ))}
        </div>
      </div>

      <div className="settings-content" key={tab}>
        {/* ==================== TAB: 常规 ==================== */}
        {tab === "general" && (
          <div className="settings-stack">
            {/* Grouped Card: 开机自动启动 + 远程开机 */}
            <div className="set-card">
              <div className="set-item">
                <div className="set-item-left">
                  <span className="set-icon">
                    <MonitorCog size={18} />
                  </span>
                  <div className="set-meta">
                    <div className="set-title">开机自动启动</div>
                  </div>
                </div>
                <div className="set-item-right">
                  <span className="switch-state">{autostart ? "开" : "关"}</span>
                  <button
                    className={`switch ${autostart ? "on" : ""}`}
                    onClick={() => void handleToggleAutostart()}
                    aria-label="开机自动启动"
                  />
                </div>
              </div>

              <div className="set-item set-item-indented">
                <div className="set-item-left">
                  <div className="set-meta">
                    <div className="set-title">允许通过远程开机启动</div>
                    <div className="set-sub">
                      协助配置本设备进行远程开机（Wake-on-LAN）
                      <button
                        type="button"
                        className="inline-link-btn"
                        onClick={() => void handleOpenWolAssist()}
                      >
                        {showWolAssist ? "收起协助" : "开始协助"}
                      </button>
                    </div>
                  </div>
                </div>
                <div className="set-item-right">
                  <span className="switch-state">{prefs.wolEnabled ? "开" : "关"}</span>
                  <button
                    className={`switch ${prefs.wolEnabled ? "on" : ""}`}
                    onClick={() => void handleToggleWolEnabled()}
                    aria-label="允许通过远程开机启动"
                  />
                </div>
              </div>

              {showWolAssist && (
                <div className="set-subpanel panel-anim">
                  <div className="set-subpanel-title">
                    <Power size={14} /> 本机网卡 MAC 地址（用于配置设备 WoL）
                  </div>
                  {loadingMacs ? (
                    <div className="set-sub">正在检测物理网卡...</div>
                  ) : localMacs.length === 0 ? (
                    <div className="set-sub">
                      未检测到物理网卡，请在主板 BIOS 开启「Wake on PCI-E / LAN」并在网卡属性启用魔术封包唤醒。
                    </div>
                  ) : (
                    <div className="wol-mac-list">
                      {localMacs.map((entry) => {
                        const [name, mac, status] = entry.split("|");
                        return (
                          <div className="wol-mac-row" key={entry}>
                            <div>
                              <span className="set-title" style={{ fontSize: 13.5 }}>
                                {name || "以太网"}
                              </span>
                              <span className="set-sub" style={{ marginLeft: 8 }}>
                                {status}
                              </span>
                            </div>
                            <div className="inline-row" style={{ gap: 6 }}>
                              <code className="mono-chip">{mac}</code>
                              <button
                                className="btn btn-sm"
                                onClick={() => {
                                  void navigator.clipboard.writeText(mac || "");
                                  onToast("已复制 MAC 地址");
                                }}
                              >
                                <Copy size={12} /> 复制
                              </button>
                              <button
                                className="btn btn-sm btn-primary"
                                onClick={() => void handleBindWolMac(mac || "")}
                              >
                                绑定云端
                              </button>
                            </div>
                          </div>
                        );
                      })}
                    </div>
                  )}
                </div>
              )}
            </div>

            {/* 防止电脑休眠 */}
            <div className="set-card">
              <div className="set-item">
                <div className="set-item-left">
                  <span className="set-icon">
                    <Sun size={18} />
                  </span>
                  <div className="set-meta">
                    <div className="set-title">防止电脑休眠</div>
                    <div className="set-sub">休眠将导致电脑无法远程控制（强烈推荐开启）</div>
                  </div>
                </div>
                <div className="set-item-right">
                  <span className="switch-state">{prefs.preventSleep ? "开" : "关"}</span>
                  <button
                    className={`switch ${prefs.preventSleep ? "on" : ""}`}
                    onClick={() => void handleTogglePreventSleep()}
                    aria-label="防止电脑休眠"
                  />
                </div>
              </div>
            </div>

            {/* 自动更新 */}
            <div className="set-card">
              <div className="set-item">
                <div className="set-item-left">
                  <span className="set-icon">
                    <RefreshCw size={17} />
                  </span>
                  <div className="set-meta">
                    <div className="set-title">自动更新</div>
                    <div className="set-sub">
                      {updateStatus ||
                        "开启后会在电脑闲时自动更新，避免打扰（电脑休眠时无法更新）"}
                    </div>
                  </div>
                </div>
                <div className="set-item-right" style={{ gap: 8 }}>
                  {availableUpdate && onOpenUpdater && (
                    <button
                      className="btn btn-primary btn-sm"
                      onClick={() =>
                        onOpenUpdater(availableUpdate.manifest, availableUpdate.currentVer, true)
                      }
                    >
                      一键更新 v{availableUpdate.manifest.version}
                    </button>
                  )}
                  <button
                    className="btn btn-sm"
                    disabled={checkingUpdate}
                    onClick={() => void handleCheckUpdate()}
                  >
                    {checkingUpdate ? "检查中..." : "检查更新"}
                  </button>
                  <span className="switch-state">{prefs.autoUpdate ? "开" : "关"}</span>
                  <button
                    className={`switch ${prefs.autoUpdate ? "on" : ""}`}
                    onClick={() => {
                      const next = !prefs.autoUpdate;
                      void onUpdatePrefs({ autoUpdate: next });
                      if (next) void handleCheckUpdate();
                      else onToast("已关闭闲时自动更新");
                    }}
                    aria-label="自动更新"
                  />
                </div>
              </div>
            </div>

            {/* 远程协助剪贴板识别 */}
            <div className="set-card">
              <div className="set-item">
                <div className="set-item-left">
                  <span className="set-icon">
                    <ClipboardCheck size={18} />
                  </span>
                  <div className="set-meta">
                    <div className="set-title">远程协助剪贴板识别</div>
                    <div className="set-sub">开启后，可检测剪贴板中邀请协助的信息，快速发起远控</div>
                  </div>
                </div>
                <div className="set-item-right">
                  <span className="switch-state">{prefs.clipboardAssistDetect ? "开" : "关"}</span>
                  <button
                    className={`switch ${prefs.clipboardAssistDetect ? "on" : ""}`}
                    onClick={() =>
                      void onUpdatePrefs({ clipboardAssistDetect: !prefs.clipboardAssistDetect })
                    }
                    aria-label="远程协助剪贴板识别"
                  />
                </div>
              </div>
            </div>

            {/* 文件传输存储路径 */}
            <div className="set-card">
              <div className="set-item">
                <div className="set-item-left" style={{ minWidth: 0, flex: 1 }}>
                  <span className="set-icon">
                    <HardDriveDownload size={18} />
                  </span>
                  <div className="set-meta" style={{ minWidth: 0, flex: 1 }}>
                    <div className="set-title">传输文件默认存储路径</div>
                    {editingDownloadDir ? (
                      <div className="inline-row" style={{ marginTop: 6 }}>
                        <input
                          className="input mono"
                          value={downloadDirDraft}
                          onChange={(e) => setDownloadDirDraft(e.target.value)}
                          placeholder="例如 C:\Users\YourName\Downloads\Qlink"
                        />
                        <button
                          className="btn btn-primary btn-sm"
                          style={{ flexShrink: 0 }}
                          onClick={() => void handleSaveDownloadDir()}
                        >
                          保存
                        </button>
                        <button
                          className="btn btn-sm"
                          style={{ flexShrink: 0 }}
                          onClick={() => {
                            setDownloadDirDraft(prefs.downloadDir);
                            setEditingDownloadDir(false);
                          }}
                        >
                          取消
                        </button>
                      </div>
                    ) : (
                      <div className="set-sub mono" style={{ overflow: "hidden", textOverflow: "ellipsis" }}>
                        {prefs.downloadDir || "默认下载目录"}
                      </div>
                    )}
                  </div>
                </div>
                {!editingDownloadDir && (
                  <div className="set-item-right" style={{ gap: 4 }}>
                    <button
                      className="tb-icon-btn"
                      title="修改存储路径"
                      onClick={() => setEditingDownloadDir(true)}
                    >
                      <Pencil size={15} />
                    </button>
                    <button
                      className="tb-icon-btn"
                      title="打开文件夹"
                      onClick={async () => {
                        try {
                          const target =
                            prefs.downloadDir || (await native.getDefaultDownloadDir());
                          if (!target) return;
                          await native.openLocalFolder(target);
                        } catch (e: unknown) {
                          onToast(String(e));
                        }
                      }}
                    >
                      <FolderOpen size={15} />
                    </button>
                  </div>
                )}
              </div>
            </div>

            {/* 外观主题 + 关闭窗口时 */}
            <div className="set-card">
              <div className="set-item">
                <div className="set-item-left">
                  <span className="set-icon">
                    <Moon size={17} />
                  </span>
                  <div className="set-meta">
                    <div className="set-title">界面外观</div>
                    <div className="set-sub">支持浅色、深色或跟随系统自动切换</div>
                  </div>
                </div>
                <div
                  className="seg-control"
                  style={{ gridTemplateColumns: "1fr 1fr 1fr", width: 192, marginBottom: 0 }}
                >
                  <div
                    className="seg-thumb"
                    style={{
                      width: "calc(33.33% - 2px)",
                      transform:
                        prefs.theme === "light"
                          ? "translateX(0%)"
                          : prefs.theme === "dark"
                            ? "translateX(100%)"
                            : "translateX(200%)",
                    }}
                  />
                  {(["light", "dark", "system"] as ThemeMode[]).map((m) => (
                    <button
                      key={m}
                      type="button"
                      className={`seg-btn ${prefs.theme === m ? "active" : ""}`}
                      style={{ height: 28, fontSize: 13 }}
                      onClick={() => void onUpdatePrefs({ theme: m })}
                    >
                      {m === "light" ? "浅色" : m === "dark" ? "深色" : "自动"}
                    </button>
                  ))}
                </div>
              </div>

              <div className="set-item">
                <div className="set-item-left">
                  <span className="set-icon">
                    <Monitor size={17} />
                  </span>
                  <div className="set-meta">
                    <div className="set-title">关闭窗口时</div>
                  </div>
                </div>
                <select
                  className="uu-select"
                  value={prefs.closeAction}
                  onChange={(e) => {
                    const action = e.target.value as CloseAction;
                    void native.setCloseAction(action).catch(() => {});
                    void onUpdatePrefs({ closeAction: action });
                    onToast(
                      action === "minimize"
                        ? "关闭窗口时将最小化至任务栏"
                        : "关闭窗口时将直接退出程序"
                    );
                  }}
                >
                  <option value="minimize">最小化至任务栏</option>
                  <option value="quit">退出程序</option>
                </select>
              </div>
            </div>

            {/* 账号状态卡片（类似截图 6 底部身份认证卡片） */}
            <div className="set-card">
              <div className="set-item">
                <div className="set-item-left">
                  <span className="set-icon">
                    <UserCheck size={18} />
                  </span>
                  <div className="set-meta">
                    <div className="set-title">账号认证状态</div>
                    <div className="set-sub">
                      {user.display_name}（{user.username}）
                    </div>
                  </div>
                </div>
                <button
                  className="status-pill-btn"
                  onClick={() => setTab("security")}
                  title="管理账号绑定与安全"
                >
                  <BadgeCheck size={14} />
                  {user.phone_verified || user.email_verified
                    ? "已通过 Qlink 账号认证"
                    : "前往完善安全绑定"}
                </button>
              </div>
            </div>

            {/* 关于、协议与 ICP 备案合规公示 */}
            <div className="set-card">
              <div className="set-item">
                <div className="set-item-left">
                  <span className="set-icon">
                    <ShieldCheck size={18} />
                  </span>
                  <div className="set-meta">
                    <div className="set-title">关于轻连 Qlink · 协议与隐私</div>
                    <div className="set-sub">
                      官方网站 {QLINK_LEGAL_META.domain} · 联系邮箱 {QLINK_LEGAL_META.contactEmail}
                    </div>
                  </div>
                </div>
                <div className="set-item-right" style={{ gap: 8 }}>
                  <button className="btn btn-sm" onClick={() => setLegalModal("terms")}>
                    用户协议
                  </button>
                  <button className="btn btn-sm" onClick={() => setLegalModal("privacy")}>
                    隐私政策
                  </button>
                </div>
              </div>
              <div className="set-item">
                <div className="set-item-left">
                  <span className="set-icon">
                    <Globe size={17} />
                  </span>
                  <div className="set-meta">
                    <div className="set-title">互联网信息服务 ICP 备案</div>
                    <div className="set-sub">
                      {QLINK_LEGAL_META.icpNumber
                        ? QLINK_LEGAL_META.icpNumber
                        : "已通过省通管局备案审核（待填入正式备案号）"}
                    </div>
                  </div>
                </div>
                <a
                  href={QLINK_LEGAL_META.miitUrl}
                  target="_blank"
                  rel="noreferrer"
                  className="btn btn-sm"
                  style={{ textDecoration: "none" }}
                >
                  工信部备案查询
                </a>
              </div>
            </div>

            {legalModal && (() => {
              const doc = legalModal === "terms" ? QLINK_USER_AGREEMENT : QLINK_PRIVACY_POLICY;
              return (
                <div className="login-modal-backdrop" onClick={() => setLegalModal(null)}>
                  <div
                    className="login-modal-card"
                    style={{ maxWidth: 560 }}
                    onClick={(e) => e.stopPropagation()}
                  >
                    <div className="login-modal-head">
                      <div>
                        <h3>{doc.title}</h3>
                        <div style={{ fontSize: 11, color: "var(--text-muted)", marginTop: 2 }}>
                          生效日期：{doc.effectiveDate} · {QLINK_LEGAL_META.operator}
                        </div>
                      </div>
                      <button
                        type="button"
                        className="tb-icon-btn"
                        aria-label="关闭"
                        onClick={() => setLegalModal(null)}
                      >
                        <X size={15} />
                      </button>
                    </div>
                    <div className="login-modal-body" style={{ maxHeight: "56vh", overflowY: "auto" }}>
                      <p style={{ color: "var(--text-secondary)", fontSize: 12.5 }}>{doc.summary}</p>
                      {doc.sections.map((sec) => (
                        <div key={sec.heading} style={{ marginTop: 12 }}>
                          <p style={{ fontWeight: 600, marginBottom: 4 }}>{sec.heading}</p>
                          {sec.paragraphs.map((p, i) => (
                            <p key={i} style={{ marginBottom: 6, lineHeight: 1.65 }}>
                              {p}
                            </p>
                          ))}
                        </div>
                      ))}
                    </div>
                    <div
                      className="login-modal-foot"
                      style={{ display: "flex", justifyContent: "space-between", alignItems: "center" }}
                    >
                      <button
                        type="button"
                        className="login-legal-link"
                        onClick={() => setLegalModal(legalModal === "terms" ? "privacy" : "terms")}
                      >
                        切换查看{legalModal === "terms" ? "《隐私保护政策》" : "《用户服务协议》"}
                      </button>
                      <button
                        type="button"
                        className="btn btn-primary btn-sm"
                        onClick={() => setLegalModal(null)}
                      >
                        我知道了
                      </button>
                    </div>
                  </div>
                </div>
              );
            })()}
          </div>
        )}

        {/* ==================== TAB: 安全 ==================== */}
        {tab === "security" && (
          <div className="settings-stack">
            {/* 允许同账号控制本设备 */}
            <div className="set-card">
              <div className="set-item">
                <div className="set-item-left">
                  <span className="set-icon">
                    <Monitor size={18} />
                  </span>
                  <div className="set-meta">
                    <div className="set-title">允许同账号控制本设备</div>
                    <div className="set-sub">开启后，登录同一 Qlink 账号的设备可免验证码直连本机</div>
                  </div>
                </div>
                <div className="set-item-right">
                  <span className="switch-state">{localInfo?.host_running ? "开" : "关"}</span>
                  <button
                    className={`switch ${localInfo?.host_running ? "on" : ""}`}
                    onClick={() => void onToggleAllowHost()}
                    aria-label="允许同账号控制本设备"
                  />
                </div>
              </div>
            </div>

            {/* 允许他人远程协助 */}
            <div className="set-card">
              <div className="set-item">
                <div className="set-item-left">
                  <span className="set-icon">
                    <ShieldCheck size={18} />
                  </span>
                  <div className="set-meta">
                    <div className="set-title">允许他人远程协助</div>
                    <div className="set-sub">关闭后将拒绝外部伙伴通过协助验证码发起连接</div>
                  </div>
                </div>
                <div className="set-item-right">
                  <span className="switch-state">{prefs.allowRemoteAssist ? "开" : "关"}</span>
                  <button
                    className={`switch ${prefs.allowRemoteAssist ? "on" : ""}`}
                    onClick={() => {
                      const next = !prefs.allowRemoteAssist;
                      void onUpdatePrefs({ allowRemoteAssist: next }, true);
                      onToast(next ? "已允许他人远程协助" : "已暂停他人远程协助");
                    }}
                    aria-label="允许他人远程协助"
                  />
                </div>
              </div>
            </div>

            {/* 远程协助连接方式 + 验证码连接（组合卡片，还原截图 7） */}
            <div className="set-card">
              <div className="set-item">
                <div className="set-item-left">
                  <span className="set-icon">
                    <Shield size={18} />
                  </span>
                  <div className="set-meta">
                    <div className="set-title">远程协助连接本设备的方式</div>
                    <div className="set-sub">
                      同账号设备免验证码直连；他人通过本机【设备 ID】+【验证码】发起远程协助
                    </div>
                  </div>
                </div>
              </div>

              <div className="set-item set-item-indented">
                <div className="set-item-left">
                  <div className="set-meta">
                    <div className="set-title">验证码连接</div>
                    <div className="set-sub mono">
                      当前验证码：{localInfo?.assist_code || "---"}
                    </div>
                  </div>
                </div>
                <div className="inline-row" style={{ gap: 8 }}>
                  <select
                    className="uu-select"
                    value={prefs.assistAuthMode}
                    onChange={async (e) => {
                      const mode = e.target.value as AssistAuthMode;
                      if (mode === "custom_fixed") {
                        if (prefs.customAssistCode) {
                          try {
                            await native.setAssistCode(prefs.customAssistCode);
                            await onRefreshLocal();
                            await onUpdatePrefs({ assistAuthMode: mode }, true);
                            onToast("已切换至已保存的自定义固定安全码");
                          } catch {
                            setShowCustomAssist(true);
                          }
                        } else {
                          setShowCustomAssist(true);
                          await onUpdatePrefs({ assistAuthMode: mode });
                        }
                      } else {
                        await native.refreshAssistCode().catch(() => {});
                        await onRefreshLocal();
                        await onUpdatePrefs({ assistAuthMode: mode }, true);
                        onToast("已切换为临时验证码并刷新");
                      }
                    }}
                  >
                    <option value="temp_only">临时验证码</option>
                    <option value="custom_fixed">使用自定义固定安全码</option>
                  </select>
                  <button
                    className="btn btn-sm"
                    title="自定义安全码"
                    onClick={() => {
                      if (!showCustomAssist && prefs.customAssistCode && !assistDraft) {
                        setAssistDraft(prefs.customAssistCode);
                      }
                      setShowCustomAssist((v) => !v);
                    }}
                  >
                    自定义
                  </button>
                  <button
                    className="tb-icon-btn"
                    title="刷新临时验证码"
                    onClick={async () => {
                      await native.refreshAssistCode();
                      await onRefreshLocal();
                      const nextMode =
                        prefs.assistAuthMode === "custom_fixed"
                          ? "temp_only"
                          : prefs.assistAuthMode;
                      await onUpdatePrefs({ assistAuthMode: nextMode }, true);
                      onToast("安全码已刷新");
                    }}
                  >
                    <RefreshCw size={14} />
                  </button>
                </div>
              </div>

              {showCustomAssist && (
                <div className="set-subpanel panel-anim">
                  <div className="inline-row">
                    <input
                      className="input mono"
                      value={assistDraft}
                      onChange={(e) => setAssistDraft(e.target.value)}
                      placeholder="输入 4~16 位字母或数字安全码"
                      maxLength={16}
                    />
                    <button
                      className="btn btn-sm btn-primary"
                      style={{ flexShrink: 0 }}
                      onClick={async () => {
                        try {
                          const applied = await native.setAssistCode(assistDraft);
                          await onRefreshLocal();
                          await onUpdatePrefs(
                            { assistAuthMode: "custom_fixed", customAssistCode: applied },
                            true
                          );
                          setAssistDraft("");
                          setShowCustomAssist(false);
                          onToast("自定义安全码已持久化并生效");
                        } catch (e: unknown) {
                          onToast(String(e));
                        }
                      }}
                    >
                      应用
                    </button>
                  </div>
                </div>
              )}
            </div>

            {/* 被远程协助时允许文件互传 */}
            <div className="set-card">
              <div className="set-item">
                <div className="set-item-left">
                  <span className="set-icon">
                    <FolderOpen size={18} />
                  </span>
                  <div className="set-meta">
                    <div className="set-title">被远程协助时允许文件互传</div>
                    <div className="set-sub">关闭后仅禁止他人协助时的文件传输，同账号设备不受影响</div>
                  </div>
                </div>
                <div className="set-item-right">
                  <span className="switch-state">{prefs.allowAssistFileTransfer ? "开" : "关"}</span>
                  <button
                    className={`switch ${prefs.allowAssistFileTransfer ? "on" : ""}`}
                    onClick={() =>
                      void onUpdatePrefs(
                        { allowAssistFileTransfer: !prefs.allowAssistFileTransfer },
                        true
                      )
                    }
                    aria-label="被远程协助时允许文件互传"
                  />
                </div>
              </div>

              <div className="set-item">
                <div className="set-item-left">
                  <span className="set-icon">
                    <EyeOff size={18} />
                  </span>
                  <div className="set-meta">
                    <div className="set-title">被控时默认开启防窥隐私屏</div>
                    <div className="set-sub">
                      远控接入时自动展示防窥屏保壁纸（当前：{getPrivacyWallpaperLabel(prefs.privacyWallpaper)}），防止旁人窥视本机画面
                    </div>
                  </div>
                </div>
                <div className="set-item-right">
                  <button
                    className="privacy-wp-pill"
                    onClick={() => setShowPrivacyWallpaperConfig((v) => !v)}
                    title="选择隐私屏保壁纸"
                  >
                    <span>{getPrivacyWallpaperLabel(prefs.privacyWallpaper)}</span>
                    <ChevronDown
                      size={14}
                      style={{
                        transform: showPrivacyWallpaperConfig ? "rotate(180deg)" : "none",
                        transition: "transform 0.2s",
                      }}
                    />
                  </button>
                  <span className="switch-state">{prefs.privacyScreen ? "开" : "关"}</span>
                  <button
                    className={`switch ${prefs.privacyScreen ? "on" : ""}`}
                    onClick={() =>
                      void onUpdatePrefs({ privacyScreen: !prefs.privacyScreen }, true)
                    }
                    aria-label="防窥隐私屏"
                  />
                </div>
              </div>

              {showPrivacyWallpaperConfig && (
                <div className="set-subpanel panel-anim">
                  <div className="set-sub" style={{ marginBottom: 10 }}>
                    选择被控端防窥隐私屏显示的壁纸风格，自动适配不同显示器比例与多屏分辨率（支持快捷键 Ctrl+Alt+P 紧急解除）。
                  </div>
                  <div className="privacy-wp-grid">
                    {PRIVACY_WALLPAPER_PRESETS.map((wp) => {
                      const active = prefs.privacyWallpaper === wp.id;
                      return (
                        <button
                          key={wp.id}
                          type="button"
                          className={`privacy-wp-card ${active ? "active" : ""}`}
                          onClick={() => {
                            void onUpdatePrefs({ privacyWallpaper: wp.id }, true);
                            onToast(`隐私屏保壁纸已设为「${wp.label}」`);
                          }}
                        >
                          <div className="privacy-wp-thumb">
                            {wp.thumb ? (
                              <img src={wp.thumb} alt={wp.label} loading="lazy" />
                            ) : (
                              <div className="privacy-wp-solid-black">
                                <Lock size={15} />
                              </div>
                            )}
                            {active && (
                              <span className="privacy-wp-badge" aria-hidden="true">
                                <Check size={11} />
                              </span>
                            )}
                          </div>
                          <span className="privacy-wp-name">{wp.label}</span>
                        </button>
                      );
                    })}
                  </div>
                </div>
              )}
              <div className="set-item">
                <div className="set-item-left">
                  <span className="set-icon">
                    <MonitorCog size={18} />
                  </span>
                  <div className="set-meta">
                    <div className="set-title">
                      虚拟超级屏（Qlink Super Display）
                      <span
                        style={{
                          marginLeft: 8,
                          fontSize: 11,
                          padding: "2px 7px",
                          borderRadius: 999,
                          background:
                            vddStatus?.status === "active" || vddStatus?.status === "ready"
                              ? "rgba(56,189,248,0.16)"
                              : "rgba(148,163,184,0.16)",
                          color:
                            vddStatus?.status === "active" || vddStatus?.status === "ready"
                              ? "#38bdf8"
                              : "var(--text-sec)",
                        }}
                      >
                        {vddStatus?.status === "active"
                          ? vddStatus.solo_mode_active
                            ? `独占熄屏中 (${vddStatus.backend})`
                            : `运行中 (${vddStatus.backend})`
                          : vddStatus?.status === "ready"
                          ? `就绪 (${vddStatus.backend})`
                          : "未检测到驱动"}
                      </span>
                    </div>
                    <div className="set-sub">
                      {vddStatus?.render_gpu_name
                        ? `零拷贝 VRAM 对齐显卡：${vddStatus.render_gpu_name} · 无显示器自动创建虚拟屏、支持手机点对点高刷与独占熄屏防窥（Ctrl+Alt+P 随时恢复实体屏）`
                        : "支持无头主机自动兜底、手机/平板 1:1 原生分辨率与独占熄屏硬防窥（请先安装 QlinkSuperDisplay / Parsec VDD / MTT VDD 驱动）"}
                    </div>
                  </div>
                </div>
                <div className="set-item-right" style={{ gap: 8 }}>
                  <button
                    className="btn-ghost"
                    style={{ height: 28, padding: "0 10px", fontSize: 12 }}
                    disabled={vddBusy}
                    onClick={() => void refreshVddStatus()}
                  >
                    {vddBusy ? "检测中..." : "刷新状态"}
                  </button>
                  {vddStatus?.solo_mode_active && (
                    <button
                      className="btn-ghost"
                      style={{ height: 28, padding: "0 10px", fontSize: 12, color: "#f87171" }}
                      onClick={async () => {
                        await native.emergencyRestoreVdd();
                        await refreshVddStatus();
                        onToast("已恢复本机实体显示器拓扑");
                      }}
                    >
                      恢复实体屏
                    </button>
                  )}
                  <span className="switch-state">{prefs.autoHeadlessVdd ? "开" : "关"}</span>
                  <button
                    className={`switch ${prefs.autoHeadlessVdd ? "on" : ""}`}
                    onClick={() =>
                      void onUpdatePrefs({ autoHeadlessVdd: !prefs.autoHeadlessVdd }, true)
                    }
                    aria-label="无显示器自动创建虚拟超级屏"
                    title="开启后：无物理显示器或合盖主机自动启用虚拟超级屏"
                  />
                </div>
              </div>
            </div>

            {/* 客户端锁定（带真实 PIN 保护，还原截图 7 底部） */}
            <div className="set-card">
              <div className="set-item">
                <div className="set-item-left">
                  <span className="set-icon">
                    <Lock size={18} />
                  </span>
                  <div className="set-meta">
                    <div className="set-title">客户端锁定</div>
                    <div className="set-sub">防止客户端设置被修改，保障数据与使用安全</div>
                  </div>
                </div>
                <div className="set-item-right">
                  <span className="switch-state">{prefs.clientLockEnabled ? "开" : "关"}</span>
                  <button
                    className={`switch ${prefs.clientLockEnabled ? "on" : ""}`}
                    onClick={() => void handleToggleClientLock()}
                    aria-label="客户端锁定"
                  />
                  <button
                    className="tb-icon-btn"
                    title="配置锁屏密码"
                    onClick={() => setShowLockConfig((v) => !v)}
                  >
                    <ChevronDown
                      size={15}
                      style={{
                        transform: showLockConfig ? "rotate(180deg)" : "none",
                        transition: "transform 0.2s",
                      }}
                    />
                  </button>
                </div>
              </div>

              {showLockConfig && (
                <div className="set-subpanel panel-anim">
                  <div className="set-sub" style={{ marginBottom: 8 }}>
                    {prefs.clientLockPinHash
                      ? "输入当前密码后可修改或关闭客户端锁定（本地采用加盐 SHA-256 哈希存储）。"
                      : "首次启用请设置 4~16 位客户端解锁密码（本地采用加盐 SHA-256 哈希存储）。"}
                  </div>
                  <div className="field-group" style={{ gap: 8 }}>
                    {prefs.clientLockPinHash && (
                      <input
                        className="input"
                        type="password"
                        value={lockCurPin}
                        onChange={(e) => setLockCurPin(e.target.value)}
                        placeholder="当前锁屏密码"
                        maxLength={16}
                      />
                    )}
                    <div className="inline-row">
                      <input
                        className="input"
                        type="password"
                        value={lockNewPin}
                        onChange={(e) => setLockNewPin(e.target.value)}
                        placeholder="新锁屏密码（4~16 位字母/数字）"
                        maxLength={16}
                      />
                      <input
                        className="input"
                        type="password"
                        value={lockConfirmPin}
                        onChange={(e) => setLockConfirmPin(e.target.value)}
                        placeholder="确认新密码"
                        maxLength={16}
                      />
                    </div>
                    <div className="inline-row" style={{ justifyContent: "space-between" }}>
                      <div className="inline-row">
                        <button
                          className="btn btn-primary btn-sm"
                          disabled={lockBusy}
                          onClick={() => void handleSaveClientPin()}
                        >
                          {prefs.clientLockPinHash ? "更新密码并开启" : "保存并开启锁定"}
                        </button>
                        {prefs.clientLockEnabled && (
                          <button className="btn btn-sm" onClick={onLockNow}>
                            <Lock size={12} /> 立即锁定
                          </button>
                        )}
                      </div>
                      {prefs.clientLockEnabled && (
                        <button
                          className="btn btn-danger btn-sm"
                          disabled={lockBusy}
                          onClick={() => void handleDisableClientLock()}
                        >
                          验证密码并关闭
                        </button>
                      )}
                    </div>
                  </div>
                </div>
              )}
            </div>

            {/* 账号与密码管理 */}
            <div className="set-card">
              <div className="set-item">
                <div className="set-item-left">
                  <span className="set-icon">
                    <UserCheck size={18} />
                  </span>
                  <div className="set-meta">
                    <div className="set-title">账号昵称</div>
                    <div className="set-sub">{user.username}</div>
                  </div>
                </div>
                <div className="inline-row" style={{ width: 220 }}>
                  <input
                    className="input"
                    value={displayDraft}
                    onChange={(e) => setDisplayDraft(e.target.value)}
                    maxLength={32}
                  />
                  <button
                    className="btn btn-sm btn-primary"
                    disabled={savingProfile || displayDraft.trim() === user.display_name}
                    onClick={() => void handleSaveProfile()}
                  >
                    保存
                  </button>
                </div>
              </div>

              <div className="set-item">
                <div className="set-item-left">
                  <span className="set-icon">
                    <Mail size={17} />
                  </span>
                  <div className="set-meta">
                    <div className="set-title">绑定邮箱</div>
                    <div className="set-sub">
                      {user.email
                        ? `${user.email}${user.email_verified ? " · 已验证" : ""}`
                        : "未绑定"}
                    </div>
                  </div>
                </div>
                <button
                  className="btn btn-sm"
                  onClick={() => {
                    setBindChannel(bindChannel === "email" ? null : "email");
                    setBindTarget(user.email || "");
                    setBindCode("");
                  }}
                >
                  {user.email_verified ? "更换" : "验证绑定"}
                </button>
              </div>

              {bindChannel && (
                <div className="set-subpanel panel-anim">
                  <div className="inline-row" style={{ marginBottom: 8 }}>
                    <input
                      className="input"
                      value={bindTarget}
                      onChange={(e) => setBindTarget(e.target.value)}
                      placeholder={bindChannel === "sms" ? "输入手机号" : "输入邮箱地址"}
                    />
                    <button
                      className="btn btn-sm"
                      style={{ flexShrink: 0 }}
                      disabled={bindBusy || bindCooldown > 0}
                      onClick={() => void handleSendBindOtp()}
                    >
                      {bindCooldown > 0 ? (
                        <AnimatedCountdownRing seconds={bindCooldown} />
                      ) : (
                        "发送验证码"
                      )}
                    </button>
                  </div>
                  <div className="inline-row">
                    <input
                      className="input mono"
                      value={bindCode}
                      onChange={(e) => setBindCode(e.target.value.replace(/\D/g, "").slice(0, 6))}
                      placeholder="6 位验证码"
                      maxLength={6}
                    />
                    <button
                      className="btn btn-sm btn-primary"
                      style={{ flexShrink: 0 }}
                      disabled={bindBusy || bindCode.length !== 6}
                      onClick={() => void handleVerifyBind()}
                    >
                      <Check size={13} /> 确认
                    </button>
                  </div>
                </div>
              )}

              <div className="set-item">
                <div className="set-item-left">
                  <span className="set-icon">
                    <KeyRound size={17} />
                  </span>
                  <div className="set-meta">
                    <div className="set-title">登录密码</div>
                  </div>
                </div>
                <button className="btn btn-sm" onClick={() => setShowPwForm((v) => !v)}>
                  {showPwForm ? "收起" : "修改密码"}
                </button>
              </div>

              {showPwForm && (
                <div className="set-subpanel panel-anim">
                  <div className="inline-row">
                    <input
                      className="input"
                      type="password"
                      value={curPw}
                      onChange={(e) => setCurPw(e.target.value)}
                      placeholder="当前密码"
                    />
                    <input
                      className="input"
                      type="password"
                      value={newPw}
                      onChange={(e) => setNewPw(e.target.value)}
                      placeholder="新密码（至少 6 位）"
                    />
                    <button
                      className="btn btn-sm btn-primary"
                      style={{ flexShrink: 0 }}
                      disabled={pwBusy}
                      onClick={() => void handleChangePassword()}
                    >
                      确定
                    </button>
                  </div>
                </div>
              )}

              <div className="set-item">
                <div className="set-item-left">
                  <span className="set-icon">
                    <Shield size={17} />
                  </span>
                  <div className="set-meta">
                    <div className="set-title">
                      两步验证 (TOTP)
                      <span className={`pill-status ${user.totp_enabled ? "ok" : ""}`} style={{ marginLeft: 8 }}>
                        {user.totp_enabled ? "已开启" : "未开启"}
                      </span>
                    </div>
                    <div className="set-sub">使用验证器 App 生成 6 位动态口令保护账号登录</div>
                  </div>
                </div>
                {user.totp_enabled ? (
                  <button
                    className="btn btn-sm"
                    onClick={() => {
                      setShowTotpDisable((v) => !v);
                      setTotpCodeDraft("");
                    }}
                  >
                    {showTotpDisable ? "取消" : "关闭 2FA"}
                  </button>
                ) : (
                  <button
                    className="btn btn-sm"
                    disabled={totpBusy}
                    onClick={async () => {
                      if (totpSecret) {
                        setTotpSecret(null);
                        setTotpUri(null);
                        setTotpCodeDraft("");
                        return;
                      }
                      setTotpBusy(true);
                      try {
                        const res = await hubTotpSetup(prefs.hubHttp, token);
                        setTotpSecret(res.secret);
                        setTotpUri(res.otpauth_uri);
                      } catch (e: unknown) {
                        onToast(e instanceof Error ? e.message : "初始化 2FA 失败");
                      } finally {
                        setTotpBusy(false);
                      }
                    }}
                  >
                    {totpSecret ? "收起" : "开启 2FA"}
                  </button>
                )}
              </div>

              {totpSecret && !user.totp_enabled && (
                <div className="set-subpanel panel-anim">
                  <div className="set-sub" style={{ marginBottom: 6 }}>
                    请在验证器中手动添加密钥 <code>{totpSecret}</code>
                    {totpUri ? `（或 URI：${totpUri}）` : ""}
                  </div>
                  <div className="inline-form">
                    <input
                      className="input"
                      maxLength={6}
                      value={totpCodeDraft}
                      onChange={(e) => setTotpCodeDraft(e.target.value.replace(/\D/g, "").slice(0, 6))}
                      placeholder="输入 6 位动态码确认启用"
                    />
                    <button
                      className="btn btn-sm btn-primary"
                      style={{ flexShrink: 0 }}
                      disabled={totpBusy || totpCodeDraft.length !== 6}
                      onClick={async () => {
                        setTotpBusy(true);
                        try {
                          await hubTotpConfirm(prefs.hubHttp, token, totpCodeDraft);
                          setTotpSecret(null);
                          setTotpUri(null);
                          setTotpCodeDraft("");
                          onUserUpdated({ ...user, totp_enabled: true });
                          onToast("已开启两步验证 (TOTP)");
                        } catch (e: unknown) {
                          onToast(e instanceof Error ? e.message : "启用失败");
                        } finally {
                          setTotpBusy(false);
                        }
                      }}
                    >
                      确认开启
                    </button>
                  </div>
                </div>
              )}

              {showTotpDisable && user.totp_enabled && (
                <div className="set-subpanel panel-anim">
                  <div className="inline-form">
                    <input
                      className="input"
                      maxLength={6}
                      value={totpCodeDraft}
                      onChange={(e) => setTotpCodeDraft(e.target.value.replace(/\D/g, "").slice(0, 6))}
                      placeholder="输入当前 6 位动态码以关闭 2FA"
                    />
                    <button
                      className="btn btn-sm btn-danger"
                      style={{ flexShrink: 0 }}
                      disabled={totpBusy || totpCodeDraft.length !== 6}
                      onClick={async () => {
                        setTotpBusy(true);
                        try {
                          await hubTotpDisable(prefs.hubHttp, token, totpCodeDraft);
                          setShowTotpDisable(false);
                          setTotpCodeDraft("");
                          onUserUpdated({ ...user, totp_enabled: false });
                          onToast("已关闭两步验证");
                        } catch (e: unknown) {
                          onToast(e instanceof Error ? e.message : "关闭失败");
                        } finally {
                          setTotpBusy(false);
                        }
                      }}
                    >
                      确认关闭
                    </button>
                  </div>
                </div>
              )}

              <div className="set-item">
                <div className="set-item-left">
                  <span className="set-icon">
                    <KeyRound size={17} />
                  </span>
                  <div className="set-meta">
                    <div className="set-title">活跃登录会话</div>
                    <div className="set-sub">查看并可单独吊销异常设备的登录会话令牌</div>
                  </div>
                </div>
                <button
                  className="btn btn-sm"
                  disabled={sessionsBusy}
                  onClick={async () => {
                    if (showSessions) {
                      setShowSessions(false);
                      return;
                    }
                    setSessionsBusy(true);
                    try {
                      const res = await hubListSessions(prefs.hubHttp, token);
                      setSessionsList(res.sessions);
                      setShowSessions(true);
                    } catch (e: unknown) {
                      onToast(e instanceof Error ? e.message : "获取会话列表失败");
                    } finally {
                      setSessionsBusy(false);
                    }
                  }}
                >
                  {showSessions ? "收起" : "管理会话"}
                </button>
              </div>

              {showSessions && (
                <div className="set-subpanel panel-anim">
                  {sessionsList.length === 0 ? (
                    <div className="set-sub">暂无其他活跃会话记录</div>
                  ) : (
                    <div style={{ display: "flex", flexDirection: "column", gap: 6 }}>
                      {sessionsList.map((s) => (
                        <div
                          key={s.sid}
                          style={{
                            display: "flex",
                            alignItems: "center",
                            justifyContent: "space-between",
                            gap: 8,
                            fontSize: 12,
                          }}
                        >
                          <span>
                            会话 {s.sid.slice(0, 8)} · 登录于{" "}
                            {new Date(s.created_at_ms).toLocaleString()}
                          </span>
                          <button
                            className="btn btn-sm btn-danger"
                            onClick={async () => {
                              try {
                                await hubRevokeSession(prefs.hubHttp, token, s.sid);
                                setSessionsList((prev) => prev.filter((x) => x.sid !== s.sid));
                                onToast(`已吊销会话 ${s.sid.slice(0, 8)}`);
                              } catch (e: unknown) {
                                onToast(e instanceof Error ? e.message : "吊销失败");
                              }
                            }}
                          >
                            下线
                          </button>
                        </div>
                      ))}
                    </div>
                  )}
                </div>
              )}

              <div className="set-item">
                <div className="set-item-left">
                  <span className="set-icon" style={{ color: "var(--red)" }}>
                    <Shield size={17} />
                  </span>
                  <div className="set-meta">
                    <div className="set-title">下线全部设备</div>
                    <div className="set-sub">立即吊销当前账号在所有设备上的登录凭证</div>
                  </div>
                </div>
                <button
                  className="btn btn-sm btn-danger"
                  onClick={async () => {
                    try {
                      await hubLogoutAll(prefs.hubHttp, token);
                      onLoggedOut();
                    } catch (e: unknown) {
                      onToast(e instanceof Error ? e.message : "操作失败");
                    }
                  }}
                >
                  全部退出
                </button>
              </div>
            </div>
          </div>
        )}

        {/* ==================== TAB: 键盘（还原截图 8, 9, 10, 11） ==================== */}
        {tab === "keyboard" && (
          <div className="settings-stack">
            {/* 仅控制端响应的快捷键 */}
            <div className="set-card">
              <div className="set-item">
                <div className="set-item-left">
                  <span className="set-icon">
                    <Keyboard size={18} />
                  </span>
                  <div className="set-meta">
                    <div className="set-title">仅控制端响应的快捷键</div>
                    <div className="set-sub">远控时按下以下快捷键，仅在控制端本地响应，不会发送到被控端。</div>
                  </div>
                </div>
                <button
                  className={`btn btn-sm ${recordingLocalOnly ? "btn-primary" : ""}`}
                  onClick={() => {
                    setRecordingFuncId(null);
                    setRecordingLocalOnly((v) => !v);
                  }}
                >
                  {recordingLocalOnly ? "请按下组合键 (Esc 取消)" : "添加"}
                </button>
              </div>

              {prefs.localOnlyShortcuts.length === 0 ? (
                <div className="set-item set-item-indented">
                  <span className="set-sub">当前暂无配置</span>
                </div>
              ) : (
                prefs.localOnlyShortcuts.map((combo) => {
                  const sig = shortcutSignature(combo);
                  return (
                    <div className="set-item set-item-indented" key={sig}>
                      <div className="keycap-row">
                        {combo.map((k, idx) => (
                          <span className="keycap-pill" key={`${k}-${idx}`}>
                            {k}
                          </span>
                        ))}
                      </div>
                      <button
                        className="tb-icon-btn"
                        title="移除"
                        onClick={() =>
                          void onUpdatePrefs({
                            localOnlyShortcuts: prefs.localOnlyShortcuts.filter(
                              (c) => shortcutSignature(c) !== sig
                            ),
                          })
                        }
                      >
                        <Trash2 size={14} />
                      </button>
                    </div>
                  );
                })
              )}
            </div>

            {/* 功能快捷键 */}
            <div className="set-card">
              <div className="set-item">
                <div className="set-item-left">
                  <span className="set-icon">
                    <Keyboard size={18} />
                  </span>
                  <div className="set-meta">
                    <div className="set-title">功能快捷键</div>
                    <div className="set-sub">按下以下快捷键时，仅在本地触发对应功能，不会发送到被控端。</div>
                  </div>
                </div>
                <button
                  className="btn btn-sm"
                  onClick={() => {
                    setRecordingFuncId(null);
                    void onUpdatePrefs({ functionShortcuts: buildDefaultFunctionShortcuts() });
                    onToast("已还原默认功能快捷键");
                  }}
                >
                  <RotateCcw size={12} /> 还原默认按键
                </button>
              </div>

              {DEFAULT_FUNCTION_SHORTCUT_DEFS.map((def) => {
                const keys = prefs.functionShortcuts[def.id] || [];
                const isRec = recordingFuncId === def.id;
                return (
                  <div className="set-item set-item-indented shortcut-row" key={def.id}>
                    <div className="set-title" style={{ fontWeight: 500 }}>
                      {def.label}
                    </div>
                    <div className="inline-row" style={{ gap: 6 }}>
                      {isRec ? (
                        <>
                          <span className="keycap-recording">请按下组合键... (Esc 取消)</span>
                          {keys.length > 0 && (
                            <button
                              className="tb-icon-btn"
                              title="清除快捷键"
                              onClick={() => {
                                void onUpdatePrefs({
                                  functionShortcuts: {
                                    ...prefs.functionShortcuts,
                                    [def.id]: [],
                                  },
                                });
                                setRecordingFuncId(null);
                                onToast("已清除快捷键");
                              }}
                            >
                              <X size={14} />
                            </button>
                          )}
                        </>
                      ) : (
                        <>
                          {keys.length > 0 && (
                            <div className="keycap-row">
                              {keys.map((k, idx) => (
                                <span className="keycap-pill" key={`${def.id}-${k}-${idx}`}>
                                  {k}
                                </span>
                              ))}
                            </div>
                          )}
                          <button
                            className="tb-icon-btn"
                            title="编辑快捷键"
                            onClick={() => {
                              setRecordingLocalOnly(false);
                              setRecordingFuncId(def.id);
                            }}
                          >
                            <Pencil size={14} />
                          </button>
                        </>
                      )}
                    </div>
                  </div>
                );
              })}
            </div>

            {/* 远控 macOS 按键映射 */}
            <div className="set-card">
              <div className="set-item">
                <div className="set-item-left">
                  <span className="set-icon">
                    <Command size={18} />
                  </span>
                  <div className="set-meta">
                    <div className="set-title">远控 macOS 按键映射</div>
                  </div>
                </div>
                <button
                  className="btn btn-sm"
                  onClick={() => {
                    void onUpdatePrefs({ macKeyMapping: { ...DEFAULT_MAC_KEY_MAPPING } });
                    onToast("已还原 macOS 默认按键映射");
                  }}
                >
                  还原默认按键
                </button>
              </div>

              {(
                [
                  { field: "winKey", label: "Win 键" },
                  { field: "altKey", label: "Alt 键" },
                  { field: "ctrlKey", label: "Ctrl 键" },
                ] as const
              ).map(({ field, label }) => (
                <div className="set-item set-item-indented" key={field}>
                  <div className="set-title" style={{ fontWeight: 500 }}>
                    {label}
                  </div>
                  <select
                    className="uu-select"
                    value={prefs.macKeyMapping[field]}
                    onChange={(e) =>
                      void onUpdatePrefs({
                        macKeyMapping: {
                          ...prefs.macKeyMapping,
                          [field]: e.target.value as MacModifierTarget,
                        },
                      })
                    }
                  >
                    {MAC_KEY_OPTIONS.map((opt) => (
                      <option key={opt.value} value={opt.value}>
                        {opt.label}
                      </option>
                    ))}
                  </select>
                </div>
              ))}
            </div>
          </div>
        )}

        {/* ==================== TAB: 网络（还原截图 12 + Qlink 真实网络能力） ==================== */}
        {tab === "network" && (
          <div className="settings-stack">
            {/* 代理设置 */}
            <div className="set-card">
              <div className="set-item">
                <div className="set-item-left">
                  <span className="set-icon">
                    <Globe size={18} />
                  </span>
                  <div className="set-meta">
                    <div className="set-title">代理设置</div>
                    <div className="set-sub">配置信令与账号请求的代理服务器</div>
                  </div>
                </div>
                <select
                  className="uu-select"
                  value={prefs.proxy.mode}
                  onChange={(e) => {
                    const nextMode = e.target.value as ProxyMode;
                    if (nextMode === "none") {
                      void handleSaveProxy("none");
                    } else {
                      void onUpdatePrefs({ proxy: { ...prefs.proxy, mode: nextMode } });
                    }
                  }}
                >
                  <option value="none">不使用代理</option>
                  <option value="http">HTTP 代理</option>
                  <option value="socks5">SOCKS5 代理</option>
                </select>
              </div>

              {prefs.proxy.mode !== "none" && (
                <div className="set-subpanel panel-anim">
                  <div className="inline-row" style={{ marginBottom: 8 }}>
                    <input
                      className="input mono"
                      value={proxyHostDraft}
                      onChange={(e) => setProxyHostDraft(e.target.value)}
                      placeholder="代理地址（如 127.0.0.1）"
                    />
                    <input
                      className="input mono"
                      style={{ width: 110, flexShrink: 0 }}
                      value={proxyPortDraft}
                      onChange={(e) => setProxyPortDraft(e.target.value.replace(/\D/g, "").slice(0, 5))}
                      placeholder="端口"
                    />
                  </div>
                  <div className="inline-row">
                    <input
                      className="input"
                      value={proxyUserDraft}
                      onChange={(e) => setProxyUserDraft(e.target.value)}
                      placeholder="用户名（可选）"
                    />
                    <input
                      className="input"
                      type="password"
                      value={proxyPassDraft}
                      onChange={(e) => setProxyPassDraft(e.target.value)}
                      placeholder="密码（可选）"
                    />
                    <button
                      className="btn btn-sm"
                      style={{ flexShrink: 0 }}
                      disabled={testingProxy}
                      onClick={() => void handleTestProxy()}
                    >
                      {testingProxy ? "测试中..." : "测试代理"}
                    </button>
                    <button
                      className="btn btn-primary btn-sm"
                      style={{ flexShrink: 0 }}
                      onClick={() => void handleSaveProxy(prefs.proxy.mode)}
                    >
                      保存代理
                    </button>
                  </div>
                </div>
              )}
            </div>

            {/* 服务器状态 & 连接模式 */}
            <div className="set-card">
              <div className="set-item">
                <div className="set-item-left">
                  <span className="set-icon">
                    <Wifi size={18} />
                  </span>
                  <div className="set-meta">
                    <div className="set-title">信令服务器状态</div>
                    <div className="set-sub">
                      {health
                        ? `在线 · ${health.latencyMs} ms · 在线主机 ${health.online_hosts ?? 0} · 短信${health.sms_otp_enabled ? "可用" : "未配置"} · 邮箱${health.email_otp_enabled ? "可用" : "未配置"}`
                        : "点击右侧测速检测连通性"}
                    </div>
                  </div>
                </div>
                <button
                  className="btn btn-sm"
                  disabled={pinging}
                  onClick={() => void runHealthCheck()}
                >
                  {pinging && <ArcSpinnerSvg size={12} />}
                  {pinging ? "测速中" : "测速"}
                </button>
              </div>

              <div className="set-item">
                <div className="set-item-left">
                  <span className="set-icon">
                    <Activity size={18} />
                  </span>
                  <div className="set-meta">
                    <div className="set-title">P2P / NAT 穿透诊断</div>
                    <div className="set-sub">
                      {netDiag
                        ? `${netDiag.nat_type} · ${netDiag.p2p_verdict}`
                        : "检测本机 NAT 类型、UPnP 映射、IPv6 与 STUN 延迟"}
                    </div>
                  </div>
                </div>
                <div style={{ display: "flex", gap: 8 }}>
                  <button
                    className="btn btn-sm"
                    disabled={diagExporting}
                    onClick={() => void handleExportDiag()}
                  >
                    {diagExporting && <ArcSpinnerSvg size={12} />}
                    {diagExporting ? "导出中" : "导出诊断包"}
                  </button>
                  <button
                    className="btn btn-sm"
                    disabled={diagRunning}
                    onClick={() => void handleRunNetDiag()}
                  >
                    {diagRunning && <ArcSpinnerSvg size={12} />}
                    {diagRunning ? "诊断中" : "开始诊断"}
                  </button>
                </div>
              </div>

              {netDiag && (
                <div className="set-subpanel panel-anim">
                  <div className="diag-grid">
                    <div className="diag-cell">
                      <span className="hw-spec-label">NAT 类型</span>
                      <span className="hw-spec-val">{netDiag.nat_type}</span>
                    </div>
                    <div className="diag-cell">
                      <span className="hw-spec-label">UPnP 端口映射</span>
                      <span className="hw-spec-val">{netDiag.upnp_mapped || "未启用/不可用"}</span>
                    </div>
                    <div className="diag-cell">
                      <span className="hw-spec-label">公网 IPv6</span>
                      <span className="hw-spec-val">
                        {netDiag.public_v6.length > 0 ? netDiag.public_v6[0] : "无"}
                      </span>
                    </div>
                  </div>
                  {netDiag.recommendations.length > 0 && (
                    <div className="set-sub" style={{ marginTop: 8 }}>
                      建议：{netDiag.recommendations.join("；")}
                    </div>
                  )}
                </div>
              )}

              {(() => {
                const effectiveAllowRelay = health?.allow_pure_relay ?? allowPureRelay;
                return (
                  <div className="set-item">
                    <div className="set-item-left">
                      <div className="set-meta">
                        <div className="set-title">强制中转连接</div>
                        <div className="set-sub">
                          {effectiveAllowRelay
                            ? "跳过局域网与 P2P 打洞，全程走服务器加密中转"
                            : "中转服务维护中，暂不可用（不影响直连与 P2P 辅助打洞）"}
                        </div>
                      </div>
                    </div>
                    <div className="set-item-right">
                      <span className="switch-state">
                        {!effectiveAllowRelay ? "维护中" : prefs.forceRelay ? "开" : "关"}
                      </span>
                      <button
                        className={`switch ${effectiveAllowRelay && prefs.forceRelay ? "on" : ""}`}
                        onClick={() => {
                          if (!effectiveAllowRelay) {
                            onToast("中转服务维护中，暂不可用");
                            return;
                          }
                          void onUpdatePrefs({ forceRelay: !prefs.forceRelay });
                        }}
                      />
                    </div>
                  </div>
                );
              })()}

              <div className="set-item">
                <div className="set-item-left">
                  <div className="set-meta">
                    <div className="set-title">内置局域网服务（Local Hub）</div>
                    <div className="set-sub">无外网环境下在本机启动私有信令与中继节点</div>
                  </div>
                </div>
                <div className="set-item-right">
                  <span className="switch-state">{localInfo?.local_hub_running ? "开" : "关"}</span>
                  <button
                    className={`switch ${localInfo?.local_hub_running ? "on" : ""}`}
                    onClick={() => void handleToggleLocalHub()}
                  />
                </div>
              </div>

              {isAdminUser(user) ? (
                <>
                  <div className="set-item">
                    <div className="set-item-left">
                      <div className="set-meta">
                        <div className="set-title">全局纯服务器中转（管理员）</div>
                        <div className="set-sub">
                          关闭后全软件停止纯中转与中转回退（客户端显示中转服务维护中），仅保留 P2P 打洞辅助
                        </div>
                      </div>
                    </div>
                    <div className="set-item-right">
                      <span className="switch-state">
                        {(health?.allow_pure_relay ?? allowPureRelay) ? "开启" : "已关闭"}
                      </span>
                      <button
                        disabled={relayPolicyBusy}
                        className={`switch ${(health?.allow_pure_relay ?? allowPureRelay) ? "on" : ""}`}
                        onClick={async () => {
                          if (!token) {
                            onToast("请先登录管理员账号");
                            return;
                          }
                          const cur = health?.allow_pure_relay ?? allowPureRelay;
                          const target = !cur;
                          setRelayPolicyBusy(true);
                          try {
                            const res = await hubSetRelayPolicy(prefs.hubHttp, token, target);
                            const nextAllow = Boolean(res.allow_pure_relay);
                            setHealth((prev) => (prev ? { ...prev, allow_pure_relay: nextAllow } : prev));
                            onAllowPureRelayChanged?.(nextAllow);
                            if (!nextAllow && prefs.forceRelay) {
                              void onUpdatePrefs({ forceRelay: false });
                            }
                            onToast(
                              nextAllow
                                ? "已开启全网纯服务器中转"
                                : "已关闭纯服务器中转（客户端将提示中转服务维护中）"
                            );
                          } catch (e: unknown) {
                            onToast(`切换失败: ${e instanceof Error ? e.message : String(e)}`);
                          } finally {
                            setRelayPolicyBusy(false);
                          }
                        }}
                      />
                    </div>
                  </div>

                  <div className="set-item" style={{ flexDirection: "column", alignItems: "stretch", gap: 8 }}>
                    <div className="set-title">服务器节点（管理员）</div>
                  <div className="inline-row">
                    <input
                      className="input mono"
                      value={serverDraft}
                      onChange={(e) => setServerDraft(e.target.value)}
                    />
                    <button
                      className="btn btn-sm"
                      style={{ flexShrink: 0 }}
                      onClick={() => setServerDraft(DEFAULT_HUB_HTTP)}
                    >
                      默认
                    </button>
                    <button
                      className="btn btn-sm btn-primary"
                      style={{ flexShrink: 0 }}
                      onClick={async () => {
                        const candidate = serverDraft.trim() || DEFAULT_HUB_HTTP;
                        const check = validateHubHttpUrl(candidate);
                        if (!check.ok) {
                          onToast(check.error);
                          return;
                        }
                        await onUpdatePrefs({ hubHttp: check.value }, true);
                        await runHealthCheck(check.value);
                        onToast("服务器地址已保存");
                      }}
                    >
                      保存
                    </button>
                  </div>
                </div>
                </>
              ) : (
                <div className="set-item">
                  <div className="set-item-left">
                    <div className="set-meta">
                      <div className="set-title">服务器节点</div>
                      <div className="set-sub">官方加密加速节点（敏感配置仅管理员可查看与修改）</div>
                    </div>
                  </div>
                  <button
                    className="btn btn-sm"
                    disabled={pinging}
                    onClick={() => void runHealthCheck()}
                  >
                    {pinging && <ArcSpinnerSvg size={12} />}
                    {pinging ? "测速中" : "测速"}
                  </button>
                </div>
              )}
            </div>

            {/* 本机标识与重置 */}
            <div className="set-card">
              <div className="set-item">
                <div className="set-item-left">
                  <div className="set-meta">
                    <div className="set-title">本机永久设备标识</div>
                    <div className="set-sub mono">{localInfo?.device_id || "---"}</div>
                  </div>
                </div>
                <button
                  className="btn btn-sm"
                  onClick={() => {
                    if (!localInfo?.device_id) return;
                    void navigator.clipboard.writeText(localInfo.device_id);
                    setCopiedId(true);
                    setTimeout(() => setCopiedId(false), 1600);
                    onToast("已复制设备标识");
                  }}
                >
                  {copiedId ? <AnimatedCheckSvg size={13} color="#30d158" /> : <Copy size={13} />}
                  {copiedId ? "已复制" : "复制"}
                </button>
              </div>

              <div className="set-item">
                <div className="set-item-left">
                  <div className="set-meta">
                    <div className="set-title">重置所有偏好设置</div>
                    <div className="set-sub">恢复外观、画质、快捷键与网络为出厂默认</div>
                  </div>
                </div>
                <button className="btn btn-sm btn-danger" onClick={onResetDefaults}>
                  恢复默认
                </button>
              </div>
            </div>
          </div>
        )}

        {/* ==================== TAB: 画面与音频（Qlink 核心串流引擎） ==================== */}
        {tab === "media" && (
          <div className="settings-stack">
            <div className="set-card">
              <div className="set-item">
                <div className="set-item-left">
                  <span className="set-icon">
                    <Monitor size={18} />
                  </span>
                  <div className="set-meta">
                    <div className="set-title">画质预设</div>
                    <div className="set-sub">独立控制清晰度与码率，不与帧率上限绑定</div>
                  </div>
                </div>
                <div className="inline-row" style={{ gap: 6 }}>
                  {QUALITY_PRESETS.map((p) => (
                    <button
                      key={p.id}
                      className={`chip-btn quality-chip ${activePreset === p.id ? "active" : ""}`}
                      onClick={() =>
                        void onUpdatePrefs(
                          { autoQuality: p.autoQuality, bitrateKbps: p.bitrateKbps },
                          true
                        )
                      }
                    >
                      <span>{p.label}</span>
                      <span className="chip-sub">{p.sub}</span>
                    </button>
                  ))}
                </div>
              </div>

              <div className="set-item">
                <div className="set-item-left">
                  <div className="set-meta">
                    <div className="set-title">场景意图模式 (v2.0)</div>
                    <div className="set-sub">控制编码器在文字锐度、动态帧率与功耗之间的自适应偏好</div>
                  </div>
                </div>
                <div className="inline-row" style={{ gap: 6 }}>
                  {QUALITY_INTENTS.map((m) => (
                    <button
                      key={m.id}
                      className={`chip-btn quality-chip ${prefs.qualityIntent === m.id ? "active" : ""}`}
                      onClick={() => void onUpdatePrefs({ qualityIntent: m.id }, true)}
                    >
                      <span>{m.label}</span>
                      <span className="chip-sub">{m.sub}</span>
                    </button>
                  ))}
                </div>
              </div>

              <div className="set-item">
                <div className="set-item-left">
                  <div className="set-meta">
                    <div className="set-title">帧率上限</div>
                    <div className="set-sub">与画质档位完全独立；电脑端支持「无限制」释放显示器原生满帧</div>
                  </div>
                </div>
                <div className="inline-row" style={{ gap: 6 }}>
                  {FPS_OPTIONS.map((f) => (
                    <button
                      key={f}
                      className={`chip-btn ${prefs.fps === f ? "active" : ""}`}
                      onClick={() => void onUpdatePrefs({ fps: f }, true)}
                    >
                      {f === 0 ? "无限制" : `${f} FPS`}
                    </button>
                  ))}
                </div>
              </div>

              <div className="set-item">
                <div className="set-item-left">
                  <div className="set-meta">
                    <div className="set-title">码率上限</div>
                    <div className="set-sub">
                      {prefs.autoQuality
                        ? "当前为自动画质（按网络实时动态调节）"
                        : `自定义固定上限 ${(prefs.bitrateKbps / 1000).toFixed(0)} Mbps`}
                    </div>
                  </div>
                </div>
                <select
                  className="uu-select"
                  value={prefs.bitrateKbps}
                  onChange={(e) =>
                    void onUpdatePrefs(
                      { autoQuality: false, bitrateKbps: Number(e.target.value) },
                      true
                    )
                  }
                >
                  <option value={5000}>5 Mbps (流畅)</option>
                  <option value={12000}>12 Mbps (高清)</option>
                  <option value={22000}>22 Mbps (超清)</option>
                  <option value={35000}>35 Mbps (原画)</option>
                  <option value={55000}>55 Mbps (4K 超原画)</option>
                  <option value={80000}>80 Mbps (极客无损)</option>
                  <option value={100000}>100 Mbps (局域网满血)</option>
                </select>
              </div>

              <div className="set-item">
                <div className="set-item-left">
                  <div className="set-meta">
                    <div className="set-title">软件兼容编码</div>
                    <div className="set-sub">仅当显卡硬件编码异常或花屏时开启</div>
                  </div>
                </div>
                <div className="set-item-right">
                  <span className="switch-state">{prefs.softwareEncoder ? "开" : "关"}</span>
                  <button
                    className={`switch ${prefs.softwareEncoder ? "on" : ""}`}
                    onClick={() =>
                      void onUpdatePrefs({ softwareEncoder: !prefs.softwareEncoder }, true)
                    }
                  />
                </div>
              </div>
            </div>

            <div className="set-card">
              <div className="set-item">
                <div className="set-item-left">
                  <span className="set-icon">
                    <ClipboardCheck size={18} />
                  </span>
                  <div className="set-meta">
                    <div className="set-title">双向剪贴板同步</div>
                    <div className="set-sub">在主控与被控设备间实时同步文本剪贴板</div>
                  </div>
                </div>
                <div className="set-item-right">
                  <span className="switch-state">{prefs.clipboard ? "开" : "关"}</span>
                  <button
                    className={`switch ${prefs.clipboard ? "on" : ""}`}
                    onClick={() => void onUpdatePrefs({ clipboard: !prefs.clipboard }, true)}
                  />
                </div>
              </div>

              {prefs.clipboard && (
                <>
                  <div className="set-item">
                    <div className="set-item-left">
                      <span className="set-icon">
                        <ClipboardCheck size={18} />
                      </span>
                      <div className="set-meta">
                        <div className="set-title">剪贴板同步方向</div>
                        <div className="set-sub">按需隔离双向、仅发送或仅接收文本同步</div>
                      </div>
                    </div>
                    <div className="set-item-right">
                      <div className="chip-group">
                        {(
                          [
                            { id: "bidirectional", label: "双向" },
                            { id: "send_only", label: "仅发送" },
                            { id: "receive_only", label: "仅接收" },
                          ] as const
                        ).map((opt) => (
                          <button
                            key={opt.id}
                            className={`chip-btn ${prefs.clipboardDirection === opt.id ? "active" : ""}`}
                            onClick={() => void onUpdatePrefs({ clipboardDirection: opt.id }, true)}
                          >
                            {opt.label}
                          </button>
                        ))}
                      </div>
                    </div>
                  </div>

                  <div className="set-item">
                    <div className="set-item-left">
                      <span className="set-icon">
                        <ShieldCheck size={18} />
                      </span>
                      <div className="set-meta">
                        <div className="set-title">拦截敏感凭据剪贴板</div>
                        <div className="set-sub">自动拦截私钥、JWT、API Key 等高风险文本跨设备同步</div>
                      </div>
                    </div>
                    <div className="set-item-right">
                      <span className="switch-state">{prefs.clipboardBlockSensitive ? "开" : "关"}</span>
                      <button
                        className={`switch ${prefs.clipboardBlockSensitive ? "on" : ""}`}
                        onClick={() =>
                          void onUpdatePrefs(
                            { clipboardBlockSensitive: !prefs.clipboardBlockSensitive },
                            true
                          )
                        }
                      />
                    </div>
                  </div>
                </>
              )}

              <div className="set-item">
                <div className="set-item-left">
                  <span className="set-icon">
                    <VolumeX size={18} />
                  </span>
                  <div className="set-meta">
                    <div className="set-title">被控时静音本机</div>
                    <div className="set-sub">远控接入后自动静音被控端物理扬声器，断开自动恢复</div>
                  </div>
                </div>
                <div className="set-item-right">
                  <span className="switch-state">{prefs.muteHost ? "开" : "关"}</span>
                  <button
                    className={`switch ${prefs.muteHost ? "on" : ""}`}
                    onClick={() => void onUpdatePrefs({ muteHost: !prefs.muteHost }, true)}
                  />
                </div>
              </div>

              <div className="set-item">
                <div className="set-item-left">
                  <span className="set-icon">
                    <Gamepad2 size={18} />
                  </span>
                  <div className="set-meta">
                    <div className="set-title">游戏手柄映射</div>
                    <div className="set-sub">125Hz XInput 手柄映射与力反馈震动透传</div>
                  </div>
                </div>
                <div className="set-item-right">
                  <span className="switch-state">{prefs.gamepad ? "开" : "关"}</span>
                  <button
                    className={`switch ${prefs.gamepad ? "on" : ""}`}
                    onClick={() => void onUpdatePrefs({ gamepad: !prefs.gamepad }, true)}
                  />
                </div>
              </div>

              <div className="set-item">
                <div className="set-item-left">
                  <div className="set-meta">
                    <div className="set-title">远程麦克风</div>
                    <div className="set-sub">将控制端本地麦克风语音低延迟传输至被控端</div>
                  </div>
                </div>
                <div className="set-item-right">
                  <span className="switch-state">{prefs.mic ? "开" : "关"}</span>
                  <button
                    className={`switch ${prefs.mic ? "on" : ""}`}
                    onClick={() => void onUpdatePrefs({ mic: !prefs.mic })}
                  />
                </div>
              </div>
            </div>
          </div>
        )}
      </div>
    </div>
  );
};
