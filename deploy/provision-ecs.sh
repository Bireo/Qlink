#!/usr/bin/env bash
set -euo pipefail

echo "=== [1/4] Installing nginx, jq, certbot ==="
dnf install -y -q nginx jq curl ca-certificates
if ! command -v certbot >/dev/null 2>&1; then
  dnf install -y -q epel-release 2>/dev/null || true
  dnf install -y -q certbot python3-certbot-nginx 2>/dev/null || pip3 install -q certbot certbot-nginx 2>/dev/null || true
fi

echo "=== [2/4] Preparing directories, env & systemd unit ==="
mkdir -p /opt/qlink /var/lib/qlink /etc/qlink

if [[ ! -f /etc/qlink/hub.env ]]; then
cat >/etc/qlink/hub.env <<'EOF'
QLINK_HUB_WS_BIND=127.0.0.1:9000
QLINK_HUB_STUN_BIND=0.0.0.0:3478
QLINK_HUB_RELAY_BIND=0.0.0.0:3479
QLINK_HUB_PUBLIC_HOST=8.156.41.13
QLINK_HUB_DATA_FILE=/var/lib/qlink/accounts.json
QLINK_RELAY_MAX_MBPS=50
# === CF-First Stateless WS Relay Data Plane (optional, empty = Aliyun UDP only) ===
# QLINK_CF_RELAY_WS_URL=wss://<your-cf-worker-domain>/ws-relay
# QLINK_CF_RELAY_HMAC_SECRET=
QLINK_TRUSTED_PROXIES=127.0.0.1,::1
QLINK_ALLOWED_ORIGINS=tauri://localhost,http://tauri.localhost,https://tauri.localhost,https://typeflow.l.cd,https://qlinkapp.top,https://hub.qlinkapp.top,http://8.156.41.13
QLINK_REQUIRE_SIGNATURE=false
QLINK_REQUIRE_CAPTCHA_REGISTER=false
QLINK_POW_DIFFICULTY=14
QLINK_ADMIN_EMAILS=3347567186@qq.com
RUST_LOG=qlink_hub=info,qlink_net=info,qlink_security_audit=warn

# === Email OTP (SMTP / Resend / Brevo) ===
# SMTP_HOST=smtp.qq.com
# SMTP_PORT=465
# SMTP_USER=3347567186@qq.com
# SMTP_PASS=
# SMTP_FROM=3347567186@qq.com
# SMTP_FROM_NAME=Qlink

# === SMS OTP (Aliyun Dysmsapi / Tencent Cloud SMS) ===
# ALIYUN_ACCESS_KEY_ID=
# ALIYUN_ACCESS_KEY_SECRET=
# ALIYUN_SMS_SIGN_NAME=
# ALIYUN_SMS_TEMPLATE_CODE=
EOF
chmod 600 /etc/qlink/hub.env
fi

cat >/etc/systemd/system/qlink-hub.service <<'EOF'
[Unit]
Description=Qlink Hub (Signaling + Accounts + OTP + STUN + UDP/WSS Relay)
After=network-online.target
Wants=network-online.target

[Service]
Type=simple
EnvironmentFile=/etc/qlink/hub.env
ExecStart=/usr/local/bin/qlink-hub
Restart=always
RestartSec=2
LimitNOFILE=65536
NoNewPrivileges=true
ProtectSystem=full
ReadWritePaths=/var/lib/qlink

[Install]
WantedBy=multi-user.target
EOF

echo "=== [3/4] Configuring Nginx reverse proxy ==="
cat >/etc/nginx/conf.d/qlink-hub.conf <<'EOF'
server {
    listen 80 default_server;
    listen [::]:80 default_server;
    server_name qlinkapp.top hub.qlinkapp.top api.qlinkapp.top _;

    server_tokens off;
    client_max_body_size 2m;

    location ^~ /downloads/ {
        rewrite ^/downloads/(.*)$ https://github.com/Bireo/Qlink/releases/latest/download/$1? redirect;
    }

    location ~ ^(/api/qlink)?/ws$ {
        proxy_pass http://127.0.0.1:9000;
        proxy_http_version 1.1;
        proxy_set_header Upgrade $http_upgrade;
        proxy_set_header Connection "upgrade";
        proxy_set_header Host $host;
        proxy_set_header X-Real-IP $remote_addr;
        proxy_set_header X-Forwarded-For $remote_addr;
        proxy_set_header X-Forwarded-Proto $scheme;
        proxy_read_timeout 3600s;
        proxy_send_timeout 3600s;
        proxy_buffering off;
    }

    location / {
        proxy_pass http://127.0.0.1:9000;
        proxy_http_version 1.1;
        proxy_set_header Host $host;
        proxy_set_header X-Real-IP $remote_addr;
        proxy_set_header X-Forwarded-For $remote_addr;
        proxy_set_header X-Forwarded-Proto $scheme;
        proxy_read_timeout 60s;
    }
}
EOF

if grep -q "default_server" /etc/nginx/nginx.conf; then
  sed -i 's/listen\s*80 default_server;/listen 8089;/g; s/listen\s*\[::\]:80 default_server;/listen [::]:8089;/g' /etc/nginx/nginx.conf
fi

nginx -t
systemctl enable --now nginx

echo "=== [4/4] Opening firewalld ports & installing helper scripts ==="
firewall-cmd --permanent --add-port=80/tcp >/dev/null 2>&1 || true
firewall-cmd --permanent --add-port=443/tcp >/dev/null 2>&1 || true
firewall-cmd --permanent --add-port=3478/udp >/dev/null 2>&1 || true
firewall-cmd --permanent --add-port=3479/udp >/dev/null 2>&1 || true
firewall-cmd --reload >/dev/null 2>&1 || true

cat >/opt/qlink/enable-https.sh <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
DOMAIN="${1:-hub.qlinkapp.top}"
EMAIL="${2:-3347567186@qq.com}"
echo "Requesting Let's Encrypt TLS certificate for ${DOMAIN}..."
certbot --nginx -d "${DOMAIN}" --non-interactive --agree-tos -m "${EMAIL}" --redirect
sed -i "s|^QLINK_HUB_PUBLIC_HOST=.*|QLINK_HUB_PUBLIC_HOST=${DOMAIN}|" /etc/qlink/hub.env
systemctl restart qlink-hub
nginx -t && systemctl reload nginx
echo "HTTPS enabled! Verify: curl -fsS https://${DOMAIN}/health"
EOF
chmod +x /opt/qlink/enable-https.sh

cat >/opt/qlink/config-otp.sh <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
ENV_FILE="/etc/qlink/hub.env"
set_kv() {
  local k="$1" v="$2"
  sed -i "/^#\?\s*${k}=/d" "$ENV_FILE"
  printf '%s=%s\n' "$k" "$v" >> "$ENV_FILE"
}
case "${1:-}" in
  smtp)
    set_kv SMTP_HOST "$2"
    set_kv SMTP_PORT "$3"
    set_kv SMTP_USER "$4"
    set_kv SMTP_PASS "$5"
    set_kv SMTP_FROM "${6:-$4}"
    set_kv SMTP_FROM_NAME "Qlink"
    ;;
  aliyun-sms)
    set_kv ALIYUN_ACCESS_KEY_ID "$2"
    set_kv ALIYUN_ACCESS_KEY_SECRET "$3"
    set_kv ALIYUN_SMS_SIGN_NAME "$4"
    set_kv ALIYUN_SMS_TEMPLATE_CODE "$5"
    ;;
  tencent-sms)
    set_kv TENCENT_SECRET_ID "$2"
    set_kv TENCENT_SECRET_KEY "$3"
    set_kv TENCENT_SMS_APP_ID "$4"
    set_kv TENCENT_SMS_SIGN_NAME "$5"
    set_kv TENCENT_SMS_TEMPLATE_ID "$6"
    ;;
  resend)
    set_kv RESEND_API_KEY "$2"
    set_kv RESEND_FROM "$3"
    ;;
  *)
    echo "Usage: $0 {smtp|aliyun-sms|tencent-sms|resend} ..."
    exit 1
    ;;
esac
chmod 600 "$ENV_FILE"
systemctl restart qlink-hub
sleep 1
curl -fsS http://127.0.0.1:9000/health && echo ""
EOF
chmod +x /opt/qlink/config-otp.sh

echo "=== ECS BASE PROVISIONING COMPLETE ==="
firewall-cmd --list-ports
nginx -v 2>&1
command -v certbot || echo "certbot: not installed yet"
