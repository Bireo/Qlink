import test from "node:test";
import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { DatabaseSync } from "node:sqlite";
import {
  canonicalConnectRequestMessage,
  concatBytes,
  deriveDeviceIdFromPubkey,
  encodeAllowControlSync,
  encodeConnectReject,
  encodeConnectRequest,
  encodeForceDisconnect,
  getBytesField,
  getStringField,
  getVarintField,
  isConnectRequestForceRelay,
  parseFields,
  stampConnectRequestSameAccount,
  verifyEd25519Signature,
} from "../src/proto.ts";
import {
  canonicalBindDeviceMessage,
  evictDeviceEverywhere,
  handleCfConnectRequest,
  pushAllowControlSyncToOnlineHost,
  pushForceDisconnectToOnlineHost,
  verifyBindDevicePop,
} from "../src/signaling-policy.ts";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const cfHubDir = path.resolve(__dirname, "..");

function makeSqlAdapter(db) {
  return {
    exec(query, ...bindings) {
      const stmt = db.prepare(query);
      const upper = query.trimStart().toUpperCase();
      if (upper.startsWith("SELECT")) {
        const rows = stmt.all(...bindings);
        return { toArray: () => rows };
      }
      stmt.run(...bindings);
      return { toArray: () => [] };
    },
  };
}

function createSchema(db) {
  db.exec(`
    CREATE TABLE devices (
      device_id TEXT PRIMARY KEY,
      short_id TEXT NOT NULL DEFAULT '',
      owner_account_id TEXT NOT NULL,
      allow_control INTEGER NOT NULL DEFAULT 1
    );
    CREATE TABLE device_controls (
      target_device_id TEXT PRIMARY KEY,
      controller_device_id TEXT NOT NULL,
      controller_name TEXT NOT NULL,
      started_at_ms INTEGER NOT NULL,
      updated_at_ms INTEGER NOT NULL
    );
    CREATE TABLE control_nudges (
      id TEXT PRIMARY KEY,
      target_device_id TEXT NOT NULL,
      from_device_id TEXT NOT NULL,
      from_name TEXT NOT NULL,
      created_at_ms INTEGER NOT NULL
    );
    CREATE TABLE connect_req_replays (
      replay_key TEXT PRIMARY KEY,
      seen_at_sec INTEGER NOT NULL
    );
  `);
}

function makeMockWs(initialMeta = { kind: "viewer" }) {
  let attachment = initialMeta;
  const sent = [];
  return {
    readyState: 1,
    sent,
    send(data) {
      sent.push(new Uint8Array(data));
    },
    close() {
      this.readyState = 3;
    },
    deserializeAttachment() {
      return attachment;
    },
    serializeAttachment(v) {
      attachment = v;
    },
  };
}

async function generateDevice() {
  const kp = await crypto.subtle.generateKey("Ed25519", true, ["sign", "verify"]);
  const spki = new Uint8Array(await crypto.subtle.exportKey("spki", kp.publicKey));
  // Ed25519 SPKI is 12-byte ASN.1 header + 32-byte raw pubkey
  const pubRaw = spki.slice(spki.length - 32);
  const deviceId = deriveDeviceIdFromPubkey(pubRaw);
  return { kp, pubRaw, deviceId };
}

function replaceTargetDeviceId(rawReqBytes, resolvedDeviceId) {
  const fields = parseFields(rawReqBytes).filter((f) => f.fieldNum !== 2);
  const parts = fields.map((f) => f.rawSlice);
  const enc = new TextEncoder().encode(resolvedDeviceId);
  const header = new Uint8Array([0x12, enc.length]);
  parts.push(concatBytes(header, enc));
  return concatBytes(...parts);
}

const protoAdapter = {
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

test("stale domain typeflow.l.cd is removed from cf-hub & security.rs", () => {
  const wrangler = fs.readFileSync(path.join(cfHubDir, "wrangler.toml"), "utf8");
  const indexTs = fs.readFileSync(path.join(cfHubDir, "src", "index.ts"), "utf8");
  const securityRs = fs.readFileSync(
    path.resolve(cfHubDir, "../../crates/qlink-hub/src/security.rs"),
    "utf8"
  );
  assert.equal(wrangler.includes("typeflow.l.cd"), false);
  assert.equal(indexTs.includes("typeflow.l.cd"), false);
  assert.equal(securityRs.includes("typeflow.l.cd"), false);
});

test("cf-hub index.ts implements session endpoints, ForceDisconnect/AllowControlSync, and account delete", () => {
  const indexTs = fs.readFileSync(path.join(cfHubDir, "src", "index.ts"), "utf8");
  assert.match(indexTs, /CREATE TABLE IF NOT EXISTS account_sessions/);
  assert.match(indexTs, /CREATE TABLE IF NOT EXISTS revoked_sessions/);
  assert.match(indexTs, /CREATE TABLE IF NOT EXISTS connect_req_replays/);
  assert.match(indexTs, /path === "\/api\/account\/sessions"/);
  assert.match(indexTs, /path\.startsWith\("\/api\/account\/sessions\/"\)/);
  assert.match(indexTs, /path === "\/api\/account" && request\.method === "DELETE"/);
  assert.match(indexTs, /action === "force_disconnect"/);
  assert.match(indexTs, /encodeAllowControlSync\(false/);
  assert.match(indexTs, /handleCfConnectRequest/);
});

test("proto.ts encodes ForceDisconnect (9), AllowControlSync (10), and ConnectRequest PoP tags (13, 14)", () => {
  const fdEnv = encodeForceDisconnect("control_disabled", "QL-HOST-1", "QL-VIEW-2", true, 1765000123);
  const fdTop = parseFields(fdEnv);
  assert.equal(fdTop[0].fieldNum, 9);
  const fdBody = parseFields(fdTop[0].bytes);
  assert.equal(getStringField(fdBody, 1), "control_disabled");
  assert.equal(getStringField(fdBody, 2), "QL-HOST-1");
  assert.equal(getStringField(fdBody, 3), "QL-VIEW-2");
  assert.equal(getVarintField(fdBody, 4), 1n);
  assert.equal(getVarintField(fdBody, 5), 1765000123n);

  const syncEnv = encodeAllowControlSync(true, 1765000456);
  const syncTop = parseFields(syncEnv);
  assert.equal(syncTop[0].fieldNum, 10);
  const syncBody = parseFields(syncTop[0].bytes);
  assert.equal(getVarintField(syncBody, 1), 1n);
  assert.equal(getVarintField(syncBody, 2), 1765000456n);

  const reqEnv = encodeConnectRequest({
    sessionId: "sess-1",
    targetDeviceId: "842602123",
    viewerDeviceId: "QL-VIEW-2",
    viewerPublicKey: new Uint8Array(32).fill(0x11),
    probeKey: new Uint8Array(32).fill(0x22),
    timestampUnix: 1765000999,
    viewerSignature: new Uint8Array(64).fill(0xab),
  });
  const reqBody = parseFields(reqEnv)[0].bytes;
  const patched = stampConnectRequestSameAccount(replaceTargetDeviceId(reqBody, "QL-HOST-1"), true);
  const patchedBody = parseFields(parseFields(patched)[0].bytes);
  assert.equal(getStringField(patchedBody, 2), "QL-HOST-1");
  assert.equal(getVarintField(patchedBody, 9), 1n);
  assert.equal(getVarintField(patchedBody, 13), 1765000999n);
  assert.equal(getBytesField(patchedBody, 14).length, 64);
});

test("cf-hub /ws ConnectRequest enforces PoP against raw short_id, replay guard, self-control, 1-to-1, and anti-chaining", async () => {
  const db = new DatabaseSync(":memory:");
  createSchema(db);
  const sql = makeSqlAdapter(db);

  const host = await generateDevice();
  const viewer = await generateDevice();
  const other = await generateDevice();
  const hostShortId = "842602123";
  const viewerShortId = "123456789";

  db.prepare(`INSERT INTO devices (device_id, short_id, owner_account_id, allow_control) VALUES (?, ?, 'u1', 1)`)
    .run(host.deviceId, hostShortId);
  db.prepare(`INSERT INTO devices (device_id, short_id, owner_account_id, allow_control) VALUES (?, ?, 'u1', 1)`)
    .run(viewer.deviceId, viewerShortId);
  db.prepare(`INSERT INTO devices (device_id, short_id, owner_account_id, allow_control) VALUES (?, ?, 'u1', 1)`)
    .run(other.deviceId, "999888777");

  const hostWs = makeMockWs({ kind: "host", deviceId: host.deviceId });
  const hosts = new Map([[host.deviceId, { ws: hostWs, meta: hostWs.deserializeAttachment() }]]);
  const probeKey = new Uint8Array(32).fill(0x55);
  const nowSec = Math.floor(Date.now() / 1000);
  const nowMs = Date.now();

  const makeSignedBody = async (sid, rawTarget, signer = viewer, ts = nowSec) => {
    const msg = canonicalConnectRequestMessage(sid, rawTarget, signer.deviceId, ts, probeKey);
    const sig = new Uint8Array(
      await crypto.subtle.sign("Ed25519", signer.kp.privateKey, new TextEncoder().encode(msg))
    );
    const env = encodeConnectRequest({
      sessionId: sid,
      targetDeviceId: rawTarget,
      viewerDeviceId: signer.deviceId,
      viewerPublicKey: signer.pubRaw,
      probeKey,
      protocolVersion: 3,
      timestampUnix: ts,
      viewerSignature: sig,
    });
    return parseFields(env)[0].bytes;
  };

  // 1. Strict mode rejects unsigned ConnectRequest
  const vWs1 = makeMockWs();
  const unsignedBody = parseFields(
    encodeConnectRequest({
      sessionId: "unsigned-1",
      targetDeviceId: hostShortId,
      viewerDeviceId: viewer.deviceId,
      viewerPublicKey: viewer.pubRaw,
      probeKey,
      protocolVersion: 3,
    })
  )[0].bytes;
  const r1 = await handleCfConnectRequest({
    sql,
    proto: protoAdapter,
    ws: vWs1,
    rawBodyBytes: unsignedBody,
    hosts,
    areSameAccount: () => true,
    allowPureRelay: false,
    allowCfRelay: false,
    requireSignature: true,
    nowSec,
    nowMs,
  });
  assert.equal(r1.forwarded, false);
  assert.match(r1.error, /UPGRADE_REQUIRED/);

  // 2. Signed ConnectRequest targeting raw 9-digit short_id succeeds & patches target to canonical ID
  const vWs2 = makeMockWs();
  const signedShortBody = await makeSignedBody("signed-short-1", hostShortId);
  const r2 = await handleCfConnectRequest({
    sql,
    proto: protoAdapter,
    ws: vWs2,
    rawBodyBytes: signedShortBody,
    hosts,
    areSameAccount: () => true,
    allowPureRelay: false,
    allowCfRelay: false,
    requireSignature: true,
    nowSec,
    nowMs,
  });
  assert.equal(r2.forwarded, true);
  assert.equal(hostWs.sent.length, 1);
  const forwardedFields = parseFields(parseFields(hostWs.sent[0])[0].bytes);
  assert.equal(getStringField(forwardedFields, 2), host.deviceId);
  assert.equal(getVarintField(forwardedFields, 9), 1n);

  // 3. Replaying same (viewerId, sessionId) is rejected
  const r3 = await handleCfConnectRequest({
    sql,
    proto: protoAdapter,
    ws: makeMockWs(),
    rawBodyBytes: signedShortBody,
    hosts,
    areSameAccount: () => true,
    allowPureRelay: false,
    allowCfRelay: false,
    requireSignature: true,
    nowSec,
    nowMs,
  });
  assert.equal(r3.forwarded, false);
  assert.match(r3.error, /replayed/);

  // 4. Self-control via short_id is blocked
  const selfBody = await makeSignedBody("self-short-1", viewerShortId, viewer);
  const r4 = await handleCfConnectRequest({
    sql,
    proto: protoAdapter,
    ws: makeMockWs(),
    rawBodyBytes: selfBody,
    hosts,
    areSameAccount: () => true,
    allowPureRelay: false,
    allowCfRelay: false,
    requireSignature: true,
    nowSec,
    nowMs,
  });
  assert.equal(r4.forwarded, false);
  assert.match(r4.error, /不能远程控制本机/);

  // 5. 1-to-1 incoming conflict: another controller already holds lease on host
  db.prepare(
    `INSERT INTO device_controls (target_device_id, controller_device_id, controller_name, started_at_ms, updated_at_ms)
     VALUES (?, ?, 'OtherDev', ?, ?)`
  ).run(host.deviceId, other.deviceId, nowMs, nowMs);
  const busyBody = await makeSignedBody("busy-1", host.deviceId);
  const r5 = await handleCfConnectRequest({
    sql,
    proto: protoAdapter,
    ws: makeMockWs(),
    rawBodyBytes: busyBody,
    hosts,
    areSameAccount: () => true,
    allowPureRelay: false,
    allowCfRelay: false,
    requireSignature: true,
    nowSec,
    nowMs,
  });
  assert.equal(r5.forwarded, false);
  assert.match(r5.error, /正在被/);

  // 6. Anti-chaining (`other -> viewer` blocks `viewer -> host`)
  db.prepare(`DELETE FROM device_controls`).run();
  db.prepare(
    `INSERT INTO device_controls (target_device_id, controller_device_id, controller_name, started_at_ms, updated_at_ms)
     VALUES (?, ?, 'OtherDev', ?, ?)`
  ).run(viewer.deviceId, other.deviceId, nowMs, nowMs);
  const chainBody = await makeSignedBody("chain-1", host.deviceId);
  const r6 = await handleCfConnectRequest({
    sql,
    proto: protoAdapter,
    ws: makeMockWs(),
    rawBodyBytes: chainBody,
    hosts,
    areSameAccount: () => true,
    allowPureRelay: false,
    allowCfRelay: false,
    requireSignature: true,
    nowSec,
    nowMs,
  });
  assert.equal(r6.forwarded, false);
  assert.match(r6.error, /禁止在被控期间/);

  // 7. Compat mode (requireSignature = false) allows unsigned ConnectRequest
  db.prepare(`DELETE FROM device_controls`).run();
  const r7 = await handleCfConnectRequest({
    sql,
    proto: protoAdapter,
    ws: makeMockWs(),
    rawBodyBytes: unsignedBody,
    hosts,
    areSameAccount: () => true,
    allowPureRelay: false,
    allowCfRelay: false,
    requireSignature: false,
    nowSec,
    nowMs,
  });
  assert.equal(r7.forwarded, true);
});

test("cf-hub ForceDisconnect & AllowControlSync push and evictDeviceEverywhere clear leases", async () => {
  const db = new DatabaseSync(":memory:");
  createSchema(db);
  const sql = makeSqlAdapter(db);

  const hostA = await generateDevice();
  const hostB = await generateDevice();
  const viewer = await generateDevice();
  const nowMs = Date.now();

  db.prepare(`INSERT INTO devices (device_id, short_id, owner_account_id, allow_control) VALUES (?, '111111111', 'u1', 1)`).run(hostA.deviceId);
  db.prepare(`INSERT INTO devices (device_id, short_id, owner_account_id, allow_control) VALUES (?, '222222222', 'u1', 1)`).run(hostB.deviceId);
  db.prepare(
    `INSERT INTO device_controls (target_device_id, controller_device_id, controller_name, started_at_ms, updated_at_ms)
     VALUES (?, ?, 'Viewer', ?, ?)`
  ).run(hostA.deviceId, viewer.deviceId, nowMs, nowMs);
  db.prepare(
    `INSERT INTO device_controls (target_device_id, controller_device_id, controller_name, started_at_ms, updated_at_ms)
     VALUES (?, ?, 'HostA', ?, ?)`
  ).run(hostB.deviceId, hostA.deviceId, nowMs, nowMs);

  const wsA = makeMockWs({ kind: "host", deviceId: hostA.deviceId });
  const wsB = makeMockWs({ kind: "host", deviceId: hostB.deviceId });
  const hosts = new Map([
    [hostA.deviceId, { ws: wsA, meta: wsA.deserializeAttachment() }],
    [hostB.deviceId, { ws: wsB, meta: wsB.deserializeAttachment() }],
  ]);

  // Evicting hostA everywhere sends ForceDisconnect(revoke_control=true) to hostA
  // AND ForceDisconnect(viewer_device_id=hostA, revoke_control=false) to hostB!
  evictDeviceEverywhere(sql, hosts, [wsA, wsB], protoAdapter, hostA.deviceId, "device_unbound", true, 1765001000);

  assert.equal(wsA.sent.length, 1);
  const envA = parseFields(wsA.sent[0]);
  assert.equal(envA[0].fieldNum, 9);
  const bodyA = parseFields(envA[0].bytes);
  assert.equal(getStringField(bodyA, 1), "device_unbound");
  assert.equal(getVarintField(bodyA, 4), 1n);

  assert.equal(wsB.sent.length, 1);
  const envB = parseFields(wsB.sent[0]);
  assert.equal(envB[0].fieldNum, 9);
  const bodyB = parseFields(envB[0].bytes);
  assert.equal(getStringField(bodyB, 1), "device_unbound");
  assert.equal(getStringField(bodyB, 3), hostA.deviceId);
  assert.equal(getVarintField(bodyB, 4), 0n);

  assert.equal(db.prepare(`SELECT COUNT(*) AS c FROM device_controls`).get().c, 0);

  assert.equal(
    pushAllowControlSyncToOnlineHost(sql, hosts, protoAdapter, hostA.deviceId, true, 1765001001),
    true
  );
  const envSync = parseFields(wsA.sent[1]);
  assert.equal(envSync[0].fieldNum, 10);
  assert.equal(getVarintField(parseFields(envSync[0].bytes), 1), 1n);

  assert.equal(
    pushForceDisconnectToOnlineHost(sql, hosts, protoAdapter, hostB.deviceId, "", "force_disconnect", false, 1765001002),
    true
  );
  assert.equal(wsB.sent.length, 2);
});

test("cf-hub SEC-03 /api/devices/bind enforces Ed25519 device PoP parity", async () => {
  const indexTs = fs.readFileSync(path.join(cfHubDir, "src", "index.ts"), "utf8");
  assert.match(indexTs, /verifyBindDevicePop\(/);
  assert.match(indexTs, /code:\s*"device_pop_required"/);

  const dev = await generateDevice();
  const other = await generateDevice();
  const nowSec = Math.floor(Date.now() / 1000);
  const pubHex = Buffer.from(dev.pubRaw).toString("hex");
  const msg = canonicalBindDeviceMessage("acc-42", dev.deviceId, nowSec);
  const sig = new Uint8Array(
    await crypto.subtle.sign("Ed25519", dev.kp.privateKey, new TextEncoder().encode(msg))
  );
  const sigHex = Buffer.from(sig).toString("hex");

  assert.equal(
    await verifyBindDevicePop(
      "acc-42",
      dev.deviceId,
      pubHex,
      nowSec,
      sigHex,
      nowSec,
      deriveDeviceIdFromPubkey,
      verifyEd25519Signature
    ),
    true
  );
  // Tampered account, mismatched device ID, or expired timestamp must fail closed
  assert.equal(
    await verifyBindDevicePop(
      "acc-evil",
      dev.deviceId,
      pubHex,
      nowSec,
      sigHex,
      nowSec,
      deriveDeviceIdFromPubkey,
      verifyEd25519Signature
    ),
    false
  );
  assert.equal(
    await verifyBindDevicePop(
      "acc-42",
      other.deviceId,
      pubHex,
      nowSec,
      sigHex,
      nowSec,
      deriveDeviceIdFromPubkey,
      verifyEd25519Signature
    ),
    false
  );
  assert.equal(
    await verifyBindDevicePop(
      "acc-42",
      dev.deviceId,
      pubHex,
      nowSec - 301,
      sigHex,
      nowSec,
      deriveDeviceIdFromPubkey,
      verifyEd25519Signature
    ),
    false
  );
});
