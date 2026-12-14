import React, { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { listen } from "@tauri-apps/api/event";
import {
  AccountDevice,
  httpToWsUrl,
  native,
  RemoteDirEntry,
} from "../api/hub";
import { ActivityNotice, Prefs } from "../types/desktop";
import { buildSafeProxyUrl, sanitizeRemoteFilename } from "../utils/security";
import {
  AnimatedCheckSvg,
  AnimatedPulseDot,
  AnimatedRefreshSvg,
  ArcSpinnerSvg,
  ArrowUp,
  Download,
  ExternalLink,
  File,
  Folder,
  FolderOpen,
  HardDrive,
  Monitor,
  Upload,
  X,
} from "./AnimatedIcons";
import { OsTileIcon } from "./DesktopOverlays";

export interface TransferRecord {
  id: string;
  direction: "upload" | "download";
  fileName: string;
  deviceName: string;
  status: "running" | "done" | "error";
  detail: string;
  time: string;
  /** Live byte counters streamed from the persistent file worker. */
  done?: number;
  total?: number;
  rateBps?: number;
}

interface FileTransferViewProps {
  devices: AccountDevice[];
  localDeviceId?: string;
  selectedDeviceId: string;
  onSelectDevice: (deviceId: string) => void;
  initialRemoteDir?: string;
  prefs: Prefs;
  dropHover: boolean;
  pendingDropPaths: string[];
  onConsumePendingDrops: () => void;
  onToast: (msg: string) => void;
  onPushNotice: (title: string, detail: string, tone?: ActivityNotice["tone"]) => void;
}

function isMobileOs(osName: string): boolean {
  const lower = (osName || "").toLowerCase();
  return (
    lower.includes("ios") ||
    lower.includes("android") ||
    lower.includes("ipad") ||
    lower.includes("iphone")
  );
}

function formatBytes(n: number): string {
  if (n < 1024) return `${n} B`;
  if (n < 1024 * 1024) return `${(n / 1024).toFixed(1)} KB`;
  if (n < 1024 * 1024 * 1024) return `${(n / 1024 / 1024).toFixed(2)} MB`;
  if (n < 1024 * 1024 * 1024 * 1024) return `${(n / 1024 / 1024 / 1024).toFixed(2)} GB`;
  return `${(n / 1024 / 1024 / 1024 / 1024).toFixed(2)} TB`;
}

function nowTime(): string {
  const d = new Date();
  return `${String(d.getHours()).padStart(2, "0")}:${String(d.getMinutes()).padStart(2, "0")}`;
}

function parentPathOf(raw: string): string {
  const trimmed = raw.trim().replace(/[\\/]+$/, "");
  if (!trimmed || trimmed.toUpperCase() === "DRIVES" || /^[A-Za-z]:$/.test(trimmed)) {
    return "DRIVES";
  }
  const upper = trimmed.toUpperCase();
  if (upper === "DESKTOP" || upper === "DOWNLOADS" || upper === "DOCUMENTS" || upper === "HOME" || upper === "~") {
    return "DRIVES";
  }
  const lastSep = Math.max(trimmed.lastIndexOf("\\"), trimmed.lastIndexOf("/"));
  if (lastSep <= 0) return "DRIVES";
  const parent = trimmed.slice(0, lastSep);
  return /^[A-Za-z]:$/.test(parent) ? `${parent}\\` : parent;
}

function joinWinPath(baseDir: string, entryName: string): string {
  const base = baseDir.trim();
  const sep = base.endsWith("\\") || base.endsWith("/") ? "" : "\\";
  return `${base}${sep}${entryName}`;
}

export const FileTransferView: React.FC<FileTransferViewProps> = ({
  devices,
  localDeviceId,
  selectedDeviceId,
  onSelectDevice,
  initialRemoteDir,
  prefs,
  dropHover,
  pendingDropPaths,
  onConsumePendingDrops,
  onToast,
  onPushNotice,
}) => {
  const remoteCandidates = useMemo(
    () => devices.filter((d) => !isMobileOs(d.os_name) && d.device_id !== localDeviceId),
    [devices, localDeviceId]
  );

  const onlineCandidates = useMemo(
    () => remoteCandidates.filter((d) => d.online),
    [remoteCandidates]
  );

  const activeDevice = useMemo(() => {
    const exact = remoteCandidates.find((d) => d.device_id === selectedDeviceId);
    if (exact) return exact;
    return onlineCandidates[0] || remoteCandidates[0] || null;
  }, [remoteCandidates, onlineCandidates, selectedDeviceId]);

  useEffect(() => {
    if (activeDevice && activeDevice.device_id !== selectedDeviceId) {
      onSelectDevice(activeDevice.device_id);
    }
  }, [activeDevice, selectedDeviceId, onSelectDevice]);

  // Local pane state
  const [localDir, setLocalDir] = useState<string>(prefs.downloadDir || "DOWNLOADS");
  const [localInput, setLocalInput] = useState<string>(prefs.downloadDir || "DOWNLOADS");
  const [localEntries, setLocalEntries] = useState<RemoteDirEntry[]>([]);
  const [localLoading, setLocalLoading] = useState(false);

  // Remote pane state
  const [remoteDir, setRemoteDir] = useState<string>(initialRemoteDir || "DESKTOP");
  const [remoteInput, setRemoteInput] = useState<string>(initialRemoteDir || "DESKTOP");
  const [remoteEntries, setRemoteEntries] = useState<RemoteDirEntry[]>([]);
  const [remoteLoading, setRemoteLoading] = useState(false);
  const [remoteError, setRemoteError] = useState<string | null>(null);

  // Transfer queue / history
  const [transfers, setTransfers] = useState<TransferRecord[]>([]);
  const [busyKey, setBusyKey] = useState<string | null>(null);
  const [pickingFiles, setPickingFiles] = useState(false);

  const loadLocalDir = useCallback(
    async (targetPath: string) => {
      setLocalLoading(true);
      try {
        const res = await native.listLocalDir(targetPath);
        setLocalDir(res.path);
        setLocalInput(res.path);
        setLocalEntries(res.entries);
      } catch (e: unknown) {
        onToast(String(e));
      } finally {
        setLocalLoading(false);
      }
    },
    [onToast]
  );

  const loadRemoteDir = useCallback(
    async (deviceId: string, targetPath: string) => {
      setRemoteLoading(true);
      setRemoteError(null);
      setRemoteDir(targetPath);
      setRemoteInput(targetPath);
      try {
        const list = await native.remoteListDir(
          httpToWsUrl(prefs.hubHttp),
          deviceId,
          targetPath,
          undefined,
          buildSafeProxyUrl(prefs.proxy)
        );
        const sorted = [...list].sort((a, b) => {
          if (a.is_dir !== b.is_dir) return a.is_dir ? -1 : 1;
          return a.name.toLowerCase().localeCompare(b.name.toLowerCase());
        });
        setRemoteEntries(sorted);
      } catch (e: unknown) {
        const msg = String(e);
        setRemoteError(msg);
        setRemoteEntries([]);
      } finally {
        setRemoteLoading(false);
      }
    },
    [prefs.hubHttp, prefs.proxy]
  );

  // Initial local load
  useEffect(() => {
    void loadLocalDir(prefs.downloadDir || "DOWNLOADS");
  }, [loadLocalDir, prefs.downloadDir]);

  // Load remote dir whenever target device or initialRemoteDir changes
  const lastRemoteFetchRef = useRef<string>("");
  useEffect(() => {
    if (!activeDevice || !activeDevice.online) {
      setRemoteEntries([]);
      setRemoteError(activeDevice ? "该设备当前离线，上线后可自动浏览与传输文件" : null);
      return;
    }
    const startDir = initialRemoteDir || "DESKTOP";
    const key = `${activeDevice.device_id}::${startDir}`;
    if (lastRemoteFetchRef.current !== key) {
      lastRemoteFetchRef.current = key;
      void loadRemoteDir(activeDevice.device_id, startDir);
    }
  }, [activeDevice, initialRemoteDir, loadRemoteDir]);

  const addRecord = useCallback((rec: TransferRecord) => {
    setTransfers((prev) => [rec, ...prev].slice(0, 12));
  }, []);

  const updateRecord = useCallback((id: string, patch: Partial<TransferRecord>) => {
    setTransfers((prev) => prev.map((r) => (r.id === id ? { ...r, ...patch } : r)));
  }, []);

  // Live progress from the persistent file worker (one QUIC session, throttled ~8 events/s).
  const progressSamples = useRef<Map<string, { t: number; done: number }>>(new Map());
  useEffect(() => {
    let unlisten: (() => void) | undefined;
    let disposed = false;
    void listen<{ tag?: string; done?: number; total?: number }>(
      "file-transfer-progress",
      (ev) => {
        const tag = ev.payload?.tag;
        if (!tag) return;
        const done = Number(ev.payload?.done ?? 0);
        const total = Number(ev.payload?.total ?? 0);
        const now = Date.now();
        const prev = progressSamples.current.get(tag);
        let rateBps: number | undefined;
        if (prev && now > prev.t) {
          rateBps = Math.max(0, ((done - prev.done) * 1000) / (now - prev.t));
        }
        progressSamples.current.set(tag, { t: now, done });
        setTransfers((list) =>
          list.map((r) =>
            r.id === tag
              ? { ...r, done, total, rateBps: rateBps ?? r.rateBps }
              : r
          )
        );
      }
    ).then((fn) => {
      if (disposed) fn();
      else unlisten = fn;
    });
    return () => {
      disposed = true;
      unlisten?.();
    };
  }, []);

  const uploadLocalPaths = useCallback(
    async (paths: string[]) => {
      if (!activeDevice || !activeDevice.online) {
        onToast("请先选择一台在线远端设备");
        return;
      }
      const devName = activeDevice.alias || activeDevice.hostname;
      let anySucceeded = false;

      for (const fullLocal of paths) {
        const rawName = fullLocal.split(/[\\/]/).pop() || "";
        const safeName = sanitizeRemoteFilename(rawName);
        if (!safeName) {
          onToast(`已跳过不安全文件名：${rawName}`);
          continue;
        }
        const remoteDest =
          remoteDir.trim().toUpperCase() === "DRIVES"
            ? safeName
            : joinWinPath(remoteDir, safeName);

        const recId = `up_${Date.now()}_${Math.random().toString(36).slice(2, 6)}`;
        setBusyKey(`up:${fullLocal}`);
        addRecord({
          id: recId,
          direction: "upload",
          fileName: safeName,
          deviceName: devName,
          status: "running",
          detail: `正在上传至 ${remoteDir === "DRIVES" ? "远端默认接收目录" : remoteDir}`,
          time: nowTime(),
        });

        try {
          const msg = await native.remoteUploadFile(
            httpToWsUrl(prefs.hubHttp),
            activeDevice.device_id,
            fullLocal,
            remoteDest,
            undefined,
            buildSafeProxyUrl(prefs.proxy),
            recId
          );
          updateRecord(recId, { status: "done", detail: msg || "上传完成" });
          onToast(`已发送「${safeName}」至 ${devName}`);
          onPushNotice("文件上传完成", `${safeName} → ${devName}`, "success");
          anySucceeded = true;
        } catch (e: unknown) {
          const errMsg = String(e);
          updateRecord(recId, { status: "error", detail: errMsg });
          onToast(`上传失败：${errMsg}`);
        } finally {
          setBusyKey(null);
        }
      }

      if (anySucceeded && remoteDir.trim().toUpperCase() !== "DRIVES") {
        void loadRemoteDir(activeDevice.device_id, remoteDir);
      }
    },
    [
      activeDevice,
      remoteDir,
      prefs.hubHttp,
      prefs.proxy,
      addRecord,
      updateRecord,
      onToast,
      onPushNotice,
      loadRemoteDir,
    ]
  );

  // Process native Tauri drag-and-drop paths passed from App
  useEffect(() => {
    if (pendingDropPaths.length === 0) return;
    const batch = [...pendingDropPaths];
    onConsumePendingDrops();
    void uploadLocalPaths(batch);
  }, [pendingDropPaths, onConsumePendingDrops, uploadLocalPaths]);

  const handleDownloadRemote = async (entry: RemoteDirEntry) => {
    if (!activeDevice || !activeDevice.online) return;
    const safeName = sanitizeRemoteFilename(entry.name);
    if (!safeName) {
      onToast("检测到不安全的远端文件名，已拦截");
      return;
    }
    const remoteFull = joinWinPath(remoteDir, safeName);
    let targetLocalDir = localDir;
    if (!targetLocalDir || targetLocalDir.toUpperCase() === "DRIVES") {
      try {
        const fallback = prefs.downloadDir || (await native.getDefaultDownloadDir());
        targetLocalDir = await native.ensureLocalFolder(fallback);
      } catch (e: unknown) {
        onToast(String(e));
        return;
      }
    }
    const localFull = joinWinPath(targetLocalDir, safeName);
    const devName = activeDevice.alias || activeDevice.hostname;
    const recId = `dl_${Date.now()}_${Math.random().toString(36).slice(2, 6)}`;

    setBusyKey(`dl:${entry.name}`);
    addRecord({
      id: recId,
      direction: "download",
      fileName: safeName,
      deviceName: devName,
      status: "running",
      detail: `正在下载至 ${targetLocalDir}`,
      time: nowTime(),
    });

    try {
      const msg = await native.remoteDownloadFile(
        httpToWsUrl(prefs.hubHttp),
        activeDevice.device_id,
        remoteFull,
        localFull,
        undefined,
        buildSafeProxyUrl(prefs.proxy),
        recId
      );
      updateRecord(recId, { status: "done", detail: msg || `已保存至 ${targetLocalDir}` });
      onToast(`已下载「${safeName}」到本地`);
      onPushNotice("文件下载完成", `${devName} → ${safeName}`, "success");
      if (localDir.toUpperCase() !== "DRIVES") {
        void loadLocalDir(localDir);
      }
    } catch (e: unknown) {
      const errMsg = String(e);
      updateRecord(recId, { status: "error", detail: errMsg });
      onToast(`下载失败：${errMsg}`);
    } finally {
      setBusyKey(null);
    }
  };

  const handlePickAndUpload = async () => {
    if (!activeDevice || !activeDevice.online) {
      onToast("请先选择一台在线远端设备");
      return;
    }
    setPickingFiles(true);
    try {
      const picked = await native.pickLocalFiles();
      if (picked.length > 0) {
        await uploadLocalPaths(picked);
      }
    } catch (e: unknown) {
      onToast(String(e));
    } finally {
      setPickingFiles(false);
    }
  };

  const handleOpenLocal = async () => {
    const folder = localDir && localDir.toUpperCase() !== "DRIVES" ? localDir : prefs.downloadDir;
    if (!folder) return;
    try {
      await native.openLocalFolder(folder);
    } catch (e: unknown) {
      onToast(String(e));
    }
  };

  return (
    <div className="ft-view">
      {/* Header Row */}
      <div className="stage-title-row" style={{ marginBottom: 12 }}>
        <div className="inline-row" style={{ gap: 10 }}>
          <h1>文件传输</h1>
          {activeDevice && (
            <span className={`status-badge ${activeDevice.online ? "online" : ""}`}>
              <AnimatedPulseDot online={activeDevice.online} size={6} />
              {activeDevice.online ? "QUIC 加密直连" : "目标离线"}
            </span>
          )}
        </div>
        <div className="inline-row" style={{ gap: 8 }}>
          <button
            className="btn btn-sm"
            onClick={() => void handleOpenLocal()}
            title="在资源管理器中打开当前本地目录"
          >
            <ExternalLink size={13} /> 打开本地目录
          </button>
          <button
            className="btn btn-sm btn-primary"
            disabled={!activeDevice?.online || pickingFiles || busyKey !== null}
            onClick={() => void handlePickAndUpload()}
          >
            {pickingFiles ? <ArcSpinnerSvg size={13} color="#fff" /> : <Upload size={13} />}
            {pickingFiles ? "选择中..." : "选择文件上传"}
          </button>
        </div>
      </div>

      {/* Target Device Capsule Bar + Native Drag-and-Drop Zone */}
      <div className={`ft-top-bar ${dropHover ? "is-drop-hover" : ""}`}>
        <div className="ft-device-pills">
          <span className="ft-bar-label">目标设备</span>
          {remoteCandidates.length === 0 ? (
            <span className="ft-empty-chip">暂无其他可传输电脑</span>
          ) : (
            <div className="ft-device-scroll">
              {remoteCandidates.map((d) => {
                const selected = activeDevice?.device_id === d.device_id;
                return (
                  <button
                    key={d.device_id}
                    className={`ft-dev-pill ${selected ? "active" : ""} ${d.online ? "" : "offline"}`}
                    onClick={() => {
                      onSelectDevice(d.device_id);
                      if (d.online) {
                        lastRemoteFetchRef.current = `${d.device_id}::${remoteDir}`;
                        void loadRemoteDir(d.device_id, remoteDir);
                      }
                    }}
                  >
                    <OsTileIcon osName={d.os_name} online={d.online} size={18} />
                    <span className="ft-dev-pill-name">{d.alias || d.hostname}</span>
                    <span className={`ft-dot ${d.online ? "online" : ""}`} />
                  </button>
                );
              })}
            </div>
          )}
        </div>

        <div className="ft-drop-hint">
          <Upload size={14} color={dropHover ? "var(--accent)" : "var(--text-tertiary)"} />
          <span>
            {dropHover
              ? `松手立即发送至「${activeDevice?.alias || activeDevice?.hostname || "远端设备"}」`
              : "支持直接将本机文件拖入窗口上传至当前远端目录"}
          </span>
        </div>
      </div>

      {/* Dual-Pane Finder Split Workspace */}
      <div className="ft-split-grid">
        {/* LEFT PANE: LOCAL PC */}
        <section className="ft-pane">
          <div className="ft-pane-head">
            <div className="inline-row" style={{ gap: 7 }}>
              <span className="ft-pane-badge local">
                <HardDrive size={13} />
              </span>
              <span className="ft-pane-title">本机文件</span>
            </div>
            <div className="ft-shortcuts">
              <button
                className="ft-pill-btn"
                title="上一级"
                disabled={localLoading}
                onClick={() => void loadLocalDir(parentPathOf(localDir))}
              >
                <ArrowUp size={12} />
              </button>
              <button
                className="ft-pill-btn"
                disabled={localLoading}
                onClick={() => void loadLocalDir("DOWNLOADS")}
              >
                下载
              </button>
              <button
                className="ft-pill-btn"
                disabled={localLoading}
                onClick={() => void loadLocalDir("DESKTOP")}
              >
                桌面
              </button>
              <button
                className="ft-pill-btn"
                disabled={localLoading}
                onClick={() => void loadLocalDir("DRIVES")}
              >
                盘符
              </button>
              <button
                className="ft-pill-btn"
                title="刷新本机目录"
                disabled={localLoading}
                onClick={() => void loadLocalDir(localDir)}
              >
                <AnimatedRefreshSvg size={12} spinning={localLoading} />
              </button>
            </div>
          </div>

          <div className="ft-path-row">
            <input
              className="ft-path-input mono"
              value={localInput}
              onChange={(e) => setLocalInput(e.target.value)}
              onKeyDown={(e) => {
                if (e.key === "Enter" && !localLoading) {
                  void loadLocalDir(localInput);
                }
              }}
              placeholder="输入本地目录路径"
            />
          </div>

          <div className="ft-list">
            {localLoading ? (
              <div className="ft-pane-state">
                <ArcSpinnerSvg size={18} color="var(--accent)" />
                <span>正在读取本机目录...</span>
              </div>
            ) : localEntries.length === 0 ? (
              <div className="ft-pane-state">
                <FolderOpen size={22} color="var(--text-tertiary)" />
                <span>当前目录为空</span>
              </div>
            ) : (
              localEntries.map((entry) => {
                const isDriveRoot =
                  localDir.toUpperCase() === "DRIVES" && /^[A-Za-z]:\\?$/.test(entry.name);
                const fullPath = isDriveRoot
                  ? entry.name.endsWith("\\")
                    ? entry.name
                    : `${entry.name}\\`
                  : joinWinPath(localDir, entry.name);
                const isUploading = busyKey === `up:${fullPath}`;
                return (
                  <div
                    key={entry.name}
                    className={`ft-row ${entry.is_dir ? "is-dir" : ""}`}
                    onClick={() => {
                      if (entry.is_dir) void loadLocalDir(fullPath);
                    }}
                  >
                    <span className={`ft-entry-icon ${entry.is_dir ? "dir" : "file"}`}>
                      {entry.is_dir ? <Folder size={14} /> : <File size={14} />}
                    </span>
                    <div className="ft-entry-info">
                      <div className="ft-entry-name" title={entry.name}>
                        {entry.name}
                      </div>
                      <div className="ft-entry-sub">
                        {entry.is_dir ? "文件夹" : formatBytes(entry.size)}
                      </div>
                    </div>
                    {!entry.is_dir && (
                      <button
                        className="ft-action-pill upload"
                        disabled={!activeDevice?.online || busyKey !== null}
                        title="上传至当前远端目录"
                        onClick={(e) => {
                          e.stopPropagation();
                          void uploadLocalPaths([fullPath]);
                        }}
                      >
                        {isUploading ? (
                          <ArcSpinnerSvg size={11} color="currentColor" />
                        ) : (
                          <Upload size={11} />
                        )}
                        <span>{isUploading ? "发送中" : "上传"}</span>
                      </button>
                    )}
                  </div>
                );
              })
            )}
          </div>
        </section>

        {/* RIGHT PANE: REMOTE PC */}
        <section className="ft-pane">
          <div className="ft-pane-head">
            <div className="inline-row" style={{ gap: 7, minWidth: 0 }}>
              <span className="ft-pane-badge remote">
                <Monitor size={13} />
              </span>
              <span className="ft-pane-title" title={activeDevice?.alias || activeDevice?.hostname}>
                {activeDevice ? activeDevice.alias || activeDevice.hostname : "远端设备"}
              </span>
            </div>
            <div className="ft-shortcuts">
              <button
                className="ft-pill-btn"
                title="上一级"
                disabled={!activeDevice?.online || remoteLoading}
                onClick={() =>
                  activeDevice && void loadRemoteDir(activeDevice.device_id, parentPathOf(remoteDir))
                }
              >
                <ArrowUp size={12} />
              </button>
              <button
                className="ft-pill-btn"
                disabled={!activeDevice?.online || remoteLoading}
                onClick={() => activeDevice && void loadRemoteDir(activeDevice.device_id, "DESKTOP")}
              >
                桌面
              </button>
              <button
                className="ft-pill-btn"
                disabled={!activeDevice?.online || remoteLoading}
                onClick={() =>
                  activeDevice && void loadRemoteDir(activeDevice.device_id, "DOWNLOADS")
                }
              >
                下载
              </button>
              <button
                className="ft-pill-btn"
                disabled={!activeDevice?.online || remoteLoading}
                onClick={() => activeDevice && void loadRemoteDir(activeDevice.device_id, "DRIVES")}
              >
                盘符
              </button>
              <button
                className="ft-pill-btn"
                title="刷新远端目录"
                disabled={!activeDevice?.online || remoteLoading}
                onClick={() => activeDevice && void loadRemoteDir(activeDevice.device_id, remoteDir)}
              >
                <AnimatedRefreshSvg size={12} spinning={remoteLoading} />
              </button>
            </div>
          </div>

          <div className="ft-path-row">
            <input
              className="ft-path-input mono"
              value={remoteInput}
              disabled={!activeDevice?.online}
              onChange={(e) => setRemoteInput(e.target.value)}
              onKeyDown={(e) => {
                if (e.key === "Enter" && activeDevice?.online && !remoteLoading) {
                  void loadRemoteDir(activeDevice.device_id, remoteInput);
                }
              }}
              placeholder="输入远端路径（如 DESKTOP 或 C:\Users）"
            />
          </div>

          <div className="ft-list">
            {!activeDevice ? (
              <div className="ft-pane-state">
                <Monitor size={22} color="var(--text-tertiary)" />
                <span>暂无其他设备，登录同账号设备后自动显示</span>
              </div>
            ) : !activeDevice.online ? (
              <div className="ft-pane-state">
                <Monitor size={22} color="var(--text-tertiary)" />
                <span>「{activeDevice.alias || activeDevice.hostname}」当前离线</span>
              </div>
            ) : remoteLoading ? (
              <div className="ft-pane-state">
                <ArcSpinnerSvg size={18} color="var(--accent)" />
                <span>正在通过 QUIC 读取远端目录...</span>
              </div>
            ) : remoteError ? (
              <div className="ft-pane-state">
                <span style={{ color: "var(--red)", fontSize: 12.5 }}>{remoteError}</span>
                <button
                  className="btn btn-sm"
                  onClick={() => void loadRemoteDir(activeDevice.device_id, remoteDir)}
                >
                  重试
                </button>
              </div>
            ) : remoteEntries.length === 0 ? (
              <div className="ft-pane-state">
                <FolderOpen size={22} color="var(--text-tertiary)" />
                <span>远端当前目录为空</span>
              </div>
            ) : (
              remoteEntries.map((entry) => {
                const isDriveRoot =
                  remoteDir.trim().toUpperCase() === "DRIVES" &&
                  /^[A-Za-z]:\\?$/.test(entry.name.trim());
                const isDownloading = busyKey === `dl:${entry.name}`;
                return (
                  <div
                    key={entry.name}
                    className={`ft-row ${entry.is_dir ? "is-dir" : ""}`}
                    onClick={() => {
                      if (!entry.is_dir) return;
                      if (isDriveRoot) {
                        const drive = entry.name.trim().endsWith("\\")
                          ? entry.name.trim()
                          : `${entry.name.trim()}\\`;
                        void loadRemoteDir(activeDevice.device_id, drive);
                        return;
                      }
                      const safeName = sanitizeRemoteFilename(entry.name);
                      if (!safeName) {
                        onToast("检测到不安全的远端目录名，已拦截");
                        return;
                      }
                      void loadRemoteDir(activeDevice.device_id, joinWinPath(remoteDir, safeName));
                    }}
                  >
                    <span className={`ft-entry-icon ${entry.is_dir ? "dir" : "file"}`}>
                      {entry.is_dir ? <Folder size={14} /> : <File size={14} />}
                    </span>
                    <div className="ft-entry-info">
                      <div className="ft-entry-name" title={entry.name}>
                        {entry.name}
                      </div>
                      <div className="ft-entry-sub">
                        {entry.is_dir ? "文件夹" : formatBytes(entry.size)}
                      </div>
                    </div>
                    {!entry.is_dir && (
                      <button
                        className="ft-action-pill download"
                        disabled={busyKey !== null}
                        title="下载至当前本机目录"
                        onClick={(e) => {
                          e.stopPropagation();
                          void handleDownloadRemote(entry);
                        }}
                      >
                        {isDownloading ? (
                          <ArcSpinnerSvg size={11} color="currentColor" />
                        ) : (
                          <Download size={11} />
                        )}
                        <span>{isDownloading ? "下载中" : "下载"}</span>
                      </button>
                    )}
                  </div>
                );
              })
            )}
          </div>
        </section>
      </div>

      {/* Bottom Transfer Activity Log Strip */}
      {transfers.length > 0 && (
        <div className="ft-activity-bar panel-anim">
          <div className="ft-activity-head">
            <span className="ft-bar-label">最近传输记录 ({transfers.length})</span>
            <button className="ft-clear-btn" onClick={() => setTransfers([])}>
              <X size={12} /> 清空
            </button>
          </div>
          <div className="ft-activity-list">
            {transfers.slice(0, 3).map((rec) => (
              <div key={rec.id} className="ft-activity-row">
                <span className={`ft-dir-tag ${rec.direction}`}>
                  {rec.direction === "upload" ? <Upload size={11} /> : <Download size={11} />}
                </span>
                <span className="ft-act-name" title={rec.fileName}>
                  {rec.fileName}
                </span>
                <span className="ft-act-detail" title={rec.detail}>
                  {rec.status === "running" && rec.total
                    ? `${formatBytes(rec.done ?? 0)} / ${formatBytes(rec.total)} (${Math.min(
                        100,
                        Math.floor(((rec.done ?? 0) * 100) / rec.total)
                      )}%)${rec.rateBps ? ` · ${formatBytes(rec.rateBps)}/s` : ""}`
                    : rec.detail}
                </span>
                <span className={`ft-act-status ${rec.status}`}>
                  {rec.status === "running" ? (
                    <ArcSpinnerSvg size={11} color="var(--accent)" />
                  ) : rec.status === "done" ? (
                    <AnimatedCheckSvg size={12} color="var(--green)" />
                  ) : (
                    "失败"
                  )}
                </span>
              </div>
            ))}
          </div>
        </div>
      )}
    </div>
  );
};
