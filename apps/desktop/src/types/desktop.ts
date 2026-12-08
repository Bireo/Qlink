import { DEFAULT_HUB_HTTP } from "../api/hub";

export type ThemeMode = "system" | "light" | "dark";
export type CloseAction = "quit" | "minimize";
export type PrivacyWallpaperId =
  | "tech_grid"
  | "pixel_city"
  | "oled_black"
  | "cyber_rain"
  | "crt_green"
  | "deep_space"
  | "rainy_window"
  | "aurora_forest"
  | "retro_handheld"
  | "synthwave"
  | "ink_zen"
  | "warm_study"
  | "ceramic_day"
  | "solid_black";

export const VALID_PRIVACY_WALLPAPER_IDS: readonly PrivacyWallpaperId[] = [
  "tech_grid",
  "pixel_city",
  "oled_black",
  "cyber_rain",
  "crt_green",
  "deep_space",
  "rainy_window",
  "aurora_forest",
  "retro_handheld",
  "synthwave",
  "ink_zen",
  "warm_study",
  "ceramic_day",
  "solid_black",
];
export type AssistAuthMode = "temp_only" | "custom_fixed" | "same_account_or_temp";
export type AssistConnectMethod = "code" | "same_account_and_code";
export type ProxyMode = "none" | "http" | "socks5";
export type MacModifierTarget = "command" | "control" | "option";

export interface ProxyConfig {
  mode: ProxyMode;
  host: string;
  port: string;
  username: string;
  password: string;
}

export interface MacKeyMapping {
  winKey: MacModifierTarget;
  altKey: MacModifierTarget;
  ctrlKey: MacModifierTarget;
}

export interface ShortcutItem {
  id: string;
  label: string;
  keys: string[];
}

export interface QuickLaunchItem {
  id: string;
  name: string;
  kind: "app" | "desktop" | "privacy" | "view_only" | "gamepad" | "shell" | "files" | "forward";
  param?: string; // executable path for "app", or shell session name, remote dir path, or forward spec
  icon?: string;  // optional base64 PNG data URI for desktop apps
}

export interface RecentAssistConnection {
  deviceId: string;
  alias: string;
  assistCode?: string;
  lastConnectedAt: number;
}

export interface SavedPartnerFavorite {
  id: string; // normalized device_id or 9-digit short id
  alias: string;
  note?: string;
  addedAt: number;
}

export interface ActivityNotice {
  id: string;
  title: string;
  detail: string;
  time: string;
  tone: "info" | "success" | "warn";
}

export type QualityIntentId = "auto" | "office_text" | "gaming" | "power_save";
export type ClipboardDirectionId = "bidirectional" | "send_only" | "receive_only" | "disabled";

export interface Prefs {
  hubHttp: string;
  theme: ThemeMode;
  closeAction: CloseAction;
  autoQuality: boolean;
  qualityIntent: QualityIntentId;
  fps: number;
  bitrateKbps: number;
  privacyScreen: boolean;
  privacyWallpaper: PrivacyWallpaperId;
  autoHeadlessVdd: boolean;
  muteHost: boolean;
  clipboard: boolean;
  clipboardDirection: ClipboardDirectionId;
  clipboardBlockSensitive: boolean;
  gamepad: boolean;
  mic: boolean;
  softwareEncoder: boolean;
  forceRelay: boolean;
  allowHost: boolean;
  // Enhanced desktop preferences matching reference & Qlink features
  allowRemoteAssist: boolean;
  assistConnectMethod: AssistConnectMethod;
  assistAuthMode: AssistAuthMode;
  customAssistCode: string;
  allowAssistFileTransfer: boolean;
  preventSleep: boolean;
  autoUpdate: boolean;
  wolEnabled: boolean;
  dragFileFloatWindow: boolean;
  clipboardAssistDetect: boolean;
  downloadDir: string;
  dismissAddDeviceBanner: boolean;
  clientLockEnabled: boolean;
  clientLockPinHash: string; // salted SHA-256 "salt:hex", NEVER plaintext
  // M-10: Opt-in data minimization privacy controls (all default false)
  shareInstalledApps: boolean;
  shareWallpaper: boolean;
  allowAnonymousTelemetry: boolean;
  localOnlyShortcuts: string[][];
  functionShortcuts: Record<string, string[]>;
  macKeyMapping: MacKeyMapping;
  proxy: ProxyConfig;
}

export const DEFAULT_FUNCTION_SHORTCUT_DEFS: ShortcutItem[] = [
  { id: "unlock_mouse", label: "使用被控端鼠标/解锁鼠标", keys: ["Ctrl", "Alt", "Enter"] },
  { id: "exit_privacy", label: "被控时解除防窥模式", keys: ["Ctrl", "Alt", "P"] },
  { id: "prev_screen", label: "切换上一个屏幕", keys: ["Ctrl", "Alt", "←"] },
  { id: "next_screen", label: "切换下一个屏幕", keys: ["Ctrl", "Alt", "→"] },
  { id: "toggle_fullscreen", label: "远控窗口全屏/窗口化", keys: ["Ctrl", "Alt", "F"] },
  { id: "toggle_fab", label: "显示/隐藏悬浮球", keys: ["Ctrl", "Alt", "G"] },
  { id: "toggle_mute", label: "控制端静音/取消静音", keys: [] },
  { id: "boss_key", label: "老板键（隐藏/显示所有客户端窗口）", keys: [] },
  { id: "send_cad", label: "发送 Ctrl+Alt+Delete 组合键", keys: [] },
  { id: "open_files", label: "打开文件传输功能", keys: [] },
  { id: "toggle_privacy_screen", label: "开启/关闭隐私屏保", keys: [] },
  { id: "quick_exit", label: "立即退出远控", keys: [] },
  { id: "switch_window", label: "切换远控窗口", keys: [] },
  { id: "toggle_net_hud", label: "显示/隐藏网络状态", keys: [] },
  { id: "toggle_mini_mode", label: "进入/退出小窗模式", keys: ["Ctrl", "Alt", "U"] },
  { id: "toggle_view_mode", label: "切换观看/操控模式", keys: ["Alt", "Shift", "V"] },
  { id: "toggle_toolbar", label: "显示/隐藏工具栏", keys: ["Ctrl", "\\"] },
  { id: "toggle_annotate", label: "开关批注", keys: ["Alt", "Shift", "D"] },
];

export function buildDefaultFunctionShortcuts(): Record<string, string[]> {
  const map: Record<string, string[]> = {};
  for (const item of DEFAULT_FUNCTION_SHORTCUT_DEFS) {
    map[item.id] = [...item.keys];
  }
  return map;
}

export const DEFAULT_MAC_KEY_MAPPING: MacKeyMapping = {
  winKey: "command",
  altKey: "option",
  ctrlKey: "control",
};

export const DEFAULT_PROXY: ProxyConfig = {
  mode: "none",
  host: "",
  port: "",
  username: "",
  password: "",
};

export const DEFAULT_PREFS: Prefs = {
  hubHttp: DEFAULT_HUB_HTTP,
  theme: "system",
  closeAction: "minimize",
  autoQuality: true,
  qualityIntent: "auto",
  fps: 60,
  bitrateKbps: 8000,
  privacyScreen: false,
  privacyWallpaper: "tech_grid",
  autoHeadlessVdd: true,
  muteHost: false,
  clipboard: true,
  clipboardDirection: "bidirectional",
  clipboardBlockSensitive: true,
  gamepad: true,
  mic: false,
  softwareEncoder: false,
  forceRelay: false,
  allowHost: true,
  allowRemoteAssist: true,
  assistConnectMethod: "code",
  assistAuthMode: "temp_only",
  customAssistCode: "",
  allowAssistFileTransfer: true,
  preventSleep: true,
  autoUpdate: true,
  wolEnabled: false,
  dragFileFloatWindow: true,
  clipboardAssistDetect: true,
  downloadDir: "",
  dismissAddDeviceBanner: false,
  clientLockEnabled: false,
  clientLockPinHash: "",
  shareInstalledApps: false,
  shareWallpaper: false,
  allowAnonymousTelemetry: false,
  localOnlyShortcuts: [],
  functionShortcuts: buildDefaultFunctionShortcuts(),
  macKeyMapping: { ...DEFAULT_MAC_KEY_MAPPING },
  proxy: { ...DEFAULT_PROXY },
};
