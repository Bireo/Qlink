import test from "node:test";
import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { build } from "esbuild";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const desktopRoot = path.resolve(__dirname, "..");

// Bundle TypeScript modules in-memory using Vite's installed esbuild (zero extra deps)
const result = await build({
  entryPoints: [path.join(desktopRoot, "src/utils/security.ts")],
  bundle: true,
  format: "esm",
  platform: "node",
  write: false,
  plugins: [
    {
      name: "stub-tauri",
      setup(b) {
        b.onResolve({ filter: /^@tauri-apps\// }, (args) => ({
          path: args.path,
          namespace: "tauri-stub",
        }));
        b.onLoad({ filter: /.*/, namespace: "tauri-stub" }, () => ({
          contents: "export function invoke() { throw new Error('stub'); }",
          loader: "js",
        }));
      },
    },
  ],
});

const code = result.outputFiles[0].text;
const mod = await import(`data:text/javascript;base64,${Buffer.from(code).toString("base64")}`);

test("Red-Team 1: Wallpaper sanitizer blocks SVG XSS, javascript:, remote URLs, and oversized DoS", () => {
  assert.equal(mod.sanitizeWallpaperSrc("data:image/jpeg;base64,/9j/4AAQSkZJRg=="), "data:image/jpeg;base64,/9j/4AAQSkZJRg==");
  assert.equal(mod.sanitizeWallpaperSrc("data:image/png;base64,iVBORw0KGgo="), "data:image/png;base64,iVBORw0KGgo=");
  assert.equal(mod.sanitizeWallpaperSrc("data:image/svg+xml;base64,PHN2ZyBvbmxvYWQ9YWxlcnQoMSk+"), undefined);
  assert.equal(mod.sanitizeWallpaperSrc("javascript:alert(1)"), undefined);
  assert.equal(mod.sanitizeWallpaperSrc("https://attacker.example/pixel.png"), undefined);
  assert.equal(mod.sanitizeWallpaperSrc(`data:image/jpeg;base64,${"A".repeat(600_000)}`), undefined);
});

test("Red-Team 2: Hub URL validator blocks scheme smuggling, CRLF, and CLI flag prefixes", () => {
  assert.deepEqual(mod.validateHubHttpUrl("https://typeflow.l.cd/api/qlink/"), {
    ok: true,
    value: "https://typeflow.l.cd/api/qlink",
  });
  assert.equal(mod.validateHubHttpUrl("javascript:alert(1)").ok, false);
  assert.equal(mod.validateHubHttpUrl("file:///C:/Windows/win.ini").ok, false);
  assert.equal(mod.validateHubHttpUrl("https://evil.com\r\nX-Injected: 1").ok, false);
  assert.equal(mod.validateHubHttpUrl("http://-flag-host:9000").ok, false);
  assert.equal(mod.validateHubHttpUrl("   ").ok, false);
});

test("Red-Team 3: Device ID, Forward Spec, Proxy, and MAC reject injection payloads", () => {
  assert.deepEqual(mod.normalizeAndValidateDeviceId("842 602 123"), { ok: true, value: "842602123" });
  assert.deepEqual(mod.normalizeAndValidateDeviceId("QL-ABCD-EFGH-IJKL-MNOP"), {
    ok: true,
    value: "QL-ABCD-EFGH-IJKL-MNOP",
  });
  assert.equal(mod.normalizeAndValidateDeviceId("842602123 & calc.exe").ok, false);
  assert.equal(mod.normalizeAndValidateDeviceId("--headless").ok, false);
  assert.equal(mod.normalizeAndValidateDeviceId("842602123|whoami").ok, false);

  assert.equal(mod.validateForwardSpec("18080:127.0.0.1:8080").ok, true);
  assert.equal(mod.validateForwardSpec("0:127.0.0.1:8080").ok, false);
  assert.equal(mod.validateForwardSpec("70000:127.0.0.1:80").ok, false);
  assert.equal(mod.validateForwardSpec("--force-relay").ok, false);
  assert.equal(mod.validateForwardSpec("18080:127.0.0.1:80;calc").ok, false);

  assert.equal(mod.validateProxyConfig("none", "", "").ok, true);
  assert.equal(mod.validateProxyConfig("http", "127.0.0.1", "7890").ok, true);
  assert.equal(mod.validateProxyConfig("socks5", "127.0.0.1", "0").ok, false);
  assert.equal(mod.validateProxyConfig("socks5", "-evil", "1080").ok, false);
  assert.equal(mod.validateProxyConfig("ftp", "127.0.0.1", "21").ok, false);

  assert.deepEqual(mod.validateMacAddress("aa-bb-cc-dd-ee-ff"), {
    ok: true,
    value: "AA:BB:CC:DD:EE:FF",
  });
  assert.equal(mod.validateMacAddress("AA:BB:CC:DD:EE:FF & calc").ok, false);
  assert.equal(mod.validateMacAddress("GG:BB:CC:DD:EE:FF").ok, false);
});

test("Red-Team 4: Clipboard assist invite parser is ReDoS-proof, blocks self-loop & phone false positives", () => {
  const start = performance.now();
  const huge = "设备ID: " + "9".repeat(200_000) + " 验证码: " + "A".repeat(200_000);
  const resHuge = mod.parseAssistInvite(huge);
  const elapsed = performance.now() - start;
  assert.equal(resHuge, null);
  assert.ok(elapsed < 50, `ReDoS check failed: took ${elapsed.toFixed(1)}ms`);

  // Phone number (11 digits) must not false-positive
  assert.equal(mod.parseAssistInvite("我的手机号是 13812345678"), null);

  // Self device ID must be ignored
  assert.equal(
    mod.parseAssistInvite("我邀请你使用 Qlink 远程协助\n设备ID：842 602 123\n验证码：A3K9M2", "842602123"),
    null
  );

  // Legitimate partner invite parses cleanly
  assert.deepEqual(
    mod.parseAssistInvite("我邀请你使用 Qlink 远程协助\n设备ID：842 602 123\n验证码：A3K9M2", "111222333"),
    { deviceId: "842602123", assistCode: "A3K9M2" }
  );

  // Permanent QL-... ID invite
  assert.deepEqual(
    mod.parseAssistInvite("Qlink Invite QL-AB12-CD34-EF56 Code: Z9Y8X7", "111222333", "QL-0000-0000-0000"),
    { deviceId: "QL-AB12-CD34-EF56", assistCode: "Z9Y8X7" }
  );
});

test("Red-Team 5: Client PIN uses salted stretched SHA-256 and rejects plaintext/tampered hashes", async () => {
  const h1 = await mod.hashClientPin("Qlink2026");
  const h2 = await mod.hashClientPin("Qlink2026");
  assert.notEqual(h1, h2, "Salted hashes for identical PIN must differ");
  assert.ok(!h1.includes("Qlink2026"), "Stored hash must never contain plaintext PIN");
  assert.ok(h1.startsWith("v1:"));

  assert.equal(await mod.verifyClientPin("Qlink2026", h1), true);
  assert.equal(await mod.verifyClientPin("WrongPin1", h1), false);
  assert.equal(await mod.verifyClientPin("Qlink2026", "Qlink2026"), false);
  assert.equal(await mod.verifyClientPin("Qlink2026", h1.slice(0, -1) + (h1.endsWith("a") ? "b" : "a")), false);
  assert.equal(await mod.verifyClientPin("", ""), false);
});

test("Red-Team 6: Resilient localStorage loaders survive tampering, invalid schemas, and broken JSON", () => {
  const poisoned = JSON.stringify({
    hubHttp: "javascript:alert(1)",
    theme: "<script>alert(1)</script>",
    fps: 99999,
    bitrateKbps: -100,
    clientLockEnabled: true,
    clientLockPinHash: "plaintext_bypass",
    proxy: { mode: "evil", host: "x".repeat(500), port: "9999999" },
  });
  const loaded = mod.loadSafePrefs((k) => (k === "qlink_prefs_v5" ? poisoned : null));
  assert.ok(loaded.hubHttp.startsWith("https://"));
  assert.equal(loaded.theme, "system");
  assert.equal(loaded.fps, 0);
  assert.equal(loaded.bitrateKbps, 500);
  assert.equal(loaded.clientLockEnabled, false);
  assert.equal(loaded.clientLockPinHash, "");
  assert.equal(loaded.proxy.mode, "none");

  // 帧率边界归一化：240 保留，>= 241 归 0（无限制帧率）
  const fps240 = mod.loadSafePrefs(() => JSON.stringify({ fps: 240 }));
  assert.equal(fps240.fps, 240);
  const fps241 = mod.loadSafePrefs(() => JSON.stringify({ fps: 241 }));
  assert.equal(fps241.fps, 0);

  // Broken JSON recovery
  const recovered = mod.loadSafePrefs(() => "{not valid json");
  assert.equal(recovered.fps, 60);

  // Malicious quick launches & partner favorites filtering
  const ql = mod.loadSafeQuickLaunches(() =>
    JSON.stringify({
      dev1: [
        { id: "ok1", name: "隐私", kind: "privacy" },
        { id: "bad1", name: "pwn", kind: "exec_shell" },
        { id: "bad2", name: "", kind: "desktop" },
      ],
    })
  );
  assert.equal(ql.dev1.length, 1);
  assert.equal(ql.dev1[0].id, "ok1");

  const favs = mod.loadSafePartnerFavorites(() =>
    JSON.stringify([
      { id: "842602123", alias: "公司电脑", addedAt: 1 },
      { id: "--headless", alias: "恶意设备", addedAt: 2 },
      { id: "123 & calc", alias: "注入设备", addedAt: 3 },
    ])
  );
  assert.equal(favs.length, 1);
  assert.equal(favs[0].id, "842602123");
});

test("Red-Team 7: Shortcut recorder blocks bare typing keys & matches combinations accurately", () => {
  assert.equal(
    mod.normalizeKeyboardEventToShortcut({ ctrlKey: false, altKey: false, shiftKey: false, metaKey: false, key: "a" }),
    null
  );
  assert.equal(
    mod.normalizeKeyboardEventToShortcut({ ctrlKey: true, altKey: false, shiftKey: false, metaKey: false, key: "Control" }),
    null
  );
  assert.deepEqual(
    mod.normalizeKeyboardEventToShortcut({ ctrlKey: true, altKey: true, shiftKey: false, metaKey: false, key: "Enter" }),
    ["Ctrl", "Alt", "Enter"]
  );
  assert.deepEqual(
    mod.normalizeKeyboardEventToShortcut({ ctrlKey: false, altKey: true, shiftKey: true, metaKey: false, key: "v" }),
    ["Alt", "Shift", "V"]
  );
  assert.deepEqual(
    mod.normalizeKeyboardEventToShortcut({ ctrlKey: false, altKey: false, shiftKey: false, metaKey: false, key: "F9" }),
    ["F9"]
  );
  assert.equal(
    mod.eventMatchesShortcut(
      { ctrlKey: true, altKey: true, shiftKey: false, metaKey: false, key: "b" },
      ["Ctrl", "Alt", "B"]
    ),
    true
  );
});

test("Red-Team 8: Local dir validator & remote filename sanitizer block Zip-Slip, UNC, and URI handlers", () => {
  assert.equal(mod.validateLocalDirPath("C:\\Users\\Alice\\Downloads\\Qlink").ok, true);
  assert.equal(mod.validateLocalDirPath("shell:AppsFolder").ok, false);
  assert.equal(mod.validateLocalDirPath("ms-msdt:/id").ok, false);
  assert.equal(mod.validateLocalDirPath("\\\\evil-server\\share").ok, false);
  assert.equal(mod.validateLocalDirPath("C:\\Users\\Alice\\..\\..\\Windows\\System32").ok, false);
  assert.equal(mod.validateLocalDirPath("--flag").ok, false);
  assert.equal(mod.validateLocalDirPath("relative\\dir").ok, false);

  assert.equal(mod.sanitizeRemoteFilename("notes.txt"), "notes.txt");
  assert.equal(mod.sanitizeRemoteFilename("..\\..\\Startup\\evil.bat"), null);
  assert.equal(mod.sanitizeRemoteFilename("../etc/passwd"), null);
  assert.equal(mod.sanitizeRemoteFilename(".."), null);
  assert.equal(mod.sanitizeRemoteFilename("sub/file.exe"), null);
  assert.equal(mod.sanitizeRemoteFilename("bad\x00file.txt"), null);

  // Poisoned downloadDir in localStorage is wiped cleanly
  const poisonedDir = mod.loadSafePrefs(() =>
    JSON.stringify({ downloadDir: "shell:AppsFolder" })
  );
  assert.equal(poisonedDir.downloadDir, "");
});

test("Red-Team 9: Proxy URL builder, Keymap serializer, Custom Assist Code & 100Mbps bitrate validation", () => {
  assert.equal(
    mod.buildSafeProxyUrl({ mode: "http", host: "127.0.0.1", port: "7890", username: "", password: "" }),
    "http://127.0.0.1:7890"
  );
  assert.equal(
    mod.buildSafeProxyUrl({ mode: "socks5", host: "127.0.0.1", port: "1080", username: "u@a", password: "p:1" }),
    "socks5://u%40a:p%3A1@127.0.0.1:1080"
  );
  assert.equal(
    mod.buildSafeProxyUrl({ mode: "http", host: "127.0.0.1", port: "7890", username: "bad\r\n", password: "" }),
    undefined
  );
  assert.equal(
    mod.buildSafeProxyUrl({ mode: "none", host: "127.0.0.1", port: "7890", username: "", password: "" }),
    undefined
  );

  const kmJson = mod.serializeSafeKeymapJson({
    localOnlyShortcuts: [["Ctrl", "Alt", "L"]],
    functionShortcuts: { toggle_fullscreen: ["Ctrl", "Alt", "F"] },
    macKeyMapping: { winKey: "command", altKey: "option", ctrlKey: "control" },
  });
  const parsedKm = JSON.parse(kmJson);
  assert.deepEqual(parsedKm.localOnlyShortcuts, [["Ctrl", "Alt", "L"]]);
  assert.deepEqual(parsedKm.functionShortcuts.toggle_fullscreen, ["Ctrl", "Alt", "F"]);

  // Custom fixed assist code persists when valid, and falls back to temp_only when tampered/empty
  const validCustom = mod.loadSafePrefs(() =>
    JSON.stringify({ assistAuthMode: "custom_fixed", customAssistCode: "AbC12345", bitrateKbps: 50000 })
  );
  assert.equal(validCustom.assistAuthMode, "custom_fixed");
  assert.equal(validCustom.customAssistCode, "AbC12345");
  assert.equal(validCustom.bitrateKbps, 50000);

  const tamperedCustom = mod.loadSafePrefs(() =>
    JSON.stringify({ assistAuthMode: "custom_fixed", customAssistCode: "--inject", bitrateKbps: 999999 })
  );
  assert.equal(tamperedCustom.assistAuthMode, "temp_only");
  assert.equal(tamperedCustom.customAssistCode, "");
  assert.equal(tamperedCustom.bitrateKbps, 100000);
});

test("Red-Team 10: Update-check version comparator rejects injection and orders semver correctly", () => {
  assert.equal(mod.compareVersionStrings("1.0.3", "1.0.2"), 1);
  assert.equal(mod.compareVersionStrings("1.0.2", "1.0.3"), -1);
  assert.equal(mod.compareVersionStrings("1.0.3", "1.0.3"), 0);
  assert.equal(mod.compareVersionStrings("1.10.0", "1.9.9"), 1);
  assert.equal(mod.compareVersionStrings("2.0", "1.9.9.9"), 1);
  // Malicious / malformed hub-supplied version strings must never report an update
  assert.equal(mod.compareVersionStrings("1.0.3<script>", "1.0.2"), 0);
  assert.equal(mod.compareVersionStrings("999999999.0.0", "1.0.2"), 0);
  assert.equal(mod.compareVersionStrings("1.0.3; calc", "1.0.2"), 0);
  assert.equal(mod.compareVersionStrings("", "1.0.2"), 0);
  assert.equal(mod.compareVersionStrings("1.0.3", "not-a-version"), 0);
});

const antiDebugBuild = await build({
  entryPoints: [path.join(desktopRoot, "src/utils/antiDebug.ts")],
  bundle: true,
  format: "esm",
  platform: "node",
  write: false,
  external: ["disable-devtool", "@tauri-apps/api/core"],
});
const antiDebugMod = await import(
  `data:text/javascript;base64,${Buffer.from(antiDebugBuild.outputFiles[0].text).toString("base64")}`
);

test("Red-Team 11: Anti-debug guard activates only in PROD, validates ?ddtk= MD5 bypass & blocks DevTools shortcuts", () => {
  assert.equal(antiDebugMod.shouldEnableAntiDebug({ prod: false }), false);
  assert.equal(antiDebugMod.shouldEnableAntiDebug({ prod: true }), true);

  // Bypass rejects plaintext keys / invalid MD5; accepts valid 32-char hex MD5 only
  assert.deepEqual(antiDebugMod.resolveBypassConfig("plaintext-secret"), { tkName: "ddtk" });
  assert.deepEqual(antiDebugMod.resolveBypassConfig(""), { tkName: "ddtk" });
  assert.deepEqual(antiDebugMod.resolveBypassConfig("0123456789abcdef0123456789ABCDEF"), {
    tkName: "ddtk",
    md5: "0123456789abcdef0123456789abcdef",
  });

  // DevTools shortcuts blocked across Windows/Linux/macOS
  assert.equal(antiDebugMod.isDevtoolShortcut({ key: "F12" }), true);
  assert.equal(antiDebugMod.isDevtoolShortcut({ ctrlKey: true, shiftKey: true, key: "I" }), true);
  assert.equal(antiDebugMod.isDevtoolShortcut({ ctrlKey: true, shiftKey: true, key: "J" }), true);
  assert.equal(antiDebugMod.isDevtoolShortcut({ metaKey: true, altKey: true, key: "i" }), true);
  assert.equal(antiDebugMod.isDevtoolShortcut({ ctrlKey: true, key: "u" }), true);
  // Normal remote-assist typing / paste is NOT blocked
  assert.equal(antiDebugMod.isDevtoolShortcut({ ctrlKey: true, key: "v" }), false);
  assert.equal(antiDebugMod.isDevtoolShortcut({ key: "a" }), false);

  // Editable targets and explicit copy buttons remain usable; arbitrary page nodes blocked
  assert.equal(antiDebugMod.isEditableOrAllowedCopyTarget({ tagName: "INPUT" }), true);
  assert.equal(antiDebugMod.isEditableOrAllowedCopyTarget({ tagName: "TEXTAREA" }), true);
  assert.equal(
    antiDebugMod.isEditableOrAllowedCopyTarget({
      tagName: "SPAN",
      closest: (sel) => sel.includes("data-allow-copy"),
    }),
    true
  );
  assert.equal(
    antiDebugMod.isEditableOrAllowedCopyTarget({ tagName: "DIV", closest: () => null }),
    false
  );
});

test("Red-Team 12: Production build artifacts contain zero SourceMaps, strict Tauri CSP, and no hardcoded admin email", () => {
  const tauriConf = JSON.parse(
    fs.readFileSync(path.join(desktopRoot, "src-tauri/tauri.conf.json"), "utf8")
  );
  const csp = tauriConf?.app?.security?.csp;
  assert.equal(typeof csp, "string");
  assert.ok(csp.includes("default-src 'self'"));
  assert.ok(csp.includes("script-src 'self'"));
  assert.ok(!csp.includes("script-src 'self' 'unsafe-inline'"));
  assert.ok(csp.includes("object-src 'none'"));

  const hubSource = fs.readFileSync(path.join(desktopRoot, "src/api/hub.ts"), "utf8");
  assert.ok(!hubSource.includes("3347567186@qq.com"), "Admin email must never be hardcoded in frontend");

  const distDir = path.join(desktopRoot, "dist");
  if (fs.existsSync(distDir)) {
    const stack = [distDir];
    while (stack.length > 0) {
      const cur = stack.pop();
      for (const entry of fs.readdirSync(cur, { withFileTypes: true })) {
        const full = path.join(cur, entry.name);
        if (entry.isDirectory()) stack.push(full);
        else assert.ok(!entry.name.endsWith(".map"), `SourceMap leaked: ${full}`);
      }
    }
    assert.ok(fs.existsSync(path.join(distDir, "403.html")), "403 fallback page must exist in dist/");
    assert.ok(fs.existsSync(path.join(distDir, "theme-init.js")), "CSP-safe theme-init.js must exist in dist/");
  }
});
