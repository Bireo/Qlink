import React, { useCallback, useEffect, useState } from "react";
import QRCode from "qrcode";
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
  AnimatedCountdownRing,
  ArcSpinnerSvg,
  ArrowLeft,
  Eye,
  EyeOff,
  Mail,
  QlinkBrandSvg,
  Server,
  Smartphone,
} from "./AnimatedIcons";
import { validateHubHttpUrl } from "../utils/security";

interface LoginViewProps {
  hubHttp: string;
  hostname: string;
  resolvedTheme: "light" | "dark";
  onChangeHub: (url: string) => void;
  onSuccess: (token: string, user: AccountUser) => void;
  onToast: (msg: string) => void;
}

export const LoginView: React.FC<LoginViewProps> = ({
  hubHttp,
  hostname,
  resolvedTheme,
  onChangeHub,
  onSuccess,
  onToast,
}) => {
  const [tab, setTab] = useState<"otp" | "password">("otp");
  const [otpChannel, setOtpChannel] = useState<"sms" | "email">("sms");
  const [isRegister, setIsRegister] = useState(false);
  const [resetMode, setResetMode] = useState(false);

  const [account, setAccount] = useState("");
  const [code, setCode] = useState("");
  const [password, setPassword] = useState("");
  const [showPw, setShowPw] = useState(false);
  const [agreed, setAgreed] = useState(true);
  const [cooldown, setCooldown] = useState(0);
  const [busy, setBusy] = useState(false);
  const [sendingOtp, setSendingOtp] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [sentHint, setSentHint] = useState<string | null>(null);

  const [showServerPop, setShowServerPop] = useState(false);
  const [serverDraft, setServerDraft] = useState(hubHttp);

  const [qrId, setQrId] = useState<string | null>(null);
  const [qrSecret, setQrSecret] = useState<string | null>(null);
  const [qrDataUrl, setQrDataUrl] = useState<string | null>(null);
  const [qrState, setQrState] = useState<"loading" | "pending" | "scanned" | "expired">("loading");

  useEffect(() => {
    setServerDraft(hubHttp);
  }, [hubHttp]);

  useEffect(() => {
    if (cooldown <= 0) return;
    const t = setTimeout(() => setCooldown((c) => Math.max(0, c - 1)), 1000);
    return () => clearTimeout(t);
  }, [cooldown]);

  const loadFreshQr = useCallback(async () => {
    setQrState("loading");
    try {
      const created = await hubQrCreate(hubHttp, hostname || "Windows", "Windows");
      const dataUrl = await QRCode.toDataURL(created.qr_uri, {
        width: 152,
        margin: 1,
        color: { dark: "#13161B", light: "#FFFFFF" },
      });
      setQrId(created.qr_id);
      setQrSecret(created.poll_secret);
      setQrDataUrl(dataUrl);
      setQrState("pending");
    } catch {
      setQrState("expired");
    }
  }, [hubHttp, hostname]);

  useEffect(() => {
    void loadFreshQr();
  }, [loadFreshQr]);

  useEffect(() => {
    if (!qrId || !qrSecret || qrState === "expired" || qrState === "loading") return;
    const timer = setInterval(async () => {
      try {
        const st = await hubQrStatus(hubHttp, qrId, qrSecret);
        if (st.status === "scanned") {
          setQrState("scanned");
        } else if (st.status === "expired") {
          setQrState("expired");
        } else if (st.status === "confirmed" && st.token && st.user) {
          onSuccess(st.token, st.user);
        }
      } catch {
        // retry on next tick
      }
    }, 1500);
    return () => clearInterval(timer);
  }, [hubHttp, qrId, qrSecret, qrState, onSuccess]);

  const handleSendCode = async () => {
    const trimmed = account.trim();
    if (!trimmed) {
      setError(otpChannel === "sms" && !resetMode ? "请输入手机号" : "请输入手机号或邮箱");
      return;
    }
    setError(null);
    setSentHint(null);
    setSendingOtp(true);
    try {
      const channel = resetMode ? (trimmed.includes("@") ? "email" : "sms") : otpChannel;
      const res = await hubSendCode(hubHttp, trimmed, {
        channel,
        purpose: resetMode ? "reset" : "login",
      });
      setCooldown(60);
      const targetLabel = res.masked_target || trimmed;
      setSentHint(
        res.channel === "sms"
          ? `验证码已发送至 ${targetLabel}`
          : `验证码已发送至 ${targetLabel}`
      );
      onToast("验证码已发送");
    } catch (e: unknown) {
      setError(e instanceof Error ? e.message : "发送失败");
    } finally {
      setSendingOtp(false);
    }
  };

  const handleSubmit = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!agreed && !resetMode) {
      setError("请先同意服务条款与隐私政策");
      return;
    }
    setError(null);
    setBusy(true);
    try {
      const base = normalizeHttpBase(hubHttp);
      let res: { token: string; user: AccountUser };
      if (resetMode) {
        res = await hubResetPassword(base, account.trim(), code.trim(), password);
        onToast("密码已重置");
      } else if (tab === "otp") {
        res = await hubLoginCode(base, account.trim(), code.trim(), otpChannel);
      } else if (isRegister) {
        res = await hubRegister(base, account.trim(), password);
      } else {
        res = await hubLogin(base, account.trim(), password);
      }
      onSuccess(res.token, res.user);
    } catch (err: unknown) {
      const msg = err instanceof Error ? err.message : String(err);
      setError(msg.includes("Failed to fetch") ? "无法连接服务器，请检查网络" : msg);
    } finally {
      setBusy(false);
    }
  };

  return (
    <div className="login-stage">
      {/* Left QR Pane */}
      <div className="login-left">
        <div className="login-left-glow" />
        <div className="login-brand-lockup">
          <QlinkBrandSvg size={38} variant={resolvedTheme} />
          <h1>Qlink</h1>
        </div>

        <div className="qr-card">
          {qrDataUrl && <img src={qrDataUrl} alt="QR" />}
          {qrState === "loading" && (
            <div className="qr-overlay">
              <ArcSpinnerSvg size={22} color="#007aff" />
            </div>
          )}
          {qrState === "scanned" && (
            <div className="qr-overlay">
              <AnimatedCheckSvg size={28} color="#30d158" />
              <span>请在手机确认</span>
            </div>
          )}
          {qrState === "expired" && (
            <div className="qr-overlay">
              <span style={{ color: "#6e6e73" }}>二维码已失效</span>
              <button className="btn btn-primary btn-sm" onClick={() => void loadFreshQr()}>
                刷新
              </button>
            </div>
          )}
        </div>

        <div className="qr-caption">使用手机端 Qlink 扫码登录</div>
      </div>

      {/* Right Auth Form Pane */}
      <div className="login-right">
        {/* Server node configuration is strictly restricted to administrator accounts after sign-in (Req 9) */}

        <div className="login-form-wrap" key={resetMode ? "reset" : tab}>
          {resetMode ? (
            <>
              <button
                type="button"
                className="btn btn-sm"
                style={{ marginBottom: 14, border: "none", padding: "0 4px", background: "transparent" }}
                onClick={() => {
                  setResetMode(false);
                  setError(null);
                  setSentHint(null);
                }}
              >
                <ArrowLeft size={14} /> 返回登录
              </button>
              <div style={{ fontSize: 18, fontWeight: 600, marginBottom: 14 }}>重置密码</div>
            </>
          ) : (
            <div className="seg-control" style={{ gridTemplateColumns: "1fr 1fr" }}>
              <div
                className="seg-thumb"
                style={{
                  width: "calc(50% - 3px)",
                  transform: tab === "otp" ? "translateX(0%)" : "translateX(100%)",
                }}
              />
              <button
                type="button"
                className={`seg-btn ${tab === "otp" ? "active" : ""}`}
                onClick={() => {
                  setTab("otp");
                  setError(null);
                  setSentHint(null);
                }}
              >
                验证码登录
              </button>
              <button
                type="button"
                className={`seg-btn ${tab === "password" ? "active" : ""}`}
                onClick={() => {
                  setTab("password");
                  setError(null);
                  setSentHint(null);
                }}
              >
                密码登录
              </button>
            </div>
          )}

          {!resetMode && tab === "otp" && (
            <div className="channel-pills">
              <button
                type="button"
                className={`chip-btn ${otpChannel === "sms" ? "active" : ""}`}
                onClick={() => {
                  setOtpChannel("sms");
                  setError(null);
                  setSentHint(null);
                }}
              >
                <Smartphone size={13} /> 短信验证
              </button>
              <button
                type="button"
                className={`chip-btn ${otpChannel === "email" ? "active" : ""}`}
                onClick={() => {
                  setOtpChannel("email");
                  setError(null);
                  setSentHint(null);
                }}
              >
                <Mail size={13} /> 邮箱验证
              </button>
            </div>
          )}

          {error && <div className="form-error">{error}</div>}

          <form onSubmit={handleSubmit} className="field-group">
            <div className="apple-input-box">
              <input
                value={account}
                onChange={(e) => setAccount(e.target.value)}
                placeholder={
                  resetMode
                    ? "手机号或邮箱"
                    : tab === "otp"
                      ? otpChannel === "sms"
                        ? "手机号"
                        : "邮箱地址"
                      : "手机号、邮箱或账号"
                }
                autoFocus
                required
              />
            </div>

            {(tab === "otp" || resetMode) && (
              <>
                <div className="apple-input-box">
                  <input
                    value={code}
                    onChange={(e) => setCode(e.target.value.replace(/\D/g, "").slice(0, 6))}
                    placeholder="6 位验证码"
                    maxLength={6}
                    required
                  />
                  <button
                    type="button"
                    className="otp-send-btn"
                    disabled={cooldown > 0 || sendingOtp}
                    onClick={() => void handleSendCode()}
                  >
                    {cooldown > 0 ? (
                      <AnimatedCountdownRing seconds={cooldown} />
                    ) : sendingOtp ? (
                      <span className="inline-row" style={{ gap: 5 }}>
                        <ArcSpinnerSvg size={12} /> 发送中
                      </span>
                    ) : (
                      "获取验证码"
                    )}
                  </button>
                </div>
                {sentHint && <div className="form-hint">{sentHint}</div>}
              </>
            )}

            {(tab === "password" || resetMode) && (
              <div className="apple-input-box">
                <input
                  type={showPw ? "text" : "password"}
                  value={password}
                  onChange={(e) => setPassword(e.target.value)}
                  placeholder={resetMode ? "新密码（至少 6 位）" : isRegister ? "设置密码（至少 6 位）" : "密码"}
                  required
                />
                <button
                  type="button"
                  className="tb-icon-btn"
                  style={{ width: 26, height: 26 }}
                  onClick={() => setShowPw((v) => !v)}
                  tabIndex={-1}
                >
                  {showPw ? <EyeOff size={14} /> : <Eye size={14} />}
                </button>
              </div>
            )}

            <button
              type="submit"
              className="btn btn-primary"
              disabled={busy}
              style={{ width: "100%", height: 42, fontSize: 14.5, fontWeight: 600, marginTop: 4 }}
            >
              {busy ? (
                <span className="inline-row" style={{ gap: 7 }}>
                  <ArcSpinnerSvg size={15} color="#ffffff" /> 请稍候
                </span>
              ) : resetMode ? (
                "确认重置"
              ) : tab === "otp" ? (
                "登录"
              ) : isRegister ? (
                "注册并登录"
              ) : (
                "登录"
              )}
            </button>

            {!resetMode && tab === "password" && (
              <div
                className="inline-row"
                style={{ justifyContent: "space-between", marginTop: 4 }}
              >
                <button
                  type="button"
                  style={{
                    border: "none",
                    background: "transparent",
                    color: "var(--text-secondary)",
                    fontSize: 13,
                    cursor: "pointer",
                  }}
                  onClick={() => {
                    setResetMode(true);
                    setError(null);
                    setSentHint(null);
                  }}
                >
                  忘记密码
                </button>
                <button
                  type="button"
                  style={{
                    border: "none",
                    background: "transparent",
                    color: "var(--accent)",
                    fontSize: 13,
                    fontWeight: 600,
                    cursor: "pointer",
                  }}
                  onClick={() => {
                    setIsRegister((v) => !v);
                    setError(null);
                  }}
                >
                  {isRegister ? "已有账号" : "创建账号"}
                </button>
              </div>
            )}

            {!resetMode && (
              <label
                style={{
                  display: "flex",
                  alignItems: "center",
                  gap: 8,
                  fontSize: 12.5,
                  color: "var(--text-secondary)",
                  marginTop: 6,
                  cursor: "pointer",
                }}
              >
                <input
                  type="checkbox"
                  checked={agreed}
                  onChange={(e) => setAgreed(e.target.checked)}
                />
                <span>同意《用户协议》与《隐私政策》</span>
              </label>
            )}
          </form>
        </div>
      </div>
    </div>
  );
};
