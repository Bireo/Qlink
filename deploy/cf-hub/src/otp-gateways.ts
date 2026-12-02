// Multi-provider SMS & Email OTP gateway implementations for Cloudflare Workers.
// Pure WebCrypto (zero Node.js dependencies):
// - Email: Resend, Brevo, Mailgun, Custom Webhook
// - SMS: Aliyun Dysmsapi, Tencent Cloud SMS (TC3-HMAC-SHA256), Twilio, Custom Webhook

const te = new TextEncoder();

export interface GatewayEnv {
  RESEND_API_KEY?: string;
  RESEND_FROM?: string;
  BREVO_API_KEY?: string;
  BREVO_FROM_EMAIL?: string;
  BREVO_FROM_NAME?: string;
  MAILGUN_API_KEY?: string;
  MAILGUN_DOMAIN?: string;
  MAILGUN_FROM?: string;
  EMAIL_WEBHOOK_URL?: string;
  EMAIL_WEBHOOK_TOKEN?: string;

  ALIYUN_ACCESS_KEY_ID?: string;
  ALIYUN_ACCESS_KEY_SECRET?: string;
  ALIYUN_SMS_SIGN_NAME?: string;
  ALIYUN_SMS_TEMPLATE_CODE?: string;
  TENCENT_SECRET_ID?: string;
  TENCENT_SECRET_KEY?: string;
  TENCENT_SMS_APP_ID?: string;
  TENCENT_SMS_SIGN_NAME?: string;
  TENCENT_SMS_TEMPLATE_ID?: string;
  TWILIO_ACCOUNT_SID?: string;
  TWILIO_AUTH_TOKEN?: string;
  TWILIO_FROM_NUMBER?: string;
  SMS_WEBHOOK_URL?: string;
  SMS_WEBHOOK_TOKEN?: string;
}

export type OtpChannel = "email" | "sms";
export type OtpPurpose = "login" | "reset" | "bind";

export interface ClassifiedTarget {
  channel: OtpChannel;
  normalized: string; // canonical storage key (lowercase email or E.164 phone e.g. +8613800138000)
  plainPhone?: string; // 11-digit CN mobile without +86 when applicable
  masked: string;
}

export function detectEmailProvider(env: GatewayEnv): string | null {
  if (env.RESEND_API_KEY) return "resend";
  if (env.BREVO_API_KEY) return "brevo";
  if (env.MAILGUN_API_KEY && env.MAILGUN_DOMAIN) return "mailgun";
  if (env.EMAIL_WEBHOOK_URL) return "webhook";
  return null;
}

export function detectSmsProvider(env: GatewayEnv): string | null {
  if (
    env.ALIYUN_ACCESS_KEY_ID &&
    env.ALIYUN_ACCESS_KEY_SECRET &&
    env.ALIYUN_SMS_SIGN_NAME &&
    env.ALIYUN_SMS_TEMPLATE_CODE
  ) {
    return "aliyun";
  }
  if (
    env.TENCENT_SECRET_ID &&
    env.TENCENT_SECRET_KEY &&
    env.TENCENT_SMS_APP_ID &&
    env.TENCENT_SMS_SIGN_NAME &&
    env.TENCENT_SMS_TEMPLATE_ID
  ) {
    return "tencent";
  }
  if (env.TWILIO_ACCOUNT_SID && env.TWILIO_AUTH_TOKEN && env.TWILIO_FROM_NUMBER) {
    return "twilio";
  }
  if (env.SMS_WEBHOOK_URL) return "webhook";
  return null;
}

export function maskEmail(email: string): string {
  const [local, domain] = email.split("@");
  if (!local || !domain) return "***";
  const prefix = local.length <= 2 ? local[0] : local.slice(0, 2);
  return `${prefix}***@${domain}`;
}

export function maskPhone(e164: string): string {
  const digits = e164.replace(/\D/g, "");
  if (digits.length >= 11) {
    const tail = digits.slice(-11);
    return `${tail.slice(0, 3)}****${tail.slice(-4)}`;
  }
  if (digits.length >= 6) {
    return `${digits.slice(0, 2)}****${digits.slice(-2)}`;
  }
  return "***";
}

export function classifyOtpTarget(raw: string, preferredChannel?: OtpChannel): ClassifiedTarget {
  const trimmed = raw.trim();
  if (!trimmed || /[\r\n\0]/.test(trimmed)) {
    throw new Error("请输入有效的手机号或邮箱");
  }

  // Email path
  if (trimmed.includes("@")) {
    if (preferredChannel === "sms") {
      throw new Error("请输入有效的手机号");
    }
    const lower = trimmed.toLowerCase();
    if (
      lower.length > 128 ||
      !/^[a-z0-9._%+-]{1,64}@[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?(?:\.[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?)+$/.test(
        lower
      )
    ) {
      throw new Error("邮箱格式不正确");
    }
    return {
      channel: "email",
      normalized: lower,
      masked: maskEmail(lower),
    };
  }

  // Phone path
  if (preferredChannel === "email") {
    throw new Error("请输入有效的邮箱地址");
  }
  const compact = trimmed.replace(/[\s()-]/g, "");
  // Mainland China 11-digit mobile number
  if (/^1[3-9]\d{9}$/.test(compact)) {
    return {
      channel: "sms",
      normalized: `+86${compact}`,
      plainPhone: compact,
      masked: maskPhone(`+86${compact}`),
    };
  }
  if (/^\+861[3-9]\d{9}$/.test(compact)) {
    return {
      channel: "sms",
      normalized: compact,
      plainPhone: compact.slice(3),
      masked: maskPhone(compact),
    };
  }
  // International E.164
  if (/^\+[1-9]\d{7,14}$/.test(compact)) {
    return {
      channel: "sms",
      normalized: compact,
      masked: maskPhone(compact),
    };
  }

  throw new Error("请输入有效的手机号或邮箱");
}

function purposeLabel(purpose: OtpPurpose): string {
  switch (purpose) {
    case "reset":
      return "重置密码";
    case "bind":
      return "安全验证";
    default:
      return "登录验证";
  }
}

function buildEmailHtml(code: string, purpose: OtpPurpose): string {
  const title = purposeLabel(purpose);
  return `<!doctype html>
<html lang="zh-CN"><body style="margin:0;padding:32px 16px;background:#f5f5f7;font-family:-apple-system,BlinkMacSystemFont,'SF Pro Text','PingFang SC','Segoe UI',sans-serif;color:#1d1d1f;">
  <div style="max-width:440px;margin:0 auto;background:#ffffff;border-radius:18px;padding:32px 28px;border:1px solid #e5e5ea;">
    <div style="font-size:18px;font-weight:700;letter-spacing:-0.3px;margin-bottom:8px;">Qlink</div>
    <div style="font-size:14px;color:#6e6e73;margin-bottom:24px;">${title}验证码</div>
    <div style="font-size:34px;font-weight:700;letter-spacing:8px;font-family:ui-monospace,SFMono-Regular,Menlo,Consolas,monospace;text-align:center;padding:18px 12px;background:#f5f5f7;border-radius:12px;color:#1d1d1f;">${code}</div>
    <div style="font-size:12.5px;color:#86868b;margin-top:20px;line-height:1.6;">验证码 5 分钟内有效。如非本人操作，请忽略此邮件。</div>
  </div>
</body></html>`;
}

export async function dispatchEmailOtp(
  env: GatewayEnv,
  toEmail: string,
  code: string,
  purpose: OtpPurpose
): Promise<{ provider: string }> {
  const provider = detectEmailProvider(env);
  if (!provider) {
    throw new GatewayNotConfiguredError("email");
  }

  const label = purposeLabel(purpose);
  const subject = `Qlink ${label}验证码：${code}`;
  const text = `您的 Qlink ${label}验证码为 ${code}，5 分钟内有效。如非本人操作请忽略。`;
  const html = buildEmailHtml(code, purpose);

  if (provider === "resend") {
    const resp = await fetch("https://api.resend.com/emails", {
      method: "POST",
      headers: {
        Authorization: `Bearer ${env.RESEND_API_KEY}`,
        "Content-Type": "application/json",
      },
      body: JSON.stringify({
        from: env.RESEND_FROM || "Qlink <noreply@qlink.app>",
        to: [toEmail],
        subject,
        text,
        html,
      }),
    });
    if (!resp.ok) {
      throw new Error(`邮件发送失败 (${resp.status})`);
    }
    return { provider };
  }

  if (provider === "brevo") {
    const resp = await fetch("https://api.brevo.com/v3/smtp/email", {
      method: "POST",
      headers: {
        "api-key": env.BREVO_API_KEY!,
        "Content-Type": "application/json",
      },
      body: JSON.stringify({
        sender: {
          name: env.BREVO_FROM_NAME || "Qlink",
          email: env.BREVO_FROM_EMAIL || "noreply@qlink.app",
        },
        to: [{ email: toEmail }],
        subject,
        textContent: text,
        htmlContent: html,
      }),
    });
    if (!resp.ok) {
      throw new Error(`邮件发送失败 (${resp.status})`);
    }
    return { provider };
  }

  if (provider === "mailgun") {
    const form = new URLSearchParams();
    form.set("from", env.MAILGUN_FROM || `Qlink <noreply@${env.MAILGUN_DOMAIN}>`);
    form.set("to", toEmail);
    form.set("subject", subject);
    form.set("text", text);
    form.set("html", html);
    const basic = btoa(`api:${env.MAILGUN_API_KEY}`);
    const resp = await fetch(`https://api.mailgun.net/v3/${env.MAILGUN_DOMAIN}/messages`, {
      method: "POST",
      headers: {
        Authorization: `Basic ${basic}`,
        "Content-Type": "application/x-www-form-urlencoded",
      },
      body: form.toString(),
    });
    if (!resp.ok) {
      throw new Error(`邮件发送失败 (${resp.status})`);
    }
    return { provider };
  }

  // Custom Email Webhook
  const headers: Record<string, string> = { "Content-Type": "application/json" };
  if (env.EMAIL_WEBHOOK_TOKEN) {
    headers["Authorization"] = `Bearer ${env.EMAIL_WEBHOOK_TOKEN}`;
  }
  const resp = await fetch(env.EMAIL_WEBHOOK_URL!, {
    method: "POST",
    headers,
    body: JSON.stringify({
      to: toEmail,
      code,
      purpose,
      expires_in_sec: 300,
      subject,
      text,
      html,
    }),
  });
  if (!resp.ok) {
    throw new Error(`邮件网关响应异常 (${resp.status})`);
  }
  return { provider };
}

function rfc3986Encode(str: string): string {
  return encodeURIComponent(str)
    .replace(/!/g, "%21")
    .replace(/'/g, "%27")
    .replace(/\(/g, "%28")
    .replace(/\)/g, "%29")
    .replace(/\*/g, "%2A");
}

function bytesToBase64(bytes: Uint8Array): string {
  let bin = "";
  for (const b of bytes) bin += String.fromCharCode(b);
  return btoa(bin);
}

function bytesToHex(bytes: Uint8Array): string {
  return Array.from(bytes)
    .map((b) => b.toString(16).padStart(2, "0"))
    .join("");
}

async function hmacRaw(alg: "SHA-1" | "SHA-256", keyBytes: Uint8Array, msg: string): Promise<Uint8Array> {
  const key = await crypto.subtle.importKey(
    "raw",
    keyBytes,
    { name: "HMAC", hash: alg },
    false,
    ["sign"]
  );
  return new Uint8Array(await crypto.subtle.sign("HMAC", key, te.encode(msg)));
}

async function sha256Hex(msg: string): Promise<string> {
  const buf = new Uint8Array(await crypto.subtle.digest("SHA-256", te.encode(msg)));
  return bytesToHex(buf);
}

export async function dispatchSmsOtp(
  env: GatewayEnv,
  e164Phone: string,
  plainPhone: string | undefined,
  code: string,
  purpose: OtpPurpose
): Promise<{ provider: string }> {
  const provider = detectSmsProvider(env);
  if (!provider) {
    throw new GatewayNotConfiguredError("sms");
  }

  if (provider === "aliyun") {
    const phoneParam = plainPhone || e164Phone.replace(/^\+/, "");
    const nonce = bytesToHex(crypto.getRandomValues(new Uint8Array(12)));
    const timestamp = new Date().toISOString().replace(/\.\d{3}Z$/, "Z");
    const params: Record<string, string> = {
      AccessKeyId: env.ALIYUN_ACCESS_KEY_ID!,
      Action: "SendSms",
      Format: "JSON",
      PhoneNumbers: phoneParam,
      RegionId: "cn-hangzhou",
      SignName: env.ALIYUN_SMS_SIGN_NAME!,
      SignatureMethod: "HMAC-SHA1",
      SignatureNonce: nonce,
      SignatureVersion: "1.0",
      TemplateCode: env.ALIYUN_SMS_TEMPLATE_CODE!,
      TemplateParam: JSON.stringify({ code }),
      Timestamp: timestamp,
      Version: "2017-05-25",
    };
    const canonical = Object.keys(params)
      .sort()
      .map((k) => `${rfc3986Encode(k)}=${rfc3986Encode(params[k])}`)
      .join("&");
    const stringToSign = `POST&${rfc3986Encode("/")}&${rfc3986Encode(canonical)}`;
    const sigBytes = await hmacRaw("SHA-1", te.encode(`${env.ALIYUN_ACCESS_KEY_SECRET!}&`), stringToSign);
    const body = `${canonical}&Signature=${rfc3986Encode(bytesToBase64(sigBytes))}`;

    const resp = await fetch("https://dysmsapi.aliyuncs.com/", {
      method: "POST",
      headers: { "Content-Type": "application/x-www-form-urlencoded" },
      body,
    });
    const json = (await resp.json().catch(() => ({}))) as { Code?: string; Message?: string };
    if (!resp.ok || (json.Code && json.Code !== "OK")) {
      throw new Error(json.Message || `短信发送失败 (${resp.status})`);
    }
    return { provider };
  }

  if (provider === "tencent") {
    const host = "sms.tencentcloudapi.com";
    const service = "sms";
    const timestamp = Math.floor(Date.now() / 1000);
    const date = new Date(timestamp * 1000).toISOString().slice(0, 10);
    const payload = JSON.stringify({
      PhoneNumberSet: [e164Phone],
      SmsSdkAppId: env.TENCENT_SMS_APP_ID!,
      SignName: env.TENCENT_SMS_SIGN_NAME!,
      TemplateId: env.TENCENT_SMS_TEMPLATE_ID!,
      TemplateParamSet: [code, "5"],
    });
    const hashedPayload = await sha256Hex(payload);
    const canonicalHeaders = `content-type:application/json; charset=utf-8\nhost:${host}\nx-tc-action:sendsms\n`;
    const signedHeaders = "content-type;host;x-tc-action";
    const canonicalRequest = `POST\n/\n\n${canonicalHeaders}\n${signedHeaders}\n${hashedPayload}`;
    const credentialScope = `${date}/${service}/tc3_request`;
    const stringToSign = `TC3-HMAC-SHA256\n${timestamp}\n${credentialScope}\n${await sha256Hex(canonicalRequest)}`;

    const secretDate = await hmacRaw("SHA-256", te.encode(`TC3${env.TENCENT_SECRET_KEY!}`), date);
    const secretService = await hmacRaw("SHA-256", secretDate, service);
    const secretSigning = await hmacRaw("SHA-256", secretService, "tc3_request");
    const signature = bytesToHex(await hmacRaw("SHA-256", secretSigning, stringToSign));
    const authorization = `TC3-HMAC-SHA256 Credential=${env.TENCENT_SECRET_ID!}/${credentialScope}, SignedHeaders=${signedHeaders}, Signature=${signature}`;

    const resp = await fetch(`https://${host}/`, {
      method: "POST",
      headers: {
        Authorization: authorization,
        "Content-Type": "application/json; charset=utf-8",
        Host: host,
        "X-TC-Action": "SendSms",
        "X-TC-Timestamp": String(timestamp),
        "X-TC-Version": "2021-01-11",
        "X-TC-Region": "ap-guangzhou",
      },
      body: payload,
    });
    const json = (await resp.json().catch(() => ({}))) as {
      Response?: { Error?: { Message?: string }; SendStatusSet?: { Code?: string; Message?: string }[] };
    };
    const sendCode = json.Response?.SendStatusSet?.[0]?.Code;
    if (!resp.ok || json.Response?.Error || (sendCode && sendCode !== "Ok")) {
      throw new Error(
        json.Response?.Error?.Message ||
          json.Response?.SendStatusSet?.[0]?.Message ||
          `短信发送失败 (${resp.status})`
      );
    }
    return { provider };
  }

  if (provider === "twilio") {
    const label = purposeLabel(purpose);
    const form = new URLSearchParams();
    form.set("To", e164Phone);
    form.set("From", env.TWILIO_FROM_NUMBER!);
    form.set("Body", `【Qlink】您的${label}验证码为 ${code}，5 分钟内有效。`);
    const basic = btoa(`${env.TWILIO_ACCOUNT_SID!}:${env.TWILIO_AUTH_TOKEN!}`);
    const resp = await fetch(
      `https://api.twilio.com/2010-04-01/Accounts/${encodeURIComponent(env.TWILIO_ACCOUNT_SID!)}/Messages.json`,
      {
        method: "POST",
        headers: {
          Authorization: `Basic ${basic}`,
          "Content-Type": "application/x-www-form-urlencoded",
        },
        body: form.toString(),
      }
    );
    if (!resp.ok) {
      throw new Error(`短信发送失败 (${resp.status})`);
    }
    return { provider };
  }

  // Custom SMS Webhook
  const headers: Record<string, string> = { "Content-Type": "application/json" };
  if (env.SMS_WEBHOOK_TOKEN) {
    headers["Authorization"] = `Bearer ${env.SMS_WEBHOOK_TOKEN}`;
  }
  const resp = await fetch(env.SMS_WEBHOOK_URL!, {
    method: "POST",
    headers,
    body: JSON.stringify({
      phone: e164Phone,
      plain_phone: plainPhone,
      code,
      purpose,
      expires_in_sec: 300,
    }),
  });
  if (!resp.ok) {
    throw new Error(`短信网关响应异常 (${resp.status})`);
  }
  return { provider };
}

export class GatewayNotConfiguredError extends Error {
  readonly channel: OtpChannel;
  constructor(channel: OtpChannel) {
    super(channel === "sms" ? "短信服务暂未开通，请先使用密码或扫码登录" : "邮件服务暂未开通，请先使用密码或扫码登录");
    this.channel = channel;
  }
}
