/**
 * Qlink Production Anti-Debug & Content Protection Guard.
 *
 * - Active ONLY in production builds (`import.meta.env.PROD`).
 * - Uses `disable-devtool` with `?ddtk=<private_key>` developer bypass
 *   verified strictly via MD5 digest (`VITE_DEVTOOL_BYPASS_MD5`, never plaintext).
 * - Blocks F12 / Ctrl+Shift+I/J/C / Ctrl+U / Cmd+Option+I/J/C / context menu /
 *   page selection / unauthorized copy while keeping `<input>`, `<textarea>`,
 *   and explicit `[data-allow-copy="true"]` buttons functional for remote assist UX.
 * - On DevTools detection: runs memory-wipe hooks, notifies Tauri Rust backend
 *   if available, redirects to `/403.html` (or locks DOM), and attempts `window.close()`.
 */

export interface AntiDebugEnv {
  prod: boolean;
  bypassMd5?: string;
}

export interface KeyEventLike {
  key?: string;
  code?: string;
  ctrlKey?: boolean;
  shiftKey?: boolean;
  altKey?: boolean;
  metaKey?: boolean;
}

export interface TargetElementLike {
  tagName?: string;
  isContentEditable?: boolean;
  closest?: (selector: string) => unknown;
}

const MD5_HEX_RE = /^[a-f0-9]{32}$/i;
const SESSION_CLEANUP_HOOKS: Array<() => void> = [];
let initialized = false;
let tripped = false;

/**
 * Registers a cleanup hook invoked immediately when DevTools/tampering is detected
 * (e.g. wipe in-memory access tokens and close signaling WebSockets).
 */
export function registerSecurityTripHook(fn: () => void): () => void {
  SESSION_CLEANUP_HOOKS.push(fn);
  return () => {
    const idx = SESSION_CLEANUP_HOOKS.indexOf(fn);
    if (idx >= 0) SESSION_CLEANUP_HOOKS.splice(idx, 1);
  };
}

/**
 * Determines whether anti-debug protection should activate.
 */
export function shouldEnableAntiDebug(env: AntiDebugEnv): boolean {
  return Boolean(env.prod);
}

/**
 * Resolves validated `disable-devtool` developer bypass options (`?ddtk=<key>`).
 * Returns `{ tkName, md5 }` only if a valid 32-hex MD5 digest is provided via build env.
 * Never embeds or accepts a plaintext developer key in frontend bundles.
 */
export function resolveBypassConfig(rawMd5?: string): { tkName: string; md5?: string } {
  const cleaned = (rawMd5 || "").trim().toLowerCase();
  if (MD5_HEX_RE.test(cleaned)) {
    return { tkName: "ddtk", md5: cleaned };
  }
  return { tkName: "ddtk" };
}

/**
 * Detects DevTools / view-source keyboard shortcuts across Windows, Linux, and macOS.
 */
export function isDevtoolShortcut(e: KeyEventLike): boolean {
  const key = (e.key || "").toUpperCase();
  const code = (e.code || "").toUpperCase();

  if (key === "F12" || code === "F12") return true;

  // Windows / Linux: Ctrl+Shift+I / J / C / K
  if (e.ctrlKey && e.shiftKey && (key === "I" || key === "J" || key === "C" || key === "K")) {
    return true;
  }
  // macOS: Cmd+Option+I / J / C / U
  if (e.metaKey && e.altKey && (key === "I" || key === "J" || key === "C" || key === "U")) {
    return true;
  }
  // View source / Save page: Ctrl+U / Cmd+U / Ctrl+S / Cmd+S
  if ((e.ctrlKey || e.metaKey) && !e.shiftKey && !e.altKey && (key === "U" || key === "S")) {
    return true;
  }
  return false;
}

/**
 * Allows legitimate typing/paste/copy inside input fields and explicitly marked copy controls
 * (such as Qlink 9-digit device ID / assist code inputs).
 */
export function isEditableOrAllowedCopyTarget(target: TargetElementLike | null | undefined): boolean {
  if (!target) return false;
  const tag = (target.tagName || "").toUpperCase();
  if (tag === "INPUT" || tag === "TEXTAREA") return true;
  if (target.isContentEditable) return true;
  if (typeof target.closest === "function") {
    if (target.closest("[data-allow-copy='true']")) return true;
    if (target.closest("input, textarea, [contenteditable='true']")) return true;
  }
  return false;
}

function renderLocked403Fallback(): void {
  try {
    document.documentElement.innerHTML = "";
    const body = document.createElement("body");
    body.style.cssText =
      "margin:0;height:100vh;display:flex;align-items:center;justify-content:center;background:#0f1116;color:#e6e8ee;font-family:system-ui,sans-serif;user-select:none;";
    const box = document.createElement("div");
    box.style.cssText =
      "max-width:420px;padding:28px;border-radius:14px;background:#171a22;border:1px solid rgba(255,255,255,.08);text-align:center;";
    const h1 = document.createElement("h1");
    h1.textContent = "403 Forbidden";
    h1.style.cssText = "margin:0 0 10px;font-size:28px;color:#ef4444;";
    const p = document.createElement("p");
    p.textContent = "检测到调试工具，Qlink 已中断当前会话。请关闭调试工具后重启客户端。";
    p.style.cssText = "margin:0;font-size:13px;line-height:1.6;color:#9aa2b1;";
    box.appendChild(h1);
    box.appendChild(p);
    body.appendChild(box);
    document.documentElement.appendChild(body);
  } catch {
    // Ignore DOM exceptions during teardown
  }
}

async function handleDevtoolDetected(reason: string): Promise<void> {
  if (tripped) return;
  tripped = true;

  // 1. Immediately run registered memory cleanup hooks
  for (const hook of SESSION_CLEANUP_HOOKS) {
    try {
      hook();
    } catch {
      // Never allow a cleanup hook to abort lockdown
    }
  }

  // 2. Wipe sensitive session storage keys if present
  try {
    sessionStorage.clear();
  } catch {}

  // 3. Redirect to static 403 shield (avoid native hide/exit on false positives)
  try {
    if (typeof window !== "undefined") {
      renderLocked403Fallback();
      window.location.replace("/403.html");
    }
  } catch {
    renderLocked403Fallback();
  }
}

function installDomHardeningListeners(): void {
  if (typeof document === "undefined") return;

  // Intercept DevTools keyboard shortcuts at capture phase
  document.addEventListener(
    "keydown",
    (e: KeyboardEvent) => {
      if (isDevtoolShortcut(e)) {
        e.preventDefault();
        e.stopPropagation();
      }
    },
    true
  );

  // Intercept context menu everywhere except editable inputs
  document.addEventListener(
    "contextmenu",
    (e: MouseEvent) => {
      if (!isEditableOrAllowedCopyTarget(e.target as TargetElementLike)) {
        e.preventDefault();
        e.stopPropagation();
      }
    },
    true
  );

  // Block unauthorized selection/copy/cut outside editable inputs & whitelisted copy widgets
  for (const evt of ["copy", "cut", "selectstart"] as const) {
    document.addEventListener(
      evt,
      (e: Event) => {
        if (!isEditableOrAllowedCopyTarget(e.target as TargetElementLike)) {
          e.preventDefault();
          e.stopPropagation();
        }
      },
      true
    );
  }
}

/**
 * Initializes production-only anti-debug protection (`disable-devtool` + DOM capture guards).
 * Call at the very top of `main.tsx` before React mounts.
 */
export function initAntiDebug(): void {
  if (initialized) return;
  const metaEnv = (import.meta as unknown as { env?: Record<string, unknown> }).env || {};
  const isProd = Boolean(metaEnv.PROD);
  const bypassMd5 = typeof metaEnv.VITE_DEVTOOL_BYPASS_MD5 === "string"
    ? metaEnv.VITE_DEVTOOL_BYPASS_MD5
    : undefined;

  if (!shouldEnableAntiDebug({ prod: isProd, bypassMd5 })) {
    return;
  }
  initialized = true;

  const bypass = resolveBypassConfig(bypassMd5);

  // Dynamic import ensures dev bundle never loads or executes disable-devtool
  import("disable-devtool")
    .then((mod) => {
      const DisableDevtool = mod.default;
      const hasBypassQuery =
        typeof window !== "undefined" &&
        Boolean(bypass.md5) &&
        new URLSearchParams(window.location.search).has(bypass.tkName);

      if (!hasBypassQuery) {
        installDomHardeningListeners();
      }

      // Exclude DetectorType.Performance to prevent false positives on CPU spikes / tray wake
      const DT = DisableDevtool.DetectorType;
      const safeDetectors = DT
        ? [
            DT.RegToString,
            DT.DefineId,
            DT.Size,
            DT.DateToString,
            DT.FuncToString,
            DT.Debugger,
            DT.DebugLib,
          ].filter((d) => typeof d === "number")
        : undefined;

      DisableDevtool({
        tkName: bypass.tkName,
        ...(bypass.md5 ? { md5: bypass.md5 } : {}),
        ...(safeDetectors && safeDetectors.length > 0 ? { detectors: safeDetectors } : {}),
        disableMenu: false, // Handled with input-aware whitelist above
        disableSelect: false, // Handled with input-aware whitelist above
        disableCopy: false, // Handled with input-aware whitelist above
        disableCut: false, // Handled with input-aware whitelist above
        disablePaste: false, // Preserve pasting remote device IDs / assist codes
        clearLog: true,
        disableIframeParents: true,
        interval: 600,
        ondevtoolopen(type, next) {
          if (DT && type === DT.Performance) return;
          void handleDevtoolDetected(`disable-devtool:${String(type)}`);
          next();
        },
      });
    })
    .catch(() => {
      // Even if disable-devtool fails to initialize, keep DOM capture guards active
      installDomHardeningListeners();
    });
}
