//! Multi-provider Email & SMS OTP dispatchers and in-memory OTP verification store
//! for self-hosted `qlink-hub` (zero extra external HTTP/SMTP crate dependencies).
//!
//! Supported Email Providers:
//!   1. SMTP over Implicit TLS (port 465) or STARTTLS (port 587) — QQ Mail, 163 Mail, Aliyun DirectMail/Enterprise Mail, Gmail
//!   2. Resend REST API (`RESEND_API_KEY`)
//!   3. Brevo REST API (`BREVO_API_KEY`)
//!   4. Custom Email Webhook (`EMAIL_WEBHOOK_URL`)
//!
//! Supported SMS Providers:
//!   1. Aliyun Dysmsapi (`ALIYUN_ACCESS_KEY_ID`, `ALIYUN_ACCESS_KEY_SECRET`, `ALIYUN_SMS_SIGN_NAME`, `ALIYUN_SMS_TEMPLATE_CODE`)
//!   2. Tencent Cloud SMS (`TENCENT_SECRET_ID`, `TENCENT_SECRET_KEY`, `TENCENT_SMS_APP_ID`, `TENCENT_SMS_SIGN_NAME`, `TENCENT_SMS_TEMPLATE_ID`)
//!   3. Custom SMS Webhook (`SMS_WEBHOOK_URL`)

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{anyhow, Result};
use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use rand::RngCore;
use rustls::pki_types::ServerName;
use sha2::{Digest, Sha256};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio::time::{timeout, Duration};
use tokio_rustls::TlsConnector;

pub const OTP_TTL_MS: u64 = 5 * 60 * 1000;
pub const OTP_COOLDOWN_MS: u64 = 30 * 1000;
pub const OTP_MAX_ATTEMPTS: u32 = 5;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OtpChannel {
    Email,
    Sms,
}

impl OtpChannel {
    pub fn as_str(&self) -> &'static str {
        match self {
            OtpChannel::Email => "email",
            OtpChannel::Sms => "sms",
        }
    }

    pub fn parse(raw: Option<&str>) -> Option<Self> {
        match raw.map(str::trim).map(str::to_ascii_lowercase).as_deref() {
            Some("email") => Some(OtpChannel::Email),
            Some("sms") => Some(OtpChannel::Sms),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OtpPurpose {
    Login,
    Reset,
    Bind,
}

impl OtpPurpose {
    pub fn as_str(&self) -> &'static str {
        match self {
            OtpPurpose::Login => "login",
            OtpPurpose::Reset => "reset",
            OtpPurpose::Bind => "bind",
        }
    }

    pub fn parse(raw: Option<&str>) -> Self {
        match raw.map(str::trim).map(str::to_ascii_lowercase).as_deref() {
            Some("reset") => OtpPurpose::Reset,
            Some("bind") => OtpPurpose::Bind,
            _ => OtpPurpose::Login,
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            OtpPurpose::Login => "登录/注册验证",
            OtpPurpose::Reset => "重置密码验证",
            OtpPurpose::Bind => "绑定账号验证",
        }
    }
}

#[derive(Clone, Debug)]
pub struct ClassifiedTarget {
    pub channel: OtpChannel,
    pub normalized: String,
    pub plain_phone: Option<String>,
    pub masked: String,
}

pub fn mask_email(email: &str) -> String {
    let Some((local, domain)) = email.split_once('@') else {
        return "***".into();
    };
    let prefix: String = if local.chars().count() <= 2 {
        local.chars().take(1).collect()
    } else {
        local.chars().take(2).collect()
    };
    format!("{prefix}***@{domain}")
}

pub fn mask_phone(e164: &str) -> String {
    let digits: String = e164.chars().filter(|c| c.is_ascii_digit()).collect();
    if digits.len() >= 11 {
        let tail = &digits[digits.len() - 11..];
        format!("{}****{}", &tail[..3], &tail[7..])
    } else if digits.len() >= 6 {
        format!("{}****{}", &digits[..2], &digits[digits.len() - 2..])
    } else {
        "***".into()
    }
}

pub fn classify_otp_target(
    raw: &str,
    preferred: Option<OtpChannel>,
) -> Result<ClassifiedTarget> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.contains(['\r', '\n', '\0']) {
        return Err(anyhow!("请输入有效的手机号或邮箱"));
    }

    if trimmed.contains('@') {
        if preferred == Some(OtpChannel::Sms) {
            return Err(anyhow!("请输入有效的手机号"));
        }
        let lower = trimmed.to_ascii_lowercase();
        let Some((local, domain)) = lower.split_once('@') else {
            return Err(anyhow!("邮箱格式不正确"));
        };
        if lower.len() > 128
            || local.is_empty()
            || local.len() > 64
            || domain.len() < 3
            || !domain.contains('.')
            || domain.starts_with('.')
            || domain.ends_with('.')
            || lower.contains(' ')
        {
            return Err(anyhow!("邮箱格式不正确"));
        }
        return Ok(ClassifiedTarget {
            channel: OtpChannel::Email,
            masked: mask_email(&lower),
            normalized: lower,
            plain_phone: None,
        });
    }

    if preferred == Some(OtpChannel::Email) {
        return Err(anyhow!("请输入有效的邮箱地址"));
    }

    let compact: String = trimmed
        .chars()
        .filter(|c| !matches!(c, ' ' | '-' | '(' | ')'))
        .collect();

    if compact.len() == 11
        && compact.starts_with('1')
        && compact.chars().nth(1).is_some_and(|c| ('3'..='9').contains(&c))
        && compact.chars().all(|c| c.is_ascii_digit())
    {
        let normalized = format!("+86{compact}");
        return Ok(ClassifiedTarget {
            channel: OtpChannel::Sms,
            masked: mask_phone(&normalized),
            normalized,
            plain_phone: Some(compact),
        });
    }

    if compact.len() == 14
        && compact.starts_with("+861")
        && compact.chars().nth(4).is_some_and(|c| ('3'..='9').contains(&c))
        && compact[1..].chars().all(|c| c.is_ascii_digit())
    {
        let plain = compact[3..].to_string();
        return Ok(ClassifiedTarget {
            channel: OtpChannel::Sms,
            masked: mask_phone(&compact),
            normalized: compact,
            plain_phone: Some(plain),
        });
    }

    if compact.starts_with('+')
        && (9..=16).contains(&compact.len())
        && compact[1..].chars().all(|c| c.is_ascii_digit())
    {
        return Ok(ClassifiedTarget {
            channel: OtpChannel::Sms,
            masked: mask_phone(&compact),
            normalized: compact,
            plain_phone: None,
        });
    }

    Err(anyhow!("请输入有效的手机号或邮箱"))
}

#[derive(Clone, Debug, Default)]
pub struct OtpGatewayConfig {
    // SMTP
    pub smtp_host: Option<String>,
    pub smtp_port: u16,
    pub smtp_user: Option<String>,
    pub smtp_pass: Option<String>,
    pub smtp_from: Option<String>,
    pub smtp_from_name: String,

    // Resend
    pub resend_api_key: Option<String>,
    pub resend_from: Option<String>,

    // Brevo
    pub brevo_api_key: Option<String>,
    pub brevo_from_email: Option<String>,
    pub brevo_from_name: String,

    // Email Webhook
    pub email_webhook_url: Option<String>,
    pub email_webhook_token: Option<String>,

    // Aliyun Dysmsapi
    pub aliyun_access_key_id: Option<String>,
    pub aliyun_access_key_secret: Option<String>,
    pub aliyun_sms_sign_name: Option<String>,
    pub aliyun_sms_template_code: Option<String>,

    // Tencent Cloud SMS
    pub tencent_secret_id: Option<String>,
    pub tencent_secret_key: Option<String>,
    pub tencent_sms_app_id: Option<String>,
    pub tencent_sms_sign_name: Option<String>,
    pub tencent_sms_template_id: Option<String>,

    // SMS Webhook
    pub sms_webhook_url: Option<String>,
    pub sms_webhook_token: Option<String>,
}

fn env_opt(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

impl OtpGatewayConfig {
    pub fn from_env() -> Self {
        Self {
            smtp_host: env_opt("SMTP_HOST"),
            smtp_port: env_opt("SMTP_PORT")
                .and_then(|v| v.parse::<u16>().ok())
                .unwrap_or(465),
            smtp_user: env_opt("SMTP_USER"),
            smtp_pass: env_opt("SMTP_PASS"),
            smtp_from: env_opt("SMTP_FROM"),
            smtp_from_name: env_opt("SMTP_FROM_NAME").unwrap_or_else(|| "Qlink".into()),

            resend_api_key: env_opt("RESEND_API_KEY"),
            resend_from: env_opt("RESEND_FROM"),

            brevo_api_key: env_opt("BREVO_API_KEY"),
            brevo_from_email: env_opt("BREVO_FROM_EMAIL"),
            brevo_from_name: env_opt("BREVO_FROM_NAME").unwrap_or_else(|| "Qlink".into()),

            email_webhook_url: env_opt("EMAIL_WEBHOOK_URL"),
            email_webhook_token: env_opt("EMAIL_WEBHOOK_TOKEN"),

            aliyun_access_key_id: env_opt("ALIYUN_ACCESS_KEY_ID"),
            aliyun_access_key_secret: env_opt("ALIYUN_ACCESS_KEY_SECRET"),
            aliyun_sms_sign_name: env_opt("ALIYUN_SMS_SIGN_NAME"),
            aliyun_sms_template_code: env_opt("ALIYUN_SMS_TEMPLATE_CODE"),

            tencent_secret_id: env_opt("TENCENT_SECRET_ID"),
            tencent_secret_key: env_opt("TENCENT_SECRET_KEY"),
            tencent_sms_app_id: env_opt("TENCENT_SMS_APP_ID"),
            tencent_sms_sign_name: env_opt("TENCENT_SMS_SIGN_NAME"),
            tencent_sms_template_id: env_opt("TENCENT_SMS_TEMPLATE_ID"),

            sms_webhook_url: env_opt("SMS_WEBHOOK_URL"),
            sms_webhook_token: env_opt("SMS_WEBHOOK_TOKEN"),
        }
    }

    pub fn email_provider(&self) -> Option<&'static str> {
        if self.smtp_host.is_some() && self.smtp_user.is_some() && self.smtp_pass.is_some() {
            return Some("smtp");
        }
        if self.resend_api_key.is_some() {
            return Some("resend");
        }
        if self.brevo_api_key.is_some() {
            return Some("brevo");
        }
        if self.email_webhook_url.is_some() {
            return Some("webhook");
        }
        None
    }

    pub fn sms_provider(&self) -> Option<&'static str> {
        if self.aliyun_access_key_id.is_some()
            && self.aliyun_access_key_secret.is_some()
            && self.aliyun_sms_sign_name.is_some()
            && self.aliyun_sms_template_code.is_some()
        {
            return Some("aliyun");
        }
        if self.tencent_secret_id.is_some()
            && self.tencent_secret_key.is_some()
            && self.tencent_sms_app_id.is_some()
            && self.tencent_sms_sign_name.is_some()
            && self.tencent_sms_template_id.is_some()
        {
            return Some("tencent");
        }
        if self.sms_webhook_url.is_some() {
            return Some("webhook");
        }
        None
    }

    pub async fn dispatch(
        &self,
        target: &ClassifiedTarget,
        code: &str,
        purpose: OtpPurpose,
    ) -> Result<&'static str> {
        match target.channel {
            OtpChannel::Email => self.dispatch_email(&target.normalized, code, purpose).await,
            OtpChannel::Sms => {
                self.dispatch_sms(&target.normalized, target.plain_phone.as_deref(), code, purpose)
                    .await
            }
        }
    }

    async fn dispatch_email(
        &self,
        to_email: &str,
        code: &str,
        purpose: OtpPurpose,
    ) -> Result<&'static str> {
        let subject = format!("[Qlink] {}验证码：{}", purpose.label(), code);
        let text_body = format!(
            "您正在进行 Qlink {}，6位验证码为：{}。\n验证码 5 分钟内有效，请勿泄露给他人。",
            purpose.label(),
            code
        );
        let html_body = format!(
            "<div style=\"font-family:-apple-system,BlinkMacSystemFont,'Segoe UI',Roboto,sans-serif;max-width:460px;margin:0 auto;padding:24px;border-radius:16px;border:1px solid #e5e7eb;background:#ffffff;\">\
            <h2 style=\"margin:0 0 8px;color:#111827;font-size:20px;\">Qlink {}</h2>\
            <p style=\"margin:0 0 18px;color:#6b7280;font-size:14px;\">请使用以下 6 位验证码完成验证（5 分钟内有效）：</p>\
            <div style=\"font-size:30px;font-weight:700;letter-spacing:8px;color:#007aff;background:#f0f7ff;border-radius:12px;padding:16px;text-align:center;\">{}</div>\
            <p style=\"margin:18px 0 0;color:#9ca3af;font-size:12px;\">若非本人操作，请忽略此邮件。</p>\
            </div>",
            purpose.label(),
            code
        );

        if let (Some(host), Some(user), Some(pass)) =
            (&self.smtp_host, &self.smtp_user, &self.smtp_pass)
        {
            let from_addr = self.smtp_from.as_deref().unwrap_or(user.as_str());
            send_smtp_email(
                host,
                self.smtp_port,
                user,
                pass,
                from_addr,
                &self.smtp_from_name,
                to_email,
                &subject,
                &html_body,
            )
            .await?;
            return Ok("smtp");
        }

        if let Some(api_key) = &self.resend_api_key {
            let from = self
                .resend_from
                .as_deref()
                .unwrap_or("Qlink <onboarding@resend.dev>");
            let body = serde_json::json!({
                "from": from,
                "to": [to_email],
                "subject": subject,
                "html": html_body,
                "text": text_body,
            })
            .to_string();
            let headers = vec![
                ("Authorization".to_string(), format!("Bearer {api_key}")),
                ("Content-Type".to_string(), "application/json".to_string()),
            ];
            let (status, resp) =
                https_request("POST", "https://api.resend.com/emails", &headers, Some(&body))
                    .await?;
            if !(200..300).contains(&status) {
                return Err(anyhow!("Resend 邮件发送失败 (HTTP {status}): {resp}"));
            }
            return Ok("resend");
        }

        if let Some(api_key) = &self.brevo_api_key {
            let from_email = self
                .brevo_from_email
                .as_deref()
                .unwrap_or("no-reply@qlink.app");
            let body = serde_json::json!({
                "sender": { "email": from_email, "name": self.brevo_from_name },
                "to": [{ "email": to_email }],
                "subject": subject,
                "htmlContent": html_body,
                "textContent": text_body,
            })
            .to_string();
            let headers = vec![
                ("api-key".to_string(), api_key.clone()),
                ("Content-Type".to_string(), "application/json".to_string()),
            ];
            let (status, resp) = https_request(
                "POST",
                "https://api.brevo.com/v3/smtp/email",
                &headers,
                Some(&body),
            )
            .await?;
            if !(200..300).contains(&status) {
                return Err(anyhow!("Brevo 邮件发送失败 (HTTP {status}): {resp}"));
            }
            return Ok("brevo");
        }

        if let Some(url) = &self.email_webhook_url {
            let body = serde_json::json!({
                "channel": "email",
                "to": to_email,
                "code": code,
                "purpose": purpose.as_str(),
                "subject": subject,
                "text": text_body,
                "html": html_body,
            })
            .to_string();
            let mut headers = vec![("Content-Type".to_string(), "application/json".to_string())];
            if let Some(tok) = &self.email_webhook_token {
                headers.push(("Authorization".to_string(), format!("Bearer {tok}")));
            }
            let (status, resp) = https_request("POST", url, &headers, Some(&body)).await?;
            if !(200..300).contains(&status) {
                return Err(anyhow!("邮箱网关返回错误 (HTTP {status}): {resp}"));
            }
            return Ok("webhook");
        }

        Err(anyhow!(
            "服务器尚未配置邮箱验证码通道（请配置 SMTP_HOST/SMTP_USER/SMTP_PASS 或 RESEND_API_KEY）"
        ))
    }

    async fn dispatch_sms(
        &self,
        e164: &str,
        plain_phone: Option<&str>,
        code: &str,
        purpose: OtpPurpose,
    ) -> Result<&'static str> {
        if let (Some(ak_id), Some(ak_sec), Some(sign), Some(tpl)) = (
            &self.aliyun_access_key_id,
            &self.aliyun_access_key_secret,
            &self.aliyun_sms_sign_name,
            &self.aliyun_sms_template_code,
        ) {
            let phone_num = plain_phone.unwrap_or(e164.trim_start_matches('+'));
            send_aliyun_sms(ak_id, ak_sec, sign, tpl, phone_num, code).await?;
            return Ok("aliyun");
        }

        if let (Some(sec_id), Some(sec_key), Some(app_id), Some(sign), Some(tpl)) = (
            &self.tencent_secret_id,
            &self.tencent_secret_key,
            &self.tencent_sms_app_id,
            &self.tencent_sms_sign_name,
            &self.tencent_sms_template_id,
        ) {
            send_tencent_sms(sec_id, sec_key, app_id, sign, tpl, e164, code).await?;
            return Ok("tencent");
        }

        if let Some(url) = &self.sms_webhook_url {
            let body = serde_json::json!({
                "channel": "sms",
                "to": e164,
                "phone": plain_phone.unwrap_or(e164),
                "code": code,
                "purpose": purpose.as_str(),
            })
            .to_string();
            let mut headers = vec![("Content-Type".to_string(), "application/json".to_string())];
            if let Some(tok) = &self.sms_webhook_token {
                headers.push(("Authorization".to_string(), format!("Bearer {tok}")));
            }
            let (status, resp) = https_request("POST", url, &headers, Some(&body)).await?;
            if !(200..300).contains(&status) {
                return Err(anyhow!("短信网关返回错误 (HTTP {status}): {resp}"));
            }
            return Ok("webhook");
        }

        Err(anyhow!(
            "服务器尚未配置短信验证码通道（请配置 ALIYUN_SMS_* / TENCENT_SMS_* / SMS_WEBHOOK_URL，或使用邮箱接收验证码）"
        ))
    }
}

#[derive(Clone, Debug)]
struct OtpEntry {
    salt: [u8; 16],
    hash: [u8; 32],
    purpose: OtpPurpose,
    attempts: u32,
    sent_at_ms: u64,
    expires_at_ms: u64,
}

#[derive(Default)]
pub struct OtpStore {
    entries: Mutex<HashMap<String, OtpEntry>>,
}

impl OtpStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn issue(
        &self,
        normalized_target: &str,
        purpose: OtpPurpose,
    ) -> Result<(String, u64)> {
        let now = now_ms();
        let key = format!("{}:{normalized_target}", purpose.as_str());
        let mut guard = self.entries.lock().unwrap();
        guard.retain(|_, v| v.expires_at_ms > now);
        if let Some(prev) = guard.get(&key) {
            let elapsed = now.saturating_sub(prev.sent_at_ms);
            if elapsed < OTP_COOLDOWN_MS {
                let wait = ((OTP_COOLDOWN_MS - elapsed) + 999) / 1000;
                return Err(anyhow!("发送过于频繁，请 {wait} 秒后再试"));
            }
        }
        let mut r = [0u8; 4];
        rand::rngs::OsRng.fill_bytes(&mut r);
        let num = u32::from_be_bytes(r) % 1_000_000;
        let code = format!("{num:06}");
        let mut salt = [0u8; 16];
        rand::rngs::OsRng.fill_bytes(&mut salt);
        let hash = hash_otp(&salt, purpose, &code);
        guard.insert(
            key,
            OtpEntry {
                salt,
                hash,
                purpose,
                attempts: 0,
                sent_at_ms: now,
                expires_at_ms: now + OTP_TTL_MS,
            },
        );
        Ok((code, OTP_TTL_MS / 1000))
    }

    pub fn revoke(&self, normalized_target: &str, purpose: OtpPurpose) {
        let key = format!("{}:{normalized_target}", purpose.as_str());
        self.entries.lock().unwrap().remove(&key);
    }

    pub fn verify_without_consuming(
        &self,
        normalized_target: &str,
        purpose: OtpPurpose,
        code: &str,
    ) -> Result<()> {
        let code = code.trim();
        if code.len() != 6 || !code.chars().all(|c| c.is_ascii_digit()) {
            return Err(anyhow!("请输入 6 位数字验证码"));
        }
        let now = now_ms();
        let key = format!("{}:{normalized_target}", purpose.as_str());
        let mut guard = self.entries.lock().unwrap();
        let Some(entry) = guard.get_mut(&key) else {
            return Err(anyhow!("验证码已过期或不存在，请重新获取"));
        };
        if now > entry.expires_at_ms || entry.purpose != purpose {
            guard.remove(&key);
            return Err(anyhow!("验证码已过期，请重新获取"));
        }
        if entry.attempts >= OTP_MAX_ATTEMPTS {
            guard.remove(&key);
            return Err(anyhow!("验证码错误次数过多，请重新获取"));
        }
        let actual = hash_otp(&entry.salt, purpose, code);
        if !ct_eq_32(&actual, &entry.hash) {
            entry.attempts += 1;
            return Err(anyhow!("验证码错误"));
        }
        Ok(())
    }

    pub fn verify_and_consume(
        &self,
        normalized_target: &str,
        purpose: OtpPurpose,
        code: &str,
    ) -> Result<()> {
        self.verify_without_consuming(normalized_target, purpose, code)?;
        self.revoke(normalized_target, purpose);
        Ok(())
    }

    pub fn prune_expired(&self) {
        let now = now_ms();
        self.entries.lock().unwrap().retain(|_, v| v.expires_at_ms > now);
    }
}

fn hash_otp(salt: &[u8; 16], purpose: OtpPurpose, code: &str) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(salt);
    hasher.update(format!(":{}:{code}", purpose.as_str()).as_bytes());
    let out = hasher.finalize();
    let mut arr = [0u8; 32];
    arr.copy_from_slice(&out);
    arr
}

fn ct_eq_32(a: &[u8; 32], b: &[u8; 32]) -> bool {
    let mut diff = 0u8;
    for i in 0..32 {
        diff |= a[i] ^ b[i];
    }
    diff == 0
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

fn build_tls_connector() -> TlsConnector {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let mut root_store = rustls::RootCertStore::empty();
    root_store.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    let cfg = rustls::ClientConfig::builder()
        .with_root_certificates(root_store)
        .with_no_client_auth();
    TlsConnector::from(Arc::new(cfg))
}

async fn smtp_read_reply<R: tokio::io::AsyncBufRead + Unpin>(reader: &mut R) -> Result<(u16, String)> {
    let mut full = String::new();
    let mut code = 0u16;
    loop {
        let mut line = String::new();
        let n = timeout(Duration::from_secs(12), reader.read_line(&mut line))
            .await
            .map_err(|_| anyhow!("SMTP 响应超时"))??;
        if n == 0 {
            return Err(anyhow!("SMTP 连接意外关闭"));
        }
        if line.len() >= 3 {
            if let Ok(c) = line[..3].parse::<u16>() {
                code = c;
            }
        }
        full.push_str(&line);
        if line.len() < 4 || line.as_bytes()[3] != b'-' {
            break;
        }
    }
    Ok((code, full.trim().to_string()))
}

async fn smtp_cmd<S>(
    reader: &mut BufReader<S>,
    cmd: &str,
    expect_prefix: u16,
) -> Result<String>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    reader.get_mut().write_all(cmd.as_bytes()).await?;
    reader.get_mut().flush().await?;
    let (code, msg) = smtp_read_reply(reader).await?;
    if code / 100 != expect_prefix {
        return Err(anyhow!("SMTP 错误 ({code}): {msg}"));
    }
    Ok(msg)
}

#[allow(clippy::too_many_arguments)]
async fn send_smtp_email(
    host: &str,
    port: u16,
    user: &str,
    pass: &str,
    from_addr: &str,
    from_name: &str,
    to_addr: &str,
    subject: &str,
    html_body: &str,
) -> Result<()> {
    let tcp = timeout(Duration::from_secs(10), TcpStream::connect((host, port)))
        .await
        .map_err(|_| anyhow!("连接 SMTP 服务器超时"))??;
    let connector = build_tls_connector();
    let server_name =
        ServerName::try_from(host.to_string()).map_err(|_| anyhow!("无效的 SMTP 主机名"))?;

    let encoded_subject = format!("=?UTF-8?B?{}?=", B64.encode(subject.as_bytes()));
    let encoded_from_name = format!("=?UTF-8?B?{}?=", B64.encode(from_name.as_bytes()));
    let encoded_body = B64.encode(html_body.as_bytes());
    let message = format!(
        "From: {encoded_from_name} <{from_addr}>\r\n\
         To: <{to_addr}>\r\n\
         Subject: {encoded_subject}\r\n\
         MIME-Version: 1.0\r\n\
         Content-Type: text/html; charset=UTF-8\r\n\
         Content-Transfer-Encoding: base64\r\n\
         \r\n\
         {encoded_body}\r\n.\r\n"
    );

    if port == 587 {
        let mut plain = BufReader::new(tcp);
        let (c, m) = smtp_read_reply(&mut plain).await?;
        if c / 100 != 2 {
            return Err(anyhow!("SMTP 握手失败 ({c}): {m}"));
        }
        smtp_cmd(&mut plain, "EHLO qlink-hub\r\n", 2).await?;
        smtp_cmd(&mut plain, "STARTTLS\r\n", 2).await?;
        let raw_tcp = plain.into_inner();
        let tls = timeout(Duration::from_secs(10), connector.connect(server_name, raw_tcp))
            .await
            .map_err(|_| anyhow!("SMTP STARTTLS 握手超时"))??;
        let mut r = BufReader::new(tls);
        smtp_cmd(&mut r, "EHLO qlink-hub\r\n", 2).await?;
        smtp_cmd(&mut r, "AUTH LOGIN\r\n", 3).await?;
        smtp_cmd(&mut r, &format!("{}\r\n", B64.encode(user.as_bytes())), 3).await?;
        smtp_cmd(&mut r, &format!("{}\r\n", B64.encode(pass.as_bytes())), 2).await?;
        smtp_cmd(&mut r, &format!("MAIL FROM:<{from_addr}>\r\n"), 2).await?;
        smtp_cmd(&mut r, &format!("RCPT TO:<{to_addr}>\r\n"), 2).await?;
        smtp_cmd(&mut r, "DATA\r\n", 3).await?;
        smtp_cmd(&mut r, &message, 2).await?;
        let _ = smtp_cmd(&mut r, "QUIT\r\n", 2).await;
    } else {
        let tls = timeout(Duration::from_secs(10), connector.connect(server_name, tcp))
            .await
            .map_err(|_| anyhow!("SMTP TLS 握手超时"))??;
        let mut r = BufReader::new(tls);
        let (c, m) = smtp_read_reply(&mut r).await?;
        if c / 100 != 2 {
            return Err(anyhow!("SMTP 握手失败 ({c}): {m}"));
        }
        smtp_cmd(&mut r, "EHLO qlink-hub\r\n", 2).await?;
        smtp_cmd(&mut r, "AUTH LOGIN\r\n", 3).await?;
        smtp_cmd(&mut r, &format!("{}\r\n", B64.encode(user.as_bytes())), 3).await?;
        smtp_cmd(&mut r, &format!("{}\r\n", B64.encode(pass.as_bytes())), 2).await?;
        smtp_cmd(&mut r, &format!("MAIL FROM:<{from_addr}>\r\n"), 2).await?;
        smtp_cmd(&mut r, &format!("RCPT TO:<{to_addr}>\r\n"), 2).await?;
        smtp_cmd(&mut r, "DATA\r\n", 3).await?;
        smtp_cmd(&mut r, &message, 2).await?;
        let _ = smtp_cmd(&mut r, "QUIT\r\n", 2).await;
    }

    Ok(())
}

/// Minimal async HTTPS/HTTP 1.1 client over `tokio-rustls` (Connection: close).
async fn https_request(
    method: &str,
    url: &str,
    headers: &[(String, String)],
    body: Option<&str>,
) -> Result<(u16, String)> {
    let (is_https, rest) = if let Some(r) = url.strip_prefix("https://") {
        (true, r)
    } else if let Some(r) = url.strip_prefix("http://") {
        (false, r)
    } else {
        return Err(anyhow!("无效的网关 URL"));
    };

    let (host_port, path_query) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, "/"),
    };
    let (host, port) = match host_port.rsplit_once(':') {
        Some((h, p)) => (h, p.parse::<u16>().unwrap_or(if is_https { 443 } else { 80 })),
        None => (host_port, if is_https { 443 } else { 80 }),
    };

    let body_bytes = body.unwrap_or("").as_bytes();
    let mut req = format!(
        "{method} {path_query} HTTP/1.1\r\nHost: {host_port}\r\nUser-Agent: qlink-hub/1.1.3\r\nConnection: close\r\n"
    );
    for (k, v) in headers {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    if body.is_some() {
        req.push_str(&format!("Content-Length: {}\r\n", body_bytes.len()));
    }
    req.push_str("\r\n");

    let tcp = timeout(Duration::from_secs(10), TcpStream::connect((host, port)))
        .await
        .map_err(|_| anyhow!("连接网关服务器超时"))??;

    let mut raw_resp = Vec::new();
    if is_https {
        let connector = build_tls_connector();
        let server_name =
            ServerName::try_from(host.to_string()).map_err(|_| anyhow!("无效的网关主机名"))?;
        let mut tls = timeout(Duration::from_secs(10), connector.connect(server_name, tcp))
            .await
            .map_err(|_| anyhow!("网关 TLS 握手超时"))??;
        tls.write_all(req.as_bytes()).await?;
        if !body_bytes.is_empty() {
            tls.write_all(body_bytes).await?;
        }
        tls.flush().await?;
        let _ = timeout(Duration::from_secs(15), tls.read_to_end(&mut raw_resp)).await;
    } else {
        let mut tcp = tcp;
        tcp.write_all(req.as_bytes()).await?;
        if !body_bytes.is_empty() {
            tcp.write_all(body_bytes).await?;
        }
        tcp.flush().await?;
        let _ = timeout(Duration::from_secs(15), tcp.read_to_end(&mut raw_resp)).await;
    }

    let text = String::from_utf8_lossy(&raw_resp);
    let (head, resp_body) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
    let status = head
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|s| s.parse::<u16>().ok())
        .unwrap_or(502);
    let decoded_body = if head.to_ascii_lowercase().contains("transfer-encoding: chunked") {
        decode_chunked(resp_body)
    } else {
        resp_body.to_string()
    };
    Ok((status, decoded_body))
}

fn decode_chunked(raw: &str) -> String {
    let mut out = String::new();
    let mut rest = raw;
    while let Some((len_hex, after)) = rest.split_once("\r\n") {
        let Ok(len) = usize::from_str_radix(len_hex.trim().split(';').next().unwrap_or("0"), 16)
        else {
            break;
        };
        if len == 0 || after.len() < len {
            break;
        }
        out.push_str(&after[..len]);
        rest = after[len..].strip_prefix("\r\n").unwrap_or(&after[len..]);
    }
    out
}

fn percent_encode_pop(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for b in input.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char);
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// Pure-Rust SHA-1 (used exclusively for Aliyun Dysmsapi POP HMAC-SHA1 request signing).
fn sha1_digest(data: &[u8]) -> [u8; 20] {
    let mut h0: u32 = 0x67452301;
    let mut h1: u32 = 0xEFCDAB89;
    let mut h2: u32 = 0x98BADCFE;
    let mut h3: u32 = 0x10325476;
    let mut h4: u32 = 0xC3D2E1F0;

    let bit_len = (data.len() as u64) * 8;
    let mut msg = data.to_vec();
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in msg.chunks_exact(64) {
        let mut w = [0u32; 80];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                chunk[i * 4],
                chunk[i * 4 + 1],
                chunk[i * 4 + 2],
                chunk[i * 4 + 3],
            ]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let (mut a, mut b, mut c, mut d, mut e) = (h0, h1, h2, h3, h4);
        for (i, &wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5A827999),
                20..=39 => (b ^ c ^ d, 0x6ED9EBA1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1BBCDC),
                _ => (b ^ c ^ d, 0xCA62C1D6),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }
        h0 = h0.wrapping_add(a);
        h1 = h1.wrapping_add(b);
        h2 = h2.wrapping_add(c);
        h3 = h3.wrapping_add(d);
        h4 = h4.wrapping_add(e);
    }

    let mut out = [0u8; 20];
    out[0..4].copy_from_slice(&h0.to_be_bytes());
    out[4..8].copy_from_slice(&h1.to_be_bytes());
    out[8..12].copy_from_slice(&h2.to_be_bytes());
    out[12..16].copy_from_slice(&h3.to_be_bytes());
    out[16..20].copy_from_slice(&h4.to_be_bytes());
    out
}

fn hmac_sha1(key: &[u8], msg: &[u8]) -> [u8; 20] {
    let mut k = [0u8; 64];
    if key.len() > 64 {
        let h = sha1_digest(key);
        k[..20].copy_from_slice(&h);
    } else {
        k[..key.len()].copy_from_slice(key);
    }
    let mut ipad = [0x36u8; 64];
    let mut opad = [0x5cu8; 64];
    for i in 0..64 {
        ipad[i] ^= k[i];
        opad[i] ^= k[i];
    }
    let mut inner = Vec::with_capacity(64 + msg.len());
    inner.extend_from_slice(&ipad);
    inner.extend_from_slice(msg);
    let ih = sha1_digest(&inner);
    let mut outer = Vec::with_capacity(64 + 20);
    outer.extend_from_slice(&opad);
    outer.extend_from_slice(&ih);
    sha1_digest(&outer)
}

fn hmac_sha256(key: &[u8], msg: &[u8]) -> [u8; 32] {
    let mut k = [0u8; 64];
    if key.len() > 64 {
        let h = Sha256::digest(key);
        k[..32].copy_from_slice(&h);
    } else {
        k[..key.len()].copy_from_slice(key);
    }
    let mut ipad = [0x36u8; 64];
    let mut opad = [0x5cu8; 64];
    for i in 0..64 {
        ipad[i] ^= k[i];
        opad[i] ^= k[i];
    }
    let mut inner = Sha256::new();
    inner.update(ipad);
    inner.update(msg);
    let ih = inner.finalize();
    let mut outer = Sha256::new();
    outer.update(opad);
    outer.update(ih);
    let out = outer.finalize();
    let mut arr = [0u8; 32];
    arr.copy_from_slice(&out);
    arr
}

fn format_utc_iso8601(secs: u64) -> (String, String) {
    // Howard Hinnant civil-from-days algorithm
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let hh = rem / 3600;
    let mm = (rem % 3600) / 60;
    let ss = rem % 60;

    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    let date = format!("{year:04}-{m:02}-{d:02}");
    let iso = format!("{date}T{hh:02}:{mm:02}:{ss:02}Z");
    (date, iso)
}

async fn send_aliyun_sms(
    ak_id: &str,
    ak_sec: &str,
    sign_name: &str,
    template_code: &str,
    phone_number: &str,
    code: &str,
) -> Result<()> {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let (_, ts) = format_utc_iso8601(now);
    let mut nonce_bytes = [0u8; 8];
    rand::rngs::OsRng.fill_bytes(&mut nonce_bytes);
    let nonce = hex::encode(nonce_bytes);
    let tpl_param = format!("{{\"code\":\"{code}\"}}");

    let mut params: Vec<(&str, String)> = vec![
        ("AccessKeyId", ak_id.to_string()),
        ("Action", "SendSms".to_string()),
        ("Format", "JSON".to_string()),
        ("PhoneNumbers", phone_number.to_string()),
        ("RegionId", "cn-hangzhou".to_string()),
        ("SignName", sign_name.to_string()),
        ("SignatureMethod", "HMAC-SHA1".to_string()),
        ("SignatureNonce", nonce),
        ("SignatureVersion", "1.0".to_string()),
        ("TemplateCode", template_code.to_string()),
        ("TemplateParam", tpl_param),
        ("Timestamp", ts),
        ("Version", "2017-05-25".to_string()),
    ];
    params.sort_by(|a, b| a.0.cmp(b.0));

    let canonical_query = params
        .iter()
        .map(|(k, v)| format!("{}={}", percent_encode_pop(k), percent_encode_pop(v)))
        .collect::<Vec<_>>()
        .join("&");

    let string_to_sign = format!("POST&%2F&{}", percent_encode_pop(&canonical_query));
    let sig_key = format!("{ak_sec}&");
    let sig = B64.encode(hmac_sha1(sig_key.as_bytes(), string_to_sign.as_bytes()));
    let body = format!(
        "Signature={}&{}",
        percent_encode_pop(&sig),
        canonical_query
    );

    let headers = vec![(
        "Content-Type".to_string(),
        "application/x-www-form-urlencoded".to_string(),
    )];
    let (status, resp) = https_request(
        "POST",
        "https://dysmsapi.aliyuncs.com/",
        &headers,
        Some(&body),
    )
    .await?;
    let json: serde_json::Value = serde_json::from_str(&resp).unwrap_or_default();
    if !(200..300).contains(&status) || json.get("Code").and_then(|v| v.as_str()) != Some("OK") {
        let msg = json
            .get("Message")
            .and_then(|v| v.as_str())
            .unwrap_or(&resp);
        return Err(anyhow!("阿里云短信发送失败: {msg}"));
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn send_tencent_sms(
    secret_id: &str,
    secret_key: &str,
    app_id: &str,
    sign_name: &str,
    template_id: &str,
    e164: &str,
    code: &str,
) -> Result<()> {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let (date, _) = format_utc_iso8601(now);
    let payload = serde_json::json!({
        "PhoneNumberSet": [e164],
        "SmsSdkAppId": app_id,
        "SignName": sign_name,
        "TemplateId": template_id,
        "TemplateParamSet": [code],
    })
    .to_string();

    let host = "sms.tencentcloudapi.com";
    let service = "sms";
    let hashed_payload = hex::encode(Sha256::digest(payload.as_bytes()));
    let canonical_req = format!(
        "POST\n/\n\ncontent-type:application/json; charset=utf-8\nhost:{host}\n\ncontent-type;host\n{hashed_payload}"
    );
    let cred_scope = format!("{date}/{service}/tc3_request");
    let hashed_req = hex::encode(Sha256::digest(canonical_req.as_bytes()));
    let string_to_sign = format!("TC3-HMAC-SHA256\n{now}\n{cred_scope}\n{hashed_req}");

    let k_date = hmac_sha256(format!("TC3{secret_key}").as_bytes(), date.as_bytes());
    let k_service = hmac_sha256(&k_date, service.as_bytes());
    let k_signing = hmac_sha256(&k_service, b"tc3_request");
    let signature = hex::encode(hmac_sha256(&k_signing, string_to_sign.as_bytes()));

    let auth = format!(
        "TC3-HMAC-SHA256 Credential={secret_id}/{cred_scope}, SignedHeaders=content-type;host, Signature={signature}"
    );
    let headers = vec![
        ("Authorization".to_string(), auth),
        (
            "Content-Type".to_string(),
            "application/json; charset=utf-8".to_string(),
        ),
        ("X-TC-Action".to_string(), "SendSms".to_string()),
        ("X-TC-Version".to_string(), "2021-01-11".to_string()),
        ("X-TC-Timestamp".to_string(), now.to_string()),
        ("X-TC-Region".to_string(), "ap-guangzhou".to_string()),
    ];
    let (status, resp) = https_request(
        "POST",
        "https://sms.tencentcloudapi.com/",
        &headers,
        Some(&payload),
    )
    .await?;
    let json: serde_json::Value = serde_json::from_str(&resp).unwrap_or_default();
    if !(200..300).contains(&status) || json.pointer("/Response/Error").is_some() {
        let msg = json
            .pointer("/Response/Error/Message")
            .and_then(|v| v.as_str())
            .unwrap_or(&resp);
        return Err(anyhow!("腾讯云短信发送失败: {msg}"));
    }
    Ok(())
}
