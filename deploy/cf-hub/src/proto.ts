// Exact zero-dependency Protobuf wire codec for Qlink `SignalEnvelope`
// Wire-identical to `crates/qlink-proto/src/signaling.rs`.

const te = new TextEncoder();
const td = new TextDecoder();

export function encodeVarint(val: number | bigint): Uint8Array {
  let v = typeof val === "bigint" ? val : BigInt(val >>> 0);
  if (typeof val === "number" && val > 0xffffffff) {
    v = BigInt(Math.floor(val));
  }
  const out: number[] = [];
  while (v >= 0x80n) {
    out.push(Number((v & 0x7fn) | 0x80n));
    v >>= 7n;
  }
  out.push(Number(v));
  return new Uint8Array(out);
}

export function concatBytes(...parts: Uint8Array[]): Uint8Array {
  let total = 0;
  for (const p of parts) total += p.length;
  const out = new Uint8Array(total);
  let off = 0;
  for (const p of parts) {
    out.set(p, off);
    off += p.length;
  }
  return out;
}

export function fieldVarint(fieldNum: number, val: number | bigint): Uint8Array {
  return concatBytes(encodeVarint((fieldNum << 3) | 0), encodeVarint(val));
}

export function fieldBytes(fieldNum: number, data: Uint8Array): Uint8Array {
  return concatBytes(encodeVarint((fieldNum << 3) | 2), encodeVarint(data.length), data);
}

export function fieldString(fieldNum: number, str: string): Uint8Array {
  if (!str) return new Uint8Array(0);
  return fieldBytes(fieldNum, te.encode(str));
}

export interface RawField {
  fieldNum: number;
  wireType: number;
  varint?: bigint;
  bytes?: Uint8Array;
  rawSlice: Uint8Array;
}

export function parseFields(buf: Uint8Array): RawField[] {
  const fields: RawField[] = [];
  let pos = 0;

  const readVarint = (): bigint => {
    let result = 0n;
    let shift = 0n;
    while (pos < buf.length) {
      const b = buf[pos++];
      result |= BigInt(b & 0x7f) << shift;
      if ((b & 0x80) === 0) return result;
      shift += 7n;
      if (shift > 64n) throw new Error("varint overflow");
    }
    throw new Error("unexpected EOF in varint");
  };

  while (pos < buf.length) {
    const start = pos;
    const tag = readVarint();
    const fieldNum = Number(tag >> 3n);
    const wireType = Number(tag & 7n);
    if (wireType === 0) {
      const v = readVarint();
      fields.push({ fieldNum, wireType, varint: v, rawSlice: buf.subarray(start, pos) });
    } else if (wireType === 2) {
      const len = Number(readVarint());
      if (pos + len > buf.length) throw new Error("truncated length-delimited field");
      const bytes = buf.subarray(pos, pos + len);
      pos += len;
      fields.push({ fieldNum, wireType, bytes, rawSlice: buf.subarray(start, pos) });
    } else if (wireType === 5) {
      pos += 4;
      fields.push({ fieldNum, wireType, rawSlice: buf.subarray(start, pos) });
    } else if (wireType === 1) {
      pos += 8;
      fields.push({ fieldNum, wireType, rawSlice: buf.subarray(start, pos) });
    } else {
      throw new Error(`unsupported wire type ${wireType}`);
    }
  }
  return fields;
}

export function getStringField(fields: RawField[], num: number): string {
  for (const f of fields) {
    if (f.fieldNum === num && f.bytes) return td.decode(f.bytes);
  }
  return "";
}

export function getBytesField(fields: RawField[], num: number): Uint8Array {
  for (const f of fields) {
    if (f.fieldNum === num && f.bytes) return f.bytes;
  }
  return new Uint8Array(0);
}

export function getVarintField(fields: RawField[], num: number): bigint {
  for (const f of fields) {
    if (f.fieldNum === num && f.varint !== undefined) return f.varint;
  }
  return 0n;
}

export function wrapEnvelope(bodyTag: number, bodyBytes: Uint8Array): Uint8Array {
  return fieldBytes(bodyTag, bodyBytes);
}

export function encodePong(tsMs: bigint): Uint8Array {
  const inner = tsMs > 0n ? fieldVarint(1, tsMs) : new Uint8Array(0);
  return wrapEnvelope(7, inner);
}

export function encodeRegisterAck(
  ok: boolean,
  error: string,
  heartbeatSec: number,
  stunAddr: string
): Uint8Array {
  const parts: Uint8Array[] = [];
  if (ok) parts.push(fieldVarint(1, 1));
  if (error) parts.push(fieldString(2, error));
  if (heartbeatSec > 0) parts.push(fieldVarint(3, heartbeatSec));
  if (stunAddr) parts.push(fieldString(4, stunAddr));
  return wrapEnvelope(2, concatBytes(...parts));
}

export function encodeConnectReject(sessionId: string, error: string): Uint8Array {
  const parts: Uint8Array[] = [];
  if (sessionId) parts.push(fieldString(1, sessionId));
  // accepted = false (default 0, omitted in proto3)
  if (error) parts.push(fieldString(3, error));
  return wrapEnvelope(4, concatBytes(...parts));
}

export function isConnectRequestForceRelay(fields: RawField[]): boolean {
  return getVarintField(fields, 8) !== 0n;
}

export function encodeHostGrantEcho(sessionId: string, hostPublicKey: Uint8Array): Uint8Array {
  const parts: Uint8Array[] = [];
  if (sessionId) parts.push(fieldString(1, sessionId));
  parts.push(fieldVarint(2, 1)); // accepted = true
  if (hostPublicKey.length > 0) parts.push(fieldBytes(4, hostPublicKey));
  return wrapEnvelope(4, concatBytes(...parts));
}

export function encodeRemotePower(action: string, requesterDeviceId: string, tsUnix: number): Uint8Array {
  const parts: Uint8Array[] = [];
  if (action) parts.push(fieldString(1, action));
  if (requesterDeviceId) parts.push(fieldString(2, requesterDeviceId));
  if (tsUnix > 0) parts.push(fieldVarint(3, tsUnix));
  return wrapEnvelope(8, concatBytes(...parts));
}

export function encodeForceDisconnect(
  reason: string,
  targetDeviceId: string,
  viewerDeviceId: string,
  revokeControl: boolean,
  tsUnix: number
): Uint8Array {
  const parts: Uint8Array[] = [];
  if (reason) parts.push(fieldString(1, reason));
  if (targetDeviceId) parts.push(fieldString(2, targetDeviceId));
  if (viewerDeviceId) parts.push(fieldString(3, viewerDeviceId));
  if (revokeControl) parts.push(fieldVarint(4, 1));
  if (tsUnix > 0) parts.push(fieldVarint(5, tsUnix));
  return wrapEnvelope(9, concatBytes(...parts));
}

export function encodeAllowControlSync(allowControl: boolean, tsUnix: number): Uint8Array {
  const parts: Uint8Array[] = [];
  if (allowControl) parts.push(fieldVarint(1, 1));
  if (tsUnix > 0) parts.push(fieldVarint(2, tsUnix));
  return wrapEnvelope(10, concatBytes(...parts));
}

function bytesToHex(bytes: Uint8Array): string {
  let out = "";
  for (let i = 0; i < bytes.length; i++) {
    out += bytes[i].toString(16).padStart(2, "0");
  }
  return out;
}

export function canonicalConnectRequestMessage(
  sessionId: string,
  rawTargetDeviceId: string,
  viewerDeviceId: string,
  timestampUnix: bigint | number,
  probeKey: Uint8Array
): string {
  return `CONNECT:${sessionId}:${rawTargetDeviceId}:${viewerDeviceId}:${timestampUnix.toString()}:${bytesToHex(probeKey)}`;
}

export function encodeConnectRequest(opts: {
  sessionId: string;
  targetDeviceId: string;
  viewerDeviceId: string;
  viewerPublicKey: Uint8Array;
  probeKey: Uint8Array;
  forceRelay?: boolean;
  sameAccount?: boolean;
  relayAssist?: boolean;
  protocolVersion?: number;
  toolsOnly?: boolean;
  timestampUnix?: bigint | number;
  viewerSignature?: Uint8Array;
}): Uint8Array {
  const parts: Uint8Array[] = [
    fieldString(1, opts.sessionId),
    fieldString(2, opts.targetDeviceId),
    fieldString(3, opts.viewerDeviceId),
    fieldBytes(4, opts.viewerPublicKey),
    fieldBytes(7, opts.probeKey),
  ];
  if (opts.forceRelay) parts.push(fieldVarint(8, 1));
  if (opts.sameAccount) parts.push(fieldVarint(9, 1));
  if (opts.relayAssist) parts.push(fieldVarint(10, 1));
  parts.push(fieldVarint(11, opts.protocolVersion ?? 3));
  if (opts.toolsOnly) parts.push(fieldVarint(12, 1));
  if (opts.timestampUnix !== undefined && opts.timestampUnix !== 0 && opts.timestampUnix !== 0n) {
    parts.push(fieldVarint(13, opts.timestampUnix));
  }
  if (opts.viewerSignature && opts.viewerSignature.length > 0) {
    parts.push(fieldBytes(14, opts.viewerSignature));
  }
  return wrapEnvelope(3, concatBytes(...parts));
}

/**
 * Strips any client-spoofed tag 9 (`same_account`) from a raw ConnectRequest
 * and authoritatively appends `same_account = true` when verified by Hub.
 */
export function stampConnectRequestSameAccount(
  rawReqBytes: Uint8Array,
  sameAccount: boolean
): Uint8Array {
  const fields = parseFields(rawReqBytes).filter((f) => f.fieldNum !== 9);
  const kept = fields.map((f) => f.rawSlice);
  if (sameAccount) {
    kept.push(fieldVarint(9, 1));
  }
  return wrapEnvelope(3, concatBytes(...kept));
}

export async function verifyEd25519Signature(
  pubKeyRaw: Uint8Array,
  message: Uint8Array,
  signature: Uint8Array
): Promise<boolean> {
  if (pubKeyRaw.length !== 32 || signature.length !== 64) return false;
  try {
    const key = await crypto.subtle.importKey("raw", pubKeyRaw, { name: "Ed25519" }, false, [
      "verify",
    ]);
    return await crypto.subtle.verify("Ed25519", key, signature, message);
  } catch {
    return false;
  }
}

// Pure-TS single-block BLAKE3-256 (for <= 64-byte inputs such as 32-byte Ed25519 public keys)
// Matches `crates/qlink-net/src/identity.rs::derive_device_id` byte-for-byte!
const BLAKE3_IV = new Uint32Array([
  0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a,
  0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
]);
const MSG_PERM = [2, 6, 3, 10, 7, 0, 4, 13, 1, 11, 12, 5, 9, 14, 15, 8];

function rotr32(x: number, n: number): number {
  return (x >>> n) | (x << (32 - n));
}

function blake3SingleBlock(input: Uint8Array): Uint8Array {
  const block = new Uint8Array(64);
  block.set(input.subarray(0, Math.min(64, input.length)));
  const view = new DataView(block.buffer);
  let m = new Uint32Array(16);
  for (let i = 0; i < 16; i++) m[i] = view.getUint32(i * 4, true);

  const s = new Uint32Array(16);
  for (let i = 0; i < 8; i++) s[i] = BLAKE3_IV[i];
  s[8] = BLAKE3_IV[0];
  s[9] = BLAKE3_IV[1];
  s[10] = BLAKE3_IV[2];
  s[11] = BLAKE3_IV[3];
  s[12] = 0; // counter low
  s[13] = 0; // counter high
  s[14] = input.length;
  s[15] = 1 | 2 | 8; // CHUNK_START | CHUNK_END | ROOT

  const g = (a: number, b: number, c: number, d: number, mx: number, my: number) => {
    s[a] = (s[a] + s[b] + mx) >>> 0;
    s[d] = rotr32(s[d] ^ s[a], 16) >>> 0;
    s[c] = (s[c] + s[d]) >>> 0;
    s[b] = rotr32(s[b] ^ s[c], 12) >>> 0;
    s[a] = (s[a] + s[b] + my) >>> 0;
    s[d] = rotr32(s[d] ^ s[a], 8) >>> 0;
    s[c] = (s[c] + s[d]) >>> 0;
    s[b] = rotr32(s[b] ^ s[c], 7) >>> 0;
  };

  for (let r = 0; r < 7; r++) {
    g(0, 4, 8, 12, m[0], m[1]);
    g(1, 5, 9, 13, m[2], m[3]);
    g(2, 6, 10, 14, m[4], m[5]);
    g(3, 7, 11, 15, m[6], m[7]);
    g(0, 5, 10, 15, m[8], m[9]);
    g(1, 6, 11, 12, m[10], m[11]);
    g(2, 7, 8, 13, m[12], m[13]);
    g(3, 4, 9, 14, m[14], m[15]);
    if (r < 6) {
      const next = new Uint32Array(16);
      for (let i = 0; i < 16; i++) next[i] = m[MSG_PERM[i]];
      m = next;
    }
  }

  const out = new Uint8Array(32);
  const outView = new DataView(out.buffer);
  for (let i = 0; i < 8; i++) {
    outView.setUint32(i * 4, (s[i] ^ s[i + 8]) >>> 0, true);
  }
  return out;
}

const BASE32_ALPHABET = "ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";

export function deriveDeviceIdFromPubkey(pubKeyRaw: Uint8Array): string {
  if (pubKeyRaw.length !== 32) return "";
  const hash = blake3SingleBlock(pubKeyRaw);
  // RFC 4648 Base32 (no padding) of first 10 bytes (80 bits = 16 chars)
  let bits = 0;
  let val = 0;
  let b32 = "";
  for (let i = 0; i < 10; i++) {
    val = (val << 8) | hash[i];
    bits += 8;
    while (bits >= 5) {
      bits -= 5;
      b32 += BASE32_ALPHABET[(val >>> bits) & 31];
    }
  }
  return `QL-${b32.slice(0, 4)}-${b32.slice(4, 8)}-${b32.slice(8, 12)}-${b32.slice(12, 16)}`;
}
