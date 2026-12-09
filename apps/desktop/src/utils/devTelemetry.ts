import { invoke } from "@tauri-apps/api/core";

export interface AppChannelInfo {
  channel: "dev" | "prod" | "lab";
  is_dev: boolean;
  is_lab?: boolean;
  local_only?: boolean;
  version: string;
  app_name: string;
  log_dir: string;
}

export interface DevTelemetryItem {
  seq: number;
  ts_ms: number;
  mono_ms: number;
  level: string;
  platform: string;
  phase: string;
  domain: string;
  action: string;
  outcome: string;
  duration_ms: number;
  trace_id?: string;
  session_id?: string;
  tag?: string;
  data?: Record<string, unknown>;
}

export interface DevPollResponse {
  latest_seq: number;
  total_in_ring?: number;
  error_count: number;
  warn_count: number;
  mark_count: number;
  latest_snapshot: DevTelemetryItem | null;
  latest_host_snapshot?: DevTelemetryItem | null;
  latest_viewer_snapshot?: DevTelemetryItem | null;
  events: DevTelemetryItem[];
}

let cachedChannel: AppChannelInfo | null = null;
let channelPromise: Promise<AppChannelInfo> | null = null;
let installed = false;
let lastTraceId = "";
let lastTraceAt = 0;
let traceCounter = 0;

function hasTauri(): boolean {
  return typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;
}

export function isDevChannelSync(): boolean {
  return Boolean(cachedChannel?.is_dev);
}

export function isLabChannelSync(): boolean {
  return Boolean(cachedChannel?.is_lab || cachedChannel?.channel === "lab");
}

export async function getAppChannelInfo(): Promise<AppChannelInfo> {
  if (cachedChannel) return cachedChannel;
  if (!channelPromise) {
    channelPromise = (async () => {
      if (hasTauri()) {
        try {
          const info = await invoke<AppChannelInfo>("get_app_channel");
          cachedChannel = info;
          return info;
        } catch {
          // Fallback below
        }
      }
      const fallback: AppChannelInfo = {
        channel: "prod",
        is_dev: false,
        version: "2.0.0",
        app_name: "Qlink",
        log_dir: "",
      };
      cachedChannel = fallback;
      return fallback;
    })();
  }
  return channelPromise;
}

export function newTraceId(): string {
  traceCounter = (traceCounter + 1) % 100000;
  const id = `t-${Date.now().toString(36).slice(-4)}${traceCounter.toString(36)}`;
  lastTraceId = id;
  lastTraceAt = Date.now();
  return id;
}

export function currentTraceId(): string {
  if (lastTraceId && Date.now() - lastTraceAt <= 2500) {
    return lastTraceId;
  }
  return "";
}

export function devRecord(
  level: "TRACE" | "DEBUG" | "INFO" | "WARN" | "ERROR",
  domain: string,
  action: string,
  outcome: "ok" | "err" | "timeout" | "cancelled" | "marked",
  durationMs = 0,
  data?: Record<string, unknown>,
  traceId?: string,
  phase: "IDLE" | "CONNECTING" | "CONNECTED" | "DISCONNECTING" = "IDLE"
): void {
  if (!isDevChannelSync() || !hasTauri()) return;
  const safeJson = data ? JSON.stringify(data) : "";
  void invoke<number>("dev_log_event", {
    level,
    phase,
    domain,
    action,
    outcome,
    durationMs: Math.max(0, Math.round(durationMs)),
    traceId: traceId ?? currentTraceId(),
    sessionId: "",
    dataJson: safeJson.slice(0, 4000),
  }).catch(() => {});
}

export function installGlobalDevAudit(): void {
  if (installed || typeof window === "undefined" || typeof document === "undefined") return;
  installed = true;

  void getAppChannelInfo().then((info) => {
    if (!info.is_dev) return;

    document.addEventListener(
      "click",
      (e) => {
        const target = e.target as HTMLElement | null;
        const interactive = target?.closest?.(
          "button, a, [role='button'], [role='tab'], [role='switch'], input[type='checkbox'], input[type='radio'], .chip-btn, .switch, .nav-item, .dev-card"
        ) as HTMLElement | null;
        if (!interactive) return;
        const label = (
          interactive.getAttribute("data-dev-id") ||
          interactive.getAttribute("aria-label") ||
          interactive.getAttribute("title") ||
          interactive.textContent ||
          interactive.tagName
        )
          .replace(/\s+/g, " ")
          .trim()
          .slice(0, 80);
        const tid = newTraceId();
        devRecord("INFO", "ui.click", `click:${label || interactive.tagName}`, "ok", 0, {
          tag: interactive.tagName,
          cls: String(interactive.className || "").slice(0, 80),
        }, tid);
      },
      true
    );

    document.addEventListener(
      "change",
      (e) => {
        const el = e.target as HTMLInputElement | HTMLSelectElement | null;
        if (!el) return;
        if (el.type === "password") {
          devRecord("INFO", "ui.input", "change:password_field", "ok", 0, { redacted: true });
          return;
        }
        const label = (el.getAttribute("aria-label") || el.name || el.id || el.type || el.tagName).slice(0, 60);
        const val =
          el instanceof HTMLInputElement && el.type === "checkbox"
            ? el.checked
            : el instanceof HTMLSelectElement
              ? el.value
              : `[len:${String(el.value || "").length}]`;
        devRecord("INFO", "ui.change", `change:${label}`, "ok", 0, { value: val }, newTraceId());
      },
      true
    );

    window.addEventListener("error", (ev) => {
      devRecord("ERROR", "ui.runtime", "window.error", "err", 0, {
        message: String(ev.message || "unknown error").slice(0, 400),
        source: String(ev.filename || "").slice(0, 120),
        line: ev.lineno,
      });
    });

    window.addEventListener("unhandledrejection", (ev) => {
      const reason = ev.reason instanceof Error ? `${ev.reason.name}: ${ev.reason.message}` : String(ev.reason);
      devRecord("ERROR", "ui.runtime", "unhandled_rejection", "err", 0, {
        reason: reason.slice(0, 400),
      });
    });

    const origErr = console.error.bind(console);
    const origWarn = console.warn.bind(console);
    let inConsoleHook = false;
    console.error = (...args: unknown[]) => {
      origErr(...args);
      if (inConsoleHook) return;
      inConsoleHook = true;
      try {
        const msg = args.map((a) => (a instanceof Error ? a.message : String(a))).join(" ").slice(0, 400);
        devRecord("ERROR", "ui.console", "console.error", "err", 0, { msg });
      } finally {
        inConsoleHook = false;
      }
    };
    console.warn = (...args: unknown[]) => {
      origWarn(...args);
      if (inConsoleHook) return;
      inConsoleHook = true;
      try {
        const msg = args.map((a) => String(a)).join(" ").slice(0, 400);
        devRecord("WARN", "ui.console", "console.warn", "ok", 0, { msg });
      } finally {
        inConsoleHook = false;
      }
    };
  });
}

export async function uploadDevDiagBundleToHub(
  hubHttp: string,
  token: string,
  deviceId: string,
  sessionId: string,
  sliceOnly: boolean
): Promise<{ id: string; file: string; bytes: number }> {
  if (!token) throw new Error("请先登录账号后再上传诊断包");
  const exported = await invoke<{ bytes: number; zip_base64?: string }>("dev_export_zip_bundle", {
    sliceOnly,
    saveToDownloads: false,
    proxyUrl: null,
  });
  if (!exported.zip_base64) throw new Error("导出诊断压缩包失败");
  const binStr = atob(exported.zip_base64);
  const bytes = new Uint8Array(binStr.length);
  for (let i = 0; i < binStr.length; i++) {
    bytes[i] = binStr.charCodeAt(i);
  }
  const base = hubHttp.trim().replace(/\/+$/, "");
  const startedAt = performance.now();
  let resp: Response;
  try {
    resp = await fetch(`${base}/api/dev/diag-upload`, {
      method: "POST",
      headers: {
        Authorization: `Bearer ${token}`,
        "Content-Type": "application/zip",
        "X-Qlink-Platform": "win-desktop",
        "X-Qlink-Device-Id": deviceId || "nodev",
        "X-Qlink-Session-Id": sessionId || "idle",
        "X-Qlink-Slice": sliceOnly ? "1" : "0",
      },
      body: bytes,
    });
  } catch (e: unknown) {
    devRecord("ERROR", "http.api", "POST /api/dev/diag-upload", "err", performance.now() - startedAt, {
      bytes: bytes.length,
      sliceOnly,
      error: e instanceof Error ? e.message : String(e),
    });
    throw e;
  }
  const data = await resp.json().catch(() => ({}));
  if (!resp.ok) {
    devRecord("ERROR", "http.api", "POST /api/dev/diag-upload", "err", performance.now() - startedAt, {
      status: resp.status,
      bytes: bytes.length,
      sliceOnly,
      error: data?.error || resp.statusText,
    });
    throw new Error(data?.error || `上传诊断包失败 (${resp.status})`);
  }
  devRecord("INFO", "http.api", "POST /api/dev/diag-upload", "ok", performance.now() - startedAt, {
    status: resp.status,
    id: String(data.id || ""),
    bytes: Number(data.bytes || bytes.length),
    sliceOnly,
  });
  return { id: String(data.id || ""), file: String(data.file || ""), bytes: Number(data.bytes || bytes.length) };
}
