<#
.SYNOPSIS
  One-click configuration for Qlink Cloudflare Hub Email & SMS OTP Gateways.
.DESCRIPTION
  Sets Cloudflare Worker Secrets via `wrangler secret put` so Qlink Hub can dispatch real Email and SMS verification codes.
  Supports:
    - Email: Resend (recommended), Brevo, Mailgun, Custom Webhook
    - SMS: Aliyun Dysmsapi, Tencent Cloud SMS, Twilio, Custom Webhook
#>
param(
  [ValidateSet("resend", "brevo", "mailgun", "email-webhook", "aliyun", "tencent", "twilio", "sms-webhook", "status")]
  [string]$Provider = "status"
)

$ErrorActionPreference = "Stop"
$cfDir = Join-Path $PSScriptRoot "..\deploy\cf-hub"
Push-Location $cfDir

try {
  if ($Provider -eq "status") {
    Write-Host "=== Current Cloudflare Worker Secrets ===" -ForegroundColor Cyan
    npx --yes wrangler secret list
    Write-Host "`n=== Live Gateway Health ===" -ForegroundColor Cyan
    (Invoke-RestMethod -Uri "https://typeflow.l.cd/api/qlink/health" -TimeoutSec 10) | ConvertTo-Json
    return
  }

  $keys = switch ($Provider) {
    "resend"        { @("RESEND_API_KEY", "RESEND_FROM") }
    "brevo"         { @("BREVO_API_KEY", "BREVO_FROM_EMAIL", "BREVO_FROM_NAME") }
    "mailgun"       { @("MAILGUN_API_KEY", "MAILGUN_DOMAIN", "MAILGUN_FROM") }
    "email-webhook" { @("EMAIL_WEBHOOK_URL", "EMAIL_WEBHOOK_TOKEN") }
    "aliyun"        { @("ALIYUN_ACCESS_KEY_ID", "ALIYUN_ACCESS_KEY_SECRET", "ALIYUN_SMS_SIGN_NAME", "ALIYUN_SMS_TEMPLATE_CODE") }
    "tencent"       { @("TENCENT_SECRET_ID", "TENCENT_SECRET_KEY", "TENCENT_SMS_APP_ID", "TENCENT_SMS_SIGN_NAME", "TENCENT_SMS_TEMPLATE_ID") }
    "twilio"        { @("TWILIO_ACCOUNT_SID", "TWILIO_AUTH_TOKEN", "TWILIO_FROM_NUMBER") }
    "sms-webhook"   { @("SMS_WEBHOOK_URL", "SMS_WEBHOOK_TOKEN") }
  }

  foreach ($k in $keys) {
    Write-Host "Configuring secret: $k" -ForegroundColor Yellow
    npx --yes wrangler secret put $k
  }
  Write-Host "`nDone! Checking live /health status..." -ForegroundColor Green
  (Invoke-RestMethod -Uri "https://typeflow.l.cd/api/qlink/health" -TimeoutSec 10) | ConvertTo-Json
} finally {
  Pop-Location
}
