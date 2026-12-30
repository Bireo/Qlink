import React, { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { listen } from "@tauri-apps/api/event";
import {
  AccountDevice,
  httpToWsUrl,
  mobileDelete,
  mobileListDir,
  mobileMkdir,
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
  Plus,
  Smartphone,
  Trash2,
  Upload,
  X,
} from "./AnimatedIcons";
import { OsTileIcon } from "./DesktopOverlays";
import { DirectoryRequestEpoch } from "../utils/directoryRequestEpoch";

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
  authToken: string;
  selectedDeviceId: string;
  onSelectDevice: (deviceId: string) => void;
  initialRemoteDir?: string;
  prefs: Prefs;
  dropHover: boolean;
  pendingDrop: { targetId: string; paths: string[] } | null;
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

function parentMobilePathOf(raw: string): string {
  const trimmed = raw.trim().replace(/\/+$/, "");
  if (!trimmed || trimmed === "/") return "";
  const lastSep = trimmed.lastIndexOf("/");
  if (lastSep <= 0) return "";
  return trimmed.slice(0, lastSep);
}

function joinMobilePath(baseDir: string, entryName: string): string {
  const cleanName = entryName.replace(/^\/+/, "");
  const base = baseDir.trim().replace(/\/+$/, "");
  if (!base) return cleanName;
  if (base === "/") return `/${cleanName}`;
  return `${base}/${cleanName}`;
}

export const FileTransferView: React.FC<FileTransferViewProps> = ({
  devices,
  localDeviceId,
  authToken,
  selectedDeviceId,
  onSelectDevice,
  initialRemoteDir,
  prefs,
  dropHover,
  pendingDrop,
  onConsumePendingDrops,
  onToast,
  onPushNotice,
}) => {
  const remoteCandidates = useMemo(
    () => devices.filter((d) => d.device_id !== localDeviceId),
    [devices, localDeviceId]
  );

  const onlineCandidates = useMemo(
    () => remoteCandidates.filter((d) => d.online),
    [remoteCandidates]
  );

  const activeDevice = useMemo(() => {
    if (selectedDeviceId) {
      return remoteCandidates.find((d) => d.device_id === selectedDeviceId) ?? null;
    }
    return onlineCandidates[0] || remoteCandidates[0] || null;
  }, [remoteCandidates, onlineCandidates, selectedDeviceId]);

  const activeIsMobile = Boolean(activeDevice && isMobileOs(activeDevice.os_name));
  const activeId = activeDevice?.device_id ?? "";
  const activeOnline = Boolean(activeDevice?.online);
  const safeProxyUrl = buildSafeProxyUrl(prefs.proxy);
  const authScope = useRef({ token: authToken, hub: prefs.hubHttp });
  useLayoutEffect(() => {
    authScope.current = { token: authToken, hub: prefs.hubHttp };
  }, [authToken, prefs.hubHttp]);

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
  const [remoteDir, setRemoteDir] = useState<string>(
    initialRemoteDir ?? (activeIsMobile ? "" : "DESKTOP")
  );
  const [remoteInput, setRemoteInput] = useState<string>(
    initialRemoteDir ?? (activeIsMobile ? "" : "DESKTOP")
  );
  const [remoteEntries, setRemoteEntries] = useState<RemoteDirEntry[]>([]);
  const [remoteLoading, setRemoteLoading] = useState(false);
  const [remoteReady, setRemoteReady] = useState(false);
  const remoteRequests = useRef(new DirectoryRequestEpoch());
  const remoteReadyEpoch = useRef<number | null>(null);
  const remoteErrorEpoch = useRef<number | null>(null);
  const hasCurrentListing = useCallback(() => {
    const ready = remoteReadyEpoch.current;
    return ready !== null && remoteRequests.current.isCurrent(ready);
  }, []);
  const localRequests = useRef(new DirectoryRequestEpoch());
  const [remoteError, setRemoteError] = useState<string | null>(null);
  const [remotePermissionNeeded, setRemotePermissionNeeded] = useState(false);
  const [mkdirOpen, setMkdirOpen] = useState(false);
  const [mkdirName, setMkdirName] = useState("");
  const [mkdirBusy, setMkdirBusy] = useState(false);
  const [confirmDeleteName, setConfirmDeleteName] = useState<string | null>(null);

  // Target device horizontal scroll (mouse wheel + click-and-drag)
  const deviceScrollRef = useRef<HTMLDivElement | null>(null);
  const [isDraggingDevices, setIsDraggingDevices] = useState(false);
  const deviceDragRef = useRef<{
    active: boolean;
    startX: number;
    startScrollLeft: number;
    moved: boolean;
  }>({ active: false, startX: 0, startScrollLeft: 0, moved: false });
  const suppressDeviceClickRef = useRef(false);

  // Transfer queue / history
  const [transfers, setTransfers] = useState<TransferRecord[]>([]);
  const [busyKey, setBusyKey] = useState<string | null>(null);
  const [pickingFiles, setPickingFiles] = useState(false);

  const loadLocalDir = useCallback(
    async (targetPath: string) => {
      const request = localRequests.current.begin();
      setLocalLoading(true);
      try {
        const res = await native.listLocalDir(targetPath);
        if (!localRequests.current.isCurrent(request)) return;
        setLocalDir(res.path);
        setLocalInput(res.path);
        setLocalEntries(res.entries);
      } catch (e: unknown) {
        if (localRequests.current.isCurrent(request)) onToast(String(e));
      } finally {
        if (localRequests.current.isCurrent(request)) setLocalLoading(false);
      }
    },
    [onToast]
  );

  const loadRemoteDir = useCallback(
    async (deviceId: string, targetPath: string, isMobile: boolean) => {
      const request = remoteRequests.current.begin();
      remoteReadyEpoch.current = null;
      remoteErrorEpoch.current = null;
      setRemoteLoading(true);
      setRemoteReady(false);
      setRemoteEntries([]);
      setRemotePermissionNeeded(false);
      setRemoteError(null);
      setConfirmDeleteName(null);
      setRemoteDir(targetPath);
      setRemoteInput(targetPath);
      try {
        if (isMobile) {
          if (!authToken) {
            throw new Error("登录态已失效，请重新登录");
          }
          const res = await mobileListDir(prefs.hubHttp, authToken, deviceId, targetPath);
          if (!remoteRequests.current.isCurrent(request)) return;
          const resolvedPath = typeof res.path === "string" ? res.path : targetPath;
          setRemoteDir(resolvedPath);
          setRemoteInput(resolvedPath);
          setRemotePermissionNeeded(Boolean(res.permission_needed));
          const sorted = [...(res.entries || [])].sort((a, b) => {
            if (a.is_dir !== b.is_dir) return a.is_dir ? -1 : 1;
            return a.name.toLowerCase().localeCompare(b.name.toLowerCase());
          });
          setRemoteEntries(sorted);
        } else {
          setRemotePermissionNeeded(false);
          const list = await native.remoteListDir(
            httpToWsUrl(prefs.hubHttp),
            deviceId,
            targetPath,
            undefined,
            safeProxyUrl
          );
          if (!remoteRequests.current.isCurrent(request)) return;
          const sorted = [...list].sort((a, b) => {
            if (a.is_dir !== b.is_dir) return a.is_dir ? -1 : 1;
            return a.name.toLowerCase().localeCompare(b.name.toLowerCase());
          });
          setRemoteEntries(sorted);
        }
        remoteReadyEpoch.current = request;
        setRemoteReady(true);
      } catch (e: unknown) {
        if (!remoteRequests.current.isCurrent(request)) return;
        const msg = e instanceof Error ? e.message : String(e);
        remoteErrorEpoch.current = request;
        setRemoteError(msg);
        setRemoteEntries([]);
        setRemotePermissionNeeded(false);
      } finally {
        if (remoteRequests.current.isCurrent(request)) setRemoteLoading(false);
      }
    },
    [authToken, prefs.hubHttp, safeProxyUrl]
  );

  // Initial local load
  useEffect(() => {
    void loadLocalDir(prefs.downloadDir || "DOWNLOADS");
    return () => localRequests.current.invalidate();
  }, [loadLocalDir, prefs.downloadDir]);

  // Convert vertical mouse wheel into horizontal scroll for target device pill strip
  useEffect(() => {
    const el = deviceScrollRef.current;
    if (!el) return;
    const onWheel = (e: WheelEvent) => {
      if (el.scrollWidth <= el.clientWidth + 1 || e.ctrlKey) return;
      const delta = Math.abs(e.deltaY) >= Math.abs(e.deltaX) ? e.deltaY : e.deltaX;
      if (delta === 0) return;
      e.preventDefault();
      el.scrollLeft += delta;
    };
    el.addEventListener("wheel", onWheel, { passive: false });
    return () => el.removeEventListener("wheel", onWheel);
  }, [remoteCandidates.length]);

  useEffect(() => {
    const onMouseMove = (e: MouseEvent) => {
      const drag = deviceDragRef.current;
      const el = deviceScrollRef.current;
      if (!drag.active || !el) return;
      const dx = e.clientX - drag.startX;
      if (!drag.moved && Math.abs(dx) > 4) {
        drag.moved = true;
        setIsDraggingDevices(true);
      }
      if (drag.moved) {
        el.scrollLeft = drag.startScrollLeft - dx;
      }
    };
    const onMouseUp = () => {
      const drag = deviceDragRef.current;
      if (!drag.active) return;
      const didMove = drag.moved;
      drag.active = false;
      drag.moved = false;
      setIsDraggingDevices(false);
      if (didMove) {
        suppressDeviceClickRef.current = true;
        window.setTimeout(() => {
          suppressDeviceClickRef.current = false;
        }, 0);
      }
    };
    window.addEventListener("mousemove", onMouseMove);
    window.addEventListener("mouseup", onMouseUp);
    window.addEventListener("blur", onMouseUp);
    return () => {
      window.removeEventListener("mousemove", onMouseMove);
      window.removeEventListener("mouseup", onMouseUp);
      window.removeEventListener("blur", onMouseUp);
    };
  }, []);

  // Layout-phase invalidation prevents old rows becoming clickable for a new device.
  // Stable device identity avoids repeated resets on directory heartbeat refreshes.
  useLayoutEffect(() => {
    remoteRequests.current.invalidate();
    remoteReadyEpoch.current = null;
    remoteErrorEpoch.current = null;
    setRemoteReady(false);
    setMkdirOpen(false);
    setMkdirName("");
    setConfirmDeleteName(null);
    if (!activeId || !activeOnline) {
      setRemoteEntries([]);
      setRemoteLoading(false);
      setRemotePermissionNeeded(false);
      setRemoteError(activeId ? "该设备当前离线，上线后可自动浏览与传输文件" : null);
    } else {
      const startDir = activeIsMobile ? (initialRemoteDir ?? "") : (initialRemoteDir || "DESKTOP");
      void loadRemoteDir(activeId, startDir, activeIsMobile);
    }
    return () => {
      remoteRequests.current.invalidate();
      remoteReadyEpoch.current = null;
      remoteErrorEpoch.current = null;
    };
  }, [activeId, activeOnline, activeIsMobile, initialRemoteDir, loadRemoteDir]);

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
      if (activeIsMobile && !authToken) {
        onToast("登录态已失效，请重新登录");
        return;
      }
      if (!remoteReady || remoteLoading || !hasCurrentListing()) {
        onToast("请先完成远端目录读取");
        return;
      }
      const listingEpoch = remoteRequests.current.current();
      const devName = activeDevice.alias || activeDevice.hostname;
      let anySucceeded = false;

      for (const fullLocal of paths) {
        if (authScope.current.token !== authToken || authScope.current.hub !== prefs.hubHttp) {
          onToast("账号或连接服务已变更，剩余文件未发送");
          break;
        }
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
          detail: activeIsMobile
            ? `正在上传至 ${remoteDir || "手机根目录"}`
            : `正在上传至 ${remoteDir === "DRIVES" ? "远端默认接收目录" : remoteDir}`,
          time: nowTime(),
        });

        try {
          if (activeIsMobile) {
            const bytes = await native.mobileUploadFile(
              prefs.hubHttp,
              authToken,
              activeDevice.device_id,
              remoteDir,
              fullLocal,
              recId
            );
            updateRecord(recId, {
              status: "done",
              detail: `上传完成 (${formatBytes(bytes)})`,
            });
          } else {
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
          }
          onToast(`已发送「${safeName}」至 ${devName}`);
          onPushNotice("文件上传完成", `${safeName} → ${devName}`, "success");
          anySucceeded = true;
        } catch (e: unknown) {
          const errMsg = e instanceof Error ? e.message : String(e);
          updateRecord(recId, { status: "error", detail: errMsg });
          onToast(`上传失败：${errMsg}`);
        } finally {
          setBusyKey(null);
        }
      }

      if (anySucceeded && remoteRequests.current.isCurrent(listingEpoch) &&
          (activeIsMobile || remoteDir.trim().toUpperCase() !== "DRIVES")) {
        void loadRemoteDir(activeDevice.device_id, remoteDir, activeIsMobile);
      }
    },
    [
      activeDevice,
      activeIsMobile,
      authToken,
      remoteDir,
      remoteReady,
      remoteLoading,
      hasCurrentListing,
      prefs.hubHttp,
      prefs.proxy,
      addRecord,
      updateRecord,
      onToast,
      onPushNotice,
      loadRemoteDir,
    ]
  );

  // A deferred drop belongs to the exact intended device; never retarget it.
  const handledDrop = useRef<typeof pendingDrop>(null);
  useEffect(() => {
    if (!pendingDrop || handledDrop.current === pendingDrop) return;
    const errorEpoch = remoteErrorEpoch.current;
    const currentFailure = errorEpoch !== null && remoteRequests.current.isCurrent(errorEpoch);
    if (pendingDrop.targetId !== activeId || !activeOnline || currentFailure) {
      handledDrop.current = pendingDrop;
      onConsumePendingDrops();
      onToast("目标或目录已变更，请重新拖入文件");
      return;
    }
    if (!remoteReady || remoteLoading || !hasCurrentListing() || busyKey !== null) return;
    handledDrop.current = pendingDrop;
    onConsumePendingDrops();
    void uploadLocalPaths(pendingDrop.paths);
  }, [pendingDrop, activeId, activeOnline, remoteError, remoteReady, remoteLoading,
      busyKey, hasCurrentListing, onConsumePendingDrops, onToast, uploadLocalPaths]);

  const handleDownloadRemote = async (entry: RemoteDirEntry) => {
    if (!activeDevice || !activeDevice.online || !remoteReady || remoteLoading || !hasCurrentListing()) return;
    if (activeIsMobile && !authToken) {
      onToast("登录态已失效，请重新登录");
      return;
    }
    const safeName = sanitizeRemoteFilename(entry.name);
    if (!safeName) {
      onToast("检测到不安全的远端文件名，已拦截");
      return;
    }
    const remoteFull = activeIsMobile
      ? joinMobilePath(remoteDir, safeName)
      : joinWinPath(remoteDir, safeName);
    const localEpoch = localRequests.current.current();
    const listingEpoch = remoteRequests.current.current();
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
    if (!remoteRequests.current.isCurrent(listingEpoch)) return;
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
      if (activeIsMobile) {
        const bytes = await native.mobileDownloadFile(
          prefs.hubHttp,
          authToken,
          activeDevice.device_id,
          remoteFull,
          localFull,
          recId
        );
        updateRecord(recId, {
          status: "done",
          detail: `已保存至 ${targetLocalDir} (${formatBytes(bytes)})`,
        });
      } else {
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
      }
      onToast(`已下载「${safeName}」到本地`);
      onPushNotice("文件下载完成", `${devName} → ${safeName}`, "success");
      if (localRequests.current.isCurrent(localEpoch) && localDir.toUpperCase() !== "DRIVES") {
        void loadLocalDir(localDir);
      }
    } catch (e: unknown) {
      const errMsg = e instanceof Error ? e.message : String(e);
      updateRecord(recId, { status: "error", detail: errMsg });
      onToast(`下载失败：${errMsg}`);
    } finally {
      setBusyKey(null);
    }
  };

  const handleMobileMkdir = async () => {
    if (!activeDevice || !activeDevice.online || !activeIsMobile || !remoteReady || remoteLoading || !hasCurrentListing()) return;
    const listingEpoch = remoteRequests.current.current();
    if (!authToken) {
      onToast("登录态已失效，请重新登录");
      return;
    }
    const safeName = sanitizeRemoteFilename(mkdirName.trim());
    if (!safeName) {
      onToast("请输入合法的文件夹名称");
      return;
    }
    setMkdirBusy(true);
    try {
      await mobileMkdir(
        prefs.hubHttp,
        authToken,
        activeDevice.device_id,
        joinMobilePath(remoteDir, safeName)
      );
      onToast(`已新建文件夹「${safeName}」`);
      if (remoteRequests.current.isCurrent(listingEpoch)) {
        setMkdirName("");
        setMkdirOpen(false);
        void loadRemoteDir(activeDevice.device_id, remoteDir, true);
      }
    } catch (e: unknown) {
      onToast(`新建文件夹失败：${e instanceof Error ? e.message : String(e)}`);
    } finally {
      setMkdirBusy(false);
    }
  };

  const handleMobileDelete = async (entry: RemoteDirEntry) => {
    if (!activeDevice || !activeDevice.online || !activeIsMobile || !remoteReady || remoteLoading || !hasCurrentListing()) return;
    const listingEpoch = remoteRequests.current.current();
    if (!authToken) {
      onToast("登录态已失效，请重新登录");
      return;
    }
    const safeName = sanitizeRemoteFilename(entry.name);
    if (!safeName) {
      onToast("检测到不安全的远端名称，已拦截");
      return;
    }
    setBusyKey(`del:${entry.name}`);
    try {
      await mobileDelete(
        prefs.hubHttp,
        authToken,
        activeDevice.device_id,
        joinMobilePath(remoteDir, safeName)
      );
      onToast(`已删除「${safeName}」`);
      if (remoteRequests.current.isCurrent(listingEpoch)) {
        setConfirmDeleteName(null);
        void loadRemoteDir(activeDevice.device_id, remoteDir, true);
      }
    } catch (e: unknown) {
      onToast(`删除失败：${e instanceof Error ? e.message : String(e)}`);
    } finally {
      setBusyKey(null);
    }
  };

  const handlePickAndUpload = async () => {
    if (!activeDevice || !activeDevice.online) {
      onToast("请先选择一台在线远端设备");
      return;
    }
    if (!remoteReady || remoteLoading || !hasCurrentListing()) {
      onToast("请先完成远端目录读取");
      return;
    }
    const listingEpoch = remoteRequests.current.current();
    setPickingFiles(true);
    try {
      const picked = await native.pickLocalFiles();
      if (picked.length > 0) {
        if (!remoteRequests.current.isCurrent(listingEpoch)) {
          onToast("目标或目录已变更，请重新选择文件");
          return;
        }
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
              {activeDevice.online ? "在线" : "目标离线"}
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
            disabled={!activeDevice?.online || !remoteReady || remoteLoading || pickingFiles || busyKey !== null}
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
            <span className="ft-empty-chip">暂无其他可传输设备</span>
          ) : (
            <div
              ref={deviceScrollRef}
              className={`ft-device-scroll ${isDraggingDevices ? "is-dragging" : ""}`}
              onMouseDown={(e) => {
                if (e.button !== 0 || !deviceScrollRef.current) return;
                deviceDragRef.current = {
                  active: true,
                  startX: e.clientX,
                  startScrollLeft: deviceScrollRef.current.scrollLeft,
                  moved: false,
                };
              }}
              onClickCapture={(e) => {
                if (suppressDeviceClickRef.current) {
                  suppressDeviceClickRef.current = false;
                  e.preventDefault();
                  e.stopPropagation();
                }
              }}
              onDragStart={(e) => e.preventDefault()}
            >
              {remoteCandidates.map((d) => {
                const selected = activeDevice?.device_id === d.device_id;
                const dIsMobile = isMobileOs(d.os_name);
                return (
                  <button
                    key={d.device_id}
                    className={`ft-dev-pill ${selected ? "active" : ""} ${d.online ? "" : "offline"}`}
                    onClick={() => {
                      const nextDir = dIsMobile ? "" : "DESKTOP";
                      onSelectDevice(d.device_id);
                      if (d.online && selected) {
                        void loadRemoteDir(d.device_id, nextDir, dIsMobile);
                      }
                    }}
                  >
                    <OsTileIcon osName={d.os_name} online={d.online} size={18} />
                    <span className="ft-dev-pill-name">{d.alias || d.hostname}</span>
                    <span className="ft-dev-type-tag">{dIsMobile ? "手机" : "电脑"}</span>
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
              ? `松手上传至「${activeDevice?.alias || activeDevice?.hostname || "远端设备"}」`
              : "拖拽文件到此即可上传"}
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

        {/* RIGHT PANE: REMOTE DEVICE (PC OR MOBILE) */}
        <section className="ft-pane">
          <div className="ft-pane-head">
            <div className="inline-row" style={{ gap: 7, minWidth: 0 }}>
              <span className="ft-pane-badge remote">
                {activeIsMobile ? <Smartphone size={13} /> : <Monitor size={13} />}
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
                  activeDevice &&
                  void loadRemoteDir(
                    activeDevice.device_id,
                    activeIsMobile ? parentMobilePathOf(remoteDir) : parentPathOf(remoteDir),
                    activeIsMobile
                  )
                }
              >
                <ArrowUp size={12} />
              </button>
              {activeIsMobile ? (
                <>
                  <button
                    className="ft-pill-btn"
                    disabled={!activeDevice?.online || remoteLoading}
                    onClick={() =>
                      activeDevice && void loadRemoteDir(activeDevice.device_id, "", true)
                    }
                  >
                    根目录
                  </button>
                  <button
                    className="ft-pill-btn"
                    title="在当前手机目录新建文件夹"
                    disabled={!activeDevice?.online || remoteLoading}
                    onClick={() => setMkdirOpen((v) => !v)}
                  >
                    <Plus size={12} />
                  </button>
                </>
              ) : (
                <>
                  <button
                    className="ft-pill-btn"
                    disabled={!activeDevice?.online || remoteLoading}
                    onClick={() =>
                      activeDevice && void loadRemoteDir(activeDevice.device_id, "DESKTOP", false)
                    }
                  >
                    桌面
                  </button>
                  <button
                    className="ft-pill-btn"
                    disabled={!activeDevice?.online || remoteLoading}
                    onClick={() =>
                      activeDevice && void loadRemoteDir(activeDevice.device_id, "DOWNLOADS", false)
                    }
                  >
                    下载
                  </button>
                  <button
                    className="ft-pill-btn"
                    disabled={!activeDevice?.online || remoteLoading}
                    onClick={() =>
                      activeDevice && void loadRemoteDir(activeDevice.device_id, "DRIVES", false)
                    }
                  >
                    盘符
                  </button>
                </>
              )}
              <button
                className="ft-pill-btn"
                title="刷新远端目录"
                disabled={!activeDevice?.online || remoteLoading}
                onClick={() =>
                  activeDevice &&
                  void loadRemoteDir(activeDevice.device_id, remoteDir, activeIsMobile)
                }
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
                  void loadRemoteDir(activeDevice.device_id, remoteInput, activeIsMobile);
                }
              }}
              placeholder={
                activeIsMobile
                  ? "输入手机目录路径（留空为根目录）"
                  : "输入远端路径（如 DESKTOP 或 C:\\Users）"
              }
            />
          </div>

          {activeIsMobile && remotePermissionNeeded && (
            <div className="ft-perm-banner">
              请在手机端授予「全部文件访问权限」，当前显示 Qlink 接收目录
            </div>
          )}

          {activeIsMobile && mkdirOpen && activeDevice?.online && (
            <div className="ft-mkdir-bar">
              <input
                className="ft-path-input"
                value={mkdirName}
                disabled={mkdirBusy}
                onChange={(e) => setMkdirName(e.target.value)}
                onKeyDown={(e) => {
                  if (e.key === "Enter" && !mkdirBusy) {
                    void handleMobileMkdir();
                  } else if (e.key === "Escape") {
                    setMkdirOpen(false);
                  }
                }}
                placeholder="输入新建文件夹名称"
                autoFocus
              />
              <button
                className="btn btn-sm btn-primary"
                disabled={mkdirBusy || !mkdirName.trim()}
                onClick={() => void handleMobileMkdir()}
              >
                {mkdirBusy ? "创建中..." : "创建"}
              </button>
              <button
                className="btn btn-sm"
                disabled={mkdirBusy}
                onClick={() => {
                  setMkdirOpen(false);
                  setMkdirName("");
                }}
              >
                取消
              </button>
            </div>
          )}

          <div className="ft-list">
            {!activeDevice ? (
              <div className="ft-pane-state">
                <Monitor size={22} color="var(--text-tertiary)" />
                <span>暂无其他设备，登录同账号设备后自动显示</span>
              </div>
            ) : !activeDevice.online ? (
              <div className="ft-pane-state">
                {activeIsMobile ? (
                  <Smartphone size={22} color="var(--text-tertiary)" />
                ) : (
                  <Monitor size={22} color="var(--text-tertiary)" />
                )}
                <span>「{activeDevice.alias || activeDevice.hostname}」当前离线</span>
              </div>
            ) : remoteLoading || (!remoteReady && !remoteError) ? (
              <div className="ft-pane-state">
                <ArcSpinnerSvg size={18} color="var(--accent)" />
                <span>正在读取远端目录...</span>
              </div>
            ) : remoteError ? (
              <div className="ft-pane-state">
                <span style={{ color: "var(--red)", fontSize: 12.5 }}>{remoteError}</span>
                <button
                  className="btn btn-sm"
                  onClick={() =>
                    void loadRemoteDir(activeDevice.device_id, remoteDir, activeIsMobile)
                  }
                >
                  重试
                </button>
              </div>
            ) : remoteEntries.length === 0 ? (
              <div className="ft-pane-state">
                <FolderOpen size={22} color="var(--text-tertiary)" />
                <span>{remotePermissionNeeded ? "Qlink 接收目录为空" : "远端当前目录为空"}</span>
              </div>
            ) : (
              remoteEntries.map((entry) => {
                const isDriveRoot =
                  !activeIsMobile &&
                  remoteDir.trim().toUpperCase() === "DRIVES" &&
                  /^[A-Za-z]:\\?$/.test(entry.name.trim());
                const isDownloading = busyKey === `dl:${entry.name}`;
                const isDeleting = busyKey === `del:${entry.name}`;
                const confirmingDel = confirmDeleteName === entry.name;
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
                        void loadRemoteDir(activeDevice.device_id, drive, false);
                        return;
                      }
                      const safeName = sanitizeRemoteFilename(entry.name);
                      if (!safeName) {
                        onToast("检测到不安全的远端目录名，已拦截");
                        return;
                      }
                      const nextPath = activeIsMobile
                        ? joinMobilePath(remoteDir, safeName)
                        : joinWinPath(remoteDir, safeName);
                      void loadRemoteDir(activeDevice.device_id, nextPath, activeIsMobile);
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
                    <div
                      className="inline-row"
                      style={{ gap: 5, flexShrink: 0 }}
                      onClick={(e) => e.stopPropagation()}
                    >
                      {!entry.is_dir && !confirmingDel && (
                        <button
                          className="ft-action-pill download"
                          disabled={busyKey !== null}
                          title="下载至当前本机目录"
                          onClick={() => void handleDownloadRemote(entry)}
                        >
                          {isDownloading ? (
                            <ArcSpinnerSvg size={11} color="currentColor" />
                          ) : (
                            <Download size={11} />
                          )}
                          <span>{isDownloading ? "下载中" : "下载"}</span>
                        </button>
                      )}
                      {activeIsMobile && (
                        confirmingDel ? (
                          <>
                            <button
                              className="ft-action-pill danger"
                              disabled={busyKey !== null}
                              onClick={() => void handleMobileDelete(entry)}
                            >
                              {isDeleting ? "删除中" : "确认删"}
                            </button>
                            <button
                              className="ft-pill-btn"
                              disabled={busyKey !== null}
                              onClick={() => setConfirmDeleteName(null)}
                            >
                              取消
                            </button>
                          </>
                        ) : (
                          <button
                            className="ft-pill-btn"
                            disabled={busyKey !== null}
                            title={`删除「${entry.name}」`}
                            onClick={() => setConfirmDeleteName(entry.name)}
                          >
                            <Trash2 size={11} />
                          </button>
                        )
                      )}
                    </div>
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
