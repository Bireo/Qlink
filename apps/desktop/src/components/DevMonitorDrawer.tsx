import React, { useEffect, useMemo, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import {
  DevPollResponse,
  DevTelemetryItem,
  getAppChannelInfo,
  installGlobalDevAudit,
  uploadDevDiagBundleToHub,
} from "../utils/devTelemetry";

interface DevMonitorDrawerProps {
  hubHttp: string;
  token: string;
  deviceId: string;
  onToast: (msg: string) => void;
}

type FilterKind = "all" | "err" | "ui" | "api" | "conn" | "mark";

export const DevMonitorDrawer: React.FC<DevMonitorDrawerProps> = ({
  hubHttp,
  token,
  deviceId,
  onToast,
}) => {
  const [isDev, setIsDev] = useState(false);
  const [channelKind, setChannelKind] = useState<"prod" | "dev" | "lab">("prod");
  const [open, setOpen] = useState(false);
  const [tab, setTab] = useState<"dashboard" | "events" | "anomalies">("dashboard");
  const [filter, setFilter] = useState<FilterKind>("all");
  const [query, setQuery] = useState("");
  const [events, setEvents] = useState<DevTelemetryItem[]>([]);
  const [errorCount, setErrorCount] = useState(0);
  const [warnCount, setWarnCount] = useState(0);
  const [markCount, setMarkCount] = useState(0);
  const [hostSnap, setHostSnap] = useState<DevTelemetryItem | null>(null);
  const [viewerSnap, setViewerSnap] = useState<DevTelemetryItem | null>(null);
  const [busyAction, setBusyAction] = useState<string | null>(null);
  const [expandedSeq, setExpandedSeq] = useState<number | null>(null);
  const [stressPatternOn, setStressPatternOn] = useState(false);
  const [stage7Status, setStage7Status] = useState<{
    enabled: boolean;
    raw_ip: boolean;
    dir: string;
    file_count: number;
    pcap_count: number;
    total_bytes: number;
  } | null>(null);
  const [drawerNotice, setDrawerNotice] = useState<{ kind: "ok" | "warn" | "err"; text: string } | null>(null);
  const canvasRef = useRef<HTMLCanvasElement | null>(null);
  const seqRef = useRef(0);

  const showNotice = (kind: "ok" | "warn" | "err", text: string) => {
    setDrawerNotice({ kind, text });
    onToast(text);
  };

  useEffect(() => {
    if (!stressPatternOn) return;
    let raf = 0;
    let frame = 0;
    const draw = () => {
      const c = canvasRef.current;
      if (c) {
        const ctx = c.getContext("2d");
        if (ctx) {
          const w = c.width;
          const h = c.height;
          frame += 1;
          // Moving color bars + high-frequency text sharpness + ms clock for NVENC stress & BPP verification
          const colors = ["#ef4444", "#f59e0b", "#22c55e", "#06b6d4", "#3b82f6", "#a855f7", "#ec4899"];
          const offset = (frame * 7) % w;
          const barW = Math.ceil(w / colors.length);
          for (let i = 0; i < colors.length * 2; i++) {
            ctx.fillStyle = colors[i % colors.length];
            ctx.fillRect(((i * barW + offset) % (w + barW)) - barW, 0, barW, h * 0.45);
          }
          ctx.fillStyle = "#0b1120";
          ctx.fillRect(0, h * 0.45, w, h * 0.55);
          ctx.fillStyle = "#f8fafc";
          ctx.font = "bold 22px Consolas, monospace";
          ctx.fillText(`QLINK AUTOTEST MOTION PATTERN · F#${frame} · T=${Date.now() % 100000}ms`, 16, h * 0.56);
          ctx.font = "12px Consolas, monospace";
          ctx.fillStyle = "#94a3b8";
          ctx.fillText("锐利文字清晰度验收 12px: The quick brown fox jumps over 0123456789 清晰无发虚无色散", 16, h * 0.67);
          ctx.font = "10px Consolas, monospace";
          ctx.fillStyle = "#38bdf8";
          ctx.fillText("10px 细字基准: abcdefghijklmnopqrstuvwxyz ABCDEFGHIJKLMNOPQRSTUVWXYZ !@#$%^&*() 0.035bpp", 16, h * 0.77);
          // Moving latency sweep ball
          const bx = 24 + ((frame * 11) % (w - 48));
          ctx.fillStyle = "#22c55e";
          ctx.beginPath();
          ctx.arc(bx, h * 0.89, 12, 0, Math.PI * 2);
          ctx.fill();
        }
      }
      raf = requestAnimationFrame(draw);
    };
    raf = requestAnimationFrame(draw);
    return () => cancelAnimationFrame(raf);
  }, [stressPatternOn]);

  useEffect(() => {
    installGlobalDevAudit();
    void getAppChannelInfo().then((info) => {
      setIsDev(Boolean(info.is_dev));
      setChannelKind(info.channel);
    });
  }, []);

  useEffect(() => {
    if (!isDev) return;
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.ctrlKey && e.shiftKey && e.key.toLowerCase() === "d") {
        e.preventDefault();
        setOpen((v) => !v);
      } else if (e.ctrlKey && e.shiftKey && e.key.toLowerCase() === "m") {
        e.preventDefault();
        void handleMarkAnomaly();
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [isDev]);

  useEffect(() => {
    if (!isDev) return;
    let alive = true;
    const poll = async () => {
      try {
        const res = await invoke<DevPollResponse>("dev_poll_events", {
          sinceSeq: seqRef.current,
          limit: 150,
        });
        if (!alive || !res) return;
        if (typeof res.latest_seq === "number" && res.latest_seq > seqRef.current) {
          seqRef.current = res.latest_seq;
        }
        setErrorCount(res.error_count || 0);
        setWarnCount(res.warn_count || 0);
        setMarkCount(res.mark_count || 0);
        if (res.latest_host_snapshot) setHostSnap(res.latest_host_snapshot);
        if (res.latest_viewer_snapshot) setViewerSnap(res.latest_viewer_snapshot);
        if (Array.isArray(res.events) && res.events.length > 0) {
          setEvents((prev) => {
            const merged = [...prev, ...res.events];
            return merged.length > 800 ? merged.slice(merged.length - 800) : merged;
          });
        }
        try {
          const s7 = await invoke<{
            enabled: boolean;
            raw_ip: boolean;
            dir: string;
            file_count: number;
            pcap_count: number;
            total_bytes: number;
          }>("get_stage7_capture_status");
          if (alive && s7) setStage7Status(s7);
        } catch {
          // Ignore outside Tauri
        }
      } catch {
        // Ignore poll errors outside Tauri
      }
    };
    void poll();
    const timer = setInterval(() => void poll(), open ? 800 : 2500);
    return () => {
      alive = false;
      clearInterval(timer);
    };
  }, [isDev, open]);

  const activeSessionId =
    viewerSnap?.session_id || hostSnap?.session_id || "";

  const handleMarkAnomaly = async () => {
    try {
      await invoke<number>("dev_mark_anomaly", {
        note: "用户快捷标记异常 (Ctrl+Shift+M)",
        phase: activeSessionId ? "CONNECTED" : "IDLE",
        sessionId: activeSessionId,
      });
      onToast("已打上异常锚点（USER_MARK），导出切片将锁定前60秒+后15秒");
    } catch {
      onToast("标记异常失败");
    }
  };

  const handleExportLocal = async (sliceOnly: boolean) => {
    setBusyAction(sliceOnly ? "export-slice" : "export-full");
    try {
      const res = await invoke<{ path: string; bytes: number }>("dev_export_zip_bundle", {
        sliceOnly,
        saveToDownloads: true,
        proxyUrl: null,
      });
      const kb = (res.bytes / 1024).toFixed(1);
      onToast(`已导出${sliceOnly ? "异常切片" : "完整"}诊断包（${kb} KB）：${res.path}`);
    } catch (e: unknown) {
      onToast(e instanceof Error ? e.message : "导出失败");
    } finally {
      setBusyAction(null);
    }
  };

  const handleUploadHub = async (sliceOnly: boolean) => {
    setBusyAction(sliceOnly ? "upload-slice" : "upload-full");
    try {
      const res = await uploadDevDiagBundleToHub(
        hubHttp,
        token,
        deviceId,
        activeSessionId,
        sliceOnly
      );
      const kb = (res.bytes / 1024).toFixed(1);
      onToast(`已上传至阿里云诊断库（${kb} KB）ID: ${res.id}`);
    } catch (e: unknown) {
      onToast(e instanceof Error ? e.message : "上传失败");
    } finally {
      setBusyAction(null);
    }
  };

  const handleCopyErrors = async () => {
    const errs = events
      .filter((e) => e.level === "ERROR" || e.level === "WARN" || Boolean(e.tag))
      .slice(-50);
    const text = errs.map((e) => JSON.stringify(e)).join("\n");
    try {
      await navigator.clipboard.writeText(text || "暂无异常记录");
      onToast(`已复制最近 ${errs.length} 条异常/告警 JSON`);
    } catch {
      onToast("复制失败");
    }
  };

  const filteredEvents = useMemo(() => {
    const q = query.trim().toLowerCase();
    return events
      .filter((ev) => {
        if (filter === "err" && ev.level !== "ERROR" && ev.level !== "WARN") return false;
        if (filter === "ui" && !ev.domain.startsWith("ui.")) return false;
        if (filter === "api" && !ev.domain.startsWith("http.") && !ev.domain.startsWith("ipc.")) return false;
        if (filter === "conn" && ev.phase !== "CONNECTED" && ev.domain !== "conn_snapshot") return false;
        if (filter === "mark" && ev.domain !== "user_mark") return false;
        if (!q) return true;
        return (
          ev.domain.toLowerCase().includes(q) ||
          ev.action.toLowerCase().includes(q) ||
          (ev.tag || "").toLowerCase().includes(q) ||
          JSON.stringify(ev.data || {}).toLowerCase().includes(q)
        );
      })
      .slice()
      .reverse();
  }, [events, filter, query]);

  const anomalySummary = useMemo(() => {
    const map = new Map<string, { count: number; latest: DevTelemetryItem }>();
    for (const ev of events) {
      let key = ev.tag || (ev.level === "ERROR" ? "ERROR" : "");
      if (!key && ev.level === "WARN" && ev.action === "viewer_hud") {
        const d = (ev.data || {}) as Record<string, unknown>;
        if (typeof d.fps === "number" && d.fps < 10) key = "LOW_FPS_FREEZE";
        else if (Number(d.dropped_frames || 0) > 0 || Number(d.fec_unrec_pct || 0) > 0) key = "NET_DROP_STALL";
      }
      if (!key) continue;
      const cur = map.get(key);
      map.set(key, { count: (cur?.count || 0) + 1, latest: ev });
    }
    return Array.from(map.entries()).sort((a, b) => b[1].count - a[1].count);
  }, [events]);

  if (!isDev) return null;

  const renderMetricGrid = (title: string, snap: DevTelemetryItem | null) => {
    const d = (snap?.data || {}) as Record<string, unknown>;
    const num = (k: string, digits = 1) =>
      typeof d[k] === "number" ? (d[k] as number).toFixed(digits) : "-";
    return (
      <div
        style={{
          background: "rgba(15, 23, 42, 0.72)",
          border: "1px solid rgba(148, 163, 184, 0.22)",
          borderRadius: 10,
          padding: 10,
          marginBottom: 8,
        }}
      >
        <div style={{ display: "flex", justifyContent: "space-between", fontSize: 12, fontWeight: 600, marginBottom: 6 }}>
          <span>{title}</span>
          <span style={{ color: snap ? "#34d399" : "#94a3b8" }}>
            {snap
              ? `${String(d.route || "连接中")} · SID:${(snap.session_id || "").slice(0, 8)}`
              : hostSnap && title.includes("控制端")
                ? "本机当前为被控端（手机端控制指标请看手机 DEV 浮窗）"
                : "未连接 / 无实时流"}
          </span>
        </div>
        <div style={{ display: "grid", gridTemplateColumns: "repeat(4, 1fr)", gap: 6, fontSize: 11 }}>
          <div>RTT(Host/View): <b>{num("host_rtt_ms")}/{num("rtt_ms")} ms</b></div>
          <div>FPS(编/渲): <b>{num("fps", 0)}/{num("rendered_fps", 0)}</b></div>
          <div>真丢包(下/原): <b>{num("host_dl_loss_pct", 2)}%/{num("raw_dl_loss_pct", 2)}%</b></div>
          <div>码率(目/实): <b>{d.mbps !== undefined ? `${num("mbps", 2)}M` : `${num("bitrate_target_kbps", 0)}/${num("bitrate_video_kbps", 0)}k`}</b></div>
          <div>五段p50(采/编): <b>{num("cap_p50_ms")}/{num("enc_p50_ms")} ms</b></div>
          <div>网+FEC/解/显: <b>{num("net_fec_p50_ms")}/{num("dec_p50_ms")}/{num("present_p50_ms")} ms</b></div>
          <div>本地掉帧/FEC败: <b>{String(d.local_drop_frames ?? "-")} / {String(d.fec_unrec_frames ?? "-")}</b></div>
          <div>Pacer队列/编码: <b>{d.pacer_queued_bytes !== undefined ? `${Math.round(Number(d.pacer_queued_bytes) / 1024)}KB` : "-"} · {String(d.codec || "-")}</b></div>
        </div>
      </div>
    );
  };

  return (
    <>
      <div
        data-dev-id="dev-floating-bar"
        style={{
          position: "fixed",
          right: 12,
          bottom: 10,
          zIndex: 9999,
          display: "flex",
          alignItems: "center",
          gap: 6,
          background: "rgba(15, 23, 42, 0.92)",
          color: "#f8fafc",
          border: "1px solid rgba(56, 189, 248, 0.45)",
          borderRadius: 999,
          padding: "4px 10px",
          fontSize: 11,
          boxShadow: "0 4px 18px rgba(0,0,0,0.35)",
        }}
      >
        <button
          type="button"
          onClick={() => setOpen((v) => !v)}
          style={{
            background: "transparent",
            border: "none",
            color: "#38bdf8",
            fontWeight: 700,
            cursor: "pointer",
            padding: 0,
            fontSize: 11,
          }}
          title="打开实时监测台 (Ctrl+Shift+D)"
        >
          DEV · {events.length}条
        </button>
        {stage7Status && (
          <span
            style={{
              background: stage7Status.enabled ? "rgba(22, 163, 74, 0.28)" : "rgba(100, 116, 139, 0.25)",
              border: stage7Status.enabled ? "1px solid rgba(74, 222, 128, 0.55)" : "1px solid rgba(148, 163, 184, 0.35)",
              color: stage7Status.enabled ? "#86efac" : "#cbd5e1",
              borderRadius: 99,
              padding: "1px 6px",
              fontSize: 10,
              fontWeight: 600,
            }}
            title={`Stage 7 内置抓包目录: ${stage7Status.dir}`}
          >
            {stage7Status.enabled
              ? `抓包中 ${(stage7Status.total_bytes / 1024).toFixed(0)}KB`
              : "抓包已停"}
          </span>
        )}
        {errorCount > 0 && (
          <span style={{ background: "#ef4444", color: "#fff", borderRadius: 99, padding: "1px 6px", fontWeight: 700 }}>
            {errorCount} 错
          </span>
        )}
        {warnCount > 0 && (
          <span style={{ background: "#f59e0b", color: "#111", borderRadius: 99, padding: "1px 6px", fontWeight: 600 }}>
            {warnCount} 警
          </span>
        )}
        <button
          type="button"
          onClick={() => void handleMarkAnomaly()}
          style={{
            background: "rgba(251, 191, 36, 0.18)",
            border: "1px solid rgba(251, 191, 36, 0.5)",
            color: "#fde68a",
            borderRadius: 99,
            padding: "1px 7px",
            cursor: "pointer",
            fontSize: 11,
          }}
          title="快捷键 Ctrl+Shift+M"
        >
          标异常{markCount > 0 ? `(${markCount})` : ""}
        </button>
      </div>

      {open && (
        <div
          style={{
            position: "fixed",
            inset: 18,
            zIndex: 10000,
            background: "rgba(11, 17, 32, 0.97)",
            color: "#e2e8f0",
            border: "1px solid rgba(56, 189, 248, 0.45)",
            borderRadius: 14,
            display: "flex",
            flexDirection: "column",
            padding: 14,
            boxShadow: "0 18px 48px rgba(0,0,0,0.55)",
          }}
        >
          <div style={{ display: "flex", justifyContent: "space-between", alignItems: "center", marginBottom: 10 }}>
            <div style={{ fontWeight: 700, fontSize: 14 }}>
              {channelKind === "lab" ? "Qlink Lab 内测实验监测台" : "Qlink Dev 实时全链路监测台"}{" "}
              <span style={{ color: channelKind === "lab" ? "#c084fc" : "#38bdf8", fontSize: 11 }}>
                Ctrl+Shift+D / 标异常 Ctrl+Shift+M
              </span>
            </div>
            <div style={{ display: "flex", gap: 6 }}>
              {(["dashboard", "events", "anomalies"] as const).map((t) => (
                <button
                  key={t}
                  type="button"
                  onClick={() => setTab(t)}
                  style={{
                    padding: "4px 10px",
                    borderRadius: 8,
                    border: "1px solid rgba(148,163,184,0.3)",
                    background: tab === t ? "#0284c7" : "transparent",
                    color: "#fff",
                    cursor: "pointer",
                    fontSize: 12,
                  }}
                >
                  {t === "dashboard" ? "实时连接" : t === "events" ? `全量流(${events.length})` : `病因汇总(${anomalySummary.length})`}
                </button>
              ))}
              <button
                type="button"
                onClick={() => setOpen(false)}
                style={{
                  padding: "4px 10px",
                  borderRadius: 8,
                  border: "1px solid rgba(248,113,113,0.4)",
                  background: "rgba(239,68,68,0.18)",
                  color: "#fca5a5",
                  cursor: "pointer",
                  fontSize: 12,
                }}
              >
                关闭
              </button>
            </div>
          </div>

          <div style={{ flex: 1, overflowY: "auto", fontSize: 12 }}>
            {drawerNotice && (
              <div
                style={{
                  marginBottom: 8,
                  padding: "7px 10px",
                  borderRadius: 8,
                  fontSize: 12,
                  display: "flex",
                  justifyContent: "space-between",
                  alignItems: "center",
                  gap: 8,
                  background:
                    drawerNotice.kind === "ok"
                      ? "rgba(22, 163, 74, 0.22)"
                      : drawerNotice.kind === "warn"
                        ? "rgba(217, 119, 6, 0.24)"
                        : "rgba(220, 38, 38, 0.24)",
                  border:
                    drawerNotice.kind === "ok"
                      ? "1px solid rgba(74, 222, 128, 0.55)"
                      : drawerNotice.kind === "warn"
                        ? "1px solid rgba(251, 191, 36, 0.6)"
                        : "1px solid rgba(248, 113, 113, 0.6)",
                  color:
                    drawerNotice.kind === "ok"
                      ? "#bbf7d0"
                      : drawerNotice.kind === "warn"
                        ? "#fde68a"
                        : "#fecaca",
                }}
              >
                <span>{drawerNotice.text}</span>
                <button
                  type="button"
                  onClick={() => setDrawerNotice(null)}
                  style={{ background: "transparent", border: "none", color: "inherit", cursor: "pointer", fontSize: 12 }}
                >
                  ✕
                </button>
              </div>
            )}
            {tab === "dashboard" && (
              <>
                {renderMetricGrid("被控端 Host 实时快照（5Hz 全量五段延迟）", hostSnap)}
                {renderMetricGrid("本机作为控制端快照（PC控其他PC时显示）", viewerSnap)}
                <div
                  style={{
                    background: "rgba(15, 23, 42, 0.72)",
                    border: "1px solid rgba(56, 189, 248, 0.32)",
                    borderRadius: 10,
                    padding: "8px 10px",
                    marginBottom: 8,
                    display: "flex",
                    alignItems: "center",
                    justifyContent: "space-between",
                    gap: 8,
                    flexWrap: "wrap",
                  }}
                >
                  <div style={{ fontSize: 11, lineHeight: 1.5 }}>
                    <div style={{ fontWeight: 700, color: "#7dd3fc" }}>
                      内置全链路抓包与证据录制（PCAPNG + 8段QPC + ClockSync + SQC决策 + 句柄/内存斜率）
                    </div>
                    <div style={{ color: "#94a3b8" }}>
                      状态：<b style={{ color: stage7Status?.enabled ? "#4ade80" : "#cbd5e1" }}>
                        {stage7Status?.enabled ? "自动录制中（导出/上传诊断包将自动 flush 并打包全部 .pcapng 与日志）" : "已暂停"}
                      </b>
                      {stage7Status && (
                        <>
                          {" "}· 文件 <b>{stage7Status.file_count}</b>（含 <b>{stage7Status.pcap_count}</b> 个 .pcapng）·{" "}
                          <b>{(stage7Status.total_bytes / 1024).toFixed(1)} KB</b>
                        </>
                      )}
                    </div>
                  </div>
                  <div style={{ display: "flex", gap: 6 }}>
                    <button
                      type="button"
                      onClick={async () => {
                        const next = !(stage7Status?.enabled ?? true);
                        try {
                          await invoke("set_stage7_capture", { enabled: next, rawIp: null });
                          const s7 = await invoke<typeof stage7Status>("get_stage7_capture_status");
                          if (s7) setStage7Status(s7);
                          showNotice(
                            "ok",
                            next
                              ? "已开启内置全链路抓包（已即时通知运行中的 Host/Viewer 开始录制 .pcapng 与 trace）"
                              : "已暂停内置抓包并将已录缓冲落盘"
                          );
                        } catch (e: unknown) {
                          showNotice("err", `切换抓包状态失败: ${String(e)}`);
                        }
                      }}
                      style={{
                        padding: "4px 10px",
                        borderRadius: 7,
                        border: stage7Status?.enabled ? "1px solid rgba(251,191,36,0.55)" : "1px solid rgba(74,222,128,0.6)",
                        background: stage7Status?.enabled ? "rgba(217,119,6,0.22)" : "rgba(22,163,74,0.25)",
                        color: "#f8fafc",
                        cursor: "pointer",
                        fontSize: 11,
                        fontWeight: 600,
                      }}
                    >
                      {stage7Status?.enabled ? "暂停抓包" : "开启抓包"}
                    </button>
                    <button
                      type="button"
                      onClick={async () => {
                        try {
                          const res = await invoke<{ removed: number }>("clear_stage7_capture");
                          const s7 = await invoke<typeof stage7Status>("get_stage7_capture_status");
                          if (s7) setStage7Status(s7);
                          showNotice("ok", `已清空旧抓包缓存（删除 ${res.removed} 个历史文件），可直接开始新一轮实测`);
                        } catch (e: unknown) {
                          showNotice("err", `清空抓包缓存失败: ${String(e)}`);
                        }
                      }}
                      style={{
                        padding: "4px 10px",
                        borderRadius: 7,
                        border: "1px solid rgba(148,163,184,0.4)",
                        background: "rgba(30,41,59,0.7)",
                        color: "#e2e8f0",
                        cursor: "pointer",
                        fontSize: 11,
                      }}
                    >
                      清空抓包缓存
                    </button>
                  </div>
                </div>
                <div style={{ display: "flex", alignItems: "center", gap: 8, margin: "8px 0", flexWrap: "wrap" }}>
                  <button
                    type="button"
                    onClick={() => setStressPatternOn((v) => !v)}
                    style={{
                      padding: "5px 12px",
                      borderRadius: 8,
                      border: "1px solid rgba(34,197,94,0.6)",
                      background: stressPatternOn ? "#16a34a" : "rgba(22,163,74,0.2)",
                      color: "#f8fafc",
                      cursor: "pointer",
                      fontSize: 12,
                      fontWeight: 600,
                    }}
                  >
                    {stressPatternOn ? "停止动态画质压测画面" : "开启被控端动态压测画面"}
                  </button>
                  <button
                    type="button"
                    onClick={async () => {
                      try {
                        const n = await invoke<number>("start_viewer_autotest", { targetDeviceId: null });
                        if (n > 0) {
                          showNotice("ok", `已向 ${n} 个 PC 控 PC 窗口启动 10 阶段极限全功能自测（进度见控制端窗口顶部胶囊与全量流）`);
                        } else {
                          showNotice(
                            "warn",
                            "本机当前未作为控制端连接其他电脑（若您在被控端打开了此面板，请切回主控电脑点击，或直接在远控窗口右侧「操作 → Dev 一键全功能自测」中启动）"
                          );
                        }
                      } catch (e: unknown) {
                        showNotice("err", `启动 PC 自测失败: ${String(e)}`);
                      }
                    }}
                    style={{
                      padding: "5px 12px",
                      borderRadius: 8,
                      border: "1px solid rgba(56,189,248,0.65)",
                      background: "rgba(2,132,199,0.28)",
                      color: "#e0f2fe",
                      cursor: "pointer",
                      fontSize: 12,
                      fontWeight: 600,
                    }}
                  >
                    一键全功能自测（PC控PC 10阶段极限压测）
                  </button>
                  <button
                    type="button"
                    onClick={async () => {
                      try {
                        const n = await invoke<number>("cancel_viewer_autotest", { targetDeviceId: null });
                        if (n > 0) {
                          showNotice("ok", `已向 ${n} 个控制端窗口发送停止 PC 自测指令`);
                        } else {
                          showNotice("warn", "本机当前无运行中的 PC 控 PC 自测窗口");
                        }
                      } catch (e: unknown) {
                        showNotice("err", `停止失败: ${String(e)}`);
                      }
                    }}
                    style={{
                      padding: "5px 10px",
                      borderRadius: 8,
                      border: "1px solid rgba(248,113,113,0.45)",
                      background: "rgba(239,68,68,0.16)",
                      color: "#fecaca",
                      cursor: "pointer",
                      fontSize: 12,
                    }}
                  >
                    停止PC自测
                  </button>
                  <span style={{ fontSize: 11, color: "#94a3b8" }}>
                    被控端开启压测画面后，手机端或 PC 控制端均可直接发起 10 阶段满载极限自测（35M 原画 / 20次狂切 / 120Hz 键鼠 / 64MiB 双向 / ConPTY / 20s 混沌）。
                  </span>
                </div>
                {stressPatternOn && (
                  <canvas
                    ref={canvasRef}
                    width={760}
                    height={220}
                    style={{ width: "100%", height: 220, borderRadius: 10, border: "1px solid rgba(56,189,248,0.45)", marginBottom: 8 }}
                  />
                )}
                <div style={{ fontSize: 11, color: "#94a3b8", marginTop: 6 }}>
                  提示：Dev 日志已升级为 8×25MB 全量落盘 + 16384 环形缓冲，所有阶段起止、五段延迟、码率/帧率/编码器切换均自动记录，无需手动打点。
                </div>
              </>
            )}

            {tab === "events" && (
              <>
                <div style={{ display: "flex", gap: 6, marginBottom: 8, flexWrap: "wrap" }}>
                  {(
                    [
                      ["all", "全部"],
                      ["err", "错误/告警"],
                      ["ui", "按钮/UI"],
                      ["api", "API/IPC"],
                      ["conn", "连接态"],
                      ["mark", "异常锚点"],
                    ] as [FilterKind, string][]
                  ).map(([k, lbl]) => (
                    <button
                      key={k}
                      type="button"
                      onClick={() => setFilter(k)}
                      style={{
                        padding: "3px 8px",
                        borderRadius: 6,
                        border: "1px solid rgba(148,163,184,0.28)",
                        background: filter === k ? "#0369a1" : "transparent",
                        color: "#e2e8f0",
                        fontSize: 11,
                        cursor: "pointer",
                      }}
                    >
                      {lbl}
                    </button>
                  ))}
                  <input
                    value={query}
                    onChange={(e) => setQuery(e.target.value)}
                    placeholder="过滤域名/动作/错误/trace_id..."
                    style={{
                      flex: 1,
                      minWidth: 160,
                      padding: "3px 8px",
                      borderRadius: 6,
                      border: "1px solid rgba(148,163,184,0.3)",
                      background: "rgba(30,41,59,0.9)",
                      color: "#f8fafc",
                      fontSize: 11,
                    }}
                  />
                </div>
                {filteredEvents.map((ev) => (
                  <div
                    key={ev.seq}
                    onClick={() => setExpandedSeq(expandedSeq === ev.seq ? null : ev.seq)}
                    style={{
                      padding: "5px 8px",
                      borderBottom: "1px solid rgba(148,163,184,0.12)",
                      cursor: "pointer",
                      background:
                        ev.level === "ERROR"
                          ? "rgba(239,68,68,0.12)"
                          : ev.domain === "user_mark"
                            ? "rgba(251,191,36,0.16)"
                            : "transparent",
                    }}
                  >
                    <div style={{ display: "flex", gap: 8, alignItems: "center", fontFamily: "monospace", fontSize: 11 }}>
                      <span style={{ color: "#64748b" }}>{new Date(ev.ts_ms).toLocaleTimeString()}</span>
                      <span
                        style={{
                          fontWeight: 700,
                          color: ev.level === "ERROR" ? "#f87171" : ev.level === "WARN" ? "#fbbf24" : "#38bdf8",
                        }}
                      >
                        {ev.level}
                      </span>
                      <span style={{ color: "#a78bfa" }}>{ev.domain}</span>
                      <span style={{ flex: 1, overflow: "hidden", textOverflow: "ellipsis", whiteSpace: "nowrap" }}>
                        {ev.action}
                      </span>
                      <span>{ev.outcome === "ok" ? "✓" : `✗ ${ev.outcome}`}</span>
                      {ev.duration_ms > 0 && <span style={{ color: "#94a3b8" }}>{ev.duration_ms}ms</span>}
                      {ev.tag && (
                        <span style={{ background: "#dc2626", color: "#fff", borderRadius: 4, padding: "0 4px", fontSize: 10 }}>
                          {ev.tag}
                        </span>
                      )}
                    </div>
                    {expandedSeq === ev.seq && (
                      <pre style={{ margin: "6px 0 2px", fontSize: 10, color: "#cbd5e1", whiteSpace: "pre-wrap", wordBreak: "break-all" }}>
                        {JSON.stringify(ev, null, 2)}
                      </pre>
                    )}
                  </div>
                ))}
              </>
            )}

            {tab === "anomalies" && (
              <div>
                {anomalySummary.length === 0 ? (
                  <div style={{ color: "#94a3b8", padding: 16 }}>当前无异常告警记录</div>
                ) : (
                  anomalySummary.map(([tag, info]) => (
                    <div
                      key={tag}
                      style={{
                        padding: 8,
                        marginBottom: 6,
                        borderRadius: 8,
                        background: "rgba(239,68,68,0.12)",
                        border: "1px solid rgba(248,113,113,0.3)",
                      }}
                    >
                      <div style={{ display: "flex", justifyContent: "space-between", fontWeight: 700 }}>
                        <span>{tag}</span>
                        <span>累计 {info.count} 次</span>
                      </div>
                      <div style={{ fontSize: 11, color: "#cbd5e1", marginTop: 4 }}>
                        最近一次：{info.latest.domain} · {info.latest.action} ({info.latest.outcome})
                      </div>
                    </div>
                  ))
                )}
              </div>
            )}
          </div>

          <div style={{ display: "flex", gap: 6, flexWrap: "wrap", paddingTop: 10, borderTop: "1px solid rgba(148,163,184,0.2)" }}>
            <button type="button" className="btn btn-sm" onClick={() => void handleMarkAnomaly()}>
              标记当前异常
            </button>
            <button type="button" className="btn btn-sm" disabled={Boolean(busyAction)} onClick={() => void handleUploadHub(true)}>
              {busyAction === "upload-slice" ? "上传中..." : "一键上传异常切片"}
            </button>
            <button type="button" className="btn btn-sm" disabled={Boolean(busyAction)} onClick={() => void handleUploadHub(false)}>
              {busyAction === "upload-full" ? "上传中..." : "上传完整诊断包"}
            </button>
            <button type="button" className="btn btn-sm" disabled={Boolean(busyAction)} onClick={() => void handleExportLocal(true)}>
              本地导出切片 ZIP
            </button>
            <button type="button" className="btn btn-sm" disabled={Boolean(busyAction)} onClick={() => void handleExportLocal(false)}>
              本地导出完整 ZIP
            </button>
            <button type="button" className="btn btn-sm" onClick={() => void handleCopyErrors()}>
              复制最近 50 条异常
            </button>
            <button
              type="button"
              className="btn btn-sm"
              onClick={() => {
                setEvents([]);
                seqRef.current = 0;
                void invoke("dev_clear_events").catch(() => {});
              }}
            >
              清空视图
            </button>
          </div>
        </div>
      )}
    </>
  );
};
