#!/usr/bin/env bash
# Qlink Hub One-Click Production Deployment for Aliyun ECS (Ubuntu/Debian/Alibaba Cloud Linux/CentOS)
# Usage:
#   bash setup-aliyun.sh <PUBLIC_IP_OR_DOMAIN> [DOMAIN_FOR_HTTPS]
set -euo pipefail

PUBLIC_HOST="${1:-}"
HTTPS_DOMAIN="${2:-}"

if [[ -z "$PUBLIC_HOST" ]]; then
  PUBLIC_HOST="$(curl -fsSL --max-time 5 https://api.ipify.org || hostname -I | awk '{print $1}')"
fi

echo "=== [1/5] Preparing /opt/qlink & /var/lib/qlink (PUBLIC_HOST=${PUBLIC_HOST}) ==="
mkdir -p /opt/qlink /var/lib/qlink /etc/qlink

if ! command -v nginx >/dev/null 2>&1; then
  if command -v apt-get >/dev/null 2>&1; then
    apt-get update -qq && apt-get install -y -qq nginx curl ca-certificates
  elif command -v dnf >/dev/null 2>&1; then
    dnf install -y -q nginx curl ca-certificates
  elif command -v yum >/dev/null 2>&1; then
    yum install -y -q nginx curl ca-certificates
  fi
fi

echo "=== [2/5] Installing Qlink environment config (/etc/qlink/hub.env) ==="
if [[ ! -f /etc/qlink/hub.env ]]; then
  cat >/etc/qlink/hub.env <<EOF
QLINK_HUB_WS_BIND=127.0.0.1:9000
QLINK_HUB_STUN_BIND=0.0.0.0:3478
QLINK_HUB_STUN2_BIND=0.0.0.0:3480
QLINK_HUB_RELAY_BIND=0.0.0.0:3479
QLINK_HUB_PUBLIC_HOST=${PUBLIC_HOST}
QLINK_HUB_DATA_FILE=/var/lib/qlink/accounts.json
QLINK_RELAY_MAX_MBPS=12
QLINK_HUB_GLOBAL_MAX_MBPS=18
QLINK_ASSIST_MAX_KBPS=512
QLINK_ENABLE_BGP_ASSIST=true
QLINK_RELAY_WORKERS=2
QLINK_CF_RELAY_WS_URL=
QLINK_CF_RELAY_HMAC_SECRET=
QLINK_TRUSTED_PROXIES=127.0.0.1,::1
QLINK_ALLOWED_ORIGINS=tauri://localhost,http://tauri.localhost,https://tauri.localhost,https://typeflow.l.cd
QLINK_REQUIRE_SIGNATURE=false
QLINK_REQUIRE_CAPTCHA_REGISTER=false
QLINK_POW_DIFFICULTY=14
QLINK_ADMIN_EMAILS=3347567186@qq.com
RUST_LOG=qlink_hub=info,qlink_net=info,qlink_security_audit=warn
EOF
  chmod 600 /etc/qlink/hub.env
fi

echo "=== [3/5] Installing systemd unit (/etc/systemd/system/qlink-hub.service) ==="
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

systemctl daemon-reload
systemctl enable qlink-hub
if [[ -x /usr/local/bin/qlink-hub ]]; then
  systemctl restart qlink-hub
fi

echo "=== [4/5] Configuring Nginx reverse proxy ==="
NGINX_CONF="/etc/nginx/conf.d/qlink-hub.conf"
SERVER_NAME="${HTTPS_DOMAIN:-_}"
rm -f /etc/nginx/sites-enabled/default 2>/dev/null || true

cat >"${NGINX_CONF}" <<EOF
server {
    listen 80;
    listen [::]:80;
    server_name ${SERVER_NAME};

    server_tokens off;
    client_max_body_size 2m;

    location ^~ /downloads/ {
        rewrite ^/downloads/(.*)\$ https://github.com/Bireo/Qlink/releases/latest/download/\$1? redirect;
    }

    location ~ ^(/api/qlink)?/ws\$ {
        proxy_pass http://127.0.0.1:9000;
        proxy_http_version 1.1;
        proxy_set_header Upgrade \$http_upgrade;
        proxy_set_header Connection "upgrade";
        proxy_set_header Host \$host;
        proxy_set_header X-Real-IP \$remote_addr;
        proxy_set_header X-Forwarded-For \$remote_addr;
        proxy_set_header X-Forwarded-Proto \$scheme;
        proxy_read_timeout 3600s;
        proxy_send_timeout 3600s;
        proxy_buffering off;
    }

    location / {
        proxy_pass http://127.0.0.1:9000;
        proxy_http_version 1.1;
        proxy_set_header Host \$host;
        proxy_set_header X-Real-IP \$remote_addr;
        proxy_set_header X-Forwarded-For \$remote_addr;
        proxy_set_header X-Forwarded-Proto \$scheme;
        proxy_read_timeout 60s;
    }
}
EOF

nginx -t
systemctl enable nginx
systemctl restart nginx

echo "=== [5/5] Kernel UDP/BBR tuning & firewall ports (80/tcp, 443/tcp, 3478/udp, 3479/udp, 3480/udp) ==="
cat >/etc/sysctl.d/99-qlink.conf <<'EOF'
net.core.rmem_max = 16777216
net.core.wmem_max = 16777216
net.core.rmem_default = 2097152
net.core.wmem_default = 2097152
net.core.netdev_max_backlog = 16384
net.core.default_qdisc = fq
net.ipv4.tcp_congestion_control = bbr
EOF
sysctl --system >/dev/null 2>&1 || true

if command -v ufw >/dev/null 2>&1 && ufw status | grep -q "Status: active"; then
  ufw allow 80/tcp || true
  ufw allow 443/tcp || true
  ufw allow 3478/udp || true
  ufw allow 3479/udp || true
  ufw allow 3480/udp || true
elif command -v firewall-cmd >/dev/null 2>&1 && systemctl is-active --quiet firewalld; then
  firewall-cmd --permanent --add-port=80/tcp || true
  firewall-cmd --permanent --add-port=443/tcp || true
  firewall-cmd --permanent --add-port=3478/udp || true
  firewall-cmd --permanent --add-port=3479/udp || true
  firewall-cmd --permanent --add-port=3480/udp || true
  firewall-cmd --reload || true
fi

echo "=== Health check ==="
sleep 1
curl -fsS http://127.0.0.1:9000/health && echo ""
echo "Qlink Hub deployment complete!"
