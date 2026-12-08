import {
  buildDefaultFunctionShortcuts,
  DEFAULT_MAC_KEY_MAPPING,
  DEFAULT_PREFS,
  DEFAULT_PROXY,
  Prefs,
  ProxyConfig,
  QuickLaunchItem,
  SavedPartnerFavorite,
  VALID_PRIVACY_WALLPAPER_IDS,
  PrivacyWallpaperId,
} from "../types/desktop";

/**
 * Security: allow only raster image data URIs for wallpaper thumbnails.
 * Blocks `data:image/svg+xml` (embedded script risk), `javascript:`, and remote URLs.
 */
export function sanitizeWallpaperSrc(raw?: string | null): string | undefined {
  if (!raw || typeof raw !== "string") return undefined;
  const trimmed = raw.trim();
  if (trimmed.length > 512_000) return undefined;
  if (
    /^data:image\/(jpeg|jpg|png|webp);base64,[A-Za-z0-9+/=]+$/.test(trimmed)
  ) {
    return trimmed;
  }
  return undefined;
}

/**
 * Security: strict HTTP(S) Hub URL validation (rejects javascript:, file:, control chars).
 */
export function validateHubHttpUrl(raw: string): { ok: true; value: string } | { ok: false; error: string } {
  const trimmed = raw.trim().replace(/\/+$/, "");
  if (!trimmed || trimmed.length > 512) {
    return { ok: false, error: "请输入有效的服务器地址" };
  }
  if (/[\s\u0000-\u001F\u007F]/.test(trimmed)) {
    return { ok: false, error: "服务器地址不能包含空格或控制字符" };
  }
  try {
    const parsed = new URL(trimmed);
    if (parsed.protocol !== "http:" && parsed.protocol !== "https:") {
      return { ok: false, error: "服务器地址仅支持 http:// 或 https://" };
    }
    if (!parsed.hostname || parsed.hostname.startsWith("-")) {
      return { ok: false, error: "无效的服务器主机名" };
    }
    return { ok: true, value: trimmed };
  } catch {
    return { ok: false, error: "服务器地址格式无效" };
  }
}

/**
 * Security: strict Device ID validator (9-digit short ID or QL-... permanent ID).
 * Rejects command/flag injection characters.
 */
export function normalizeAndValidateDeviceId(raw: string): { ok: true; value: string } | { ok: false; error: string } {
  const compact = raw.trim().replace(/\s+/g, "");
  if (!compact || compact.length > 64) {
    return { ok: false, error: "请输入有效的设备 ID" };
  }
  if (compact.startsWith("-") || !/^[A-Za-z0-9_-]+$/.test(compact)) {
    return { ok: false, error: "设备 ID 仅支持字母、数字、短横线或下划线" };
  }
  if (compact.length < 6) {
    return { ok: false, error: "设备 ID 长度过短" };
  }
  return { ok: true, value: compact };
}

/**
 * Security: strict QUIC port forward spec validator (`LOCAL_PORT:REMOTE_HOST:REMOTE_PORT`).
 */
export function validateForwardSpec(raw: string): { ok: true; value: string } | { ok: false; error: string } {
  const cleaned = raw.trim();
  if (!cleaned || cleaned.length > 128 || cleaned.startsWith("-") || /\s/.test(cleaned)) {
    return { ok: false, error: "映射规则格式应为 本地端口:远端主机:远端端口" };
  }
  const parts = cleaned.split(":");
  if (parts.length !== 3) {
    return { ok: false, error: "映射规则格式应为 本地端口:远端主机:远端端口" };
  }
  const [lpRaw, host, rpRaw] = parts;
  if (!/^\d{1,5}$/.test(lpRaw) || !/^\d{1,5}$/.test(rpRaw)) {
    return { ok: false, error: "端口必须为 1~65535 的数字" };
  }
  const lp = Number(lpRaw);
  const rp = Number(rpRaw);
  if (lp < 1 || lp > 65535 || rp < 1 || rp > 65535) {
    return { ok: false, error: "端口必须在 1~65535 之间" };
  }
  if (!host || host.startsWith("-") || !/^[A-Za-z0-9.-]+$/.test(host)) {
    return { ok: false, error: "远端主机名包含非法字符" };
  }
  return { ok: true, value: cleaned };
}

/**
 * Security: strict Proxy config validator.
 */
export function validateProxyConfig(mode: string, host: string, port: string): { ok: true } | { ok: false; error: string } {
  if (mode === "none") return { ok: true };
  if (mode !== "http" && mode !== "socks5") {
    return { ok: false, error: "不支持的代理类型" };
  }
  const h = host.trim();
  if (!h || h.length > 253 || h.startsWith("-") || !/^[A-Za-z0-9.:-]+$/.test(h)) {
    return { ok: false, error: "请输入有效的代理服务器地址" };
  }
  const p = port.trim();
  if (!/^\d{1,5}$/.test(p)) {
    return { ok: false, error: "请输入有效的代理端口（1~65535）" };
  }
  const num = Number(p);
  if (num < 1 || num > 65535) {
    return { ok: false, error: "代理端口必须在 1~65535 之间" };
  }
  return { ok: true };
}

/**
 * Security: builds a strictly validated `http://` or `socks5://` proxy URL for native companion processes.
 * URL-encodes optional credentials and blocks control/whitespace characters.
 */
export function buildSafeProxyUrl(proxy?: ProxyConfig | null): string | undefined {
  if (!proxy || proxy.mode === "none") return undefined;
  const check = validateProxyConfig(proxy.mode, proxy.host || "", proxy.port || "");
  if (!check.ok) return undefined;
  const host = proxy.host.trim();
  const port = proxy.port.trim();
  const origUser = proxy.username || "";
  const origPass = proxy.password || "";
  if (/[\u0000-\u001F\u007F]/.test(origUser) || /[\u0000-\u001F\u007F]/.test(origPass)) {
    return undefined;
  }
  const rawUser = origUser.trim();
  const rawPass = origPass;
  let auth = "";
  if (rawUser) {
    auth = rawPass
      ? `${encodeURIComponent(rawUser)}:${encodeURIComponent(rawPass)}@`
      : `${encodeURIComponent(rawUser)}@`;
  }
  const hostBracketed = host.includes(":") && !host.startsWith("[") ? `[${host}]` : host;
  const url = `${proxy.mode}://${auth}${hostBracketed}:${port}`;
  return url.length <= 384 ? url : undefined;
}

/**
 * Security: serializes keyboard shortcut & macOS modifier mappings into a bounded JSON payload for `qlink-viewer-win`.
 */
export function serializeSafeKeymapJson(
  prefs: Pick<Prefs, "localOnlyShortcuts" | "functionShortcuts" | "macKeyMapping">
): string {
  const payload = {
    localOnlyShortcuts: Array.isArray(prefs.localOnlyShortcuts) ? prefs.localOnlyShortcuts : [],
    functionShortcuts: prefs.functionShortcuts || {},
    macKeyMapping: prefs.macKeyMapping || DEFAULT_MAC_KEY_MAPPING,
  };
  return JSON.stringify(payload);
}

/**
 * Security: strict MAC address validator (`XX:XX:XX:XX:XX:XX` or `XX-XX-XX-XX-XX-XX`).
 */
export function validateMacAddress(raw: string): { ok: true; value: string } | { ok: false; error: string } {
  const cleaned = raw.trim();
  if (!cleaned) return { ok: true, value: "" };
  if (/^([0-9A-Fa-f]{2}[:-]){5}[0-9A-Fa-f]{2}$/.test(cleaned)) {
    return { ok: true, value: cleaned.replace(/-/g, ":").toUpperCase() };
  }
  return { ok: false, error: "MAC 地址格式应为 AA:BB:CC:DD:EE:FF" };
}

/**
 * Security: strict local folder path validator (blocks URI schemes, UNC paths, traversal `..`, and CLI flags).
 */
export function validateLocalDirPath(raw: string): { ok: true; value: string } | { ok: false; error: string } {
  const cleaned = raw.trim();
  if (!cleaned || cleaned.length > 512) {
    return { ok: false, error: "请输入有效的本地目录路径" };
  }
  if (cleaned.startsWith("-") || /[\u0000-\u001F\u007F]/.test(cleaned)) {
    return { ok: false, error: "目录路径包含非法字符" };
  }
  const lower = cleaned.toLowerCase();
  if (
    lower.includes("://") ||
    lower.startsWith("shell:") ||
    lower.startsWith("ms-") ||
    cleaned.startsWith("\\\\")
  ) {
    return { ok: false, error: "仅支持本地绝对目录路径" };
  }
  // Must be Windows drive path (e.g. C:\...) or POSIX absolute (/...)
  if (!/^[A-Za-z]:[\\/]/.test(cleaned) && !cleaned.startsWith("/")) {
    return { ok: false, error: "请输入完整的绝对路径（如 C:\\Users\\...）" };
  }
  const segs = cleaned.split(/[\\/]+/);
  if (segs.includes("..")) {
    return { ok: false, error: "目录路径不允许包含 .. 上级跳转" };
  }
  return { ok: true, value: cleaned };
}

/**
 * Security: sanitize a remote filename before joining with local download directory (prevents Zip-Slip path traversal).
 */
export function sanitizeRemoteFilename(raw: string): string | null {
  if (!raw || typeof raw !== "string") return null;
  const trimmed = raw.trim();
  if (
    !trimmed ||
    trimmed === "." ||
    trimmed === ".." ||
    trimmed.includes("/") ||
    trimmed.includes("\\") ||
    trimmed.includes("..") ||
    /[\u0000-\u001F\u007F]/.test(trimmed)
  ) {
    return null;
  }
  return trimmed;
}

/**
 * Security: ReDoS-safe parser for clipboard remote-assist invitations.
 * Caps input at 1024 chars and uses linear non-backtracking patterns.
 */
export interface ParsedAssistInvite {
  deviceId: string;
  assistCode?: string;
}

export function parseAssistInvite(rawText: string, selfShortId?: string, selfDeviceId?: string): ParsedAssistInvite | null {
  if (!rawText || typeof rawText !== "string") return null;
  const bounded = rawText.slice(0, 1024);

  // Match either explicit "QL-XXXX-..." or 9-digit short ID (e.g. "842 602 123" or "842602123")
  let deviceId: string | null = null;
  const qlMatch = bounded.match(/\b(QL-[A-Za-z0-9]{4}(?:-[A-Za-z0-9]{4}){2,4})\b/);
  if (qlMatch) {
    deviceId = qlMatch[1];
  } else {
    // Only match 9-digit IDs when accompanied by invite context OR standalone 9-digit formatted ID
    const hasContext = /(?:设备\s*ID|Device\s*ID|协助|Qlink|远控|ID\s*[:：])/i.test(bounded);
    const idMatch = bounded.match(/(?:^|[^\d])(\d{3})[\s-]?(\d{3})[\s-]?(\d{3})(?:$|[^\d])/);
    if (idMatch && (hasContext || bounded.trim().length <= 16)) {
      deviceId = `${idMatch[1]}${idMatch[2]}${idMatch[3]}`;
    }
  }

  if (!deviceId) return null;

  // Never prompt user to remote-control their own machine
  const selfNormShort = (selfShortId || "").replace(/\D/g, "");
  if (deviceId === selfNormShort || deviceId === selfDeviceId) {
    return null;
  }

  let assistCode: string | undefined;
  const codeMatch = bounded.match(/(?:验证码|安全码|密码|Code)\s*[:：]?\s*([A-Za-z0-9]{4,16})\b/i);
  if (codeMatch && codeMatch[1] !== deviceId) {
    assistCode = codeMatch[1];
  }

  return { deviceId, assistCode };
}

/**
 * Security: Salted SHA-256 PIN hashing using WebCrypto (never stores plaintext PIN).
 */
function bytesToHex(buf: Uint8Array): string {
  return Array.from(buf)
    .map((b) => b.toString(16).padStart(2, "0"))
    .join("");
}

function constantTimeEqual(a: string, b: string): boolean {
  if (a.length !== b.length) return false;
  let diff = 0;
  for (let i = 0; i < a.length; i++) {
    diff |= a.charCodeAt(i) ^ b.charCodeAt(i);
  }
  return diff === 0;
}

async function sha256Hex(input: string): Promise<string> {
  const data = new TextEncoder().encode(input);
  const digest = await crypto.subtle.digest("SHA-256", data);
  return bytesToHex(new Uint8Array(digest));
}

export function validatePinFormat(pin: string): { ok: true; value: string } | { ok: false; error: string } {
  const cleaned = pin.trim();
  if (!/^[A-Za-z0-9]{4,16}$/.test(cleaned)) {
    return { ok: false, error: "锁屏密码需为 4~16 位字母或数字" };
  }
  return { ok: true, value: cleaned };
}

export async function hashClientPin(pin: string): Promise<string> {
  const saltBytes = new Uint8Array(16);
  crypto.getRandomValues(saltBytes);
  const salt = bytesToHex(saltBytes);
  // 2000 rounds of domain-separated SHA-256 stretching
  let acc = await sha256Hex(`qlink-pin-v1:${salt}:${pin}`);
  for (let i = 0; i < 2000; i++) {
    acc = await sha256Hex(`${salt}:${acc}:${i}`);
  }
  return `v1:${salt}:${acc}`;
}

export async function verifyClientPin(pin: string, storedHash: string): Promise<boolean> {
  if (!storedHash || !storedHash.startsWith("v1:")) return false;
  const parts = storedHash.split(":");
  if (parts.length !== 3) return false;
  const [, salt, expected] = parts;
  if (!salt || !expected || expected.length !== 64) return false;
  let acc = await sha256Hex(`qlink-pin-v1:${salt}:${pin}`);
  for (let i = 0; i < 2000; i++) {
    acc = await sha256Hex(`${salt}:${acc}:${i}`);
  }
  return constantTimeEqual(acc, expected);
}

/**
 * Keyboard shortcut capture & normalization.
 * Requires at least one modifier (Ctrl/Alt/Shift/Meta) or F1-F12 to prevent breaking normal typing.
 */
export function normalizeKeyboardEventToShortcut(e: {
  ctrlKey: boolean;
  altKey: boolean;
  shiftKey: boolean;
  metaKey: boolean;
  key: string;
}): string[] | null {
  const mods: string[] = [];
  if (e.ctrlKey) mods.push("Ctrl");
  if (e.altKey) mods.push("Alt");
  if (e.shiftKey) mods.push("Shift");
  if (e.metaKey) mods.push("Win");

  const k = e.key;
  if (["Control", "Alt", "Shift", "Meta", "Dead", "Process"].includes(k)) {
    return null;
  }

  let mainKey = "";
  if (k === "ArrowLeft") mainKey = "←";
  else if (k === "ArrowRight") mainKey = "→";
  else if (k === "ArrowUp") mainKey = "↑";
  else if (k === "ArrowDown") mainKey = "↓";
  else if (k === "Enter") mainKey = "Enter";
  else if (k === "Escape") mainKey = "Esc";
  else if (k === " ") mainKey = "Space";
  else if (k === "Backspace") mainKey = "Backspace";
  else if (k === "Delete") mainKey = "Delete";
  else if (k === "Tab") mainKey = "Tab";
  else if (/^F([1-9]|1[0-2])$/i.test(k)) mainKey = k.toUpperCase();
  else if (k.length === 1 && !/\s/.test(k)) mainKey = k.toUpperCase();
  else return null;

  const isFnKey = /^F([1-9]|1[0-2])$/.test(mainKey);
  if (mods.length === 0 && !isFnKey) {
    return null;
  }

  return [...mods, mainKey];
}

export function shortcutSignature(keys: string[]): string {
  return keys.join("+").toLowerCase();
}

export function eventMatchesShortcut(
  e: { ctrlKey: boolean; altKey: boolean; shiftKey: boolean; metaKey: boolean; key: string },
  keys: string[]
): boolean {
  if (!keys || keys.length === 0) return false;
  const captured = normalizeKeyboardEventToShortcut(e);
  if (!captured) return false;
  return shortcutSignature(captured) === shortcutSignature(keys);
}

/**
 * Resilient localStorage loaders that reject corrupted or maliciously tampered payloads.
 */
export function loadSafePrefs(storageGet: (key: string) => string | null): Prefs {
  try {
    const raw =
      storageGet("qlink_prefs_v5") ||
      storageGet("qlink_prefs_v4") ||
      storageGet("qlink_prefs_v3");
    if (!raw) return { ...DEFAULT_PREFS };
    const parsed = JSON.parse(raw);
    if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) {
      return { ...DEFAULT_PREFS };
    }
    const validHub =
      typeof parsed.hubHttp === "string" && validateHubHttpUrl(parsed.hubHttp).ok
        ? parsed.hubHttp.trim().replace(/\/+$/, "")
        : DEFAULT_PREFS.hubHttp;

    const mergedShortcuts = {
      ...buildDefaultFunctionShortcuts(),
      ...(parsed.functionShortcuts && typeof parsed.functionShortcuts === "object"
        ? Object.fromEntries(
            Object.entries(parsed.functionShortcuts).filter(
              ([, v]) => Array.isArray(v) && v.every((k) => typeof k === "string" && k.length <= 16)
            )
          )
        : {}),
    };

    const safeLocalShortcuts = Array.isArray(parsed.localOnlyShortcuts)
      ? parsed.localOnlyShortcuts.filter(
          (arr: unknown) =>
            Array.isArray(arr) &&
            arr.length > 0 &&
            arr.length <= 5 &&
            arr.every((k) => typeof k === "string" && k.length <= 16)
        )
      : [];

    const macMap =
      parsed.macKeyMapping && typeof parsed.macKeyMapping === "object"
        ? {
            winKey: ["command", "control", "option"].includes(parsed.macKeyMapping.winKey)
              ? parsed.macKeyMapping.winKey
              : DEFAULT_MAC_KEY_MAPPING.winKey,
            altKey: ["command", "control", "option"].includes(parsed.macKeyMapping.altKey)
              ? parsed.macKeyMapping.altKey
              : DEFAULT_MAC_KEY_MAPPING.altKey,
            ctrlKey: ["command", "control", "option"].includes(parsed.macKeyMapping.ctrlKey)
              ? parsed.macKeyMapping.ctrlKey
              : DEFAULT_MAC_KEY_MAPPING.ctrlKey,
          }
        : { ...DEFAULT_MAC_KEY_MAPPING };

    const proxy =
      parsed.proxy && typeof parsed.proxy === "object"
        ? {
            mode: ["none", "http", "socks5"].includes(parsed.proxy.mode)
              ? parsed.proxy.mode
              : "none",
            host: typeof parsed.proxy.host === "string" ? parsed.proxy.host.slice(0, 253) : "",
            port: typeof parsed.proxy.port === "string" ? parsed.proxy.port.slice(0, 5) : "",
            username: typeof parsed.proxy.username === "string" ? parsed.proxy.username.slice(0, 64) : "",
            password: typeof parsed.proxy.password === "string" ? parsed.proxy.password.slice(0, 128) : "",
          }
        : { ...DEFAULT_PROXY };

    return {
      ...DEFAULT_PREFS,
      ...parsed,
      hubHttp: validHub,
      theme: ["system", "light", "dark"].includes(parsed.theme) ? parsed.theme : DEFAULT_PREFS.theme,
      closeAction: ["quit", "minimize"].includes(parsed.closeAction)
        ? parsed.closeAction
        : DEFAULT_PREFS.closeAction,
      autoQuality: typeof parsed.autoQuality === "boolean" ? parsed.autoQuality : DEFAULT_PREFS.autoQuality,
      qualityIntent: ["auto", "office_text", "gaming", "power_save"].includes(parsed.qualityIntent)
        ? parsed.qualityIntent
        : DEFAULT_PREFS.qualityIntent,
      clipboardDirection: ["bidirectional", "send_only", "receive_only", "disabled"].includes(
        parsed.clipboardDirection
      )
        ? parsed.clipboardDirection
        : DEFAULT_PREFS.clipboardDirection,
      clipboardBlockSensitive:
        typeof parsed.clipboardBlockSensitive === "boolean"
          ? parsed.clipboardBlockSensitive
          : DEFAULT_PREFS.clipboardBlockSensitive,
      autoUpdate:
        storageGet("qlink_autoupdate_default_v2") === "1"
          ? typeof parsed.autoUpdate === "boolean"
            ? parsed.autoUpdate
            : DEFAULT_PREFS.autoUpdate
          : true,
      fps: typeof parsed.fps === "number" ? Math.min(144, Math.max(5, Math.round(parsed.fps))) : DEFAULT_PREFS.fps,
      bitrateKbps:
        typeof parsed.bitrateKbps === "number"
          ? Math.min(50000, Math.max(500, Math.round(parsed.bitrateKbps)))
          : DEFAULT_PREFS.bitrateKbps,
      privacyWallpaper:
        typeof parsed.privacyWallpaper === "string" &&
        (VALID_PRIVACY_WALLPAPER_IDS as readonly string[]).includes(parsed.privacyWallpaper)
          ? (parsed.privacyWallpaper as PrivacyWallpaperId)
          : DEFAULT_PREFS.privacyWallpaper,
      assistConnectMethod: ["code", "same_account_and_code"].includes(parsed.assistConnectMethod)
        ? parsed.assistConnectMethod
        : DEFAULT_PREFS.assistConnectMethod,
      customAssistCode:
        typeof parsed.customAssistCode === "string" &&
        /^[A-Za-z0-9]{4,16}$/.test(parsed.customAssistCode.trim())
          ? parsed.customAssistCode.trim()
          : "",
      assistAuthMode: (() => {
        const hasValidCustom =
          typeof parsed.customAssistCode === "string" &&
          /^[A-Za-z0-9]{4,16}$/.test(parsed.customAssistCode.trim());
        if (parsed.assistAuthMode === "custom_fixed") {
          return hasValidCustom ? "custom_fixed" : "temp_only";
        }
        // Legacy "same_account_or_temp" is folded into temp_only: same-account peers
        // now always bypass the code, so the two modes are identical.
        return parsed.assistAuthMode === "temp_only" || parsed.assistAuthMode === "same_account_or_temp"
          ? "temp_only"
          : DEFAULT_PREFS.assistAuthMode;
      })(),
      clientLockPinHash:
        typeof parsed.clientLockPinHash === "string" && parsed.clientLockPinHash.startsWith("v1:")
          ? parsed.clientLockPinHash
          : "",
      clientLockEnabled:
        Boolean(parsed.clientLockEnabled) &&
        typeof parsed.clientLockPinHash === "string" &&
        parsed.clientLockPinHash.startsWith("v1:"),
      shareInstalledApps:
        typeof parsed.shareInstalledApps === "boolean"
          ? parsed.shareInstalledApps
          : DEFAULT_PREFS.shareInstalledApps,
      shareWallpaper:
        typeof parsed.shareWallpaper === "boolean"
          ? parsed.shareWallpaper
          : DEFAULT_PREFS.shareWallpaper,
      allowAnonymousTelemetry:
        typeof parsed.allowAnonymousTelemetry === "boolean"
          ? parsed.allowAnonymousTelemetry
          : DEFAULT_PREFS.allowAnonymousTelemetry,
      downloadDir:
        typeof parsed.downloadDir === "string" && validateLocalDirPath(parsed.downloadDir).ok
          ? parsed.downloadDir.trim()
          : "",
      localOnlyShortcuts: safeLocalShortcuts,
      functionShortcuts: mergedShortcuts,
      macKeyMapping: macMap,
      proxy,
    };
  } catch {
    return { ...DEFAULT_PREFS };
  }
}

export function loadSafeQuickLaunches(
  storageGet: (key: string) => string | null
): Record<string, QuickLaunchItem[]> {
  try {
    const raw = storageGet("qlink_quick_launch_v1");
    if (!raw) return {};
    const parsed = JSON.parse(raw);
    if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) return {};
    const out: Record<string, QuickLaunchItem[]> = {};
    const validKinds = new Set(["app", "desktop", "privacy", "view_only", "gamepad", "shell", "files", "forward"]);
    for (const [devId, items] of Object.entries(parsed)) {
      if (!Array.isArray(items)) continue;
      out[devId] = items
        .filter(
          (it): it is QuickLaunchItem =>
            Boolean(it) &&
            typeof it === "object" &&
            typeof it.id === "string" &&
            typeof it.name === "string" &&
            it.name.trim().length > 0 &&
            validKinds.has(it.kind)
        )
        .slice(0, 24);
    }
    return out;
  } catch {
    return {};
  }
}

export function loadSafePartnerFavorites(
  storageGet: (key: string) => string | null
): SavedPartnerFavorite[] {
  try {
    const raw = storageGet("qlink_partner_favorites_v1");
    if (!raw) return [];
    const parsed = JSON.parse(raw);
    if (!Array.isArray(parsed)) return [];
    return parsed
      .filter(
        (it): it is SavedPartnerFavorite =>
          Boolean(it) &&
          typeof it === "object" &&
          typeof it.id === "string" &&
          normalizeAndValidateDeviceId(it.id).ok &&
          typeof it.alias === "string" &&
          it.alias.trim().length > 0
      )
      .slice(0, 64);
  } catch {
    return [];
  }
}

export function compareVersionStrings(a: string, b: string): number {
  const parse = (v: string): { nums: number[]; preRank: number; preNum: number } | null => {
    const trimmed = v.trim();
    const m = /^(\d{1,4}(?:\.\d{1,4}){0,3})(?:-([a-zA-Z]+)\.?(\d+)?)?$/.exec(trimmed);
    if (!m) return null;
    const nums = m[1].split(".").map((n) => Number(n));
    // Release (no suffix) > pre-release (-devN / -rcN / -labN) for the same numeric base;
    // within pre-releases, compare numeric suffix (-dev2 > -dev1 / -dev).
    const preRank = m[2] ? 0 : 1;
    const preNum = m[3] ? Number(m[3]) : m[2] ? 1 : 0;
    return { nums, preRank, preNum };
  };
  const pa = parse(a);
  const pb = parse(b);
  if (!pa || !pb) return 0;
  for (let i = 0; i < Math.max(pa.nums.length, pb.nums.length); i++) {
    const d = (pa.nums[i] ?? 0) - (pb.nums[i] ?? 0);
    if (d !== 0) return d > 0 ? 1 : -1;
  }
  if (pa.preRank !== pb.preRank) return pa.preRank > pb.preRank ? 1 : -1;
  if (pa.preNum !== pb.preNum) return pa.preNum > pb.preNum ? 1 : -1;
  return 0;
}
