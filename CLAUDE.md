# Qlink Agent 指令（死规则）

本仓库所有强制开发与发布死规则统一维护于 [AGENTS.md](AGENTS.md) 与 [docs/RELEASE_RULES.md](docs/RELEASE_RULES.md)，执行任何任务前必须阅读并严格遵守：

1. **阿里云零安装包流量**：阿里云（`8.156.41.13`）只负责用户数据、信令、STUN、中转与辅助公网服务；**所有安装包发布、应用内更新源（`update-manifest.json` / `altstore-source.json`）及官网 `qlinkapp.top` 下载链接必须 100% 走 GitHub Releases**，禁止在阿里云存放或分发任何安装包（`/downloads/*` 仅做 302 跳转至 GitHub Releases）。
2. **更新简介最精简**：GitHub Release、官网 `releases.js`、`update-manifest.json` 的更新简介严禁冗长，保持 **2~4 条极简短句**即可。
3. **iOS 26 液态玻璃守卫**：正式版 `Qlink-iOS-*.ipa` 必须通过 Xcode 26+（`iphoneos26+` SDK）构建，不得丢失原生 Liquid Glass 特性。
