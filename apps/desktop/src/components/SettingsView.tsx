import React, { useEffect, useState } from "react";
import { getVersion } from "@tauri-apps/api/app";
import {
  Activity,
  AnimatedCheckSvg,
  ArcSpinnerSvg,
  ArrowLeftRight,
  ClipboardCheck,
  Command,
  Copy,
  FolderOpen,
  Gamepad2,
  Globe,
  HardDriveDownload,
  KeyRound,
  Keyboard,
  Mic,
  Monitor,
  MonitorCog,
  Moon,
  Pencil,
  Power,
  RefreshCw,
  RotateCcw,
  Server,
  Shield,
  ShieldCheck,
  Sun,
  Trash2,
  VolumeX,
  Wifi,
  X,
} from "./AnimatedIcons";
import {
  AccountUser,
  DEFAULT_HUB_HTTP,
  hubHealth,
  HubHealth,
  hubLatestUpdate,
  hubSetRelayPolicy,
  hubUpdateDevice,
  isAdminUser,
  LocalDeviceInfo,
  native,
  NetworkDiagReport,
  UpdateManifest,
  VddStatusSnapshot,
  WindowsSystemReadiness,
} from "../api/hub";
import {
  QLINK_LEGAL_META,
  QLINK_PRIVACY_POLICY,
  QLINK_USER_AGREEMENT,
} from "../data/legalDocs";
import {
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
  normalizeKeyboardEventToShortcut,
  shortcutSignature,
  validateHubHttpUrl,
  validateLocalDirPath,
  validateMacAddress,
  validateProxyConfig,
} from "../utils/security";

export { DEFAULT_PREFS };
export type { Prefs, ThemeMode, CloseAction };
export { AccountSecurityView } from "./AccountSecurityView";

export type SettingsTab = "general" | "control" | "network";

interface SettingsViewProps {
  prefs: Prefs;
  user: AccountUser;
  token: string;
  localInfo: LocalDeviceInfo | null;
  allowPureRelay?: boolean;
  allowCfRelay?: boolean;
  onAllowPureRelayChanged?: (allow: boolean) => void;
  onAllowCfRelayChanged?: (allow: boolean) => void;
  initialTab?: SettingsTab;
  onUpdatePrefs: (patch: Partial<Prefs>, applyHost?: boolean) => Promise<void> | void;
  onResetDefaults: () => void;
  onRefreshLocal: () => Promise<LocalDeviceInfo | null>;
  onOpenUpdater?: (manifest: UpdateManifest, currentVer: string, autoStart?: boolean) => void;
  onToast: (msg: string) => void;
}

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
  allowPureRelay = false,
  allowCfRelay = false,
  onAllowPureRelayChanged,
  onAllowCfRelayChanged,
  initialTab = "general",
  onUpdatePrefs,
  onResetDefaults,
  onRefreshLocal,
  onOpenUpdater,
  onToast,
}) => {
  const [tab, setTab] = useState<SettingsTab>(initialTab);
  const [autostart, setAutostart] = useState(false);
  const [appVersion, setAppVersion] = useState("");

  // General helpers
  const [editingDownloadDir, setEditingDownloadDir] = useState(false);
  const [downloadDirDraft, setDownloadDirDraft] = useState(prefs.downloadDir);
  const [showWolAssist, setShowWolAssist] = useState(false);
  const [localMacs, setLocalMacs] = useState<string[]>([]);
  const [loadingMacs, setLoadingMacs] = useState(false);
  const [checkingUpdate, setCheckingUpdate] = useState(false);
  const [updateStatus, setUpdateStatus] = useState("");
  const [availableUpdate, setAvailableUpdate] = useState<{
    manifest: UpdateManifest;
    currentVer: string;
  } | null>(null);
  const [legalModal, setLegalModal] = useState<"terms" | "privacy" | null>(null);
  const [copiedId, setCopiedId] = useState(false);

  // Control & Transport states
  const [recordingLocalOnly, setRecordingLocalOnly] = useState(false);
  const [recordingFuncId, setRecordingFuncId] = useState<string | null>(null);
  const [vddStatus, setVddStatus] = useState<VddStatusSnapshot | null>(null);
  const [vddBusy, setVddBusy] = useState(false);
  const [sysReadiness, setSysReadiness] = useState<WindowsSystemReadiness | null>(null);
  const [sysBusy, setSysBusy] = useState(false);
  const [rollbackBusy, setRollbackBusy] = useState(false);

  // Network states
  const [testingProxy, setTestingProxy] = useState(false);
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
  const [pureRelayBusy, setPureRelayBusy] = useState(false);
  const [cfRelayBusy, setCfRelayBusy] = useState(false);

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

  const refreshSystemReadiness = async () => {
    setSysBusy(true);
    try {
      const snap = await native.getWindowsSystemReadiness();
      setSysReadiness(snap);
    } catch {
      setSysReadiness(null);
    } finally {
      setSysBusy(false);
    }
  };

  const errText = (e: unknown, fb: string) =>
    typeof e === "string" && e.trim()
      ? e
      : e instanceof Error && e.message
        ? e.message
        : fb;

  const handleInstallOrRepairService = async () => {
    if (sysBusy) return;
    setSysBusy(true);
    try {
      const st = await native.installHostService(null);
      await refreshSystemReadiness();
      onToast(st.running ? "系统服务已修复" : `系统服务状态：${st.state}`);
    } catch (e: unknown) {
      onToast(errText(e, "修复系统服务失败"));
    } finally {
      setSysBusy(false);
    }
  };

  const handleRollbackVersion = async () => {
    if (rollbackBusy) return;
    setRollbackBusy(true);
    try {
      const target = await native.rollbackToPreviousVersion();
      onToast(`正在回滚至 v${target} 并重启...`);
    } catch (e: unknown) {
      onToast(errText(e, "版本回滚失败"));
      setRollbackBusy(false);
    }
  };

  useEffect(() => {
    if (tab === "control" || tab === "general") {
      void refreshSystemReadiness();
    }
    if (tab === "control") {
      void refreshVddStatus();
    }
  }, [tab]);

  useEffect(() => {
    void getVersion().then(setAppVersion).catch(() => {});
  }, []);

  useEffect(() => {
    setTab(initialTab);
  }, [initialTab]);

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

  const runHealthCheck = async (targetUrl?: string) => {
    setPinging(true);
    try {
      const h = await hubHealth(targetUrl || prefs.hubHttp);
      setHealth(h);
      if (typeof h.allow_pure_relay === "boolean") {
        onAllowPureRelayChanged?.(h.allow_pure_relay);
      }
      if (typeof h.allow_cf_relay === "boolean") {
        onAllowCfRelayChanged?.(h.allow_cf_relay);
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
  }, [
    recordingLocalOnly,
    recordingFuncId,
    prefs.localOnlyShortcuts,
    prefs.functionShortcuts,
    onUpdatePrefs,
    onToast,
  ]);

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
      onToast("已标记支持远程开机，可点击「配置网卡」选择物理网卡绑定");
    } else {
      if (token && localInfo?.device_id) {
        await hubUpdateDevice(prefs.hubHttp, token, localInfo.device_id, {
          mac_address: "",
        }).catch(() => {});
      }
      onToast("已关闭远程开机");
    }
  };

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
        setUpdateStatus(`发现新版本 v${latest}（当前 v${clientVer}），点击右侧「更新 v${latest}」立即升级`);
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
    { id: "control", label: "操控与传输" },
    { id: "network", label: "网络与节点" },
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
        {/* ==================== TAB 1: 常规 ==================== */}
        {tab === "general" && (
          <div className="settings-stack">
            {/* 启动与电源 */}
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
                    <div className="set-title">远程唤醒 (WoL)</div>
                    <div className="set-sub">
                      支持远程开机
                      <button
                        type="button"
                        className="inline-link-btn"
                        onClick={() => void handleOpenWolAssist()}
                      >
                        {showWolAssist ? "收起网卡" : "配置网卡"}
                      </button>
                    </div>
                  </div>
                </div>
                <div className="set-item-right">
                  <button
                    className={`switch ${prefs.wolEnabled ? "on" : ""}`}
                    onClick={() => void handleToggleWolEnabled()}
                    aria-label="远程唤醒 (WoL)"
                  />
                </div>
              </div>

              {showWolAssist && (
                <div className="set-subpanel panel-anim">
                  <div className="set-subpanel-title">
                    <Power size={14} /> 本机物理网卡 MAC
                  </div>
                  {loadingMacs ? (
                    <div className="set-sub">正在检测物理网卡...</div>
                  ) : localMacs.length === 0 ? (
                    <div className="set-sub">
                      未检测到物理网卡，请在 BIOS 与网卡属性中启用 Wake on LAN。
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
                                绑定
                              </button>
                            </div>
                          </div>
                        );
                      })}
                    </div>
                  )}
                </div>
              )}

              <div className="set-item">
                <div className="set-item-left">
                  <span className="set-icon">
                    <Sun size={18} />
                  </span>
                  <div className="set-meta">
                    <div className="set-title">防止系统休眠</div>
                  </div>
                </div>
                <div className="set-item-right">
                  <button
                    className={`switch ${prefs.preventSleep ? "on" : ""}`}
                    onClick={() => void handleTogglePreventSleep()}
                    aria-label="防止系统休眠"
                  />
                </div>
              </div>
            </div>

            {/* 界面与窗口 */}
            <div className="set-card">
              <div className="set-item">
                <div className="set-item-left">
                  <span className="set-icon">
                    <Moon size={17} />
                  </span>
                  <div className="set-meta">
                    <div className="set-title">外观主题</div>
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
                    <div className="set-title">关闭按钮行为</div>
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
                        ? "关闭窗口时最小化至系统托盘"
                        : "关闭窗口时直接退出程序"
                    );
                  }}
                >
                  <option value="minimize">最小化至系统托盘</option>
                  <option value="quit">退出程序</option>
                </select>
              </div>
            </div>

            {/* 更新与传输 */}
            <div className="set-card">
              <div className="set-item">
                <div className="set-item-left">
                  <span className="set-icon">
                    <RefreshCw size={17} />
                  </span>
                  <div className="set-meta">
                    <div className="set-title">
                      自动检查更新
                      {appVersion && (
                        <span className="pill-status" style={{ marginLeft: 8 }}>
                          v{appVersion}
                        </span>
                      )}
                    </div>
                    {updateStatus && <div className="set-sub">{updateStatus}</div>}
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
                      更新 v{availableUpdate.manifest.version}
                    </button>
                  )}
                  {sysReadiness?.rollback_available && (
                    <button
                      className="btn-ghost btn-sm"
                      disabled={rollbackBusy}
                      onClick={() => void handleRollbackVersion()}
                    >
                      {rollbackBusy
                        ? "回滚中..."
                        : `回滚 v${sysReadiness.rollback_version || "旧版"}`}
                    </button>
                  )}
                  <button
                    className="btn btn-sm"
                    disabled={checkingUpdate}
                    onClick={() => void handleCheckUpdate()}
                  >
                    {checkingUpdate ? "检查中..." : "检查更新"}
                  </button>
                  <button
                    className={`switch ${prefs.autoUpdate ? "on" : ""}`}
                    onClick={() => {
                      const next = !prefs.autoUpdate;
                      void onUpdatePrefs({ autoUpdate: next });
                      if (next) void handleCheckUpdate();
                      else onToast("已关闭自动更新");
                    }}
                    aria-label="自动检查更新"
                  />
                </div>
              </div>

              <div className="set-item">
                <div className="set-item-left" style={{ minWidth: 0, flex: 1 }}>
                  <span className="set-icon">
                    <HardDriveDownload size={18} />
                  </span>
                  <div className="set-meta" style={{ minWidth: 0, flex: 1 }}>
                    <div className="set-title">下载目录</div>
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
                      <div
                        className="set-sub mono"
                        style={{ overflow: "hidden", textOverflow: "ellipsis" }}
                      >
                        {prefs.downloadDir || "默认下载目录"}
                      </div>
                    )}
                  </div>
                </div>
                {!editingDownloadDir && (
                  <div className="set-item-right" style={{ gap: 4 }}>
                    <button
                      className="tb-icon-btn"
                      title="修改目录"
                      onClick={() => setEditingDownloadDir(true)}
                    >
                      <Pencil size={15} />
                    </button>
                    <button
                      className="tb-icon-btn"
                      title="打开目录"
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

              <div className="set-item">
                <div className="set-item-left">
                  <span className="set-icon">
                    <ClipboardCheck size={18} />
                  </span>
                  <div className="set-meta">
                    <div className="set-title">剪贴板自动识别</div>
                    <div className="set-sub">自动识别协助邀请码</div>
                  </div>
                </div>
                <div className="set-item-right">
                  <button
                    className={`switch ${prefs.clipboardAssistDetect ? "on" : ""}`}
                    onClick={() =>
                      void onUpdatePrefs({ clipboardAssistDetect: !prefs.clipboardAssistDetect })
                    }
                    aria-label="剪贴板自动识别"
                  />
                </div>
              </div>
            </div>

            {/* 本机信息 */}
            <div className="set-card">
              <div className="set-item">
                <div className="set-item-left">
                  <span className="set-icon">
                    <KeyRound size={17} />
                  </span>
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
                  <span className="set-icon">
                    <RotateCcw size={17} />
                  </span>
                  <div className="set-meta">
                    <div className="set-title">重置所有偏好设置</div>
                    <div className="set-sub">恢复默认配置</div>
                  </div>
                </div>
                <button className="btn btn-sm btn-danger" onClick={onResetDefaults}>
                  恢复默认
                </button>
              </div>

              <div className="set-item">
                <div className="set-item-left">
                  <span className="set-icon">
                    <ShieldCheck size={18} />
                  </span>
                  <div className="set-meta">
                    <div className="set-title">用户协议与隐私政策</div>
                    <div className="set-sub">{QLINK_LEGAL_META.domain}</div>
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
            </div>

            {legalModal &&
              (() => {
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
                          <div style={{ fontSize: 11, color: "var(--text-tertiary)", marginTop: 2 }}>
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
                          查看{legalModal === "terms" ? "《隐私保护指引》" : "《软件许可及服务协议》"}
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

        {/* ==================== TAB 2: 操控与传输 ==================== */}
        {tab === "control" && (
          <div className="settings-stack">
            {/* 编码、显示与音频（清晰度与帧率在远控顶部工具栏实时调节） */}
            <div className="set-card">
              <div className="set-item">
                <div className="set-item-left">
                  <span className="set-icon">
                    <MonitorCog size={18} />
                  </span>
                  <div className="set-meta">
                    <div className="set-title">软件兼容编码</div>
                    <div className="set-sub">硬编异常时开启（清晰度与帧率可在远控窗口内实时调节）</div>
                  </div>
                </div>
                <div className="set-item-right">
                  <button
                    className={`switch ${prefs.softwareEncoder ? "on" : ""}`}
                    onClick={() =>
                      void onUpdatePrefs({ softwareEncoder: !prefs.softwareEncoder }, true)
                    }
                    aria-label="软件兼容编码"
                  />
                </div>
              </div>

              {sysReadiness?.is_windows &&
                !(
                  sysReadiness.host_service.running &&
                  sysReadiness.host_running_as_system &&
                  sysReadiness.sas_policy_enabled &&
                  sysReadiness.firewall_rule_present
                ) && (
                <div className="set-item">
                  <div className="set-item-left">
                    <span className="set-icon">
                      <ShieldCheck size={18} />
                    </span>
                    <div className="set-meta">
                      <div className="set-title">
                        系统服务
                        <span className="pill-status" style={{ marginLeft: 8 }}>
                          待修复
                        </span>
                      </div>
                      <div className="set-sub">锁屏与 UAC 操控默认服务</div>
                    </div>
                  </div>
                  <div className="set-item-right">
                    <button
                      className="btn btn-primary btn-sm"
                      disabled={sysBusy}
                      onClick={() => void handleInstallOrRepairService()}
                    >
                      {sysBusy ? "修复中..." : "修复"}
                    </button>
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
                      虚拟显示器
                      <span
                        className={`pill-status ${vddStatus?.status === "active" || vddStatus?.status === "ready" ? "ok" : ""}`}
                        style={{ marginLeft: 8 }}
                      >
                        {vddStatus?.status === "active"
                          ? vddStatus.solo_mode_active
                            ? "独占熄屏"
                            : "运行中"
                          : vddStatus?.status === "ready"
                            ? "就绪"
                            : "未安装驱动"}
                      </span>
                    </div>
                    <div className="set-sub">
                      {vddStatus?.render_gpu_name
                        ? `无屏自动建屏 · ${vddStatus.render_gpu_name}`
                        : "无屏或合盖自动建屏"}
                    </div>
                  </div>
                </div>
                <div className="set-item-right" style={{ gap: 8 }}>
                  <button
                    className="btn-ghost"
                    disabled={vddBusy}
                    onClick={() => void refreshVddStatus()}
                  >
                    {vddBusy ? "检测中..." : "刷新"}
                  </button>
                  {vddStatus?.solo_mode_active && (
                    <button
                      className="btn-ghost"
                      style={{ color: "var(--red)" }}
                      onClick={async () => {
                        try {
                          await native.emergencyRestoreVdd();
                          await refreshVddStatus();
                          onToast("已恢复实体显示器");
                        } catch (e: unknown) {
                          onToast(errText(e, "恢复实体显示器失败"));
                        }
                      }}
                    >
                      恢复实体屏
                    </button>
                  )}
                  <button
                    className={`switch ${prefs.autoHeadlessVdd ? "on" : ""}`}
                    onClick={() =>
                      void onUpdatePrefs({ autoHeadlessVdd: !prefs.autoHeadlessVdd }, true)
                    }
                    aria-label="无显示器自动创建虚拟显示器"
                  />
                </div>
              </div>

              <div className="set-item">
                <div className="set-item-left">
                  <span className="set-icon">
                    <VolumeX size={18} />
                  </span>
                  <div className="set-meta">
                    <div className="set-title">被控端静音</div>
                  </div>
                </div>
                <div className="set-item-right">
                  <button
                    className={`switch ${prefs.muteHost ? "on" : ""}`}
                    onClick={() => void onUpdatePrefs({ muteHost: !prefs.muteHost }, true)}
                    aria-label="被控端静音"
                  />
                </div>
              </div>

              <div className="set-item">
                <div className="set-item-left">
                  <span className="set-icon">
                    <Mic size={17} />
                  </span>
                  <div className="set-meta">
                    <div className="set-title">远程麦克风</div>
                  </div>
                </div>
                <div className="set-item-right">
                  <button
                    className={`switch ${prefs.mic ? "on" : ""}`}
                    onClick={() => void onUpdatePrefs({ mic: !prefs.mic })}
                    aria-label="远程麦克风"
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
                    <div className="set-sub">支持手柄与震动透传</div>
                  </div>
                </div>
                <div className="set-item-right">
                  <button
                    className={`switch ${prefs.gamepad ? "on" : ""}`}
                    onClick={() => void onUpdatePrefs({ gamepad: !prefs.gamepad }, true)}
                    aria-label="游戏手柄映射"
                  />
                </div>
              </div>
            </div>

            {/* 剪贴板同步 */}
            <div className="set-card">
              <div className="set-item">
                <div className="set-item-left">
                  <span className="set-icon">
                    <ClipboardCheck size={18} />
                  </span>
                  <div className="set-meta">
                    <div className="set-title">双向剪贴板同步</div>
                  </div>
                </div>
                <div className="set-item-right">
                  <button
                    className={`switch ${prefs.clipboard ? "on" : ""}`}
                    onClick={() => void onUpdatePrefs({ clipboard: !prefs.clipboard }, true)}
                    aria-label="双向剪贴板同步"
                  />
                </div>
              </div>

              {prefs.clipboard && (
                <>
                  <div className="set-item">
                    <div className="set-item-left">
                      <span className="set-icon">
                        <ArrowLeftRight size={17} />
                      </span>
                      <div className="set-meta">
                        <div className="set-title">同步方向</div>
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
                        <div className="set-title">敏感内容拦截</div>
                        <div className="set-sub">阻止密钥跨设备同步</div>
                      </div>
                    </div>
                    <div className="set-item-right">
                      <button
                        className={`switch ${prefs.clipboardBlockSensitive ? "on" : ""}`}
                        onClick={() =>
                          void onUpdatePrefs(
                            { clipboardBlockSensitive: !prefs.clipboardBlockSensitive },
                            true
                          )
                        }
                        aria-label="敏感内容拦截"
                      />
                    </div>
                  </div>
                </>
              )}
            </div>

            {/* 本地快捷键 */}
            <div className="set-card">
              <div className="set-item">
                <div className="set-item-left">
                  <span className="set-icon">
                    <Keyboard size={18} />
                  </span>
                  <div className="set-meta">
                    <div className="set-title">本地快捷键</div>
                    <div className="set-sub">仅在本机生效</div>
                  </div>
                </div>
                <button
                  className={`btn btn-sm ${recordingLocalOnly ? "btn-primary" : ""}`}
                  onClick={() => {
                    setRecordingFuncId(null);
                    setRecordingLocalOnly((v) => !v);
                  }}
                >
                  {recordingLocalOnly ? "按下组合键 (Esc 取消)" : "添加"}
                </button>
              </div>

              {prefs.localOnlyShortcuts.length === 0 ? (
                <div className="set-item set-item-indented">
                  <span className="set-sub">暂无配置</span>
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
                    <div className="set-sub">仅触发本机功能</div>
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
                  <RotateCcw size={12} /> 还原默认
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
                          <span className="keycap-recording">按下组合键 (Esc 取消)</span>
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

            {/* macOS 按键映射 */}
            <div className="set-card">
              <div className="set-item">
                <div className="set-item-left">
                  <span className="set-icon">
                    <Command size={18} />
                  </span>
                  <div className="set-meta">
                    <div className="set-title">macOS 按键映射</div>
                  </div>
                </div>
                <button
                  className="btn btn-sm"
                  onClick={() => {
                    void onUpdatePrefs({ macKeyMapping: { ...DEFAULT_MAC_KEY_MAPPING } });
                    onToast("已还原 macOS 默认按键映射");
                  }}
                >
                  <RotateCcw size={12} /> 还原默认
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

        {/* ==================== TAB 3: 网络与节点 ==================== */}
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
                      onChange={(e) =>
                        setProxyPortDraft(e.target.value.replace(/\D/g, "").slice(0, 5))
                      }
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
                        ? `在线 · ${health.latencyMs} ms · 在线主机 ${health.online_hosts ?? 0}`
                        : "点击测速检测连通性"}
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
                        : "检测 NAT 与直连状态"}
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
                      <span className="set-icon">
                        <Globe size={18} />
                      </span>
                      <div className="set-meta">
                        <div className="set-title">强制纯中转模式</div>
                        <div className="set-sub">
                          {effectiveAllowRelay
                            ? "默认关闭：连接时自动打洞，仅辅助提速并及时释放"
                            : "中转服务维护中"}
                        </div>
                      </div>
                    </div>
                    <div className="set-item-right">
                      {!effectiveAllowRelay && <span className="switch-state">维护中</span>}
                      <button
                        className={`switch ${effectiveAllowRelay && prefs.forceRelay ? "on" : ""}`}
                        onClick={() => {
                          if (!effectiveAllowRelay) {
                            onToast("中转服务维护中，暂不可用");
                            return;
                          }
                          void onUpdatePrefs({ forceRelay: !prefs.forceRelay });
                        }}
                        aria-label="强制纯中转模式"
                      />
                    </div>
                  </div>
                );
              })()}

              <div className="set-item">
                <div className="set-item-left">
                  <span className="set-icon">
                    <Server size={17} />
                  </span>
                  <div className="set-meta">
                    <div className="set-title">内置局域网服务</div>
                    <div className="set-sub">无外网时局域网直连</div>
                  </div>
                </div>
                <div className="set-item-right">
                  <button
                    className={`switch ${localInfo?.local_hub_running ? "on" : ""}`}
                    onClick={() => void handleToggleLocalHub()}
                    aria-label="内置局域网服务"
                  />
                </div>
              </div>

              {!isAdminUser(user) && (
                <div className="set-item">
                  <div className="set-item-left">
                    <span className="set-icon">
                      <Server size={17} />
                    </span>
                    <div className="set-meta">
                      <div className="set-title">节点配置</div>
                      <div className="set-sub">官方加密加速节点</div>
                    </div>
                  </div>
                  <span className="pill-status ok">官方节点</span>
                </div>
              )}
            </div>

            {isAdminUser(user) && (
              <>
                <div
                  style={{
                    fontSize: 12,
                    fontWeight: 600,
                    color: "var(--text-3)",
                    padding: "4px 6px 0",
                    letterSpacing: "0.02em",
                  }}
                >
                  管理员
                </div>
                <div className="set-card">
                  <div className="set-item">
                    <div className="set-item-left">
                      <span className="set-icon">
                        <Shield size={17} />
                      </span>
                      <div className="set-meta">
                        <div className="set-title">阿里中转</div>
                        <div className="set-sub">关闭后仅保留打洞</div>
                      </div>
                    </div>
                    <div className="set-item-right">
                      <button
                        disabled={pureRelayBusy}
                        className={`switch ${(health?.allow_pure_relay ?? allowPureRelay) ? "on" : ""}`}
                        aria-label="阿里中转"
                        onClick={async () => {
                          if (!token) {
                            onToast("请先登录管理员账号");
                            return;
                          }
                          const cur = health?.allow_pure_relay ?? allowPureRelay;
                          const target = !cur;
                          setPureRelayBusy(true);
                          try {
                            const res = await hubSetRelayPolicy(prefs.hubHttp, token, {
                              allow_pure_relay: target,
                            });
                            const nextAllow = Boolean(res.allow_pure_relay);
                            setHealth((prev) =>
                              prev ? { ...prev, allow_pure_relay: nextAllow } : prev
                            );
                            onAllowPureRelayChanged?.(nextAllow);
                            if (!nextAllow && prefs.forceRelay) {
                              void onUpdatePrefs({ forceRelay: false });
                            }
                            onToast(nextAllow ? "已开启阿里中转" : "已关闭阿里中转");
                          } catch (e: unknown) {
                            onToast(`切换失败: ${e instanceof Error ? e.message : String(e)}`);
                          } finally {
                            setPureRelayBusy(false);
                          }
                        }}
                      />
                    </div>
                  </div>

                  <div className="set-item">
                    <div className="set-item-left">
                      <span className="set-icon">
                        <Globe size={17} />
                      </span>
                      <div className="set-meta">
                        <div className="set-title">边缘中转</div>
                        <div className="set-sub">直连失败自动协助</div>
                      </div>
                    </div>
                    <div className="set-item-right">
                      <button
                        disabled={cfRelayBusy}
                        className={`switch ${(health?.allow_cf_relay ?? allowCfRelay) ? "on" : ""}`}
                        aria-label="边缘中转"
                        onClick={async () => {
                          if (!token) {
                            onToast("请先登录管理员账号");
                            return;
                          }
                          const cur = health?.allow_cf_relay ?? allowCfRelay;
                          const target = !cur;
                          setCfRelayBusy(true);
                          try {
                            const res = await hubSetRelayPolicy(prefs.hubHttp, token, {
                              allow_cf_relay: target,
                            });
                            const nextAllow = Boolean(res.allow_cf_relay);
                            setHealth((prev) =>
                              prev ? { ...prev, allow_cf_relay: nextAllow } : prev
                            );
                            onAllowCfRelayChanged?.(nextAllow);
                            onToast(nextAllow ? "已开启边缘中转" : "已关闭边缘中转");
                          } catch (e: unknown) {
                            onToast(`切换失败: ${e instanceof Error ? e.message : String(e)}`);
                          } finally {
                            setCfRelayBusy(false);
                          }
                        }}
                      />
                    </div>
                  </div>

                  <div className="set-item is-stacked">
                    <div className="set-title">节点配置</div>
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
                          onToast("节点地址已保存");
                        }}
                      >
                        保存
                      </button>
                    </div>
                  </div>
                </div>
              </>
            )}
          </div>
        )}
      </div>
    </div>
  );
};
