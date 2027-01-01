// Shared pure signaling & session-eviction policy for Cloudflare Durable Object (`QlinkHubDO`)
// and Node.js parity tests (`deploy/cf-hub/test/*.test.mjs`).

export interface SqlCursorLike {
  toArray(): Record<string, unknown>[];
}

export interface SqlStorageLike {
  exec(query: string, ...bindings: unknown[]): SqlCursorLike;
}

export interface WsMetaLike {
  kind: "host" | "viewer";
  deviceId?: string;
  hostname?: string;
  osName?: string;
  sessionId?: string;
  targetDeviceId?: string;
}

export interface WsSocketLike {
  readyState: number;
  send(data: ArrayBuffer | Uint8Array | string): void;
  close(code?: number, reason?: string): void;
  deserializeAttachment(): unknown;
  serializeAttachment(value: unknown): void;
}

export interface RawFieldLike {
  fieldNum: number;
  wireType: number;
  varint?: bigint;
  bytes?: Uint8Array;
  rawSlice: Uint8Array;
}

export interface ProtoAdapter {
  parseFields(buf: Uint8Array): RawFieldLike[];
  getStringField(fields: RawFieldLike[], num: number): string;
  getBytesField(fields: RawFieldLike[], num: number): Uint8Array;
  getVarintField(fields: RawFieldLike[], num: number): bigint;
  encodeConnectReject(sessionId: string, error: string): Uint8Array;
  encodeForceDisconnect(
    reason: string,
    targetDeviceId: string,
    viewerDeviceId: string,
    revokeControl: boolean,
    tsUnix: number
  ): Uint8Array;
  encodeAllowControlSync(allowControl: boolean, tsUnix: number): Uint8Array;
  canonicalConnectRequestMessage(
    sessionId: string,
    rawTargetDeviceId: string,
    viewerDeviceId: string,
    timestampUnix: bigint | number,
    probeKey: Uint8Array
  ): string;
  verifyEd25519Signature(
    pubKeyRaw: Uint8Array,
    message: Uint8Array,
    signature: Uint8Array
  ): Promise<boolean>;
  deriveDeviceIdFromPubkey(pubKeyRaw: Uint8Array): string;
  isConnectRequestForceRelay(fields: RawFieldLike[]): boolean;
  replaceTargetDeviceId(rawReqBytes: Uint8Array, resolvedDeviceId: string): Uint8Array;
  stampConnectRequestSameAccount(rawReqBytes: Uint8Array, sameAccount: boolean): Uint8Array;
}

export const CONTROL_LEASE_TTL_MS = 12 * 1000;
export const MAX_CONNECT_REPLAY_ENTRIES = 20_000;

export function resolveCanonicalTargetDeviceId(sql: SqlStorageLike, input: string): string {
  const clean = input.replace(/\s+/g, "");
  if (/^\d{9}$/.test(clean)) {
    const row = sql
      .exec(`SELECT device_id FROM devices WHERE short_id = ?`, clean)
      .toArray()[0] as { device_id: string } | undefined;
    if (row?.device_id) return row.device_id;
  }
  return input.trim();
}

export function findOnlineHostById(
  hosts: Map<string, { ws: WsSocketLike; meta: WsMetaLike }>,
  targetId: string
): { ws: WsSocketLike; meta: WsMetaLike } | null {
  const exact = hosts.get(targetId);
  if (exact) return exact;
  const wantCanon = targetId.replace(/[^a-zA-Z0-9]/g, "").toUpperCase();
  if (!wantCanon) return null;
  for (const entry of hosts.values()) {
    const devId = entry.meta.deviceId || "";
    if (devId.replace(/[^a-zA-Z0-9]/g, "").toUpperCase() === wantCanon) {
      return entry;
    }
  }
  return null;
}

export function pushAllowControlSyncToOnlineHost(
  sql: SqlStorageLike,
  hosts: Map<string, { ws: WsSocketLike; meta: WsMetaLike }>,
  proto: ProtoAdapter,
  hostDeviceId: string,
  allowControl: boolean,
  nowSec = Math.floor(Date.now() / 1000)
): boolean {
  const canonicalHost = resolveCanonicalTargetDeviceId(sql, hostDeviceId);
  const host = findOnlineHostById(hosts, canonicalHost);
  if (!host) return false;
  try {
    host.ws.send(proto.encodeAllowControlSync(allowControl, nowSec));
    return true;
  } catch {
    return false;
  }
}

export function pushForceDisconnectToOnlineHost(
  sql: SqlStorageLike,
  hosts: Map<string, { ws: WsSocketLike; meta: WsMetaLike }>,
  proto: ProtoAdapter,
  hostDeviceId: string,
  viewerDeviceId: string,
  reason: string,
  revokeControl: boolean,
  nowSec = Math.floor(Date.now() / 1000)
): boolean {
  const canonicalHost = resolveCanonicalTargetDeviceId(sql, hostDeviceId);
  const canonicalViewer = viewerDeviceId.trim()
    ? resolveCanonicalTargetDeviceId(sql, viewerDeviceId)
    : "";
  const host = findOnlineHostById(hosts, canonicalHost);
  let sent = false;
  if (host) {
    try {
      host.ws.send(
        proto.encodeForceDisconnect(
          reason,
          canonicalHost,
          canonicalViewer,
          revokeControl,
          nowSec
        )
      );
      sent = true;
    } catch {}
  }

  if (!canonicalViewer) {
    sql.exec(`DELETE FROM device_controls WHERE target_device_id = ?`, canonicalHost);
    sql.exec(`DELETE FROM control_nudges WHERE target_device_id = ?`, canonicalHost);
  } else {
    sql.exec(
      `DELETE FROM device_controls WHERE target_device_id = ? AND controller_device_id = ?`,
      canonicalHost,
      canonicalViewer
    );
  }
  return sent;
}

export function evictDeviceEverywhere(
  sql: SqlStorageLike,
  hosts: Map<string, { ws: WsSocketLike; meta: WsMetaLike }>,
  sockets: WsSocketLike[],
  proto: ProtoAdapter,
  deviceId: string,
  reason: string,
  revokeControl: boolean,
  nowSec = Math.floor(Date.now() / 1000)
): void {
  const canonical = resolveCanonicalTargetDeviceId(sql, deviceId);
  if (!canonical) return;

  pushForceDisconnectToOnlineHost(
    sql,
    hosts,
    proto,
    canonical,
    "",
    reason,
    revokeControl,
    nowSec
  );

  const controlledTargets = new Set<string>();
  const leaseRows = sql
    .exec(
      `SELECT target_device_id FROM device_controls WHERE controller_device_id = ?`,
      canonical
    )
    .toArray() as { target_device_id: string }[];
  for (const r of leaseRows) {
    if (r.target_device_id) controlledTargets.add(r.target_device_id);
  }
  for (const ws of sockets) {
    if (ws.readyState !== 1) continue;
    const meta = ws.deserializeAttachment() as WsMetaLike | null;
    if (
      meta?.kind === "viewer" &&
      meta.deviceId === canonical &&
      meta.targetDeviceId
    ) {
      controlledTargets.add(meta.targetDeviceId);
    }
  }
  for (const target of controlledTargets) {
    pushForceDisconnectToOnlineHost(
      sql,
      hosts,
      proto,
      target,
      canonical,
      reason,
      false,
      nowSec
    );
  }
}

export function checkControlLeaseConflict(
  sql: SqlStorageLike,
  targetId: string,
  viewerId: string,
  viewerCanonical: string,
  targetCanonical: string,
  nowMs = Date.now()
): string | null {
  sql.exec(
    `DELETE FROM device_controls WHERE ? - updated_at_ms > ?`,
    nowMs,
    CONTROL_LEASE_TTL_MS
  );

  // 1. Incoming 1-to-1: target already controlled by another device
  const existingTarget = sql
    .exec(
      `SELECT controller_device_id, controller_name FROM device_controls WHERE target_device_id = ?`,
      targetId
    )
    .toArray()[0] as { controller_device_id: string; controller_name: string } | undefined;
  if (
    existingTarget &&
    existingTarget.controller_device_id !== viewerId &&
    existingTarget.controller_device_id !== viewerCanonical
  ) {
    return `该设备正在被「${existingTarget.controller_name}」控制中（仅支持一对一远控）`;
  }

  // 2. Outgoing 1-to-1: viewer already controlling another target
  const existingOutgoing = sql
    .exec(
      `SELECT target_device_id FROM device_controls WHERE controller_device_id IN (?, ?) AND target_device_id != ? LIMIT 1`,
      viewerId,
      viewerCanonical,
      targetId
    )
    .toArray()[0] as { target_device_id: string } | undefined;
  if (existingOutgoing) {
    return "当前设备正在控制其他设备（仅支持一对一远控）";
  }

  // 3. Anti-chaining (`A -> B` blocks `B -> C`): caller is currently being controlled
  const controllingMe = sql
    .exec(
      `SELECT controller_name FROM device_controls WHERE target_device_id IN (?, ?) LIMIT 1`,
      viewerId,
      viewerCanonical
    )
    .toArray()[0] as { controller_name: string } | undefined;
  if (controllingMe) {
    return `本机正在被「${controllingMe.controller_name}」远程控制中，禁止在被控期间操控其他设备`;
  }

  // 4. Reverse anti-chaining (`A -> B` blocks `C -> A`): target is currently controlling another device
  const targetControllingOther = sql
    .exec(
      `SELECT target_device_id FROM device_controls WHERE controller_device_id IN (?, ?) LIMIT 1`,
      targetId,
      targetCanonical
    )
    .toArray()[0] as { target_device_id: string } | undefined;
  if (targetControllingOther) {
    return "目标设备正在远程控制其他设备中，禁止链式远控";
  }

  return null;
}

export interface ConnectRequestParams {
  sql: SqlStorageLike;
  proto: ProtoAdapter;
  ws: WsSocketLike;
  rawBodyBytes: Uint8Array;
  hosts: Map<string, { ws: WsSocketLike; meta: WsMetaLike }>;
  areSameAccount: (devA: string, devB: string) => boolean;
  allowPureRelay: boolean;
  allowCfRelay: boolean;
  requireSignature: boolean;
  nowSec?: number;
  nowMs?: number;
}

export async function handleCfConnectRequest(
  params: ConnectRequestParams
): Promise<{ forwarded: boolean; error?: string }> {
  const {
    sql,
    proto,
    ws,
    rawBodyBytes,
    hosts,
    areSameAccount,
    allowPureRelay,
    allowCfRelay,
    requireSignature,
  } = params;
  const nowSec = params.nowSec ?? Math.floor(Date.now() / 1000);
  const nowMs = params.nowMs ?? Date.now();

  const f = proto.parseFields(rawBodyBytes);
  const sessionId = proto.getStringField(f, 1);
  const rawTargetId = proto.getStringField(f, 2);
  const viewerId = proto.getStringField(f, 3);
  const viewerPubKey = proto.getBytesField(f, 4);
  const probeKey = proto.getBytesField(f, 7);
  const protoVer = Number(proto.getVarintField(f, 11));
  const tsUnix = proto.getVarintField(f, 13);
  const viewerSig = proto.getBytesField(f, 14);

  if (protoVer < 3) {
    const err = "UPGRADE_REQUIRED: Qlink v3.0 protocol required";
    ws.send(proto.encodeConnectReject(sessionId, err));
    return { forwarded: false, error: err };
  }

  if (
    viewerPubKey.length !== 32 ||
    proto.deriveDeviceIdFromPubkey(viewerPubKey) !== viewerId ||
    !sessionId ||
    sessionId.length > 128 ||
    probeKey.length !== 32
  ) {
    const err = "客户端身份校验失败";
    ws.send(proto.encodeConnectReject(sessionId, err));
    return { forwarded: false, error: err };
  }

  // Verify ConnectRequest Ed25519 PoP against RAW wire `rawTargetId` BEFORE `resolveCanonicalTargetDeviceId`
  if (viewerSig.length > 0) {
    if (Math.abs(nowSec - Number(tsUnix)) > 300) {
      const err = "ConnectRequest timestamp expired";
      ws.send(proto.encodeConnectReject(sessionId, err));
      return { forwarded: false, error: err };
    }
    const canonicalMsg = proto.canonicalConnectRequestMessage(
      sessionId,
      rawTargetId,
      viewerId,
      tsUnix,
      probeKey
    );
    const sigOk = await proto.verifyEd25519Signature(
      viewerPubKey,
      new TextEncoder().encode(canonicalMsg),
      viewerSig
    );
    if (!sigOk) {
      const err = "invalid ConnectRequest Ed25519 signature";
      ws.send(proto.encodeConnectReject(sessionId, err));
      return { forwarded: false, error: err };
    }
    sql.exec(`DELETE FROM connect_req_replays WHERE ? - seen_at_sec > 300`, nowSec);
    const replayKey = `${viewerId}\0${sessionId}`;
    const existingReplay = sql
      .exec(`SELECT seen_at_sec FROM connect_req_replays WHERE replay_key = ?`, replayKey)
      .toArray()[0];
    if (existingReplay) {
      const err = "duplicate or replayed ConnectRequest";
      ws.send(proto.encodeConnectReject(sessionId, err));
      return { forwarded: false, error: err };
    }
    const countRow = sql
      .exec(`SELECT COUNT(*) AS c FROM connect_req_replays`)
      .toArray()[0] as { c: number } | undefined;
    if ((countRow?.c ?? 0) >= MAX_CONNECT_REPLAY_ENTRIES) {
      sql.exec(
        `DELETE FROM connect_req_replays WHERE replay_key IN (SELECT replay_key FROM connect_req_replays ORDER BY seen_at_sec ASC LIMIT ?)`,
        Math.floor(MAX_CONNECT_REPLAY_ENTRIES / 2)
      );
    }
    sql.exec(
      `INSERT INTO connect_req_replays (replay_key, seen_at_sec) VALUES (?, ?)`,
      replayKey,
      nowSec
    );
  } else if (requireSignature) {
    const err = "UPGRADE_REQUIRED: ConnectRequest signature required";
    ws.send(proto.encodeConnectReject(sessionId, err));
    return { forwarded: false, error: err };
  }

  const targetId = resolveCanonicalTargetDeviceId(sql, rawTargetId);
  const viewerCanonical = resolveCanonicalTargetDeviceId(sql, viewerId);

  // Hard anti-self-control gate
  if (targetId === viewerId || targetId === viewerCanonical) {
    const err = "不能远程控制本机设备";
    ws.send(proto.encodeConnectReject(sessionId, err));
    return { forwarded: false, error: err };
  }

  if (!allowPureRelay && !allowCfRelay && proto.isConnectRequestForceRelay(f)) {
    const err = "中转服务维护中，暂不可用";
    ws.send(proto.encodeConnectReject(sessionId, err));
    return { forwarded: false, error: err };
  }

  const targetRow = sql
    .exec(`SELECT allow_control FROM devices WHERE device_id = ?`, targetId)
    .toArray()[0] as { allow_control: number } | undefined;
  if (targetRow && targetRow.allow_control === 0) {
    const err = "目标设备已关闭远程控制权限";
    ws.send(proto.encodeConnectReject(sessionId, err));
    return { forwarded: false, error: err };
  }

  const host = findOnlineHostById(hosts, targetId);
  if (!host) {
    const err = "目标设备当前不在线";
    ws.send(proto.encodeConnectReject(sessionId, err));
    return { forwarded: false, error: err };
  }

  const hostDevId = host.meta.deviceId || targetId;
  if (hostDevId === viewerId || hostDevId === viewerCanonical) {
    const err = "不能远程控制本机设备";
    ws.send(proto.encodeConnectReject(sessionId, err));
    return { forwarded: false, error: err };
  }

  const leaseErr = checkControlLeaseConflict(
    sql,
    hostDevId,
    viewerId,
    viewerCanonical,
    targetId,
    nowMs
  );
  if (leaseErr) {
    ws.send(proto.encodeConnectReject(sessionId, leaseErr));
    return { forwarded: false, error: leaseErr };
  }

  ws.serializeAttachment({
    kind: "viewer",
    deviceId: viewerId,
    sessionId,
    targetDeviceId: hostDevId,
  } satisfies WsMetaLike);

  const sameAccount = areSameAccount(viewerId, hostDevId);
  const patched =
    hostDevId !== rawTargetId
      ? proto.replaceTargetDeviceId(rawBodyBytes, hostDevId)
      : rawBodyBytes;
  host.ws.send(proto.stampConnectRequestSameAccount(patched, sameAccount));
  return { forwarded: true };
}

/**
 * Canonical SEC-03 Proof-of-Possession payload signed by a device's Ed25519 private key
 * for `POST /api/devices/bind` (matches `qlink_net::identity::canonical_bind_device_message`).
 */
export function canonicalBindDeviceMessage(
  accountId: string,
  deviceId: string,
  timestampUnix: number
): string {
  return `QLINK-BIND-V1\n${accountId.trim()}\n${deviceId.trim()}\n${timestampUnix}`;
}

function decodeHexBytes(hex: string): Uint8Array | null {
  const clean = hex.trim();
  if (clean.length === 0 || clean.length % 2 !== 0 || !/^[0-9a-fA-F]+$/.test(clean)) {
    return null;
  }
  const out = new Uint8Array(clean.length / 2);
  for (let i = 0; i < out.length; i++) {
    out[i] = parseInt(clean.slice(i * 2, i * 2 + 2), 16);
  }
  return out;
}

/**
 * Verifies SEC-03 Ed25519 Proof-of-Possession for `POST /api/devices/bind`.
 */
export async function verifyBindDevicePop(
  accountId: string,
  deviceId: string,
  publicKeyHex: string,
  timestampUnix: number,
  signatureHex: string,
  nowSec: number,
  deriveDeviceId: (pubKeyRaw: Uint8Array) => string,
  verifyEd25519: (pubKeyRaw: Uint8Array, message: Uint8Array, signature: Uint8Array) => Promise<boolean>
): Promise<boolean> {
  if (!Number.isFinite(timestampUnix) || Math.abs(nowSec - timestampUnix) > 300) {
    return false;
  }
  const pk = decodeHexBytes(publicKeyHex);
  const sig = decodeHexBytes(signatureHex);
  if (!pk || pk.length !== 32 || !sig || sig.length !== 64) {
    return false;
  }
  if (deriveDeviceId(pk) !== deviceId.trim()) {
    return false;
  }
  const msg = canonicalBindDeviceMessage(accountId, deviceId, timestampUnix);
  return verifyEd25519(pk, new TextEncoder().encode(msg), sig);
}
