import React, { useEffect, useLayoutEffect, useRef, useState } from "react";
import { serialPoll } from "../utils/serialPoll";
import {
  AccountUser,
  DEFAULT_HUB_HTTP,
  hubLogin,
  hubLoginCode,
  hubQrCreate,
  hubQrStatus,
  hubRegister,
  hubResetPassword,
  hubSendCode,
  normalizeHttpBase,
} from "../api/hub";
import {
  AnimatedCheckSvg,
  ArcSpinnerSvg,
  Eye,
  EyeOff,
  QlinkBrandSvg,
  X,
} from "./AnimatedIcons";
import { validateHubHttpUrl } from "../utils/security";
import {
  QLINK_LEGAL_META,
  QLINK_PRIVACY_POLICY,
  QLINK_USER_AGREEMENT,
} from "../data/legalDocs";

type AuthMode = "otp" | "register" | "password" | "reset";
type LegalDoc = "terms" | "privacy" | null;

interface LoginViewProps {
  hubHttp: string;
  hostname: string;
  resolvedTheme: "light" | "dark";
  windowControls?: React.ReactNode;
  onChangeHub: (url: string) => void;
  onSuccess: (token: string, user: AccountUser) => void;
  onToast: (msg: string) => void;
}

function validateEmailOnly(raw: string): string | null {
  const v = raw.trim();
  if (!v) return "请输入邮箱地址";
  const digits = v.replace(/[\s-]/g, "");
  if (/^(1[3-9]\d{9}|\+[1-9]\d{7,14})$/.test(digits)) {
    return "手机号登录暂已下线，请使用邮箱登录";
  }
  if (!/^[^\s@]+@[^\s@]+\.[^\s@]+$/.test(v)) {
    return "请输入有效的邮箱地址";
  }
  return null;
}

export const LoginView: React.FC<LoginViewProps> = ({
  hubHttp,
  hostname,
  resolvedTheme,
  windowControls,
  onChangeHub,
  onSuccess,
  onToast,
}) => {
  const [mode, setMode] = useState<AuthMode>("otp");
  const [account, setAccount] = useState("");
  const [code, setCode] = useState("");
  const [password, setPassword] = useState("");
  const [totpCode, setTotpCode] = useState("");
  const [needTotp, setNeedTotp] = useState(false);
  const [showPw, setShowPw] = useState(false);
  const [agreed, setAgreed] = useState(true);
  const [cooldown, setCooldown] = useState(0);
  const [busy, setBusy] = useState(false);
  const [sendingOtp, setSendingOtp] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [sentHint, setSentHint] = useState<string | null>(null);
  const [legalDoc, setLegalDoc] = useState<LegalDoc>(null);

  const [showServerModal, setShowServerModal] = useState(false);
  const [serverDraft, setServerDraft] = useState(hubHttp);

  const [qrGeneration, setQrGeneration] = useState(0);
  const completeQr = useRef(onSuccess);
  useLayoutEffect(() => { completeQr.current = onSuccess; }, [onSuccess]);
  const [qrDataUrl, setQrDataUrl] = useState<string | null>(null);
  const [qrState, setQrState] = useState<"loading" | "pending" | "scanned" | "expired">("loading");

  useEffect(() => {
    setServerDraft(hubHttp);
  }, [hubHttp]);

  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.ctrlKey && e.shiftKey && e.key.toLowerCase() === "s") {
        e.preventDefault();
        setShowServerModal((v) => !v);
      } else if (e.key === "Escape") {
        setLegalDoc(null);
        setShowServerModal(false);
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, []);

  useEffect(() => {
    if (cooldown <= 0) return;
    const t = setTimeout(() => setCooldown((c) => Math.max(0, c - 1)), 1000);
    return () => clearTimeout(t);
  }, [cooldown]);

  // Keep creation, rendering and polling in the same generation. Switching
  // servers, refreshing or leaving the view retires every pending callback.
  const loadFreshQr = () => setQrGeneration(current => current + 1);
  useLayoutEffect(() => {
    let active = true;
    let stop: (() => void) | undefined;
    setQrState("loading");
    setQrDataUrl(null);
    async function prepare() {
      try {
        const [{ default: qr }, created] = await Promise.all([
          import("qrcode"),
          hubQrCreate(hubHttp, hostname || "Windows", "Windows"),
        ]);
        if (!active) return;
        const dataUrl = await qr.toDataURL(created.qr_uri, {
          width: 176,
          margin: 1,
          color: { dark: "#111318", light: "#FFFFFF" },
        });
        if (!active) return;
        setQrDataUrl(dataUrl);
        setQrState("pending");
        stop = serialPoll(
          () => hubQrStatus(hubHttp, created.qr_id, created.poll_secret),
          st => {
            if (st.status === "expired") {
              setQrState("expired");
              return "stop";
            }
            if (st.status === "confirmed" && st.token && st.user) {
              completeQr.current(st.token, st.user);
              return "stop";
            }
            if (st.status === "scanned") setQrState("scanned");
            return "again";
          },
          1500,
        );
      } catch {
        if (active) setQrState("expired");
      }
    }
    // A discarded first mount in React's StrictMode should not issue a request.
    queueMicrotask(() => { if (active) void prepare(); });
    return () => {
      active = false;
      stop?.();
    };
  }, [hubHttp, hostname, qrGeneration]);

  const switchMode = (next: AuthMode) => {
    setMode(next);
    setError(null);
    setSentHint(null);
    setCode("");
    setPassword("");
    setTotpCode("");
    setNeedTotp(false);
    setShowPw(false);
  };

  const isTotpChallengeError = (msg: string) =>
    msg.includes("TOTP_REQUIRED") ||
    msg.includes("动态验证码") ||
    msg.includes("两步验证") ||
    msg.includes("2FA");

  const isValidTotpOrRecovery = (raw: string) => {
    const v = raw.trim();
    return /^\d{6}$/.test(v) || /^[A-Za-z0-9]{4}-?[A-Za-z0-9]{4}$/.test(v);
  };

  const handleSendCode = async () => {
    const trimmed = account.trim();
    const invalid = validateEmailOnly(trimmed);
    if (invalid) {
      setError(invalid);
      return;
    }
    setError(null);
    setSentHint(null);
    setSendingOtp(true);
    try {
      const res = await hubSendCode(hubHttp, trimmed, {
        channel: "email",
        purpose: mode === "reset" ? "reset" : "login",
      });
      setCooldown(60);
      const targetText = res.masked_target || trimmed;
      const msg = `验证码已发送至邮箱 ${targetText}`;
      setSentHint(msg);
      onToast(msg);
    } catch (err: unknown) {
      setError(err instanceof Error ? err.message : "验证码发送失败");
    } finally {
      setSendingOtp(false);
    }
  };

  const handleSubmit = async (e: React.FormEvent) => {
    e.preventDefault();
    setError(null);
    if (!agreed) {
      setError("请先阅读并同意《用户协议》与《隐私政策》");
      return;
    }

    const base = normalizeHttpBase(hubHttp);
    const trimmed = account.trim();

    if (mode === "otp") {
      const invalid = validateEmailOnly(trimmed);
      if (invalid) {
        setError(invalid);
        return;
      }
      if (!/^\d{6}$/.test(code.trim())) {
        setError("请输入 6 位数字验证码");
        return;
      }
      if (needTotp && !isValidTotpOrRecovery(totpCode)) {
        setError("请输入 6 位动态码或 8 位恢复码");
        return;
      }
      setBusy(true);
      try {
        const res = await hubLoginCode(
          base,
          trimmed,
          code.trim(),
          "email",
          totpCode.trim() || undefined
        );
        onSuccess(res.token, res.user);
      } catch (err: unknown) {
        const msg = err instanceof Error ? err.message : "登录失败，请检查验证码";
        if (isTotpChallengeError(msg)) {
          setNeedTotp(true);
        }
        setError(msg.replace(/^TOTP_REQUIRED:\s*/, ""));
      } finally {
        setBusy(false);
      }
      return;
    }

    if (mode === "register") {
      const invalid = validateEmailOnly(trimmed);
      if (invalid) {
        setError(invalid);
        return;
      }
      if (!/^\d{6}$/.test(code.trim())) {
        setError("请输入 6 位数字验证码");
        return;
      }
      if (password.length < 8) {
        setError("请设置至少 8 位密码");
        return;
      }
      setBusy(true);
      try {
        const res = await hubRegister(base, trimmed, password, undefined, {
          code: code.trim(),
          channel: "email",
        });
        onToast("账号创建成功，欢迎使用 Qlink");
        onSuccess(res.token, res.user);
      } catch (err: unknown) {
        setError(err instanceof Error ? err.message : "注册失败，请重试");
      } finally {
        setBusy(false);
      }
      return;
    }

    if (mode === "password") {
      if (!trimmed) {
        setError("请输入邮箱或用户名");
        return;
      }
      if (!password) {
        setError("请输入密码");
        return;
      }
      if (needTotp && !isValidTotpOrRecovery(totpCode)) {
        setError("请输入 6 位动态码或 8 位恢复码");
        return;
      }
      setBusy(true);
      try {
        const res = await hubLogin(base, trimmed, password, totpCode.trim() || undefined);
        onSuccess(res.token, res.user);
      } catch (err: unknown) {
        const msg = err instanceof Error ? err.message : "账号或密码错误";
        if (isTotpChallengeError(msg)) {
          setNeedTotp(true);
        }
        setError(msg.replace(/^TOTP_REQUIRED:\s*/, ""));
      } finally {
        setBusy(false);
      }
      return;
    }

    // mode === "reset"
    const invalid = validateEmailOnly(trimmed);
    if (invalid) {
      setError(invalid);
      return;
    }
    if (!/^\d{6}$/.test(code.trim())) {
      setError("请输入 6 位数字验证码");
      return;
    }
    if (password.length < 8) {
      setError("请设置至少 8 位新密码");
      return;
    }
    if (needTotp && !isValidTotpOrRecovery(totpCode)) {
      setError("请输入 6 位动态码或 8 位恢复码");
      return;
    }
    setBusy(true);
    try {
      const res = await hubResetPassword(
        base,
        trimmed,
        code.trim(),
        password,
        totpCode.trim() || undefined
      );
      onToast("密码已重置并自动登录");
      onSuccess(res.token, res.user);
    } catch (err: unknown) {
      const msg = err instanceof Error ? err.message : "重置密码失败";
      if (isTotpChallengeError(msg)) {
        setNeedTotp(true);
      }
      setError(msg.replace(/^TOTP_REQUIRED:\s*/, ""));
    } finally {
      setBusy(false);
    }
  };

  const saveServer = () => {
    const check = validateHubHttpUrl(serverDraft);
    if (!check.ok) {
      onToast(check.error);
      return;
    }
    onChangeHub(check.value);
    setShowServerModal(false);
    onToast("已切换中继服务器");
  };

  const heading =
    mode === "register"
      ? "创建账号"
      : mode === "reset"
        ? "重置密码"
        : "登录";

  const subheading =
    mode === "register"
      ? "使用邮箱注册 Qlink"
      : mode === "password"
        ? "使用邮箱或账号密码继续"
        : mode === "reset"
          ? "验证邮箱后设置新密码"
          : "使用邮箱验证码登录";

  const primaryLabel =
    mode === "register"
      ? "注册"
      : mode === "reset"
        ? "确认重置"
        : "登录";

  return (
    <div className="login-stage">
      {/* Full-width invisible top drag bar */}
      <div className="login-drag-strip" data-tauri-drag-region />

      {/* Top-right floating window controls (- and x) */}
      {windowControls && <div className="login-win-controls">{windowControls}</div>}

      {/* Left Pane: Soft Frosted Ice-Blue QR Login */}
      <aside className="login-left" data-tauri-drag-region>
        <div className="login-left-glow" />

        <div className="login-left-inner">
          <div
            className="login-brand-lockup"
            onDoubleClick={() => setShowServerModal(true)}
            title="Qlink"
          >
            <QlinkBrandSvg size={40} variant={resolvedTheme} animated={false} />
            <h1>Qlink</h1>
          </div>

          <div
            className="qr-card"
            title="点击二维码刷新"
            onClick={() => {
              if (qrState !== "loading") {
                loadFreshQr();
                onToast("正在刷新登录二维码...");
              }
            }}
            style={{ cursor: qrState === "loading" ? "wait" : "pointer" }}
          >
            {qrDataUrl ? (
              <img src={qrDataUrl} alt="Qlink 扫码登录二维码" draggable={false} />
            ) : (
              <div className="qr-placeholder">
                <ArcSpinnerSvg size={22} color="#007AFF" />
              </div>
            )}

            {qrState === "scanned" && (
              <div className="qr-overlay">
                <AnimatedCheckSvg size={32} color="#34C759" />
                <span style={{ color: "#1d1d1f" }}>已扫描</span>
                <span style={{ fontSize: 12, color: "#6e6e73", fontWeight: 400 }}>
                  请在手机端确认登录
                </span>
              </div>
            )}

            {qrState === "expired" && (
              <div className="qr-overlay">
                <span style={{ fontSize: 13 }}>二维码已失效</span>
                <button
                  type="button"
                  className="qr-refresh-pill"
                  onClick={(e) => {
                    e.stopPropagation();
                    loadFreshQr();
                  }}
                >
                  点击刷新
                </button>
              </div>
            )}
          </div>

          <p className="qr-caption">使用手机端 Qlink 扫码登录 · 点击二维码刷新</p>
        </div>
      </aside>

      {/* Right Pane: Pure Minimal Apple Auth Form */}
      <main className="login-right">
        <div className="login-form-area">
          <div className="login-form-wrap" key={mode}>
            <div className="login-header">
              <h2>{heading}</h2>
              <p>{subheading}</p>
            </div>

            <form className="login-form" onSubmit={handleSubmit} noValidate>
              {/* Unified Apple Grouped Rounded Input Card */}
              <div className="login-grouped-card">
                <div className="login-grouped-row">
                  <input
                    type={mode === "password" ? "text" : "email"}
                    autoComplete="username"
                    placeholder={
                      mode === "password" ? "邮箱或用户名" : "请输入邮箱地址"
                    }
                    value={account}
                    onChange={(e) => {
                      setAccount(e.target.value);
                      if (error) setError(null);
                    }}
                  />
                </div>

                {(mode === "otp" || mode === "register" || mode === "reset") && (
                  <div className="login-grouped-row">
                    <input
                      type="text"
                      inputMode="numeric"
                      autoComplete="one-time-code"
                      maxLength={6}
                      placeholder="验证码"
                      value={code}
                      onChange={(e) => {
                        setCode(e.target.value.replace(/\D/g, "").slice(0, 6));
                        if (error) setError(null);
                      }}
                    />
                    <span className="login-row-vdivider" aria-hidden="true" />
                    <button
                      type="button"
                      className="login-otp-action"
                      disabled={cooldown > 0 || sendingOtp}
                      onClick={() => void handleSendCode()}
                    >
                      {sendingOtp ? (
                        <ArcSpinnerSvg size={14} color="currentColor" />
                      ) : cooldown > 0 ? (
                        `${cooldown}s`
                      ) : (
                        "获取验证码"
                      )}
                    </button>
                  </div>
                )}

                {(mode === "register" || mode === "password" || mode === "reset") && (
                  <div className="login-grouped-row">
                    <input
                      type={showPw ? "text" : "password"}
                      autoComplete={
                        mode === "password" ? "current-password" : "new-password"
                      }
                      placeholder={
                        mode === "password"
                          ? "密码"
                          : mode === "reset"
                            ? "设置新密码（至少 8 位）"
                            : "设置密码（至少 8 位）"
                      }
                      value={password}
                      onChange={(e) => {
                        setPassword(e.target.value);
                        if (error) setError(null);
                      }}
                    />
                    <button
                      type="button"
                      className="login-eye-btn"
                      aria-label={showPw ? "隐藏密码" : "显示密码"}
                      onClick={() => setShowPw((v) => !v)}
                    >
                      {showPw ? <Eye size={17} /> : <EyeOff size={17} />}
                    </button>
                  </div>
                )}

                {(mode === "password" || mode === "otp" || mode === "reset") && needTotp && (
                  <div className="login-grouped-row">
                    <input
                      type="text"
                      inputMode="text"
                      autoComplete="one-time-code"
                      maxLength={9}
                      placeholder="6 位动态码或 8 位恢复码"
                      value={totpCode}
                      onChange={(e) => {
                        setTotpCode(
                          e.target.value
                            .replace(/[^0-9A-Za-z-]/g, "")
                            .toUpperCase()
                            .slice(0, 9)
                        );
                        if (error) setError(null);
                      }}
                    />
                  </div>
                )}
              </div>

              {(error || sentHint) && (
                <div className={`login-feedback ${error ? "error" : "info"}`}>
                  {error || sentHint}
                </div>
              )}

              <button
                type="submit"
                className="login-primary-btn"
                disabled={busy}
              >
                {busy && <ArcSpinnerSvg size={15} color="#ffffff" />}
                <span>{primaryLabel}</span>
              </button>

              {/* Mode Switch Links */}
              <div className="login-links-row">
                {mode === "otp" && (
                  <>
                    <button
                      type="button"
                      className="login-link-btn"
                      onClick={() => switchMode("password")}
                    >
                      使用密码登录
                    </button>
                    <span className="login-link-sep" aria-hidden="true" />
                    <button
                      type="button"
                      className="login-link-btn"
                      onClick={() => switchMode("register")}
                    >
                      创建账号
                    </button>
                  </>
                )}

                {mode === "register" && (
                  <span className="login-link-muted">
                    已有账号？
                    <button
                      type="button"
                      className="login-link-btn"
                      onClick={() => switchMode("otp")}
                    >
                      返回登录
                    </button>
                  </span>
                )}

                {mode === "password" && (
                  <>
                    <button
                      type="button"
                      className="login-link-btn"
                      onClick={() => switchMode("otp")}
                    >
                      使用验证码登录
                    </button>
                    <span className="login-link-sep" aria-hidden="true" />
                    <button
                      type="button"
                      className="login-link-btn"
                      onClick={() => switchMode("register")}
                    >
                      创建账号
                    </button>
                    <span className="login-link-sep" aria-hidden="true" />
                    <button
                      type="button"
                      className="login-link-btn"
                      onClick={() => switchMode("reset")}
                    >
                      忘记密码
                    </button>
                  </>
                )}

                {mode === "reset" && (
                  <button
                    type="button"
                    className="login-link-btn"
                    onClick={() => switchMode("password")}
                  >
                    返回登录
                  </button>
                )}
              </div>
            </form>
          </div>
        </div>

        {/* Bottom-Anchored Agreement Bar */}
        <footer className="login-agreement">
          <button
            type="button"
            role="checkbox"
            aria-checked={agreed}
            className={`login-checkbox ${agreed ? "checked" : ""}`}
            onClick={() => {
              setAgreed((v) => !v);
              if (error) setError(null);
            }}
          >
            {agreed && (
              <svg width="10" height="10" viewBox="0 0 12 12" fill="none">
                <path
                  d="M2.2 6.3L4.8 8.9L9.8 3.3"
                  stroke="#FFFFFF"
                  strokeWidth="1.9"
                  strokeLinecap="round"
                  strokeLinejoin="round"
                />
              </svg>
            )}
          </button>
          <span className="login-agreement-text">
            同意
            <button
              type="button"
              className="login-legal-link"
              onClick={() => setLegalDoc("terms")}
            >
              《用户协议》
            </button>
            与
            <button
              type="button"
              className="login-legal-link"
              onClick={() => setLegalDoc("privacy")}
            >
              《隐私政策》
            </button>
          </span>
        </footer>
      </main>

      {/* Full Major-Vendor Legal Document Modal */}
      {legalDoc && (() => {
        const doc = legalDoc === "terms" ? QLINK_USER_AGREEMENT : QLINK_PRIVACY_POLICY;
        return (
          <div className="login-modal-backdrop" onClick={() => setLegalDoc(null)}>
            <div
              className="login-modal-card"
              style={{ maxWidth: 560 }}
              onClick={(e) => e.stopPropagation()}
            >
              <div className="login-modal-head">
                <div>
                  <h3>{doc.title}</h3>
                  <div style={{ fontSize: 11, color: "var(--text-tertiary)", marginTop: 2 }}>
                    生效日期：{doc.effectiveDate} · {QLINK_LEGAL_META.operator}
                  </div>
                </div>
                <button
                  type="button"
                  className="tb-icon-btn"
                  aria-label="关闭"
                  onClick={() => setLegalDoc(null)}
                >
                  <X size={15} />
                </button>
              </div>
              <div className="login-modal-body" style={{ maxHeight: "56vh", overflowY: "auto" }}>
                <p style={{ color: "var(--text-secondary)", fontSize: 12.5 }}>{doc.summary}</p>
                {doc.sections.map((sec) => (
                  <div key={sec.heading} style={{ marginTop: 12 }}>
                    <p style={{ fontWeight: 600, marginBottom: 4 }}>{sec.heading}</p>
                    {sec.paragraphs.map((p, i) => (
                      <p key={i} style={{ marginBottom: 6, lineHeight: 1.65 }}>
                        {p}
                      </p>
                    ))}
                  </div>
                ))}
              </div>
              <div className="login-modal-foot" style={{ display: "flex", justifyContent: "space-between", alignItems: "center", gap: 10 }}>
                <button
                  type="button"
                  className="login-legal-link"
                  onClick={() => setLegalDoc(legalDoc === "terms" ? "privacy" : "terms")}
                >
                  切换查看{legalDoc === "terms" ? "《隐私保护指引》" : "《软件许可及服务协议》"}
                </button>
                <button
                  type="button"
                  className="login-primary-btn compact"
                  onClick={() => {
                    setAgreed(true);
                    setLegalDoc(null);
                  }}
                >
                  我已阅读并同意
                </button>
              </div>
            </div>
          </div>
        );
      })()}

      {/* Hidden Advanced Server Switcher (Double-click "Qlink" or Ctrl+Shift+S) */}
      {showServerModal && (
        <div
          className="login-modal-backdrop"
          onClick={() => setShowServerModal(false)}
        >
          <div
            className="login-modal-card server-modal"
            onClick={(e) => e.stopPropagation()}
          >
            <div className="login-modal-head">
              <h3>中继服务器地址</h3>
              <button
                type="button"
                className="tb-icon-btn"
                aria-label="关闭"
                onClick={() => setShowServerModal(false)}
              >
                <X size={15} />
              </button>
            </div>
            <div className="login-modal-body">
              <div className="login-grouped-card">
                <div className="login-grouped-row">
                  <input
                    type="text"
                    value={serverDraft}
                    onChange={(e) => setServerDraft(e.target.value)}
                    placeholder={DEFAULT_HUB_HTTP}
                  />
                </div>
              </div>
            </div>
            <div className="login-modal-foot row">
              <button
                type="button"
                className="login-secondary-btn"
                onClick={() => setServerDraft(DEFAULT_HUB_HTTP)}
              >
                恢复默认
              </button>
              <button
                type="button"
                className="login-primary-btn compact"
                onClick={saveServer}
              >
                应用
              </button>
            </div>
          </div>
        </div>
      )}
    </div>
  );
};
