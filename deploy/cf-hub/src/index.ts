import { legacyReleaseRedirect } from "./release-redirect";
import { DurableObject } from "cloudflare:workers";
import {
  classifyOtpTarget,
  detectEmailProvider,
  detectSmsProvider,
  dispatchEmailOtp,
  dispatchSmsOtp,
  GatewayEnv,
  GatewayNotConfiguredError,
  OtpChannel,
  OtpPurpose,
} from "./otp-gateways";
import {
  canonicalConnectRequestMessage,
  deriveDeviceIdFromPubkey,
  encodeAllowControlSync,
  encodeConnectReject,
  encodeForceDisconnect,
  encodeHostGrantEcho,
  encodePong,
  encodeRegisterAck,
  encodeRemotePower,
  fieldString,
  getBytesField,
  getStringField,
  getVarintField,
  isConnectRequestForceRelay,
  parseFields,
  stampConnectRequestSameAccount,
  verifyEd25519Signature,
  wrapEnvelope,
  concatBytes,
} from "./proto";
import {
  checkControlLeaseConflict,
  evictDeviceEverywhere,
  findOnlineHostById,
  handleCfConnectRequest,
  ProtoAdapter,
  pushAllowControlSyncToOnlineHost,
  pushForceDisconnectToOnlineHost,
  verifyBindDevicePop,
} from "./signaling-policy";

const CF_PROTO_ADAPTER: ProtoAdapter = {
  parseFields,
  getStringField,
  getBytesField,
  getVarintField,
  encodeConnectReject,
  encodeForceDisconnect,
  encodeAllowControlSync,
  canonicalConnectRequestMessage,
  verifyEd25519Signature,
  deriveDeviceIdFromPubkey,
  isConnectRequestForceRelay,
  replaceTargetDeviceId,
  stampConnectRequestSameAccount,
};

export const HUB_VERSION = "2.0.0";
export const LATEST_CLIENT_VERSION = "2.0.0";

export interface Env extends GatewayEnv {
  QLINK_HUB: DurableObjectNamespace<QlinkHubDO>;
  QLINK_RELAY?: DurableObjectNamespace<QlinkRelayDO>;
  QLINK_CF_RELAY_HMAC_SECRET?: string;
  QLINK_CF_RELAY_HMAC_SECRET_PREV?: string;
  QLINK_ALLOW_CF_RELAY?: string;
  PUBLIC_STUN_ADDR?: string;
  WECHAT_APP_ID?: string;
  WECHAT_APP_SECRET?: string;
  QLINK_ADMIN_EMAILS?: string;
  QLINK_ALLOWED_ORIGINS?: string;
  QLINK_REQUIRE_SIGNATURE?: string;
  QLINK_REQUIRE_CAPTCHA_REGISTER?: string;
  QLINK_POW_DIFFICULTY?: string;
  TURNSTILE_SECRET_KEY?: string;
}

interface AccountRow {
  id: string;
  username: string;
  display_name: string;
  salt_hex: string;
  hash_hex: string;
  email: string;
  email_verified: number;
  phone: string;
  phone_verified: number;
  token_version: number;
  bio?: string;
  avatar?: string;
  created_at_ms: number;
}

export interface AccountPublic {
  id: string;
  username: string;
  display_name: string;
  email: string;
  email_verified: boolean;
  phone: string;
  phone_verified: boolean;
  is_admin: boolean;
  bio: string;
  avatar: string;
  created_at_ms: number;
}

function isAdminIdentity(env: Env, username?: string, email?: string): boolean {
  const raw = (env.QLINK_ADMIN_EMAILS || "").trim();
  if (!raw) return false;
  const admins = new Set(
    raw
      .split(",")
      .map((s) => s.trim().toLowerCase())
      .filter(Boolean)
  );
  const u = (username || "").trim().toLowerCase();
  const e = (email || "").trim().toLowerCase();
  return (Boolean(u) && admins.has(u)) || (Boolean(e) && admins.has(e));
}

interface WsMeta {
  kind: "host" | "viewer";
  deviceId?: string;
  hostname?: string;
  osName?: string;
  sessionId?: string;
  targetDeviceId?: string;
}

const TOKEN_TTL_SECS = 30 * 24 * 3600;
const OTP_TTL_MS = 5 * 60 * 1000;
const OTP_COOLDOWN_MS = 30 * 1000;
const OTP_MAX_ATTEMPTS = 5;
const QR_TTL_MS = 120 * 1000;
const CONTROL_LEASE_TTL_MS = 12 * 1000;
const CONTROL_NUDGE_TTL_MS = 30 * 1000;
const CONTROL_NUDGE_COOLDOWN_MS = 4 * 1000;

const te = new TextEncoder();
const td = new TextDecoder();

const DEFAULT_ALLOWED_ORIGINS = [
  "tauri://localhost",
  "http://tauri.localhost",
  "https://tauri.localhost",
  "http://localhost:1420",
  "http://127.0.0.1:1420",
];

function resolveAllowedOrigin(request?: Request, env?: Env): string | null {
  const origin = request?.headers.get("Origin")?.trim().replace(/\/+$/, "");
  if (!origin) return null;
  const rawList = env?.QLINK_ALLOWED_ORIGINS?.trim();
  const allowed = rawList
    ? rawList.split(",").map((s) => s.trim().replace(/\/+$/, "")).filter(Boolean)
    : DEFAULT_ALLOWED_ORIGINS;
  return allowed.some((a) => a === "*" || a.toLowerCase() === origin.toLowerCase()) ? origin : null;
}

function corsHeaders(request?: Request, env?: Env): Record<string, string> {
  const headers: Record<string, string> = {
    "Access-Control-Allow-Methods": "GET, POST, PATCH, DELETE, OPTIONS",
    "Access-Control-Allow-Headers":
      "Authorization, Content-Type, X-Qlink-Timestamp, X-Qlink-Nonce, X-Qlink-Device-Id, X-Qlink-Pubkey, X-Qlink-Signature, X-Qlink-Body-Sha256, X-Qlink-Captcha-Token, X-Qlink-Pow-Id, X-Qlink-Pow-Prefix, X-Qlink-Pow-Difficulty, X-Qlink-Pow-Expires, X-Qlink-Pow-Sig, X-Qlink-Pow-Nonce",
    "Cache-Control": "no-store, max-age=0",
    "X-Content-Type-Options": "nosniff",
    "X-Frame-Options": "DENY",
    "Referrer-Policy": "no-referrer",
    "Strict-Transport-Security": "max-age=31536000; includeSubDomains; preload",
    "Permissions-Policy": "geolocation=(), microphone=(), camera=()",
  };
  const allowedOrigin = resolveAllowedOrigin(request, env);
  if (allowedOrigin) {
    headers["Access-Control-Allow-Origin"] = allowedOrigin;
    headers["Vary"] = "Origin";
  }
  return headers;
}

function jsonResp(data: unknown, status = 200): Response {
  return new Response(JSON.stringify(data), {
    status,
    headers: { "Content-Type": "application/json; charset=utf-8", ...corsHeaders() },
  });
}

function toHex(buf: Uint8Array): string {
  return Array.from(buf)
    .map((b) => b.toString(16).padStart(2, "0"))
    .join("");
}

function fromHex(hex: string): Uint8Array {
  if (hex.length % 2 !== 0) return new Uint8Array(0);
  const out = new Uint8Array(hex.length / 2);
  for (let i = 0; i < out.length; i++) {
    out[i] = parseInt(hex.slice(i * 2, i * 2 + 2), 16);
  }
  return out;
}

function toBase64Url(bytes: Uint8Array): string {
  let bin = "";
  for (const b of bytes) bin += String.fromCharCode(b);
  return btoa(bin).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/g, "");
}

function fromBase64Url(str: string): Uint8Array {
  const pad = str.length % 4 === 0 ? "" : "=".repeat(4 - (str.length % 4));
  const bin = atob(str.replace(/-/g, "+").replace(/_/g, "/") + pad);
  const out = new Uint8Array(bin.length);
  for (let i = 0; i < bin.length; i++) out[i] = bin.charCodeAt(i);
  return out;
}

function ctEqual(a: Uint8Array, b: Uint8Array): boolean {
  if (a.length !== b.length) return false;
  let diff = 0;
  for (let i = 0; i < a.length; i++) diff |= a[i] ^ b[i];
  return diff === 0;
}

async function hashSecret(salt: Uint8Array, secret: string): Promise<Uint8Array> {
  const key = await crypto.subtle.importKey("raw", te.encode(secret), "PBKDF2", false, [
    "deriveBits",
  ]);
  const bits = await crypto.subtle.deriveBits(
    { name: "PBKDF2", salt, iterations: 100_000, hash: "SHA-256" },
    key,
    256
  );
  return new Uint8Array(bits);
}

async function sha256(data: Uint8Array): Promise<Uint8Array> {
  return new Uint8Array(await crypto.subtle.digest("SHA-256", data));
}

async function hmacSha256(secret: Uint8Array, data: Uint8Array): Promise<Uint8Array> {
  const key = await crypto.subtle.importKey(
    "raw",
    secret,
    { name: "HMAC", hash: "SHA-256" },
    false,
    ["sign"]
  );
  return new Uint8Array(await crypto.subtle.sign("HMAC", key, data));
}

function normalizeAccount(raw: string): string {
  const u = raw.trim().toLowerCase().replace(/\s+/g, "");
  if (u.length < 3 || u.length > 64) {
    throw new Error("账号/手机号/邮箱长度需为 3~64 个字符");
  }
  if (!/^[a-z0-9@._+-]+$/.test(u)) {
    throw new Error("仅支持手机号、邮箱或字母数字组合");
  }
  return u;
}

function generateNumericCode(digits: number): string {
  const arr = crypto.getRandomValues(new Uint32Array(digits));
  let out = "";
  for (let i = 0; i < digits; i++) {
    out += String(arr[i] % 10);
  }
  return out;
}

async function deriveShortId(deviceId: string): Promise<string> {
  const digest = await sha256(te.encode(`qlink-short-id:${deviceId}`));
  const n =
    ((digest[0] << 24) | (digest[1] << 16) | (digest[2] << 8) | digest[3]) >>> 0;
  const nine = 100_000_000 + (n % 899_999_999);
  return String(nine);
}

function replaceTargetDeviceId(rawReqBytes: Uint8Array, resolvedDeviceId: string): Uint8Array {
  const fields = parseFields(rawReqBytes).filter((f) => f.fieldNum !== 2);
  const parts = fields.map((f) => f.rawSlice);
  parts.push(fieldString(2, resolvedDeviceId));
  return concatBytes(...parts);
}

const RELAY_MAX_CAP_KBPS = 10_240;
const RELAY_MIN_CAP_KBPS = 64;
const RELAY_MAX_EXP_WINDOW_SEC = 240;
const RELAY_MAX_FRAME_BYTES = 2048;
const RELAY_MAX_MSGS_PER_SEC = 1800;
const RELAY_RECONNECT_WINDOW_MS = 60_000;
const RELAY_MAX_CONNECTS_PER_MIN = 6;
const RELAY_IDLE_TIMEOUT_MS = 60_000;
const RELAY_MAX_LIFETIME_MS = 14_400_000;

async function verifyCfRelayTokenV2(
  secrets: string[],
  sid: string,
  role: string,
  expStr: string,
  capStr: string,
  sigHex: string
): Promise<number | null> {
  const validSecrets = secrets.map((s) => s.trim()).filter((s) => s.length > 0);
  if (
    validSecrets.length === 0 ||
    !/^[a-zA-Z0-9_-]{16,64}$/.test(sid) ||
    (role !== "h" && role !== "v") ||
    !/^[0-9]{9,12}$/.test(expStr) ||
    !/^[0-9]{1,5}$/.test(capStr) ||
    !/^[0-9a-f]{64}$/i.test(sigHex)
  ) {
    return null;
  }
  const exp = Number(expStr);
  const capKbps = Number(capStr);
  const nowSec = Math.floor(Date.now() / 1000);
  if (
    !Number.isSafeInteger(exp) ||
    exp < nowSec ||
    exp > nowSec + RELAY_MAX_EXP_WINDOW_SEC ||
    !Number.isInteger(capKbps) ||
    capKbps < RELAY_MIN_CAP_KBPS ||
    capKbps > RELAY_MAX_CAP_KBPS
  ) {
    return null;
  }
  const given = fromHex(sigHex.toLowerCase());
  if (given.length !== 32) return null;
  const payload = te.encode(`QLINK-CF-RELAY-V2:${sid}:${role}:${exp}:${capKbps}`);
  for (const secret of validSecrets) {
    const mac = await hmacSha256(te.encode(secret), payload);
    if (ctEqual(mac, given)) {
      return capKbps;
    }
  }
  return null;
}

export default {
  async fetch(request: Request, env: Env): Promise<Response> {
    const url = new URL(request.url);
    // SEC-5: Handle /ws-relay BEFORE CORS/OPTIONS so Access-Control-Allow-Origin is NEVER emitted
    // on relay endpoints and `sig` query parameters are NEVER logged.
    if (url.pathname === "/ws-relay" || url.pathname === "/api/qlink/ws-relay") {
      const relaySecHeaders = {
        "Cache-Control": "no-store",
        "X-Content-Type-Options": "nosniff",
      };
      if (request.headers.get("Upgrade")?.toLowerCase() !== "websocket") {
        return new Response("Upgrade required", { status: 426, headers: relaySecHeaders });
      }
      const signedParamKeys = ["sid", "role", "exp", "cap", "sig"] as const;
      const paramsUnique = signedParamKeys.every((k) => url.searchParams.getAll(k).length === 1);
      const sid = url.searchParams.get("sid") || "";
      const role = url.searchParams.get("role") || "";
      const exp = url.searchParams.get("exp") || "";
      const cap = url.searchParams.get("cap") || "";
      const sig = url.searchParams.get("sig") || "";
      const secrets = [
        env.QLINK_CF_RELAY_HMAC_SECRET || "",
        env.QLINK_CF_RELAY_HMAC_SECRET_PREV || "",
      ];
      const verifiedCap =
        env.QLINK_RELAY && paramsUnique
          ? await verifyCfRelayTokenV2(secrets, sid, role, exp, cap, sig)
          : null;
      if (verifiedCap === null) {
        return new Response("Forbidden", { status: 403, headers: relaySecHeaders });
      }
      const stub = env.QLINK_RELAY!.get(env.QLINK_RELAY!.idFromName(`relay:${sid}`));
      return stub.fetch(request);
    }
    if (request.method === "OPTIONS") {
      return new Response(null, { status: 204, headers: corsHeaders(request, env) });
    }
    const redirect = legacyReleaseRedirect(request.method, url);
    if (redirect) return redirect;
    const stub = env.QLINK_HUB.get(env.QLINK_HUB.idFromName("global-hub-v2"));
    const resp = await stub.fetch(request);
    if (resp.status === 101) return resp;
    const out = new Response(resp.body, resp);
    const secHeaders = corsHeaders(request, env);
    for (const [k, v] of Object.entries(secHeaders)) {
      out.headers.set(k, v);
    }
    if (!secHeaders["Access-Control-Allow-Origin"]) {
      out.headers.delete("Access-Control-Allow-Origin");
    }
    return out;
  },
};

export class QlinkHubDO extends DurableObject<Env> {
  private sql: SqlStorage;
  private serverSecret: Uint8Array;

  private getAllowPureRelay(): boolean {
    const row = this.sql
      .exec(`SELECT v FROM meta WHERE k = 'allow_pure_relay'`)
      .toArray()[0] as { v: string } | undefined;
    if (!row) return false;
    return row.v === "true" || row.v === "1";
  }

  private setAllowPureRelay(allow: boolean): boolean {
    this.sql.exec(
      `INSERT OR REPLACE INTO meta (k, v) VALUES ('allow_pure_relay', ?)`,
      allow ? "true" : "false"
    );
    return allow;
  }

  private getAllowCfRelay(): boolean {
    const row = this.sql
      .exec(`SELECT v FROM meta WHERE k = 'allow_cf_relay'`)
      .toArray()[0] as { v: string } | undefined;
    if (!row) {
      const envVal = (this.env.QLINK_ALLOW_CF_RELAY || "").trim().toLowerCase();
      return envVal === "1" || envVal === "true" || envVal === "on" || envVal === "yes";
    }
    return row.v === "true" || row.v === "1";
  }

  private setAllowCfRelay(allow: boolean): boolean {
    this.sql.exec(
      `INSERT OR REPLACE INTO meta (k, v) VALUES ('allow_cf_relay', ?)`,
      allow ? "true" : "false"
    );
    return allow;
  }

  constructor(ctx: DurableObjectState, env: Env) {
    super(ctx, env);
    this.sql = ctx.storage.sql;
    this.sql.exec(`
      CREATE TABLE IF NOT EXISTS meta (
        k TEXT PRIMARY KEY,
        v TEXT NOT NULL
      );
      CREATE TABLE IF NOT EXISTS accounts (
        id TEXT PRIMARY KEY,
        username TEXT UNIQUE NOT NULL,
        display_name TEXT NOT NULL,
        salt_hex TEXT NOT NULL,
        hash_hex TEXT NOT NULL,
        created_at_ms INTEGER NOT NULL
      );
      CREATE TABLE IF NOT EXISTS devices (
        device_id TEXT PRIMARY KEY,
        owner_account_id TEXT NOT NULL,
        hostname TEXT NOT NULL,
        os_name TEXT NOT NULL,
        alias TEXT NOT NULL,
        mac_address TEXT NOT NULL,
        allow_control INTEGER NOT NULL,
        bound_at_ms INTEGER NOT NULL,
        last_seen_ms INTEGER NOT NULL
      );
      CREATE TABLE IF NOT EXISTS otp_codes (
        account TEXT PRIMARY KEY,
        code_hash_hex TEXT NOT NULL,
        salt_hex TEXT NOT NULL,
        attempts INTEGER NOT NULL,
        created_at_ms INTEGER NOT NULL,
        expires_at_ms INTEGER NOT NULL
      );
      CREATE TABLE IF NOT EXISTS qr_sessions (
        qr_id TEXT PRIMARY KEY,
        device_name TEXT NOT NULL,
        os_name TEXT NOT NULL,
        status TEXT NOT NULL,
        account_id TEXT,
        issued_token TEXT,
        created_at_ms INTEGER NOT NULL,
        expires_at_ms INTEGER NOT NULL
      );
      CREATE TABLE IF NOT EXISTS login_attempts (
        account TEXT PRIMARY KEY,
        failures INTEGER NOT NULL,
        locked_until_ms INTEGER NOT NULL
      );
      CREATE TABLE IF NOT EXISTS rate_limits (
        rl_key TEXT PRIMARY KEY,
        count INTEGER NOT NULL,
        window_start_ms INTEGER NOT NULL
      );
      CREATE TABLE IF NOT EXISTS device_controls (
        target_device_id TEXT PRIMARY KEY,
        controller_device_id TEXT NOT NULL,
        controller_name TEXT NOT NULL,
        started_at_ms INTEGER NOT NULL,
        updated_at_ms INTEGER NOT NULL
      );
      CREATE TABLE IF NOT EXISTS control_nudges (
        id TEXT PRIMARY KEY,
        target_device_id TEXT NOT NULL,
        from_device_id TEXT NOT NULL,
        from_name TEXT NOT NULL,
        created_at_ms INTEGER NOT NULL
      );
      CREATE TABLE IF NOT EXISTS ip_blacklist (
        ip TEXT PRIMARY KEY,
        reason TEXT NOT NULL,
        banned_until_ms INTEGER NOT NULL,
        strikes INTEGER NOT NULL DEFAULT 1
      );
      CREATE TABLE IF NOT EXISTS risk_scores (
        ip TEXT PRIMARY KEY,
        score INTEGER NOT NULL,
        window_start_ms INTEGER NOT NULL,
        strikes INTEGER NOT NULL DEFAULT 0
      );
      CREATE TABLE IF NOT EXISTS used_nonces (
        nonce TEXT PRIMARY KEY,
        seen_at_ms INTEGER NOT NULL
      );
      CREATE TABLE IF NOT EXISTS used_challenges (
        challenge_id TEXT PRIMARY KEY,
        seen_at_ms INTEGER NOT NULL
      );
      CREATE TABLE IF NOT EXISTS security_audit_logs (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        ts_ms INTEGER NOT NULL,
        event_type TEXT NOT NULL,
        ip TEXT NOT NULL,
        path TEXT NOT NULL,
        detail TEXT NOT NULL,
        risk_score INTEGER NOT NULL,
        action TEXT NOT NULL
      );
      CREATE TABLE IF NOT EXISTS account_sessions (
        sid TEXT PRIMARY KEY,
        account_id TEXT NOT NULL,
        device_id TEXT,
        created_at_ms INTEGER NOT NULL,
        exp_secs INTEGER NOT NULL
      );
      CREATE TABLE IF NOT EXISTS revoked_sessions (
        sid TEXT PRIMARY KEY,
        account_id TEXT NOT NULL,
        revoked_at_ms INTEGER NOT NULL
      );
      CREATE TABLE IF NOT EXISTS connect_req_replays (
        replay_key TEXT PRIMARY KEY,
        seen_at_sec INTEGER NOT NULL
      );
    `);

    // Forward-compatible column additions for existing deployments
    const migrations = [
      `ALTER TABLE devices ADD COLUMN short_id TEXT NOT NULL DEFAULT ''`,
      `ALTER TABLE devices ADD COLUMN is_favorite INTEGER NOT NULL DEFAULT 0`,
      `ALTER TABLE devices ADD COLUMN wallpaper_b64 TEXT NOT NULL DEFAULT ''`,
      `ALTER TABLE devices ADD COLUMN hardware_json TEXT NOT NULL DEFAULT ''`,
      `ALTER TABLE devices ADD COLUMN installed_apps_json TEXT NOT NULL DEFAULT ''`,
      `ALTER TABLE qr_sessions ADD COLUMN poll_secret TEXT NOT NULL DEFAULT ''`,
      `ALTER TABLE qr_sessions ADD COLUMN scanned_by TEXT`,
      `ALTER TABLE accounts ADD COLUMN email TEXT NOT NULL DEFAULT ''`,
      `ALTER TABLE accounts ADD COLUMN email_verified INTEGER NOT NULL DEFAULT 0`,
      `ALTER TABLE accounts ADD COLUMN phone TEXT NOT NULL DEFAULT ''`,
      `ALTER TABLE accounts ADD COLUMN phone_verified INTEGER NOT NULL DEFAULT 0`,
      `ALTER TABLE accounts ADD COLUMN token_version INTEGER NOT NULL DEFAULT 1`,
      `ALTER TABLE accounts ADD COLUMN bio TEXT NOT NULL DEFAULT ''`,
      `ALTER TABLE accounts ADD COLUMN avatar TEXT NOT NULL DEFAULT ''`,
      `ALTER TABLE otp_codes ADD COLUMN channel TEXT NOT NULL DEFAULT 'email'`,
      `ALTER TABLE otp_codes ADD COLUMN purpose TEXT NOT NULL DEFAULT 'login'`,
      `ALTER TABLE otp_codes ADD COLUMN target_uid TEXT NOT NULL DEFAULT ''`,
    ];
    for (const stmt of migrations) {
      try {
        this.sql.exec(stmt);
      } catch {}
    }

    const row = this.sql.exec(`SELECT v FROM meta WHERE k = 'secret'`).toArray()[0] as
      | { v: string }
      | undefined;
    if (row?.v) {
      this.serverSecret = fromHex(row.v);
    } else {
      this.serverSecret = crypto.getRandomValues(new Uint8Array(32));
      this.sql.exec(`INSERT INTO meta (k, v) VALUES ('secret', ?)`, toHex(this.serverSecret));
    }
  }

  private getClientIp(request: Request): string {
    return (
      request.headers.get("CF-Connecting-IP") ||
      request.headers.get("X-Forwarded-For")?.split(",")[0]?.trim() ||
      "unknown"
    ).slice(0, 64);
  }

  private checkRateLimit(key: string, maxRequests: number, windowMs: number): boolean {
    const now = Date.now();
    const row = this.sql
      .exec(`SELECT count, window_start_ms FROM rate_limits WHERE rl_key = ?`, key)
      .toArray()[0] as { count: number; window_start_ms: number } | undefined;
    if (!row || now - row.window_start_ms >= windowMs) {
      this.sql.exec(
        `INSERT OR REPLACE INTO rate_limits (rl_key, count, window_start_ms) VALUES (?, 1, ?)`,
        key,
        now
      );
      return true;
    }
    if (row.count >= maxRequests) {
      return false;
    }
    this.sql.exec(`UPDATE rate_limits SET count = count + 1 WHERE rl_key = ?`, key);
    return true;
  }

  private toPublicAccount(row: Pick<
    AccountRow,
    "id" | "username" | "display_name" | "email" | "email_verified" | "phone" | "phone_verified" | "created_at_ms"
  > & { bio?: string; avatar?: string }): AccountPublic {
    const resolvedEmail = row.email || (row.username.includes("@") ? row.username : "");
    return {
      id: row.id,
      username: row.username,
      display_name: row.display_name,
      email: resolvedEmail,
      email_verified: Boolean(row.email_verified),
      phone: row.phone || (/^\+?\d{8,15}$/.test(row.username) ? row.username : ""),
      phone_verified: Boolean(row.phone_verified),
      is_admin: isAdminIdentity(this.env, row.username, resolvedEmail),
      bio: row.bio || "",
      avatar: row.avatar || "",
      created_at_ms: row.created_at_ms,
    };
  }

  private lookupAccountByIdentifier(identifier: string): AccountRow | null {
    const norm = identifier.trim().toLowerCase().replace(/\s+/g, "");
    const candidates = new Set<string>([norm]);
    if (/^1[3-9]\d{9}$/.test(norm)) {
      candidates.add(`+86${norm}`);
    } else if (/^\+861[3-9]\d{9}$/.test(norm)) {
      candidates.add(norm.slice(3));
    }
    for (const c of candidates) {
      const row = this.sql
        .exec(
          `SELECT id, username, display_name, salt_hex, hash_hex, email, email_verified, phone, phone_verified, token_version, bio, avatar, created_at_ms
           FROM accounts WHERE username = ? OR email = ? OR phone = ? LIMIT 1`,
          c,
          c,
          c
        )
        .toArray()[0] as AccountRow | undefined;
      if (row) return row;
    }
    return null;
  }

  private getOnlineHosts(): Map<string, { ws: WebSocket; meta: WsMeta }> {
    const map = new Map<string, { ws: WebSocket; meta: WsMeta }>();
    for (const ws of this.ctx.getWebSockets()) {
      // Skip CLOSING/CLOSED sockets so a retiring duplicate connection never overwrites a live host
      if (ws.readyState !== 1) continue;
      const meta = ws.deserializeAttachment() as WsMeta | null;
      if (meta?.kind === "host" && meta.deviceId) {
        map.set(meta.deviceId, { ws, meta });
      }
    }
    return map;
  }

  private findViewerBySession(sessionId: string): { ws: WebSocket; meta: WsMeta } | null {
    for (const ws of this.ctx.getWebSockets()) {
      const meta = ws.deserializeAttachment() as WsMeta | null;
      if (meta?.kind === "viewer" && meta.sessionId === sessionId) {
        return { ws, meta };
      }
    }
    return null;
  }

  private resolveTargetDeviceId(input: string): string {
    const clean = input.replace(/\s+/g, "");
    if (/^\d{9}$/.test(clean)) {
      const row = this.sql
        .exec(`SELECT device_id FROM devices WHERE short_id = ?`, clean)
        .toArray()[0] as { device_id: string } | undefined;
      if (row?.device_id) return row.device_id;
    }
    return input.trim();
  }

  private extractDeviceIdHeader(request: Request): string | null {
    const raw = (request.headers.get("X-Qlink-Device-Id") || "").trim();
    if (!raw || raw.length > 96) return null;
    return this.resolveTargetDeviceId(raw);
  }

  private async signToken(
    uid: string,
    username: string,
    tokenVersion = 1,
    deviceId?: string | null,
    preserveSid?: string
  ): Promise<string> {
    const nowSec = Math.floor(Date.now() / 1000);
    const exp = nowSec + TOKEN_TTL_SECS;
    const sid = preserveSid || toHex(crypto.getRandomValues(new Uint8Array(12)));
    const cleanDeviceId = deviceId && deviceId.trim() ? deviceId.trim().slice(0, 96) : null;
    if (!preserveSid) {
      this.sql.exec(
        `DELETE FROM account_sessions WHERE account_id = ? AND exp_secs <= ?`,
        uid,
        nowSec
      );
      this.sql.exec(
        `INSERT OR REPLACE INTO account_sessions (sid, account_id, device_id, created_at_ms, exp_secs)
         VALUES (?, ?, ?, ?, ?)`,
        sid,
        uid,
        cleanDeviceId,
        Date.now(),
        exp
      );
      this.sql.exec(
        `DELETE FROM account_sessions WHERE account_id = ? AND sid NOT IN (
           SELECT sid FROM account_sessions WHERE account_id = ? ORDER BY created_at_ms DESC LIMIT 32
         )`,
        uid,
        uid
      );
    } else if (cleanDeviceId) {
      const existing = this.sql
        .exec(`SELECT device_id FROM account_sessions WHERE sid = ? AND account_id = ?`, sid, uid)
        .toArray()[0] as { device_id: string | null } | undefined;
      if (existing) {
        if (existing.device_id !== cleanDeviceId) {
          this.sql.exec(
            `UPDATE account_sessions SET device_id = ? WHERE sid = ? AND account_id = ?`,
            cleanDeviceId,
            sid,
            uid
          );
        }
      } else {
        this.sql.exec(
          `INSERT OR REPLACE INTO account_sessions (sid, account_id, device_id, created_at_ms, exp_secs)
           VALUES (?, ?, ?, ?, ?)`,
          sid,
          uid,
          cleanDeviceId,
          Date.now(),
          exp
        );
      }
    }
    const payload = toBase64Url(
      te.encode(JSON.stringify({ uid, u: username, tv: tokenVersion, sid, exp }))
    );
    const mac = await hmacSha256(this.serverSecret, te.encode(payload));
    return `QLT1.${payload}.${toHex(mac)}`;
  }

  private async requireAccountRow(req: Request): Promise<AccountRow | null> {
    const auth = req.headers.get("Authorization") || "";
    const token = auth.startsWith("Bearer ")
      ? auth.slice(7).trim()
      : auth.startsWith("bearer ")
        ? auth.slice(7).trim()
        : "";
    if (!token) return null;
    const parts = token.split(".");
    if (parts.length !== 3 || parts[0] !== "QLT1") return null;
    try {
      const expected = await hmacSha256(this.serverSecret, te.encode(parts[1]));
      const got = fromHex(parts[2]);
      if (!ctEqual(expected, got)) return null;
      const claims = JSON.parse(td.decode(fromBase64Url(parts[1]))) as {
        uid: string;
        tv?: number;
        sid?: string;
        exp: number;
      };
      if (claims.exp < Math.floor(Date.now() / 1000)) return null;
      const row = this.sql
        .exec(
          `SELECT id, username, display_name, salt_hex, hash_hex, email, email_verified, phone, phone_verified, token_version, bio, avatar, created_at_ms
           FROM accounts WHERE id = ?`,
          claims.uid
        )
        .toArray()[0] as AccountRow | undefined;
      if (!row) return null;
      const expectedTv = row.token_version || 1;
      const claimTv = claims.tv ?? 1;
      if (claimTv !== expectedTv) return null;
      if (claims.sid) {
        const rev = this.sql
          .exec(`SELECT sid FROM revoked_sessions WHERE sid = ?`, claims.sid)
          .toArray()[0];
        if (rev) return null;
      }
      return row;
    } catch {
      return null;
    }
  }

  private async requireAccount(req: Request): Promise<AccountPublic | null> {
    const row = await this.requireAccountRow(req);
    return row ? this.toPublicAccount(row) : null;
  }

  private async ensureAccountForOtp(
    normalizedTarget: string,
    channel: OtpChannel,
    plainPhone?: string
  ): Promise<{ user: AccountPublic; tokenVersion: number }> {
    const existing = this.lookupAccountByIdentifier(normalizedTarget);
    if (existing) {
      if (channel === "email" && (!existing.email_verified || !existing.email)) {
        this.sql.exec(
          `UPDATE accounts SET email = ?, email_verified = 1 WHERE id = ?`,
          normalizedTarget,
          existing.id
        );
        existing.email = normalizedTarget;
        existing.email_verified = 1;
      } else if (channel === "sms" && (!existing.phone_verified || !existing.phone)) {
        this.sql.exec(
          `UPDATE accounts SET phone = ?, phone_verified = 1 WHERE id = ?`,
          normalizedTarget,
          existing.id
        );
        existing.phone = normalizedTarget;
        existing.phone_verified = 1;
      }
      return { user: this.toPublicAccount(existing), tokenVersion: existing.token_version || 1 };
    }

    const id = `u_${toHex(crypto.getRandomValues(new Uint8Array(8)))}`;
    const salt = crypto.getRandomValues(new Uint8Array(16));
    const randPass = toHex(crypto.getRandomValues(new Uint8Array(16)));
    const hash = await hashSecret(salt, randPass);
    const username = channel === "sms" && plainPhone ? plainPhone : normalizedTarget;
    const display =
      channel === "email"
        ? normalizedTarget.split("@")[0].slice(0, 24)
        : plainPhone
          ? `${plainPhone.slice(0, 3)}****${plainPhone.slice(-4)}`
          : normalizedTarget;
    const now = Date.now();
    const email = channel === "email" ? normalizedTarget : "";
    const emailVerified = channel === "email" ? 1 : 0;
    const phone = channel === "sms" ? normalizedTarget : "";
    const phoneVerified = channel === "sms" ? 1 : 0;

    this.sql.exec(
      `INSERT INTO accounts
       (id, username, display_name, salt_hex, hash_hex, email, email_verified, phone, phone_verified, token_version, created_at_ms)
       VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, 1, ?)`,
      id,
      username,
      display,
      toHex(salt),
      toHex(hash),
      email,
      emailVerified,
      phone,
      phoneVerified,
      now
    );
    return {
      user: {
        id,
        username,
        display_name: display,
        email,
        email_verified: Boolean(emailVerified),
        phone,
        phone_verified: Boolean(phoneVerified),
        created_at_ms: now,
      },
      tokenVersion: 1,
    };
  }

  private areSameAccount(devA: string, devB: string): boolean {
    if (!devA || !devB) return false;
    const rows = this.sql
      .exec(`SELECT device_id, owner_account_id FROM devices WHERE device_id IN (?, ?)`, devA, devB)
      .toArray() as { device_id: string; owner_account_id: string }[];
    const a = rows.find((r) => r.device_id === devA);
    const b = rows.find((r) => r.device_id === devB);
    return Boolean(a && b && a.owner_account_id === b.owner_account_id);
  }

  private getBanRecord(ip: string): { ip: string; reason: string; banned_until_ms: number; strikes: number } | null {
    const now = Date.now();
    const row = this.sql
      .exec(`SELECT ip, reason, banned_until_ms, strikes FROM ip_blacklist WHERE ip = ?`, ip)
      .toArray()[0] as
      | { ip: string; reason: string; banned_until_ms: number; strikes: number }
      | undefined;
    if (!row) return null;
    if (row.banned_until_ms <= now) {
      this.sql.exec(`DELETE FROM ip_blacklist WHERE ip = ?`, ip);
      return null;
    }
    return row;
  }

  private getRiskScore(ip: string): number {
    const now = Date.now();
    const row = this.sql
      .exec(`SELECT score, window_start_ms FROM risk_scores WHERE ip = ?`, ip)
      .toArray()[0] as { score: number; window_start_ms: number } | undefined;
    if (!row || now - row.window_start_ms >= 15 * 60_000) return 0;
    return row.score;
  }

  private recordAnomaly(ip: string, eventType: string, path: string, detail: string, points: number): number {
    const now = Date.now();
    const row = this.sql
      .exec(`SELECT score, window_start_ms, strikes FROM risk_scores WHERE ip = ?`, ip)
      .toArray()[0] as { score: number; window_start_ms: number; strikes: number } | undefined;
    let score = points;
    let windowStart = now;
    let strikes = row?.strikes || 0;
    if (row && now - row.window_start_ms < 15 * 60_000) {
      score = row.score + points;
      windowStart = row.window_start_ms;
    }
    let action = "logged";
    if (score >= 60) {
      strikes += 1;
      const banMs = score >= 120 || strikes >= 3 ? 24 * 3600_000 : 15 * 60_000;
      this.sql.exec(
        `INSERT OR REPLACE INTO ip_blacklist (ip, reason, banned_until_ms, strikes) VALUES (?, ?, ?, ?)`,
        ip,
        `${eventType}: ${detail}`,
        now + banMs,
        strikes
      );
      action = `banned_${Math.round(banMs / 1000)}s`;
    } else if (score >= 30) {
      action = "captcha_required";
    }
    this.sql.exec(
      `INSERT OR REPLACE INTO risk_scores (ip, score, window_start_ms, strikes) VALUES (?, ?, ?, ?)`,
      ip,
      score,
      windowStart,
      strikes
    );
    this.sql.exec(
      `INSERT INTO security_audit_logs (ts_ms, event_type, ip, path, detail, risk_score, action) VALUES (?, ?, ?, ?, ?, ?, ?)`,
      now,
      eventType,
      ip,
      path.slice(0, 128),
      detail.slice(0, 160),
      score,
      action
    );
    this.sql.exec(`DELETE FROM security_audit_logs WHERE id NOT IN (SELECT id FROM security_audit_logs ORDER BY id DESC LIMIT 256)`);
    return score;
  }

  private async issuePowChallenge() {
    const challenge_id = toHex(crypto.getRandomValues(new Uint8Array(12)));
    const prefix = toHex(crypto.getRandomValues(new Uint8Array(16)));
    const difficulty = Math.max(8, Math.min(22, Number(this.env.QLINK_POW_DIFFICULTY || "14") || 14));
    const expires_at = Math.floor(Date.now() / 1000) + 120;
    const mac = await hmacSha256(
      this.serverSecret,
      te.encode(`QLINK-POW-V1:${challenge_id}:${prefix}:${difficulty}:${expires_at}`)
    );
    return { challenge_id, prefix, difficulty, expires_at, sig: toHex(mac) };
  }

  private async verifyRequestSignature(
    request: Request,
    path: string,
    ip: string
  ): Promise<Response | null> {
    const tsHdr = request.headers.get("X-Qlink-Timestamp")?.trim();
    const nonceHdr = request.headers.get("X-Qlink-Nonce")?.trim();
    const sigHdr = request.headers.get("X-Qlink-Signature")?.trim();
    const devHdr = request.headers.get("X-Qlink-Device-Id")?.trim();
    const pubHdr = request.headers.get("X-Qlink-Pubkey")?.trim();
    const requireSig = ["1", "true", "yes", "strict"].includes(
      (this.env.QLINK_REQUIRE_SIGNATURE || "").trim().toLowerCase()
    );
    const anySig = Boolean(sigHdr || devHdr || pubHdr);

    if (!anySig && !requireSig) {
      if (tsHdr && nonceHdr) {
        return this.checkTimestampAndNonce(ip, path, tsHdr, nonceHdr);
      }
      return null;
    }

    if (!tsHdr || !nonceHdr || !sigHdr || !devHdr || !pubHdr) {
      this.recordAnomaly(ip, "missing_signature", path, "缺少安全签名头", 25);
      return jsonResp({ error: "请求缺少安全签名头", code: "signature_missing" }, 403);
    }

    const replayErr = this.checkTimestampAndNonce(ip, path, tsHdr, nonceHdr);
    if (replayErr) return replayErr;

    const rawBody = new Uint8Array(await request.clone().arrayBuffer());
    const bodyShaHex = toHex(await sha256(rawBody));
    const claimedHash = request.headers.get("X-Qlink-Body-Sha256")?.trim();
    if (claimedHash && claimedHash.toLowerCase() !== bodyShaHex.toLowerCase()) {
      this.recordAnomaly(ip, "body_tampered", path, "请求体摘要不匹配", 35);
      return jsonResp({ error: "请求体校验失败", code: "body_tampered" }, 403);
    }

    const canonical = `QLINK-SIG-V1\n${request.method.toUpperCase()}\n${path}\n${tsHdr}\n${nonceHdr}\n${bodyShaHex}`;
    const pubBytes = fromHex(pubHdr);
    const sigBytes = fromHex(sigHdr);
    if (
      pubBytes.length !== 32 ||
      sigBytes.length !== 64 ||
      deriveDeviceIdFromPubkey(pubBytes) !== devHdr ||
      !(await verifyEd25519Signature(pubBytes, te.encode(canonical), sigBytes))
    ) {
      this.recordAnomaly(ip, "bad_signature", path, "Ed25519 验签失败", 25);
      return jsonResp({ error: "请求签名校验失败", code: "invalid_signature" }, 403);
    }
    return null;
  }

  private checkTimestampAndNonce(ip: string, path: string, tsStr: string, nonce: string): Response | null {
    const ts = Number(tsStr);
    const nowSec = Math.floor(Date.now() / 1000);
    if (!Number.isFinite(ts) || Math.abs(nowSec - ts) > 60) {
      this.recordAnomaly(ip, "expired_timestamp", path, "时间戳超出允许窗口", 25);
      return jsonResp({ error: "请求已过期，请校准系统时间后重试", code: "timestamp_expired" }, 401);
    }
    if (nonce.length < 16 || nonce.length > 128 || !/^[a-zA-Z0-9_-]+$/.test(nonce)) {
      this.recordAnomaly(ip, "bad_nonce", path, "Nonce 格式非法", 25);
      return jsonResp({ error: "请求 Nonce 格式非法", code: "invalid_nonce" }, 400);
    }
    const nowMs = Date.now();
    this.sql.exec(`DELETE FROM used_nonces WHERE ? - seen_at_ms > 120000`, nowMs);
    const existing = this.sql
      .exec(`SELECT seen_at_ms FROM used_nonces WHERE nonce = ?`, nonce)
      .toArray()[0] as { seen_at_ms: number } | undefined;
    if (existing) {
      this.recordAnomaly(ip, "replay_attack", path, "检测到重复 Nonce 重放攻击", 50);
      return jsonResp({ error: "检测到重放请求，已拦截", code: "replay_detected" }, 403);
    }
    this.sql.exec(`INSERT INTO used_nonces (nonce, seen_at_ms) VALUES (?, ?)`, nonce, nowMs);
    return null;
  }

  private async verifyCaptchaGate(
    request: Request,
    ip: string,
    path: string,
    isRegister: boolean
  ): Promise<Response | null> {
    const forceReg = ["1", "true", "yes"].includes(
      (this.env.QLINK_REQUIRE_CAPTCHA_REGISTER || "").trim().toLowerCase()
    );
    const needCaptcha = (isRegister && forceReg) || this.getRiskScore(ip) >= 30;
    if (!needCaptcha) return null;

    // Mode 1: Cloudflare Turnstile when TURNSTILE_SECRET_KEY is configured and token supplied
    const tsToken = request.headers.get("X-Qlink-Captcha-Token")?.trim();
    if (this.env.TURNSTILE_SECRET_KEY && tsToken) {
      const form = new URLSearchParams({
        secret: this.env.TURNSTILE_SECRET_KEY,
        response: tsToken,
        remoteip: ip,
      });
      const verifyResp = await fetch("https://challenges.cloudflare.com/turnstile/v0/siteverify", {
        method: "POST",
        body: form,
      });
      const data = (await verifyResp.json().catch(() => ({}))) as { success?: boolean };
      if (data.success) return null;
      this.recordAnomaly(ip, "captcha_failed", path, "Turnstile 校验失败", 30);
      return jsonResp({ error: "人机校验未通过，请重试", code: "captcha_invalid" }, 403);
    }

    // Mode 2: Built-in cryptographic PoW challenge (works across Tauri Desktop & self-hosted)
    const id = request.headers.get("X-Qlink-Pow-Id")?.trim();
    const prefix = request.headers.get("X-Qlink-Pow-Prefix")?.trim();
    const diff = Number(request.headers.get("X-Qlink-Pow-Difficulty") || "0");
    const exp = Number(request.headers.get("X-Qlink-Pow-Expires") || "0");
    const sig = request.headers.get("X-Qlink-Pow-Sig")?.trim();
    const nonce = request.headers.get("X-Qlink-Pow-Nonce")?.trim();

    if (!id || !prefix || !diff || !exp || !sig || !nonce) {
      return jsonResp(
        {
          error: "检测到风险操作，请完成安全人机校验",
          code: "captcha_required",
          challenge_mode: "pow",
          challenge: await this.issuePowChallenge(),
        },
        428
      );
    }

    const minDiff = Math.max(8, Math.min(22, Number(this.env.QLINK_POW_DIFFICULTY || "14") || 14));
    if (exp < Math.floor(Date.now() / 1000) || diff < minDiff) {
      this.recordAnomaly(ip, "captcha_expired", path, "人机挑战过期或难度篡改", 25);
      return jsonResp({ error: "人机校验已过期，请重试", code: "captcha_invalid" }, 403);
    }
    const expectedSig = await hmacSha256(
      this.serverSecret,
      te.encode(`QLINK-POW-V1:${id}:${prefix}:${diff}:${exp}`)
    );
    if (!ctEqual(expectedSig, fromHex(sig))) {
      this.recordAnomaly(ip, "captcha_forged", path, "人机挑战签名非法", 30);
      return jsonResp({ error: "人机校验签名无效", code: "captcha_invalid" }, 403);
    }
    const digest = await sha256(te.encode(`${prefix}:${nonce}`));
    let zeros = 0;
    for (const b of digest) {
      if (b === 0) {
        zeros += 8;
      } else {
        zeros += Math.clz32(b) - 24;
        break;
      }
    }
    if (zeros < diff) {
      this.recordAnomaly(ip, "captcha_failed", path, "PoW 校验未达标", 30);
      return jsonResp({ error: "人机校验未通过，请重试", code: "captcha_invalid" }, 403);
    }
    const nowMs = Date.now();
    this.sql.exec(`DELETE FROM used_challenges WHERE ? - seen_at_ms > 240000`, nowMs);
    const used = this.sql
      .exec(`SELECT seen_at_ms FROM used_challenges WHERE challenge_id = ?`, id)
      .toArray()[0];
    if (used) {
      this.recordAnomaly(ip, "captcha_replay", path, "重复提交同一人机挑战", 40);
      return jsonResp({ error: "人机校验凭证已使用", code: "captcha_invalid" }, 403);
    }
    this.sql.exec(`INSERT INTO used_challenges (challenge_id, seen_at_ms) VALUES (?, ?)`, id, nowMs);
    return null;
  }

  async fetch(request: Request): Promise<Response> {
    const url = new URL(request.url);
    // Support both direct root paths (`/api/...`, `/ws`) AND proxied `/api/qlink/...` prefix
    let path = url.pathname;
    if (path.startsWith("/api/qlink/")) {
      path = path.slice("/api/qlink".length);
    } else if (path === "/api/qlink") {
      path = "/";
    }

    const clientIp = this.getClientIp(request);
    const activeBan = this.getBanRecord(clientIp);
    if (activeBan) {
      return jsonResp(
        {
          error: "当前来源 IP 因触发安全风控已被临时封禁",
          code: "ip_blacklisted",
          banned_until: Math.floor(activeBan.banned_until_ms / 1000),
        },
        403
      );
    }

    // Scanner trap for common exploit paths
    const lowerPath = path.toLowerCase();
    if (
      lowerPath.includes(".env") ||
      lowerPath.includes("wp-admin") ||
      lowerPath.includes("phpmyadmin") ||
      lowerPath.includes("/.git")
    ) {
      this.recordAnomaly(clientIp, "scanner_probe", path, "探测敏感不存在路径", 30);
      return jsonResp({ error: "Not Found" }, 404);
    }

    // WebSocket Signaling endpoint (`/ws`)
    if (path === "/ws" && request.headers.get("Upgrade")?.toLowerCase() === "websocket") {
      if (!this.checkRateLimit(`ws:${clientIp}`, 40, 60_000)) {
        this.recordAnomaly(clientIp, "rate_limited", "/ws", "WebSocket 建连频率超限", 15);
        return jsonResp({ error: "连接过于频繁，请稍后再试", code: "rate_limited" }, 429);
      }
      const pair = new WebSocketPair();
      const [client, server] = Object.values(pair);
      this.ctx.acceptWebSocket(server);
      server.serializeAttachment({ kind: "viewer" } satisfies WsMeta);
      return new Response(null, { status: 101, webSocket: client });
    }

    if (path === "/api/captcha/challenge" && request.method === "GET") {
      if (!this.checkRateLimit(`pow:${clientIp}`, 20, 60_000)) {
        this.recordAnomaly(clientIp, "rate_limited", path, "挑战获取过于频繁", 10);
        return jsonResp({ error: "操作过于频繁，请稍后再试", code: "rate_limited" }, 429);
      }
      return jsonResp(await this.issuePowChallenge());
    }

    if (path.startsWith("/api/")) {
      const sigErr = await this.verifyRequestSignature(request, path, clientIp);
      if (sigErr) return sigErr;
    }

    if (path === "/api/admin/security/status" && request.method === "GET") {
      const user = await this.requireAccount(request);
      if (!user) return jsonResp({ error: "未登录或登录已过期" }, 401);
      if (!user.is_admin) return jsonResp({ error: "仅管理员可访问此接口", code: "admin_required" }, 403);
      const nowMs = Date.now();
      const activeBans = this.sql
        .exec(`SELECT ip, reason, banned_until_ms, strikes FROM ip_blacklist WHERE banned_until_ms > ?`, nowMs)
        .toArray();
      const recentEvents = this.sql
        .exec(`SELECT ts_ms, event_type, ip, path, detail, risk_score, action FROM security_audit_logs ORDER BY id DESC LIMIT 100`)
        .toArray();
      return jsonResp({ active_bans: activeBans, recent_events: recentEvents });
    }

    if (path === "/api/admin/security/unban" && request.method === "POST") {
      const user = await this.requireAccount(request);
      if (!user) return jsonResp({ error: "未登录或登录已过期" }, 401);
      if (!user.is_admin) return jsonResp({ error: "仅管理员可访问此接口", code: "admin_required" }, 403);
      const body = (await request.json().catch(() => ({}))) as { ip?: string };
      const targetIp = (body.ip || "").trim();
      if (!targetIp) return jsonResp({ error: "缺少 IP 参数" }, 400);
      this.sql.exec(`DELETE FROM ip_blacklist WHERE ip = ?`, targetIp);
      this.sql.exec(`DELETE FROM risk_scores WHERE ip = ?`, targetIp);
      return jsonResp({ ok: true, ip: targetIp });
    }

    if (path === "/api/admin/relay-policy" && request.method === "GET") {
      const user = await this.requireAccount(request);
      if (!user) return jsonResp({ error: "未登录或登录已过期" }, 401);
      if (!user.is_admin) return jsonResp({ error: "仅管理员可访问此接口", code: "admin_required" }, 403);
      return jsonResp({
        ok: true,
        allow_pure_relay: this.getAllowPureRelay(),
        allow_cf_relay: this.getAllowCfRelay(),
      });
    }

    if (path === "/api/admin/relay-policy" && request.method === "POST") {
      const user = await this.requireAccount(request);
      if (!user) return jsonResp({ error: "未登录或登录已过期" }, 401);
      if (!user.is_admin) return jsonResp({ error: "仅管理员可访问此接口", code: "admin_required" }, 403);
      const body = (await request.json().catch(() => ({}))) as {
        allow_pure_relay?: boolean;
        allow_cf_relay?: boolean;
      };
      if (typeof body.allow_pure_relay !== "boolean" && typeof body.allow_cf_relay !== "boolean") {
        return jsonResp({ error: "至少需要提供 allow_pure_relay 或 allow_cf_relay 参数" }, 400);
      }
      const allowPure =
        typeof body.allow_pure_relay === "boolean"
          ? this.setAllowPureRelay(body.allow_pure_relay)
          : this.getAllowPureRelay();
      const allowCf =
        typeof body.allow_cf_relay === "boolean"
          ? this.setAllowCfRelay(body.allow_cf_relay)
          : this.getAllowCfRelay();
      return jsonResp({ ok: true, allow_pure_relay: allowPure, allow_cf_relay: allowCf });
    }

    if (path === "/health" && request.method === "GET") {
      const emailProvider = detectEmailProvider(this.env);
      const smsProvider = detectSmsProvider(this.env);
      return jsonResp({
        status: "ok",
        service: "qlink-hub-cf-v2",
        version: HUB_VERSION,
        latest_client_version: LATEST_CLIENT_VERSION,
        online_hosts: this.getOnlineHosts().size,
        allow_pure_relay: this.getAllowPureRelay(),
        allow_cf_relay: this.getAllowCfRelay(),
        stun: this.env.PUBLIC_STUN_ADDR || "stun.cloudflare.com:3478",
        wechat_enabled: Boolean(this.env.WECHAT_APP_ID && this.env.WECHAT_APP_SECRET),
        email_otp_enabled: Boolean(emailProvider),
        sms_otp_enabled: Boolean(smsProvider),
        email_provider: emailProvider,
        sms_provider: smsProvider,
      });
    }

    // ---- 1. Password Register & Login ----
    if (path === "/api/auth/register" && request.method === "POST") {
      try {
        const ip = this.getClientIp(request);
        if (!this.checkRateLimit(`reg:${ip}`, 12, 10 * 60_000)) {
          this.recordAnomaly(ip, "rate_limited", path, "注册频率超限", 10);
          return jsonResp({ error: "操作过于频繁，请稍后再试", code: "rate_limited" }, 429);
        }
        const captchaErr = await this.verifyCaptchaGate(request, ip, path, true);
        if (captchaErr) return captchaErr;
        const body = (await request.json()) as {
          username?: string;
          password?: string;
          display_name?: string;
          code?: string;
          channel?: "sms" | "email";
        };
        const rawAccount = (body.username || "").trim();
        const username = normalizeAccount(rawAccount);
        const password = body.password || "";
        const otpCode = (body.code || "").trim();
        if (password.length < 6 || password.length > 128) {
          return jsonResp({ error: "密码长度需为 6~128 位字符" }, 400);
        }

        if (this.lookupAccountByIdentifier(username)) {
          return jsonResp({ error: "该账号已被注册，请直接登录" }, 400);
        }

        let emailVerified = 0;
        let phoneVerified = 0;
        if (otpCode) {
          if (!/^\d{6}$/.test(otpCode)) {
            return jsonResp({ error: "请输入 6 位数字验证码" }, 400);
          }
          const target = classifyOtpTarget(rawAccount, body.channel);
          const otpKey = `login:${target.normalized}`;
          const row = this.sql
            .exec(`SELECT * FROM otp_codes WHERE account = ?`, otpKey)
            .toArray()[0] as
            | {
                code_hash_hex: string;
                salt_hex: string;
                attempts: number;
                expires_at_ms: number;
                purpose: string;
              }
            | undefined;
          if (!row || Date.now() > row.expires_at_ms || row.purpose !== "login") {
            return jsonResp({ error: "验证码已过期，请重新获取" }, 400);
          }
          if (row.attempts >= OTP_MAX_ATTEMPTS) {
            this.sql.exec(`DELETE FROM otp_codes WHERE account = ?`, otpKey);
            return jsonResp({ error: "验证码错误次数过多，请重新获取" }, 429);
          }
          const actual = await sha256(concatBytes(fromHex(row.salt_hex), te.encode(`:login:${otpCode}`)));
          if (!ctEqual(actual, fromHex(row.code_hash_hex))) {
            this.sql.exec(
              `UPDATE otp_codes SET attempts = attempts + 1 WHERE account = ?`,
              otpKey
            );
            return jsonResp({ error: "验证码错误" }, 401);
          }
          this.sql.exec(`DELETE FROM otp_codes WHERE account = ?`, otpKey);
          if (target.channel === "email") emailVerified = 1;
          else phoneVerified = 1;
        }

        const id = `u_${toHex(crypto.getRandomValues(new Uint8Array(8)))}`;
        const salt = crypto.getRandomValues(new Uint8Array(16));
        const hash = await hashSecret(salt, password);
        const display = (
          (body.display_name || "").trim() ||
          (username.includes("@") ? username.split("@")[0] : username)
        ).slice(0, 32);
        const now = Date.now();
        const email = username.includes("@") ? username : "";
        const phone = /^1[3-9]\d{9}$/.test(username)
          ? `+86${username}`
          : /^\+[1-9]\d{7,14}$/.test(username)
            ? username
            : "";

        this.sql.exec(
          `INSERT INTO accounts
           (id, username, display_name, salt_hex, hash_hex, email, email_verified, phone, phone_verified, token_version, created_at_ms)
           VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, 1, ?)`,
          id,
          username,
          display,
          toHex(salt),
          toHex(hash),
          email,
          emailVerified,
          phone,
          phoneVerified,
          now
        );
        const token = await this.signToken(id, username, 1);
        return jsonResp({
          token,
          user: {
            id,
            username,
            display_name: display,
            email,
            email_verified: emailVerified === 1,
            phone,
            phone_verified: phoneVerified === 1,
            created_at_ms: now,
          },
        });
      } catch (e: unknown) {
        return jsonResp({ error: e instanceof Error ? e.message : "注册失败" }, 400);
      }
    }

    if (path === "/api/auth/login" && request.method === "POST") {
      try {
        const ip = this.getClientIp(request);
        if (!this.checkRateLimit(`login:${ip}`, 30, 5 * 60_000)) {
          this.recordAnomaly(ip, "rate_limited", path, "登录频率超限", 10);
          return jsonResp({ error: "登录尝试过于频繁，请稍后再试", code: "rate_limited" }, 429);
        }
        const captchaErr = await this.verifyCaptchaGate(request, ip, path, false);
        if (captchaErr) return captchaErr;
        const body = (await request.json()) as { username?: string; password?: string };
        const username = normalizeAccount(body.username || "");
        const password = body.password || "";
        const now = Date.now();
        const row = this.lookupAccountByIdentifier(username);
        const lockKey = row ? `uid:${row.id}` : username;

        // Brute-force protection: lock canonical account across all aliases (username/email/+86 phone)
        const attempt = this.sql
          .exec(`SELECT failures, locked_until_ms FROM login_attempts WHERE account = ?`, lockKey)
          .toArray()[0] as { failures: number; locked_until_ms: number } | undefined;
        if (attempt && attempt.locked_until_ms > now) {
          const waitMin = Math.max(1, Math.ceil((attempt.locked_until_ms - now) / 60_000));
          return jsonResp(
            { error: `密码连续错误次数过多，请 ${waitMin} 分钟后再试` },
            429
          );
        }

        const recordFail = () => {
          this.recordAnomaly(ip, "login_failed", path, "账号或密码校验失败", 15);
          const nextFails = (attempt && attempt.locked_until_ms <= now ? attempt.failures : 0) + 1;
          const lockedUntil = nextFails >= 5 ? now + 15 * 60_000 : 0;
          this.sql.exec(
            `INSERT OR REPLACE INTO login_attempts (account, failures, locked_until_ms) VALUES (?, ?, ?)`,
            lockKey,
            nextFails >= 5 ? 0 : nextFails,
            lockedUntil
          );
        };

        if (!row) {
          recordFail();
          return jsonResp({ error: "账号或密码错误" }, 401);
        }

        const actual = await hashSecret(fromHex(row.salt_hex), password);
        if (!ctEqual(actual, fromHex(row.hash_hex))) {
          recordFail();
          return jsonResp({ error: "账号或密码错误" }, 401);
        }
        this.sql.exec(`DELETE FROM login_attempts WHERE account = ?`, lockKey);
        const deviceId = this.extractDeviceIdHeader(request);
        const token = await this.signToken(row.id, row.username, row.token_version || 1, deviceId);
        return jsonResp({
          token,
          user: this.toPublicAccount(row),
        });
      } catch (e: unknown) {
        return jsonResp({ error: e instanceof Error ? e.message : "登录失败" }, 401);
      }
    }

    // ---- 2. Real SMS & Email OTP Verification (Zero unauthenticated code leakage) ----
    if (path === "/api/auth/send-code" && request.method === "POST") {
      try {
        const ip = this.getClientIp(request);
        if (!this.checkRateLimit(`otp:${ip}`, 10, 10 * 60_000)) {
          this.recordAnomaly(ip, "rate_limited", path, "OTP 发送频率超限", 15);
          return jsonResp({ error: "验证码请求过于频繁，请稍后再试", code: "rate_limited" }, 429);
        }
        const captchaErr = await this.verifyCaptchaGate(request, ip, path, false);
        if (captchaErr) return captchaErr;
        const body = (await request.json()) as {
          account?: string;
          identifier?: string;
          channel?: OtpChannel;
          purpose?: OtpPurpose;
        };
        const purpose: OtpPurpose = body.purpose === "reset" ? "reset" : "login";
        const target = classifyOtpTarget(body.account || body.identifier || "", body.channel);

        if (purpose === "reset" && !this.lookupAccountByIdentifier(target.normalized)) {
          return jsonResp({ error: "该手机号或邮箱尚未注册" }, 404);
        }

        const now = Date.now();
        const otpKey = `${purpose}:${target.normalized}`;
        const prev = this.sql
          .exec(`SELECT created_at_ms FROM otp_codes WHERE account = ?`, otpKey)
          .toArray()[0] as { created_at_ms: number } | undefined;
        if (prev && now - prev.created_at_ms < OTP_COOLDOWN_MS) {
          const wait = Math.ceil((OTP_COOLDOWN_MS - (now - prev.created_at_ms)) / 1000);
          return jsonResp({ error: `请 ${wait} 秒后再重新获取` }, 429);
        }

        const code = generateNumericCode(6);
        const salt = crypto.getRandomValues(new Uint8Array(16));
        const codeHash = await sha256(concatBytes(salt, te.encode(`:${purpose}:${code}`)));

        let dispatched: { provider: string };
        try {
          if (target.channel === "email") {
            dispatched = await dispatchEmailOtp(this.env, target.normalized, code, purpose);
          } else {
            dispatched = await dispatchSmsOtp(
              this.env,
              target.normalized,
              target.plainPhone,
              code,
              purpose
            );
          }
        } catch (err: unknown) {
          if (err instanceof GatewayNotConfiguredError) {
            return jsonResp({ error: err.message, code: "GATEWAY_NOT_CONFIGURED", channel: err.channel }, 503);
          }
          return jsonResp(
            { error: err instanceof Error ? err.message : "验证码发送失败，请稍后重试" },
            502
          );
        }

        this.sql.exec(`DELETE FROM otp_codes WHERE expires_at_ms < ?`, now);
        this.sql.exec(
          `INSERT OR REPLACE INTO otp_codes
           (account, code_hash_hex, salt_hex, attempts, created_at_ms, expires_at_ms, channel, purpose, target_uid)
           VALUES (?, ?, ?, 0, ?, ?, ?, ?, '')`,
          otpKey,
          toHex(codeHash),
          toHex(salt),
          now,
          now + OTP_TTL_MS,
          target.channel,
          purpose
        );

        return jsonResp({
          ok: true,
          channel: target.channel,
          provider: dispatched.provider,
          delivered: target.channel,
          delivery: target.channel,
          masked_target: target.masked,
          expires_in_sec: Math.floor(OTP_TTL_MS / 1000),
          expires_in: Math.floor(OTP_TTL_MS / 1000),
        });
      } catch (e: unknown) {
        return jsonResp({ error: e instanceof Error ? e.message : "发送验证码失败" }, 400);
      }
    }

    if (path === "/api/auth/login-code" && request.method === "POST") {
      try {
        const body = (await request.json()) as {
          account?: string;
          identifier?: string;
          code?: string;
          channel?: OtpChannel;
        };
        const target = classifyOtpTarget(body.account || body.identifier || "", body.channel);
        const code = (body.code || "").trim();
        if (!/^\d{6}$/.test(code)) {
          return jsonResp({ error: "请输入 6 位数字验证码" }, 400);
        }
        const otpKey = `login:${target.normalized}`;
        const row = this.sql
          .exec(`SELECT * FROM otp_codes WHERE account = ?`, otpKey)
          .toArray()[0] as
          | {
              code_hash_hex: string;
              salt_hex: string;
              attempts: number;
              expires_at_ms: number;
              purpose: string;
            }
          | undefined;
        if (!row || Date.now() > row.expires_at_ms || row.purpose !== "login") {
          return jsonResp({ error: "验证码已过期，请重新获取" }, 400);
        }
        if (row.attempts >= OTP_MAX_ATTEMPTS) {
          this.sql.exec(`DELETE FROM otp_codes WHERE account = ?`, otpKey);
          return jsonResp({ error: "验证码错误次数过多，请重新获取" }, 429);
        }
        const actual = await sha256(concatBytes(fromHex(row.salt_hex), te.encode(`:login:${code}`)));
        if (!ctEqual(actual, fromHex(row.code_hash_hex))) {
          this.sql.exec(
            `UPDATE otp_codes SET attempts = attempts + 1 WHERE account = ?`,
            otpKey
          );
          return jsonResp({ error: "验证码错误" }, 401);
        }
        this.sql.exec(`DELETE FROM otp_codes WHERE account = ?`, otpKey);
        const { user, tokenVersion } = await this.ensureAccountForOtp(
          target.normalized,
          target.channel,
          target.plainPhone
        );
        const deviceId = this.extractDeviceIdHeader(request);
        const token = await this.signToken(user.id, user.username, tokenVersion, deviceId);
        return jsonResp({ token, user });
      } catch (e: unknown) {
        return jsonResp({ error: e instanceof Error ? e.message : "验证码登录失败" }, 400);
      }
    }

    if (path === "/api/auth/reset-password" && request.method === "POST") {
      try {
        const body = (await request.json()) as {
          account?: string;
          code?: string;
          new_password?: string;
        };
        const target = classifyOtpTarget(body.account || "");
        const code = (body.code || "").trim();
        const newPassword = body.new_password || "";
        if (!/^\d{6}$/.test(code)) {
          return jsonResp({ error: "请输入 6 位数字验证码" }, 400);
        }
        if (newPassword.length < 6 || newPassword.length > 128) {
          return jsonResp({ error: "新密码长度需为 6~128 位字符" }, 400);
        }
        const otpKey = `reset:${target.normalized}`;
        const row = this.sql
          .exec(`SELECT * FROM otp_codes WHERE account = ?`, otpKey)
          .toArray()[0] as
          | {
              code_hash_hex: string;
              salt_hex: string;
              attempts: number;
              expires_at_ms: number;
              purpose: string;
            }
          | undefined;
        if (!row || Date.now() > row.expires_at_ms || row.purpose !== "reset") {
          return jsonResp({ error: "验证码已过期，请重新获取" }, 400);
        }
        if (row.attempts >= OTP_MAX_ATTEMPTS) {
          this.sql.exec(`DELETE FROM otp_codes WHERE account = ?`, otpKey);
          return jsonResp({ error: "验证码错误次数过多，请重新获取" }, 429);
        }
        const actual = await sha256(concatBytes(fromHex(row.salt_hex), te.encode(`:reset:${code}`)));
        if (!ctEqual(actual, fromHex(row.code_hash_hex))) {
          this.sql.exec(
            `UPDATE otp_codes SET attempts = attempts + 1 WHERE account = ?`,
            otpKey
          );
          return jsonResp({ error: "验证码错误" }, 401);
        }
        const acc = this.lookupAccountByIdentifier(target.normalized);
        if (!acc) {
          return jsonResp({ error: "账号不存在" }, 404);
        }
        this.sql.exec(`DELETE FROM otp_codes WHERE account = ?`, otpKey);
        const salt = crypto.getRandomValues(new Uint8Array(16));
        const hash = await hashSecret(salt, newPassword);
        const nextTv = (acc.token_version || 1) + 1;
        this.sql.exec(
          `UPDATE accounts SET salt_hex = ?, hash_hex = ?, token_version = ? WHERE id = ?`,
          toHex(salt),
          toHex(hash),
          nextTv,
          acc.id
        );
        this.sql.exec(`DELETE FROM login_attempts WHERE account = ?`, `uid:${acc.id}`);
        const token = await this.signToken(acc.id, acc.username, nextTv);
        return jsonResp({ token, user: this.toPublicAccount(acc) });
      } catch (e: unknown) {
        return jsonResp({ error: e instanceof Error ? e.message : "重置密码失败" }, 400);
      }
    }

    // ---- 3. Cross-Device QR Scan Login (Hardened: secret-bound polling + single-user scan->confirm!) ----
    if (path === "/api/auth/qr/create" && request.method === "POST") {
      const body = (await request.json().catch(() => ({}))) as {
        device_name?: string;
        os_name?: string;
      };
      const now = Date.now();
      this.sql.exec(`DELETE FROM qr_sessions WHERE expires_at_ms < ?`, now);
      const activeCount = (
        this.sql.exec(`SELECT COUNT(*) AS c FROM qr_sessions`).toArray()[0] as { c: number }
      ).c;
      if (activeCount >= 500) {
        return jsonResp({ error: "当前扫码请求过多，请稍后重试" }, 429);
      }
      const qrId = toHex(crypto.getRandomValues(new Uint8Array(12)));
      const pollSecret = toHex(crypto.getRandomValues(new Uint8Array(16)));
      const deviceName = (body.device_name || "Windows 设备").trim().slice(0, 64);
      const osName = (body.os_name || "Windows").trim().slice(0, 32);
      const expiresAt = now + QR_TTL_MS;
      this.sql.exec(
        `INSERT INTO qr_sessions (qr_id, poll_secret, device_name, os_name, status, created_at_ms, expires_at_ms)
         VALUES (?, ?, ?, ?, 'pending', ?, ?)`,
        qrId,
        pollSecret,
        deviceName,
        osName,
        now,
        expiresAt
      );
      return jsonResp({
        qr_id: qrId,
        poll_secret: pollSecret,
        qr_uri: `qlink://qr-login/${qrId}`,
        device_name: deviceName,
        expires_at_ms: expiresAt,
      });
    }

    if (path === "/api/auth/qr/status" && request.method === "GET") {
      const qrId = (url.searchParams.get("qr_id") || "").trim();
      const pollSecret = (url.searchParams.get("poll_secret") || "").trim();
      if (!qrId || !pollSecret) return jsonResp({ error: "缺少必要参数" }, 400);
      const row = this.sql
        .exec(`SELECT * FROM qr_sessions WHERE qr_id = ?`, qrId)
        .toArray()[0] as
        | {
            qr_id: string;
            poll_secret: string;
            device_name: string;
            os_name: string;
            status: string;
            account_id: string | null;
            issued_token: string | null;
            expires_at_ms: number;
          }
        | undefined;
      if (!row || Date.now() > row.expires_at_ms) {
        return jsonResp({ status: "expired" });
      }
      if (!row.poll_secret || !ctEqual(te.encode(row.poll_secret), te.encode(pollSecret))) {
        return jsonResp({ error: "无权轮询该扫码会话" }, 403);
      }
      if (row.status === "confirmed" && row.issued_token && row.account_id) {
        const accRow = this.sql
          .exec(
            `SELECT id, username, display_name, email, email_verified, phone, phone_verified, token_version, created_at_ms FROM accounts WHERE id = ?`,
            row.account_id
          )
          .toArray()[0] as AccountRow | undefined;
        // Consume QR token atomically so it can NEVER be replayed!
        this.sql.exec(`DELETE FROM qr_sessions WHERE qr_id = ?`, qrId);
        const deviceId = this.extractDeviceIdHeader(request);
        let finalToken = row.issued_token;
        if (deviceId && accRow) {
          finalToken = await this.signToken(
            accRow.id,
            accRow.username,
            accRow.token_version || 1,
            deviceId
          );
        }
        return jsonResp({
          status: "confirmed",
          token: finalToken,
          user: accRow ? this.toPublicAccount(accRow) : null,
        });
      }
      return jsonResp({
        status: row.status,
        device_name: row.device_name,
        os_name: row.os_name,
      });
    }

    if (path === "/api/auth/qr/scan" && request.method === "POST") {
      const user = await this.requireAccount(request);
      if (!user) return jsonResp({ error: "请先在手机端登录账号" }, 401);
      const body = (await request.json().catch(() => ({}))) as { qr_id?: string };
      const qrId = (body.qr_id || "").replace(/^qlink:\/\/qr-login\//i, "").trim();
      const row = this.sql
        .exec(`SELECT * FROM qr_sessions WHERE qr_id = ?`, qrId)
        .toArray()[0] as
        | { device_name: string; os_name: string; status: string; scanned_by: string | null; expires_at_ms: number }
        | undefined;
      if (!row || Date.now() > row.expires_at_ms) {
        return jsonResp({ error: "二维码已失效，请刷新电脑端二维码" }, 400);
      }
      if (row.status !== "pending" && !(row.status === "scanned" && row.scanned_by === user.id)) {
        return jsonResp({ error: "二维码已被其他设备扫描或已失效" }, 409);
      }
      this.sql.exec(
        `UPDATE qr_sessions SET status = 'scanned', scanned_by = ? WHERE qr_id = ?`,
        user.id,
        qrId
      );
      return jsonResp({
        ok: true,
        qr_id: qrId,
        device_name: row.device_name,
        os_name: row.os_name,
      });
    }

    if (path === "/api/auth/qr/confirm" && request.method === "POST") {
      const accRow = await this.requireAccountRow(request);
      if (!accRow) return jsonResp({ error: "未登录" }, 401);
      const body = (await request.json().catch(() => ({}))) as { qr_id?: string };
      const qrId = (body.qr_id || "").replace(/^qlink:\/\/qr-login\//i, "").trim();
      const row = this.sql
        .exec(`SELECT * FROM qr_sessions WHERE qr_id = ?`, qrId)
        .toArray()[0] as
        | { status: string; scanned_by: string | null; expires_at_ms: number }
        | undefined;
      if (!row || Date.now() > row.expires_at_ms) {
        return jsonResp({ error: "二维码已过期" }, 400);
      }
      if (row.status !== "scanned" || row.scanned_by !== accRow.id) {
        return jsonResp({ error: "请先使用本账号扫描该二维码后再授权" }, 403);
      }
      const issued = await this.signToken(accRow.id, accRow.username, accRow.token_version || 1);
      this.sql.exec(
        `UPDATE qr_sessions SET status = 'confirmed', account_id = ?, issued_token = ? WHERE qr_id = ?`,
        accRow.id,
        issued,
        qrId
      );
      return jsonResp({ ok: true });
    }

    if (path === "/api/auth/qr/cancel" && request.method === "POST") {
      const user = await this.requireAccount(request);
      if (!user) return jsonResp({ error: "未登录" }, 401);
      const body = (await request.json().catch(() => ({}))) as { qr_id?: string };
      const qrId = (body.qr_id || "").replace(/^qlink:\/\/qr-login\//i, "").trim();
      if (qrId) {
        const row = this.sql
          .exec(`SELECT scanned_by, status FROM qr_sessions WHERE qr_id = ?`, qrId)
          .toArray()[0] as { scanned_by: string | null; status: string } | undefined;
        if (row && (row.scanned_by === user.id || row.status === "pending")) {
          this.sql.exec(`DELETE FROM qr_sessions WHERE qr_id = ?`, qrId);
        }
      }
      return jsonResp({ ok: true });
    }

    // ---- 4. WeChat OAuth Hook (requires configured WeChat Open Platform AppID + Secret) ----
    if (path === "/api/auth/wechat" && request.method === "POST") {
      if (!this.env.WECHAT_APP_ID || !this.env.WECHAT_APP_SECRET) {
        return jsonResp({ error: "微信登录暂未开通" }, 503);
      }
      const body = (await request.json().catch(() => ({}))) as { code?: string };
      if (!body.code) return jsonResp({ error: "缺少微信授权 code" }, 400);
      const wxUrl = `https://api.weixin.qq.com/sns/oauth2/access_token?appid=${encodeURIComponent(
        this.env.WECHAT_APP_ID
      )}&secret=${encodeURIComponent(this.env.WECHAT_APP_SECRET)}&code=${encodeURIComponent(
        body.code
      )}&grant_type=authorization_code`;
      const wxResp = (await (await fetch(wxUrl)).json()) as { openid?: string; unionid?: string; errmsg?: string };
      const uidKey = wxResp.unionid || wxResp.openid;
      if (!uidKey) {
        return jsonResp({ error: wxResp.errmsg || "微信授权校验失败" }, 401);
      }
      const wxName = `wx_${uidKey.slice(0, 24).toLowerCase()}`;
      const existing = this.lookupAccountByIdentifier(wxName);
      if (existing) {
        const token = await this.signToken(existing.id, existing.username, existing.token_version || 1);
        return jsonResp({ token, user: this.toPublicAccount(existing) });
      }
      const id = `u_${toHex(crypto.getRandomValues(new Uint8Array(8)))}`;
      const salt = crypto.getRandomValues(new Uint8Array(16));
      const hash = await hashSecret(salt, toHex(crypto.getRandomValues(new Uint8Array(16))));
      const now = Date.now();
      this.sql.exec(
        `INSERT INTO accounts (id, username, display_name, salt_hex, hash_hex, email, email_verified, phone, phone_verified, token_version, created_at_ms)
         VALUES (?, ?, ?, ?, ?, '', 0, '', 0, 1, ?)`,
        id,
        wxName,
        "微信用户",
        toHex(salt),
        toHex(hash),
        now
      );
      const token = await this.signToken(id, wxName, 1);
      return jsonResp({
        token,
        user: {
          id,
          username: wxName,
          display_name: "微信用户",
          email: "",
          email_verified: false,
          phone: "",
          phone_verified: false,
          created_at_ms: now,
        },
      });
    }

    if (path === "/api/auth/me" && request.method === "GET") {
      const user = await this.requireAccount(request);
      if (!user) return jsonResp({ error: "未登录或登录已过期" }, 401);
      return jsonResp({
        user,
        allow_pure_relay: this.getAllowPureRelay(),
        allow_cf_relay: this.getAllowCfRelay(),
      });
    }

    if (path === "/api/auth/refresh" && request.method === "POST") {
      const accRow = await this.requireAccountRow(request);
      if (!accRow) return jsonResp({ error: "登录令牌无效或已过期，请重新登录" }, 401);
      const auth = request.headers.get("Authorization") || "";
      const rawTok = auth.replace(/^bearer\s+/i, "").trim();
      let sid: string | undefined;
      try {
        const claims = JSON.parse(td.decode(fromBase64Url(rawTok.split(".")[1] || ""))) as {
          sid?: string;
        };
        sid = claims.sid;
      } catch {}
      const deviceId = this.extractDeviceIdHeader(request);
      const token = await this.signToken(
        accRow.id,
        accRow.username,
        accRow.token_version || 1,
        deviceId,
        sid
      );
      return jsonResp({ token, user: this.toPublicAccount(accRow) });
    }

    if (path === "/api/auth/logout-all" && request.method === "POST") {
      const accRow = await this.requireAccountRow(request);
      if (!accRow) return jsonResp({ error: "未登录或登录已过期" }, 401);
      const nextTv = (accRow.token_version || 1) + 1;
      this.sql.exec(`UPDATE accounts SET token_version = ? WHERE id = ?`, nextTv, accRow.id);
      this.sql.exec(`DELETE FROM account_sessions WHERE account_id = ?`, accRow.id);
      const owned = this.sql
        .exec(`SELECT device_id FROM devices WHERE owner_account_id = ?`, accRow.id)
        .toArray() as { device_id: string }[];
      const onlineHosts = this.getOnlineHosts();
      const sockets = this.ctx.getWebSockets();
      for (const d of owned) {
        evictDeviceEverywhere(
          this.sql,
          onlineHosts,
          sockets,
          CF_PROTO_ADAPTER,
          d.device_id,
          "logout_all",
          false
        );
      }
      return jsonResp({ ok: true });
    }

    if (path === "/api/account/sessions" && request.method === "GET") {
      const accRow = await this.requireAccountRow(request);
      if (!accRow) return jsonResp({ error: "未登录或登录已过期" }, 401);
      const nowSec = Math.floor(Date.now() / 1000);
      this.sql.exec(`DELETE FROM account_sessions WHERE exp_secs <= ?`, nowSec);
      const rows = this.sql
        .exec(
          `SELECT sid, device_id, created_at_ms, exp_secs FROM account_sessions
           WHERE account_id = ? AND exp_secs > ?
             AND sid NOT IN (SELECT sid FROM revoked_sessions WHERE account_id = ?)
           ORDER BY created_at_ms ASC`,
          accRow.id,
          nowSec,
          accRow.id
        )
        .toArray() as {
        sid: string;
        device_id: string | null;
        created_at_ms: number;
        exp_secs: number;
      }[];
      return jsonResp({
        sessions: rows.map((s) => ({
          sid: s.sid,
          device_id: s.device_id ?? null,
          created_at_ms: s.created_at_ms,
          exp_secs: s.exp_secs,
        })),
      });
    }

    if (path.startsWith("/api/account/sessions/") && request.method === "DELETE") {
      const accRow = await this.requireAccountRow(request);
      if (!accRow) return jsonResp({ error: "未登录或登录已过期" }, 401);
      const sid = decodeURIComponent(path.slice("/api/account/sessions/".length)).trim();
      if (!sid) return jsonResp({ error: "无效的会话 ID" }, 400);
      const existing = this.sql
        .exec(
          `SELECT device_id FROM account_sessions WHERE sid = ? AND account_id = ?`,
          sid,
          accRow.id
        )
        .toArray()[0] as { device_id: string | null } | undefined;
      this.sql.exec(
        `DELETE FROM account_sessions WHERE sid = ? AND account_id = ?`,
        sid,
        accRow.id
      );
      this.sql.exec(
        `INSERT OR REPLACE INTO revoked_sessions (sid, account_id, revoked_at_ms) VALUES (?, ?, ?)`,
        sid,
        accRow.id,
        Date.now()
      );
      this.sql.exec(
        `DELETE FROM revoked_sessions WHERE account_id = ? AND sid NOT IN (
           SELECT sid FROM revoked_sessions WHERE account_id = ? ORDER BY revoked_at_ms DESC LIMIT 128
         )`,
        accRow.id,
        accRow.id
      );
      const revoked = Boolean(existing);
      if (revoked) {
        const onlineHosts = this.getOnlineHosts();
        const sockets = this.ctx.getWebSockets();
        if (existing?.device_id) {
          evictDeviceEverywhere(
            this.sql,
            onlineHosts,
            sockets,
            CF_PROTO_ADAPTER,
            existing.device_id,
            "session_revoked",
            false
          );
        } else {
          const owned = this.sql
            .exec(`SELECT device_id FROM devices WHERE owner_account_id = ?`, accRow.id)
            .toArray() as { device_id: string }[];
          for (const d of owned) {
            evictDeviceEverywhere(
              this.sql,
              onlineHosts,
              sockets,
              CF_PROTO_ADAPTER,
              d.device_id,
              "session_revoked",
              false
            );
          }
        }
      }
      return jsonResp({ ok: true, revoked });
    }

    if (path === "/api/account" && request.method === "DELETE") {
      const accRow = await this.requireAccountRow(request);
      if (!accRow) return jsonResp({ error: "未登录或登录已过期" }, 401);
      const owned = this.sql
        .exec(`SELECT device_id FROM devices WHERE owner_account_id = ?`, accRow.id)
        .toArray() as { device_id: string }[];
      const onlineHosts = this.getOnlineHosts();
      const sockets = this.ctx.getWebSockets();
      this.sql.exec(`DELETE FROM accounts WHERE id = ?`, accRow.id);
      this.sql.exec(`DELETE FROM devices WHERE owner_account_id = ?`, accRow.id);
      this.sql.exec(`DELETE FROM account_sessions WHERE account_id = ?`, accRow.id);
      this.sql.exec(`DELETE FROM revoked_sessions WHERE account_id = ?`, accRow.id);
      for (const d of owned) {
        evictDeviceEverywhere(
          this.sql,
          onlineHosts,
          sockets,
          CF_PROTO_ADAPTER,
          d.device_id,
          "account_deleted",
          true
        );
        this.sql.exec(
          `DELETE FROM device_controls WHERE target_device_id = ? OR controller_device_id = ?`,
          d.device_id,
          d.device_id
        );
        this.sql.exec(
          `DELETE FROM control_nudges WHERE target_device_id = ? OR from_device_id = ?`,
          d.device_id,
          d.device_id
        );
      }
      return jsonResp({
        ok: true,
        deleted_account_id: accRow.id,
        removed_devices: owned.length,
      });
    }

    // ---- 4.5 Account Profile, Password & Verified Phone/Email Binding ----
    if (path === "/api/account/profile" && request.method === "PATCH") {
      const accRow = await this.requireAccountRow(request);
      if (!accRow) return jsonResp({ error: "未登录或登录已过期" }, 401);
      const body = (await request.json().catch(() => ({}))) as {
        display_name?: string;
        bio?: string;
        avatar?: string;
      };
      const displayName = (body.display_name ?? accRow.display_name ?? "").trim();
      if (!displayName || displayName.length > 32) {
        return jsonResp({ error: "昵称长度需为 1~32 个字符" }, 400);
      }
      const bio =
        body.bio !== undefined ? body.bio.trim().slice(0, 120) : accRow.bio || "";
      let avatar = accRow.avatar || "";
      if (typeof body.avatar === "string") {
        const trimmedAvatar = body.avatar.trim();
        if (trimmedAvatar.length <= 65_536) {
          avatar = trimmedAvatar;
        }
      }
      this.sql.exec(
        `UPDATE accounts SET display_name = ?, bio = ?, avatar = ? WHERE id = ?`,
        displayName,
        bio,
        avatar,
        accRow.id
      );
      accRow.display_name = displayName;
      accRow.bio = bio;
      accRow.avatar = avatar;
      return jsonResp({ user: this.toPublicAccount(accRow) });
    }

    if (path === "/api/account/password" && request.method === "POST") {
      const accRow = await this.requireAccountRow(request);
      if (!accRow) return jsonResp({ error: "未登录或登录已过期" }, 401);
      if (!this.checkRateLimit(`pwchg:${accRow.id}`, 5, 5 * 60_000)) {
        return jsonResp({ error: "密码修改尝试过于频繁，请 5 分钟后再试" }, 429);
      }
      const body = (await request.json().catch(() => ({}))) as {
        current_password?: string;
        new_password?: string;
      };
      const curPw = body.current_password || "";
      const newPw = body.new_password || "";
      if (newPw.length < 6 || newPw.length > 128) {
        return jsonResp({ error: "新密码长度需为 6~128 位字符" }, 400);
      }
      const actual = await hashSecret(fromHex(accRow.salt_hex), curPw);
      if (!ctEqual(actual, fromHex(accRow.hash_hex))) {
        return jsonResp({ error: "当前密码不正确" }, 401);
      }
      const salt = crypto.getRandomValues(new Uint8Array(16));
      const hash = await hashSecret(salt, newPw);
      const nextTv = (accRow.token_version || 1) + 1;
      this.sql.exec(
        `UPDATE accounts SET salt_hex = ?, hash_hex = ?, token_version = ? WHERE id = ?`,
        toHex(salt),
        toHex(hash),
        nextTv,
        accRow.id
      );
      const token = await this.signToken(accRow.id, accRow.username, nextTv);
      return jsonResp({ token, user: this.toPublicAccount(accRow) });
    }

    if (path === "/api/account/send-bind-code" && request.method === "POST") {
      const accRow = await this.requireAccountRow(request);
      if (!accRow) return jsonResp({ error: "未登录或登录已过期" }, 401);
      try {
        const ip = this.getClientIp(request);
        if (!this.checkRateLimit(`bind:${ip}`, 10, 10 * 60_000)) {
          return jsonResp({ error: "验证码请求过于频繁，请稍后再试" }, 429);
        }
        const body = (await request.json()) as { target?: string; channel?: OtpChannel };
        const target = classifyOtpTarget(body.target || "", body.channel);

        // Prevent hijacking another user's phone/email
        const existingOwner = this.lookupAccountByIdentifier(target.normalized);
        if (existingOwner && existingOwner.id !== accRow.id) {
          return jsonResp(
            { error: target.channel === "sms" ? "该手机号已被其他账号绑定" : "该邮箱已被其他账号绑定" },
            409
          );
        }

        const now = Date.now();
        const otpKey = `bind:${accRow.id}:${target.normalized}`;
        const prev = this.sql
          .exec(`SELECT created_at_ms FROM otp_codes WHERE account = ?`, otpKey)
          .toArray()[0] as { created_at_ms: number } | undefined;
        if (prev && now - prev.created_at_ms < OTP_COOLDOWN_MS) {
          const wait = Math.ceil((OTP_COOLDOWN_MS - (now - prev.created_at_ms)) / 1000);
          return jsonResp({ error: `请 ${wait} 秒后再重新获取` }, 429);
        }

        const code = generateNumericCode(6);
        const salt = crypto.getRandomValues(new Uint8Array(16));
        const codeHash = await sha256(concatBytes(salt, te.encode(`:bind:${accRow.id}:${code}`)));

        let dispatched: { provider: string };
        try {
          if (target.channel === "email") {
            dispatched = await dispatchEmailOtp(this.env, target.normalized, code, "bind");
          } else {
            dispatched = await dispatchSmsOtp(
              this.env,
              target.normalized,
              target.plainPhone,
              code,
              "bind"
            );
          }
        } catch (err: unknown) {
          if (err instanceof GatewayNotConfiguredError) {
            return jsonResp({ error: err.message, code: "GATEWAY_NOT_CONFIGURED", channel: err.channel }, 503);
          }
          return jsonResp({ error: err instanceof Error ? err.message : "验证码发送失败" }, 502);
        }

        this.sql.exec(`DELETE FROM otp_codes WHERE expires_at_ms < ?`, now);
        this.sql.exec(
          `INSERT OR REPLACE INTO otp_codes
           (account, code_hash_hex, salt_hex, attempts, created_at_ms, expires_at_ms, channel, purpose, target_uid)
           VALUES (?, ?, ?, 0, ?, ?, ?, 'bind', ?)`,
          otpKey,
          toHex(codeHash),
          toHex(salt),
          now,
          now + OTP_TTL_MS,
          target.channel,
          accRow.id
        );

        return jsonResp({
          ok: true,
          channel: target.channel,
          provider: dispatched.provider,
          masked_target: target.masked,
          expires_in_sec: Math.floor(OTP_TTL_MS / 1000),
        });
      } catch (e: unknown) {
        return jsonResp({ error: e instanceof Error ? e.message : "发送验证码失败" }, 400);
      }
    }

    if (path === "/api/account/verify-bind" && request.method === "POST") {
      const accRow = await this.requireAccountRow(request);
      if (!accRow) return jsonResp({ error: "未登录或登录已过期" }, 401);
      try {
        const body = (await request.json()) as { target?: string; code?: string; channel?: OtpChannel };
        const target = classifyOtpTarget(body.target || "", body.channel);
        const code = (body.code || "").trim();
        if (!/^\d{6}$/.test(code)) {
          return jsonResp({ error: "请输入 6 位数字验证码" }, 400);
        }
        const otpKey = `bind:${accRow.id}:${target.normalized}`;
        const row = this.sql
          .exec(`SELECT * FROM otp_codes WHERE account = ?`, otpKey)
          .toArray()[0] as
          | {
              code_hash_hex: string;
              salt_hex: string;
              attempts: number;
              expires_at_ms: number;
              purpose: string;
              target_uid: string;
            }
          | undefined;
        if (!row || Date.now() > row.expires_at_ms || row.purpose !== "bind" || row.target_uid !== accRow.id) {
          return jsonResp({ error: "验证码已过期，请重新获取" }, 400);
        }
        if (row.attempts >= OTP_MAX_ATTEMPTS) {
          this.sql.exec(`DELETE FROM otp_codes WHERE account = ?`, otpKey);
          return jsonResp({ error: "验证码错误次数过多，请重新获取" }, 429);
        }
        const actual = await sha256(
          concatBytes(fromHex(row.salt_hex), te.encode(`:bind:${accRow.id}:${code}`))
        );
        if (!ctEqual(actual, fromHex(row.code_hash_hex))) {
          this.sql.exec(
            `UPDATE otp_codes SET attempts = attempts + 1 WHERE account = ?`,
            otpKey
          );
          return jsonResp({ error: "验证码错误" }, 401);
        }
        // Re-check uniqueness right before write to close TOCTOU race
        const existingOwner = this.lookupAccountByIdentifier(target.normalized);
        if (existingOwner && existingOwner.id !== accRow.id) {
          return jsonResp({ error: "该联系方式已被其他账号绑定" }, 409);
        }
        this.sql.exec(`DELETE FROM otp_codes WHERE account = ?`, otpKey);
        if (target.channel === "email") {
          this.sql.exec(
            `UPDATE accounts SET email = ?, email_verified = 1 WHERE id = ?`,
            target.normalized,
            accRow.id
          );
          accRow.email = target.normalized;
          accRow.email_verified = 1;
        } else {
          this.sql.exec(
            `UPDATE accounts SET phone = ?, phone_verified = 1 WHERE id = ?`,
            target.normalized,
            accRow.id
          );
          accRow.phone = target.normalized;
          accRow.phone_verified = 1;
        }
        return jsonResp({ user: this.toPublicAccount(accRow) });
      } catch (e: unknown) {
        return jsonResp({ error: e instanceof Error ? e.message : "验证失败" }, 400);
      }
    }

    // ---- 5. Same-Account Device Binding & Live Online Directory ----
    if (path === "/api/devices/mine" && request.method === "GET") {
      const user = await this.requireAccount(request);
      if (!user) return jsonResp({ error: "未登录或登录已过期" }, 401);
      const onlineHosts = this.getOnlineHosts();
      const nowMs = Date.now();
      this.sql.exec(`DELETE FROM device_controls WHERE ? - updated_at_ms > ?`, nowMs, CONTROL_LEASE_TTL_MS);
      const activeControlMap = new Map<
        string,
        { controller_device_id: string; controller_name: string; started_at_ms: number }
      >();
      const ctrlRows = this.sql
        .exec(`SELECT target_device_id, controller_device_id, controller_name, started_at_ms FROM device_controls`)
        .toArray() as {
        target_device_id: string;
        controller_device_id: string;
        controller_name: string;
        started_at_ms: number;
      }[];
      for (const c of ctrlRows) {
        activeControlMap.set(c.target_device_id, c);
      }
      const rows = this.sql
        .exec(`SELECT * FROM devices WHERE owner_account_id = ? ORDER BY bound_at_ms ASC`, user.id)
        .toArray() as {
        device_id: string;
        short_id: string;
        hostname: string;
        os_name: string;
        alias: string;
        mac_address: string;
        allow_control: number;
        is_favorite: number;
        wallpaper_b64?: string;
        hardware_json?: string;
        installed_apps_json?: string;
        bound_at_ms: number;
        last_seen_ms: number;
      }[];

      const devices = [];
      for (const d of rows) {
        let shortId = d.short_id;
        if (!shortId) {
          shortId = await deriveShortId(d.device_id);
          this.sql.exec(`UPDATE devices SET short_id = ? WHERE device_id = ?`, shortId, d.device_id);
        }
        const live = onlineHosts.get(d.device_id);
        let hardware: Record<string, unknown> | null = null;
        if (d.hardware_json) {
          try {
            hardware = JSON.parse(d.hardware_json);
          } catch {}
        }
        let installedApps: unknown[] = [];
        if (d.installed_apps_json) {
          try {
            const parsed = JSON.parse(d.installed_apps_json);
            if (Array.isArray(parsed)) installedApps = parsed;
          } catch {}
        }
        const activeCtrl = live ? activeControlMap.get(d.device_id) : undefined;
        const resolvedOs = live?.meta.osName || d.os_name;
        const osLow = resolvedOs.toLowerCase();
        const isMobile =
          osLow.includes("android") ||
          osLow.includes("ios") ||
          osLow.includes("iphone") ||
          osLow.includes("ipad");
        const mobileOnline = isMobile && d.last_seen_ms > 0 && nowMs - d.last_seen_ms <= 65_000;
        devices.push({
          device_id: d.device_id,
          short_id: shortId,
          hostname: live?.meta.hostname || d.hostname,
          os_name: resolvedOs,
          alias: d.alias,
          mac_address: d.mac_address,
          allow_control: d.allow_control !== 0,
          is_favorite: d.is_favorite !== 0,
          wallpaper_b64: d.wallpaper_b64 || "",
          hardware,
          installed_apps: installedApps,
          online: Boolean(live) || mobileOnline,
          in_control: Boolean(activeCtrl),
          controlled_by_id: activeCtrl?.controller_device_id || "",
          controlled_by_name: activeCtrl?.controller_name || "",
          control_since_ms: activeCtrl?.started_at_ms || 0,
          bound_at_ms: d.bound_at_ms,
          last_seen_ms: d.last_seen_ms,
        });
      }
      return jsonResp({
        user,
        stun: this.env.PUBLIC_STUN_ADDR || "stun.miwifi.com:3478",
        devices,
      });
    }

    if (path === "/api/devices/heartbeat" && request.method === "POST") {
      const user = await this.requireAccount(request);
      if (!user) return jsonResp({ error: "未登录或登录已过期" }, 401);
      const body = (await request.json()) as {
        device_id?: string;
        online?: boolean;
        hardware?: Record<string, unknown>;
      };
      const rawId = (body.device_id || "").trim();
      if (!rawId) return jsonResp({ error: "缺少 device_id" }, 400);
      const row = this.sql
        .exec(`SELECT device_id, owner_account_id, hardware_json FROM devices WHERE device_id = ? OR short_id = ?`, rawId, rawId)
        .toArray()[0] as { device_id: string; owner_account_id: string; hardware_json?: string } | undefined;
      if (!row) return jsonResp({ error: "设备不存在或已移除" }, 404);
      if (row.owner_account_id !== user.id) return jsonResp({ error: "无权更新该设备状态" }, 403);
      const nextSeen = body.online === false ? 0 : Date.now();
      let hardwareJson = row.hardware_json || "";
      if (body.hardware && typeof body.hardware === "object") {
        const serialized = JSON.stringify(body.hardware);
        if (serialized.length <= 4096) hardwareJson = serialized;
      }
      this.sql.exec(
        `UPDATE devices SET last_seen_ms = ?, hardware_json = ? WHERE device_id = ?`,
        nextSeen,
        hardwareJson,
        row.device_id
      );
      return jsonResp({ ok: true });
    }

    if (path === "/api/devices/bind" && request.method === "POST") {
      const user = await this.requireAccount(request);
      if (!user) return jsonResp({ error: "未登录或登录已过期" }, 401);
      const body = (await request.json()) as {
        device_id?: string;
        hostname?: string;
        os_name?: string;
        alias?: string;
        allow_control?: boolean;
        mac_address?: string;
        wallpaper_b64?: string;
        hardware?: Record<string, unknown>;
        installed_apps?: unknown[];
        public_key_hex?: string;
        bind_timestamp?: number;
        bind_signature_hex?: string;
      };
      const deviceId = (body.device_id || "").trim().slice(0, 64);
      if (!deviceId) return jsonResp({ error: "device_id 不能为空" }, 400);

      // SEC-03: Cryptographically require target device Ed25519 private-key Proof-of-Possession (PoP),
      // matching `qlink-hub`'s `bind_device_handler` (verified request signature headers OR body PoP).
      const hdrSig = request.headers.get("X-Qlink-Signature")?.trim() || "";
      const hdrDevId = request.headers.get("X-Qlink-Device-Id")?.trim() || "";
      const hdrPub = request.headers.get("X-Qlink-Pubkey")?.trim() || "";
      const hdrPubBytes = hdrPub ? fromHex(hdrPub) : new Uint8Array(0);
      const headerPopOk =
        hdrSig.length > 0 &&
        hdrDevId === deviceId &&
        hdrPubBytes.length === 32 &&
        deriveDeviceIdFromPubkey(hdrPubBytes) === deviceId;

      const nowSec = Math.floor(Date.now() / 1000);
      const bodyPopOk =
        typeof body.public_key_hex === "string" &&
        typeof body.bind_timestamp === "number" &&
        typeof body.bind_signature_hex === "string"
          ? await verifyBindDevicePop(
              user.id,
              deviceId,
              body.public_key_hex,
              body.bind_timestamp,
              body.bind_signature_hex,
              nowSec,
              deriveDeviceIdFromPubkey,
              verifyEd25519Signature
            )
          : false;

      if (!headerPopOk && !bodyPopOk) {
        return jsonResp(
          {
            error: "设备绑定缺少目标设备 Ed25519 私钥持有证明 (PoP)",
            code: "device_pop_required",
          },
          403
        );
      }

      const existing = this.sql
        .exec(`SELECT * FROM devices WHERE device_id = ?`, deviceId)
        .toArray()[0] as
        | {
            owner_account_id: string;
            short_id: string;
            hostname: string;
            os_name: string;
            alias: string;
            mac_address: string;
            allow_control: number;
            is_favorite: number;
            wallpaper_b64?: string;
            hardware_json?: string;
            installed_apps_json?: string;
            bound_at_ms: number;
          }
        | undefined;

      if (existing && existing.owner_account_id !== user.id) {
        return jsonResp(
          { error: "该设备已绑定至其他账号，请先在原账号移除该设备后再绑定" },
          403
        );
      }

      const now = Date.now();
      const shortId = existing?.short_id || (await deriveShortId(deviceId));
      const hostname = ((body.hostname || "").trim() || existing?.hostname || "My Device").slice(0, 64);
      const osName = ((body.os_name || "").trim() || existing?.os_name || "unknown").slice(0, 32);
      const alias = ((body.alias || "").trim() || existing?.alias || hostname).slice(0, 64);
      const mac = ((body.mac_address || "").trim() || existing?.mac_address || "").slice(0, 32);
      const allow =
        body.allow_control !== undefined
          ? body.allow_control
            ? 1
            : 0
          : existing?.allow_control ?? 1;
      const fav = existing?.is_favorite ?? 0;
      const boundAt = existing?.bound_at_ms ?? now;

      let wallpaper = existing?.wallpaper_b64 || "";
      if (typeof body.wallpaper_b64 === "string" && body.wallpaper_b64.length > 0) {
        // Strict size + prefix validation (<= 96KB data URI jpeg/webp/png)
        if (
          body.wallpaper_b64.length <= 98_304 &&
          /^data:image\/(jpeg|jpg|png|webp);base64,[A-Za-z0-9+/=]+$/.test(body.wallpaper_b64)
        ) {
          wallpaper = body.wallpaper_b64;
        }
      }
      let hardwareJson = existing?.hardware_json || "";
      if (body.hardware && typeof body.hardware === "object") {
        const serialized = JSON.stringify(body.hardware);
        if (serialized.length <= 4096) {
          hardwareJson = serialized;
        }
      }
      let installedAppsJson = existing?.installed_apps_json || "";
      if (Array.isArray(body.installed_apps)) {
        const sanitized = body.installed_apps
          .filter((item): item is Record<string, unknown> => Boolean(item) && typeof item === "object")
          .slice(0, 120)
          .map((item) => ({
            name: String(item.name || "").trim().slice(0, 80),
            target: String(item.target || "").trim().slice(0, 260),
            icon:
              typeof item.icon === "string" &&
              item.icon.length <= 8192 &&
              /^data:image\/(png|jpeg|jpg|webp);base64,[A-Za-z0-9+/=]+$/.test(item.icon)
                ? item.icon
                : "",
          }))
          .filter((item) => item.name.length > 0 && item.target.length > 0);
        const serialized = JSON.stringify(sanitized);
        if (serialized.length <= 450_000) {
          installedAppsJson = serialized;
        }
      }

      this.sql.exec(
        `INSERT OR REPLACE INTO devices
         (device_id, short_id, owner_account_id, hostname, os_name, alias, mac_address, allow_control, is_favorite, wallpaper_b64, hardware_json, installed_apps_json, bound_at_ms, last_seen_ms)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)`,
        deviceId,
        shortId,
        user.id,
        hostname,
        osName,
        alias,
        mac,
        allow,
        fav,
        wallpaper,
        hardwareJson,
        installedAppsJson,
        boundAt,
        now
      );
      pushAllowControlSyncToOnlineHost(
        this.sql,
        this.getOnlineHosts(),
        CF_PROTO_ADAPTER,
        deviceId,
        allow !== 0
      );

      return jsonResp({
        device: {
          device_id: deviceId,
          short_id: shortId,
          owner_account_id: user.id,
          hostname,
          os_name: osName,
          alias,
          mac_address: mac,
          allow_control: allow !== 0,
          is_favorite: fav !== 0,
          wallpaper_b64: wallpaper,
          hardware: hardwareJson ? JSON.parse(hardwareJson) : null,
          installed_apps: installedAppsJson ? JSON.parse(installedAppsJson) : [],
          bound_at_ms: boundAt,
          last_seen_ms: now,
        },
      });
    }

    if (path.startsWith("/api/devices/")) {
      const user = await this.requireAccount(request);
      if (!user) return jsonResp({ error: "未登录或登录已过期" }, 401);
      const subPath = path.slice("/api/devices/".length);

      // POST /api/devices/:id/control-session  (acquire / heartbeat / release active control lease & pop nudges)
      if (subPath.endsWith("/control-session") && request.method === "POST") {
        const rawId = decodeURIComponent(subPath.slice(0, -"/control-session".length));
        const targetId = this.resolveTargetDeviceId(rawId);
        const body = (await request.json().catch(() => ({}))) as {
          action?: string;
          controller_device_id?: string;
          controller_name?: string;
        };
        const action = (body.action || "heartbeat").trim().toLowerCase();
        const ctrlId = (body.controller_device_id || "").trim().slice(0, 96);
        const ctrlName = (body.controller_name || "另一台设备").trim().slice(0, 64) || "另一台设备";
        if (!targetId || (!ctrlId && action !== "force_disconnect")) {
          return jsonResp({ error: "缺少设备标识" }, 400);
        }

        const nowMs = Date.now();
        this.sql.exec(`DELETE FROM device_controls WHERE ? - updated_at_ms > ?`, nowMs, CONTROL_LEASE_TTL_MS);
        this.sql.exec(`DELETE FROM control_nudges WHERE ? - created_at_ms > ?`, nowMs, CONTROL_NUDGE_TTL_MS);

        if (action === "force_disconnect") {
          const devRow = this.sql
            .exec(`SELECT owner_account_id FROM devices WHERE device_id = ?`, targetId)
            .toArray()[0] as { owner_account_id: string } | undefined;
          if (!devRow || devRow.owner_account_id !== user.id) {
            return jsonResp({ error: "无权断开此设备的远程控制" }, 403);
          }
          pushForceDisconnectToOnlineHost(
            this.sql,
            this.getOnlineHosts(),
            CF_PROTO_ADAPTER,
            targetId,
            "",
            "force_disconnect",
            false
          );
          return jsonResp({ ok: true, in_control: false, nudges: [] });
        }

        if (action === "release") {
          this.sql.exec(
            `DELETE FROM device_controls WHERE target_device_id = ? AND controller_device_id = ?`,
            targetId,
            ctrlId
          );
          this.sql.exec(`DELETE FROM control_nudges WHERE target_device_id = ?`, targetId);
          return jsonResp({ ok: true, in_control: false, nudges: [] });
        }

        const existing = this.sql
          .exec(
            `SELECT controller_device_id, controller_name, started_at_ms, updated_at_ms FROM device_controls WHERE target_device_id = ?`,
            targetId
          )
          .toArray()[0] as
          | {
              controller_device_id: string;
              controller_name: string;
              started_at_ms: number;
              updated_at_ms: number;
            }
          | undefined;

        if (existing && existing.controller_device_id !== ctrlId) {
          return jsonResp(
            {
              ok: false,
              busy: true,
              controlled_by_id: existing.controller_device_id,
              controlled_by_name: existing.controller_name,
              error: `该设备正在被「${existing.controller_name}」控制中`,
            },
            409
          );
        }

        const ctrlCanonical = this.resolveTargetDeviceId(ctrlId);
        const leaseConflict = checkControlLeaseConflict(
          this.sql,
          targetId,
          ctrlId,
          ctrlCanonical,
          targetId,
          nowMs
        );
        if (leaseConflict) {
          return jsonResp({ ok: false, busy: true, error: leaseConflict }, 409);
        }

        const startedAt = existing?.started_at_ms || nowMs;
        this.sql.exec(
          `INSERT OR REPLACE INTO device_controls (target_device_id, controller_device_id, controller_name, started_at_ms, updated_at_ms)
           VALUES (?, ?, ?, ?, ?)`,
          targetId,
          ctrlId,
          ctrlName,
          startedAt,
          nowMs
        );

        const nudges = this.sql
          .exec(
            `SELECT id, from_device_id, from_name, created_at_ms FROM control_nudges
             WHERE target_device_id = ? AND from_device_id != ? ORDER BY created_at_ms ASC LIMIT 8`,
            targetId,
            ctrlId
          )
          .toArray() as {
          id: string;
          from_device_id: string;
          from_name: string;
          created_at_ms: number;
        }[];

        if (nudges.length > 0) {
          this.sql.exec(`DELETE FROM control_nudges WHERE target_device_id = ?`, targetId);
        }
        return jsonResp({ ok: true, in_control: true, nudges });
      }

      // POST /api/devices/:id/nudge  (Device C prompts active controller A: "C 想控制此设备")
      if (subPath.endsWith("/nudge") && request.method === "POST") {
        const rawId = decodeURIComponent(subPath.slice(0, -"/nudge".length));
        const targetId = this.resolveTargetDeviceId(rawId);
        const body = (await request.json().catch(() => ({}))) as {
          from_device_id?: string;
          from_name?: string;
        };
        const fromId = (body.from_device_id || "").trim().slice(0, 96);
        const fromName = (body.from_name || "另一台设备").trim().slice(0, 64) || "另一台设备";
        if (!targetId || !fromId) return jsonResp({ error: "缺少设备信息" }, 400);

        const devRow = this.sql
          .exec(`SELECT owner_account_id FROM devices WHERE device_id = ?`, targetId)
          .toArray()[0] as { owner_account_id: string } | undefined;
        if (devRow && devRow.owner_account_id !== user.id) {
          return jsonResp({ error: "无权操作其他账号设备" }, 403);
        }

        const nowMs = Date.now();
        this.sql.exec(`DELETE FROM device_controls WHERE ? - updated_at_ms > ?`, nowMs, CONTROL_LEASE_TTL_MS);
        this.sql.exec(`DELETE FROM control_nudges WHERE ? - created_at_ms > ?`, nowMs, CONTROL_NUDGE_TTL_MS);

        const active = this.sql
          .exec(
            `SELECT controller_device_id, controller_name FROM device_controls WHERE target_device_id = ?`,
            targetId
          )
          .toArray()[0] as { controller_device_id: string; controller_name: string } | undefined;

        if (!active) {
          return jsonResp({ ok: false, free: true, message: "设备当前空闲，可直接连接" });
        }
        if (active.controller_device_id === fromId) {
          return jsonResp({ ok: false, message: "当前正由本机控制此设备" }, 400);
        }

        if (!this.checkRateLimit(`nudge:${targetId}:${fromId}`, 1, CONTROL_NUDGE_COOLDOWN_MS)) {
          return jsonResp({ error: "已发送提醒，请稍后再试" }, 429);
        }

        const nudgeId = toHex(crypto.getRandomValues(new Uint8Array(8)));
        this.sql.exec(
          `INSERT INTO control_nudges (id, target_device_id, from_device_id, from_name, created_at_ms)
           VALUES (?, ?, ?, ?, ?)`,
          nudgeId,
          targetId,
          fromId,
          fromName,
          nowMs
        );
        return jsonResp({
          ok: true,
          controlled_by_name: active.controller_name,
          message: `已提醒正在控制此设备的「${active.controller_name}」`,
        });
      }

      // POST /api/devices/:id/power  (out-of-band shutdown/reboot over online Host WS without entering desktop)
      if (subPath.endsWith("/power") && request.method === "POST") {
        const rawId = decodeURIComponent(subPath.slice(0, -"/power".length));
        const targetId = this.resolveTargetDeviceId(rawId) || rawId;
        const body = (await request.json().catch(() => ({}))) as {
          action?: string;
          from_device_id?: string;
        };
        const action = (body.action || "").trim().toLowerCase();
        if (action !== "shutdown" && action !== "reboot") {
          return jsonResp({ error: "不支持的电源指令，仅支持 shutdown / reboot" }, 400);
        }
        const row = this.sql
          .exec(`SELECT owner_account_id, allow_control FROM devices WHERE device_id = ?`, targetId)
          .toArray()[0] as { owner_account_id: string; allow_control: number } | undefined;
        if (!row || row.owner_account_id !== user.id) {
          return jsonResp({ error: "无权操作此设备（仅限本人账号已绑定设备）" }, 403);
        }
        if (!row.allow_control) {
          return jsonResp({ error: "该设备已关闭允许远程控制开关" }, 403);
        }
        const fromId = (body.from_device_id || "").trim().slice(0, 96);
        if (fromId && fromId === targetId) {
          return jsonResp({ error: "不支持通过远控接口关闭当前本机" }, 400);
        }
        if (!this.checkRateLimit(`power:${targetId}`, 1, 10_000)) {
          return jsonResp({ error: "电源指令刚刚已下发，请 10 秒后再试" }, 429);
        }
        const host = this.getOnlineHosts().get(targetId);
        if (!host) {
          return jsonResp({ error: "设备当前离线，无法执行远程关机/重启" }, 409);
        }
        try {
          host.ws.send(encodeRemotePower(action, fromId, Math.floor(Date.now() / 1000)));
        } catch {
          return jsonResp({ error: "被控端信令通道异常，请稍后重试" }, 503);
        }
        const verb = action === "reboot" ? "重启" : "关机";
        return jsonResp({ ok: true, delivered: true, action, message: `已向设备下发${verb}指令` });
      }

      // POST /api/devices/:id/unbind  (HTTP-method-safe alias for DELETE /api/devices/:id)
      const isPostUnbind = subPath.endsWith("/unbind") && request.method === "POST";
      const rawDeviceId = decodeURIComponent(
        isPostUnbind ? subPath.slice(0, -"/unbind".length) : subPath
      );
      const deviceId = this.resolveTargetDeviceId(rawDeviceId) || rawDeviceId;

      const row = this.sql
        .exec(`SELECT * FROM devices WHERE device_id = ?`, deviceId)
        .toArray()[0] as
        | {
            owner_account_id: string;
            alias: string;
            allow_control: number;
            mac_address: string;
            is_favorite: number;
          }
        | undefined;
      if (!row) return jsonResp({ error: "设备不存在" }, 404);
      if (row.owner_account_id !== user.id) return jsonResp({ error: "无权操作其他账号设备" }, 403);

      if (request.method === "PATCH") {
        const body = (await request.json()) as {
          alias?: string;
          allow_control?: boolean;
          mac_address?: string;
          is_favorite?: boolean;
        };
        const alias = body.alias !== undefined ? body.alias.trim() : row.alias;
        const allow =
          body.allow_control !== undefined ? (body.allow_control ? 1 : 0) : row.allow_control;
        const mac = body.mac_address !== undefined ? body.mac_address.trim() : row.mac_address;
        const fav =
          body.is_favorite !== undefined ? (body.is_favorite ? 1 : 0) : row.is_favorite;
        this.sql.exec(
          `UPDATE devices SET alias = ?, allow_control = ?, mac_address = ?, is_favorite = ? WHERE device_id = ?`,
          alias,
          allow,
          mac,
          fav,
          deviceId
        );
        if (body.allow_control === false) {
          pushForceDisconnectToOnlineHost(
            this.sql,
            this.getOnlineHosts(),
            CF_PROTO_ADAPTER,
            deviceId,
            "",
            "control_disabled",
            true
          );
        } else if (body.allow_control === true) {
          pushAllowControlSyncToOnlineHost(
            this.sql,
            this.getOnlineHosts(),
            CF_PROTO_ADAPTER,
            deviceId,
            true
          );
        }
        return jsonResp({ ok: true });
      }

      if (request.method === "DELETE" || isPostUnbind) {
        const onlineHosts = this.getOnlineHosts();
        const sockets = this.ctx.getWebSockets();
        this.sql.exec(`DELETE FROM devices WHERE device_id = ?`, deviceId);
        evictDeviceEverywhere(
          this.sql,
          onlineHosts,
          sockets,
          CF_PROTO_ADAPTER,
          deviceId,
          "device_unbound",
          true
        );
        this.sql.exec(
          `DELETE FROM device_controls WHERE target_device_id = ? OR controller_device_id = ?`,
          deviceId,
          deviceId
        );
        this.sql.exec(
          `DELETE FROM control_nudges WHERE target_device_id = ? OR from_device_id = ?`,
          deviceId,
          deviceId
        );
        return jsonResp({ ok: true, removed: true });
      }
    }

    return jsonResp({ error: "not found" }, 404);
  }

  async webSocketMessage(ws: WebSocket, message: ArrayBuffer | string): Promise<void> {
    if (typeof message === "string") return;
    if (message.byteLength > 65_536) return; // Guard against oversized frame DoS
    const raw = new Uint8Array(message);

    // Fast-path: E2EE QUIC WebSocket Relay Tunnel (`[0x04 | 16-byte session_id | quic_datagram]`)
    // Strictly routed only between the authenticated Host and Viewer paired on `session_id`.
    if (raw.length > 17 && raw[0] === 0x04) {
      if (!this.getAllowPureRelay()) return;
      const sessionId = td.decode(raw.subarray(1, 17));
      const senderMeta = ws.deserializeAttachment() as WsMeta | null;
      if (!senderMeta) return;
      if (senderMeta.kind === "viewer") {
        if (senderMeta.sessionId !== sessionId || !senderMeta.targetDeviceId) return;
        const host = this.getOnlineHosts().get(senderMeta.targetDeviceId);
        if (host) {
          try {
            host.ws.send(raw);
          } catch {}
        }
      } else if (senderMeta.kind === "host" && senderMeta.deviceId) {
        const viewer = this.findViewerBySession(sessionId);
        if (viewer && viewer.meta.targetDeviceId === senderMeta.deviceId) {
          try {
            viewer.ws.send(raw);
          } catch {}
        }
      }
      return;
    }

    try {
      const envFields = parseFields(raw);
      if (envFields.length === 0) return;
      const body = envFields[0];
      if (!body.bytes) return;

      switch (body.fieldNum) {
        case 6: {
          const f = parseFields(body.bytes);
          const ts = getVarintField(f, 1);
          ws.send(encodePong(ts));
          break;
        }
        case 7:
          break;
        case 1: {
          const f = parseFields(body.bytes);
          const deviceId = getStringField(f, 1);
          const pubKey = getBytesField(f, 2);
          const hostname = getStringField(f, 3);
          const osName = getStringField(f, 4);
          const tsUnix = getVarintField(f, 5);
          const sig = getBytesField(f, 6);
          const protoVer = Number(getVarintField(f, 7));

          if (protoVer < 3) {
            ws.send(encodeRegisterAck(false, "UPGRADE_REQUIRED: Qlink v3.0 protocol required", 15, ""));
            return;
          }

          // 1. Cryptographically verify deviceId derives from pubKey (prevents DeviceID spoofing / host kick)
          if (pubKey.length !== 32 || deriveDeviceIdFromPubkey(pubKey) !== deviceId) {
            ws.send(encodeRegisterAck(false, "device_id does not match Ed25519 public key", 15, ""));
            return;
          }
          // 2. Enforce 5-minute timestamp window (prevents signature replay)
          const nowSec = Math.floor(Date.now() / 1000);
          if (Math.abs(nowSec - Number(tsUnix)) > 300) {
            ws.send(encodeRegisterAck(false, "registration timestamp expired", 15, ""));
            return;
          }
          const signMsg = te.encode(`REGISTER:${deviceId}:${tsUnix.toString()}`);
          const valid = await verifyEd25519Signature(pubKey, signMsg, sig);
          if (!valid) {
            ws.send(encodeRegisterAck(false, "invalid Ed25519 signature", 15, ""));
            return;
          }

          for (const other of this.ctx.getWebSockets()) {
            if (other === ws) continue;
            const m = other.deserializeAttachment() as WsMeta | null;
            if (m?.kind === "host" && m.deviceId === deviceId) {
              try {
                other.close(1000, "replaced by new host connection");
              } catch {}
            }
          }

          ws.serializeAttachment({
            kind: "host",
            deviceId,
            hostname,
            osName,
          } satisfies WsMeta);

          this.sql.exec(
            `UPDATE devices SET last_seen_ms = ?, hostname = ?, os_name = ? WHERE device_id = ?`,
            Date.now(),
            hostname,
            osName,
            deviceId
          );

          const stun = this.env.PUBLIC_STUN_ADDR || "stun.miwifi.com:3478";
          ws.send(encodeRegisterAck(true, "", 15, stun));
          const devAllowRow = this.sql
            .exec(`SELECT allow_control FROM devices WHERE device_id = ?`, deviceId)
            .toArray()[0] as { allow_control: number } | undefined;
          if (devAllowRow && devAllowRow.allow_control === 0) {
            ws.send(encodeAllowControlSync(false, nowSec));
          }
          break;
        }
        case 3: {
          const requireSignature = ["1", "true", "yes", "strict"].includes(
            (this.env.QLINK_REQUIRE_SIGNATURE || "").trim().toLowerCase()
          );
          await handleCfConnectRequest({
            sql: this.sql,
            proto: CF_PROTO_ADAPTER,
            ws,
            rawBodyBytes: body.bytes,
            hosts: this.getOnlineHosts(),
            areSameAccount: (a, b) => this.areSameAccount(a, b),
            allowPureRelay: this.getAllowPureRelay(),
            allowCfRelay: this.getAllowCfRelay(),
            requireSignature,
          });
          break;
        }
        case 4: {
          // ConnectResponse — strictly verify sender is the authenticated target Host for this session!
          const senderMeta = ws.deserializeAttachment() as WsMeta | null;
          if (senderMeta?.kind !== "host" || !senderMeta.deviceId) return;

          const f = parseFields(body.bytes);
          const sessionId = getStringField(f, 1);
          const accepted = getVarintField(f, 2) !== 0n;
          const hostPubKey = getBytesField(f, 4);

          const viewer = this.findViewerBySession(sessionId);
          if (!viewer || viewer.meta.targetDeviceId !== senderMeta.deviceId) {
            return;
          }
          viewer.ws.send(wrapEnvelope(4, body.bytes));
          if (accepted) {
            ws.send(encodeHostGrantEcho(sessionId, hostPubKey));
          }
          break;
        }
        case 5: {
          // Bidirectional CandidateTrickle verified by session ownership
          const senderMeta = ws.deserializeAttachment() as WsMeta | null;
          if (!senderMeta) return;
          const f = parseFields(body.bytes);
          const sessionId = getStringField(f, 1);
          if (!sessionId) return;
          if (senderMeta.kind === "host" && senderMeta.deviceId) {
            const viewer = this.findViewerBySession(sessionId);
            if (viewer && viewer.meta.targetDeviceId === senderMeta.deviceId) {
              viewer.ws.send(wrapEnvelope(5, body.bytes));
            }
          } else if (senderMeta.kind === "viewer" && senderMeta.sessionId === sessionId && senderMeta.targetDeviceId) {
            const target = findOnlineHostById(this.getOnlineHosts(), senderMeta.targetDeviceId);
            if (target) {
              target.ws.send(wrapEnvelope(5, body.bytes));
            }
          }
          break;
        }
      }
    } catch {
      // Ignore malformed signaling frame
    }
  }

  async webSocketClose(ws: WebSocket): Promise<void> {
    try {
      const meta = ws.deserializeAttachment() as WsMeta | null;
      if (meta?.kind === "host" && meta.deviceId) {
        const stillOnline = this.getOnlineHosts().has(meta.deviceId);
        if (!stillOnline) {
          this.sql.exec(`DELETE FROM device_controls WHERE target_device_id = ?`, meta.deviceId);
          this.sql.exec(`DELETE FROM control_nudges WHERE target_device_id = ?`, meta.deviceId);
        }
      }
      ws.close();
    } catch {}
  }

  async webSocketError(ws: WebSocket): Promise<void> {
    try {
      const meta = ws.deserializeAttachment() as WsMeta | null;
      if (meta?.kind === "host" && meta.deviceId) {
        const stillOnline = this.getOnlineHosts().has(meta.deviceId);
        if (!stillOnline) {
          this.sql.exec(`DELETE FROM device_controls WHERE target_device_id = ?`, meta.deviceId);
          this.sql.exec(`DELETE FROM control_nudges WHERE target_device_id = ?`, meta.deviceId);
        }
      }
      ws.close(1011, "socket_error");
    } catch {}
  }
}

/**
 * Stateless per-session sharded WebSocket binary relay for E2EE QUIC datagrams.
 * Authenticated at the edge via Aliyun-signed V2 role+cap-bound HMAC-SHA256 short-lived tokens;
 * enforces 1h+1v room cap, reconnect-storm rate limit, <=cap_kbps & <=1800 msg/s token bucket,
 * 2048B frame limit, 60s idle timeout, and 4h absolute room lifetime.
 */
interface RelayWsAttachment {
  role: "h" | "v";
  createdAtMs: number;
  capKbps: number;
}

interface RelayPersistedState {
  createdAtMs: number;
  lastActivityMs: number;
  capKbps: number;
  connectTimestamps: Record<"h" | "v", number[]>;
}

const RELAY_STORAGE_STATE_KEY = "relay_lifecycle_v1";
const RELAY_ACTIVITY_PERSIST_INTERVAL_MS = 10_000;

export class QlinkRelayDO extends DurableObject<Env> {
  private hydrated = false;
  private hydratePromise: Promise<void> | null = null;
  private createdAtMs = 0;
  private lastActivityMs = 0;
  private lastPersistedActivityMs = 0;
  private firstMessagePersisted = false;
  private persistInFlight = false;
  private capKbps = RELAY_MAX_CAP_KBPS;
  private capBytesPerSec = (RELAY_MAX_CAP_KBPS * 1000) / 8;
  private bucketTokensBytes = Math.floor((RELAY_MAX_CAP_KBPS * 1000) / 8 / 4);
  private bucketLastRefillMs = 0;
  private msgWindowSec = 0;
  private msgWindowCount = 0;
  private connectTimestamps: Record<"h" | "v", number[]> = { h: [], v: [] };

  private hydrateState(now: number): Promise<void> {
    if (this.hydrated) return Promise.resolve();
    if (!this.hydratePromise) {
      this.hydratePromise = this.doHydrateState(now).finally(() => {
        this.hydratePromise = null;
      });
    }
    return this.hydratePromise;
  }

  private async doHydrateState(now: number): Promise<void> {
    let stored: RelayPersistedState | undefined;
    try {
      stored = await this.ctx.storage.get<RelayPersistedState>(RELAY_STORAGE_STATE_KEY);
    } catch {}

    let earliestCreated =
      stored && typeof stored.createdAtMs === "number" && stored.createdAtMs > 0
        ? stored.createdAtMs
        : 0;
    const storedLastActivity =
      stored && typeof stored.lastActivityMs === "number" && stored.lastActivityMs > 0
        ? stored.lastActivityMs
        : 0;
    let minCapKbps =
      stored && typeof stored.capKbps === "number" && stored.capKbps >= RELAY_MIN_CAP_KBPS
        ? Math.min(stored.capKbps, RELAY_MAX_CAP_KBPS)
        : RELAY_MAX_CAP_KBPS;

    if (stored && stored.connectTimestamps) {
      for (const r of ["h", "v"] as const) {
        const list = stored.connectTimestamps[r];
        if (Array.isArray(list)) {
          this.connectTimestamps[r] = list.filter(
            (ts): ts is number => typeof ts === "number" && now - ts < RELAY_RECONNECT_WINDOW_MS
          );
        }
      }
    }

    for (const sock of this.ctx.getWebSockets()) {
      try {
        const att = sock.deserializeAttachment() as RelayWsAttachment | null;
        if (att && typeof att.createdAtMs === "number" && att.createdAtMs > 0) {
          earliestCreated =
            earliestCreated === 0 ? att.createdAtMs : Math.min(earliestCreated, att.createdAtMs);
        }
        if (att && typeof att.capKbps === "number" && att.capKbps >= RELAY_MIN_CAP_KBPS) {
          minCapKbps = Math.min(minCapKbps, Math.min(att.capKbps, RELAY_MAX_CAP_KBPS));
        }
      } catch {}
    }

    if (earliestCreated > 0) {
      this.createdAtMs = earliestCreated;
    }
    this.capKbps = minCapKbps;
    this.capBytesPerSec = (minCapKbps * 1000) / 8;
    this.bucketTokensBytes = Math.max(8192, Math.floor(this.capBytesPerSec / 4));
    this.bucketLastRefillMs = now;

    // [P0-3] NEVER fabricate `lastActivityMs = now` when waking from DO Hibernation!
    // Restore the persisted timestamp (or fall back to `earliestCreated`) so real idle >=60s
    // is always enforced on alarm() wakeups.
    if (storedLastActivity > 0) {
      this.lastActivityMs = storedLastActivity;
      this.lastPersistedActivityMs = storedLastActivity;
    } else if (earliestCreated > 0) {
      this.lastActivityMs = earliestCreated;
    }
    this.hydrated = true;
  }

  private async persistState(now: number): Promise<void> {
    if (this.persistInFlight) return;
    this.persistInFlight = true;
    this.lastPersistedActivityMs = now;
    this.connectTimestamps.h = this.connectTimestamps.h.filter(
      (ts) => now - ts < RELAY_RECONNECT_WINDOW_MS
    );
    this.connectTimestamps.v = this.connectTimestamps.v.filter(
      (ts) => now - ts < RELAY_RECONNECT_WINDOW_MS
    );
    const state: RelayPersistedState = {
      createdAtMs: this.createdAtMs,
      lastActivityMs: this.lastActivityMs,
      capKbps: this.capKbps,
      connectTimestamps: {
        h: this.connectTimestamps.h,
        v: this.connectTimestamps.v,
      },
    };
    try {
      await this.ctx.storage.put(RELAY_STORAGE_STATE_KEY, state);
    } catch {
    } finally {
      this.persistInFlight = false;
    }
  }

  private closeAll(code: number, reason: string): void {
    for (const sock of this.ctx.getWebSockets()) {
      try {
        sock.close(code, reason);
      } catch {}
    }
  }

  private async scheduleLifecycleAlarm(now: number): Promise<void> {
    if (this.createdAtMs === 0) return;
    const idleAt = (this.lastActivityMs || this.createdAtMs) + RELAY_IDLE_TIMEOUT_MS;
    const maxAt = this.createdAtMs + RELAY_MAX_LIFETIME_MS;
    const nextAt = Math.max(now + 1000, Math.min(idleAt, maxAt));
    try {
      await this.ctx.storage.setAlarm(nextAt);
    } catch {}
  }

  async fetch(request: Request): Promise<Response> {
    const relaySecHeaders = {
      "Cache-Control": "no-store",
      "X-Content-Type-Options": "nosniff",
    };
    const url = new URL(request.url);
    const roles = url.searchParams.getAll("role");
    const role = roles[0];
    if (roles.length !== 1 || (role !== "v" && role !== "h")) {
      return new Response("Bad role", { status: 400, headers: relaySecHeaders });
    }
    const now = Date.now();
    await this.hydrateState(now);

    if (this.createdAtMs > 0 && now - this.createdAtMs >= RELAY_MAX_LIFETIME_MS) {
      this.closeAll(1000, "max_lifetime");
      return new Response("Session expired", { status: 410, headers: relaySecHeaders });
    }

    // SEC-3: Reject reconnect storms (>6 connects / 60s per role), persisted across hibernation.
    const recent = this.connectTimestamps[role].filter(
      (ts) => now - ts < RELAY_RECONNECT_WINDOW_MS
    );
    if (recent.length >= RELAY_MAX_CONNECTS_PER_MIN) {
      this.connectTimestamps[role] = recent;
      return new Response("Too Many Requests", {
        status: 429,
        headers: { ...relaySecHeaders, "Retry-After": "60" },
      });
    }
    recent.push(now);
    this.connectTimestamps[role] = recent;

    const rawCap = Number(url.searchParams.get("cap") || String(RELAY_MAX_CAP_KBPS));
    const capKbps =
      Number.isInteger(rawCap) && rawCap >= RELAY_MIN_CAP_KBPS
        ? Math.min(rawCap, RELAY_MAX_CAP_KBPS)
        : RELAY_MAX_CAP_KBPS;
    const capBps = (capKbps * 1000) / 8;

    if (this.createdAtMs === 0) {
      this.createdAtMs = now;
      this.capKbps = capKbps;
      this.capBytesPerSec = capBps;
      this.bucketTokensBytes = Math.max(8192, Math.floor(capBps / 4));
      this.bucketLastRefillMs = now;
    } else {
      this.capKbps = Math.min(this.capKbps, capKbps);
      this.capBytesPerSec = (this.capKbps * 1000) / 8;
    }
    this.lastActivityMs = now;
    this.firstMessagePersisted = false;

    const pair = new WebSocketPair();
    const [client, server] = Object.values(pair);
    // Hard cap 1 `h` + 1 `v` per room: replace any existing socket holding this role.
    for (const existing of this.ctx.getWebSockets(role)) {
      try {
        existing.close(1000, "replaced");
      } catch {}
    }
    server.serializeAttachment({
      role,
      createdAtMs: this.createdAtMs,
      capKbps: this.capKbps,
    } satisfies RelayWsAttachment);
    this.ctx.acceptWebSocket(server, [role]);
    await this.persistState(now);
    await this.scheduleLifecycleAlarm(now);
    return new Response(null, { status: 101, webSocket: client });
  }

  async webSocketMessage(ws: WebSocket, message: ArrayBuffer | string): Promise<void> {
    const now = Date.now();
    await this.hydrateState(now);
    if (this.createdAtMs > 0 && now - this.createdAtMs >= RELAY_MAX_LIFETIME_MS) {
      this.closeAll(1000, "max_lifetime");
      return;
    }
    if (this.lastActivityMs > 0 && now - this.lastActivityMs >= RELAY_IDLE_TIMEOUT_MS) {
      this.closeAll(1000, "idle_timeout");
      return;
    }
    if (!(message instanceof ArrayBuffer) || message.byteLength === 0) {
      return;
    }
    if (message.byteLength > RELAY_MAX_FRAME_BYTES) {
      try {
        ws.close(1009, "frame_too_large");
      } catch {}
      return;
    }

    // Per-session <= 1800 msg/s cap.
    const sec = Math.floor(now / 1000);
    if (sec !== this.msgWindowSec) {
      this.msgWindowSec = sec;
      this.msgWindowCount = 0;
    }
    this.msgWindowCount += 1;
    if (this.msgWindowCount > RELAY_MAX_MSGS_PER_SEC) {
      return;
    }

    // Per-session <= cap_kbps (capped <= 10,240 kbps = 10 Mbps) token bucket.
    const burstCap = Math.max(8192, Math.floor(this.capBytesPerSec / 4));
    if (this.bucketLastRefillMs === 0) {
      this.bucketLastRefillMs = now;
      this.bucketTokensBytes = burstCap;
    } else if (now > this.bucketLastRefillMs) {
      const elapsedMs = now - this.bucketLastRefillMs;
      this.bucketTokensBytes = Math.min(
        burstCap,
        this.bucketTokensBytes + (elapsedMs * this.capBytesPerSec) / 1000
      );
      this.bucketLastRefillMs = now;
    }
    if (this.bucketTokensBytes < message.byteLength) {
      return;
    }
    this.bucketTokensBytes -= message.byteLength;
    this.lastActivityMs = now;

    const tags = this.ctx.getTags(ws);
    const peerRole = tags.includes("v") ? "h" : tags.includes("h") ? "v" : null;
    if (peerRole) {
      const peers = this.ctx.getWebSockets(peerRole);
      for (let i = peers.length - 1; i >= 0; i--) {
        if (peers[i].readyState === WebSocket.OPEN) {
          try {
            peers[i].send(message);
          } catch {}
          break;
        }
      }
    }

    // Persist immediately on first message after connect, then throttle to >=10s intervals.
    if (
      !this.persistInFlight &&
      (!this.firstMessagePersisted ||
        now - this.lastPersistedActivityMs >= RELAY_ACTIVITY_PERSIST_INTERVAL_MS)
    ) {
      this.firstMessagePersisted = true;
      this.lastPersistedActivityMs = now;
      await this.persistState(now);
    }
  }

  async alarm(): Promise<void> {
    const now = Date.now();
    await this.hydrateState(now);
    this.connectTimestamps.h = this.connectTimestamps.h.filter(
      (ts) => now - ts < RELAY_RECONNECT_WINDOW_MS
    );
    this.connectTimestamps.v = this.connectTimestamps.v.filter(
      (ts) => now - ts < RELAY_RECONNECT_WINDOW_MS
    );
    const sockets = this.ctx.getWebSockets();
    if (sockets.length === 0) {
      const hasRecentReconnects =
        this.connectTimestamps.h.length > 0 || this.connectTimestamps.v.length > 0;
      const idleElapsed =
        this.lastActivityMs === 0 || now - this.lastActivityMs >= RELAY_RECONNECT_WINDOW_MS;
      if (!hasRecentReconnects && idleElapsed) {
        try {
          await this.ctx.storage.deleteAll();
        } catch {}
        this.hydrated = false;
        this.createdAtMs = 0;
        this.lastActivityMs = 0;
        this.lastPersistedActivityMs = 0;
        this.firstMessagePersisted = false;
        this.connectTimestamps = { h: [], v: [] };
      } else {
        const latestTs = Math.max(
          this.lastActivityMs,
          ...this.connectTimestamps.h,
          ...this.connectTimestamps.v
        );
        const cleanupAt = Math.max(now + 1000, latestTs + RELAY_RECONNECT_WINDOW_MS);
        try {
          await this.ctx.storage.setAlarm(cleanupAt);
        } catch {}
      }
      return;
    }
    if (this.createdAtMs > 0 && now - this.createdAtMs >= RELAY_MAX_LIFETIME_MS) {
      this.closeAll(1000, "max_lifetime");
      try {
        await this.ctx.storage.setAlarm(now + RELAY_RECONNECT_WINDOW_MS);
      } catch {}
      return;
    }
    if (this.lastActivityMs > 0 && now - this.lastActivityMs >= RELAY_IDLE_TIMEOUT_MS) {
      this.closeAll(1000, "idle_timeout");
      try {
        await this.ctx.storage.setAlarm(now + RELAY_RECONNECT_WINDOW_MS);
      } catch {}
      return;
    }
    await this.scheduleLifecycleAlarm(now);
  }

  async webSocketClose(ws: WebSocket): Promise<void> {
    try {
      ws.close();
    } catch {}
  }

  async webSocketError(ws: WebSocket): Promise<void> {
    try {
      ws.close(1011, "socket_error");
    } catch {}
  }
}
