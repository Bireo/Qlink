import React, { useEffect, useRef, useState } from "react";
import {
  AnimatedCheckSvg,
  AnimatedCountdownRing,
  ArcSpinnerSvg,
  BadgeCheck,
  Check,
  ChevronDown,
  Copy,
  EyeOff,
  FolderOpen,
  KeyRound,
  Lock,
  LogOut,
  Mail,
  Monitor,
  Pencil,
  RefreshCw,
  Shield,
  ShieldCheck,
} from "./AnimatedIcons";
import {
  AccountSessionInfo,
  AccountUser,
  hubChangePassword,
  hubListSessions,
  hubLogoutAll,
  hubRevokeSession,
  hubSendBindCode,
  hubTotpConfirm,
  hubTotpDisable,
  hubTotpRegenerateRecovery,
  hubTotpSetup,
  hubUpdateProfile,
  hubVerifyBind,
  LocalDeviceInfo,
  native,
} from "../api/hub";
import { AssistAuthMode, Prefs } from "../types/desktop";
import { hashClientPin, validatePinFormat, verifyClientPin } from "../utils/security";
import {
  getPrivacyWallpaperLabel,
  PRIVACY_WALLPAPER_PRESETS,
} from "../assets/privacyWallpapers";
import { UNIFIED_AVATAR_PRESETS } from "./DesktopOverlays";

export interface AccountSecurityViewProps {
  prefs: Prefs;
  user: AccountUser;
  token: string;
  localInfo: LocalDeviceInfo | null;
  onUpdatePrefs: (patch: Partial<Prefs>, applyHost?: boolean) => Promise<void> | void;
  onToggleAllowHost: () => Promise<void>;
  onLockNow: () => void;
  onUserUpdated: (user: AccountUser, newToken?: string) => void;
  onLoggedOut: () => void;
  onRefreshLocal: () => Promise<LocalDeviceInfo | null>;
  onToast: (msg: string) => void;
}

function isValidTotpOrRecovery(raw: string): boolean {
  const v = raw.trim();
  return /^\d{6}$/.test(v) || /^[A-Za-z0-9]{4}-?[A-Za-z0-9]{4}$/.test(v);
}

function sanitizeTotpOrRecovery(raw: string): string {
  return raw.replace(/[^0-9A-Za-z-]/g, "").toUpperCase().slice(0, 9);
}

export const AccountSecurityView: React.FC<AccountSecurityViewProps> = ({
  prefs,
  user,
  token,
  localInfo,
  onUpdatePrefs,
  onToggleAllowHost,
  onLockNow,
  onUserUpdated,
  onLoggedOut,
  onRefreshLocal,
  onToast,
}) => {
  // Profile inline editor
  const [editingProfile, setEditingProfile] = useState(false);
  const [displayDraft, setDisplayDraft] = useState(user.display_name || user.username);
  const [bioDraft, setBioDraft] = useState(user.bio || "");
  const [avatarDraft, setAvatarDraft] = useState(user.avatar || "");
  const [savingProfile, setSavingProfile] = useState(false);

  // Email binding
  const [bindOpen, setBindOpen] = useState(false);
  const [bindTarget, setBindTarget] = useState(user.email || "");
  const [bindCode, setBindCode] = useState("");
  const [bindCooldown, setBindCooldown] = useState(0);
  const [bindBusy, setBindBusy] = useState(false);

  // Password
  const [showPwForm, setShowPwForm] = useState(false);
  const [curPw, setCurPw] = useState("");
  const [newPw, setNewPw] = useState("");
  const [pwBusy, setPwBusy] = useState(false);

  // 2FA (TOTP + Recovery codes)
  const [totpSecret, setTotpSecret] = useState<string | null>(null);
  const [totpUri, setTotpUri] = useState<string | null>(null);
  const [totpQrUrl, setTotpQrUrl] = useState<string | null>(null);
  const [totpCopied, setTotpCopied] = useState(false);
  const [totpCodeDraft, setTotpCodeDraft] = useState("");
  const [totpBusy, setTotpBusy] = useState(false);
  const [showTotpDisable, setShowTotpDisable] = useState(false);
  const [showRegenRecovery, setShowRegenRecovery] = useState(false);
  const [regenCodeDraft, setRegenCodeDraft] = useState("");
  const [recoveryCodesModal, setRecoveryCodesModal] = useState<string[] | null>(null);
  const [copiedRecoveryAll, setCopiedRecoveryAll] = useState(false);

  // Active sessions & Logout all
  const [showSessions, setShowSessions] = useState(false);
  const [sessionsList, setSessionsList] = useState<AccountSessionInfo[]>([]);
  const [sessionsBusy, setSessionsBusy] = useState(false);
  const [confirmLogoutAll, setConfirmLogoutAll] = useState(false);
  const [logoutAllBusy, setLogoutAllBusy] = useState(false);

  // Device & Host Security
  const [showLockConfig, setShowLockConfig] = useState(false);
  const [lockCurPin, setLockCurPin] = useState("");
  const [lockNewPin, setLockNewPin] = useState("");
  const [lockConfirmPin, setLockConfirmPin] = useState("");
  const [lockBusy, setLockBusy] = useState(false);
  const [assistDraft, setAssistDraft] = useState("");
  const [showCustomAssist, setShowCustomAssist] = useState(false);
  const [showPrivacyWallpaperConfig, setShowPrivacyWallpaperConfig] = useState(false);

  // Refs for 1-click jump from Security Level Card
  const emailRowRef = useRef<HTMLDivElement | null>(null);
  const passwordRowRef = useRef<HTMLDivElement | null>(null);
  const totpRowRef = useRef<HTMLDivElement | null>(null);

  useEffect(() => {
    setDisplayDraft(user.display_name || user.username);
    setBioDraft(user.bio || "");
    setAvatarDraft(user.avatar || "");
  }, [user.display_name, user.username, user.bio, user.avatar]);

  useEffect(() => {
    if (bindCooldown <= 0) return;
    const t = setTimeout(() => setBindCooldown((c) => Math.max(0, c - 1)), 1000);
    return () => clearTimeout(t);
  }, [bindCooldown]);

  useEffect(() => {
    if (!totpUri) {
      setTotpQrUrl(null);
      return;
    }
    let cancelled = false;
    setTotpQrUrl(null);
    void import("qrcode").then(({ default: qr }) => qr.toDataURL(totpUri, {
      width: 148,
      margin: 1,
      color: { dark: "#111827", light: "#ffffff" },
    }))
      .then((url) => {
        if (!cancelled) setTotpQrUrl(url);
      })
      .catch(() => {
        if (!cancelled) setTotpQrUrl(null);
      });
    return () => {
      cancelled = true;
    };
  }, [totpUri]);

  // Security level calculation (3 live checks)
  const checkEmail = Boolean(user.email_verified);
  const checkPassword = user.has_password !== false;
  const checkTotp = Boolean(user.totp_enabled);
  const securityScore = Number(checkEmail) + Number(checkPassword) + Number(checkTotp);
  const securityLevel: { label: "低" | "中" | "高"; tone: "low" | "mid" | "high" } =
    securityScore >= 3
      ? { label: "高", tone: "high" }
      : securityScore === 2
        ? { label: "中", tone: "mid" }
        : { label: "低", tone: "low" };

  const formattedTotpSecret = totpSecret
    ? totpSecret.replace(/\s+/g, "").replace(/(.{4})/g, "$1 ").trim()
    : "";

  const handleSaveProfile = async () => {
    const name = displayDraft.trim();
    if (!name) {
      onToast("昵称不能为空");
      return;
    }
    setSavingProfile(true);
    try {
      const res = await hubUpdateProfile(prefs.hubHttp, token, name, {
        bio: bioDraft.trim(),
        avatar: avatarDraft,
      });
      onUserUpdated(res.user);
      setEditingProfile(false);
      onToast("个人资料已更新");
    } catch (e: unknown) {
      onToast(e instanceof Error ? e.message : "保存失败");
    } finally {
      setSavingProfile(false);
    }
  };

  const handleSendBindOtp = async () => {
    const target = bindTarget.trim();
    if (!target) {
      onToast("请输入邮箱地址");
      return;
    }
    setBindBusy(true);
    try {
      const res = await hubSendBindCode(prefs.hubHttp, token, target, "email");
      setBindCooldown(60);
      onToast(`验证码已发送至 ${res.masked_target || target}`);
    } catch (e: unknown) {
      onToast(e instanceof Error ? e.message : "发送失败");
    } finally {
      setBindBusy(false);
    }
  };

  const handleVerifyBind = async () => {
    const target = bindTarget.trim();
    if (!target || bindCode.trim().length !== 6) return;
    setBindBusy(true);
    try {
      const res = await hubVerifyBind(prefs.hubHttp, token, target, bindCode.trim(), "email");
      onUserUpdated(res.user);
      setBindOpen(false);
      setBindCode("");
      onToast("邮箱已验证绑定");
    } catch (e: unknown) {
      onToast(e instanceof Error ? e.message : "验证失败");
    } finally {
      setBindBusy(false);
    }
  };

  const handleChangePassword = async () => {
    if (checkPassword && !curPw) {
      onToast("请输入当前密码");
      return;
    }
    if (newPw.length < 8) {
      onToast("新密码至少 8 位");
      return;
    }
    setPwBusy(true);
    try {
      const res = await hubChangePassword(prefs.hubHttp, token, curPw, newPw);
      onUserUpdated({ ...res.user, has_password: true }, res.token);
      setCurPw("");
      setNewPw("");
      setShowPwForm(false);
      onToast("密码已更新，其他设备已自动下线");
    } catch (e: unknown) {
      onToast(e instanceof Error ? e.message : "修改失败");
    } finally {
      setPwBusy(false);
    }
  };

  const startTotpSetup = async () => {
    if (totpSecret) {
      setTotpSecret(null);
      setTotpUri(null);
      setTotpQrUrl(null);
      setTotpCodeDraft("");
      return;
    }
    setTotpBusy(true);
    try {
      const res = await hubTotpSetup(prefs.hubHttp, token);
      setTotpSecret(res.secret);
      setTotpUri(res.otpauth_uri);
    } catch (e: unknown) {
      onToast(e instanceof Error ? e.message : "初始化 2FA 失败");
    } finally {
      setTotpBusy(false);
    }
  };

  const handleToggleClientLock = async () => {
    if (prefs.clientLockEnabled) {
      setShowLockConfig(true);
    } else if (prefs.clientLockPinHash) {
      await onUpdatePrefs({ clientLockEnabled: true });
      onToast("已开启客户端锁定");
    } else {
      setShowLockConfig(true);
    }
  };

  const handleSaveClientPin = async () => {
    setLockBusy(true);
    try {
      if (prefs.clientLockPinHash) {
        const validCur = await verifyClientPin(lockCurPin, prefs.clientLockPinHash);
        if (!validCur) {
          onToast("当前锁屏密码错误");
          return;
        }
      }
      const fmt = validatePinFormat(lockNewPin);
      if (!fmt.ok) {
        onToast(fmt.error);
        return;
      }
      if (fmt.value !== lockConfirmPin.trim()) {
        onToast("两次输入的锁屏密码不一致");
        return;
      }
      const hashed = await hashClientPin(fmt.value);
      await onUpdatePrefs({ clientLockEnabled: true, clientLockPinHash: hashed });
      setLockCurPin("");
      setLockNewPin("");
      setLockConfirmPin("");
      setShowLockConfig(false);
      onToast("客户端锁屏密码已设置并启用");
    } finally {
      setLockBusy(false);
    }
  };

  const handleDisableClientLock = async () => {
    if (!prefs.clientLockPinHash) {
      await onUpdatePrefs({ clientLockEnabled: false });
      return;
    }
    setLockBusy(true);
    try {
      const ok = await verifyClientPin(lockCurPin, prefs.clientLockPinHash);
      if (!ok) {
        onToast("请输入正确的当前锁屏密码以关闭锁定");
        return;
      }
      await onUpdatePrefs({ clientLockEnabled: false });
      setLockCurPin("");
      setShowLockConfig(false);
      onToast("已关闭客户端锁定");
    } finally {
      setLockBusy(false);
    }
  };

  const copyAllRecoveryCodes = (codes: string[]) => {
    void navigator.clipboard.writeText(codes.join("\n"));
    setCopiedRecoveryAll(true);
    setTimeout(() => setCopiedRecoveryAll(false), 2000);
    onToast("已复制全部 8 个一次性恢复码");
  };

  return (
    <div className="stage-anim">
      <div className="settings-sticky-head">
        <div className="stage-title-row" style={{ marginBottom: 4 }}>
          <h1>账号与安全</h1>
        </div>
      </div>

      <div className="settings-content">
        <div className="settings-stack">
          {/* 1. Profile Hero Card */}
          <div className="set-card">
            <div className="set-item account-hero-item">
              <div className="set-item-left" style={{ minWidth: 0, flex: 1 }}>
                <div className="account-avatar" aria-hidden="true">
                  {(editingProfile ? avatarDraft : user.avatar) ||
                    ((editingProfile ? displayDraft : user.display_name) || user.username || "Q")
                      .slice(0, 1)
                      .toUpperCase()}
                </div>
                <div className="set-meta" style={{ minWidth: 0, flex: 1 }}>
                  <div
                    className="set-title"
                    style={{ display: "flex", alignItems: "center", gap: 8, flexWrap: "wrap" }}
                  >
                    <span>{user.display_name || user.username}</span>
                    <span className={`pill-status ${checkEmail ? "ok" : ""}`}>
                      <BadgeCheck size={11} />
                      {checkEmail ? "邮箱已验证" : "未绑定邮箱"}
                    </span>
                  </div>
                  <div className="set-sub" style={{ overflow: "hidden", textOverflow: "ellipsis" }}>
                    {user.email &&
                    user.email.trim().toLowerCase() !== (user.username || "").trim().toLowerCase()
                      ? `${user.username} · ${user.email}`
                      : user.email || user.username}
                  </div>
                  {user.bio && !editingProfile && (
                    <div className="set-sub" style={{ marginTop: 2, color: "var(--text-secondary)" }}>
                      {user.bio}
                    </div>
                  )}
                </div>
              </div>
              <div className="set-item-right" style={{ gap: 8 }}>
                <button
                  className="btn btn-sm"
                  onClick={() => {
                    if (editingProfile) {
                      setDisplayDraft(user.display_name || user.username);
                      setBioDraft(user.bio || "");
                      setAvatarDraft(user.avatar || "");
                      setEditingProfile(false);
                    } else {
                      setEditingProfile(true);
                    }
                  }}
                >
                  <Pencil size={12} /> {editingProfile ? "收起" : "编辑资料"}
                </button>
                <button className="btn btn-sm btn-danger" onClick={onLoggedOut}>
                  <LogOut size={12} /> 退出登录
                </button>
              </div>
            </div>

            {editingProfile && (
              <div className="set-subpanel panel-anim">
                <div className="field-group" style={{ gap: 10 }}>
                  <div>
                    <div className="field-label">默认头像</div>
                    <div className="avatar-preset-row">
                      {UNIFIED_AVATAR_PRESETS.map((em) => (
                        <button
                          key={em || "initial"}
                          type="button"
                          className={`btn btn-sm avatar-preset-btn ${avatarDraft === em ? "btn-primary" : ""}`}
                          onClick={() => setAvatarDraft(em)}
                        >
                          {em || "首字母"}
                        </button>
                      ))}
                    </div>
                  </div>
                  <div className="inline-row" style={{ gap: 10 }}>
                    <input
                      className="input"
                      value={displayDraft}
                      onChange={(e) => setDisplayDraft(e.target.value)}
                      maxLength={32}
                      placeholder="账号昵称"
                    />
                    <input
                      className="input"
                      value={bioDraft}
                      onChange={(e) => setBioDraft(e.target.value)}
                      maxLength={120}
                      placeholder="个性签名（可选）"
                    />
                    <button
                      className="btn btn-sm btn-primary"
                      style={{ flexShrink: 0 }}
                      disabled={savingProfile || !displayDraft.trim()}
                      onClick={() => void handleSaveProfile()}
                    >
                      {savingProfile ? "保存中..." : "保存"}
                    </button>
                  </div>
                </div>
              </div>
            )}
          </div>

          {/* 2. Security Level Card */}
          <div className="set-card security-level-card">
            <div className="security-level-head">
              <div className="set-item-left">
                <span className={`security-level-icon tone-${securityLevel.tone}`}>
                  <ShieldCheck size={18} />
                </span>
                <div className="set-meta">
                  <div className="set-title" style={{ display: "flex", alignItems: "center", gap: 8 }}>
                    <span>账号安全等级</span>
                    <span className={`security-level-badge tone-${securityLevel.tone}`}>
                      {securityLevel.label}（{securityScore}/3）
                    </span>
                  </div>
                  <div className="set-sub">
                    {securityScore === 3
                      ? "核心安全防护已全部就绪"
                      : "完成以下验证项以提升账号防护等级"}
                  </div>
                </div>
              </div>
            </div>

            <div className="security-level-bar-track" aria-hidden="true">
              <div
                className={`security-level-bar-fill tone-${securityLevel.tone}`}
                style={{ width: `${Math.max(12, Math.round((securityScore / 3) * 100))}%` }}
              />
            </div>

            <div className="security-check-grid">
              <div className={`security-check-item ${checkEmail ? "is-done" : ""}`}>
                <div className="security-check-left">
                  <span className={`security-check-dot ${checkEmail ? "ok" : "warn"}`}>
                    {checkEmail ? <Check size={11} /> : "!"}
                  </span>
                  <span className="security-check-label">已绑定验证邮箱</span>
                </div>
                {checkEmail ? (
                  <span className="pill-status ok">已完成</span>
                ) : (
                  <button
                    type="button"
                    className="btn btn-sm"
                    onClick={() => {
                      setBindOpen(true);
                      setBindTarget(user.email || "");
                      emailRowRef.current?.scrollIntoView({ behavior: "smooth", block: "center" });
                    }}
                  >
                    去绑定
                  </button>
                )}
              </div>

              <div className={`security-check-item ${checkPassword ? "is-done" : ""}`}>
                <div className="security-check-left">
                  <span className={`security-check-dot ${checkPassword ? "ok" : "warn"}`}>
                    {checkPassword ? <Check size={11} /> : "!"}
                  </span>
                  <span className="security-check-label">已设置登录密码</span>
                </div>
                {checkPassword ? (
                  <span className="pill-status ok">已完成</span>
                ) : (
                  <button
                    type="button"
                    className="btn btn-sm"
                    onClick={() => {
                      setShowPwForm(true);
                      passwordRowRef.current?.scrollIntoView({ behavior: "smooth", block: "center" });
                    }}
                  >
                    去设置
                  </button>
                )}
              </div>

              <div className={`security-check-item ${checkTotp ? "is-done" : ""}`}>
                <div className="security-check-left">
                  <span className={`security-check-dot ${checkTotp ? "ok" : "warn"}`}>
                    {checkTotp ? <Check size={11} /> : "!"}
                  </span>
                  <span className="security-check-label">两步验证 2FA</span>
                </div>
                {checkTotp ? (
                  <span className="pill-status ok">已完成</span>
                ) : (
                  <button
                    type="button"
                    className="btn btn-sm"
                    disabled={totpBusy}
                    onClick={() => {
                      totpRowRef.current?.scrollIntoView({ behavior: "smooth", block: "center" });
                      if (!totpSecret) void startTotpSetup();
                    }}
                  >
                    去开启
                  </button>
                )}
              </div>
            </div>
          </div>

          {/* 3. Account Protection Card */}
          <div className="set-card">
            <div className="set-item" ref={emailRowRef}>
              <div className="set-item-left">
                <span className="set-icon">
                  <Mail size={17} />
                </span>
                <div className="set-meta">
                  <div className="set-title">绑定邮箱</div>
                  <div className="set-sub">
                    {user.email
                      ? `${user.email}${user.email_verified ? " · 已验证" : ""}`
                      : "未绑定"}
                  </div>
                </div>
              </div>
              <button
                className="btn btn-sm"
                onClick={() => {
                  setBindOpen((v) => !v);
                  setBindTarget(user.email || "");
                  setBindCode("");
                }}
              >
                {bindOpen ? "收起" : user.email_verified ? "更换" : "验证绑定"}
              </button>
            </div>

            {bindOpen && (
              <div className="set-subpanel panel-anim">
                <div className="inline-row" style={{ marginBottom: 8 }}>
                  <input
                    className="input"
                    value={bindTarget}
                    onChange={(e) => setBindTarget(e.target.value)}
                    placeholder="输入邮箱地址"
                  />
                  <button
                    className="btn btn-sm"
                    style={{ flexShrink: 0 }}
                    disabled={bindBusy || bindCooldown > 0}
                    onClick={() => void handleSendBindOtp()}
                  >
                    {bindCooldown > 0 ? (
                      <AnimatedCountdownRing seconds={bindCooldown} />
                    ) : (
                      "发送验证码"
                    )}
                  </button>
                </div>
                <div className="inline-row">
                  <input
                    className="input mono"
                    value={bindCode}
                    onChange={(e) => setBindCode(e.target.value.replace(/\D/g, "").slice(0, 6))}
                    placeholder="6 位验证码"
                    maxLength={6}
                  />
                  <button
                    className="btn btn-sm btn-primary"
                    style={{ flexShrink: 0 }}
                    disabled={bindBusy || bindCode.length !== 6}
                    onClick={() => void handleVerifyBind()}
                  >
                    <Check size={13} /> 确认
                  </button>
                </div>
              </div>
            )}

            <div className="set-item" ref={passwordRowRef}>
              <div className="set-item-left">
                <span className="set-icon">
                  <KeyRound size={17} />
                </span>
                <div className="set-meta">
                  <div className="set-title">{checkPassword ? "修改登录密码" : "设置登录密码"}</div>
                </div>
              </div>
              <button className="btn btn-sm" onClick={() => setShowPwForm((v) => !v)}>
                {showPwForm ? "收起" : checkPassword ? "修改密码" : "设置密码"}
              </button>
            </div>

            {showPwForm && (
              <div className="set-subpanel panel-anim">
                <div className="inline-row">
                  {checkPassword && (
                    <input
                      className="input"
                      type="password"
                      value={curPw}
                      onChange={(e) => setCurPw(e.target.value)}
                      placeholder="当前密码"
                    />
                  )}
                  <input
                    className="input"
                    type="password"
                    value={newPw}
                    onChange={(e) => setNewPw(e.target.value)}
                    placeholder="新密码（至少 8 位）"
                  />
                  <button
                    className="btn btn-sm btn-primary"
                    style={{ flexShrink: 0 }}
                    disabled={pwBusy}
                    onClick={() => void handleChangePassword()}
                  >
                    确定
                  </button>
                </div>
              </div>
            )}

            <div className="set-item" ref={totpRowRef}>
              <div className="set-item-left">
                <span className="set-icon">
                  <Shield size={17} />
                </span>
                <div className="set-meta">
                  <div className="set-title">
                    两步验证 (TOTP)
                    <span
                      className={`pill-status ${user.totp_enabled ? "ok" : ""}`}
                      style={{ marginLeft: 8 }}
                    >
                      {user.totp_enabled ? "已开启" : "未开启"}
                    </span>
                  </div>
                  <div className="set-sub">
                    {user.totp_enabled
                      ? `登录与重置密码需动态口令 · 剩余 ${user.recovery_codes_remaining ?? 0} 个恢复码`
                      : "登录与重置密码时启用动态口令保护"}
                  </div>
                </div>
              </div>
              <div className="set-item-right" style={{ gap: 8 }}>
                {user.totp_enabled ? (
                  <>
                    <button
                      className="btn btn-sm"
                      onClick={() => {
                        setShowRegenRecovery((v) => !v);
                        setShowTotpDisable(false);
                        setRegenCodeDraft("");
                      }}
                    >
                      {showRegenRecovery ? "取消" : "重新生成恢复码"}
                    </button>
                    <button
                      className="btn btn-sm btn-danger"
                      onClick={() => {
                        setShowTotpDisable((v) => !v);
                        setShowRegenRecovery(false);
                        setTotpCodeDraft("");
                      }}
                    >
                      {showTotpDisable ? "取消" : "关闭 2FA"}
                    </button>
                  </>
                ) : (
                  <button
                    className="btn btn-sm"
                    disabled={totpBusy}
                    onClick={() => void startTotpSetup()}
                  >
                    {totpSecret ? "收起" : "开启 2FA"}
                  </button>
                )}
              </div>
            </div>

            {totpSecret && !user.totp_enabled && (
              <div className="set-subpanel panel-anim">
                <div className="totp-setup-card">
                  <div className="totp-qr-box">
                    {totpQrUrl ? (
                      <img src={totpQrUrl} alt="两步验证二维码" width={148} height={148} />
                    ) : (
                      <div className="totp-qr-placeholder">
                        <ArcSpinnerSvg size={20} />
                      </div>
                    )}
                  </div>
                  <div className="totp-setup-right">
                    <div className="set-sub" style={{ marginTop: 0 }}>
                      使用验证器 App 扫描二维码或手动复制密钥
                    </div>
                    <div className="totp-secret-row">
                      <code className="totp-secret-code">{formattedTotpSecret}</code>
                      <button
                        type="button"
                        className="btn btn-sm"
                        onClick={() => {
                          void navigator.clipboard.writeText(totpSecret);
                          setTotpCopied(true);
                          setTimeout(() => setTotpCopied(false), 2000);
                          onToast("已复制密钥");
                        }}
                      >
                        {totpCopied ? (
                          <AnimatedCheckSvg size={12} color="#30d158" />
                        ) : (
                          <Copy size={12} />
                        )}
                        {totpCopied ? "已复制" : "复制密钥"}
                      </button>
                      {totpUri && (
                        <button
                          type="button"
                          className="btn-ghost"
                          onClick={() => {
                            void navigator.clipboard.writeText(totpUri);
                            onToast("已复制 URI");
                          }}
                        >
                          复制 URI
                        </button>
                      )}
                    </div>
                    <div className="inline-form">
                      <input
                        className="input mono"
                        maxLength={6}
                        inputMode="numeric"
                        value={totpCodeDraft}
                        onChange={(e) =>
                          setTotpCodeDraft(e.target.value.replace(/\D/g, "").slice(0, 6))
                        }
                        placeholder="输入 6 位动态码"
                      />
                      <button
                        className="btn btn-sm btn-primary"
                        style={{ flexShrink: 0 }}
                        disabled={totpBusy || totpCodeDraft.length !== 6}
                        onClick={async () => {
                          setTotpBusy(true);
                          try {
                            const res = await hubTotpConfirm(prefs.hubHttp, token, totpCodeDraft);
                            setTotpSecret(null);
                            setTotpUri(null);
                            setTotpQrUrl(null);
                            setTotpCodeDraft("");
                            const codes = res.recovery_codes || [];
                            const remaining =
                              typeof res.recovery_codes_remaining === "number"
                                ? res.recovery_codes_remaining
                                : codes.length;
                            onUserUpdated({
                              ...user,
                              totp_enabled: true,
                              recovery_codes_remaining: remaining,
                            });
                            if (codes.length > 0) {
                              setRecoveryCodesModal(codes);
                            }
                            onToast("已开启两步验证，请妥善保存恢复码");
                          } catch (e: unknown) {
                            onToast(e instanceof Error ? e.message : "启用失败");
                          } finally {
                            setTotpBusy(false);
                          }
                        }}
                      >
                        确认开启
                      </button>
                    </div>
                  </div>
                </div>
              </div>
            )}

            {recoveryCodesModal && recoveryCodesModal.length > 0 && (
              <div className="set-subpanel panel-anim recovery-codes-panel">
                <div className="recovery-codes-head">
                  <div>
                    <div className="set-title" style={{ fontSize: 13.5 }}>
                      一次性恢复码（仅展示一次）
                    </div>
                    <div className="set-sub">
                      丢失验证器时可用任意恢复码登录或关闭 2FA，每个仅能使用一次
                    </div>
                  </div>
                  <button
                    type="button"
                    className="btn btn-sm"
                    onClick={() => copyAllRecoveryCodes(recoveryCodesModal)}
                  >
                    {copiedRecoveryAll ? (
                      <AnimatedCheckSvg size={12} color="#30d158" />
                    ) : (
                      <Copy size={12} />
                    )}
                    {copiedRecoveryAll ? "已复制全部" : "复制全部"}
                  </button>
                </div>
                <div className="recovery-codes-grid">
                  {recoveryCodesModal.map((rc) => (
                    <button
                      key={rc}
                      type="button"
                      className="recovery-code-cell mono"
                      title="点击复制该恢复码"
                      onClick={() => {
                        void navigator.clipboard.writeText(rc);
                        onToast(`已复制恢复码 ${rc}`);
                      }}
                    >
                      {rc}
                    </button>
                  ))}
                </div>
                <div className="recovery-codes-foot">
                  <button
                    type="button"
                    className="btn btn-sm btn-primary"
                    onClick={() => setRecoveryCodesModal(null)}
                  >
                    <Check size={13} /> 我已妥善保存
                  </button>
                </div>
              </div>
            )}

            {showRegenRecovery && user.totp_enabled && (
              <div className="set-subpanel panel-anim">
                <div className="set-sub" style={{ marginBottom: 8 }}>
                  重新生成后，旧恢复码将立即失效
                </div>
                <div className="inline-form">
                  <input
                    className="input mono"
                    maxLength={9}
                    value={regenCodeDraft}
                    onChange={(e) => setRegenCodeDraft(sanitizeTotpOrRecovery(e.target.value))}
                    placeholder="输入 6 位动态码或 8 位恢复码"
                  />
                  <button
                    className="btn btn-sm btn-primary"
                    style={{ flexShrink: 0 }}
                    disabled={totpBusy || !isValidTotpOrRecovery(regenCodeDraft)}
                    onClick={async () => {
                      setTotpBusy(true);
                      try {
                        const res = await hubTotpRegenerateRecovery(
                          prefs.hubHttp,
                          token,
                          regenCodeDraft.trim()
                        );
                        setShowRegenRecovery(false);
                        setRegenCodeDraft("");
                        setRecoveryCodesModal(res.recovery_codes);
                        onUserUpdated({
                          ...user,
                          recovery_codes_remaining: res.recovery_codes_remaining,
                        });
                        onToast("已重新生成 8 个一次性恢复码");
                      } catch (e: unknown) {
                        onToast(e instanceof Error ? e.message : "重新生成失败");
                      } finally {
                        setTotpBusy(false);
                      }
                    }}
                  >
                    确认重新生成
                  </button>
                </div>
              </div>
            )}

            {showTotpDisable && user.totp_enabled && (
              <div className="set-subpanel panel-anim">
                <div className="inline-form">
                  <input
                    className="input mono"
                    maxLength={9}
                    value={totpCodeDraft}
                    onChange={(e) => setTotpCodeDraft(sanitizeTotpOrRecovery(e.target.value))}
                    placeholder="输入 6 位动态码或 8 位恢复码"
                  />
                  <button
                    className="btn btn-sm btn-danger"
                    style={{ flexShrink: 0 }}
                    disabled={totpBusy || !isValidTotpOrRecovery(totpCodeDraft)}
                    onClick={async () => {
                      setTotpBusy(true);
                      try {
                        await hubTotpDisable(prefs.hubHttp, token, totpCodeDraft.trim());
                        setShowTotpDisable(false);
                        setTotpCodeDraft("");
                        setRecoveryCodesModal(null);
                        onUserUpdated({
                          ...user,
                          totp_enabled: false,
                          recovery_codes_remaining: 0,
                        });
                        onToast("已关闭两步验证");
                      } catch (e: unknown) {
                        onToast(e instanceof Error ? e.message : "关闭失败");
                      } finally {
                        setTotpBusy(false);
                      }
                    }}
                  >
                    确认关闭
                  </button>
                </div>
              </div>
            )}

            <div className="set-item">
              <div className="set-item-left">
                <span className="set-icon">
                  <KeyRound size={17} />
                </span>
                <div className="set-meta">
                  <div className="set-title">活跃登录会话</div>
                  <div className="set-sub">管理已登录设备</div>
                </div>
              </div>
              <button
                className="btn btn-sm"
                disabled={sessionsBusy}
                onClick={async () => {
                  if (showSessions) {
                    setShowSessions(false);
                    return;
                  }
                  setSessionsBusy(true);
                  try {
                    const res = await hubListSessions(prefs.hubHttp, token);
                    setSessionsList(res.sessions);
                    setShowSessions(true);
                  } catch (e: unknown) {
                    onToast(e instanceof Error ? e.message : "获取会话列表失败");
                  } finally {
                    setSessionsBusy(false);
                  }
                }}
              >
                {showSessions ? "收起" : "管理会话"}
              </button>
            </div>

            {showSessions && (
              <div className="set-subpanel panel-anim">
                {sessionsList.length === 0 ? (
                  <div className="set-sub">暂无其他活跃会话</div>
                ) : (
                  <div style={{ display: "flex", flexDirection: "column", gap: 6 }}>
                    {sessionsList.map((s) => (
                      <div
                        key={s.sid}
                        style={{
                          display: "flex",
                          alignItems: "center",
                          justifyContent: "space-between",
                          gap: 8,
                          fontSize: 12,
                        }}
                      >
                        <span>
                          会话 {s.sid.slice(0, 8)} · {new Date(s.created_at_ms).toLocaleString()}
                        </span>
                        <button
                          className="btn btn-sm btn-danger"
                          onClick={async () => {
                            try {
                              await hubRevokeSession(prefs.hubHttp, token, s.sid);
                              setSessionsList((prev) => prev.filter((x) => x.sid !== s.sid));
                              onToast(`已下线会话 ${s.sid.slice(0, 8)}`);
                            } catch (e: unknown) {
                              onToast(e instanceof Error ? e.message : "下线失败");
                            }
                          }}
                        >
                          下线
                        </button>
                      </div>
                    ))}
                  </div>
                )}
              </div>
            )}

            <div className="set-item">
              <div className="set-item-left">
                <span className="set-icon" style={{ color: "var(--red)" }}>
                  <Shield size={17} />
                </span>
                <div className="set-meta">
                  <div className="set-title">下线全部登录设备</div>
                  <div className="set-sub">退出所有设备（含本机）登录态</div>
                </div>
              </div>
              {confirmLogoutAll ? (
                <div className="set-item-right" style={{ gap: 8 }}>
                  <button
                    className="btn btn-sm"
                    disabled={logoutAllBusy}
                    onClick={() => setConfirmLogoutAll(false)}
                  >
                    取消
                  </button>
                  <button
                    className="btn btn-sm btn-danger"
                    disabled={logoutAllBusy}
                    onClick={async () => {
                      setLogoutAllBusy(true);
                      try {
                        await hubLogoutAll(prefs.hubHttp, token);
                        onLoggedOut();
                      } catch (e: unknown) {
                        onToast(e instanceof Error ? e.message : "操作失败");
                      } finally {
                        setLogoutAllBusy(false);
                      }
                    }}
                  >
                    {logoutAllBusy ? "处理中..." : "确认全部下线"}
                  </button>
                </div>
              ) : (
                <button
                  className="btn btn-sm btn-danger"
                  onClick={() => setConfirmLogoutAll(true)}
                >
                  全部下线
                </button>
              )}
            </div>
          </div>

          {/* 4. Device & Host Security Card */}
          <div className="set-card">
            <div className="set-item">
              <div className="set-item-left">
                <span className="set-icon">
                  <Lock size={18} />
                </span>
                <div className="set-meta">
                  <div className="set-title">客户端锁定 PIN</div>
                  <div className="set-sub">锁定时需密码解锁</div>
                </div>
              </div>
              <div className="set-item-right">
                <button
                  className={`switch ${prefs.clientLockEnabled ? "on" : ""}`}
                  onClick={() => void handleToggleClientLock()}
                  aria-label="客户端锁定"
                />
                <button
                  className="tb-icon-btn"
                  title="配置锁屏密码"
                  onClick={() => setShowLockConfig((v) => !v)}
                >
                  <ChevronDown
                    size={15}
                    style={{
                      transform: showLockConfig ? "rotate(180deg)" : "none",
                      transition: "transform 0.2s",
                    }}
                  />
                </button>
              </div>
            </div>

            {showLockConfig && (
              <div className="set-subpanel panel-anim">
                <div className="set-sub" style={{ marginBottom: 8 }}>
                  {prefs.clientLockPinHash
                    ? "输入当前密码修改或关闭锁定"
                    : "设置 4~16 位解锁密码"}
                </div>
                <div className="field-group" style={{ gap: 8 }}>
                  {prefs.clientLockPinHash && (
                    <input
                      className="input"
                      type="password"
                      value={lockCurPin}
                      onChange={(e) => setLockCurPin(e.target.value)}
                      placeholder="当前锁屏密码"
                      maxLength={16}
                    />
                  )}
                  <div className="inline-row">
                    <input
                      className="input"
                      type="password"
                      value={lockNewPin}
                      onChange={(e) => setLockNewPin(e.target.value)}
                      placeholder="新密码（4~16 位）"
                      maxLength={16}
                    />
                    <input
                      className="input"
                      type="password"
                      value={lockConfirmPin}
                      onChange={(e) => setLockConfirmPin(e.target.value)}
                      placeholder="确认新密码"
                      maxLength={16}
                    />
                  </div>
                  <div className="inline-row" style={{ justifyContent: "space-between" }}>
                    <div className="inline-row">
                      <button
                        className="btn btn-primary btn-sm"
                        disabled={lockBusy}
                        onClick={() => void handleSaveClientPin()}
                      >
                        {prefs.clientLockPinHash ? "更新并开启" : "保存并开启"}
                      </button>
                      {prefs.clientLockEnabled && (
                        <button className="btn btn-sm" onClick={onLockNow}>
                          <Lock size={12} /> 立即锁定
                        </button>
                      )}
                    </div>
                    {prefs.clientLockEnabled && (
                      <button
                        className="btn btn-danger btn-sm"
                        disabled={lockBusy}
                        onClick={() => void handleDisableClientLock()}
                      >
                        关闭锁定
                      </button>
                    )}
                  </div>
                </div>
              </div>
            )}

            <div className="set-item">
              <div className="set-item-left">
                <span className="set-icon">
                  <Monitor size={18} />
                </span>
                <div className="set-meta">
                  <div className="set-title">允许同账号设备控制</div>
                  <div className="set-sub">同账号免码直连</div>
                </div>
              </div>
              <div className="set-item-right">
                <button
                  className={`switch ${localInfo?.host_running ? "on" : ""}`}
                  onClick={() => void onToggleAllowHost()}
                  aria-label="允许同账号设备控制"
                />
              </div>
            </div>

            <div className="set-item">
              <div className="set-item-left">
                <span className="set-icon">
                  <ShieldCheck size={18} />
                </span>
                <div className="set-meta">
                  <div className="set-title">允许他人远程协助</div>
                  <div className="set-sub">关闭后拒绝协助连接</div>
                </div>
              </div>
              <div className="set-item-right">
                <button
                  className={`switch ${prefs.allowRemoteAssist ? "on" : ""}`}
                  onClick={() => {
                    const next = !prefs.allowRemoteAssist;
                    void onUpdatePrefs({ allowRemoteAssist: next }, true);
                    onToast(next ? "已允许他人远程协助" : "已暂停他人远程协助");
                  }}
                  aria-label="允许他人远程协助"
                />
              </div>
            </div>

            <div className="set-item set-item-indented">
              <div className="set-item-left">
                <div className="set-meta">
                  <div className="set-title">协助验证码策略</div>
                  <div className="set-sub mono">当前：{localInfo?.assist_code || "---"}</div>
                </div>
              </div>
              <div className="inline-row" style={{ gap: 8 }}>
                <select
                  className="uu-select"
                  value={prefs.assistAuthMode}
                  onChange={async (e) => {
                    const mode = e.target.value as AssistAuthMode;
                    if (mode === "custom_fixed") {
                      if (prefs.customAssistCode) {
                        try {
                          await native.setAssistCode(prefs.customAssistCode);
                          await onRefreshLocal();
                          await onUpdatePrefs({ assistAuthMode: mode }, true);
                          onToast("已切换至固定安全码");
                        } catch {
                          setShowCustomAssist(true);
                        }
                      } else {
                        setShowCustomAssist(true);
                        await onUpdatePrefs({ assistAuthMode: mode });
                      }
                    } else {
                      await native.refreshAssistCode().catch(() => {});
                      await onRefreshLocal();
                      await onUpdatePrefs({ assistAuthMode: mode }, true);
                      onToast("已切换为临时验证码");
                    }
                  }}
                >
                  <option value="temp_only">临时验证码</option>
                  <option value="custom_fixed">固定安全码</option>
                </select>
                <button
                  className="btn btn-sm"
                  title="自定义安全码"
                  onClick={() => {
                    if (!showCustomAssist && prefs.customAssistCode && !assistDraft) {
                      setAssistDraft(prefs.customAssistCode);
                    }
                    setShowCustomAssist((v) => !v);
                  }}
                >
                  自定义
                </button>
                <button
                  className="tb-icon-btn"
                  title="刷新临时验证码"
                  onClick={async () => {
                    try {
                      await native.refreshAssistCode();
                      await onRefreshLocal();
                      const nextMode =
                        prefs.assistAuthMode === "custom_fixed"
                          ? "temp_only"
                          : prefs.assistAuthMode;
                      await onUpdatePrefs({ assistAuthMode: nextMode }, true);
                      onToast("安全码已刷新");
                    } catch (e: unknown) {
                      onToast(e instanceof Error ? e.message : "刷新失败");
                    }
                  }}
                >
                  <RefreshCw size={14} />
                </button>
              </div>
            </div>

            {showCustomAssist && (
              <div className="set-subpanel panel-anim">
                <div className="inline-row">
                  <input
                    className="input mono"
                    value={assistDraft}
                    onChange={(e) => setAssistDraft(e.target.value)}
                    placeholder="4~16 位字母或数字安全码"
                    maxLength={16}
                  />
                  <button
                    className="btn btn-sm btn-primary"
                    style={{ flexShrink: 0 }}
                    onClick={async () => {
                      try {
                        const applied = await native.setAssistCode(assistDraft);
                        await onRefreshLocal();
                        await onUpdatePrefs(
                          { assistAuthMode: "custom_fixed", customAssistCode: applied },
                          true
                        );
                        setAssistDraft("");
                        setShowCustomAssist(false);
                        onToast("自定义安全码已生效");
                      } catch (e: unknown) {
                        onToast(String(e));
                      }
                    }}
                  >
                    应用
                  </button>
                </div>
              </div>
            )}

            <div className="set-item">
              <div className="set-item-left">
                <span className="set-icon">
                  <FolderOpen size={18} />
                </span>
                <div className="set-meta">
                  <div className="set-title">协助时允许文件互传</div>
                  <div className="set-sub">仅限他人协助生效</div>
                </div>
              </div>
              <div className="set-item-right">
                <button
                  className={`switch ${prefs.allowAssistFileTransfer ? "on" : ""}`}
                  onClick={() =>
                    void onUpdatePrefs(
                      { allowAssistFileTransfer: !prefs.allowAssistFileTransfer },
                      true
                    )
                  }
                  aria-label="协助时允许文件互传"
                />
              </div>
            </div>

            <div className="set-item">
              <div className="set-item-left">
                <span className="set-icon">
                  <EyeOff size={18} />
                </span>
                <div className="set-meta">
                  <div className="set-title">被控默认开启防窥隐私屏</div>
                  <div className="set-sub">防旁人窥视画面</div>
                </div>
              </div>
              <div className="set-item-right">
                <button
                  className="privacy-wp-pill"
                  onClick={() => setShowPrivacyWallpaperConfig((v) => !v)}
                  title="选择隐私屏保壁纸"
                >
                  <span>{getPrivacyWallpaperLabel(prefs.privacyWallpaper)}</span>
                  <ChevronDown
                    size={14}
                    style={{
                      transform: showPrivacyWallpaperConfig ? "rotate(180deg)" : "none",
                      transition: "transform 0.2s",
                    }}
                  />
                </button>
                <button
                  className={`switch ${prefs.privacyScreen ? "on" : ""}`}
                  onClick={() =>
                    void onUpdatePrefs({ privacyScreen: !prefs.privacyScreen }, true)
                  }
                  aria-label="防窥隐私屏"
                />
              </div>
            </div>

            {showPrivacyWallpaperConfig && (
              <div className="set-subpanel panel-anim">
                <div className="set-sub" style={{ marginBottom: 10 }}>
                  按 Ctrl+Alt+P 可随时解除隐私屏
                </div>
                <div className="privacy-wp-grid">
                  {PRIVACY_WALLPAPER_PRESETS.map((wp) => {
                    const active = prefs.privacyWallpaper === wp.id;
                    return (
                      <button
                        key={wp.id}
                        type="button"
                        className={`privacy-wp-card ${active ? "active" : ""}`}
                        onClick={() => {
                          void onUpdatePrefs({ privacyWallpaper: wp.id }, true);
                          onToast(`隐私壁纸已设为「${wp.label}」`);
                        }}
                      >
                        <div className="privacy-wp-thumb">
                          {wp.thumb ? (
                            <img src={wp.thumb} alt={wp.label} loading="lazy" />
                          ) : (
                            <div className="privacy-wp-solid-black">
                              <Lock size={15} />
                            </div>
                          )}
                          {active && (
                            <span className="privacy-wp-badge" aria-hidden="true">
                              <Check size={11} />
                            </span>
                          )}
                        </div>
                        <span className="privacy-wp-name">{wp.label}</span>
                      </button>
                    );
                  })}
                </div>
              </div>
            )}
          </div>
        </div>
      </div>
    </div>
  );
};
