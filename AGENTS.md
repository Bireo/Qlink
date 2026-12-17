# Qlink 开发与发布强制规范（死规则）

> **本文件为仓库级最高优先级硬性约束，任何 Agent（AI 助手）及开发者在执行开发、构建、发版、官网更新或运维任务时必须无条件遵守，禁止任何变通或违背。**

---

## 死规则 1：阿里云零安装包流量 — 更新源与下载全量走 GitHub Releases

1. **阿里云服务器（`8.156.41.13`）的唯一职责**：
   - 仅负责**用户账号/设备数据、信令（WebSocket/HTTP）、STUN、BGP 辅助打洞、中转兜底等公网核心服务**，以及极轻量官网静态页面（HTML/CSS/JS）。
   - **严禁**在阿里云存放、托管、代理转发或分发任何安装包、更新包或大体积二进制文件（`.exe` / `.dmg` / `.ipa` / `.apk` / 压缩包等）。
2. **全端安装包发布与更新源必须 100% 走 GitHub Releases**：
   - 所有平台（Windows / macOS / iOS / Android / Hub）的正式版安装包、校验文件（`SHA256SUMS.txt`）、应用内自动更新清单（`update-manifest.json`）及 iOS 自签更新源（`altstore-source.json`）**一律上传至 GitHub Releases（`https://github.com/Bireo/Qlink/releases`）** 并从 GitHub 拉取。
   - **官网 `qlinkapp.top` 的所有下载按钮、备用链接与自签源链接必须全部指向 GitHub Releases**，禁止出现指向阿里云 `/downloads/` 的下载链接。
   - **全端应用内自动更新**必须直接请求 `https://github.com/Bireo/Qlink/releases/latest/download/update-manifest.json`（及 GitHub Releases 安装包直链），禁止回落到阿里云下载二进制安装包。
   - **阿里云 Nginx `/downloads/` 路径**不得提供本地大文件静态服务，必须无条件 `302` 重定向到 `https://github.com/Bireo/Qlink/releases/latest/download/$1`，防止旧版本客户端消耗阿里云流量。

---

## 死规则 2：更新简介极简原则

1. 所有渠道的版本更新说明（包括 **GitHub Release 正文**、**官网 `releases.js` 更新摘要**、**`update-manifest.json` 的 `notes` 字段**、**`altstore-source.json` 的更新说明**）**必须最精简**。
2. **严禁**长篇大论、罗列代码文件名/函数名、或堆砌底层实现细节。
3. 格式标准：**2~4 条极简要点短句**（单句简洁直白，总字数控制在 60~120 字以内），仅说用户可感知的变化。

---

## 死规则 3：跨平台构建与质量守卫

1. **iOS 原生液态玻璃（Liquid Glass）不可退化**：
   - 正式版 `Qlink-iOS-*.ipa` **必须**使用 Xcode 26+（`iphoneos26+` SDK，GitHub Actions `macos-26` Runner）构建，严禁使用旧版 Xcode 打包导致 iOS 26 原生 `.glassEffect` 退化。
2. **macOS 正式包必须为通用架构**：
   - `Qlink-macOS-*.dmg` 必须为 Universal Binary（`x86_64 + arm64`）。
3. **凭据零残留**：
   - 严禁将任何 SSH 密码、GitHub PAT 或私钥写入仓库代码或日志；临时运维脚本用完必须立即删除。

详细架构与发版检查清单见 [docs/RELEASE_RULES.md](docs/RELEASE_RULES.md)。
