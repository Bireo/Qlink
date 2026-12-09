import React, { useEffect, useState } from "react";
import {
  Check,
  ChevronRight,
  Copy,
  Eye,
  EyeOff,
  FolderOpen,
  Gamepad2,
  Info,
  Laptop,
  Lock,
  Monitor,
  Network,
  Pencil,
  Play,
  Plus,
  Power,
  SlidersHorizontal,
  Smartphone,
  Sparkles,
  Star,
  Terminal,
  Trash2,
  VolumeX,
  Wifi,
  X,
} from "./AnimatedIcons";
import {
  AccountDevice,
  AccountUser,
  formatShortId,
  InstalledDesktopApp,
  isAdminUser,
  native,
  SystemProfile,
  UpdateManifest,
} from "../api/hub";
import { QuickLaunchItem, SavedPartnerFavorite } from "../types/desktop";
import {
  normalizeAndValidateDeviceId,
  validateForwardSpec,
  validateMacAddress,
  verifyClientPin,
} from "../utils/security";
import { AnimatedStarSvg, QlinkBrandSvg } from "./AnimatedIcons";

/* ==================== OS Branded Badge Icons (matching Screenshot 1) ==================== */
export const OsTileIcon: React.FC<{ osName: string; online?: boolean; size?: number }> = ({
  osName,
  online = true,
  size = 36,
}) => {
  const lower = (osName || "").toLowerCase();
  const isIos = lower.includes("ios") || lower.includes("ipad") || lower.includes("iphone");
  const isAndroid = lower.includes("android");
  const isMac = lower.includes("mac") || lower.includes("darwin");

  const iconSize = Math.round(size * 0.48);

  return (
    <div
      className={`os-tile-icon ${online ? "online" : "offline"}`}
      style={{ width: size, height: size }}
    >
      {isIos ? (
        <Smartphone size={iconSize} strokeWidth={2} />
      ) : isAndroid ? (
        <Smartphone size={iconSize} strokeWidth={2} />
      ) : isMac ? (
        <Laptop size={iconSize} strokeWidth={2} />
      ) : (
        /* Crisp 4-pane Windows grid icon */
        <svg width={iconSize} height={iconSize} viewBox="0 0 18 18" fill="currentColor">
          <rect x="1.5" y="1.5" width="6.7" height="6.7" rx="1.2" />
          <rect x="9.8" y="1.5" width="6.7" height="6.7" rx="1.2" />
          <rect x="1.5" y="9.8" width="6.7" height="6.7" rx="1.2" />
          <rect x="9.8" y="9.8" width="6.7" height="6.7" rx="1.2" />
        </svg>
      )}
    </div>
  );
};

/* ==================== Empty Favorites Star-Box SVG (Screenshot 4) ==================== */
export const EmptyFavoritesIllustration: React.FC = () => (
  <svg width="96" height="86" viewBox="0 0 96 86" fill="none" aria-hidden="true">
    <path d="M18 32L48 22L78 32V68C78 71.3 75.3 74 72 74H24C20.7 74 18 71.3 18 68V32Z" fill="var(--accent-soft-solid, #cbe4ff)" />
    <path d="M18 32L27 16L62 12L52 26L18 32Z" fill="#b7d9ff" />
    <path d="M78 32L86 43L78 46V32Z" fill="#a2ceff" />
    <path d="M18 32H78V68C78 71.3 75.3 74 72 74H24C20.7 74 18 71.3 18 68V32Z" fill="#c2e0ff" />
    <path
      d="M48 42.5L50.8 48.2L57 49.1L52.5 53.5L53.6 59.7L48 56.8L42.4 59.7L43.5 53.5L39 49.1L45.2 48.2L48 42.5Z"
      fill="#ffffff"
    />
  </svg>
);

/* ==================== Client PIN Lock Overlay ==================== */
export const ClientLockScreen: React.FC<{
  pinHash: string;
  resolvedTheme: "light" | "dark";
  onUnlocked: () => void;
}> = ({ pinHash, resolvedTheme, onUnlocked }) => {
  const [pin, setPin] = useState("");
  const [error, setError] = useState<string | null>(null);
  const [failedCount, setFailedCount] = useState(0);
  const [lockoutSec, setLockoutSec] = useState(0);
  const [checking, setChecking] = useState(false);

  useEffect(() => {
    if (lockoutSec <= 0) return;
    const t = setTimeout(() => setLockoutSec((s) => Math.max(0, s - 1)), 1000);
    return () => clearTimeout(t);
  }, [lockoutSec]);

  const handleUnlock = async (e: React.FormEvent) => {
    e.preventDefault();
    if (lockoutSec > 0 || !pin.trim() || checking) return;
    setChecking(true);
    setError(null);
    try {
      const ok = await verifyClientPin(pin.trim(), pinHash);
      if (ok) {
        setPin("");
        setFailedCount(0);
        onUnlocked();
      } else {
        const nextFails = failedCount + 1;
        setFailedCount(nextFails);
        setPin("");
        if (nextFails >= 5) {
          const wait = Math.min(120, 30 * Math.pow(2, Math.floor((nextFails - 5) / 3)));
          setLockoutSec(wait);
          setError(`连续输入错误 ${nextFails} 次，请 ${wait} 秒后再试`);
        } else {
          setError(`解锁密码错误（剩余 ${5 - nextFails} 次尝试）`);
        }
      }
    } finally {
      setChecking(false);
    }
  };

  return (
    <div className="lock-overlay">
      <div className="lock-card">
        <div className="lock-badge">
          <Lock size={22} />
        </div>
        <div className="inline-row" style={{ gap: 8, marginBottom: 4 }}>
          <QlinkBrandSvg size={24} variant={resolvedTheme} animated={false} />
          <span style={{ fontSize: 16, fontWeight: 700 }}>Qlink 客户端已锁定</span>
        </div>
        <div className="set-sub" style={{ marginBottom: 16 }}>
          输入安全锁屏密码以恢复访问客户端与设置
        </div>
        <form onSubmit={handleUnlock} className="field-group" style={{ width: "100%" }}>
          <input
            className="input"
            type="password"
            value={pin}
            onChange={(e) => setPin(e.target.value)}
            placeholder={lockoutSec > 0 ? `已锁定，请等待 ${lockoutSec}s` : "请输入锁屏密码"}
            disabled={lockoutSec > 0 || checking}
            autoFocus
            maxLength={16}
          />
          {error && <div className="form-error" style={{ marginBottom: 0 }}>{error}</div>}
          <button
            type="submit"
            className="btn btn-primary"
            disabled={lockoutSec > 0 || !pin.trim() || checking}
            style={{ width: "100%", height: 36 }}
          >
            {lockoutSec > 0 ? `请等待 ${lockoutSec}s` : "解锁客户端"}
          </button>
        </form>
      </div>
    </div>
  );
};

/* ==================== Device Info Inspector Modal ==================== */
export const DeviceInfoModal: React.FC<{
  device: AccountDevice;
  isSelf: boolean;
  localProfile: SystemProfile | null;
  onClose: () => void;
  onOpenDetail?: () => void;
  onToast: (msg: string) => void;
}> = ({ device, isSelf, localProfile, onClose, onOpenDetail, onToast }) => {
  const hw = device.hardware || (isSelf && localProfile ? localProfile : undefined);
  return (
    <div className="modal-backdrop" onClick={onClose}>
      <div className="modal-box" onClick={(e) => e.stopPropagation()}>
        <div className="modal-head">
          <div className="inline-row" style={{ gap: 10 }}>
            <OsTileIcon osName={device.os_name} online={device.online} size={30} />
            <div>
              <div style={{ fontSize: 15, fontWeight: 600 }}>
                {device.alias || device.hostname}
                {isSelf && <span className="tag-self" style={{ marginLeft: 7 }}>本机</span>}
              </div>
              <div className="set-sub">{device.online ? "当前在线" : "当前离线"}</div>
            </div>
          </div>
          <button className="tb-icon-btn" onClick={onClose}>
            <X size={15} />
          </button>
        </div>

        <div className="modal-body">
          <div className="info-kv-list">
            <div className="info-kv">
              <span>设备编号</span>
              <div className="inline-row" style={{ gap: 6 }}>
                <code className="mono">{formatShortId(device.short_id)}</code>
                <button
                  className="tb-icon-btn"
                  style={{ width: 24, height: 24 }}
                  onClick={() => {
                    void navigator.clipboard.writeText(device.short_id);
                    onToast("已复制设备编号");
                  }}
                >
                  <Copy size={12} />
                </button>
              </div>
            </div>
            <div className="info-kv">
              <span>操作系统</span>
              <span>{hw?.os_version || device.os_name}</span>
            </div>
            <div className="info-kv">
              <span>处理器</span>
              <span>{hw?.cpu || "等待上报"}</span>
            </div>
            <div className="info-kv">
              <span>显卡</span>
              <span>{hw?.gpu || "等待上报"}</span>
            </div>
            <div className="info-kv">
              <span>内存</span>
              <span>{hw?.ram_gb ? `${hw.ram_gb} GB` : "—"}</span>
            </div>
            <div className="info-kv">
              <span>显示器</span>
              <span>{hw?.screen || "—"}</span>
            </div>
            <div className="info-kv">
              <span>局域网 IP</span>
              <span className="mono">{hw?.lan_ip || "—"}</span>
            </div>
            {device.mac_address && (
              <div className="info-kv">
                <span>MAC 地址</span>
                <span className="mono">{device.mac_address}</span>
              </div>
            )}
          </div>
        </div>

        <div className="modal-foot">
          {onOpenDetail && (
            <button
              className="btn btn-primary btn-sm"
              onClick={() => {
                onClose();
                onOpenDetail();
              }}
            >
              打开设备主页
            </button>
          )}
          <button className="btn btn-sm" onClick={onClose}>
            关闭
          </button>
        </div>
      </div>
    </div>
  );
};

/* ==================== Add Favorite Device Modal (Screenshot 4) ==================== */
export const AddFavoriteModal: React.FC<{
  devices: AccountDevice[];
  onToggleAccountFavorite: (device: AccountDevice) => Promise<void>;
  onAddPartnerFavorite: (fav: SavedPartnerFavorite) => void;
  onClose: () => void;
  onToast: (msg: string) => void;
}> = ({ devices, onToggleAccountFavorite, onAddPartnerFavorite, onClose, onToast }) => {
  const [mode, setMode] = useState<"partner" | "account">("partner");
  const [partnerId, setPartnerId] = useState("");
  const [partnerAlias, setPartnerAlias] = useState("");
  const [partnerNote, setPartnerNote] = useState("");

  const handleSavePartner = () => {
    const idRes = normalizeAndValidateDeviceId(partnerId);
    if (!idRes.ok) {
      onToast(idRes.error);
      return;
    }
    const alias = partnerAlias.trim() || `设备 ${formatShortId(idRes.value)}`;
    onAddPartnerFavorite({
      id: idRes.value,
      alias: alias.slice(0, 40),
      note: partnerNote.trim().slice(0, 80) || undefined,
      addedAt: Date.now(),
    });
    onClose();
  };

  return (
    <div className="modal-backdrop" onClick={onClose}>
      <div className="modal-box" onClick={(e) => e.stopPropagation()}>
        <div className="modal-head">
          <div className="inline-row" style={{ gap: 8 }}>
            <Star size={16} color="var(--accent)" />
            <span>添加收藏设备</span>
          </div>
          <button className="tb-icon-btn" onClick={onClose}>
            <X size={15} />
          </button>
        </div>

        <div className="modal-body">
          <div className="seg-control" style={{ gridTemplateColumns: "1fr 1fr", marginBottom: 14 }}>
            <div
              className="seg-thumb"
              style={{
                width: "calc(50% - 3px)",
                transform: mode === "partner" ? "translateX(0%)" : "translateX(100%)",
              }}
            />
            <button
              type="button"
              className={`seg-btn ${mode === "partner" ? "active" : ""}`}
              onClick={() => setMode("partner")}
            >
              添加伙伴设备
            </button>
            <button
              type="button"
              className={`seg-btn ${mode === "account" ? "active" : ""}`}
              onClick={() => setMode("account")}
            >
              从我的设备选择
            </button>
          </div>

          {mode === "partner" ? (
            <div className="field-group">
              <div>
                <div className="field-label">伙伴设备 ID</div>
                <input
                  className="input mono"
                  value={partnerId}
                  onChange={(e) => setPartnerId(e.target.value)}
                  placeholder="9 位设备 ID 或 QL-..."
                  autoFocus
                />
              </div>
              <div>
                <div className="field-label">备注名称</div>
                <input
                  className="input"
                  value={partnerAlias}
                  onChange={(e) => setPartnerAlias(e.target.value)}
                  placeholder="例如：公司办公电脑 / 同事笔记本"
                  maxLength={40}
                />
              </div>
              <div>
                <div className="field-label">备注说明（可选）</div>
                <input
                  className="input"
                  value={partnerNote}
                  onChange={(e) => setPartnerNote(e.target.value)}
                  placeholder="用途或位置说明"
                  maxLength={80}
                />
              </div>
            </div>
          ) : (
            <div className="fav-pick-list">
              {devices.length === 0 ? (
                <div className="set-sub" style={{ textAlign: "center", padding: "20px 0" }}>
                  当前账号下暂无已绑定设备
                </div>
              ) : (
                devices.map((d) => (
                  <div className="fav-pick-row" key={d.device_id}>
                    <div className="inline-row" style={{ gap: 10 }}>
                      <OsTileIcon osName={d.os_name} online={d.online} size={28} />
                      <div>
                        <div className="set-title" style={{ fontSize: 14 }}>
                          {d.alias || d.hostname}
                        </div>
                        <div className="set-sub mono">{formatShortId(d.short_id)}</div>
                      </div>
                    </div>
                    <button
                      className="btn btn-sm"
                      onClick={() => void onToggleAccountFavorite(d)}
                    >
                      <AnimatedStarSvg filled={d.is_favorite} size={14} />
                      {d.is_favorite ? "已收藏" : "收藏"}
                    </button>
                  </div>
                ))
              )}
            </div>
          )}
        </div>

        <div className="modal-foot">
          <button className="btn btn-sm" onClick={onClose}>
            关闭
          </button>
          {mode === "partner" && (
            <button className="btn btn-primary btn-sm" onClick={handleSavePartner}>
              <Check size={13} /> 添加收藏
            </button>
          )}
        </div>
      </div>
    </div>
  );
};

/* ==================== Add Quick Launch Preset Modal (Screenshot 2) ==================== */
const QUICK_KINDS: {
  kind: QuickLaunchItem["kind"];
  label: string;
  desc: string;
  needParam?: string;
  icon: React.ReactNode;
}[] = [
  { kind: "privacy", label: "隐私办公模式", desc: "开启防窥黑屏并静音远端扬声器", icon: <EyeOff size={15} /> },
  { kind: "view_only", label: "观摩观看模式", desc: "只看不控，避免误触远端键鼠", icon: <Eye size={15} /> },
  { kind: "gamepad", label: "游戏手柄直连", desc: "启用 125Hz 手柄映射与语音麦克风", icon: <Gamepad2 size={15} /> },
  { kind: "shell", label: "远程终端会话", desc: "直达指定名称的持久化 ConPTY 终端", needParam: "会话名（如 dev）", icon: <Terminal size={15} /> },
  { kind: "files", label: "远端目录直达", desc: "一键打开远端常用文件夹浏览", needParam: "远端目录（如 D:\\Projects）", icon: <FolderOpen size={15} /> },
  { kind: "forward", label: "端口穿透直连", desc: "启动远控并自动建立 QUIC 端口映射", needParam: "规则（如 18080:127.0.0.1:8080）", icon: <Network size={15} /> },
  { kind: "desktop", label: "标准极速桌面", desc: "使用当前画质直接进入桌面", icon: <Play size={15} /> },
];

const FALLBACK_DESKTOP_APPS: InstalledDesktopApp[] = [
  { name: "Everything", target: "Everything.exe" },
  { name: "Firefox", target: "firefox.exe" },
  { name: "Google Chrome", target: "chrome.exe" },
  { name: "Microsoft Edge", target: "msedge.exe" },
  { name: "OBS Studio", target: "obs64.exe" },
  { name: "Tailscale", target: "tailscale-ipn.exe" },
  { name: "Visual Studio Code", target: "code.exe" },
  { name: "WPS PDF", target: "wpspdf.exe" },
  { name: "WPS文字", target: "wps.exe" },
  { name: "WPS演示", target: "wpp.exe" },
  { name: "WPS表格", target: "et.exe" },
  { name: "微信", target: "WeChat.exe" },
  { name: "QQ", target: "QQ.exe" },
  { name: "记事本", target: "notepad.exe" },
  { name: "任务管理器", target: "taskmgr.exe" },
  { name: "命令提示符", target: "cmd.exe" },
];

export const QuickLaunchModal: React.FC<{
  installedApps?: InstalledDesktopApp[];
  existingTargets?: Set<string>;
  onAdd: (item: QuickLaunchItem) => void;
  onAddMany?: (items: QuickLaunchItem[]) => void;
  onClose: () => void;
  onToast: (msg: string) => void;
}> = ({ installedApps, existingTargets, onAdd, onAddMany, onClose, onToast }) => {
  const [tab, setTab] = useState<"apps" | "presets">("apps");
  const [search, setSearch] = useState("");
  const [selectedTargets, setSelectedTargets] = useState<Set<string>>(() => new Set());
  const [kind, setKind] = useState<QuickLaunchItem["kind"]>("privacy");
  const [name, setName] = useState("隐私办公");
  const [param, setParam] = useState("");

  const appCatalog = installedApps && installedApps.length > 0 ? installedApps : FALLBACK_DESKTOP_APPS;
  const filteredApps = appCatalog.filter((a) =>
    !search.trim() || a.name.toLowerCase().includes(search.trim().toLowerCase())
  );
  const activeDef = QUICK_KINDS.find((k) => k.kind === kind) || QUICK_KINDS[0];

  const toggleApp = (target: string) => {
    setSelectedTargets((prev) => {
      const next = new Set(prev);
      if (next.has(target)) next.delete(target);
      else next.add(target);
      return next;
    });
  };

  const handleAddApps = () => {
    const picked = appCatalog.filter((a) => selectedTargets.has(a.target));
    if (picked.length === 0) {
      onToast("请先勾选要添加的电脑应用");
      return;
    }
    const items: QuickLaunchItem[] = picked.map((app, i) => ({
      id: `app_${Date.now()}_${i}_${Math.random().toString(36).slice(2, 5)}`,
      name: app.name.slice(0, 32),
      kind: "app",
      param: app.target,
      icon: app.icon || undefined,
    }));
    if (onAddMany) {
      onAddMany(items);
    } else {
      items.forEach(onAdd);
    }
    onClose();
  };

  const handleCreatePreset = () => {
    const cleanName = name.trim() || activeDef.label;
    const cleanParam = param.trim();
    if (kind === "forward") {
      const check = validateForwardSpec(cleanParam);
      if (!check.ok) {
        onToast(check.error);
        return;
      }
    }
    onAdd({
      id: `ql_${Date.now()}_${Math.random().toString(36).slice(2, 6)}`,
      name: cleanName.slice(0, 24),
      kind,
      param: cleanParam || undefined,
    });
    onClose();
  };

  return (
    <div className="modal-backdrop" onClick={onClose}>
      <div className="modal-box" style={{ maxWidth: 520 }} onClick={(e) => e.stopPropagation()}>
        <div className="modal-head" style={{ justifyContent: "space-between" }}>
          <button className="btn btn-sm" onClick={onClose} style={{ minWidth: 58 }}>
            取消
          </button>
          <span style={{ fontWeight: 700, fontSize: 15 }}>添加应用</span>
          {tab === "apps" ? (
            <button
              className="btn btn-primary btn-sm"
              style={{ minWidth: 58 }}
              disabled={selectedTargets.size === 0}
              onClick={handleAddApps}
            >
              添加{selectedTargets.size > 0 ? ` (${selectedTargets.size})` : ""}
            </button>
          ) : (
            <button className="btn btn-primary btn-sm" style={{ minWidth: 58 }} onClick={handleCreatePreset}>
              添加
            </button>
          )}
        </div>

        <div className="modal-body" style={{ paddingTop: 10 }}>
          {/* Integrated Segmented Switch: Desktop Apps (Image 5) + Legacy Quick Presets (Req 5) */}
          <div
            style={{
              display: "grid",
              gridTemplateColumns: "1fr 1fr",
              gap: 4,
              padding: 3,
              borderRadius: 10,
              background: "var(--surface-subtle, rgba(120,120,128,0.12))",
              marginBottom: 12,
            }}
          >
            <button
              type="button"
              className={`btn btn-sm ${tab === "apps" ? "btn-primary" : ""}`}
              style={{ border: "none", borderRadius: 8 }}
              onClick={() => setTab("apps")}
            >
              电脑桌面应用
            </button>
            <button
              type="button"
              className={`btn btn-sm ${tab === "presets" ? "btn-primary" : ""}`}
              style={{ border: "none", borderRadius: 8 }}
              onClick={() => setTab("presets")}
            >
              高级快捷方式
            </button>
          </div>

          {tab === "apps" ? (
            <>
              <input
                className="input"
                value={search}
                onChange={(e) => setSearch(e.target.value)}
                placeholder="查找应用"
                style={{ marginBottom: 10, borderRadius: 10 }}
              />
              <div
                style={{
                  maxHeight: 340,
                  overflowY: "auto",
                  borderRadius: 14,
                  border: "1px solid var(--border)",
                  background: "var(--surface)",
                }}
              >
                {filteredApps.length === 0 ? (
                  <div className="set-sub" style={{ textAlign: "center", padding: "28px 0" }}>
                    未找到匹配的桌面应用
                  </div>
                ) : (
                  filteredApps.map((app, idx) => {
                    const already = existingTargets?.has(app.target);
                    const checked = selectedTargets.has(app.target);
                    return (
                      <label
                        key={`${app.target}_${idx}`}
                        style={{
                          display: "flex",
                          alignItems: "center",
                          gap: 12,
                          padding: "10px 14px",
                          cursor: already ? "default" : "pointer",
                          opacity: already ? 0.55 : 1,
                          borderBottom:
                            idx === filteredApps.length - 1 ? "none" : "1px solid var(--border)",
                        }}
                      >
                        <input
                          type="checkbox"
                          checked={checked || Boolean(already)}
                          disabled={Boolean(already)}
                          onChange={() => toggleApp(app.target)}
                          style={{ width: 16, height: 16, accentColor: "var(--accent)" }}
                        />
                        {app.icon ? (
                          <img
                            src={app.icon}
                            alt=""
                            style={{ width: 28, height: 28, borderRadius: 7, objectFit: "contain" }}
                          />
                        ) : (
                          <span
                            style={{
                              width: 28,
                              height: 28,
                              borderRadius: 7,
                              display: "inline-flex",
                              alignItems: "center",
                              justifyContent: "center",
                              background: "rgba(10,132,255,0.12)",
                              color: "var(--accent)",
                              fontWeight: 700,
                              fontSize: 13,
                            }}
                          >
                            {app.name.slice(0, 1).toUpperCase()}
                          </span>
                        )}
                        <div style={{ flex: 1, minWidth: 0 }}>
                          <div className="set-title" style={{ fontSize: 14 }}>
                            {app.name}
                          </div>
                        </div>
                        {already && (
                          <span className="set-sub" style={{ fontSize: 12 }}>
                            已添加
                          </span>
                        )}
                      </label>
                    );
                  })
                )}
              </div>
            </>
          ) : (
            <>
              <div className="ql-kind-grid">
                {QUICK_KINDS.map((item) => (
                  <button
                    key={item.kind}
                    type="button"
                    className={`ql-kind-card ${kind === item.kind ? "active" : ""}`}
                    onClick={() => {
                      setKind(item.kind);
                      setName(item.label);
                      setParam("");
                    }}
                  >
                    <span className="ql-kind-icon">{item.icon}</span>
                    <div style={{ textAlign: "left" }}>
                      <div className="set-title" style={{ fontSize: 13.5 }}>{item.label}</div>
                      <div className="set-sub" style={{ fontSize: 12.5 }}>{item.desc}</div>
                    </div>
                  </button>
                ))}
              </div>

              <div className="field-group" style={{ marginTop: 12 }}>
                <div>
                  <div className="field-label">快捷名称</div>
                  <input
                    className="input"
                    value={name}
                    onChange={(e) => setName(e.target.value)}
                    maxLength={24}
                  />
                </div>
                {activeDef.needParam && (
                  <div>
                    <div className="field-label">启动参数</div>
                    <input
                      className="input mono"
                      value={param}
                      onChange={(e) => setParam(e.target.value)}
                      placeholder={activeDef.needParam}
                    />
                  </div>
                )}
              </div>
            </>
          )}
        </div>
      </div>
    </div>
  );
};

/* ==================== Personal Info & Edit Profile Modal (Req 12) ==================== */
const AVATAR_PRESETS = ["🚀", "💻", "🎮", "⚡", "🌟", "🦊", "🐱", "🎨"];

export const ProfileEditModal: React.FC<{
  user: AccountUser;
  deviceCount: number;
  onSave: (displayName: string, bio: string, avatar: string) => Promise<void>;
  onClose: () => void;
}> = ({ user, deviceCount, onSave, onClose }) => {
  const [editing, setEditing] = useState(false);
  const [displayName, setDisplayName] = useState(user.display_name || user.username);
  const [bio, setBio] = useState(user.bio || "");
  const [avatar, setAvatar] = useState(user.avatar || "");
  const [saving, setSaving] = useState(false);
  const admin = isAdminUser(user);

  const handleSubmit = async () => {
    if (!displayName.trim()) return;
    setSaving(true);
    try {
      await onSave(displayName.trim(), bio.trim(), avatar);
      setEditing(false);
    } finally {
      setSaving(false);
    }
  };

  return (
    <div className="modal-backdrop" onClick={onClose}>
      <div className="modal-box" style={{ maxWidth: 440 }} onClick={(e) => e.stopPropagation()}>
        <div className="modal-head" style={{ justifyContent: "space-between" }}>
          <button className="btn btn-sm" onClick={() => (editing ? setEditing(false) : onClose())}>
            {editing ? "返回" : "关闭"}
          </button>
          <span style={{ fontWeight: 700, fontSize: 15 }}>
            {editing ? "编辑个人信息" : "个人信息"}
          </span>
          {editing ? (
            <button
              className="btn btn-primary btn-sm"
              disabled={saving || !displayName.trim()}
              onClick={() => void handleSubmit()}
            >
              {saving ? "保存中" : "保存"}
            </button>
          ) : (
            <button className="btn btn-primary btn-sm" onClick={() => setEditing(true)}>
              编辑资料
            </button>
          )}
        </div>

        <div className="modal-body">
          <div style={{ display: "flex", flexDirection: "column", alignItems: "center", padding: "8px 0 16px" }}>
            <div
              style={{
                width: 68,
                height: 68,
                borderRadius: "50%",
                background: "linear-gradient(135deg, #0A84FF, #5E5CE6)",
                color: "#fff",
                display: "flex",
                alignItems: "center",
                justifyContent: "center",
                fontSize: avatar ? 30 : 26,
                fontWeight: 700,
                marginBottom: 10,
                boxShadow: "0 8px 20px rgba(10,132,255,0.28)",
              }}
            >
              {avatar || (displayName || user.username || "Q").slice(0, 1).toUpperCase()}
            </div>
            <div style={{ fontSize: 17, fontWeight: 700 }}>{user.display_name || user.username}</div>
            <div style={{ display: "flex", alignItems: "center", gap: 6, marginTop: 4 }}>
              <span
                style={{
                  fontSize: 11.5,
                  fontWeight: 600,
                  padding: "2px 8px",
                  borderRadius: 99,
                  background: admin ? "rgba(10,132,255,0.14)" : "rgba(142,142,147,0.14)",
                  color: admin ? "var(--accent)" : "var(--text-secondary)",
                }}
              >
                {admin ? "管理员" : "个人用户"}
              </span>
              <span className="set-sub" style={{ fontSize: 12 }}>
                已绑定 {deviceCount} 台设备
              </span>
            </div>
          </div>

          {!editing ? (
            <div className="set-card" style={{ marginBottom: 0 }}>
              <div className="set-item">
                <span className="set-sub">昵称</span>
                <span className="set-title" style={{ fontSize: 13.5 }}>{user.display_name || user.username}</span>
              </div>
              <div className="set-item">
                <span className="set-sub">账号</span>
                <span className="set-title mono" style={{ fontSize: 13 }}>{user.email || user.phone || user.username}</span>
              </div>
              <div className="set-item">
                <span className="set-sub">个性签名</span>
                <span className="set-sub" style={{ fontSize: 13 }}>{user.bio || "未设置"}</span>
              </div>
              <div className="set-item">
                <span className="set-sub">账号角色</span>
                <span className="set-title" style={{ fontSize: 13 }}>{admin ? "系统管理员" : "标准成员"}</span>
              </div>
            </div>
          ) : (
            <div className="field-group">
              <div>
                <div className="field-label">头像图标</div>
                <div style={{ display: "flex", flexWrap: "wrap", gap: 8 }}>
                  <button
                    type="button"
                    className={`btn btn-sm ${avatar === "" ? "btn-primary" : ""}`}
                    onClick={() => setAvatar("")}
                  >
                    首字母
                  </button>
                  {AVATAR_PRESETS.map((em) => (
                    <button
                      key={em}
                      type="button"
                      className={`btn btn-sm ${avatar === em ? "btn-primary" : ""}`}
                      style={{ fontSize: 16, minWidth: 36 }}
                      onClick={() => setAvatar(em)}
                    >
                      {em}
                    </button>
                  ))}
                </div>
              </div>
              <div>
                <div className="field-label">昵称</div>
                <input
                  className="input"
                  value={displayName}
                  onChange={(e) => setDisplayName(e.target.value)}
                  maxLength={32}
                  placeholder="请输入昵称"
                />
              </div>
              <div>
                <div className="field-label">个性签名</div>
                <input
                  className="input"
                  value={bio}
                  onChange={(e) => setBio(e.target.value)}
                  maxLength={120}
                  placeholder="介绍一下自己（可选）"
                />
              </div>
            </div>
          )}
        </div>
      </div>
    </div>
  );
};

/* ==================== Unified Apple Glass "More Functions" Toolbox Modal ==================== */
export const DeviceMoreToolsModal: React.FC<{
  device: AccountDevice;
  forwardCount: number;
  onClose: () => void;
  onEnterPrivacy: () => void;
  onEnterMuted: () => void;
  onEnterGamepad: () => void;
  onLockHost: () => void;
  onRemotePower?: (action: "shutdown" | "reboot") => void;
  isSelf?: boolean;
  onSendWol: () => void;
  onOpenFiles: () => void;
  onOpenForwards: () => void;
  onOpenEdit: () => void;
  onOpenInspect: () => void;
  onOpenMediaSettings: () => void;
  onOpenNetworkDiag: () => void;
}> = ({
  device,
  forwardCount,
  onClose,
  onEnterPrivacy,
  onEnterMuted,
  onEnterGamepad,
  onLockHost,
  onRemotePower,
  isSelf = false,
  onSendWol,
  onOpenFiles,
  onOpenForwards,
  onOpenEdit,
  onOpenInspect,
  onOpenMediaSettings,
  onOpenNetworkDiag,
}) => {
  const name = device.alias || device.hostname;
  return (
    <div className="modal-backdrop" onClick={onClose}>
      <div className="modal-box more-tools-modal" onClick={(e) => e.stopPropagation()}>
        <div className="modal-head">
          <div className="inline-row" style={{ gap: 10 }}>
            <span className="more-modal-badge">
              <Sparkles size={16} />
            </span>
            <div>
              <div style={{ fontSize: 15.5, fontWeight: 700, letterSpacing: "-0.01em" }}>
                更多功能
              </div>
              <div className="set-sub" style={{ marginTop: 1 }}>
                {name} · {device.online ? "在线就绪" : "当前离线"}
              </div>
            </div>
          </div>
          <button className="tb-icon-btn" onClick={onClose} aria-label="关闭">
            <X size={15} />
          </button>
        </div>

        <div className="modal-body more-tools-body">
          {/* Section 1: Launch Modes */}
          <div className="more-section-label">快捷连接模式</div>
          <div className="more-tools-grid">
            <button
              className="more-tool-tile"
              disabled={!device.online}
              onClick={() => {
                onClose();
                onEnterPrivacy();
              }}
            >
              <span className="more-tile-icon indigo">
                <EyeOff size={17} />
              </span>
              <div className="more-tile-text">
                <div className="more-tile-title">隐私黑屏进入</div>
                <div className="more-tile-desc">远端黑屏静音防旁观</div>
              </div>
            </button>

            <button
              className="more-tool-tile"
              disabled={!device.online}
              onClick={() => {
                onClose();
                onEnterMuted();
              }}
            >
              <span className="more-tile-icon teal">
                <VolumeX size={17} />
              </span>
              <div className="more-tile-text">
                <div className="more-tile-title">静音模式进入</div>
                <div className="more-tile-desc">远端静音，仅本机发声</div>
              </div>
            </button>

            <button
              className="more-tool-tile"
              disabled={!device.online}
              onClick={() => {
                onClose();
                onEnterGamepad();
              }}
            >
              <span className="more-tile-icon purple">
                <Gamepad2 size={17} />
              </span>
              <div className="more-tile-text">
                <div className="more-tile-title">手柄游戏直连</div>
                <div className="more-tile-desc">透传虚拟手柄与麦克风</div>
              </div>
            </button>

            <button
              className="more-tool-tile"
              disabled={!device.online}
              onClick={() => {
                onClose();
                onOpenFiles();
              }}
            >
              <span className="more-tile-icon blue">
                <FolderOpen size={17} />
              </span>
              <div className="more-tile-text">
                <div className="more-tile-title">直达文件传输</div>
                <div className="more-tile-desc">打开双栏文件管理面板</div>
              </div>
            </button>
          </div>

          {/* Section 2: Power & Security */}
          <div className="more-section-label" style={{ marginTop: 14 }}>
            电源与安全控制
          </div>
          <div className="more-tools-grid">
            <button
              className="more-tool-tile"
              disabled={!device.online}
              onClick={() => {
                onClose();
                onLockHost();
              }}
            >
              <span className="more-tile-icon amber">
                <Lock size={17} />
              </span>
              <div className="more-tile-text">
                <div className="more-tile-title">远端立即锁屏</div>
                <div className="more-tile-desc">锁定远端 Windows 会话</div>
              </div>
            </button>

            <button
              className="more-tool-tile"
              onClick={() => {
                onClose();
                if (device.mac_address) {
                  onSendWol();
                } else {
                  onOpenEdit();
                }
              }}
            >
              <span className="more-tile-icon green">
                <Power size={17} />
              </span>
              <div className="more-tile-text">
                <div className="more-tile-title">远程开机 (WoL)</div>
                <div className="more-tile-desc">
                  {device.mac_address ? `唤醒 ${device.mac_address}` : "先配置 MAC 地址以启用"}
                </div>
              </div>
            </button>

            {onRemotePower && !isSelf && (
              <>
                <button
                  className="more-tool-tile"
                  disabled={!device.online}
                  onClick={() => {
                    onClose();
                    onRemotePower("reboot");
                  }}
                >
                  <span className="more-tile-icon amber">
                    <Power size={17} />
                  </span>
                  <div className="more-tile-text">
                    <div className="more-tile-title">远程重启电脑</div>
                    <div className="more-tile-desc">无需进入远控桌面</div>
                  </div>
                </button>
                <button
                  className="more-tool-tile"
                  disabled={!device.online}
                  onClick={() => {
                    onClose();
                    onRemotePower("shutdown");
                  }}
                >
                  <span className="more-tile-icon" style={{ background: "rgba(239,68,68,0.14)", color: "#ef4444" }}>
                    <Power size={17} />
                  </span>
                  <div className="more-tile-text">
                    <div className="more-tile-title" style={{ color: "#ef4444" }}>远程关机</div>
                    <div className="more-tile-desc">无需进入远控桌面</div>
                  </div>
                </button>
              </>
            )}
          </div>

          {/* Section 3: Device & Network Management */}
          <div className="more-section-label" style={{ marginTop: 14 }}>
            设备管理与诊断
          </div>
          <div className="more-list-group">
            <button
              className="more-list-row"
              onClick={() => {
                onClose();
                onOpenForwards();
              }}
            >
              <span className="more-row-left">
                <Network size={15} color="var(--accent)" />
                <span>QUIC 端口映射管理</span>
              </span>
              <span className="more-row-right">
                {forwardCount > 0 && <span className="nav-count-pill">{forwardCount} 条规则</span>}
                <ChevronRight size={14} />
              </span>
            </button>

            <button
              className="more-list-row"
              onClick={() => {
                onClose();
                onOpenEdit();
              }}
            >
              <span className="more-row-left">
                <Pencil size={15} color="var(--accent)" />
                <span>编辑设备备注与 MAC 地址</span>
              </span>
              <span className="more-row-right">
                <ChevronRight size={14} />
              </span>
            </button>

            <button
              className="more-list-row"
              onClick={() => {
                onClose();
                onOpenInspect();
              }}
            >
              <span className="more-row-left">
                <Info size={15} color="var(--accent)" />
                <span>查看完整硬件配置信息</span>
              </span>
              <span className="more-row-right">
                <ChevronRight size={14} />
              </span>
            </button>

            <button
              className="more-list-row"
              onClick={() => {
                onClose();
                onOpenMediaSettings();
              }}
            >
              <span className="more-row-left">
                <SlidersHorizontal size={15} color="var(--accent)" />
                <span>画质、帧率与串流参数</span>
              </span>
              <span className="more-row-right">
                <ChevronRight size={14} />
              </span>
            </button>

            <button
              className="more-list-row"
              onClick={() => {
                onClose();
                onOpenNetworkDiag();
              }}
            >
              <span className="more-row-left">
                <Wifi size={15} color="var(--accent)" />
                <span>P2P 网络连通性诊断</span>
              </span>
              <span className="more-row-right">
                <ChevronRight size={14} />
              </span>
            </button>
          </div>
        </div>
      </div>
    </div>
  );
};

/* ==================== Unified Apple Glass Port Forwarding Modal ==================== */
export const PortForwardModal: React.FC<{
  deviceName: string;
  specs: string[];
  onAddSpec: (spec: string) => void;
  onRemoveSpec: (spec: string) => void;
  onClose: () => void;
  onToast: (msg: string) => void;
}> = ({ deviceName, specs, onAddSpec, onRemoveSpec, onClose, onToast }) => {
  const [draft, setDraft] = useState("18080:127.0.0.1:8080");

  const handleAdd = () => {
    const check = validateForwardSpec(draft);
    if (!check.ok) {
      onToast(check.error);
      return;
    }
    onAddSpec(check.value);
    setDraft("");
    onToast("已添加端口映射规则，进入桌面时自动生效");
  };

  return (
    <div className="modal-backdrop" onClick={onClose}>
      <div className="modal-box" onClick={(e) => e.stopPropagation()}>
        <div className="modal-head">
          <div className="inline-row" style={{ gap: 9 }}>
            <span className="more-modal-badge">
              <Network size={15} />
            </span>
            <div>
              <div style={{ fontSize: 15, fontWeight: 700 }}>QUIC 端口映射</div>
              <div className="set-sub" style={{ marginTop: 1 }}>
                {deviceName} · 内网服务免公网 IP 加密穿透
              </div>
            </div>
          </div>
          <button className="tb-icon-btn" onClick={onClose}>
            <X size={15} />
          </button>
        </div>

        <div className="modal-body">
          <div className="field-label">添加映射规则（本地端口:远端地址:远端端口）</div>
          <div className="inline-row" style={{ marginBottom: 14 }}>
            <input
              className="input mono"
              value={draft}
              onChange={(e) => setDraft(e.target.value)}
              onKeyDown={(e) => {
                if (e.key === "Enter") handleAdd();
              }}
              placeholder="18080:127.0.0.1:8080"
            />
            <button className="btn btn-primary btn-sm" style={{ flexShrink: 0 }} onClick={handleAdd}>
              <Plus size={13} /> 添加
            </button>
          </div>

          {specs.length === 0 ? (
            <div className="set-sub" style={{ textAlign: "center", padding: "18px 0" }}>
              暂未添加映射规则
            </div>
          ) : (
            <div className="fav-pick-list">
              {specs.map((spec) => (
                <div className="fav-pick-row" key={spec}>
                  <span className="mono" style={{ fontSize: 13, fontWeight: 600 }}>
                    {spec}
                  </span>
                  <button
                    className="tb-icon-btn"
                    title="移除规则"
                    onClick={() => onRemoveSpec(spec)}
                  >
                    <Trash2 size={13} />
                  </button>
                </div>
              ))}
            </div>
          )}
        </div>

        <div className="modal-foot">
          <button className="btn btn-primary btn-sm" onClick={onClose}>
            完成
          </button>
        </div>
      </div>
    </div>
  );
};

/* ==================== Unified Apple Glass Device Edit Modal ==================== */
export const DeviceEditModal: React.FC<{
  device: AccountDevice;
  isSelf: boolean;
  onSave: (alias: string, macAddress: string) => Promise<void>;
  onRemove?: () => Promise<void>;
  onClose: () => void;
  onToast: (msg: string) => void;
}> = ({ device, isSelf, onSave, onRemove, onClose, onToast }) => {
  const [alias, setAlias] = useState(device.alias || device.hostname);
  const [mac, setMac] = useState(device.mac_address || "");
  const [saving, setSaving] = useState(false);

  const handleSave = async () => {
    const macCheck = validateMacAddress(mac);
    if (!macCheck.ok) {
      onToast(macCheck.error);
      return;
    }
    setSaving(true);
    try {
      await onSave(alias.trim(), macCheck.value);
      onClose();
    } finally {
      setSaving(false);
    }
  };

  return (
    <div className="modal-backdrop" onClick={onClose}>
      <div className="modal-box" onClick={(e) => e.stopPropagation()}>
        <div className="modal-head">
          <div className="inline-row" style={{ gap: 9 }}>
            <OsTileIcon osName={device.os_name} online={device.online} size={28} />
            <div>
              <div style={{ fontSize: 15, fontWeight: 700 }}>设备信息管理</div>
              <div className="set-sub mono" style={{ marginTop: 1 }}>
                ID {formatShortId(device.short_id)}
              </div>
            </div>
          </div>
          <button className="tb-icon-btn" onClick={onClose}>
            <X size={15} />
          </button>
        </div>

        <div className="modal-body">
          <div className="field-group">
            <div>
              <div className="field-label">设备备注名称</div>
              <input
                className="input"
                value={alias}
                onChange={(e) => setAlias(e.target.value)}
                placeholder="输入设备备注名"
                maxLength={40}
              />
            </div>
            <div>
              <div className="field-label">网卡 MAC 地址（用于远程开机 WoL）</div>
              <input
                className="input mono"
                value={mac}
                onChange={(e) => setMac(e.target.value)}
                placeholder="AA:BB:CC:DD:EE:FF"
              />
            </div>
          </div>
        </div>

        <div className="modal-foot" style={{ justifyContent: "space-between" }}>
          <div>
            {!isSelf && onRemove && (
              <button
                className="btn btn-danger btn-sm"
                onClick={() => void onRemove().then(onClose)}
              >
                <Trash2 size={12} /> 移除设备
              </button>
            )}
          </div>
          <div className="inline-row" style={{ gap: 8 }}>
            <button className="btn btn-sm" onClick={onClose}>
              取消
            </button>
            <button
              className="btn btn-primary btn-sm"
              disabled={saving}
              onClick={() => void handleSave()}
            >
              {saving ? "保存中..." : "保存"}
            </button>
          </div>
        </div>
      </div>
    </div>
  );
};

/* ==================== One-Click Auto-Update Reminder & Standalone Mini Window ==================== */
function bytesToBase64(bytes: Uint8Array): string {
  let binary = "";
  const chunk = 0x8000;
  for (let i = 0; i < bytes.length; i += chunk) {
    binary += String.fromCharCode(...bytes.subarray(i, i + chunk));
  }
  return btoa(binary);
}

function formatMb(bytes: number): string {
  return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
}

export const QlinkUpdateModal: React.FC<{
  manifest: UpdateManifest;
  currentVersion: string;
  resolvedTheme: "light" | "dark";
  autoStart?: boolean;
  onClose: () => void;
  onSkipVersion?: (version: string) => void;
  onToast: (msg: string) => void;
}> = ({
  manifest,
  currentVersion,
  resolvedTheme,
  autoStart = false,
  onClose,
  onSkipVersion,
  onToast,
}) => {
  const [launching, setLaunching] = useState(false);
  const [activeSessionCount, setActiveSessionCount] = useState(0);
  const [confirmDisconnect, setConfirmDisconnect] = useState(false);
  const [errorMsg, setErrorMsg] = useState<string | null>(null);

  const launchUpdaterWindow = async (bypassSessionCheck = false) => {
    const asset = manifest.windows;
    if (!asset?.url) {
      setErrorMsg("服务端未提供 Windows 安装包下载地址");
      return;
    }
    try {
      const parsed = new URL(asset.url);
      if (
        parsed.protocol !== "https:" &&
        parsed.hostname !== "127.0.0.1" &&
        parsed.hostname !== "localhost"
      ) {
        setErrorMsg("仅支持从受信任的 HTTPS 地址下载更新包");
        return;
      }

      if (!bypassSessionCheck) {
        const [viewers, incoming] = await Promise.all([
          native.getActiveViewerTargets().catch(() => []),
          native.getIncomingHostSessions().catch(() => []),
        ]);
        const count = (Array.isArray(viewers) ? viewers.length : 0) + (Array.isArray(incoming) ? incoming.length : 0);
        if (count > 0) {
          setActiveSessionCount(count);
          setConfirmDisconnect(true);
          return;
        }
      }

      setLaunching(true);
      setErrorMsg(null);
      await native.launchStandaloneUpdater(manifest, currentVersion, resolvedTheme === "dark");
      onClose();
    } catch (e: unknown) {
      const msg = e instanceof Error ? e.message : String(e || "启动更新窗口失败");
      setLaunching(false);
      setErrorMsg(msg);
      onToast(msg);
    }
  };

  useEffect(() => {
    if (autoStart) {
      void launchUpdaterWindow(false);
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  return (
    <div
      className="qlink-update-backdrop"
      onClick={() => {
        if (!launching && !manifest.mandatory) onClose();
      }}
    >
      <div
        className={`qlink-update-card ${resolvedTheme === "dark" ? "is-dark" : "is-light"}`}
        onClick={(e) => e.stopPropagation()}
      >
        <div className="qlink-launch-glow-a" aria-hidden="true" />
        <div className="qlink-launch-glow-b" aria-hidden="true" />

        {!launching && !manifest.mandatory && (
          <button
            type="button"
            className="tb-icon-btn qlink-update-close"
            onClick={onClose}
            aria-label="关闭"
          >
            <X size={15} />
          </button>
        )}

        <div className="qlink-update-inner">
          <div className="qlink-launch-lockup">
            <img
              src="/qlink-logo-dark.png"
              alt="Qlink"
              width={60}
              height={60}
              draggable={false}
              className="qlink-launch-icon"
            />
            <span className="qlink-launch-wordmark" style={{ fontSize: 40 }}>
              Qlink
            </span>
          </div>

          <div className="qlink-update-ver-pill">
            发现新版本 v{manifest.version}（当前 v{currentVersion}）
          </div>

          {manifest.notes && !confirmDisconnect && (
            <div className="qlink-update-notes">{manifest.notes}</div>
          )}

          {confirmDisconnect && (
            <div className="qlink-update-session-warn">
              当前有 {activeSessionCount} 个正在进行的远程会话，开始更新将自动关闭主窗口并断开连接，更新完成后将自动重新打开 Qlink。
            </div>
          )}

          {errorMsg && <div className="qlink-update-error">{errorMsg}</div>}

          <div className="qlink-update-actions">
            {confirmDisconnect ? (
              <>
                <button
                  type="button"
                  className="login-primary-btn compact"
                  style={{ minWidth: 146, borderRadius: 999 }}
                  disabled={launching}
                  onClick={() => void launchUpdaterWindow(true)}
                >
                  {launching ? "正在进入更新..." : "断开并立即更新"}
                </button>
                <button
                  type="button"
                  className="login-secondary-btn"
                  style={{ borderRadius: 999 }}
                  disabled={launching}
                  onClick={() => setConfirmDisconnect(false)}
                >
                  取消
                </button>
              </>
            ) : (
              <>
                <button
                  type="button"
                  className="login-primary-btn compact"
                  style={{ minWidth: 136, borderRadius: 999 }}
                  disabled={launching}
                  onClick={() => void launchUpdaterWindow(false)}
                >
                  {launching ? "正在进入更新..." : "立即更新"}
                </button>
                {!manifest.mandatory && (
                  <button
                    type="button"
                    className="login-secondary-btn"
                    style={{ borderRadius: 999 }}
                    disabled={launching}
                    onClick={onClose}
                  >
                    稍后再说
                  </button>
                )}
              </>
            )}
          </div>

          {!confirmDisconnect && !manifest.mandatory && onSkipVersion && !launching && (
            <button
              type="button"
              className="qlink-update-skip-btn"
              onClick={() => {
                onSkipVersion(manifest.version);
                onClose();
              }}
            >
              忽略此版本 (v{manifest.version})
            </button>
          )}
        </div>
      </div>
    </div>
  );
};

export const StandaloneUpdaterApp: React.FC<{
  initialTheme: "light" | "dark";
}> = ({ initialTheme }) => {
  const [theme, setTheme] = useState<"light" | "dark">(initialTheme);
  const [version, setVersion] = useState("");
  const [stage, setStage] = useState<"downloading" | "verifying" | "installing" | "error">("downloading");
  const [progress, setProgress] = useState(6);
  const [statusLine, setStatusLine] = useState("正在连接更新服务器...");
  const [errorMsg, setErrorMsg] = useState<string | null>(null);
  const [taskManifest, setTaskManifest] = useState<UpdateManifest | null>(null);

  const runDownloadAndInstall = async (manifest: UpdateManifest, isDark: boolean) => {
    const asset = manifest.windows;
    if (!asset?.url) {
      setStage("error");
      setErrorMsg("服务端未提供 Windows 安装包下载地址");
      setStatusLine("更新未能完成");
      return;
    }

    try {
      const parsed = new URL(asset.url);
      if (
        parsed.protocol !== "https:" &&
        parsed.hostname !== "127.0.0.1" &&
        parsed.hostname !== "localhost"
      ) {
        throw new Error("仅支持从受信任的 HTTPS 地址下载更新包");
      }

      setStage("downloading");
      setErrorMsg(null);
      setProgress(6);
      setStatusLine(`正在连接更新服务器 v${manifest.version}...`);

      const safeVer = manifest.version.replace(/[^0-9A-Za-z.-]/g, "") || "latest";
      const fileName = `Qlink_${safeVer}_x64-setup.exe`;
      await native.beginUpdateDownload(fileName);

      const startedAt = performance.now();
      let lastUiUpdateAt = 0;
      const reportProgress = (received: number, total: number, force = false) => {
        const now = performance.now();
        if (!force && now - lastUiUpdateAt < 120) return;
        lastUiUpdateAt = now;
        const elapsedSec = Math.max(0.2, (now - startedAt) / 1000);
        const speedMb = received / (1024 * 1024) / elapsedSec;
        if (total > 0) {
          const pct = Math.min(88, Math.max(8, Math.round((received / total) * 88)));
          setProgress(pct);
          setStatusLine(
            `正在下载更新 v${manifest.version} · ${pct}% (${formatMb(received)} / ${formatMb(total)} · ${speedMb.toFixed(1)} MB/s)`
          );
        } else {
          const pct = Math.min(84, 12 + Math.round((received / (8 * 1024 * 1024)) * 72));
          setProgress(pct);
          setStatusLine(
            `正在下载更新 v${manifest.version} · ${formatMb(received)} (${speedMb.toFixed(1)} MB/s)`
          );
        }
      };

      const writeSlicesPipelined = async (buf: Uint8Array) => {
        const sliceSize = 2 * 1024 * 1024;
        for (let off = 0; off < buf.length; off += sliceSize) {
          const slice = buf.subarray(off, Math.min(buf.length, off + sliceSize));
          await native.appendUpdateChunk(fileName, bytesToBase64(slice));
        }
      };

      // Fast path: probe Range support via HEAD and run 4 parallel HTTP Range connections
      // to saturate WAN/cross-ISP links (2-4x faster than single TCP stream), with clean fallback.
      let parallelSucceeded = false;
      try {
        const headRes = await fetch(asset.url, { method: "HEAD" });
        const headLen = Number(headRes.headers.get("content-length") || asset.size || 0);
        const acceptRanges = (headRes.headers.get("accept-ranges") || "").toLowerCase();
        if (headRes.ok && headLen >= 4 * 1024 * 1024 && acceptRanges.includes("bytes")) {
          const segCount = 4;
          const segSize = Math.ceil(headLen / segCount);
          const segBytes = new Array<number>(segCount).fill(0);
          const segBuffers = new Array<Uint8Array>(segCount);

          const fetchSegment = async (idx: number) => {
            const start = idx * segSize;
            const end = Math.min(headLen - 1, start + segSize - 1);
            const expectedLen = end - start + 1;
            let lastErr: unknown = null;
            for (let attempt = 0; attempt < 3; attempt++) {
              try {
                const r = await fetch(asset.url, {
                  method: "GET",
                  headers: { Range: `bytes=${start}-${end}` },
                });
                if (r.status !== 206) {
                  throw new Error(`HTTP ${r.status}`);
                }
                const out = new Uint8Array(expectedLen);
                const rdr = r.body?.getReader();
                if (!rdr) {
                  const ab = new Uint8Array(await r.arrayBuffer());
                  if (ab.length !== expectedLen) throw new Error("segment size mismatch");
                  out.set(ab, 0);
                  segBytes[idx] = expectedLen;
                  reportProgress(segBytes.reduce((a, b) => a + b, 0), headLen);
                  segBuffers[idx] = out;
                  return;
                }
                let pos = 0;
                while (true) {
                  const { done, value } = await rdr.read();
                  if (done) break;
                  if (!value || value.length === 0) continue;
                  out.set(value, pos);
                  pos += value.length;
                  segBytes[idx] = pos;
                  reportProgress(segBytes.reduce((a, b) => a + b, 0), headLen);
                }
                if (pos !== expectedLen) throw new Error(`segment truncated ${pos}/${expectedLen}`);
                segBuffers[idx] = out;
                return;
              } catch (err) {
                lastErr = err;
                segBytes[idx] = 0;
                await new Promise((res) => setTimeout(res, 350 * (attempt + 1)));
              }
            }
            throw lastErr ?? new Error("range download failed");
          };

          await Promise.all(Array.from({ length: segCount }, (_, i) => fetchSegment(i)));
          reportProgress(headLen, headLen, true);
          for (let i = 0; i < segCount; i++) {
            await writeSlicesPipelined(segBuffers[i]);
          }
          parallelSucceeded = true;
        }
      } catch {
        // Silently fall back to single-stream pipelined download below
        await native.beginUpdateDownload(fileName);
      }

      if (!parallelSucceeded) {
        let singleOk = false;
        let lastErr: unknown = null;
        for (let attempt = 0; attempt < 2 && !singleOk; attempt++) {
          try {
            if (attempt > 0) {
              await native.beginUpdateDownload(fileName);
            }
            const res = await fetch(asset.url, { method: "GET" });
            if (!res.ok) {
              throw new Error(`下载更新包失败 (HTTP ${res.status})`);
            }
            const contentLength = Number(res.headers.get("content-length") || asset.size || 0);
            const reader = res.body?.getReader();
            if (!reader) {
              const buf = new Uint8Array(await res.arrayBuffer());
              reportProgress(buf.length, contentLength || buf.length, true);
              await writeSlicesPipelined(buf);
            } else {
              let received = 0;
              let pendingChunks: Uint8Array[] = [];
              let pendingBytes = 0;
              let inflightWrite: Promise<unknown> = Promise.resolve();

              const enqueueFlush = () => {
                if (pendingBytes === 0) return;
                const merged = new Uint8Array(pendingBytes);
                let offset = 0;
                for (const c of pendingChunks) {
                  merged.set(c, offset);
                  offset += c.length;
                }
                pendingChunks = [];
                pendingBytes = 0;
                const b64 = bytesToBase64(merged);
                // Pipeline IPC write with network read so TCP never stalls waiting on disk!
                inflightWrite = inflightWrite.then(() => native.appendUpdateChunk(fileName, b64));
              };

              while (true) {
                const { done, value } = await reader.read();
                if (done) break;
                if (!value || value.length === 0) continue;
                received += value.length;
                pendingChunks.push(value);
                pendingBytes += value.length;

                if (pendingBytes >= 2 * 1024 * 1024) {
                  await inflightWrite;
                  enqueueFlush();
                }
                reportProgress(received, contentLength);
              }
              await inflightWrite;
              enqueueFlush();
              await inflightWrite;
              reportProgress(received, contentLength, true);
            }
            singleOk = true;
          } catch (err) {
            lastErr = err;
            if (attempt === 0) {
              await new Promise((r) => setTimeout(r, 400));
            }
          }
        }
        if (!singleOk) {
          throw lastErr ?? new Error("下载更新包失败");
        }
      }

      setStage("verifying");
      setProgress(90);
      setStatusLine("正在校验安装包完整性...");
      await new Promise((r) => setTimeout(r, 180));

      setStage("installing");
      setProgress(91);
      setStatusLine(`正在准备安装 Qlink v${manifest.version}...`);
      await native.commitAndLaunchUpdate(
        fileName,
        asset.sha256,
        isDark,
        manifest.version,
        manifest.min_version,
        manifest.ed25519_sig
      );
    } catch (e: unknown) {
      const msg = e instanceof Error ? e.message : String(e || "自动更新失败");
      setStage("error");
      setErrorMsg(msg);
      setStatusLine("更新未能完成，请重试或返回原版 Qlink");
    }
  };

  useEffect(() => {
    document.documentElement.setAttribute("data-theme", theme);
    document.documentElement.style.background = theme === "dark" ? "#12161f" : "#f8fbff";
  }, [theme]);

  useEffect(() => {
    let active = true;
    void (async () => {
      try {
        const task = await native.getPendingUpdateTask();
        if (!active) return;
        if (!task || !task.manifest) {
          setStage("error");
          setErrorMsg("未找到待执行的更新任务");
          setStatusLine("更新未能启动");
          return;
        }
        const resolved: "light" | "dark" = task.dark ? "dark" : "light";
        setTheme(resolved);
        setVersion(task.manifest.version || "");
        setTaskManifest(task.manifest);
        await runDownloadAndInstall(task.manifest, task.dark);
      } catch (e: unknown) {
        if (!active) return;
        setStage("error");
        setErrorMsg(e instanceof Error ? e.message : String(e || "初始化更新失败"));
        setStatusLine("更新未能启动");
      }
    })();
    return () => {
      active = false;
    };
  }, []);

  const displayPct = Math.max(6, Math.min(100, progress));

  return (
    <div
      className={`qlink-standalone-updater ${theme === "dark" ? "is-dark" : "is-light"}`}
      data-tauri-drag-region
    >
      <div className="qlink-launch-glow-a" aria-hidden="true" />
      <div className="qlink-launch-glow-b" aria-hidden="true" />

      {stage === "error" && (
        <button
          type="button"
          className="tb-icon-btn qlink-update-close"
          onClick={() => void native.cancelUpdaterAndRestoreMain()}
          aria-label="关闭并返回 Qlink"
          title="返回打开原版 Qlink"
        >
          <X size={15} />
        </button>
      )}

      <div className="qlink-update-inner" data-tauri-drag-region>
        <div className="qlink-launch-lockup" data-tauri-drag-region>
          <img
            src="/qlink-logo-dark.png"
            alt="Qlink"
            width={60}
            height={60}
            draggable={false}
            className="qlink-launch-icon"
          />
          <div className="qlink-standalone-wordmark-row" data-tauri-drag-region>
            <span className="qlink-launch-wordmark" style={{ fontSize: 40 }}>
              Qlink
            </span>
            {version && <span className="qlink-standalone-ver-badge">v{version}</span>}
          </div>
        </div>

        <div
          className="qlink-launch-progress-track"
          style={{ width: 256, marginTop: 10 }}
          role="progressbar"
          aria-valuenow={displayPct}
          aria-valuemin={0}
          aria-valuemax={100}
        >
          <div
            className={`qlink-launch-progress-fill ${stage === "error" ? "is-error" : ""}`}
            style={{ width: `${displayPct}%` }}
          />
        </div>

        <div className="qlink-update-status">{statusLine}</div>

        {stage === "error" && errorMsg && (
          <div className="qlink-update-error">{errorMsg}</div>
        )}

        {stage === "error" && (
          <div className="qlink-update-actions">
            {taskManifest && (
              <button
                type="button"
                className="login-primary-btn compact"
                style={{ minWidth: 118, borderRadius: 999 }}
                onClick={() => void runDownloadAndInstall(taskManifest, theme === "dark")}
              >
                重试更新
              </button>
            )}
            <button
              type="button"
              className="login-secondary-btn"
              style={{ borderRadius: 999 }}
              onClick={() => void native.cancelUpdaterAndRestoreMain()}
            >
              返回打开 Qlink
            </button>
          </div>
        )}
      </div>
    </div>
  );
};
