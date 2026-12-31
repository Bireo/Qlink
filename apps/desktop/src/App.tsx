import { lazy, Suspense, useCallback, useEffect, useMemo, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { getCurrentWebview } from "@tauri-apps/api/webview";
import { listen } from "@tauri-apps/api/event";
import {
  Bell,
  Bookmark,
  ChevronDown,
  ChevronRight,
  Copy,
  Eye,
  EyeOff,
  FolderOpen,
  FolderSync,
  Gamepad2,
  Globe,
  Info,
  LayoutGrid,
  Link2,
  Lock,
  LogOut,
  Minus,
  Monitor,
  Moon,
  MoreHorizontal,
  Network,
  Pencil,
  Play,
  Plus,
  Power,
  RefreshCw,
  Search,
  Settings,
  Shield,
  ShieldCheck,
  Sparkles,
  Sun,
  Terminal,
  Trash2,
  X,
} from "./components/AnimatedIcons";
import { getVersion } from "@tauri-apps/api/app";
import { controlDirectoryBlockReason } from "./utils/controlDirectoryEligibility";
import {
  AccountDevice,
  AccountUser,
  DEFAULT_HUB_HTTP,
  formatShortId,
  httpToWsUrl,
  hubBindDevice,
  hubControlSession,
  hubHealth,
  hubLatestUpdate,
  hubListMyDevices,
  hubMe,
  hubRefreshToken,
  hubNudgeDevice,
  hubPowerDevice,
  hubUnbindDevice,
  hubUpdateDevice,
  hubUpdateProfile,
  IncomingHostSession,
  InstalledDesktopApp,
  LocalDeviceInfo,
  native,
  SystemProfile,
  UpdateManifest,
} from "./api/hub";
import {
  AnimatedCheckSvg,
  AnimatedChevronSvg,
  AnimatedPulseDot,
  AnimatedRefreshSvg,
  AnimatedStarSvg,
  ArcSpinnerSvg,
  DeviceSkeletonRows,
  QlinkBrandSvg,
  QlinkLaunchSplash,
} from "./components/AnimatedIcons";
import { getAppChannelInfo } from "./utils/devTelemetry";
const IS_DEV_BUNDLE = import.meta.env.VITE_QLINK_DEV_CHANNEL === "true";
const LazyDevMonitorDrawer = IS_DEV_BUNDLE
  ? lazy(() =>
      import("./components/DevMonitorDrawer").then((m) => ({ default: m.DevMonitorDrawer }))
    )
  : null;
import {
  AddFavoriteModal,
  ClientLockScreen,
  DeviceEditModal,
  DeviceInfoModal,
  DeviceMoreToolsModal,
  EmptyFavoritesIllustration,
  OsTileIcon,
  PortForwardModal,
  ProfileEditModal,
  QlinkUpdateModal,
  QuickLaunchModal,
} from "./components/DesktopOverlays";
import { LoginView } from "./components/LoginView";
import type { SettingsTab } from "./components/SettingsView";
import {
  ActivityNotice,
  AssistAuthMode,
  DEFAULT_PREFS,
  type Prefs,
  QuickLaunchItem,
  RecentAssistConnection,
  SavedPartnerFavorite,
} from "./types/desktop";
import {
  compareVersionStrings,
  eventMatchesShortcut,
  loadSafePartnerFavorites,
  loadSafePrefs,
  loadSafeQuickLaunches,
  normalizeAndValidateDeviceId,
  parseAssistInvite,
  ParsedAssistInvite,
  sanitizeWallpaperSrc,
  validateHubHttpUrl,
  buildSafeProxyUrl,
  serializeSafeKeymapJson,
} from "./utils/security";
import type { HostLaunchOptions } from "./api/hub";

// Keep login, the device list, drag/drop ownership and the lock screen eager.
// Panel resources are packaged locally and loaded when that route is entered.
function lazyPanel<P extends object>(load: () => Promise<React.ComponentType<P>>) {
  return lazy<React.ComponentType<P>>(async () => {
    try {
      return { default: await load() };
    } catch {
      return {
        default: () => <div className="empty-state" role="alert">页面资源加载失败，请重启客户端后再试。</div>,
      };
    }
  });
}

const FileTransferView = lazyPanel(() => import("./components/FileTransferView").then(m => m.FileTransferView));
const SettingsView = lazyPanel(() => import("./components/SettingsView").then(m => m.SettingsView));
const AccountSecurityView = lazyPanel(() => import("./components/AccountSecurityView").then(m => m.AccountSecurityView));

type RouteView =
  | { kind: "device"; deviceId: string }
  | { kind: "all" }
  | { kind: "files"; deviceId?: string; initialDir?: string }
  | { kind: "assist" }
  | { kind: "favorites" }
  | { kind: "account-security" }
  | { kind: "settings"; tab?: SettingsTab };

function isMobileOs(osName: string): boolean {
  const lower = (osName || "").toLowerCase();
  return (
    lower.includes("ios") ||
    lower.includes("android") ||
    lower.includes("ipad") ||
    lower.includes("iphone")
  );
}

function nowTimeStr(): string {
  const d = new Date();
  return `${String(d.getHours()).padStart(2, "0")}:${String(d.getMinutes()).padStart(2, "0")}`;
}

function buildHostOpts(p: Prefs, assistCode?: string): HostLaunchOptions {
  return {
    hub_ws_url: httpToWsUrl(p.hubHttp),
    assist_code: assistCode,
    auto_quality: p.autoQuality,
    fps: p.fps,
    bitrate_kbps: p.bitrateKbps,
    privacy_screen: p.privacyScreen,
    privacy_wallpaper: p.privacyWallpaper,
    mute_host: p.muteHost,
    clipboard: p.clipboard && p.clipboardDirection !== "disabled",
    clipboard_dir: p.clipboard ? p.clipboardDirection : "disabled",
    clipboard_block_sensitive: p.clipboardBlockSensitive,
    gamepad: p.gamepad,
    software_encoder: p.softwareEncoder,
    file_transfer: p.allowAssistFileTransfer,
    allow_remote_assist: p.allowRemoteAssist,
    // Same-account devices are authenticated by the Hub account binding and never need a code;
    // the assist code only gates third-party remote assistance.
    require_assist_code: false,
    download_dir: p.downloadDir || undefined,
    proxy_url: buildSafeProxyUrl(p.proxy),
    auto_headless_vdd: p.autoHeadlessVdd,
  };
}

export default function App() {
  const [prefs, setPrefs] = useState<Prefs>(() =>
    loadSafePrefs((k) => localStorage.getItem(k))
  );
  const prefsRef = useRef<Prefs>(prefs);
  prefsRef.current = prefs;

  const [isClientLocked, setIsClientLocked] = useState<boolean>(
    () => prefs.clientLockEnabled && Boolean(prefs.clientLockPinHash)
  );

  const [sysDark, setSysDark] = useState<boolean>(() =>
    typeof window !== "undefined" && window.matchMedia
      ? window.matchMedia("(prefers-color-scheme: dark)").matches
      : false
  );
  const [token, setToken] = useState<string>(() => localStorage.getItem("qlink_token_v3") || "");
  const [user, setUser] = useState<AccountUser | null>(() => {
    try {
      const savedTok = localStorage.getItem("qlink_token_v3") || "";
      const rawUser = localStorage.getItem("qlink_user_v3");
      if (!savedTok || !rawUser) return null;
      const parsed = JSON.parse(rawUser) as AccountUser;
      return parsed && typeof parsed.id === "string" && typeof parsed.username === "string"
        ? parsed
        : null;
    } catch {
      return null;
    }
  });
  const [authHydrated, setAuthHydrated] = useState(false);
  const [authChecked, setAuthChecked] = useState(false);
  const [bootSplashVisible, setBootSplashVisible] = useState(true);
  const [bootFading, setBootFading] = useState(false);
  const [bootProgress, setBootProgress] = useState(14);
  const bootStartedAtRef = useRef<number>(Date.now());
  const [localInfo, setLocalInfo] = useState<LocalDeviceInfo | null>(null);
  const [localProfile, setLocalProfile] = useState<SystemProfile | null>(null);
  const [devicesLoaded, setDevicesLoaded] = useState(false);
  const [connectingId, setConnectingId] = useState<string | null>(null);
  const desktopLaunchInFlight = useRef(false);
  const devicesSigRef = useRef<string>("");
  const lastTokenRefreshAtRef = useRef<number>(0);
  const hostStartInFlightRef = useRef<boolean>(false);
  const refreshDevicesInFlightRef = useRef<boolean>(false);
  const localInfoSigRef = useRef<string>("");

  // Sidebar & collapsible groups
  const [myDevOpen, setMyDevOpen] = useState(true);
  const [sidebarOfflineOpen, setSidebarOfflineOpen] = useState(false);
  const [assistOpen, setAssistOpen] = useState(true);
  const [onlineGroupOpen, setOnlineGroupOpen] = useState(true);
  const [offlineGroupOpen, setOfflineGroupOpen] = useState(false);
  const [route, setRoute] = useState<RouteView>({ kind: "all" });

  // Devices, search & custom collections
  const [devices, setDevices] = useState<AccountDevice[]>([]);
  const [deviceQuery, setDeviceQuery] = useState("");
  const [refreshing, setRefreshing] = useState(false);
  const [quickLaunches, setQuickLaunches] = useState<Record<string, QuickLaunchItem[]>>(() =>
    loadSafeQuickLaunches((k) => localStorage.getItem(k))
  );
  const [partnerFavorites, setPartnerFavorites] = useState<SavedPartnerFavorite[]>(() =>
    loadSafePartnerFavorites((k) => localStorage.getItem(k))
  );
  const [recentConnections, setRecentConnections] = useState<RecentAssistConnection[]>(() => {
    try {
      const raw = localStorage.getItem("qlink_recent_assist_v1");
      if (!raw) return [];
      const arr = JSON.parse(raw);
      return Array.isArray(arr) ? arr.slice(0, 20) : [];
    } catch {
      return [];
    }
  });
  const [assistShowRecent, setAssistShowRecent] = useState(false);
  const [localInstalledApps, setLocalInstalledApps] = useState<InstalledDesktopApp[]>([]);
  const [showProfileModal, setShowProfileModal] = useState(false);
  const [allowPureRelay, setAllowPureRelay] = useState(false);
  const [allowCfRelay, setAllowCfRelay] = useState(false);

  // Assist state
  const [showAssistCode, setShowAssistCode] = useState(false);
  const [copiedAssist, setCopiedAssist] = useState(false);
  const [appChannel, setAppChannel] = useState<"prod" | "dev" | "lab">("prod");
  useEffect(() => {
    void getAppChannelInfo().then((info) => setAppChannel(info.channel));
  }, []);

  useEffect(() => {
    let sent = false;
    let raf1 = 0;
    let raf2 = 0;
    const notifyReady = () => {
      if (sent) return;
      sent = true;
      void invoke("frontend_ready").catch(() => {});
    };
    raf1 = window.requestAnimationFrame(() => {
      raf2 = window.requestAnimationFrame(notifyReady);
    });
    const fallbackTimer = window.setTimeout(notifyReady, document.hidden ? 60 : 180);
    return () => {
      if (raf1) window.cancelAnimationFrame(raf1);
      if (raf2) window.cancelAnimationFrame(raf2);
      window.clearTimeout(fallbackTimer);
    };
  }, []);

  const [partnerId, setPartnerId] = useState("");
  const [partnerCode, setPartnerCode] = useState("");
  const [detectedInvite, setDetectedInvite] = useState<ParsedAssistInvite | null>(null);
  const dismissedInviteRef = useRef<string>("");

  // Device modal sheets & port forwards
  const [forwardSpecs, setForwardSpecs] = useState<string[]>([]);
  const [showMoreToolsModal, setShowMoreToolsModal] = useState(false);
  const [showForwardsModal, setShowForwardsModal] = useState(false);
  const [editDevice, setEditDevice] = useState<AccountDevice | null>(null);
  const [confirmDeleteDeviceId, setConfirmDeleteDeviceId] = useState<string | null>(null);

  // Dedicated sidebar File Transfer state
  const [fileTransferDeviceId, setFileTransferDeviceId] = useState<string>("");
  const [pendingDrop, setPendingDrop] = useState<{ targetId: string; paths: string[] } | null>(null);

  // Popovers & Modals
  const [activePopover, setActivePopover] = useState<null | "user" | "notices">(null);
  const [inspectDevice, setInspectDevice] = useState<AccountDevice | null>(null);
  const [showAddFavModal, setShowAddFavModal] = useState(false);
  const [showQuickLaunchModal, setShowQuickLaunchModal] = useState(false);

  // Activity notifications
  const [notices, setNotices] = useState<ActivityNotice[]>([
    {
      id: "boot",
      title: "Qlink 远控引擎已就绪",
      detail: "端到端加密 QUIC + RS-FEC 低延迟传输已初始化",
      time: nowTimeStr(),
      tone: "info",
    },
  ]);
  const [unreadNotices, setUnreadNotices] = useState(0);

  const [toast, setToast] = useState<string | null>(null);
  const [dropHover, setDropHover] = useState(false);
  const toastTimerRef = useRef<number | null>(null);
  const [startupServicePill, setStartupServicePill] = useState<string | null>(null);
  const [startupServiceBusy, setStartupServiceBusy] = useState(false);
  const startupReadinessCheckedRef = useRef(false);

  const pushNotice = useCallback(
    (title: string, detail: string, tone: ActivityNotice["tone"] = "info") => {
      setNotices((prev) =>
        [
          {
            id: `n_${Date.now()}_${Math.random().toString(36).slice(2, 5)}`,
            title,
            detail,
            time: nowTimeStr(),
            tone,
          },
          ...prev,
        ].slice(0, 18)
      );
      setUnreadNotices((c) => Math.min(9, c + 1));
    },
    []
  );

  const showToast = useCallback((msg: string) => {
    setToast(msg);
    if (toastTimerRef.current) window.clearTimeout(toastTimerRef.current);
    toastTimerRef.current = window.setTimeout(() => {
      setToast((cur) => (cur === msg ? null : cur));
    }, 2600);
  }, []);

  // Theme resolution & DOM application
  useEffect(() => {
    const syncOsTheme = () => {
      void native
        .getSystemDarkTheme()
        .then((dark) => setSysDark(Boolean(dark)))
        .catch(() => {
          if (window.matchMedia) {
            setSysDark(window.matchMedia("(prefers-color-scheme: dark)").matches);
          }
        });
    };
    syncOsTheme();

    const mq = window.matchMedia?.("(prefers-color-scheme: dark)");
    const mqHandler = (e: MediaQueryListEvent) => {
      // Cross-check with OS registry so WebView2 override never reports stale state
      void native
        .getSystemDarkTheme()
        .then((dark) => setSysDark(Boolean(dark)))
        .catch(() => setSysDark(e.matches));
    };
    mq?.addEventListener("change", mqHandler);
    window.addEventListener("focus", syncOsTheme);

    let unlistenTheme: (() => void) | null = null;
    void listen<boolean>("system-theme-changed", (ev) => {
      setSysDark(Boolean(ev.payload));
    })
      .then((fn) => {
        unlistenTheme = fn;
      })
      .catch(() => {});

    return () => {
      mq?.removeEventListener("change", mqHandler);
      window.removeEventListener("focus", syncOsTheme);
      if (unlistenTheme) unlistenTheme();
    };
  }, []);

  const resolvedTheme: "light" | "dark" =
    prefs.theme === "system" ? (sysDark ? "dark" : "light") : prefs.theme;

  useEffect(() => {
    document.documentElement.setAttribute("data-theme", resolvedTheme);
    document.documentElement.style.background = resolvedTheme === "dark" ? "#14161b" : "#f5f6f8";
    const iconHref = resolvedTheme === "dark" ? "/qlink-logo-dark.png" : "/qlink-logo-light.png";
    let link = document.querySelector<HTMLLinkElement>("link[rel='icon']");
    if (!link) {
      link = document.createElement("link");
      link.rel = "icon";
      document.head.appendChild(link);
    }
    link.href = iconHref;
    const followSystem = prefs.theme === "system";
    void native
      .setWindowThemeBg(resolvedTheme === "dark", followSystem)
      .then((actualDark) => {
        if (followSystem) {
          setSysDark((prev) => (prev === Boolean(actualDark) ? prev : Boolean(actualDark)));
        }
      })
      .catch(() => {});
  }, [resolvedTheme, prefs.theme]);

  // Keep server pure-relay policy synced periodically so admin changes propagate immediately
  useEffect(() => {
    let cancelled = false;
    const syncRelayPolicy = async () => {
      try {
        const h = await hubHealth(prefsRef.current.hubHttp);
        if (!cancelled) {
          if (typeof h.allow_pure_relay === "boolean") {
            setAllowPureRelay(h.allow_pure_relay);
          }
          if (typeof h.allow_cf_relay === "boolean") {
            setAllowCfRelay(h.allow_cf_relay);
          }
        }
      } catch {}
    };
    void syncRelayPolicy();
    const iv = setInterval(() => {
      if (typeof document !== "undefined" && document.hidden) return;
      void syncRelayPolicy();
    }, 120000);
    return () => {
      cancelled = true;
      clearInterval(iv);
    };
  }, [prefs.hubHttp, token]);

  // Apply preventSleep & initialize default download directory on startup
  useEffect(() => {
    void native.setPreventSleep(prefsRef.current.preventSleep).catch(() => {});
    if (!prefsRef.current.downloadDir) {
      void native
        .getDefaultDownloadDir()
        .then((dir) => {
          if (dir) {
            const next = { ...prefsRef.current, downloadDir: dir };
            prefsRef.current = next;
            localStorage.setItem("qlink_prefs_v5", JSON.stringify(next));
            setPrefs(next);
          }
        })
        .catch(() => {});
    }
  }, []);

  // Global Open-Files runtime shortcut handler
  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      const openFilesKeys = prefsRef.current.functionShortcuts?.open_files;
      if (openFilesKeys && openFilesKeys.length > 0 && eventMatchesShortcut(e, openFilesKeys)) {
        e.preventDefault();
        const target = dropStateRef.current.target || dropStateRef.current.first;
        if (target) setFileTransferDeviceId(target);
        setRoute({ kind: "files", deviceId: target || undefined });
      }
    };
    window.addEventListener("keydown", onKeyDown, true);
    return () => window.removeEventListener("keydown", onKeyDown, true);
  }, []);

  // Native drag-and-drop into the dedicated sidebar File Transfer page (supports both PC and Mobile)
  const dropCandidates = useMemo(
    () =>
      devices.filter((d) => d.online && d.device_id !== localInfo?.device_id),
    [devices, localInfo?.device_id]
  );
  const routeRef = useRef(route);
  routeRef.current = route;
  const dropStateRef = useRef({ target: "", first: "" });
  dropStateRef.current = {
    target: fileTransferDeviceId,
    first: dropCandidates[0]?.device_id || "",
  };
  useEffect(() => {
    if (typeof window === "undefined" || !("__TAURI_INTERNALS__" in window)) {
      return;
    }
    let unlisten: (() => void) | undefined;
    let disposed = false;
    void getCurrentWebview()
      .onDragDropEvent(async (ev) => {
        const p = ev.payload;
        if (p.type === "over" || p.type === "enter") {
          setDropHover(true);
        } else if (p.type === "leave") {
          setDropHover(false);
        } else if (p.type === "drop") {
          setDropHover(false);
          if (!p.paths?.length) return;
          const curRoute = routeRef.current;
          const preferredTarget =
            curRoute.kind === "device"
              ? curRoute.deviceId
              : dropStateRef.current.target || dropStateRef.current.first;
          if (!preferredTarget) {
            showToast("暂无在线远端设备可接收文件");
            return;
          }
          setFileTransferDeviceId(preferredTarget);
          setPendingDrop({ targetId: preferredTarget, paths: p.paths });
          if (curRoute.kind !== "files" || curRoute.deviceId !== preferredTarget) {
            setRoute({ kind: "files", deviceId: preferredTarget });
          }
        }
      })
      .then((fn) => {
        if (disposed) fn();
        else unlisten = fn;
      })
      .catch(() => {});
    return () => {
      disposed = true;
      unlisten?.();
    };
  }, [showToast]);

  const refreshLocalInfo = useCallback(async () => {
    try {
      const info = await native.getLocalDeviceInfo();
      const sig = JSON.stringify(info);
      if (sig !== localInfoSigRef.current) {
        localInfoSigRef.current = sig;
        setLocalInfo(info);
      }
      return info;
    } catch {
      return null;
    }
  }, []);

  useEffect(() => {
    void native.setCloseAction(prefsRef.current.closeAction).catch(() => {});
    void (async () => {
      const p = prefsRef.current;
      if (p.assistAuthMode === "custom_fixed" && p.customAssistCode) {
        try {
          await native.setAssistCode(p.customAssistCode);
        } catch {}
      }
      await refreshLocalInfo();
    })();
    void native
      .getSystemProfile()
      .then((prof) => setLocalProfile(prof))
      .catch(() => {});
  }, [refreshLocalInfo]);

  const applyHostPrefs = useCallback(
    async (nextPrefs: Prefs, latestInfo?: LocalDeviceInfo | null) => {
      const info = latestInfo ?? (await refreshLocalInfo());
      if (!info || !info.host_running) return;
      try {
        await native.startHostDaemon(buildHostOpts(nextPrefs, info.assist_code));
        await refreshLocalInfo();
      } catch (e: unknown) {
        showToast(String(e));
      }
    },
    [refreshLocalInfo, showToast]
  );

  const updatePrefs = useCallback(
    async (patch: Partial<Prefs>, applyHost = false) => {
      if (typeof patch.hubHttp === "string") {
        const check = validateHubHttpUrl(patch.hubHttp);
        if (!check.ok) {
          showToast(check.error);
          return;
        }
        patch = { ...patch, hubHttp: check.value };
      }
      const next: Prefs = { ...prefsRef.current, ...patch };
      prefsRef.current = next;
      if (typeof patch.autoUpdate === "boolean") {
        localStorage.setItem("qlink_autoupdate_default_v2", "1");
      }
      localStorage.setItem("qlink_prefs_v5", JSON.stringify(next));
      setPrefs(next);
      if (applyHost) {
        await applyHostPrefs(next);
      }
    },
    [applyHostPrefs, showToast]
  );

  // Smooth Windows startup splash progression & graceful exit once auth completes
  useEffect(() => {
    if (!bootSplashVisible) return;
    if (!authChecked) {
      const t1 = window.setTimeout(() => setBootProgress((p) => Math.max(p, 44)), 140);
      const t2 = window.setTimeout(() => setBootProgress((p) => Math.max(p, 74)), 520);
      return () => {
        window.clearTimeout(t1);
        window.clearTimeout(t2);
      };
    }
    const elapsed = Date.now() - bootStartedAtRef.current;
    const minDisplayMs = 820;
    const waitMs = Math.max(0, minDisplayMs - elapsed);
    const tmid = window.setTimeout(() => setBootProgress((p) => Math.max(p, 58)), 60);
    let tFade: number | undefined;
    let tDone: number | undefined;
    const tFull = window.setTimeout(() => {
      setBootProgress(100);
      tFade = window.setTimeout(() => {
        setBootFading(true);
        tDone = window.setTimeout(() => setBootSplashVisible(false), 280);
      }, 240);
    }, waitMs);
    return () => {
      window.clearTimeout(tmid);
      window.clearTimeout(tFull);
      if (tFade !== undefined) window.clearTimeout(tFade);
      if (tDone !== undefined) window.clearTimeout(tDone);
    };
  }, [authChecked, bootSplashVisible]);

  // Auto-migrate legacy Cloudflare Hub URLs to the new Aliyun Hub
  useEffect(() => {
    const cur = (prefsRef.current.hubHttp || "").trim();
    if (!cur || cur.includes("typeflow.l.cd/api/qlink") || cur.includes("workers.dev") || cur.includes("hub.qlinkapp.top:8443")) {
      void updatePrefs({ hubHttp: DEFAULT_HUB_HTTP }, false);
    }
  }, [updatePrefs]);

  // Automatic silent update check on startup + every 4 hours while running when autoUpdate is enabled
  const [updateDialog, setUpdateDialog] = useState<{
    manifest: UpdateManifest;
    currentVersion: string;
    autoStart: boolean;
  } | null>(null);
  const dismissedUpdateSessionRef = useRef<string>("");

  useEffect(() => {
    if (!prefs.autoUpdate || bootSplashVisible) return;
    let cancelled = false;

    const runSilentCheck = async () => {
      try {
        const [manifest, currentVersion] = await Promise.all([
          hubLatestUpdate(),
          getVersion(),
        ]);
        if (cancelled) return;
        const latest = (manifest.version || "").trim();
        if (!latest || compareVersionStrings(latest, currentVersion) <= 0) return;

        if (!manifest.mandatory) {
          const skipped = (localStorage.getItem("qlink_skipped_update_version") || "").trim();
          if (skipped && skipped === latest) return;
          if (dismissedUpdateSessionRef.current === latest) return;
        }

        setUpdateDialog((prev) =>
          prev?.manifest.version === latest ? prev : { manifest, currentVersion, autoStart: false }
        );
      } catch {
        // Silent background check
      }
    };

    const startupTimer = window.setTimeout(() => void runSilentCheck(), 2400);
    const periodicTimer = window.setInterval(() => void runSilentCheck(), 4 * 60 * 60 * 1000);
    return () => {
      cancelled = true;
      window.clearTimeout(startupTimer);
      window.clearInterval(periodicTimer);
    };
  }, [prefs.autoUpdate, bootSplashVisible]);

  // Hydrate persisted DPAPI auth session on startup (survives reboot/WebView2 cache resets)
  useEffect(() => {
    let cancelled = false;
    async function hydrate() {
      try {
        const saved = await native.loadAuthSession().catch(() => null);
        if (cancelled) return;
        if (saved && saved.token && saved.user) {
          const curTok = localStorage.getItem("qlink_token_v3") || "";
          if (!curTok) {
            localStorage.setItem("qlink_token_v3", saved.token);
            localStorage.setItem("qlink_user_v3", JSON.stringify(saved.user));
            setToken(saved.token);
            setUser(saved.user);
          } else if (!user) {
            localStorage.setItem("qlink_user_v3", JSON.stringify(saved.user));
            setUser(saved.user);
          }
        }
      } finally {
        if (!cancelled) setAuthHydrated(true);
      }
    }
    void hydrate();
    return () => {
      cancelled = true;
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  // Verify saved session token on startup + silently rotate token so reboot/long uptime never logs out
  useEffect(() => {
    if (!authHydrated) return;
    let cancelled = false;
    let retryTimer: ReturnType<typeof setTimeout> | null = null;
    let refreshTimer: ReturnType<typeof setInterval> | null = null;
    let backoffMs = 3000;

    async function trySilentRefresh(activeToken: string, force = false) {
      // Guard against feedback loop: setToken() re-runs this effect, so skip rotation if
      // already refreshed within the last 4 hours (unless driven by the 6h interval timer).
      const nowMs = Date.now();
      if (!force && nowMs - lastTokenRefreshAtRef.current < 4 * 3600 * 1000) {
        return;
      }
      lastTokenRefreshAtRef.current = nowMs;
      try {
        const refreshed = await hubRefreshToken(prefs.hubHttp, activeToken);
        if (cancelled || !refreshed?.token || !refreshed?.user) return;
        localStorage.setItem("qlink_token_v3", refreshed.token);
        localStorage.setItem("qlink_user_v3", JSON.stringify(refreshed.user));
        void native.saveAuthSession(refreshed.token, refreshed.user, prefs.hubHttp).catch(() => {});
        setUser(refreshed.user);
        if (refreshed.token !== activeToken) {
          setToken(refreshed.token);
        }
      } catch {
        // Transient network issue during rotation; keep existing valid token.
      }
    }

    async function verify() {
      if (!token) {
        if (!cancelled) {
          setUser(null);
          setAuthChecked(true);
        }
        return;
      }
      try {
        const res = await hubMe(prefs.hubHttp, token);
        if (cancelled) return;
        backoffMs = 3000;
        localStorage.setItem("qlink_user_v3", JSON.stringify(res.user));
        void native.saveAuthSession(token, res.user, prefs.hubHttp).catch(() => {});
        setUser(res.user);
        setAuthChecked(true);
        void trySilentRefresh(token, false);
      } catch (err: unknown) {
        if (cancelled) return;
        const status = (err as { status?: number })?.status;
        const code = (err as { code?: string })?.code || "";
        // Only wipe credentials on genuine auth invalidation (401 without clock-skew code).
        // Never wipe login on 403 (e.g. transient CGNAT IP rate-ban / proxy block)!
        if (status === 401 && code !== "timestamp_expired") {
          localStorage.removeItem("qlink_token_v3");
          localStorage.removeItem("qlink_user_v3");
          void native.clearAuthSession().catch(() => {});
          setToken("");
          setUser(null);
          setAuthChecked(true);
        } else {
          // Network/DNS/rate-limit not yet ready: preserve cached logged-in session and retry!
          setAuthChecked(true);
          const delay = backoffMs;
          backoffMs = Math.min(15000, Math.round(backoffMs * 1.6));
          retryTimer = setTimeout(() => {
            if (!cancelled) void verify();
          }, delay);
        }
      }
    }
    void verify();
    if (token) {
      refreshTimer = setInterval(() => {
        if (!cancelled) void trySilentRefresh(token, true);
      }, 6 * 3600 * 1000);
    }
    return () => {
      cancelled = true;
      if (retryTimer) clearTimeout(retryTimer);
      if (refreshTimer) clearInterval(refreshTimer);
    };
  }, [authHydrated, prefs.hubHttp, token]);

  // Scan installed Windows desktop apps once on startup (Req 5)
  useEffect(() => {
    void native
      .listInstalledDesktopApps()
      .then((apps) => {
        if (Array.isArray(apps) && apps.length > 0) setLocalInstalledApps(apps);
      })
      .catch(() => {});
  }, []);

  // One-shot startup readiness check: shows a compact dismissible capsule only on launch/upgrade
  // when Windows Host Service or Firewall rule is missing (auto-hides, never stays persistent).
  useEffect(() => {
    if (!user?.id || !token || startupReadinessCheckedRef.current) return;
    startupReadinessCheckedRef.current = true;
    let cancelled = false;
    let autoHideTimer: number | null = null;
    void native
      .getWindowsSystemReadiness()
      .then((snap) => {
        if (cancelled) return;
        const missingSvc = !snap.host_service?.running;
        const missingFw = !snap.firewall_rule_present;
        if (missingSvc || missingFw) {
          setStartupServicePill("系统服务待修复");
          autoHideTimer = window.setTimeout(() => {
            setStartupServicePill(null);
          }, 14_000);
        }
      })
      .catch(() => {});
    return () => {
      cancelled = true;
      if (autoHideTimer) window.clearTimeout(autoHideTimer);
    };
  }, [user?.id, token]);

  // Auto-start Host daemon independently of hubBindDevice so boot-time network hiccups never leave PC offline
  useEffect(() => {
    if (!user?.id || !token || !localInfo?.device_id || !prefs.allowHost) return;
    if (localInfo.host_running) return;
    let active = true;
    let retryTimer: ReturnType<typeof setTimeout> | null = null;
    let attempt = 0;

    const tryStartHost = async () => {
      if (!active || hostStartInFlightRef.current) return;
      hostStartInFlightRef.current = true;
      try {
        const latest = await native.getLocalDeviceInfo();
        if (!active) return;
        if (latest.host_running) {
          await refreshLocalInfo();
          return;
        }
        await native.startHostDaemon(buildHostOpts(prefsRef.current, latest.assist_code));
        if (!active) return;
        await refreshLocalInfo();
        pushNotice("本机被控服务已上线", "其他同账号设备或受邀伙伴现在可以连接本机", "success");
      } catch (e: unknown) {
        if (!active) return;
        attempt += 1;
        if (attempt === 4) {
          showToast(e instanceof Error ? e.message : "启动被控服务失败，将在后台继续重试");
        }
        const delayMs =
          attempt <= 3
            ? Math.min(12000, 3000 * attempt)
            : Math.min(60000, 15000 * (attempt - 3));
        retryTimer = setTimeout(() => {
          if (active) void tryStartHost();
        }, delayMs);
      } finally {
        hostStartInFlightRef.current = false;
      }
    };

    void tryStartHost();
    return () => {
      active = false;
      if (retryTimer) clearTimeout(retryTimer);
    };
  }, [
    user?.id,
    token,
    localInfo?.device_id,
    localInfo?.host_running,
    prefs.hubHttp,
    prefs.allowHost,
    refreshLocalInfo,
    pushNotice,
    showToast,
  ]);

  const handleSendWol = useCallback(
    async (target: AccountDevice) => {
      const mac = (target.mac_address || "").trim();
      if (!mac) {
        showToast("该设备未绑定网卡 MAC 地址");
        return;
      }
      const targetPrefix = target.hardware?.lan_ip?.split(".").slice(0, 3).join(".");
      const candidates = devices.filter(
        (d) =>
          d.online &&
          d.device_id !== target.device_id &&
          d.device_id !== localInfo?.device_id
      );
      const relay =
        candidates.find(
          (d) =>
            !isMobileOs(d.os_name) &&
            Boolean(targetPrefix) &&
            d.hardware?.lan_ip?.startsWith(`${targetPrefix}.`)
        ) ||
        candidates.find((d) => !isMobileOs(d.os_name)) ||
        candidates[0];

      if (relay) {
        // Also send a best-effort local LAN broadcast in case target shares this subnet.
        const localOk = native
          .sendWol(mac)
          .then(() => true)
          .catch(() => false);
        try {
          await native.sendWol(
            mac,
            httpToWsUrl(prefsRef.current.hubHttp),
            relay.device_id,
            buildSafeProxyUrl(prefsRef.current.proxy)
          );
          showToast(`已通过「${relay.alias || relay.hostname}」中继发送远程开机 (WoL) 唤醒包`);
          return;
        } catch (err) {
          if (await localOk) {
            showToast("中继唤醒失败，已通过本机局域网发送唤醒包");
          } else {
            showToast(String(err));
          }
          return;
        }
      }

      try {
        await native.sendWol(mac);
        showToast("已发送远程开机 (WoL) 唤醒包");
      } catch (err) {
        showToast(String(err));
      }
    },
    [devices, localInfo?.device_id, showToast]
  );

  // Auto-bind this PC profile/metadata with automatic backoff retry on boot-time network delay
  useEffect(() => {
    if (!user || !token || !localInfo) return;
    let active = true;
    let retryTimer: ReturnType<typeof setTimeout> | null = null;
    let bindBackoffMs = 3000;
    async function syncSelf() {
      try {
        const hw = localProfile
          ? {
              cpu: localProfile.cpu,
              gpu: localProfile.gpu,
              ram_gb: localProfile.ram_gb,
              os_version: localProfile.os_version,
              screen: localProfile.screen,
              lan_ip: localProfile.lan_ip,
            }
          : undefined;
        await hubBindDevice(prefs.hubHttp, token, {
          device_id: localInfo!.device_id,
          hostname: localInfo!.hostname,
          os_name: localInfo!.os_name,
          allow_control: prefs.allowHost,
          wallpaper_b64: localProfile?.wallpaper_b64 || undefined,
          hardware: hw,
          installed_apps: localInstalledApps.length > 0 ? localInstalledApps : undefined,
        });
      } catch (e: unknown) {
        if (active) {
          showToast(e instanceof Error ? e.message : "设备同步失败，将自动重试");
          const delay = bindBackoffMs;
          bindBackoffMs = Math.min(20000, Math.round(bindBackoffMs * 1.8));
          retryTimer = setTimeout(() => {
            if (active) void syncSelf();
          }, delay);
        }
      }
    }
    void syncSelf();
    return () => {
      active = false;
      if (retryTimer) clearTimeout(retryTimer);
    };
  }, [user, token, localInfo?.device_id, prefs.hubHttp, prefs.allowHost, localProfile, localInstalledApps]);

  const refreshDevices = useCallback(
    async (withSpin = false) => {
      if (!token || !user) return;
      if (!withSpin && refreshDevicesInFlightRef.current) return;
      refreshDevicesInFlightRef.current = true;
      if (withSpin) setRefreshing(true);
      try {
        const res = await hubListMyDevices(prefs.hubHttp, token);
        if (typeof res.allow_pure_relay === "boolean") {
          setAllowPureRelay(res.allow_pure_relay);
        }
        if (typeof res.allow_cf_relay === "boolean") {
          setAllowCfRelay(res.allow_cf_relay);
        }
        const sorted = [...res.devices].sort((a, b) => {
          if (a.online !== b.online) return a.online ? -1 : 1;
          return (a.alias || a.hostname).localeCompare(b.alias || b.hostname);
        });
        const sig = JSON.stringify(sorted);
        if (sig !== devicesSigRef.current) {
          devicesSigRef.current = sig;
          setDevices(sorted);
        }
        setDevicesLoaded(true);
      } catch {
        // silent poll
      } finally {
        refreshDevicesInFlightRef.current = false;
        if (withSpin) setTimeout(() => setRefreshing(false), 380);
      }
    },
    [prefs.hubHttp, token, user]
  );

  useEffect(() => {
    if (!user || !token) return;
    void refreshDevices(false);
    const timer = setInterval(() => {
      if (typeof document !== "undefined" && document.hidden) return;
      void refreshDevices(false);
      void refreshLocalInfo();
    }, 10000);
    const onVis = () => {
      if (typeof document !== "undefined" && !document.hidden) {
        void refreshDevices(false);
        void refreshLocalInfo();
      }
    };
    if (typeof document !== "undefined") {
      document.addEventListener("visibilitychange", onVis);
    }
    return () => {
      clearInterval(timer);
      if (typeof document !== "undefined") {
        document.removeEventListener("visibilitychange", onVis);
      }
    };
  }, [user, token, refreshDevices, refreshLocalInfo]);

  const selfDevice = useMemo(
    () => devices.find((d) => d.device_id === localInfo?.device_id) ?? null,
    [devices, localInfo?.device_id]
  );

  const localDisplayName =
    selfDevice?.alias || localInfo?.hostname || user?.display_name || "Windows 设备";
  const [nudgingId, setNudgingId] = useState<string | null>(null);
  const trackedViewersRef = useRef<Set<string>>(new Set());

  // Live incoming remote-control sessions on THIS PC ("本机被控中")
  const [incomingHostSessions, setIncomingHostSessions] = useState<IncomingHostSession[]>([]);
  const [controlledExpanded, setControlledExpanded] = useState(false);
  const [disconnectingIncoming, setDisconnectingIncoming] = useState(false);
  const [controlledNowMs, setControlledNowMs] = useState(() => Date.now());
  const prevIncomingCountRef = useRef(0);

  // Sync local 9-digit short_id to Tauri backend so anti-self-control blocks even short-ID attempts
  useEffect(() => {
    if (selfDevice?.short_id) {
      void native.setLocalShortId(selfDevice.short_id).catch(() => {});
    }
  }, [selfDevice?.short_id]);

  // Listen to real-time QLINK_HOST_EVENT updates from qlink-host-win + fallback poll
  useEffect(() => {
    if (!user) {
      setIncomingHostSessions([]);
      return;
    }
    let unlisten: (() => void) | null = null;
    let disposed = false;
    void native
      .getIncomingHostSessions()
      .then((list) => {
        if (!disposed) setIncomingHostSessions(list);
      })
      .catch(() => {});
    if (typeof window !== "undefined" && "__TAURI_INTERNALS__" in window) {
      void listen<IncomingHostSession[]>("host-incoming-sessions", (ev) => {
        if (!disposed && Array.isArray(ev.payload)) {
          setIncomingHostSessions(ev.payload);
        }
      })
        .then((fn) => {
          if (disposed) fn();
          else unlisten = fn;
        })
        .catch(() => {});
    }
    const iv = setInterval(() => {
      void native
        .getIncomingHostSessions()
        .then((list) => {
          if (!disposed) setIncomingHostSessions(list);
        })
        .catch(() => {});
    }, 2500);
    return () => {
      disposed = true;
      clearInterval(iv);
      if (unlisten) unlisten();
    };
  }, [user]);

  const canonicalId = useCallback(
    (raw?: string | null) => (raw || "").replace(/[\s-]+/g, "").toUpperCase(),
    []
  );

  const isSelfTarget = useCallback(
    (targetId?: string | null) => {
      const t = canonicalId(targetId);
      if (!t) return false;
      const localFull = canonicalId(localInfo?.device_id);
      const localShort = canonicalId(selfDevice?.short_id);
      return (Boolean(localFull) && t === localFull) || (Boolean(localShort) && t === localShort);
    },
    [canonicalId, localInfo?.device_id, selfDevice?.short_id]
  );

  const activeIncomingControllers = useMemo(() => {
    type ControllerEntry = {
      viewer_device_id: string;
      name: string;
      os_name: string;
      same_account: boolean;
      connected_at_ms: number;
    };
    const byId = new Map<string, ControllerEntry>();
    for (const s of incomingHostSessions) {
      const matched = devices.find(
        (d) => canonicalId(d.device_id) === canonicalId(s.viewer_device_id)
      );
      const friendly =
        matched?.alias ||
        matched?.hostname ||
        (s.sender_name && s.sender_name !== s.viewer_device_id
          ? s.sender_name
          : selfDevice?.controlled_by_id &&
              canonicalId(selfDevice.controlled_by_id) === canonicalId(s.viewer_device_id) &&
              selfDevice.controlled_by_name
            ? selfDevice.controlled_by_name
            : s.sender_name || "远程控制设备");
      byId.set(s.viewer_device_id, {
        viewer_device_id: s.viewer_device_id,
        name: friendly,
        os_name: matched?.os_name || (friendly.toLowerCase().includes("iphone") || friendly.toLowerCase().includes("ipad") ? "ios" : friendly.toLowerCase().includes("android") ? "android" : "windows"),
        same_account: s.same_account || Boolean(matched),
        connected_at_ms: s.connected_at_ms || Date.now(),
      });
    }
    if (
      byId.size === 0 &&
      selfDevice?.in_control &&
      selfDevice.controlled_by_id &&
      !isSelfTarget(selfDevice.controlled_by_id)
    ) {
      const matched = devices.find(
        (d) => canonicalId(d.device_id) === canonicalId(selfDevice.controlled_by_id)
      );
      const friendly =
        matched?.alias || matched?.hostname || selfDevice.controlled_by_name || "远程控制设备";
      byId.set(selfDevice.controlled_by_id, {
        viewer_device_id: selfDevice.controlled_by_id,
        name: friendly,
        os_name: matched?.os_name || (friendly.toLowerCase().includes("iphone") || friendly.toLowerCase().includes("ipad") ? "ios" : friendly.toLowerCase().includes("android") ? "android" : "windows"),
        same_account: Boolean(matched),
        connected_at_ms: selfDevice.control_since_ms || Date.now(),
      });
    }
    return Array.from(byId.values());
  }, [incomingHostSessions, devices, selfDevice, canonicalId, isSelfTarget]);

  const isLocalControlled = activeIncomingControllers.length > 0;

  useEffect(() => {
    const count = activeIncomingControllers.length;
    if (count > 0 && prevIncomingCountRef.current === 0) {
      setControlledExpanded(true);
      setControlledNowMs(Date.now());
    } else if (count === 0 && prevIncomingCountRef.current > 0) {
      setControlledExpanded(false);
    }
    prevIncomingCountRef.current = count;
  }, [activeIncomingControllers.length]);

  useEffect(() => {
    if (!isLocalControlled) return;
    setControlledNowMs(Date.now());
    const iv = setInterval(() => setControlledNowMs(Date.now()), 1000);
    return () => clearInterval(iv);
  }, [isLocalControlled]);

  const formatElapsedClock = (sinceMs: number) => {
    const secs = Math.max(0, Math.floor((controlledNowMs - sinceMs) / 1000));
    const h = Math.floor(secs / 3600);
    const m = Math.floor((secs % 3600) / 60);
    const s = secs % 60;
    return [h, m, s].map((v) => String(v).padStart(2, "0")).join(":");
  };

  const handleForceDisconnectIncoming = useCallback(
    async (viewerDeviceId?: string) => {
      if (disconnectingIncoming) return;
      setDisconnectingIncoming(true);
      try {
        await native.disconnectIncomingControl(viewerDeviceId).catch(() => false);
        if (token && localInfo?.device_id) {
          await hubControlSession(
            prefs.hubHttp,
            token,
            localInfo.device_id,
            "force_disconnect",
            localInfo.device_id,
            localDisplayName
          ).catch(() => {});
        }
        const remaining = await native.getIncomingHostSessions().catch(() => []);
        setIncomingHostSessions(remaining);
        if (remaining.length === 0) {
          setControlledExpanded(false);
        }
        void refreshDevices(false);
        showToast("已断开远程控制");
        pushNotice("已断开远程控制", "本机已主动终止外部远控会话", "info");
      } catch (e: unknown) {
        showToast(`断开失败: ${String(e)}`);
      } finally {
        setDisconnectingIncoming(false);
      }
    },
    [
      disconnectingIncoming,
      token,
      localInfo?.device_id,
      prefs.hubHttp,
      localDisplayName,
      refreshDevices,
      showToast,
      pushNotice,
    ]
  );

  const isControlledByOther = useCallback(
    (d?: AccountDevice | null) =>
      Boolean(
        d &&
          d.online &&
          d.in_control &&
          d.controlled_by_id &&
          d.controlled_by_id !== localInfo?.device_id
      ),
    [localInfo?.device_id]
  );

  const handleNudgeController = useCallback(
    async (d: AccountDevice) => {
      if (!token || !localInfo?.device_id) return;
      if (nudgingId === d.device_id) return;
      setNudgingId(d.device_id);
      try {
        const res = await hubNudgeDevice(
          prefs.hubHttp,
          token,
          d.device_id,
          localInfo.device_id,
          localDisplayName
        );
        if (res.free) {
          showToast(res.message || "设备当前空闲，可直接连接");
          void refreshDevices(false);
        } else {
          showToast(res.message || `已提醒正在控制此设备的「${d.controlled_by_name || "对方"}」`);
        }
      } catch (e: unknown) {
        showToast(e instanceof Error ? e.message : String(e));
      } finally {
        setTimeout(() => setNudgingId((cur) => (cur === d.device_id ? null : cur)), 3200);
      }
    },
    [token, localInfo?.device_id, localDisplayName, nudgingId, prefs.hubHttp, showToast, refreshDevices]
  );

  const handleRemotePower = useCallback(
    async (d: AccountDevice, action: "shutdown" | "reboot") => {
      if (!token) return;
      if (d.device_id === localInfo?.device_id) {
        showToast("不支持通过远控按钮关闭当前本机");
        return;
      }
      if (!d.online) {
        showToast("设备当前离线，无法执行远程关机/重启");
        return;
      }
      const verb = action === "reboot" ? "重启" : "关机";
      const label = d.alias || d.hostname || formatShortId(d.device_id);
      if (!window.confirm(`确认远程${verb}「${label}」吗？\n请确保远端重要工作已保存。`)) {
        return;
      }
      try {
        const res = await hubPowerDevice(prefs.hubHttp, token, d.device_id, action, localInfo?.device_id);
        showToast(res.message || `已向「${label}」下发${verb}指令`);
        setTimeout(() => void refreshDevices(true), 2500);
      } catch (e: unknown) {
        showToast(e instanceof Error ? e.message : String(e));
      }
    },
    [token, localInfo?.device_id, prefs.hubHttp, showToast, refreshDevices]
  );

  const devicesRef = useRef<AccountDevice[]>([]);
  useEffect(() => {
    devicesRef.current = devices;
  }, [devices]);

  // Maintain active control-session lease & deliver incoming nudge capsules to live qlink-viewer-win windows
  useEffect(() => {
    if (!user || !token || !localInfo?.device_id) return;
    let cancelled = false;
    const syncActiveViewers = async () => {
      try {
        const activeList = await native.getActiveViewerTargets();
        if (cancelled) return;
        const activeSet = new Set(activeList);

        // Release leases for viewer windows that have exited
        for (const prevId of Array.from(trackedViewersRef.current)) {
          if (!activeSet.has(prevId)) {
            trackedViewersRef.current.delete(prevId);
            void hubControlSession(
              prefsRef.current.hubHttp,
              token,
              prevId,
              "release",
              localInfo.device_id,
              localDisplayName
            )
              .then(() => void refreshDevices(false))
              .catch(() => {});
          }
        }

        // Self-heal any stale Hub control leases attributed to THIS device when no local viewer window exists
        // (e.g. after a crash, hard kill, or app restart) so devices never stay stuck showing "被控中".
        for (const dev of devicesRef.current) {
          if (
            dev.in_control &&
            dev.controlled_by_id &&
            canonicalId(dev.controlled_by_id) === canonicalId(localInfo.device_id) &&
            !activeSet.has(dev.device_id) &&
            !trackedViewersRef.current.has(dev.device_id)
          ) {
            void hubControlSession(
              prefsRef.current.hubHttp,
              token,
              dev.device_id,
              "release",
              localInfo.device_id,
              localDisplayName
            )
              .then(() => void refreshDevices(false))
              .catch(() => {});
          }
        }

        // Heartbeat running viewers & pipe any control-request nudges into the remote window
        for (const tid of activeList) {
          trackedViewersRef.current.add(tid);
          const res = await hubControlSession(
            prefsRef.current.hubHttp,
            token,
            tid,
            "heartbeat",
            localInfo.device_id,
            localDisplayName
          ).catch(() => null);
          if (res?.nudges && res.nudges.length > 0) {
            for (const n of res.nudges) {
              void native.notifyViewerNudge(tid, n.from_name).catch(() => {});
            }
          }
        }
      } catch {}
    };

    void syncActiveViewers();
    const iv = setInterval(() => void syncActiveViewers(), 5000);
    return () => {
      cancelled = true;
      clearInterval(iv);
    };
  }, [user, token, localInfo?.device_id, localDisplayName, refreshDevices, canonicalId]);

  // Clipboard Remote-Assist Invite Detection
  const checkClipboardForInvite = useCallback(async () => {
    if (!prefsRef.current.clipboardAssistDetect || !user || isClientLocked) return;
    try {
      if (!navigator.clipboard?.readText) return;
      const text = await navigator.clipboard.readText();
      const parsed = parseAssistInvite(text, selfDevice?.short_id, localInfo?.device_id);
      if (parsed && parsed.deviceId !== dismissedInviteRef.current) {
        setDetectedInvite(parsed);
      }
    } catch {
      // Clipboard read may be denied when unfocused
    }
  }, [user, isClientLocked, selfDevice?.short_id, localInfo?.device_id]);

  useEffect(() => {
    if (!prefs.clipboardAssistDetect || !user) {
      setDetectedInvite(null);
      return;
    }
    const onFocus = () => void checkClipboardForInvite();
    window.addEventListener("focus", onFocus);
    if (route.kind === "assist") {
      void checkClipboardForInvite();
    }
    return () => window.removeEventListener("focus", onFocus);
  }, [prefs.clipboardAssistDetect, user, route.kind, checkClipboardForInvite]);

  const remoteControllable = useMemo(
    () => devices.filter((d) => !isMobileOs(d.os_name) && d.device_id !== localInfo?.device_id),
    [devices, localInfo?.device_id]
  );
  const onlineRemoteControllable = useMemo(
    () => remoteControllable.filter((d) => d.online),
    [remoteControllable]
  );
  const offlineRemoteControllable = useMemo(
    () => remoteControllable.filter((d) => !d.online),
    [remoteControllable]
  );

  const normalizedQuery = deviceQuery.trim().toLowerCase();
  const filteredDevices = useMemo(
    () =>
      devices.filter((d) => {
        if (!normalizedQuery) return true;
        return (
          (d.alias || "").toLowerCase().includes(normalizedQuery) ||
          d.hostname.toLowerCase().includes(normalizedQuery) ||
          d.short_id.includes(normalizedQuery)
        );
      }),
    [devices, normalizedQuery]
  );
  const isEffectivelyOnline = useCallback(
    (d: AccountDevice) => d.online || d.device_id === localInfo?.device_id,
    [localInfo?.device_id]
  );
  const onlineDevices = useMemo(
    () => filteredDevices.filter((d) => isEffectivelyOnline(d)),
    [filteredDevices, isEffectivelyOnline]
  );
  const offlineDevices = useMemo(
    () => filteredDevices.filter((d) => !isEffectivelyOnline(d)),
    [filteredDevices, isEffectivelyOnline]
  );
  const onlinePcDevices = useMemo(
    () => onlineDevices.filter((d) => !isMobileOs(d.os_name)),
    [onlineDevices]
  );
  const onlineMobileDevices = useMemo(
    () => onlineDevices.filter((d) => isMobileOs(d.os_name)),
    [onlineDevices]
  );
  const offlinePcDevices = useMemo(
    () => offlineDevices.filter((d) => !isMobileOs(d.os_name)),
    [offlineDevices]
  );
  const offlineMobileDevices = useMemo(
    () => offlineDevices.filter((d) => isMobileOs(d.os_name)),
    [offlineDevices]
  );
  const effectiveOfflineOpen = offlineGroupOpen || normalizedQuery.length > 0;
  const favoriteAccountDevices = useMemo(
    () => devices.filter((d) => d.is_favorite && !isMobileOs(d.os_name)),
    [devices]
  );

  const activeDevice = useMemo(() => {
    if (route.kind !== "device") return null;
    return devices.find((d) => d.device_id === route.deviceId) ?? null;
  }, [route, devices]);

  useEffect(() => {
    if (activeDevice) {
      setShowMoreToolsModal(false);
      setShowForwardsModal(false);
      setEditDevice(null);
    }
  }, [activeDevice?.device_id]);

  const handleAuthSuccess = useCallback(
    (newToken: string, newUser: AccountUser) => {
      localStorage.setItem("qlink_token_v3", newToken);
      localStorage.setItem("qlink_user_v3", JSON.stringify(newUser));
      void native.saveAuthSession(newToken, newUser, prefsRef.current.hubHttp).catch(() => {});
      setToken(newToken);
      setUser(newUser);
      showToast(`欢迎回来，${newUser.display_name}`);
      pushNotice("账号已登录", `${newUser.display_name}（${newUser.username}）`, "success");
    },
    [showToast, pushNotice]
  );

  const handleLogout = useCallback(async () => {
    try {
      await native.stopHostDaemon();
    } catch {}
    localStorage.removeItem("qlink_token_v3");
    localStorage.removeItem("qlink_user_v3");
    void native.clearAuthSession().catch(() => {});
    setToken("");
    setUser(null);
    setDevices([]);
    setDevicesLoaded(false);
    devicesSigRef.current = "";
    setRoute({ kind: "all" });
    setActivePopover(null);
    await refreshLocalInfo();
    showToast("已退出登录");
  }, [refreshLocalInfo, showToast]);

  const toggleAllowHost = useCallback(async () => {
    if (!localInfo) return;
    try {
      if (localInfo.host_running) {
        await native.stopHostDaemon();
        await updatePrefs({ allowHost: false });
        if (token) {
          await hubUpdateDevice(prefs.hubHttp, token, localInfo.device_id, {
            allow_control: false,
          }).catch(() => {});
        }
        showToast("已关闭远程控制");
        pushNotice("已关闭远程控制", "本机不再接受新的远控连接", "warn");
      } else {
        await native.startHostDaemon(buildHostOpts(prefs, localInfo.assist_code));
        await updatePrefs({ allowHost: true });
        if (token) {
          await hubUpdateDevice(prefs.hubHttp, token, localInfo.device_id, {
            allow_control: true,
          }).catch(() => {});
        }
        showToast("已开启远程控制");
        pushNotice("已开启远程控制", "本机已上线并等待远程连接", "success");
      }
      await refreshLocalInfo();
      void refreshDevices(false);
    } catch (e: unknown) {
      showToast(`操作失败: ${String(e)}`);
    }
  }, [localInfo, prefs, token, updatePrefs, refreshLocalInfo, refreshDevices, showToast, pushNotice]);

  const handleEnterDesktop = async (
    targetId: string,
    opts?: {
      assistCode?: string;
      privacy?: boolean;
      mute?: boolean;
      viewOnly?: boolean;
      gamepad?: boolean;
      mic?: boolean;
      extraForwards?: string[];
      forceTakeover?: boolean;
    }
  ) => {
    const idCheck = normalizeAndValidateDeviceId(targetId);
    if (!idCheck.ok) {
      showToast(idCheck.error);
      return;
    }
    if (isSelfTarget(idCheck.value)) {
      showToast("不能远程控制本机设备");
      return;
    }
    if (incomingHostSessions.length > 0) {
      const holder =
        incomingHostSessions[0]?.sender_name ||
        incomingHostSessions[0]?.viewer_device_id ||
        "另一台设备";
      showToast(`本机正在被「${holder}」远程控制中，禁止在被控期间操控其他设备`);
      return;
    }
    const knownDevice = devices.find(d => d.device_id === idCheck.value || d.short_id === idCheck.value);
    const blocked = controlDirectoryBlockReason(knownDevice, Boolean(knownDevice && isMobileOs(knownDevice.os_name)));
    if (blocked) {
      showToast(blocked === "control-disabled" ? "目标设备已关闭远程控制" : "目标设备远控服务未就绪");
      return;
    }
    if (desktopLaunchInFlight.current) return;
    desktopLaunchInFlight.current = true;
    setConnectingId(idCheck.value);
    let acquiredLease = false;
    try {
      const existingViewers = await native.getActiveViewerTargets().catch(() => []);
      if (existingViewers.length > 0) {
        showToast("当前已有正在进行的远程控制会话（含最小化窗口），请先退出当前远控后再操控其他设备");
        return;
      }
      // Acquire exclusive control lease before spawning viewer (blocks Device C if A is controlling B!)
      if (token && localInfo?.device_id) {
        if (opts?.forceTakeover) {
          await hubControlSession(
            prefs.hubHttp,
            token,
            idCheck.value,
            "force_disconnect",
            localInfo.device_id,
            localDisplayName
          ).catch(() => null);
        }
        const lease = await hubControlSession(
          prefs.hubHttp,
          token,
          idCheck.value,
          "acquire",
          localInfo.device_id,
          localDisplayName
        );
        if (lease && lease.busy) {
          showToast(
            lease.error ||
              (lease.controlled_by_name
                ? `设备正在被「${lease.controlled_by_name}」控制中，可点击「提醒对方」或「强制接管」`
                : "当前设备繁忙（仅支持一对一远控）")
          );
          void refreshDevices(false);
          return;
        }
        if (knownDevice && lease?.ok !== true) {
          showToast(lease?.error || "控制授权尚未确认");
          return;
        }
        acquiredLease = Boolean(lease?.ok);
      }
      const mergedForwards = [...forwardSpecs, ...(opts?.extraForwards || [])];
      await native.launchViewer({
        hub_ws_url: httpToWsUrl(prefs.hubHttp),
        target_device_id: idCheck.value,
        assist_code: opts?.assistCode || undefined,
        force_relay: allowPureRelay ? prefs.forceRelay : false,
        disallow_pure_relay: !allowPureRelay,
        gamepad: opts?.viewOnly ? false : opts?.gamepad ?? prefs.gamepad,
        mic: opts?.viewOnly ? false : opts?.mic ?? prefs.mic,
        privacy_screen: opts?.privacy ?? prefs.privacyScreen,
        privacy_wallpaper: prefs.privacyWallpaper,
        mute_host: opts?.mute ?? prefs.muteHost,
        no_clipboard: opts?.viewOnly
          ? true
          : !prefs.clipboard || prefs.clipboardDirection === "disabled",
        clipboard_dir: opts?.viewOnly
          ? "disabled"
          : prefs.clipboard
            ? prefs.clipboardDirection
            : "disabled",
        clipboard_block_sensitive: prefs.clipboardBlockSensitive,
        view_only: opts?.viewOnly ?? false,
        forwards: mergedForwards,
        keymap_json: serializeSafeKeymapJson(prefs),
        download_dir: prefs.downloadDir || undefined,
        proxy_url: buildSafeProxyUrl(prefs.proxy),
        fps: prefs.fps,
        bitrate_kbps: prefs.bitrateKbps,
        auto_quality: prefs.autoQuality,
        force_takeover: opts?.forceTakeover ?? false,
      });
      const modeLabel = opts?.viewOnly
        ? "仅观看"
        : opts?.privacy
          ? "隐私黑屏"
          : "远程桌面";
      const matchedDev = devices.find(
        (d) => d.device_id === idCheck.value || d.short_id === idCheck.value
      );
      const entry: RecentAssistConnection = {
        deviceId: idCheck.value,
        alias: matchedDev?.alias || matchedDev?.hostname || formatShortId(idCheck.value),
        assistCode: opts?.assistCode || undefined,
        lastConnectedAt: Date.now(),
      };
      setRecentConnections((prev) => {
        const next = [entry, ...prev.filter((r) => r.deviceId !== idCheck.value)].slice(0, 20);
        try {
          localStorage.setItem("qlink_recent_assist_v1", JSON.stringify(next));
        } catch {}
        return next;
      });
      showToast(`正在启动${modeLabel}...`);
      pushNotice(`已发起${modeLabel}`, `目标设备：${formatShortId(idCheck.value)}`, "info");
    } catch (e: unknown) {
      if (acquiredLease && token && localInfo?.device_id) {
        void hubControlSession(
          prefs.hubHttp,
          token,
          idCheck.value,
          "release",
          localInfo.device_id,
          localDisplayName
        ).catch(() => {});
      }
      showToast(`连接失败: ${String(e)}`);
    } finally {
      desktopLaunchInFlight.current = false;
      setTimeout(() => setConnectingId((cur) => (cur === idCheck.value ? null : cur)), 900);
    }
  };

  const saveQuickLaunches = (next: Record<string, QuickLaunchItem[]>) => {
    setQuickLaunches(next);
    localStorage.setItem("qlink_quick_launch_v1", JSON.stringify(next));
  };

  const savePartnerFavorites = (next: SavedPartnerFavorite[]) => {
    setPartnerFavorites(next);
    localStorage.setItem("qlink_partner_favorites_v1", JSON.stringify(next));
  };

  const handleRunQuickLaunch = (dev: AccountDevice, item: QuickLaunchItem) => {
    if (!dev.online) {
      showToast("目标设备当前离线");
      return;
    }
    if (item.kind === "app") {
      if (dev.device_id === localInfo?.device_id && item.param) {
        void native
          .launchLocalDesktopApp(item.param)
          .then(() => showToast(`正在启动 ${item.name}`))
          .catch((e) => showToast(String(e)));
      } else {
        void handleEnterDesktop(dev.device_id);
        showToast(`正在连接并打开 ${item.name}`);
      }
      return;
    }
    if (isSelfTarget(dev.device_id)) {
      showToast("不能远程控制本机设备");
      return;
    }
    if (item.kind === "desktop") {
      void handleEnterDesktop(dev.device_id);
    } else if (item.kind === "privacy") {
      void handleEnterDesktop(dev.device_id, { privacy: true, mute: true });
    } else if (item.kind === "view_only") {
      void handleEnterDesktop(dev.device_id, { viewOnly: true });
    } else if (item.kind === "gamepad") {
      void handleEnterDesktop(dev.device_id, { gamepad: true, mic: true });
    } else if (item.kind === "shell") {
      void native
        .launchRemoteShell(
          httpToWsUrl(prefs.hubHttp),
          dev.device_id,
          item.param || "main",
          undefined,
          buildSafeProxyUrl(prefs.proxy)
        )
        .then(() => showToast(`已打开远程终端 (${item.param || "main"})`))
        .catch((e) => showToast(String(e)));
    } else if (item.kind === "files") {
      setFileTransferDeviceId(dev.device_id);
      setRoute({ kind: "files", deviceId: dev.device_id, initialDir: item.param || undefined });
    } else if (item.kind === "forward") {
      void handleEnterDesktop(dev.device_id, {
        extraForwards: item.param ? [item.param] : [],
      });
    }
  };

  const handlePartnerInputChange = (raw: string) => {
    // Smart-paste: if user pastes full invite text, automatically split ID + assist code!
    const parsed = parseAssistInvite(raw, selfDevice?.short_id, localInfo?.device_id);
    if (parsed && raw.length > 14) {
      setPartnerId(formatShortId(parsed.deviceId));
      if (parsed.assistCode) setPartnerCode(parsed.assistCode);
      showToast("已自动识别并填入设备 ID 与验证码");
      return;
    }
    setPartnerId(raw);
  };

  const appWindow =
    typeof window !== "undefined" && "__TAURI_INTERNALS__" in window ? getCurrentWindow() : null;

  const handleCloseWindow = () => {
    void native.setCloseAction(prefs.closeAction).catch(() => {});
    if (prefs.closeAction === "minimize") {
      void native.hideToTray().then((ok) => {
        if (!ok) void appWindow?.hide().catch(() => {});
      });
    } else {
      void appWindow?.close();
    }
  };

  const handleRemoveDevice = useCallback(
    async (target: AccountDevice) => {
      try {
        await hubUnbindDevice(prefs.hubHttp, token, target.device_id);
        if (route.kind === "device" && route.deviceId === target.device_id) {
          setRoute({ kind: "all" });
        }
        setConfirmDeleteDeviceId((cur) => (cur === target.device_id ? null : cur));
        await refreshDevices(false);
        showToast("已移除设备");
      } catch (e: unknown) {
        showToast(e instanceof Error ? e.message : "移除设备失败");
      }
    },
    [prefs.hubHttp, token, route, refreshDevices, showToast]
  );

  const routeKey =
    route.kind === "device"
      ? `dev-${route.deviceId}`
      : route.kind === "files"
        ? "files"
        : route.kind === "settings"
          ? `settings-${route.tab || "general"}`
          : route.kind;

  const activeQuickItems = activeDevice ? quickLaunches[activeDevice.device_id] || [] : [];
  const totalFavorites = favoriteAccountDevices.length + partnerFavorites.length;
  const onlineRemoteCount = dropCandidates.length;

  const renderWindowControls = () => (
    <div className="win-ctrl-group">
      <button
        className="tb-icon-btn win-ctrl"
        title="最小化"
        onClick={() => void appWindow?.minimize()}
      >
        <Minus size={14} />
      </button>
      <button
        className="tb-icon-btn win-ctrl close"
        title={prefs.closeAction === "minimize" ? "最小化至系统托盘" : "关闭"}
        onClick={handleCloseWindow}
      >
        <X size={14} />
      </button>
    </div>
  );

  const renderTopUtilityControls = () => (
    <div className="titlebar-actions">
      <div className="tb-utility-pill">
        <button
          className="tb-icon-btn"
          title="刷新设备状态"
          onClick={() => void refreshDevices(true)}
        >
          <AnimatedRefreshSvg size={14} spinning={refreshing} />
        </button>

        <button
          className="tb-icon-btn"
          title={`切换为${resolvedTheme === "dark" ? "浅色" : "深色"}模式`}
          onClick={() =>
            void updatePrefs({
              theme: resolvedTheme === "dark" ? "light" : "dark",
            })
          }
        >
          {resolvedTheme === "dark" ? <Sun size={14} /> : <Moon size={14} />}
        </button>

        {/* Notification Center */}
        <div style={{ position: "relative" }}>
          <button
            className="tb-icon-btn"
            title="系统通知与活动日志"
            onClick={(e) => {
              e.stopPropagation();
              setActivePopover(activePopover === "notices" ? null : "notices");
              setUnreadNotices(0);
            }}
          >
            <Bell size={14} />
            {unreadNotices > 0 && <span className="tb-badge-dot" />}
          </button>
          {activePopover === "notices" && (
            <div className="popover-menu" style={{ width: 292 }} onClick={(e) => e.stopPropagation()}>
              <div className="popover-head">
                <span>通知与状态</span>
                <button
                  className="inline-link-btn"
                  style={{ marginLeft: 0 }}
                  onClick={() => setNotices([])}
                >
                  清空
                </button>
              </div>
              {notices.length === 0 ? (
                <div className="set-sub" style={{ padding: "16px 0", textAlign: "center" }}>
                  暂无通知记录
                </div>
              ) : (
                <div className="notice-list">
                  {notices.map((n) => (
                    <div className="notice-row" key={n.id}>
                      <span className={`notice-dot ${n.tone}`} />
                      <div style={{ minWidth: 0, flex: 1 }}>
                        <div className="inline-row" style={{ justifyContent: "space-between" }}>
                          <span style={{ fontSize: 12.5, fontWeight: 600 }}>{n.title}</span>
                          <span style={{ fontSize: 11.5, color: "var(--text-tertiary)" }}>
                            {n.time}
                          </span>
                        </div>
                        <div className="set-sub" style={{ fontSize: 12 }}>
                          {n.detail}
                        </div>
                      </div>
                    </div>
                  ))}
                </div>
              )}
            </div>
          )}
        </div>

        {/* Settings Button (matching top-right pill style) */}
        <button
          className={`tb-icon-btn ${route.kind === "settings" ? "active" : ""}`}
          title="设置"
          onClick={() => {
            setActivePopover(null);
            if (controlledExpanded) setControlledExpanded(false);
            setRoute({ kind: "settings", tab: "general" });
          }}
        >
          <Settings size={14} />
        </button>
      </div>
      <div className="tb-divider" />
      {renderWindowControls()}
    </div>
  );

  return (
    <div className="qdesk-window">
      {/* Clean Full-Bleed Windows Startup Splash (replaces old orbital loader) */}
      {bootSplashVisible ? (
        <QlinkLaunchSplash
          progress={bootProgress}
          fading={bootFading}
          variant={resolvedTheme}
          label="正在启动 Qlink"
        />
      ) : !user ? (
        <LoginView
          hubHttp={prefs.hubHttp}
          hostname={localInfo?.hostname || "Windows"}
          resolvedTheme={resolvedTheme}
          windowControls={renderWindowControls()}
          onChangeHub={(url) => void updatePrefs({ hubHttp: url })}
          onSuccess={handleAuthSuccess}
          onToast={showToast}
        />
      ) : isClientLocked && prefs.clientLockPinHash ? (
        <>
          <header className="qdesk-titlebar minimal" data-tauri-drag-region>
            <div className="titlebar-brand">
              <QlinkBrandSvg
                size={22}
                variant={resolvedTheme}
                animated={false}
              />
              <span>Qlink</span>
            </div>
            {renderWindowControls()}
          </header>

          <ClientLockScreen
            pinHash={prefs.clientLockPinHash}
            resolvedTheme={resolvedTheme}
            onUnlocked={() => setIsClientLocked(false)}
          />
        </>
      ) : (
        /* Integrated Apple macOS-style Full-Height Split Shell (920 x 680) */
        <div
          className={`qdesk-body integrated ${isLocalControlled && controlledExpanded ? "controlled-expanded-shell" : ""}`}
          onClick={() => activePopover && setActivePopover(null)}
        >
          {isLocalControlled && controlledExpanded ? (
            /* ==================== EXPANDED "本机被控中" FULL MANAGEMENT SCREEN ==================== */
            <div className="controlled-full-wrap">
              <header className="qdesk-stage-topbar controlled-full-topbar" data-tauri-drag-region>
                <div className="sidebar-brand-bar inline-brand" data-tauri-drag-region>
                  <QlinkBrandSvg size={22} variant={resolvedTheme} animated={false} />
                  <span className="sidebar-brand-title">Qlink</span>
              {appChannel === "lab" && (
                <span
                  style={{
                    marginLeft: 6,
                    fontSize: 10,
                    fontWeight: 700,
                    padding: "2px 6px",
                    borderRadius: 999,
                    background: "rgba(168,85,247,0.18)",
                    color: "#c084fc",
                    border: "1px solid rgba(168,85,247,0.38)",
                    letterSpacing: "0.02em",
                  }}
                  title="Qlink Lab 内测实验新功能版（仅本地保留，与正式版/Dev版完全隔离）"
                >
                  LAB 内测
                </span>
              )}
              {appChannel === "dev" && (
                <span
                  style={{
                    marginLeft: 6,
                    fontSize: 10,
                    fontWeight: 700,
                    padding: "2px 6px",
                    borderRadius: 999,
                    background: "rgba(56,189,248,0.16)",
                    color: "#38bdf8",
                  }}
                >
                  DEV
                </span>
              )}
                </div>
                <div className="stage-topbar-spacer" data-tauri-drag-region />
                {renderTopUtilityControls()}
              </header>

              <div className="controlled-full-scroll">
                <section className="controlled-hero-banner">
                  <button
                    type="button"
                    className="controlled-collapse-btn"
                    title="收起到侧边栏"
                    onClick={() => setControlledExpanded(false)}
                  >
                    <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2.1" strokeLinecap="round" strokeLinejoin="round">
                      <polyline points="4 14 10 14 10 20" />
                      <polyline points="20 10 14 10 14 4" />
                      <line x1="14" y1="10" x2="21" y2="3" />
                      <line x1="3" y1="21" x2="10" y2="14" />
                    </svg>
                  </button>

                  <div className="controlled-hero-watermark" aria-hidden="true">
                    <svg width="150" height="120" viewBox="0 0 150 120" fill="none">
                      <rect x="26" y="18" width="98" height="70" rx="12" stroke="rgba(255,255,255,0.22)" strokeWidth="10" />
                      <path d="M52 104H98" stroke="rgba(255,255,255,0.22)" strokeWidth="10" strokeLinecap="round" />
                      <path d="M36 52C52 52 65 39 65 23" stroke="rgba(255,255,255,0.22)" strokeWidth="9" strokeLinecap="round" />
                      <path d="M36 72C63 72 85 50 85 23" stroke="rgba(255,255,255,0.22)" strokeWidth="9" strokeLinecap="round" />
                    </svg>
                  </div>

                  <div className="controlled-hero-left">
                    <div className="controlled-hero-title-row">
                      <h1>本机被控中</h1>
                      <span className="controlled-hero-timer">
                        {formatElapsedClock(
                          Math.min(...activeIncomingControllers.map((c) => c.connected_at_ms))
                        )}
                      </span>
                    </div>
                    <p className="controlled-hero-sub">
                      当前有 {activeIncomingControllers.length} 台设备正在控制此电脑
                    </p>
                  </div>

                  <div className="controlled-hero-right">
                    <button
                      type="button"
                      className="controlled-disconnect-all-btn"
                      disabled={disconnectingIncoming}
                      onClick={() => void handleForceDisconnectIncoming()}
                    >
                      {disconnectingIncoming ? "正在断开..." : "断开所有远控"}
                    </button>
                  </div>
                </section>

                <section className="controlled-device-section">
                  <div className="controlled-section-heading">
                    {activeIncomingControllers.every((c) => c.same_account)
                      ? "本账号设备"
                      : "正在控制本机的设备"}
                  </div>
                  <div className="controlled-device-list">
                    {activeIncomingControllers.map((ctrl) => {
                      const isMobile =
                        ctrl.os_name.toLowerCase().includes("ios") ||
                        ctrl.os_name.toLowerCase().includes("iphone") ||
                        ctrl.os_name.toLowerCase().includes("ipad") ||
                        ctrl.os_name.toLowerCase().includes("android");
                      return (
                        <div key={ctrl.viewer_device_id} className="controlled-device-card">
                          <div className="controlled-device-card-left">
                            <div className="controlled-device-icon">
                              {isMobile ? (
                                <svg width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.9" strokeLinecap="round" strokeLinejoin="round">
                                  <rect x="6" y="2.5" width="12" height="19" rx="2.8" />
                                  <line x1="11" y1="18" x2="13" y2="18" />
                                </svg>
                              ) : (
                                <Monitor size={23} />
                              )}
                            </div>
                            <div className="controlled-device-meta">
                              <div className="controlled-device-name">{ctrl.name}</div>
                              <div className="controlled-device-sub">
                                <span className="controlled-mode-tag">
                                  {ctrl.same_account ? "远程控制" : "远程协助"}
                                </span>
                                <span className="controlled-duration-text">
                                  连接时长 {formatElapsedClock(ctrl.connected_at_ms)}
                                </span>
                              </div>
                            </div>
                          </div>
                          <button
                            type="button"
                            className="controlled-disconnect-one-btn"
                            disabled={disconnectingIncoming}
                            onClick={() => void handleForceDisconnectIncoming(ctrl.viewer_device_id)}
                          >
                            断开远控
                          </button>
                        </div>
                      );
                    })}
                  </div>
                </section>
              </div>
            </div>
          ) : (
            <>
          {/* Left Full-Height Translucent Sidebar */}
          <aside className="uu-sidebar">
            <div className="sidebar-brand-bar" data-tauri-drag-region>
              <QlinkBrandSvg
                size={36}
                variant={resolvedTheme}
                animated={false}
                className="sidebar-brand-logo"
              />
              <span className="sidebar-brand-title">Qlink</span>
              {appChannel === "lab" && (
                <span
                  style={{
                    marginLeft: 6,
                    fontSize: 10,
                    fontWeight: 700,
                    padding: "2px 6px",
                    borderRadius: 999,
                    background: "rgba(168,85,247,0.18)",
                    color: "#c084fc",
                    border: "1px solid rgba(168,85,247,0.38)",
                    letterSpacing: "0.02em",
                  }}
                  title="Qlink Lab 内测实验新功能版（仅本地保留，与正式版/Dev版完全隔离）"
                >
                  LAB 内测
                </span>
              )}
              {appChannel === "dev" && (
                <span
                  style={{
                    marginLeft: 6,
                    fontSize: 10,
                    fontWeight: 700,
                    padding: "2px 6px",
                    borderRadius: 999,
                    background: "rgba(56,189,248,0.16)",
                    color: "#38bdf8",
                  }}
                >
                  DEV
                </span>
              )}
            </div>

            {isLocalControlled && (
              <button
                type="button"
                className="controlled-sidebar-card"
                onClick={() => setControlledExpanded(true)}
                title="点击展开查看被控详情并可断开远控"
              >
                <span className="controlled-sidebar-expand" aria-hidden="true">
                  <svg width="13" height="13" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2.2" strokeLinecap="round" strokeLinejoin="round">
                    <polyline points="15 3 21 3 21 9" />
                    <line x1="10" y1="14" x2="21" y2="3" />
                  </svg>
                </span>
                <div className="controlled-sidebar-watermark" aria-hidden="true">
                  <svg width="64" height="52" viewBox="0 0 64 52" fill="none">
                    <rect x="10" y="6" width="46" height="34" rx="6" stroke="rgba(255,255,255,0.22)" strokeWidth="4.5" />
                    <path d="M14 26C24 26 32 18 32 8" stroke="rgba(255,255,255,0.22)" strokeWidth="4" strokeLinecap="round" />
                  </svg>
                </div>
                <div className="controlled-sidebar-title">本机被控中</div>
                <div className="controlled-sidebar-sub">
                  当前有 {activeIncomingControllers.length} 台设备正在控制此电脑
                </div>
              </button>
            )}

            <div className="sidebar-scroll">
              {/* Group: 我的设备 */}
              <div className="uu-group">
                <button className="uu-group-header" onClick={() => setMyDevOpen((v) => !v)}>
                  <span className="uu-group-title">
                    <Monitor size={13.5} />
                    我的设备
                  </span>
                  <AnimatedChevronSvg open={myDevOpen} size={11.5} />
                </button>
                <div className={`accordion-wrap ${myDevOpen ? "open" : ""}`}>
                  <div className="accordion-inner">
                    {onlineRemoteControllable.map((d) => {
                      const isActive = route.kind === "device" && route.deviceId === d.device_id;
                      const busyOther = isControlledByOther(d);
                      return (
                        <button
                          key={d.device_id}
                          className={`uu-nav-item ${isActive ? "active" : ""}`}
                          onClick={() => setRoute({ kind: "device", deviceId: d.device_id })}
                        >
                          <OsTileIcon osName={d.os_name} online={d.online} size={22} />
                          <span className="uu-nav-label">{d.alias || d.hostname}</span>
                          {busyOther ? (
                            <span className="nav-busy-pill">被控中</span>
                          ) : (
                            <AnimatedPulseDot online size={6} />
                          )}
                        </button>
                      );
                    })}
                    {offlineRemoteControllable.length > 0 && (
                      <>
                        <button
                          className="uu-sub-toggle"
                          onClick={() => setSidebarOfflineOpen((v) => !v)}
                        >
                          <span className="uu-sub-dot offline" />
                          <span>离线设备 {offlineRemoteControllable.length}</span>
                          <AnimatedChevronSvg open={sidebarOfflineOpen} size={10.5} />
                        </button>
                        {sidebarOfflineOpen &&
                          offlineRemoteControllable.map((d) => {
                            const isActive = route.kind === "device" && route.deviceId === d.device_id;
                            return (
                              <button
                                key={d.device_id}
                                className={`uu-nav-item offline-item ${isActive ? "active" : ""}`}
                                onClick={() => setRoute({ kind: "device", deviceId: d.device_id })}
                              >
                                <OsTileIcon osName={d.os_name} online={false} size={22} />
                                <span className="uu-nav-label">{d.alias || d.hostname}</span>
                              </button>
                            );
                          })}
                      </>
                    )}
                    <button
                      className={`uu-nav-item ${route.kind === "all" ? "active" : ""}`}
                      onClick={() => setRoute({ kind: "all" })}
                    >
                      <span className="nav-icon-pill accent">
                        <LayoutGrid size={12.5} />
                      </span>
                      <span className="uu-nav-label">全部设备</span>
                    </button>
                  </div>
                </div>
              </div>

              {/* Dedicated Standalone Section: 文件传输 */}
              <div className="uu-group">
                <div className="uu-section-caption">文件与传输</div>
                <button
                  className={`uu-nav-item standalone ${route.kind === "files" ? "active" : ""}`}
                  onClick={() => setRoute({ kind: "files", deviceId: fileTransferDeviceId || undefined })}
                >
                  <span className="nav-icon-pill indigo">
                    <FolderSync size={13} />
                  </span>
                  <span className="uu-nav-label">文件传输</span>
                  {onlineRemoteCount > 0 && (
                    <span className="nav-count-pill">{onlineRemoteCount}</span>
                  )}
                </button>
              </div>

              {/* Group: 远程协助 */}
              <div className="uu-group">
                <button className="uu-group-header" onClick={() => setAssistOpen((v) => !v)}>
                  <span className="uu-group-title">
                    <Globe size={13.5} />
                    远程协助
                  </span>
                  <AnimatedChevronSvg open={assistOpen} size={11.5} />
                </button>
                <div className={`accordion-wrap ${assistOpen ? "open" : ""}`}>
                  <div className="accordion-inner">
                    <button
                      className={`uu-nav-item ${route.kind === "assist" ? "active" : ""}`}
                      onClick={() => setRoute({ kind: "assist" })}
                    >
                      <span className="nav-icon-pill teal">
                        <Link2 size={12.5} />
                      </span>
                      <span className="uu-nav-label">开始协助</span>
                    </button>
                    <button
                      className={`uu-nav-item ${route.kind === "favorites" ? "active" : ""}`}
                      onClick={() => setRoute({ kind: "favorites" })}
                    >
                      <span className="nav-icon-pill amber">
                        <Bookmark size={12.5} />
                      </span>
                      <span className="uu-nav-label">收藏设备</span>
                      {totalFavorites > 0 && <span className="nav-count-pill">{totalFavorites}</span>}
                    </button>
                  </div>
                </div>
              </div>
            </div>

            {/* Pinned Bottom-Left Account Card + Upward Popover */}
            <div className="uu-sidebar-bottom">
              {activePopover === "user" && (
                <div
                  className="popover-menu sidebar-account-popover"
                  onClick={(e) => e.stopPropagation()}
                >
                  <button
                    className="popover-action-btn"
                    onClick={() => {
                      setActivePopover(null);
                      setShowProfileModal(true);
                    }}
                  >
                    <Pencil size={13} /> 编辑个人信息
                  </button>
                  <button
                    className="popover-action-btn"
                    onClick={() => {
                      setActivePopover(null);
                      setRoute({ kind: "account-security" });
                    }}
                  >
                    <ShieldCheck size={13} /> 账号与安全
                  </button>
                  <div className="popover-divider" />
                  <button
                    className="btn btn-danger btn-sm"
                    style={{ width: "100%" }}
                    onClick={() => {
                      setActivePopover(null);
                      void handleLogout();
                    }}
                  >
                    <LogOut size={13} /> 退出登录
                  </button>
                </div>
              )}
              <button
                type="button"
                className={`uu-account-card ${
                  activePopover === "user" || route.kind === "account-security" ? "active" : ""
                }`}
                title={user.display_name || user.username}
                onClick={(e) => {
                  e.stopPropagation();
                  setActivePopover(activePopover === "user" ? null : "user");
                }}
              >
                <span className="uu-account-avatar" aria-hidden="true">
                  {user.avatar ||
                    (user.display_name || user.username || "Q").slice(0, 1).toUpperCase()}
                </span>
                <span className="uu-account-meta">
                  <span className="uu-account-name">{user.display_name || user.username}</span>
                  <span className="uu-account-email">{user.email || user.username}</span>
                </span>
              </button>
            </div>
          </aside>

          {/* Right Integrated Workspace Column */}
          <div className="qdesk-main-col">
            <header className="qdesk-stage-topbar" data-tauri-drag-region>
              <div className="stage-topbar-spacer" data-tauri-drag-region />
              {renderTopUtilityControls()}
            </header>

            <main className="uu-stage">
              <div className="stage-anim" key={routeKey}>
                {/* ==================== VIEW: DEVICE DETAIL ==================== */}
                {route.kind === "device" && activeDevice ? (
                  <div>
                    <div className="stage-title-row">
                      <div className="inline-row" style={{ gap: 9 }}>
                        {isControlledByOther(activeDevice) ? (
                          <span className="status-badge busy">
                            <span className="dot-busy" />
                            被控中
                          </span>
                        ) : (
                          <span className={`status-badge ${activeDevice.online ? "online" : ""}`}>
                            <AnimatedPulseDot online={activeDevice.online} size={6} />
                            {activeDevice.online ? "在线" : "离线"}
                          </span>
                        )}
                        <h1>{activeDevice.alias || activeDevice.hostname}</h1>
                        {activeDevice.device_id === localInfo?.device_id && (
                          <span className="tag-self">本机</span>
                        )}
                      </div>
                      <div className="inline-row" style={{ gap: 6 }}>
                        <button
                          className="pill-icon-btn"
                          title="编辑设备信息"
                          onClick={() => setEditDevice(activeDevice)}
                        >
                          <MoreHorizontal size={15} />
                        </button>
                        <button
                          className="pill-icon-btn"
                          title={activeDevice.is_favorite ? "取消收藏" : "收藏此设备"}
                          onClick={async () => {
                            try {
                              await hubUpdateDevice(prefs.hubHttp, token, activeDevice.device_id, {
                                is_favorite: !activeDevice.is_favorite,
                              });
                              await refreshDevices(false);
                              showToast(activeDevice.is_favorite ? "已取消收藏" : "已加入收藏设备");
                            } catch (e: unknown) {
                              showToast(e instanceof Error ? e.message : "收藏操作失败");
                            }
                          }}
                        >
                          <AnimatedStarSvg filled={activeDevice.is_favorite} size={15} />
                        </button>
                      </div>
                    </div>

                    {/* Hero Wallpaper (Full 16:9 Uncropped Apple Display) + Capsule Action Dock */}
                    <div className="hero-device-card">
                      {(() => {
                        const isSelfDev = activeDevice.device_id === localInfo?.device_id;
                        const wallpaper = sanitizeWallpaperSrc(
                          activeDevice.wallpaper_b64 ||
                            (isSelfDev ? localProfile?.wallpaper_b64 : undefined)
                        );
                        const hw =
                          activeDevice.hardware ||
                          (isSelfDev && localProfile ? localProfile : undefined);
                        const isLaunching = connectingId === activeDevice.device_id;
                        const busyOther = isControlledByOther(activeDevice);
                        const isNudging = nudgingId === activeDevice.device_id;
                        return (
                          <div
                            className={`hero-wallpaper ${activeDevice.online ? "" : "offline"} ${isSelfDev ? "is-self-device" : ""}`}
                            onClick={() => {
                              if (isSelfDev) {
                                if (isLocalControlled) setControlledExpanded(true);
                                else showToast("本机设备不支持自己控制自己");
                                return;
                              }
                              if (activeDevice.online && !busyOther && !isLaunching) {
                                void handleEnterDesktop(activeDevice.device_id);
                              }
                            }}
                          >
                            {wallpaper && (
                              <>
                                <img
                                  src={wallpaper}
                                  alt=""
                                  className="hero-wallpaper-ambient"
                                  draggable={false}
                                />
                                <img
                                  src={wallpaper}
                                  alt=""
                                  className="hero-wallpaper-img"
                                  draggable={false}
                                />
                                <div className="hero-wallpaper-scrim" />
                              </>
                            )}

                            {isSelfDev ? (
                              isLocalControlled ? (
                                <button
                                  className="enter-desktop-cta"
                                  onClick={(e) => {
                                    e.stopPropagation();
                                    setControlledExpanded(true);
                                  }}
                                >
                                  <Monitor size={13} />
                                  <span>本机被控中 · 查看并管理</span>
                                  <ChevronRight size={14} />
                                </button>
                              ) : (
                                <span className="enter-desktop-cta busy-label">
                                  <Monitor size={13} />
                                  <span>本机设备 · 不支持自己控制自己</span>
                                </span>
                              )
                            ) : busyOther ? (
                              <div className="hero-busy-group" onClick={(e) => e.stopPropagation()}>
                                <span className="enter-desktop-cta busy-label">
                                  <span className="dot-busy" />
                                  <span>
                                    正在被「{activeDevice.controlled_by_name || "另一台设备"}」控制
                                  </span>
                                </span>
                                <button
                                  className="enter-desktop-cta nudge-btn"
                                  disabled={isNudging}
                                  onClick={() => void handleNudgeController(activeDevice)}
                                >
                                  <Bell size={13} />
                                  <span>{isNudging ? "已发送提醒" : "提醒对方"}</span>
                                </button>
                                <button
                                  className="enter-desktop-cta"
                                  style={{ background: "#dc2626" }}
                                  disabled={isLaunching}
                                  onClick={() => {
                                    const holder = activeDevice.controlled_by_name || "另一台设备";
                                    const label = activeDevice.alias || activeDevice.hostname || activeDevice.device_id;
                                    if (window.confirm(`「${holder}」正在控制「${label}」，确定强制接管并断开对方连接吗？`)) {
                                      void handleEnterDesktop(activeDevice.device_id, { forceTakeover: true });
                                    }
                                  }}
                                >
                                  <span>强制接管</span>
                                </button>
                              </div>
                            ) : activeDevice.online ? (
                              <button
                                className="enter-desktop-cta"
                                disabled={isLaunching}
                                onClick={(e) => {
                                  e.stopPropagation();
                                  void handleEnterDesktop(activeDevice.device_id);
                                }}
                              >
                                {isLaunching ? (
                                  <ArcSpinnerSvg size={15} color="#ffffff" />
                                ) : (
                                  <Play size={13} />
                                )}
                                <span>{isLaunching ? "正在连接" : "进入桌面"}</span>
                                {!isLaunching && <ChevronRight size={14} />}
                              </button>
                            ) : activeDevice.mac_address ? (
                              <button
                                className="enter-desktop-cta"
                                onClick={(e) => {
                                  e.stopPropagation();
                                  void handleSendWol(activeDevice);
                                }}
                              >
                                <Power size={14} /> 远程开机 (WoL)
                              </button>
                            ) : (
                              <button className="enter-desktop-cta" disabled>
                                设备离线
                              </button>
                            )}

                            {hw?.screen && (
                              <div className="hero-wallpaper-meta">
                                <Monitor size={12} />
                                <span>{hw.screen}</span>
                              </div>
                            )}
                          </div>
                        );
                      })()}

                      <div className="hero-action-strip">
                        <button
                          className="hero-action-btn"
                          disabled={!activeDevice.online || activeDevice.device_id === localInfo?.device_id}
                          title={activeDevice.device_id === localInfo?.device_id ? "本机设备不支持自控" : undefined}
                          onClick={() => {
                            setFileTransferDeviceId(activeDevice.device_id);
                            setRoute({ kind: "files", deviceId: activeDevice.device_id });
                          }}
                        >
                          <FolderOpen size={14.5} />
                          <span>文件传输</span>
                        </button>
                        <button
                          className="hero-action-btn"
                          disabled={!activeDevice.online || activeDevice.device_id === localInfo?.device_id}
                          title={activeDevice.device_id === localInfo?.device_id ? "本机设备不支持自控" : undefined}
                          onClick={() =>
                            void handleEnterDesktop(activeDevice.device_id, {
                              viewOnly: true,
                            })
                          }
                        >
                          <Eye size={14.5} />
                          <span>仅观看</span>
                        </button>
                        <button
                          className="hero-action-btn"
                          disabled={!activeDevice.online || activeDevice.device_id === localInfo?.device_id}
                          title={activeDevice.device_id === localInfo?.device_id ? "本机设备不支持自控" : undefined}
                          onClick={() =>
                            void native
                              .launchRemoteShell(
                                httpToWsUrl(prefs.hubHttp),
                                activeDevice.device_id,
                                "main",
                                undefined,
                                buildSafeProxyUrl(prefs.proxy)
                              )
                              .then(() => showToast("已打开远程终端"))
                              .catch((e) => showToast(String(e)))
                          }
                        >
                          <Terminal size={14.5} />
                          <span>终端</span>
                        </button>
                        <button
                          className={`hero-action-btn ${forwardSpecs.length > 0 ? "has-badge" : ""}`}
                          disabled={activeDevice.device_id === localInfo?.device_id}
                          onClick={() => setShowForwardsModal(true)}
                        >
                          <Network size={14.5} />
                          <span>端口映射</span>
                          {forwardSpecs.length > 0 && (
                            <span className="hero-mini-badge">{forwardSpecs.length}</span>
                          )}
                        </button>
                        <button
                          className={`hero-action-btn more-cta ${showMoreToolsModal ? "active" : ""}`}
                          disabled={activeDevice.device_id === localInfo?.device_id}
                          title={activeDevice.device_id === localInfo?.device_id ? "本机设备不支持自控" : "展开更多远控功能"}
                          onClick={() => setShowMoreToolsModal(true)}
                        >
                          <Sparkles size={14.5} />
                          <span>更多功能</span>
                        </button>
                      </div>
                    </div>

                    {/* Quick Launch Section (Always visible, never collapsed) */}
                    <div className="section-label" style={{ marginTop: 14 }}>
                      快速启动
                    </div>
                    {activeQuickItems.length === 0 ? (
                      <button
                        type="button"
                        className="quick-launch-empty"
                        onClick={() => setShowQuickLaunchModal(true)}
                      >
                        <span className="quick-launch-plus">
                          <Plus size={17} />
                        </span>
                        <span>添加快捷启动项</span>
                      </button>
                    ) : (
                      <div className="quick-launch-grid">
                        {activeQuickItems.map((item) => (
                          <div
                            key={item.id}
                            className="quick-launch-tile"
                            onClick={() => handleRunQuickLaunch(activeDevice, item)}
                          >
                            <span className="ql-tile-icon">
                              {item.kind === "app" && item.icon ? (
                                <img
                                  src={item.icon}
                                  alt=""
                                  style={{ width: 20, height: 20, borderRadius: 5, objectFit: "contain" }}
                                />
                              ) : item.kind === "app" ? (
                                <Monitor size={15} />
                              ) : item.kind === "privacy" ? (
                                <EyeOff size={15} />
                              ) : item.kind === "view_only" ? (
                                <Eye size={15} />
                              ) : item.kind === "gamepad" ? (
                                <Gamepad2 size={15} />
                              ) : item.kind === "shell" ? (
                                <Terminal size={15} />
                              ) : item.kind === "files" ? (
                                <FolderOpen size={15} />
                              ) : item.kind === "forward" ? (
                                <Network size={15} />
                              ) : (
                                <Play size={15} />
                              )}
                            </span>
                            <div className="ql-tile-meta">
                              <div className="ql-tile-name">{item.name}</div>
                              {item.param && <div className="ql-tile-sub mono">{item.param}</div>}
                            </div>
                            <button
                              className="ql-tile-del"
                              title="删除快捷项"
                              onClick={(e) => {
                                e.stopPropagation();
                                const next = {
                                  ...quickLaunches,
                                  [activeDevice.device_id]: activeQuickItems.filter(
                                    (x) => x.id !== item.id
                                  ),
                                };
                                saveQuickLaunches(next);
                              }}
                            >
                              <X size={11} />
                            </button>
                          </div>
                        ))}
                        <button
                          type="button"
                          className="quick-launch-add-tile"
                          onClick={() => setShowQuickLaunchModal(true)}
                        >
                          <Plus size={14} /> 添加
                        </button>
                      </div>
                    )}

                    {/* Compact Hardware Specs Card (Always visible) */}
                    {(() => {
                      const isSelfDev = activeDevice.device_id === localInfo?.device_id;
                      const hw =
                        activeDevice.hardware ||
                        (isSelfDev && localProfile ? localProfile : undefined);
                      return (
                        <div className="hw-spec-card" style={{ marginTop: 12 }}>
                          <div className="hw-spec-head">
                            <span className="hw-spec-title">设备配置</span>
                            <span
                              className="hw-spec-id"
                              title="点击复制设备编号"
                              onClick={() => {
                                void navigator.clipboard.writeText(activeDevice.short_id);
                                showToast("已复制设备编号");
                              }}
                            >
                              ID {formatShortId(activeDevice.short_id)}
                            </span>
                          </div>
                          <div className="hw-spec-grid">
                            <div className="hw-spec-cell" title={hw?.cpu || "—"}>
                              <div className="hw-spec-label">处理器</div>
                              <div className="hw-spec-val">{hw?.cpu || "等待上报"}</div>
                            </div>
                            <div className="hw-spec-cell" title={hw?.gpu || "—"}>
                              <div className="hw-spec-label">显卡</div>
                              <div className="hw-spec-val">{hw?.gpu || "等待上报"}</div>
                            </div>
                            <div className="hw-spec-cell">
                              <div className="hw-spec-label">内存</div>
                              <div className="hw-spec-val">
                                {hw?.ram_gb ? `${hw.ram_gb} GB` : "—"}
                              </div>
                            </div>
                            <div className="hw-spec-cell" title={hw?.screen || "—"}>
                              <div className="hw-spec-label">显示器</div>
                              <div className="hw-spec-val">{hw?.screen || "—"}</div>
                            </div>
                            <div className="hw-spec-cell" title={hw?.os_version || activeDevice.os_name}>
                              <div className="hw-spec-label">系统</div>
                              <div className="hw-spec-val">
                                {hw?.os_version || activeDevice.os_name}
                              </div>
                            </div>
                            <div className="hw-spec-cell" title={hw?.lan_ip || "—"}>
                              <div className="hw-spec-label">局域网</div>
                              <div className="hw-spec-val">{hw?.lan_ip || "—"}</div>
                            </div>
                          </div>
                        </div>
                      );
                    })()}
                  </div>
                ) : route.kind === "files" ? (
                  /* ==================== VIEW: DEDICATED SIDEBAR FILE TRANSFER ==================== */
                  <Suspense fallback={<div className="empty-state" role="status">正在加载…</div>}>
                    <FileTransferView
                      devices={devices}
                      localDeviceId={localInfo?.device_id}
                      authToken={token}
                      selectedDeviceId={route.deviceId || fileTransferDeviceId}
                      onSelectDevice={(id) => {
                        setFileTransferDeviceId(id);
                        setRoute(current => current.kind === "files" && current.deviceId !== id
                          ? { kind: "files", deviceId: id }
                          : current);
                      }}
                      initialRemoteDir={route.initialDir}
                      prefs={prefs}
                      dropHover={dropHover}
                      pendingDrop={pendingDrop}
                      onConsumePendingDrops={() => setPendingDrop(null)}
                      onToast={showToast}
                      onPushNotice={pushNotice}
                    />
                  </Suspense>
                ) : route.kind === "all" ? (
                  /* ==================== VIEW: ALL DEVICES ==================== */
                  <div>
                    <div className="stage-title-row">
                      <h1>全部设备</h1>
                      {devices.length > 3 && (
                        <div className="search-pill">
                          <Search size={13} color="var(--text-tertiary)" />
                          <input
                            value={deviceQuery}
                            onChange={(e) => setDeviceQuery(e.target.value)}
                            placeholder="搜索设备..."
                          />
                          {deviceQuery && (
                            <button
                              className="search-clear"
                              onClick={() => setDeviceQuery("")}
                              aria-label="清空搜索"
                            >
                              <X size={12} />
                            </button>
                          )}
                        </div>
                      )}
                    </div>

                    {(() => {
                      const renderPcRow = (d: AccountDevice) => {
                        const isSelf = d.device_id === localInfo?.device_id;
                        const busyOther = !isSelf && isControlledByOther(d);
                        const isNudging = nudgingId === d.device_id;
                        const effOnline = d.online || isSelf;
                        return (
                          <div
                            key={d.device_id}
                            className={`all-dev-row ${effOnline ? "" : "is-offline"}`}
                            onClick={() => setRoute({ kind: "device", deviceId: d.device_id })}
                          >
                            <OsTileIcon osName={d.os_name} online={effOnline} size={36} />
                            <div className="all-dev-main">
                              <div className="inline-row" style={{ gap: 8 }}>
                                <span className="all-dev-name">{d.alias || d.hostname}</span>
                                {isSelf && <span className="tag-self">本机</span>}
                                {!isSelf &&
                                  (busyOther ? (
                                    <span className="status-badge busy">
                                      <span className="dot-busy" />
                                      被控中
                                    </span>
                                  ) : (
                                    <span className={`status-badge ${effOnline ? "online" : ""}`}>
                                      <AnimatedPulseDot online={effOnline} size={5} />
                                      {effOnline ? "在线" : "离线"}
                                    </span>
                                  ))}
                              </div>
                            </div>
                            <div className="all-dev-actions">
                              {busyOther && (
                                <button
                                  className="btn btn-sm btn-nudge"
                                  disabled={isNudging}
                                  onClick={(e) => {
                                    e.stopPropagation();
                                    void handleNudgeController(d);
                                  }}
                                >
                                  <Bell size={12} />
                                  {isNudging ? "已提醒" : "提醒对方"}
                                </button>
                              )}
                              <button
                                className="tb-icon-btn"
                                title="查看设备配置信息"
                                onClick={(e) => {
                                  e.stopPropagation();
                                  setInspectDevice(d);
                                }}
                              >
                                <Info size={16} />
                              </button>
                              {!isSelf && (
                                <ChevronRight size={16} color="var(--text-tertiary)" />
                              )}
                            </div>
                          </div>
                        );
                      };

                      const renderMobileRow = (d: AccountDevice) => {
                        const summary = [d.hardware?.os_version || d.os_name, d.hardware?.gpu]
                          .filter(Boolean)
                          .join(" · ");
                        const confirmingDel = confirmDeleteDeviceId === d.device_id;
                        return (
                          <div
                            key={d.device_id}
                            className={`all-dev-row ${d.online ? "" : "is-offline"}`}
                            style={{ cursor: "default" }}
                          >
                            <OsTileIcon osName={d.os_name} online={d.online} size={36} />
                            <div className="all-dev-main">
                              <div className="inline-row" style={{ gap: 8 }}>
                                <span className="all-dev-name">{d.alias || d.hostname}</span>
                                <span className={`status-badge ${d.online ? "online" : ""}`}>
                                  <AnimatedPulseDot online={d.online} size={5} />
                                  {d.online ? "在线" : "离线"}
                                </span>
                              </div>
                              {summary && (
                                <div className="set-sub" style={{ marginTop: 2 }}>
                                  {summary}
                                </div>
                              )}
                            </div>
                            <div className="all-dev-actions">
                              {confirmingDel ? (
                                <>
                                  <button
                                    className="btn btn-danger btn-sm"
                                    onClick={() => void handleRemoveDevice(d)}
                                  >
                                    确认移除
                                  </button>
                                  <button
                                    className="btn btn-sm"
                                    onClick={() => setConfirmDeleteDeviceId(null)}
                                  >
                                    取消
                                  </button>
                                </>
                              ) : (
                                <>
                                  <button
                                    className="btn btn-sm"
                                    disabled={!d.online}
                                    title={d.online ? "与该手机双向传输文件" : "设备当前离线"}
                                    onClick={() => {
                                      setFileTransferDeviceId(d.device_id);
                                      setRoute({ kind: "files", deviceId: d.device_id });
                                    }}
                                  >
                                    <FolderOpen size={12.5} />
                                    <span>文件传输</span>
                                  </button>
                                  <button
                                    className="tb-icon-btn"
                                    title="查看设备信息"
                                    onClick={() => setInspectDevice(d)}
                                  >
                                    <Info size={16} />
                                  </button>
                                  <button
                                    className="tb-icon-btn"
                                    title="编辑设备备注"
                                    onClick={() => setEditDevice(d)}
                                  >
                                    <Pencil size={15} />
                                  </button>
                                  <button
                                    className="tb-icon-btn"
                                    title="移除设备"
                                    onClick={() => setConfirmDeleteDeviceId(d.device_id)}
                                  >
                                    <Trash2 size={15} />
                                  </button>
                                </>
                              )}
                            </div>
                          </div>
                        );
                      };

                      return (
                        <>
                          {/* Online Devices (expanded by default) */}
                          <button
                            className="dev-section-toggle"
                            onClick={() => setOnlineGroupOpen((v) => !v)}
                          >
                            <span className="dev-sec-dot online" />
                            <span>在线设备 {onlineDevices.length}</span>
                            <span className="dev-sec-action">
                              <span>{onlineGroupOpen ? "收起" : "展开"}</span>
                              <ChevronDown
                                size={14}
                                style={{
                                  transform: onlineGroupOpen ? "rotate(0deg)" : "rotate(-90deg)",
                                  transition: "transform 0.2s",
                                }}
                              />
                            </span>
                          </button>

                          {onlineGroupOpen &&
                            (!devicesLoaded ? (
                              <DeviceSkeletonRows count={2} />
                            ) : onlineDevices.length === 0 ? (
                              <div className="set-card empty-state" style={{ padding: "24px 16px" }}>
                                <span>{normalizedQuery ? "未找到匹配的在线设备" : "暂无在线设备"}</span>
                              </div>
                            ) : (
                              <>
                                {onlinePcDevices.length > 0 && onlineMobileDevices.length > 0 && (
                                  <div className="dev-sub-label">电脑 · {onlinePcDevices.length}</div>
                                )}
                                {onlinePcDevices.map(renderPcRow)}
                                {onlineMobileDevices.length > 0 && (
                                  <>
                                    {onlinePcDevices.length > 0 && (
                                      <div className="dev-sub-label" style={{ marginTop: 12 }}>
                                        手机/平板 · {onlineMobileDevices.length}
                                      </div>
                                    )}
                                    {onlineMobileDevices.map(renderMobileRow)}
                                  </>
                                )}
                              </>
                            ))}

                          {/* Offline Devices (auto-collapsed by default, auto-expands on search) */}
                          {offlineDevices.length > 0 && (
                            <>
                              <button
                                className="dev-section-toggle offline"
                                style={{ marginTop: 18 }}
                                onClick={() => {
                                  if (normalizedQuery.length === 0) {
                                    setOfflineGroupOpen((v) => !v);
                                  }
                                }}
                              >
                                <span className="dev-sec-dot offline" />
                                <span>离线设备 {offlineDevices.length}</span>
                                <span className="dev-sec-action">
                                  <span>{normalizedQuery.length > 0 ? "搜索展开" : effectiveOfflineOpen ? "收起" : "展开"}</span>
                                  <ChevronDown
                                    size={14}
                                    style={{
                                      transform: effectiveOfflineOpen ? "rotate(0deg)" : "rotate(-90deg)",
                                      transition: "transform 0.2s",
                                    }}
                                  />
                                </span>
                              </button>

                              {effectiveOfflineOpen && (
                                <>
                                  {offlinePcDevices.length > 0 && offlineMobileDevices.length > 0 && (
                                    <div className="dev-sub-label">电脑 · {offlinePcDevices.length}</div>
                                  )}
                                  {offlinePcDevices.map(renderPcRow)}
                                  {offlineMobileDevices.length > 0 && (
                                    <>
                                      {offlinePcDevices.length > 0 && (
                                        <div className="dev-sub-label" style={{ marginTop: 12 }}>
                                          手机/平板 · {offlineMobileDevices.length}
                                        </div>
                                      )}
                                      {offlineMobileDevices.map(renderMobileRow)}
                                    </>
                                  )}
                                </>
                              )}
                            </>
                          )}
                        </>
                      );
                    })()}
                </div>
              ) : route.kind === "assist" ? (
                /* ==================== VIEW: REMOTE ASSIST (Screenshot 3) ==================== */
                <div>
                  <div className="stage-title-row">
                    <h1>远程协助</h1>
                  </div>

                  {/* Card 1: 本设备 */}
                  <div className="assist-card">
                    <div className="assist-card-head">
                      <span className="assist-card-title">本设备</span>
                      <div className="inline-row" style={{ gap: 10 }}>
                        <span style={{ fontSize: 13.5, color: "var(--text-secondary)" }}>
                          允许他人远程协助
                        </span>
                        <button
                          className={`switch ${localInfo?.host_running && prefs.allowRemoteAssist ? "on" : ""}`}
                          onClick={async () => {
                            if (!localInfo?.host_running) {
                              await updatePrefs({ allowRemoteAssist: true });
                              await toggleAllowHost();
                            } else {
                              const next = !prefs.allowRemoteAssist;
                              await updatePrefs({ allowRemoteAssist: next }, true);
                              showToast(next ? "已允许他人远程协助" : "已暂停他人远程协助");
                            }
                          }}
                        />
                      </div>
                    </div>

                    <div className="assist-self-grid">
                      <div>
                        <div className="assist-field-label">本设备ID</div>
                        <div
                          className="assist-id-display"
                          title="点击复制设备 ID"
                          onClick={() => {
                            const idRaw = selfDevice?.short_id || localInfo?.device_id || "";
                            void navigator.clipboard.writeText(formatShortId(idRaw));
                            showToast("已复制本机设备 ID");
                          }}
                        >
                          {selfDevice
                            ? formatShortId(selfDevice.short_id)
                            : localInfo?.device_id.slice(0, 12) || "..."}
                        </div>
                      </div>

                      <div>
                        <div className="assist-field-label inline-row" style={{ gap: 6 }}>
                          <span>验证方式：</span>
                          <select
                            className="assist-inline-select"
                            value={prefs.assistAuthMode}
                            onChange={async (e) => {
                              const mode = e.target.value as AssistAuthMode;
                              if (mode === "custom_fixed") {
                                if (prefs.customAssistCode) {
                                  await native.setAssistCode(prefs.customAssistCode).catch(() => {});
                                  await refreshLocalInfo();
                                  await updatePrefs({ assistAuthMode: mode }, true);
                                  showToast("已切换至自定义固定安全码");
                                } else {
                                  setRoute({ kind: "account-security" });
                                  showToast("请先配置固定安全码");
                                }
                              } else {
                                await native.refreshAssistCode().catch(() => {});
                                await refreshLocalInfo();
                                await updatePrefs({ assistAuthMode: mode }, true);
                                showToast("已切换为临时验证码");
                              }
                            }}
                          >
                            <option value="temp_only">临时验证码</option>
                            <option value="custom_fixed">使用固定安全码</option>
                          </select>
                        </div>

                        <div className="assist-action-row">
                          <span className="assist-code-display">
                            {showAssistCode ? localInfo?.assist_code || "---" : "••••••"}
                          </span>
                          <div className="inline-row" style={{ gap: 6 }}>
                            <button
                              className="tb-icon-btn"
                              title={showAssistCode ? "隐藏验证码" : "显示验证码"}
                              onClick={() => setShowAssistCode((v) => !v)}
                            >
                              {showAssistCode ? <Eye size={15} /> : <EyeOff size={15} />}
                            </button>
                            <button
                              className="tb-icon-btn"
                              title="刷新验证码"
                              onClick={async () => {
                                await native.refreshAssistCode();
                                await refreshLocalInfo();
                                await applyHostPrefs(prefs);
                                showToast("已刷新临时验证码");
                              }}
                            >
                              <RefreshCw size={14} />
                            </button>
                            <button
                              className="tb-icon-btn"
                              title="账号与安全设置"
                              onClick={() => setRoute({ kind: "account-security" })}
                            >
                              <Settings size={14} />
                            </button>
                          </div>
                          <button
                            className="btn btn-sm"
                            style={{ padding: "0 14px", whiteSpace: "nowrap", flexShrink: 0 }}
                            onClick={() => {
                              const idStr = selfDevice
                                ? formatShortId(selfDevice.short_id)
                                : localInfo?.device_id || "";
                              const inviteText = `我邀请你使用 Qlink 远程协助\n设备ID：${idStr}\n验证码：${localInfo?.assist_code || ""}`;
                              void navigator.clipboard.writeText(inviteText);
                              setCopiedAssist(true);
                              setTimeout(() => setCopiedAssist(false), 1800);
                              showToast("已复制协助邀请");
                            }}
                          >
                            {copiedAssist ? (
                              <AnimatedCheckSvg size={13} color="#30d158" />
                            ) : (
                              <Copy size={12} />
                            )}
                            {copiedAssist ? "已复制" : "复制并分享"}
                          </button>
                        </div>

                        <div className="assist-code-hint">
                          {prefs.assistAuthMode === "custom_fixed"
                            ? "当前为固定安全码"
                            : "点击刷新可更换验证码"}
                        </div>
                      </div>
                    </div>
                  </div>

                  {/* Detected Clipboard Invite Banner */}
                  {detectedInvite && (
                    <div className="clipboard-invite-bar panel-anim">
                      <div className="inline-row" style={{ gap: 8, minWidth: 0 }}>
                        <Link2 size={15} color="var(--accent)" />
                        <span style={{ fontSize: 13.5, fontWeight: 500 }}>
                          检测到剪贴板协助邀请：ID{" "}
                          <strong className="mono">{formatShortId(detectedInvite.deviceId)}</strong>
                          {detectedInvite.assistCode ? "（含验证码）" : ""}
                        </span>
                      </div>
                      <div className="inline-row" style={{ gap: 6, flexShrink: 0 }}>
                        <button
                          className="btn btn-primary btn-sm"
                          onClick={() => {
                            setPartnerId(formatShortId(detectedInvite.deviceId));
                            if (detectedInvite.assistCode) {
                              setPartnerCode(detectedInvite.assistCode);
                            }
                            dismissedInviteRef.current = detectedInvite.deviceId;
                            setDetectedInvite(null);
                            showToast("已填入伙伴设备信息");
                          }}
                        >
                          一键填入
                        </button>
                        <button
                          className="tb-icon-btn"
                          onClick={() => {
                            dismissedInviteRef.current = detectedInvite.deviceId;
                            setDetectedInvite(null);
                          }}
                        >
                          <X size={14} />
                        </button>
                      </div>
                    </div>
                  )}

                  {/* Card 2: 远控伙伴设备 */}
                  <div className="assist-card">
                    <div className="assist-card-head" style={{ flexDirection: "column", alignItems: "flex-start", gap: 4 }}>
                      <span className="assist-card-title">远控伙伴设备</span>
                      <span className="set-sub">
                        输入对方设备 ID 与验证码发起连接
                      </span>
                    </div>

                    <div className="assist-partner-body">
                      <div className="assist-field-label" style={{ marginBottom: 8 }}>
                        伙伴设备 ID
                      </div>
                      <div className="assist-partner-row">
                        <input
                          className="input mono"
                          style={{ flex: "1 1 180px", maxWidth: 230 }}
                          value={partnerId}
                          onChange={(e) => handlePartnerInputChange(e.target.value)}
                          placeholder="请输入设备ID"
                        />
                        <input
                          className="input mono"
                          style={{ width: 152, flexShrink: 0 }}
                          value={partnerCode}
                          onChange={(e) => setPartnerCode(e.target.value)}
                          placeholder="验证码（可选）"
                          maxLength={16}
                        />
                        <button
                          className="btn btn-primary"
                          style={{ minWidth: 104, flexShrink: 0 }}
                          disabled={!partnerId.trim()}
                          onClick={() =>
                            void handleEnterDesktop(partnerId, {
                              assistCode: partnerCode.trim() || undefined,
                            })
                          }
                        >
                          连接
                        </button>
                        <button
                          className="btn"
                          style={{ flexShrink: 0 }}
                          disabled={!partnerId.trim()}
                          title="以仅观看模式连接"
                          onClick={() =>
                            void handleEnterDesktop(partnerId, {
                              assistCode: partnerCode.trim() || undefined,
                              viewOnly: true,
                            })
                          }
                        >
                          <Eye size={14} /> 仅观看
                        </button>
                      </div>

                      {/* 最近连接 */}
                      <div
                        style={{
                          display: "flex",
                          alignItems: "center",
                          justifyContent: "center",
                          marginTop: 16,
                          paddingTop: 12,
                          borderTop: "1px solid var(--border-hairline)",
                        }}
                      >
                        <button
                          type="button"
                          className="inline-link-btn"
                          style={{
                            marginLeft: 0,
                            fontWeight: assistShowRecent ? 700 : 500,
                            fontSize: 13.5,
                          }}
                          onClick={() => setAssistShowRecent((v) => !v)}
                        >
                          最近连接 ({recentConnections.length})
                        </button>
                      </div>

                      {assistShowRecent && (
                        <div className="panel-anim" style={{ marginTop: 12 }}>
                          {recentConnections.length === 0 ? (
                            <div className="set-sub" style={{ textAlign: "center", padding: "14px 0" }}>
                              暂无最近连接记录
                            </div>
                          ) : (
                            <div style={{ display: "flex", flexDirection: "column", gap: 8 }}>
                              {recentConnections.map((rc) => (
                                <div
                                  key={rc.deviceId}
                                  className="fav-pick-row"
                                  style={{ padding: "8px 12px", borderRadius: 10, border: "1px solid var(--border-hairline)" }}
                                >
                                  <div style={{ minWidth: 0 }}>
                                    <div className="set-title" style={{ fontSize: 13.5 }}>{rc.alias}</div>
                                    <div className="set-sub mono" style={{ fontSize: 12 }}>
                                      {formatShortId(rc.deviceId)}
                                    </div>
                                  </div>
                                  <div className="inline-row" style={{ gap: 6 }}>
                                    <button
                                      className="btn btn-primary btn-sm"
                                      onClick={() => {
                                        setPartnerId(formatShortId(rc.deviceId));
                                        if (rc.assistCode) setPartnerCode(rc.assistCode);
                                        void handleEnterDesktop(rc.deviceId, { assistCode: rc.assistCode });
                                      }}
                                    >
                                      连接
                                    </button>
                                    <button
                                      className="tb-icon-btn"
                                      title="移除记录"
                                      onClick={() => {
                                        setRecentConnections((prev) => {
                                          const next = prev.filter((x) => x.deviceId !== rc.deviceId);
                                          try {
                                            localStorage.setItem("qlink_recent_assist_v1", JSON.stringify(next));
                                          } catch {}
                                          return next;
                                        });
                                      }}
                                    >
                                      <Trash2 size={13} />
                                    </button>
                                  </div>
                                </div>
                              ))}
                            </div>
                          )}
                        </div>
                      )}
                    </div>
                  </div>
                </div>
              ) : route.kind === "favorites" ? (
                /* ==================== VIEW: FAVORITE DEVICES (Screenshot 4) ==================== */
                <div>
                  <div className="stage-title-row">
                    <h1>收藏设备</h1>
                    <button className="btn btn-sm" onClick={() => setShowAddFavModal(true)}>
                      添加收藏设备
                    </button>
                  </div>

                  {totalFavorites === 0 ? (
                    <div className="favorites-empty">
                      <EmptyFavoritesIllustration />
                      <div className="favorites-empty-text">暂无收藏</div>
                    </div>
                  ) : (
                    <div className="settings-stack">
                      {favoriteAccountDevices.map((d) => {
                        const busyOther = isControlledByOther(d);
                        const isNudging = nudgingId === d.device_id;
                        return (
                        <div
                          key={d.device_id}
                          className="all-dev-row"
                          onClick={() => setRoute({ kind: "device", deviceId: d.device_id })}
                        >
                          <OsTileIcon osName={d.os_name} online={d.online} size={36} />
                          <div className="all-dev-main">
                            <div className="inline-row" style={{ gap: 8 }}>
                              <span className="all-dev-name">{d.alias || d.hostname}</span>
                              {busyOther ? (
                                <span className="status-badge busy">
                                  <span className="dot-busy" />
                                  被控中
                                </span>
                              ) : (
                                <span className={`status-badge ${d.online ? "online" : ""}`}>
                                  <AnimatedPulseDot online={d.online} size={5} />
                                  {d.online ? "在线" : "离线"}
                                </span>
                              )}
                            </div>
                            <div className="set-sub mono">{formatShortId(d.short_id)}</div>
                          </div>
                          <div className="all-dev-actions">
                            {busyOther ? (
                              <button
                                className="btn btn-sm btn-nudge"
                                disabled={isNudging}
                                onClick={(e) => {
                                  e.stopPropagation();
                                  void handleNudgeController(d);
                                }}
                              >
                                <Bell size={12} />
                                {isNudging ? "已提醒" : "提醒对方"}
                              </button>
                            ) : (
                              <button
                                className="btn btn-sm btn-primary"
                                disabled={!d.online}
                                onClick={(e) => {
                                  e.stopPropagation();
                                  void handleEnterDesktop(d.device_id);
                                }}
                              >
                                连接
                              </button>
                            )}
                            <button
                              className="tb-icon-btn"
                              title="取消收藏"
                              onClick={async (e) => {
                                e.stopPropagation();
                                try {
                                  await hubUpdateDevice(prefs.hubHttp, token, d.device_id, {
                                    is_favorite: false,
                                  });
                                  await refreshDevices(false);
                                  showToast("已取消收藏");
                                } catch (err: unknown) {
                                  showToast(err instanceof Error ? err.message : "取消收藏失败");
                                }
                              }}
                            >
                              <AnimatedStarSvg filled size={15} />
                            </button>
                          </div>
                        </div>
                        );
                      })}

                      {partnerFavorites.map((pf) => (
                        <div key={pf.id} className="all-dev-row" style={{ cursor: "default" }}>
                          <OsTileIcon osName="windows" online={true} size={36} />
                          <div className="all-dev-main">
                            <div className="inline-row" style={{ gap: 8 }}>
                              <span className="all-dev-name">{pf.alias}</span>
                              <span className="tag-self">伙伴设备</span>
                            </div>
                            <div className="set-sub mono">
                              ID {formatShortId(pf.id)}
                              {pf.note ? ` · ${pf.note}` : ""}
                            </div>
                          </div>
                          <div className="all-dev-actions">
                            <button
                              className="btn btn-sm btn-primary"
                              onClick={() => {
                                setPartnerId(formatShortId(pf.id));
                                setRoute({ kind: "assist" });
                                showToast("已填入伙伴设备 ID，输入验证码即可连接");
                              }}
                            >
                              发起协助
                            </button>
                            <button
                              className="tb-icon-btn"
                              title="移除收藏"
                              onClick={() => {
                                savePartnerFavorites(
                                  partnerFavorites.filter((x) => x.id !== pf.id)
                                );
                                showToast("已移除收藏设备");
                              }}
                            >
                              <Trash2 size={14} />
                            </button>
                          </div>
                        </div>
                      ))}
                    </div>
                  )}
                </div>
              ) : route.kind === "account-security" ? (
                /* ==================== VIEW: ACCOUNT & SECURITY ==================== */
                <Suspense fallback={<div className="empty-state" role="status">正在加载…</div>}>
                  <AccountSecurityView
                    prefs={prefs}
                    user={user}
                    token={token}
                    localInfo={localInfo}
                    onUpdatePrefs={updatePrefs}
                    onToggleAllowHost={toggleAllowHost}
                    onLockNow={() => setIsClientLocked(true)}
                    onUserUpdated={(updatedUser, nextToken) => {
                      setUser(updatedUser);
                      localStorage.setItem("qlink_user_v3", JSON.stringify(updatedUser));
                      const effToken = nextToken || token;
                      if (effToken) {
                        void native
                          .saveAuthSession(effToken, updatedUser, prefsRef.current.hubHttp)
                          .catch(() => {});
                      }
                      if (nextToken) {
                        localStorage.setItem("qlink_token_v3", nextToken);
                        setToken(nextToken);
                      }
                    }}
                    onLoggedOut={() => void handleLogout()}
                    onRefreshLocal={refreshLocalInfo}
                    onToast={showToast}
                  />
                </Suspense>
              ) : (
                /* ==================== VIEW: SETTINGS (3 Clean Tabs) ==================== */
                <Suspense fallback={<div className="empty-state" role="status">正在加载…</div>}>
                  <SettingsView
                    prefs={prefs}
                    user={user}
                    token={token}
                    localInfo={localInfo}
                    allowPureRelay={allowPureRelay}
                    allowCfRelay={allowCfRelay}
                    onAllowPureRelayChanged={setAllowPureRelay}
                    onAllowCfRelayChanged={setAllowCfRelay}
                    initialTab={route.kind === "settings" ? route.tab : "general"}
                    onUpdatePrefs={updatePrefs}
                    onResetDefaults={() => {
                      localStorage.removeItem("qlink_prefs_v5");
                      localStorage.removeItem("qlink_prefs_v4");
                      prefsRef.current = DEFAULT_PREFS;
                      setPrefs(DEFAULT_PREFS);
                      void native.setPreventSleep(DEFAULT_PREFS.preventSleep).catch(() => {});
                      void native.setCloseAction(DEFAULT_PREFS.closeAction).catch(() => {});
                      void native.setWindowCompact(false).catch(() => {});
                      void (async () => {
                        await native.refreshAssistCode().catch(() => {});
                        await applyHostPrefs(DEFAULT_PREFS);
                      })();
                      showToast("已恢复默认设置并重新同步被控服务");
                    }}
                    onRefreshLocal={refreshLocalInfo}
                    onOpenUpdater={(manifest, currentVersion, autoStart = false) =>
                      setUpdateDialog({ manifest, currentVersion, autoStart })
                    }
                    onToast={showToast}
                  />
                </Suspense>
              )}
              </div>
            </main>
          </div>
            </>
          )}
        </div>
      )}

      {/* Modals (strictly gated when client is PIN-locked) */}
      {!isClientLocked && showMoreToolsModal && activeDevice && (
        <DeviceMoreToolsModal
          device={activeDevice}
          onClose={() => setShowMoreToolsModal(false)}
          onEnterPrivacy={() =>
            void handleEnterDesktop(activeDevice.device_id, { privacy: true, mute: true })
          }
          onEnterGamepad={() =>
            void handleEnterDesktop(activeDevice.device_id, { gamepad: true, mic: true })
          }
          onLockHost={() =>
            void native
              .remoteLockHost(
                httpToWsUrl(prefs.hubHttp),
                activeDevice.device_id,
                undefined,
                buildSafeProxyUrl(prefs.proxy)
              )
              .then(() => showToast("已锁定远端屏幕"))
              .catch((e) => showToast(String(e)))
          }
          isSelf={activeDevice.device_id === localInfo?.device_id}
          onRemotePower={(action) => void handleRemotePower(activeDevice, action)}
          onSendWol={() => void handleSendWol(activeDevice)}
          onOpenEdit={() => setEditDevice(activeDevice)}
        />
      )}

      {!isClientLocked && showForwardsModal && activeDevice && (
        <PortForwardModal
          deviceName={activeDevice.alias || activeDevice.hostname}
          specs={forwardSpecs}
          onAddSpec={(spec) =>
            setForwardSpecs((prev) => (prev.includes(spec) ? prev : [...prev, spec]))
          }
          onRemoveSpec={(spec) =>
            setForwardSpecs((prev) => prev.filter((item) => item !== spec))
          }
          onClose={() => setShowForwardsModal(false)}
          onToast={showToast}
        />
      )}

      {!isClientLocked && editDevice && (
        <DeviceEditModal
          device={editDevice}
          isSelf={editDevice.device_id === localInfo?.device_id}
          onSave={async (alias, macAddress) => {
            await hubUpdateDevice(prefs.hubHttp, token, editDevice.device_id, {
              alias,
              ...(isMobileOs(editDevice.os_name) ? {} : { mac_address: macAddress }),
            });
            await refreshDevices(false);
            showToast("设备信息已保存");
          }}
          onRemove={
            editDevice.device_id !== localInfo?.device_id
              ? async () => {
                  await handleRemoveDevice(editDevice);
                }
              : undefined
          }
          onClose={() => setEditDevice(null)}
          onToast={showToast}
        />
      )}

      {!isClientLocked && inspectDevice && (
        <DeviceInfoModal
          device={inspectDevice}
          isSelf={inspectDevice.device_id === localInfo?.device_id}
          localProfile={localProfile}
          onClose={() => setInspectDevice(null)}
          onOpenDetail={
            !isMobileOs(inspectDevice.os_name)
              ? () => setRoute({ kind: "device", deviceId: inspectDevice.device_id })
              : undefined
          }
          onFileTransfer={
            inspectDevice.device_id !== localInfo?.device_id && inspectDevice.online
              ? () => {
                  setFileTransferDeviceId(inspectDevice.device_id);
                  setRoute({ kind: "files", deviceId: inspectDevice.device_id });
                }
              : undefined
          }
          onEdit={() => setEditDevice(inspectDevice)}
          onRemove={
            inspectDevice.device_id !== localInfo?.device_id
              ? async () => {
                  await handleRemoveDevice(inspectDevice);
                }
              : undefined
          }
          onToast={showToast}
        />
      )}

      {!isClientLocked && showAddFavModal && (
        <AddFavoriteModal
          devices={devices.filter((d) => !isMobileOs(d.os_name))}
          onToggleAccountFavorite={async (d) => {
            try {
              await hubUpdateDevice(prefs.hubHttp, token, d.device_id, {
                is_favorite: !d.is_favorite,
              });
              await refreshDevices(false);
              showToast(d.is_favorite ? "已取消收藏" : "已加入收藏");
            } catch (err: unknown) {
              showToast(err instanceof Error ? err.message : "收藏操作失败");
            }
          }}
          onAddPartnerFavorite={(fav) => {
            const exists = partnerFavorites.some((x) => x.id === fav.id);
            const next = exists
              ? partnerFavorites.map((x) => (x.id === fav.id ? fav : x))
              : [fav, ...partnerFavorites];
            savePartnerFavorites(next);
            showToast("已添加伙伴收藏设备");
          }}
          onClose={() => setShowAddFavModal(false)}
          onToast={showToast}
        />
      )}

      {!isClientLocked && showQuickLaunchModal && activeDevice && (
        <QuickLaunchModal
          installedApps={
            activeDevice.device_id === localInfo?.device_id
              ? localInstalledApps.length > 0
                ? localInstalledApps
                : activeDevice.installed_apps
              : activeDevice.installed_apps
          }
          existingTargets={new Set(activeQuickItems.filter((x) => x.kind === "app" && x.param).map((x) => x.param!))}
          onAdd={(item) => {
            const next = {
              ...quickLaunches,
              [activeDevice.device_id]: [...activeQuickItems, item],
            };
            saveQuickLaunches(next);
            showToast(`已添加「${item.name}」`);
          }}
          onAddMany={(items) => {
            const next = {
              ...quickLaunches,
              [activeDevice.device_id]: [...activeQuickItems, ...items],
            };
            saveQuickLaunches(next);
            showToast(`已添加 ${items.length} 个桌面应用`);
          }}
          onClose={() => setShowQuickLaunchModal(false)}
          onToast={showToast}
        />
      )}

      {!isClientLocked && showProfileModal && user && (
        <ProfileEditModal
          user={user}
          deviceCount={devices.length}
          onSave={async (displayName, bio, avatar) => {
            const res = await hubUpdateProfile(prefs.hubHttp, token, displayName, { bio, avatar });
            setUser(res.user);
            localStorage.setItem("qlink_user_v3", JSON.stringify(res.user));
            if (token) {
              void native.saveAuthSession(token, res.user, prefsRef.current.hubHttp).catch(() => {});
            }
            showToast("个人信息已更新");
          }}
          onClose={() => setShowProfileModal(false)}
        />
      )}

      {updateDialog && (
        <QlinkUpdateModal
          manifest={updateDialog.manifest}
          currentVersion={updateDialog.currentVersion}
          resolvedTheme={resolvedTheme}
          autoStart={updateDialog.autoStart}
          onClose={() => {
            dismissedUpdateSessionRef.current = (updateDialog.manifest.version || "").trim();
            setUpdateDialog(null);
          }}
          onSkipVersion={(ver) => {
            localStorage.setItem("qlink_skipped_update_version", ver.trim());
            showToast(`已忽略 v${ver}，后续有更新版本时将再次提醒`);
          }}
          onToast={showToast}
        />
      )}

      {startupServicePill && !toast && !updateDialog && (
        <div className="sys-readiness-pill">
          <Shield size={14} style={{ color: "var(--accent)", flexShrink: 0 }} />
          <span>{startupServicePill}</span>
          <button
            className="sys-readiness-pill-btn"
            disabled={startupServiceBusy}
            onClick={() => {
              setStartupServiceBusy(true);
              void native
                .installHostService(null)
                .then((st) => {
                  setStartupServicePill(null);
                  showToast(st.running ? "系统服务已修复" : "已完成修复");
                })
                .catch((err: unknown) => {
                  showToast(err instanceof Error ? err.message : "修复系统服务失败");
                })
                .finally(() => setStartupServiceBusy(false));
            }}
          >
            {startupServiceBusy ? "修复中..." : "修复"}
          </button>
          <button
            className="sys-readiness-pill-close"
            title="忽略"
            onClick={() => setStartupServicePill(null)}
          >
            <X size={12} />
          </button>
        </div>
      )}
      {toast && <div className="toast">{toast}</div>}
      {LazyDevMonitorDrawer && (
        <Suspense fallback={null}>
          <LazyDevMonitorDrawer
            hubHttp={prefs.hubHttp}
            token={token}
            deviceId={localInfo?.device_id || ""}
            onToast={showToast}
          />
        </Suspense>
      )}
    </div>
  );
}
