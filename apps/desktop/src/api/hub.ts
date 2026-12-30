import { invoke } from "@tauri-apps/api/core";
import { currentTraceId, devRecord, getAppChannelInfo, isDevChannelSync } from "../utils/devTelemetry";

export const DEFAULT_HUB_HTTP = "https://8.156.41.13";

export function isAdminUser(user?: Pick<AccountUser, "username" | "email" | "is_admin"> | null): boolean {
  return Boolean(user?.is_admin);
}

export interface InstalledDesktopApp {
  name: string;
  target: string;
  icon?: string;
}

export interface AccountUser {
  id: string;
  username: string;
  display_name: string;
  email?: string;
  email_verified?: boolean;
  phone?: string;
  phone_verified?: boolean;
  is_admin?: boolean;
  bio?: string;
  avatar?: string;
  has_password?: boolean;
  totp_enabled?: boolean;
  recovery_codes_remaining?: number;
  created_at_ms: number;
}

export interface HubHealth {
  status: string;
  service: string;
  version?: string;
  latest_client_version?: string;
  online_hosts: number;
  allow_pure_relay?: boolean;
  allow_cf_relay?: boolean;
  stun: string;
  wechat_enabled: boolean;
  email_otp_enabled: boolean;
  sms_otp_enabled: boolean;
  email_provider?: string | null;
  sms_provider?: string | null;
  latencyMs: number;
}

export interface DeviceHardware {
  cpu?: string;
  gpu?: string;
  ram_gb?: number;
  os_version?: string;
  screen?: string;
  lan_ip?: string;
}

export interface SystemProfile extends DeviceHardware {
  wallpaper_b64: string;
}

export interface AccountDevice {
  device_id: string;
  short_id: string;
  hostname: string;
  os_name: string;
  alias: string;
  mac_address: string;
  allow_control: boolean;
  is_favorite: boolean;
  wallpaper_b64?: string;
  assets_hash?: string;
  hardware?: DeviceHardware | null;
  installed_apps?: InstalledDesktopApp[];
  online: boolean;
  host_online?: boolean;
  in_control?: boolean;
  controlled_by_id?: string;
  controlled_by_name?: string;
  control_since_ms?: number;
  bound_at_ms: number;
  last_seen_ms: number;
}

export interface ControlNudge {
  id: string;
  from_device_id: string;
  from_name: string;
  created_at_ms: number;
}

export interface ControlSessionResult {
  ok: boolean;
  in_control?: boolean;
  busy?: boolean;
  controlled_by_id?: string;
  controlled_by_name?: string;
  error?: string;
  nudges?: ControlNudge[];
}

export interface NudgeDeviceResult {
  ok: boolean;
  free?: boolean;
  controlled_by_name?: string;
  message?: string;
  error?: string;
}

export interface LocalDeviceInfo {
  device_id: string;
  hostname: string;
  os_name: string;
  lan_ips: string[];
  identity_path: string;
  host_running: boolean;
  local_hub_running: boolean;
  assist_code: string;
  prevent_sleep?: boolean;
}

export interface StunProbeResult {
  server: string;
  mapped: string;
  rtt_ms: number;
}

export interface NetworkDiagReport {
  nat_type: string;
  is_symmetric_nat: boolean;
  lan_v4: string[];
  public_v6: string[];
  physical_gateways: string[];
  upnp_mapped?: string | null;
  stun_results: StunProbeResult[];
  overlay_nics_detected: string[];
  overlay_policy_enabled: boolean;
  phone_hotspot?: string | null;
  tun_bypass_if_index?: number | null;
  p2p_verdict: string;
  recommendations: string[];
}

export interface RemoteDirEntry {
  name: string;
  is_dir: boolean;
  size: number;
  modified_unix_s?: number;
}

export interface MobileDirResult {
  path: string;
  entries: RemoteDirEntry[];
  permission_needed?: boolean;
}

export interface LocalDirResult {
  path: string;
  entries: RemoteDirEntry[];
}

export interface ViewerLaunchOptions {
  hub_ws_url: string;
  target_device_id: string;
  assist_code?: string;
  force_relay?: boolean;
  disallow_pure_relay?: boolean;
  gamepad?: boolean;
  mic?: boolean;
  privacy_screen?: boolean;
  privacy_wallpaper?: string;
  mute_host?: boolean;
  no_clipboard?: boolean;
  clipboard_dir?: string;
  clipboard_block_sensitive?: boolean;
  view_only?: boolean;
  forwards?: string[];
  keymap_json?: string;
  download_dir?: string;
  proxy_url?: string;
  fps?: number;
  bitrate_kbps?: number;
  auto_quality?: boolean;
  force_takeover?: boolean;
}

export interface HostLaunchOptions {
  hub_ws_url: string;
  assist_code?: string;
  auto_quality?: boolean;
  fps: number;
  bitrate_kbps: number;
  privacy_screen: boolean;
  privacy_wallpaper?: string;
  mute_host: boolean;
  clipboard: boolean;
  clipboard_dir?: string;
  clipboard_block_sensitive?: boolean;
  gamepad: boolean;
  software_encoder: boolean;
  file_transfer?: boolean;
  allow_remote_assist?: boolean;
  require_assist_code?: boolean;
  download_dir?: string;
  proxy_url?: string;
  auto_headless_vdd?: boolean;
}

export interface VddStatusSnapshot {
  status: "not_installed" | "ready" | "active" | "error";
  backend: "qlink-idd" | "parsec-vdd" | "mtt-vdd" | "none";
  active_count: number;
  solo_mode_active: boolean;
  render_gpu_name: string;
  render_gpu_luid: string;
  active_monitor_uids: string[];
  last_error?: string | null;
}

export interface ProxyTestReport {
  ok: boolean;
  latency_ms: number;
  detail: string;
}

export interface DeviceUnlockConfig {
  enabled: boolean;
  has_password: boolean;
}

export interface HostServiceStatus {
  installed: boolean;
  running: boolean;
  state: string;
  service_name: string;
}

export interface WindowsSystemReadiness {
  is_windows: boolean;
  is_elevated: boolean;
  host_service: HostServiceStatus;
  host_running_as_system: boolean;
  sas_policy_enabled: boolean;
  firewall_rule_present: boolean;
  vdd_installed: boolean;
  vdd_status: string;
  rollback_available: boolean;
  rollback_version?: string | null;
}

export function formatShortId(raw: string): string {
  const digits = (raw || "").replace(/\D/g, "");
  if (digits.length === 9) {
    return `${digits.slice(0, 3)} ${digits.slice(3, 6)} ${digits.slice(6, 9)}`;
  }
  return raw || "---";
}

export function normalizeHttpBase(raw: string): string {
  const trimmed = raw.trim().replace(/\/+$/, "");
  if (!trimmed) return DEFAULT_HUB_HTTP;
  if (trimmed.startsWith("ws://")) {
    return "http://" + trimmed.slice(5).replace(/\/ws$/, "");
  }
  if (trimmed.startsWith("wss://")) {
    return "https://" + trimmed.slice(6).replace(/\/ws$/, "");
  }
  if (trimmed.startsWith("http://") || trimmed.startsWith("https://")) {
    return trimmed;
  }
  return `https://${trimmed}`;
}

export function httpToWsUrl(httpBase: string): string {
  const base = normalizeHttpBase(httpBase);
  if (base.startsWith("https://")) {
    return `wss://${base.slice(8)}/ws`;
  }
  return `ws://${base.slice(7)}/ws`;
}

export class HubHttpError extends Error {
  readonly status: number;
  readonly code?: string;
  constructor(status: number, message: string, code?: string) {
    super(message);
    this.status = status;
    this.code = code;
  }
}

interface SignedRequestHeaders {
  timestamp: string;
  nonce: string;
  device_id: string;
  pubkey_hex: string;
  signature_hex: string;
}

export interface PowChallenge {
  challenge_id: string;
  prefix: string;
  difficulty: number;
  expires_at: number;
  sig: string;
}

function bytesToHex(bytes: Uint8Array): string {
  let out = "";
  for (let i = 0; i < bytes.length; i++) {
    out += bytes[i].toString(16).padStart(2, "0");
  }
  return out;
}

async function sha256HexBytes(data: Uint8Array): Promise<string> {
  const buf = new Uint8Array(data).buffer as ArrayBuffer;
  const digest = await crypto.subtle.digest("SHA-256", buf);
  return bytesToHex(new Uint8Array(digest));
}

async function sha256HexStr(text: string): Promise<string> {
  return sha256HexBytes(new TextEncoder().encode(text));
}

function countLeadingZeroBits(hex: string): number {
  let bits = 0;
  for (let i = 0; i < hex.length; i++) {
    const nibble = parseInt(hex[i], 16);
    if (nibble === 0) {
      bits += 4;
      continue;
    }
    if (nibble < 2) bits += 3;
    else if (nibble < 4) bits += 2;
    else if (nibble < 8) bits += 1;
    break;
  }
  return bits;
}

/**
 * Solves a server-issued cryptographic Proof-of-Work challenge (leading zero bits of SHA-256).
 * Used automatically when a Hub responds with `428 captcha_required` in self-hosted mode.
 */
export async function solvePowChallenge(challenge: PowChallenge): Promise<string> {
  const maxAttempts = 2_000_000;
  for (let nonce = 0; nonce < maxAttempts; nonce++) {
    const candidate = `${challenge.prefix}:${nonce}`;
    const digest = await sha256HexStr(candidate);
    if (countLeadingZeroBits(digest) >= challenge.difficulty) {
      return String(nonce);
    }
  }
  throw new Error("安全人机校验计算超时，请重试");
}

async function buildRequestSecurityHeaders(
  method: string,
  path: string,
  bodyStr: string
): Promise<Record<string, string>> {
  const bodySha256 = await sha256HexStr(bodyStr);
  const pathOnly = path.split("?")[0] || "/";
  if (typeof window !== "undefined" && "__TAURI_INTERNALS__" in window) {
    try {
      const signed = await invoke<SignedRequestHeaders>("sign_api_request", {
        method,
        path: pathOnly,
        bodySha256,
      });
      return {
        "X-Qlink-Timestamp": signed.timestamp,
        "X-Qlink-Nonce": signed.nonce,
        "X-Qlink-Device-Id": signed.device_id,
        "X-Qlink-Pubkey": signed.pubkey_hex,
        "X-Qlink-Signature": signed.signature_hex,
        "X-Qlink-Body-Sha256": bodySha256,
      };
    } catch {
      // Fall through to unsigned timestamp+nonce headers if Tauri command unavailable
    }
  }
  const nonceBuf = new Uint8Array(16);
  crypto.getRandomValues(nonceBuf);
  return {
    "X-Qlink-Timestamp": String(Math.floor(Date.now() / 1000)),
    "X-Qlink-Nonce": bytesToHex(nonceBuf),
    "X-Qlink-Body-Sha256": bodySha256,
  };
}

export async function hubCaptchaChallenge(hubHttp: string): Promise<PowChallenge> {
  const base = normalizeHttpBase(hubHttp);
  const resp = await fetch(`${base}/api/captcha/challenge`, { method: "GET" });
  const data = await resp.json().catch(() => ({}));
  if (!resp.ok) {
    throw new HubHttpError(resp.status, data?.error || `获取安全挑战失败 (${resp.status})`);
  }
  return data as PowChallenge;
}

async function apiFetch<T>(
  hubHttp: string,
  path: string,
  opts: RequestInit = {},
  token?: string,
  retriedCaptcha = false
): Promise<T> {
  const base = normalizeHttpBase(hubHttp);
  const method = (opts.method || "GET").toUpperCase();
  const pathOnly = path.split("?")[0] || "/";
  const traceId = currentTraceId();
  const startedAt = performance.now();
  const bodyStr = typeof opts.body === "string" ? opts.body : "";
  const secHeaders = await buildRequestSecurityHeaders(method, path, bodyStr);
  const headers: Record<string, string> = {
    "Content-Type": "application/json",
    ...secHeaders,
    ...(opts.headers as Record<string, string> | undefined),
  };
  if (token) {
    headers["Authorization"] = `Bearer ${token}`;
  }
  let resp: Response;
  const ac = !opts.signal && typeof AbortController !== "undefined" ? new AbortController() : null;
  const timeoutId = ac ? setTimeout(() => ac.abort(), 12_000) : null;
  try {
    resp = await fetch(`${base}${path}`, {
      ...opts,
      method,
      headers,
      signal: opts.signal ?? ac?.signal,
    });
  } catch (err) {
    devRecord(
      "ERROR",
      "http.api",
      `${method} ${pathOnly}`,
      "err",
      performance.now() - startedAt,
      { error: err instanceof Error ? err.message : String(err) },
      traceId
    );
    throw err;
  } finally {
    if (timeoutId) clearTimeout(timeoutId);
  }
  const data = await resp.json().catch(() => ({}));

  // Automatic seamless PoW captcha upgrade when backend risk engine requests challenge (HTTP 428)
  if (resp.status === 428 && !retriedCaptcha && data?.challenge_mode === "pow") {
    devRecord("WARN", "http.api", `${method} ${pathOnly}:pow_challenge`, "ok", performance.now() - startedAt, { status: 428 }, traceId);
    const challenge: PowChallenge = data.challenge || (await hubCaptchaChallenge(hubHttp));
    const powNonce = await solvePowChallenge(challenge);
    const nextHeaders: Record<string, string> = {
      ...(opts.headers as Record<string, string> | undefined),
      "X-Qlink-Pow-Id": challenge.challenge_id,
      "X-Qlink-Pow-Prefix": challenge.prefix,
      "X-Qlink-Pow-Difficulty": String(challenge.difficulty),
      "X-Qlink-Pow-Expires": String(challenge.expires_at),
      "X-Qlink-Pow-Sig": challenge.sig,
      "X-Qlink-Pow-Nonce": powNonce,
    };
    return apiFetch<T>(hubHttp, path, { ...opts, headers: nextHeaders }, token, true);
  }

  const dur = performance.now() - startedAt;
  if (!resp.ok) {
    devRecord(
      resp.status >= 500 ? "ERROR" : "WARN",
      "http.api",
      `${method} ${pathOnly}`,
      "err",
      dur,
      { status: resp.status, code: data?.code, error: data?.error },
      traceId
    );
    throw new HubHttpError(resp.status, data?.error || `请求失败 (${resp.status})`, data?.code);
  }
  devRecord("INFO", "http.api", `${method} ${pathOnly}`, "ok", dur, { status: resp.status }, traceId);
  return data as T;
}

export interface UpdatePlatformAsset {
  url: string;
  sha256?: string;
  size?: number;
}

export interface UpdateManifest {
  version: string;
  min_version?: string;
  ed25519_sig?: string;
  notes?: string;
  mandatory?: boolean;
  windows?: UpdatePlatformAsset;
  android?: UpdatePlatformAsset;
  ios?: UpdatePlatformAsset;
}

export interface PendingUpdateTask {
  manifest: UpdateManifest;
  current_version: string;
  dark: boolean;
}

export async function hubLatestUpdate(hubHttp: string): Promise<UpdateManifest> {
  const base = normalizeHttpBase(hubHttp);
  const ch = await getAppChannelInfo().catch(() => null);
  if (ch?.is_lab || ch?.channel === "lab") {
    return {
      version: "",
      notes: "当前为 Qlink Lab 内测实验版（仅本地保留，已禁用云端更新覆盖）",
      mandatory: false,
    };
  }
  const isDev = Boolean(ch?.is_dev || isDevChannelSync());
  const endpoint = isDev ? "/api/update/dev" : "/api/update/latest";
  if (isDev) {
    try {
      const res = await fetch(`${base}${endpoint}`, { method: "GET", cache: "no-store" });
      if (res.ok) {
        const data = (await res.json()) as UpdateManifest;
        if (data && typeof data.version === "string" && data.version.trim()) {
          return { ...data, mandatory: false };
        }
      }
    } catch {
      // ignore
    }
    return { version: "", notes: "当前无 Dev 通道新版本", mandatory: false };
  }

  // Hard rule: production OTA pulls strictly from GitHub Releases (never Aliyun ECS).
  // 1. Primary: Native Rust WinHTTP fetch — bypasses WebView2 CORS on GitHub Releases 302 redirects
  //    and honors Windows system proxy settings automatically!
  const githubManifestUrl =
    "https://github.com/Bireo/Qlink/releases/latest/download/update-manifest.json";
  try {
    const rawJson = await invoke<string>("fetch_update_manifest", {
      urls: [githubManifestUrl],
    });
    const data = JSON.parse(rawJson) as UpdateManifest;
    if (data && typeof data.version === "string" && data.version.trim()) {
      return { ...data, mandatory: false };
    }
  } catch {
    // Fall through to GitHub REST API (CORS-enabled)
  }

  // 2. Secondary: Official GitHub Releases REST API (supports CORS directly in WebView2)
  const parseGithubReleaseApi = (rel: {
    tag_name?: string;
    body?: string;
    assets?: Array<{ name?: string; browser_download_url?: string; size?: number }>;
  }): UpdateManifest | null => {
    const ver = (rel.tag_name || "").replace(/^v/i, "").trim();
    if (!ver) return null;
    const winAsset = (rel.assets || []).find(
      (a) => typeof a.name === "string" && /^Qlink_.*_x64-setup\.exe$/i.test(a.name)
    );
    return {
      version: ver,
      notes: (rel.body || "").trim(),
      mandatory: false,
      windows: winAsset?.browser_download_url
        ? {
            url: winAsset.browser_download_url,
            size: winAsset.size,
          }
        : undefined,
    };
  };

  try {
    const rawApi = await invoke<string>("fetch_update_manifest", {
      urls: ["https://api.github.com/repos/Bireo/Qlink/releases/latest"],
    });
    const parsed = parseGithubReleaseApi(JSON.parse(rawApi));
    if (parsed) return parsed;
  } catch {
    // Try browser fetch as last resort (GitHub API sends Access-Control-Allow-Origin: *)
  }

  try {
    const res = await fetch("https://api.github.com/repos/Bireo/Qlink/releases/latest", {
      method: "GET",
      cache: "no-store",
      headers: { Accept: "application/vnd.github+json" },
    });
    if (res.ok) {
      const parsed = parseGithubReleaseApi(await res.json());
      if (parsed) return parsed;
    }
  } catch {
    // ignore
  }

  throw new Error("无法连接 GitHub 更新源，请检查网络后重试");
}

export async function hubHealth(hubHttp: string): Promise<HubHealth> {
  const start = performance.now();
  const res = await apiFetch<Omit<HubHealth, "latencyMs">>(hubHttp, "/health", { method: "GET" });
  const latencyMs = Math.max(1, Math.round(performance.now() - start));
  return { ...res, latencyMs };
}

export async function hubSetRelayPolicy(
  hubHttp: string,
  token: string,
  patch: { allow_pure_relay?: boolean; allow_cf_relay?: boolean }
): Promise<{ ok: boolean; allow_pure_relay: boolean; allow_cf_relay: boolean }> {
  return apiFetch(
    hubHttp,
    "/api/admin/relay-policy",
    {
      method: "POST",
      body: JSON.stringify(patch),
    },
    token
  );
}

export async function hubRegister(
  hubHttp: string,
  username: string,
  password: string,
  displayName?: string,
  opts?: { code?: string; channel?: "sms" | "email" }
): Promise<{ token: string; user: AccountUser }> {
  return apiFetch(hubHttp, "/api/auth/register", {
    method: "POST",
    body: JSON.stringify({
      username,
      password,
      display_name: displayName,
      code: opts?.code || undefined,
      channel: opts?.channel || undefined,
    }),
  });
}

export async function hubLogin(
  hubHttp: string,
  username: string,
  password: string,
  totpCode?: string
): Promise<{ token: string; user: AccountUser }> {
  return apiFetch(hubHttp, "/api/auth/login", {
    method: "POST",
    body: JSON.stringify({
      username,
      password,
      totp_code: totpCode?.trim() || undefined,
    }),
  });
}

export async function hubSendCode(
  hubHttp: string,
  account: string,
  opts?: { channel?: "sms" | "email"; purpose?: "login" | "reset" }
): Promise<{
  ok: boolean;
  channel: "sms" | "email";
  provider?: string;
  masked_target?: string;
  expires_in_sec: number;
}> {
  return apiFetch(hubHttp, "/api/auth/send-code", {
    method: "POST",
    body: JSON.stringify({
      account,
      channel: opts?.channel,
      purpose: opts?.purpose ?? "login",
    }),
  });
}

export async function hubLoginCode(
  hubHttp: string,
  account: string,
  code: string,
  channel?: "sms" | "email",
  totpCode?: string
): Promise<{ token: string; user: AccountUser }> {
  return apiFetch(hubHttp, "/api/auth/login-code", {
    method: "POST",
    body: JSON.stringify({
      account,
      code,
      channel,
      totp_code: totpCode?.trim() || undefined,
    }),
  });
}

export async function hubResetPassword(
  hubHttp: string,
  account: string,
  code: string,
  newPassword: string,
  totpCode?: string
): Promise<{ token: string; user: AccountUser }> {
  return apiFetch(hubHttp, "/api/auth/reset-password", {
    method: "POST",
    body: JSON.stringify({
      account,
      code,
      new_password: newPassword,
      totp_code: totpCode?.trim() || undefined,
    }),
  });
}

export async function hubUpdateProfile(
  hubHttp: string,
  token: string,
  displayName: string,
  extra?: { bio?: string; avatar?: string }
): Promise<{ user: AccountUser }> {
  return apiFetch(
    hubHttp,
    "/api/account/profile",
    {
      method: "PATCH",
      body: JSON.stringify({
        display_name: displayName,
        ...(extra?.bio !== undefined ? { bio: extra.bio } : {}),
        ...(extra?.avatar !== undefined ? { avatar: extra.avatar } : {}),
      }),
    },
    token
  );
}

export async function hubChangePassword(
  hubHttp: string,
  token: string,
  currentPassword: string,
  newPassword: string
): Promise<{ token: string; user: AccountUser }> {
  return apiFetch(
    hubHttp,
    "/api/account/password",
    {
      method: "POST",
      body: JSON.stringify({ current_password: currentPassword, new_password: newPassword }),
    },
    token
  );
}

export async function hubSendBindCode(
  hubHttp: string,
  token: string,
  target: string,
  channel?: "sms" | "email"
): Promise<{ ok: boolean; channel: "sms" | "email"; masked_target?: string; expires_in_sec: number }> {
  return apiFetch(
    hubHttp,
    "/api/account/send-bind-code",
    { method: "POST", body: JSON.stringify({ target, channel }) },
    token
  );
}

export async function hubVerifyBind(
  hubHttp: string,
  token: string,
  target: string,
  code: string,
  channel?: "sms" | "email"
): Promise<{ user: AccountUser }> {
  return apiFetch(
    hubHttp,
    "/api/account/verify-bind",
    { method: "POST", body: JSON.stringify({ target, code, channel }) },
    token
  );
}

export interface AccountSessionInfo {
  sid: string;
  created_at_ms: number;
  exp_secs: number;
}

export async function hubListSessions(
  hubHttp: string,
  token: string
): Promise<{ sessions: AccountSessionInfo[] }> {
  return apiFetch(hubHttp, "/api/account/sessions", { method: "GET" }, token);
}

export async function hubRevokeSession(
  hubHttp: string,
  token: string,
  sid: string
): Promise<{ ok: boolean; revoked: boolean }> {
  return apiFetch(
    hubHttp,
    `/api/account/sessions/${encodeURIComponent(sid)}`,
    { method: "DELETE" },
    token
  );
}

export async function hubTotpSetup(
  hubHttp: string,
  token: string
): Promise<{ secret: string; otpauth_uri: string }> {
  return apiFetch(hubHttp, "/api/account/2fa/setup", { method: "POST" }, token);
}

export async function hubTotpConfirm(
  hubHttp: string,
  token: string,
  code: string
): Promise<{
  ok: boolean;
  totp_enabled: boolean;
  recovery_codes?: string[];
  recovery_codes_remaining?: number;
}> {
  return apiFetch(
    hubHttp,
    "/api/account/2fa/confirm",
    { method: "POST", body: JSON.stringify({ code }) },
    token
  );
}

export async function hubTotpRegenerateRecovery(
  hubHttp: string,
  token: string,
  code: string
): Promise<{
  ok: boolean;
  recovery_codes: string[];
  recovery_codes_remaining: number;
}> {
  return apiFetch(
    hubHttp,
    "/api/account/2fa/recovery-codes",
    { method: "POST", body: JSON.stringify({ code }) },
    token
  );
}

export async function hubTotpDisable(
  hubHttp: string,
  token: string,
  code: string
): Promise<{ ok: boolean; totp_enabled: boolean }> {
  return apiFetch(
    hubHttp,
    "/api/account/2fa/disable",
    { method: "POST", body: JSON.stringify({ code }) },
    token
  );
}

export async function hubLogoutAll(hubHttp: string, token: string): Promise<{ ok: boolean }> {
  return apiFetch(hubHttp, "/api/auth/logout-all", { method: "POST" }, token);
}

export async function hubQrCreate(
  hubHttp: string,
  deviceName: string,
  osName = "Windows"
): Promise<{ qr_id: string; poll_secret: string; qr_uri: string; expires_at_ms: number }> {
  return apiFetch(hubHttp, "/api/auth/qr/create", {
    method: "POST",
    body: JSON.stringify({ device_name: deviceName, os_name: osName }),
  });
}

export async function hubQrStatus(
  hubHttp: string,
  qrId: string,
  pollSecret: string
): Promise<{
  status: "pending" | "scanned" | "confirmed" | "expired";
  token?: string;
  user?: AccountUser;
}> {
  return apiFetch(
    hubHttp,
    `/api/auth/qr/status?qr_id=${encodeURIComponent(qrId)}&poll_secret=${encodeURIComponent(pollSecret)}`,
    { method: "GET" }
  );
}

export async function hubMe(
  hubHttp: string,
  token: string
): Promise<{ user: AccountUser }> {
  return apiFetch(hubHttp, "/api/auth/me", { method: "GET" }, token);
}

export async function hubRefreshToken(
  hubHttp: string,
  token: string
): Promise<{ token: string; user: AccountUser }> {
  return apiFetch(hubHttp, "/api/auth/refresh", { method: "POST" }, token);
}

export async function hubBindDevice(
  hubHttp: string,
  token: string,
  payload: {
    device_id: string;
    hostname: string;
    os_name: string;
    alias?: string;
    allow_control?: boolean;
    mac_address?: string;
    wallpaper_b64?: string;
    hardware?: DeviceHardware;
    installed_apps?: InstalledDesktopApp[];
  }
): Promise<{ device: AccountDevice }> {
  return apiFetch(hubHttp, "/api/devices/bind", { method: "POST", body: JSON.stringify(payload) }, token);
}

interface DeviceAssetsCacheEntry {
  assets_hash: string;
  wallpaper_b64: string;
  installed_apps: InstalledDesktopApp[];
}

const deviceListEtagCache = new Map<
  string,
  {
    etag: string;
    result: { user: AccountUser; stun: string; allow_pure_relay?: boolean; allow_cf_relay?: boolean; devices: AccountDevice[] };
  }
>();
const deviceAssetsMemCache = new Map<string, DeviceAssetsCacheEntry>();

function readCachedDeviceAssets(deviceId: string, assetsHash: string): DeviceAssetsCacheEntry | null {
  const mem = deviceAssetsMemCache.get(deviceId);
  if (mem && mem.assets_hash === assetsHash) return mem;
  try {
    const raw = localStorage.getItem(`qlink_dev_assets_${deviceId}`);
    if (!raw) return null;
    const parsed = JSON.parse(raw) as DeviceAssetsCacheEntry;
    if (parsed && parsed.assets_hash === assetsHash) {
      deviceAssetsMemCache.set(deviceId, parsed);
      return parsed;
    }
  } catch {
    // ignore storage errors
  }
  return null;
}

function writeCachedDeviceAssets(deviceId: string, entry: DeviceAssetsCacheEntry): void {
  deviceAssetsMemCache.set(deviceId, entry);
  try {
    localStorage.setItem(`qlink_dev_assets_${deviceId}`, JSON.stringify(entry));
  } catch {
    // ignore quota errors
  }
}

async function fetchDeviceAssets(
  hubHttp: string,
  token: string,
  deviceId: string
): Promise<DeviceAssetsCacheEntry | null> {
  try {
    const res = await apiFetch<{
      device_id: string;
      assets_hash: string;
      wallpaper_b64?: string;
      installed_apps?: InstalledDesktopApp[];
    }>(hubHttp, `/api/devices/${encodeURIComponent(deviceId)}/assets`, { method: "GET" }, token);
    const entry: DeviceAssetsCacheEntry = {
      assets_hash: res.assets_hash || "",
      wallpaper_b64: res.wallpaper_b64 || "",
      installed_apps: Array.isArray(res.installed_apps) ? res.installed_apps : [],
    };
    if (entry.assets_hash) {
      writeCachedDeviceAssets(deviceId, entry);
    }
    return entry;
  } catch {
    return null;
  }
}

export async function hubListMyDevices(
  hubHttp: string,
  token: string
): Promise<{ user: AccountUser; stun: string; allow_pure_relay?: boolean; allow_cf_relay?: boolean; devices: AccountDevice[] }> {
  const base = normalizeHttpBase(hubHttp);
  const path = "/api/devices/mine?lite=1";
  const cacheKey = `${base}|${token}`;
  const cached = deviceListEtagCache.get(cacheKey);
  const secHeaders = await buildRequestSecurityHeaders("GET", "/api/devices/mine", "");
  const headers: Record<string, string> = {
    "Content-Type": "application/json",
    ...secHeaders,
    Authorization: `Bearer ${token}`,
  };
  if (cached?.etag) {
    headers["If-None-Match"] = cached.etag;
  }
  const ac = typeof AbortController !== "undefined" ? new AbortController() : null;
  const timeoutId = ac ? setTimeout(() => ac.abort(), 12_000) : null;
  let resp: Response;
  try {
    resp = await fetch(`${base}${path}`, { method: "GET", headers, signal: ac?.signal });
  } finally {
    if (timeoutId) clearTimeout(timeoutId);
  }
  if (resp.status === 304 && cached) {
    return cached.result;
  }
  const data = await resp.json().catch(() => ({}));
  if (!resp.ok) {
    throw new HubHttpError(resp.status, data?.error || `请求失败 (${resp.status})`, data?.code);
  }
  const rawDevices: AccountDevice[] = Array.isArray(data?.devices) ? data.devices : [];
  const hydrated = await Promise.all(
    rawDevices.map(async (dev) => {
      const hash = (dev.assets_hash || "").trim();
      if (!hash) return dev;
      const hit = readCachedDeviceAssets(dev.device_id, hash) ?? (await fetchDeviceAssets(hubHttp, token, dev.device_id));
      if (!hit) return dev;
      return {
        ...dev,
        wallpaper_b64: hit.wallpaper_b64 || dev.wallpaper_b64 || "",
        installed_apps: hit.installed_apps.length > 0 ? hit.installed_apps : dev.installed_apps,
      };
    })
  );
  const result = {
    user: data.user as AccountUser,
    stun: (data.stun as string) || "",
    allow_pure_relay: typeof data.allow_pure_relay === "boolean" ? data.allow_pure_relay : undefined,
    allow_cf_relay: typeof data.allow_cf_relay === "boolean" ? data.allow_cf_relay : undefined,
    devices: hydrated,
  };
  const nextEtag = resp.headers.get("ETag");
  if (nextEtag) {
    deviceListEtagCache.set(cacheKey, { etag: nextEtag, result });
  }
  return result;
}

export async function hubUpdateDevice(
  hubHttp: string,
  token: string,
  deviceId: string,
  payload: { alias?: string; allow_control?: boolean; mac_address?: string; is_favorite?: boolean }
): Promise<{ ok?: boolean; device?: AccountDevice }> {
  return apiFetch(
    hubHttp,
    `/api/devices/${encodeURIComponent(deviceId)}`,
    { method: "PATCH", body: JSON.stringify(payload) },
    token
  );
}

export async function hubUnbindDevice(
  hubHttp: string,
  token: string,
  deviceId: string
): Promise<{ removed: boolean }> {
  const encoded = encodeURIComponent(deviceId);
  try {
    return await apiFetch(hubHttp, `/api/devices/${encoded}`, { method: "DELETE" }, token);
  } catch {
    return apiFetch(
      hubHttp,
      `/api/devices/${encoded}/unbind`,
      { method: "POST", body: JSON.stringify({}) },
      token
    );
  }
}

export interface IncomingHostSession {
  session_id: string;
  viewer_device_id: string;
  sender_name: string;
  same_account: boolean;
  connected_at_ms: number;
}

export async function hubControlSession(
  hubHttp: string,
  token: string,
  targetDeviceId: string,
  action: "acquire" | "heartbeat" | "release" | "force_disconnect",
  controllerDeviceId: string,
  controllerName: string
): Promise<ControlSessionResult> {
  const path = `/api/devices/${encodeURIComponent(targetDeviceId)}/control-session`;
  const bodyStr = JSON.stringify({
    action,
    controller_device_id: controllerDeviceId,
    controller_name: controllerName,
  });
  const startedAt = performance.now();
  const traceId = currentTraceId();
  const secHeaders = await buildRequestSecurityHeaders("POST", path, bodyStr);
  const res = await fetch(`${normalizeHttpBase(hubHttp)}${path}`, {
    method: "POST",
    headers: {
      "Content-Type": "application/json",
      ...secHeaders,
      Authorization: `Bearer ${token}`,
    },
    body: bodyStr,
  });
  const data = (await res.json().catch(() => ({}))) as ControlSessionResult;
  if (res.status === 409) {
    devRecord("WARN", "http.api", `POST control-session:${action}`, "err", performance.now() - startedAt, { status: 409, busy: true }, traceId);
    return { ...data, ok: false, busy: true };
  }
  if (!res.ok) {
    devRecord("ERROR", "http.api", `POST control-session:${action}`, "err", performance.now() - startedAt, { status: res.status, error: data.error }, traceId);
    throw new Error(data.error || `HTTP ${res.status}`);
  }
  if (action !== "heartbeat") {
    devRecord("INFO", "http.api", `POST control-session:${action}`, "ok", performance.now() - startedAt, { status: res.status }, traceId);
  }
  return data;
}

export async function hubNudgeDevice(
  hubHttp: string,
  token: string,
  targetDeviceId: string,
  fromDeviceId: string,
  fromName: string
): Promise<NudgeDeviceResult> {
  const path = `/api/devices/${encodeURIComponent(targetDeviceId)}/nudge`;
  const bodyStr = JSON.stringify({
    from_device_id: fromDeviceId,
    from_name: fromName,
  });
  const secHeaders = await buildRequestSecurityHeaders("POST", path, bodyStr);
  const res = await fetch(`${normalizeHttpBase(hubHttp)}${path}`, {
    method: "POST",
    headers: {
      "Content-Type": "application/json",
      ...secHeaders,
      Authorization: `Bearer ${token}`,
    },
    body: bodyStr,
  });
  const data = (await res.json().catch(() => ({}))) as NudgeDeviceResult;
  if (!res.ok) {
    throw new Error(data.error || data.message || `HTTP ${res.status}`);
  }
  return data;
}

export interface PowerDeviceResult {
  ok: boolean;
  delivered?: boolean;
  action?: string;
  message?: string;
  error?: string;
}

export async function hubPowerDevice(
  hubHttp: string,
  token: string,
  targetDeviceId: string,
  action: "shutdown" | "reboot",
  fromDeviceId?: string
): Promise<PowerDeviceResult> {
  const path = `/api/devices/${encodeURIComponent(targetDeviceId)}/power`;
  const bodyStr = JSON.stringify({
    action,
    from_device_id: fromDeviceId || "",
  });
  const secHeaders = await buildRequestSecurityHeaders("POST", path, bodyStr);
  const ctrl = new AbortController();
  const timer = setTimeout(() => ctrl.abort(), 12_000);
  try {
    const res = await fetch(`${normalizeHttpBase(hubHttp)}${path}`, {
      method: "POST",
      headers: {
        "Content-Type": "application/json",
        ...secHeaders,
        Authorization: `Bearer ${token}`,
      },
      body: bodyStr,
      signal: ctrl.signal,
    });
    const data = (await res.json().catch(() => ({}))) as PowerDeviceResult;
    if (!res.ok) {
      throw new Error(data.error || data.message || `HTTP ${res.status}`);
    }
    return data;
  } finally {
    clearTimeout(timer);
  }
}

async function mobileFilePost<T>(
  hubHttp: string,
  token: string,
  endpoint: string,
  targetDeviceId: string,
  path: string
): Promise<T> {
  const ac = typeof AbortController !== "undefined" ? new AbortController() : null;
  const timer = ac ? setTimeout(() => ac.abort(), 25_000) : null;
  try {
    return await apiFetch<T>(
      hubHttp,
      endpoint,
      {
        method: "POST",
        body: JSON.stringify({ target_device_id: targetDeviceId, path }),
        signal: ac?.signal,
      },
      token
    );
  } finally {
    if (timer) clearTimeout(timer);
  }
}

export function mobileListDir(
  hubHttp: string,
  token: string,
  targetDeviceId: string,
  path: string
): Promise<MobileDirResult> {
  return mobileFilePost<MobileDirResult>(
    hubHttp,
    token,
    "/api/mobile-files/list",
    targetDeviceId,
    path
  );
}

export function mobileMkdir(
  hubHttp: string,
  token: string,
  targetDeviceId: string,
  path: string
): Promise<{ ok: boolean }> {
  return mobileFilePost<{ ok: boolean }>(
    hubHttp,
    token,
    "/api/mobile-files/mkdir",
    targetDeviceId,
    path
  );
}

export function mobileDelete(
  hubHttp: string,
  token: string,
  targetDeviceId: string,
  path: string
): Promise<{ ok: boolean }> {
  return mobileFilePost<{ ok: boolean }>(
    hubHttp,
    token,
    "/api/mobile-files/delete",
    targetDeviceId,
    path
  );
}

export interface DiagExportResult {
  path: string;
  bytes: number;
  host_events: number;
}

const QUIET_POLL_IPC = new Set([
  "get_incoming_host_sessions",
  "get_active_viewer_targets",
  "get_local_device_info",
]);

async function auditedInvoke<T>(cmd: string, args?: Record<string, unknown>): Promise<T> {
  if (!isDevChannelSync() || cmd.startsWith("dev_") || cmd === "get_app_channel") {
    return invoke<T>(cmd, args);
  }
  const startedAt = performance.now();
  const traceId = currentTraceId();
  try {
    const out = await invoke<T>(cmd, args);
    if (!QUIET_POLL_IPC.has(cmd)) {
      devRecord("INFO", "ipc.tauri", cmd, "ok", performance.now() - startedAt, undefined, traceId);
    }
    return out;
  } catch (err) {
    devRecord(
      "ERROR",
      "ipc.tauri",
      cmd,
      "err",
      performance.now() - startedAt,
      { error: err instanceof Error ? err.message : String(err).slice(0, 300) },
      traceId
    );
    throw err;
  }
}

export const native = {
  getLocalDeviceInfo: () => auditedInvoke<LocalDeviceInfo>("get_local_device_info"),
  getSystemProfile: () => auditedInvoke<SystemProfile>("get_system_profile"),
  listInstalledDesktopApps: () => auditedInvoke<InstalledDesktopApp[]>("list_installed_desktop_apps"),
  launchLocalDesktopApp: (target: string) => auditedInvoke<void>("launch_local_desktop_app", { target }),
  refreshAssistCode: () => auditedInvoke<string>("refresh_assist_code"),
  setAssistCode: (code: string) => auditedInvoke<string>("set_assist_code", { code }),
  getAutostart: () => auditedInvoke<boolean>("get_autostart"),
  setAutostart: (enabled: boolean) => auditedInvoke<void>("set_autostart", { enabled }),
  saveAuthSession: (token: string, user: AccountUser, hubHttp?: string) =>
    auditedInvoke<void>("save_auth_session", { token, user, hubHttp: hubHttp ?? null }),
  loadAuthSession: () =>
    auditedInvoke<{ token: string; user: AccountUser; hub_http?: string; saved_at_unix?: number } | null>(
      "load_auth_session"
    ),
  clearAuthSession: () => auditedInvoke<void>("clear_auth_session"),
  getDeviceUnlockConfig: (deviceId: string) =>
    auditedInvoke<DeviceUnlockConfig>("get_device_unlock_config", { deviceId }),
  setDeviceUnlockConfig: (deviceId: string, enabled: boolean, password?: string | null) =>
    auditedInvoke<void>("set_device_unlock_config", {
      deviceId,
      enabled,
      password: password === undefined ? null : password,
    }),
  setPreventSleep: (enabled: boolean) => auditedInvoke<boolean>("set_prevent_sleep", { enabled }),
  setCloseAction: (action: "quit" | "minimize") => auditedInvoke<void>("set_close_action", { action }),
  hideToTray: async () => {
    try {
      await auditedInvoke<void>("hide_to_tray");
      return true;
    } catch {
      return false;
    }
  },
  showUpdaterWindow: async () => {
    try {
      await auditedInvoke<void>("show_updater_window");
    } catch {}
  },
  getDefaultDownloadDir: () => auditedInvoke<string>("get_default_download_dir"),
  ensureLocalFolder: (path: string) => auditedInvoke<string>("ensure_local_folder", { path }),
  openLocalFolder: (path: string) => auditedInvoke<void>("open_local_folder", { path }),
  listLocalDir: (localDir: string) => auditedInvoke<LocalDirResult>("list_local_dir", { localDir }),
  pickLocalFiles: () => auditedInvoke<string[]>("pick_local_files"),
  getLocalMacAddresses: () => auditedInvoke<string[]>("get_local_mac_addresses"),
  toggleWindowVisibility: () => auditedInvoke<boolean>("toggle_window_visibility"),
  setWindowCompact: (compact: boolean) => auditedInvoke<void>("set_window_compact", { compact }),
  getSystemDarkTheme: () => auditedInvoke<boolean>("get_system_dark_theme"),
  setWindowThemeBg: (dark: boolean, followSystem = false) =>
    auditedInvoke<boolean>("set_window_theme_bg", { dark, followSystem }),
  startLocalHub: (publicHost?: string) =>
    auditedInvoke<string>("start_local_hub", { publicHost: publicHost ?? null }),
  stopLocalHub: () => auditedInvoke<void>("stop_local_hub"),
  startHostDaemon: (opts: HostLaunchOptions) => auditedInvoke<void>("start_host_daemon", { opts }),
  stopHostDaemon: () => auditedInvoke<void>("stop_host_daemon"),
  getHostServiceStatus: () => auditedInvoke<HostServiceStatus>("get_host_service_status"),
  getWindowsSystemReadiness: () =>
    auditedInvoke<WindowsSystemReadiness>("get_windows_system_readiness"),
  installHostService: (opts?: HostLaunchOptions | null) =>
    auditedInvoke<HostServiceStatus>("install_host_service", { opts: opts ?? null }),
  uninstallHostService: () => auditedInvoke<HostServiceStatus>("uninstall_host_service"),
  openWindowsMicPrivacySettings: () => auditedInvoke<void>("open_windows_mic_privacy_settings"),
  getVddStatus: () => auditedInvoke<VddStatusSnapshot>("get_vdd_status"),
  emergencyRestoreVdd: () => auditedInvoke<void>("emergency_restore_vdd"),
  setLocalShortId: (shortId: string) => auditedInvoke<void>("set_local_short_id", { shortId }),
  getIncomingHostSessions: () => auditedInvoke<IncomingHostSession[]>("get_incoming_host_sessions"),
  disconnectIncomingControl: (viewerDeviceId?: string) =>
    auditedInvoke<boolean>("disconnect_incoming_control", { viewerDeviceId: viewerDeviceId ?? null }),
  launchViewer: (opts: ViewerLaunchOptions) => auditedInvoke<void>("launch_viewer", { opts }),
  getActiveViewerTargets: () => auditedInvoke<string[]>("get_active_viewer_targets"),
  notifyViewerNudge: (targetDeviceId: string, fromName: string) =>
    auditedInvoke<boolean>("notify_viewer_nudge", { targetDeviceId, fromName }),
  launchRemoteShell: (
    hubWsUrl: string,
    targetDeviceId: string,
    sessionId: string,
    assistCode?: string,
    proxyUrl?: string
  ) =>
    auditedInvoke<void>("launch_remote_shell", {
      hubWsUrl,
      targetDeviceId,
      sessionId,
      assistCode: assistCode ?? null,
      proxyUrl: proxyUrl ?? null,
    }),
  remoteListDir: (
    hubWsUrl: string,
    targetDeviceId: string,
    remoteDir: string,
    assistCode?: string,
    proxyUrl?: string
  ) =>
    auditedInvoke<RemoteDirEntry[]>("remote_list_dir", {
      hubWsUrl,
      targetDeviceId,
      remoteDir,
      assistCode: assistCode ?? null,
      proxyUrl: proxyUrl ?? null,
    }),
  remoteDownloadFile: (
    hubWsUrl: string,
    targetDeviceId: string,
    remotePath: string,
    localPath: string,
    assistCode?: string,
    proxyUrl?: string,
    progressTag?: string
  ) =>
    auditedInvoke<string>("remote_download_file", {
      hubWsUrl,
      targetDeviceId,
      remotePath,
      localPath,
      assistCode: assistCode ?? null,
      proxyUrl: proxyUrl ?? null,
      tag: progressTag ?? null,
    }),
  remoteUploadFile: (
    hubWsUrl: string,
    targetDeviceId: string,
    localPath: string,
    remotePath: string,
    assistCode?: string,
    proxyUrl?: string,
    progressTag?: string
  ) =>
    auditedInvoke<string>("remote_upload_file", {
      hubWsUrl,
      targetDeviceId,
      localPath,
      remotePath,
      assistCode: assistCode ?? null,
      proxyUrl: proxyUrl ?? null,
      tag: progressTag ?? null,
    }),
  mobileDownloadFile: (
    hubHttp: string,
    token: string,
    targetDeviceId: string,
    remotePath: string,
    localSavePath: string,
    progressTag?: string
  ) =>
    auditedInvoke<number>("mobile_download_file", {
      hubHttp,
      token,
      targetDeviceId,
      remotePath,
      localSavePath,
      tag: progressTag ?? null,
    }),
  mobileUploadFile: (
    hubHttp: string,
    token: string,
    targetDeviceId: string,
    remoteDir: string,
    localFilePath: string,
    progressTag?: string
  ) =>
    auditedInvoke<number>("mobile_upload_file", {
      hubHttp,
      token,
      targetDeviceId,
      remoteDir,
      localFilePath,
      tag: progressTag ?? null,
    }),
  remoteLockHost: (
    hubWsUrl: string,
    targetDeviceId: string,
    assistCode?: string,
    proxyUrl?: string
  ) =>
    auditedInvoke<void>("remote_lock_host", {
      hubWsUrl,
      targetDeviceId,
      assistCode: assistCode ?? null,
      proxyUrl: proxyUrl ?? null,
    }),
  downloadUpdateFile: (urls: string[], fileName: string, expectedSize?: number) =>
    auditedInvoke<number>("download_update_file", {
      urls,
      fileName,
      expectedSize: expectedSize ?? null,
    }),
  openExternalUrl: (url: string) => auditedInvoke<void>("open_external_url", { url }),
  beginUpdateDownload: (fileName: string) =>
    auditedInvoke<string>("begin_update_download", { fileName }),
  appendUpdateChunk: (fileName: string, chunkBase64: string) =>
    auditedInvoke<number>("append_update_chunk", { fileName, chunkBase64 }),
  launchStandaloneUpdater: (manifest: UpdateManifest, currentVersion: string, dark: boolean) =>
    auditedInvoke<void>("launch_standalone_updater", {
      manifest,
      currentVersion,
      dark,
    }),
  getPendingUpdateTask: () => auditedInvoke<PendingUpdateTask | null>("get_pending_update_task"),
  cancelUpdaterAndRestoreMain: () => auditedInvoke<void>("cancel_updater_and_restore_main"),
  commitAndLaunchUpdate: (
    fileName: string,
    expectedSha256?: string,
    dark?: boolean,
    manifestVersion?: string,
    manifestMinVersion?: string,
    manifestSigHex?: string
  ) =>
    auditedInvoke<void>("commit_and_launch_update", {
      fileName,
      expectedSha256: expectedSha256 || null,
      dark: typeof dark === "boolean" ? dark : null,
      manifestVersion: manifestVersion || null,
      manifestMinVersion: manifestMinVersion || null,
      manifestSigHex: manifestSigHex || null,
    }),
  getRollbackSlot: () => auditedInvoke<Record<string, unknown> | null>("get_rollback_slot"),
  rollbackToPreviousVersion: () => auditedInvoke<string>("rollback_to_previous_version"),
  sendWol: (mac: string, hubWsUrl?: string, relayDeviceId?: string, proxyUrl?: string) =>
    auditedInvoke<void>("send_wol", {
      mac,
      hubWsUrl: hubWsUrl ?? null,
      relayDeviceId: relayDeviceId ?? null,
      proxyUrl: proxyUrl ?? null,
    }),
  testProxyConnectivity: (proxyUrl: string, targetHttpUrl?: string) =>
    auditedInvoke<ProxyTestReport>("test_proxy_connectivity", {
      proxyUrl,
      targetHttpUrl: targetHttpUrl ?? null,
    }),
  runNetworkDiag: (proxyUrl?: string) =>
    auditedInvoke<NetworkDiagReport>("run_network_diag", { proxyUrl: proxyUrl ?? null }),
  exportDiagnosticsBundle: (proxyUrl?: string) =>
    auditedInvoke<DiagExportResult>("export_diagnostics_bundle", { proxyUrl: proxyUrl ?? null }),
};
