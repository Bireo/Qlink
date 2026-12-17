# Qlink 发布与基础设施架构死规则

> 本文档为 Qlink 项目的强制架构与发版规范，所有开发者与 AI Agent 必须严格遵守。

## 1. 服务职责边界（严禁越界）

| 基础设施 | 允许承担的职责 | 严禁承担的职责 |
|---|---|---|
| **阿里云 ECS (`8.156.41.13`)** | 用户账号/设备数据、`qlink-hub` 信令服务、STUN、BGP 辅助打洞、中转兜底、轻量官网 HTML/CSS/JS | **严禁**托管、缓存或分发任何安装包（`.exe` / `.dmg` / `.ipa` / `.apk`）、更新包或大文件 |
| **GitHub Releases (`Bireo/Qlink`)** | 全端安装包托管与分发、`update-manifest.json`、`altstore-source.json`、`SHA256SUMS.txt` | — |

### 强制执行细节
- **客户端更新源**：Windows、macOS、iOS、Android 正式版均直接请求 `https://github.com/Bireo/Qlink/releases/latest/download/update-manifest.json`，所有平台下载 URL 必须为 `https://github.com/Bireo/Qlink/releases/download/v<VER>/...`。
- **iOS 自签更新源**：AltStore / SideStore / 全能签源统一使用 `https://github.com/Bireo/Qlink/releases/latest/download/altstore-source.json`，其 `downloadURL` 指向 GitHub Releases IPA 直链。
- **官网 `qlinkapp.top`**：`/data/releases.js` 及前端按钮中所有平台的主下载链接、备用链接、自签源链接全部指向 GitHub Releases，严禁引用 `/downloads/`。
- **阿里云 `/var/www/qlink-downloads/` 与 Nginx**：目录内禁止存放任何大体积安装包；Nginx `location ^~ /downloads/` 必须无条件执行 `return 302 https://github.com/Bireo/Qlink/releases/latest/download/$1;`（或等效 `rewrite ... redirect`），确保旧版本客户端零字节消耗阿里云出带宽。

## 2. 更新简介极简死规则

所有发布渠道（GitHub Release Body、官网 `releases.js`、`update-manifest.json` 的 `notes`、`altstore-source.json` 的 `versionDescription`）必须遵守：

- **最精简原则**：只写 2~4 条面向用户的极简要点（总字数约 60~120 字）。
- **禁止内容**：禁止罗列底层函数名、代码路径、压测日志或长段技术说明。

示例风格：
> - 更新源与官网下载全面迁移至 GitHub Releases
> - 优化连接延迟、帧率稳定性与跨端操控体验
> - 修复 macOS 启动会话缓存与两步验证问题

## 3. 发版必检清单

1. 全端版本号对齐（`Windows` / `macOS` / `iOS` / `Android` / `Hub`）。
2. GitHub Actions 云端全平台构建通过：
   - `Qlink_<VER>_x64-setup.exe`
   - `Qlink-macOS-<VER>.dmg`（Universal `x86_64 + arm64`）
   - `Qlink-iOS-<VER>.ipa`（Xcode 26+ / `iphoneos26+` SDK，保留原生 Liquid Glass）
   - `Qlink-Android-<VER>.apk`（16KB 页对齐 + 签名校验通过）
   - `qlink-hub-linux-x64`（musl 静态二进制）
3. GitHub Release 上传上述全部安装包、`SHA256SUMS.txt`、`update-manifest.json`、`altstore-source.json`。
4. 阿里云仅更新：
   - `/usr/local/bin/qlink-hub`（如有后端改动）
   - `/var/www/qlink-site/data/releases.js`（全部指向 GitHub Releases，简介极简）
   - `/var/lib/qlink/update-manifest.json`（兼容旧版客户端查询，内含链接 100% 指向 GitHub Releases）
   - 确认 `/var/www/qlink-downloads/` 不包含任何安装包且 `/downloads/*` 302 跳转 GitHub。
