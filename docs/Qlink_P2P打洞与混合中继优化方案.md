# Qlink P2P 打洞提速、CF 优先秒开中继与建连可观测性实施方案

> 文档状态：已通过架构对齐（待审阅确认后分阶段编码落地）  
> 适用范围：`qlink-proto`、`qlink-net`、`qlink-core`、`qlink-hub`（阿里云）、`deploy/cf-hub`（Cloudflare Worker）、`qlink-mobile-ffi`、`apps/desktop`

---

## 1. 背景与核心设计原则

Qlink 当前已完成自研 **QUIC (`quinn`) + 单 UDP Socket 多路复用 (`MuxHandle`) + 4-Tier Free-First** 底座，但在实网建连速度、跨对称 NAT 首帧体感、中继成本控制与连接层可观测性上存在 4 个核心痛点：

1. **串行收集拖慢建连**：`CandidateTrickle` 虽已在协议层定义，但 `Viewer` 与 `Host` 均在建连前串行阻塞等待 `gather_candidates_with_report`（STUN 最长 `950ms` + UPnP 最长 `650ms`），两端叠加白耗 **1.3s ~ 1.9s**。
2. **对称 NAT 首连转圈久**：`race_free_first` 在 `p2p_grace`（最高 `4.5s`）超时前拒绝走中继，极端网络首次出画耗时 **5s ~ 7s**；且连上中继后 `migration.rs` 仅做被动单边探测，对称 NAT 很难靠后台升回 P2P。
3. **中继带宽成本结构倒挂**：主信令与账号库在阿里云 `qlink-hub`，目前默认优先触发阿里云 UDP Relay（带宽贵），尚未把廉价的 Cloudflare Worker 拆作独立中继数据面。
4. **连接层缺少量化闭环**：媒体层已有精细遥测，但建连层只有文本日志，无法量化 P2P 成功率、分段耗时、NAT 分布及 CF/阿里云流量占比。

### 已确认的架构决策（约束边界）

| 决策维度 | 最终方案 |
| :--- | :--- |
| **优化范围** | 核心三阶段高收益路线：**P0 双向 Trickle 提速 → P1 CF 优先秒开 + 后台协同升 P2P + 方案一防抖降级 → P2 建连埋点与 STUN 动态排序** |
| **外部节点策略** | **不依赖外部 EasyTier 公益节点**（保持纯 Qlink 自研轻量引擎，保留现有 `QLINK_ALLOW_OVERLAY_NICS` 可选开关） |
| **控制面与数据面拆分** | **控制面留在阿里云 `qlink-hub`**（账号、绑定、信令、双向 Trickle、埋点聚合）；**廉价中继数据面拆分给 CF Worker**（通过 `RelayGrant.relay_tls_addr` 下发 HMAC 短期 Token，CF 本地验签，零账号迁移、平时零阿里云数据流量）；CF 无响应时才回退阿里云 UDP Relay |
| **中继与 P2P 融合策略** | **常态极速模式（方案二融合）** + **极端弱网稳健降级模式（方案一保留）**：原生 P2P 优先；短窗/并发用 CF 秒出首帧，后台通过已通的 QUIC 控制通道协同双端补打洞并 `200ms` 双发无感升回 P2P；若中继高抖动或路径乒乓，自动降级为方案一（稳健短窗免费直连 + 严格防抖迟滞 + Make-Before-Break 热重连） |
| **版本兼容策略** | 双 Hub（`qlink-hub` + `cf-hub`）与客户端同步升级，**强制新版本客户端**（不写老版本回退分支，保持代码最简），通过升级 `QLINK_PROTOCOL_VERSION` 拦截旧端误连 |
| **监控落点** | 零外部数据库依赖：客户端异步 POST 匿名建连摘要至阿里云 `qlink-hub`，按天落盘 JSONL + 内存滚动统计，通过管理员接口 `/api/admin/p2p-stats` 查看 |

---

## 2. 目标总体架构

```mermaid
flowchart TD
    subgraph ControlPlane["控制面：阿里云 qlink-hub (低带宽/强一致)"]
        Acc["账号 / 设备绑定 / 管理员鉴权"]
        Sig["WebSocket 信令 + 双向 CandidateTrickle 转发"]
        Signer["HMAC-SHA256 短期 Token 签发 (RelayGrant)"]
        Stats["/api/telemetry/connect -> JSONL + /api/admin/p2p-stats"]
    end

    subgraph DataPlane["数据面：5 级混合连通与自动升降级"]
        T0["Tier 0: LAN 直连 (毫秒级同步发出)"]
        T1["Tier 1: 公网 IPv6 直连 (毫秒级同步发出)"]
        T2["Tier 2: 双向 Trickle IPv4 P2P (多STUN RTT排序 + UPnP + 步长预测 + 96口生日打洞)"]
        T3A["Tier 3A (秒开优先/零阿里云带宽): CF Worker 独立无状态 WS 中继 (relay_tls_addr)"]
        T3B["Tier 3B (终极兜底): 阿里云 UDP 3479 Relay -> 阿里云信令 WS Relay"]
        Promo["QUIC 控制通道 PunchSync 协同后台补打洞 -> 200ms 双发无感升回 P2P"]
        Safe["方案一降级守卫: 高抖动/乒乓时切稳健短窗 + 严格迟滞 + Make-Before-Break"]
    end

    Sig --> T0
    Sig --> T1
    Sig --> T2
    Signer -->|"relay_tls_addr + HMAC Token"| T3A
    Signer -->|"relay_udp_addr + 16B Token"| T3B
    T2 -.->|"短窗未通 / 并发秒开"| T3A
    T3A -.->|"CF 超时/失败"| T3B
    T3A --> Promo
    T3B --> Promo
    Promo -->|"3连胜 HMAC PONG"| T2
    T3A -.->|"极端弱网/频繁乒乓"| Safe
    T3B -.->|"极端弱网/频繁乒乓"| Safe
```

---

## 3. 分阶段详细实施方案

---

### 阶段 P0：双向 Trickle 候选流式下发（核心目标：建连耗时砍半，LAN/IPv6 < 300ms）

#### 3.1 问题根因
目前 `viewer.rs` 与 `host.rs` 在发送 `ConnectRequest` / `ConnectResponse` 之前均同步 `await gather_candidates_with_report(...)`，导致：
- Viewer 等 STUN/UPnP（`~650–950ms`）→ 发 `ConnectRequest`
- Host 再等 STUN/UPnP（`~650–950ms`）→ 发 `ConnectResponse`
- 两端才真正进入 `race_free_first` 开始打洞。

#### 3.2 协议与版本变更（`crates/qlink-proto`）
1. **`crates/qlink-proto/src/control.rs`**
   - 将协议版本常量升级为 `QLINK_PROTOCOL_VERSION_V3 = 3`、`MIN_SUPPORTED_PROTOCOL_VERSION = 3`（同步更新 `RegisterHost` / `ConnectRequest` / `Hello` 校验，确保双 Hub 与客户端强制对齐，不留老版本兼容分叉）。
2. **`crates/qlink-proto/src/signaling.rs`**
   - 保留现有 `CandidateTrickle { session_id, to_device_id, candidate }`，新增可选字段（或批量复用）：
     - `tag = 4`: `repeated Candidate candidates`（一次携带同一轮 STUN/UPnP 产出的多个候选，减少 WS 帧数；同时兼容单条 `candidate`）
     - `tag = 5`: `bool end_of_candidates`（标记本端候选收集完成，便于对端提前判定 NAT/停止无谓等待）
     - `tag = 6`: `uint32 nat_hint`（将本端轻量 NAT 分类 `Open/Cone/Sym(stride)/UdpBlocked` 随 Trickle 同步给对端，无需靠多条 `SrflxV4` 盲猜）

#### 3.3 双 Hub 双向转发改造（`crates/qlink-hub` + `deploy/cf-hub`）
1. **`crates/qlink-hub/src/lib.rs`**（L2505-L2524）
   - 当前仅校验 `s.viewer_tx.same_channel(&tx)` 并只查 `state.hosts`。
   - **改造为严格双向路由**：
     - 查 `pending_sessions.get(&trickle.session_id)`（并把 `PendingSession` 存活延长至 `60s`，且建连成功后可转入轻量的 `active_trickle_sessions` 表或在 `ws_relay_tunnels` 中保留 `viewer_tx`/`host_tx` 映射，确保建连后期的后台补打洞仍能发 Trickle）。
     - 若发送方 == `session.viewer_tx`，转发给 `session.host_tx`；
     - 若发送方 == `session.host_tx`，转发给 `session.viewer_tx`；
     - 其余来源直接丢弃，杜绝反射/伪造注入。
2. **`deploy/cf-hub/src/index.ts`**（L2497-L2507）
   - 同步补齐 `case 5` 的 `session_id` 归属校验与双向转发（`host -> viewer` 通过 `this.findViewerBySession(sessionId)` 投递；`viewer -> host` 通过 `this.getOnlineHosts().get(meta.targetDeviceId)` 投递）。

#### 3.4 候选流式收集与动态注入（`crates/qlink-net` + `crates/qlink-core`）
1. **`crates/qlink-net/src/connector.rs`**
   - 拆解 `gather_candidates_with_report` 为两步：
     - **`gather_instant_candidates(local_port) -> Vec<Candidate>`**：同步毫秒级获取物理网卡 LAN IPv4/IPv6、公网 IPv6 及（若开启的）Overlay 网卡候选。
     - **`spawn_trickle_gatherer(mux, stun_rx, stun_server, local_ips) -> mpsc::Receiver<TrickleEvent>`**：后台并发跑多 STUN（收到**第 1 个**有效 `SrflxV4` 就立即 emit，收到第 2 个完成 NAT 判定再 emit `NatClassified`）与 UPnP IGD（映射成功立即 emit），全部完成后发送 `EndOfCandidates`。
   - 升级 `race_free_first_with_policy` 签名，新增参数 `mut trickle_rx: mpsc::Receiver<Candidate>`（或 `TrickleUpdate`）：
     - 在主 `tokio::select!` 循环中增加分支 `Some(new_cand) = trickle_rx.recv()`：
     - 做 `is_sane_probe_target` 与 `MAX_REMOTE_CANDIDATES` 上限校验后插入 `targets` 并按优先级重排；
     - 立刻对该新候选发出首轮 `PROBE_PING`（无需等下一个 `45ms/65ms` tick）；
     - 动态刷新 `sym_hint` 与 `pred_targets`（一旦凑齐 2 个不同端口或收到对端 `nat_hint = Symmetric`，立即激活步长预测与生日打洞计时器）。
2. **`crates/qlink-core/src/viewer.rs` 与 `crates/qlink-core/src/host.rs`**
   - Viewer：建连时不再 `await gather_candidates_with_report`。`0ms` 拿到 `gather_instant_candidates` 直接发 `ConnectRequest`；后台 `spawn_trickle_gatherer` 边收 STUN/UPnP 边通过 `sig_tx` 发送 `CandidateTrickle` 给 Host；同时把 `sig_rx` 收到的 `CandidateTrickle` 路由进 `race_free_first` 的 `trickle_rx`。
   - Host：收到 `ConnectRequest` 后 `0ms` 拿到 `gather_instant_candidates` 立刻回复 `ConnectResponse` 并进入 `race_free_first + endpoint.accept()` 并发收敛；后台同步跑 `spawn_trickle_gatherer` 边收集边发 `CandidateTrickle` 给 Viewer；同时把来自 Viewer 的 `CandidateTrickle` 路由给本会话的 `trickle_rx`（需要在 `host.rs` 的会话分发循环里按 `session_id` 维护 `trickle_tx` 映射表，退出时 RAII 清理）。

#### 3.5 P0 验收标准
- 单元测试：双向 `CandidateTrickle` 转发鉴权（阿里云 Hub + CF Hub）、动态注入候选在 `race_free_first` 中立刻收敛。
- 性能指标：LAN / IPv6 建连时间从 `~1.5s` 降至 **`< 300ms`**；IPv4 公网 P2P 消除双端串行等待，建连提速 **`600ms ~ 1.0s`**。

---

### 阶段 P1：CF 独立中继秒出画面 + QUIC 协同后台升 P2P + 方案一稳健降级

#### 4.1 控制面与 CF 数据面拆分设计

##### A. 阿里云 `qlink-hub` 侧（Token 签发 + 终极兜底）
- **`crates/qlink-hub/src/lib.rs`**
  - `HubArgs` 新增 2 个可选参数/环境变量：
    - `--cf-relay-ws-url` / `QLINK_CF_RELAY_WS_URL`（如 `wss://relay.qlinkapp.top/ws-relay`）
    - `--cf-relay-hmac-secret` / `QLINK_CF_RELAY_HMAC_SECRET`（与 CF Worker 共享的 32 字节密钥）
  - 签发 `RelayGrant` 时：
    - `relay_udp_addr` = 阿里云 UDP 3479（不变，作为 Tier 3B 终极兜底）
    - `relay_tls_addr` = 若配置了 CF 中继，则生成带短期签名的 CF 中继连接 URI：
      `wss://<cf-domain>/ws-relay?sid=<session_id>&exp=<unix_ts>&sig=<base64url(HMAC-SHA256(secret, sid|exp))>`（有效期 `1800s`，即 30 分钟；两端通过独立参数 `role=v` / `role=h` 区分身份，不暴露任何账号信息）。
    - **注**：复用了现有 `RelayGrant.relay_tls_addr` 字段，零 Protobuf 破坏。

##### B. CF Worker 侧（独立无状态/按会话分片 WS 中继数据面）
- **`deploy/cf-hub/src/index.ts`**（或新建轻量 Worker 路由 `/ws-relay`）
  - 新增路由 `GET /ws-relay`：
    1. 校验 `sid`（16 字节 hex）、`exp`（未过期）、`role`（`v` 或 `h`）；
    2. 使用 WebCrypto `HMAC-SHA256` 对比 `env.QLINK_CF_RELAY_HMAC_SECRET` 与 `sig`（恒定时间比对），验签失败直接返回 `403`（零回源、抗盗刷）；
    3. 按 `session_id` 分片路由到独立 Durable Object：`env.QLINK_RELAY_DO.idFromName("relay:" + sid)`（**避免所有中继流量打爆单个 `global-hub-v2` DO**，水平无限扩展）；
    4. DO 内部极简逻辑：只维护 2 个 WebSocket 槽位 `[viewer, host]`，收到任意一方的 Binary Frame（密文 QUIC 包，端到端 E2EE，CF 不可解密），原样透传给另一方；空闲 `60s` 自动关闭释放；支持单连接限速防滥用。

##### C. 客户端多中继通道抽象（`crates/qlink-net/src/mux.rs`）
- 扩展 `PhysicalTarget` 与中继槽位，使 4 条底层路径可无缝热切换（对 `quinn` 始终伪装为同一个 `logical_peer`）：
  - `PhysicalTarget::Direct(SocketAddr)` — LAN / IPv6 / IPv4 P2P
  - `PhysicalTarget::CfWsRelay` — 独立连接 `relay_tls_addr` 的 CF WS 中继通道（**Tier 3A，秒开优先**）
  - `PhysicalTarget::UdpRelay(RelayRoute)` — 阿里云 UDP 3479 中继（**Tier 3B，CF 不可达时启用**）
  - `PhysicalTarget::SignalWsRelay` — 阿里云主信令复用 WS 中继（**Tier 3C，UDP 与 CF 同时被封时的最后保底**）
- 新增独立轻量客户端模块 **`crates/qlink-net/src/cf_relay.rs`**（~120 行）：
  - 连接 `relay_tls_addr`（支持 `open_proxied_tcp` 复用现有代理穿透能力，超时 `900ms` 速败）；
  - 建连后绑定 `MuxHandle` 的 `cf_ws_outbound_tx` 与 `ws_inbound_tx`；
  - 断连或超时自动通知上层无缝回退到 `UdpRelay`（阿里云）。

#### 4.2 双模式融合状态机（常态极速秒开 + 极端弱网方案一降级）

```mermaid
stateDiagram-v2
    [*] --> FastMode: 默认常态 (允许中继且非强制中继)
    FastMode --> DirectWon: 0~350ms LAN/IPv6/Cone P2P 命中
    FastMode --> CfRelayLive: 非LAN且 350ms 未通 (对称NAT直接 150ms 触发)
    CfRelayLive --> AliyunFallback: CF 握手超时(>900ms) 或连续丢包/静默
    CfRelayLive --> BgCoordPunch: QUIC首帧出画后立即启动
    AliyunFallback --> BgCoordPunch: QUIC首帧出画后立即启动
    BgCoordPunch --> DirectWon: 3连胜 HMAC PONG -> 200ms双发无感切回P2P
    DirectWon --> SafeModePlan1: 60s内发生>=2次黑洞/乒乓切换 或 中继高抖动
    CfRelayLive --> SafeModePlan1: 中继RTT剧烈抖动/反复断流
    SafeModePlan1 --> DirectWon: 稳健短窗(800ms)探测 + 严格迟滞防抖 + Make-Before-Break
```

1. **常态极速模式（方案二融合，默认开启）**
   - **LAN / 同网段保护**：本地检测到 LAN 候选时，先给 `180ms` 纯本地零中继窗口（避免局域网还去连 CF）。
   - **公网跨网段秒开**：
     - `t = 0ms`：双向 Trickle P2P 立即开打；同时**异步预连 CF WS 中继**（仅做 TLS+WS 握手，不发业务流量，几乎零成本）。
     - 若检测到本端或对端对称 NAT 且无 IPv6：`t = 150ms` 若 P2P 未胜出，立刻通过已预热的 **CF WS Relay** 发起 QUIC 握手出首帧（目标 `< 800ms` 出画面）。
     - 若非对称 NAT：`t = 350ms` P2P 未胜出则由 CF WS Relay 抢跑出首帧；若 P2P 在 QUIC 握手前先胜出，直接关闭 CF WS 零流量消耗。
     - **CF → 阿里云回退**：若 CF WS 握手超 `900ms` 失败、或通过 CF 发 QUIC Initial 超 `1500ms` 无响应，**立即自动回退激活阿里云 UDP 3479 Relay**（阿里云 UDP 若被封则最后切阿里云信令 WS）。
2. **已连中继后的“QUIC 控制通道协同后台补打洞”（核心创新点）**
   - 在 `crates/qlink-proto/src/control.rs` 新增 `ControlPayload::PunchSync(PunchSync)`（**`tag = 32`**）：
     ```protobuf
     message PunchSync {
       uint64 round_id = 1;
       bool allow_birthday = 2;      // 是否允许本轮执行有界生日打洞
       repeated Candidate fresh_candidates = 3; // 携带最新 STUN/UPnP 候选
     }
     ```
   - 首帧在中继上稳定出画 `1.0s` 后，Viewer 经已建立的 E2EE QUIC 控制通道下发 `PunchSync` 给 Host：
     - **双方同步执行一轮有界后台打洞**（第 1 轮常规/步长预测 `2s`，若含对称 NAT 再跑 1 轮轻量生日打洞 `32~64` 辅助 socket 限速平滑发包，避免影响当前中继视频流畅度）；
     - 只要连续 `3` 次 HMAC PONG 命中，立即复用 `migration.rs` 的 **`200ms` 双发重叠 + `SwitchPath`** 无感升级为免费 P2P 直连，**并在 `2s` 稳定后断开 CF/阿里云中继连接（释放中继资源）**！
     - 若前 2 轮协同打洞均失败，退回低频探测（`30s -> 60s -> 120s`），不浪费设备电量与路由器 NAT 表。
3. **极端弱网/不稳定降级模式（方案一完整保留）**
   - 在 `crates/qlink-net/src/migration.rs` 中新增 `StabilityGuard`（进程内按目标设备记忆 `10 分钟`）：
     - **触发条件（满足任一）**：
       1. 单会话 60 秒内发生 `>= 2` 次 `Direct <-> Relay` 乒乓切换；
       2. CF 与阿里云中继均出现连续高抖动（RTT 方差异常或 `> 1400ms` 黑洞自救触发）；
       3. 客户端主动重连（如移动端 4G/Wi-Fi 切换后的第 2 次自动重连）。
     - **降级行为（即方案一）**：
       1. 关闭激进 150ms/350ms 并发秒开，改为稳健短窗（默认 `800ms`，无 IPv6 对称 NAT `300ms`）先试免费直连；
       2. 提高升降级迟滞门槛（升级需连续 `5` 次 PONG 且 RTT 稳定；黑洞自救窗口按实测 RTT 放宽至 `max(1800ms, 6*RTT)`，杜绝频繁切路）；
       3. 持续 `> 3s` 断流时直接触发 **Make-Before-Break** 双 QUIC 无缝热接管，并在状态栏提示用户当前处于弱网稳健模式。

#### 4.3 P1 验收标准
- **成本验证**：CF 正常时，100% 兜底/秒开中继流量走 CF Worker，阿里云 UDP 3479 与信令 WS 零媒体流量；模拟封禁 CF 域名后 `< 2s` 自动回退阿里云 UDP Relay。
- **首帧验证**：双对称 NAT 环境下首次出画时间从 `5~7s` 压至 **`< 1.2s`**，并在出画后 `3~6s` 内后台无感切回 P2P（画面零断流、音频无爆音）。
- **稳定性验证**：注入 400ms~2000ms 间歇性黑洞与丢包，验证 `StabilityGuard` 正确切入方案一防抖模式，不再反复乒乓。

---

### 阶段 P2：建连层轻量埋点观测 + STUN 池动态 RTT 排序

#### 5.1 客户端建连埋点结构（零隐私泄露）
在 `crates/qlink-net/src/diag.rs`（或新建 `telemetry_connect.rs`）定义 `ConnectTelemetryReport`（不含任何公网 IP、设备名、账号或明文画面信息）：
- `client_version`、`platform`（win/android/ios）、`protocol_version`
- `local_nat`、`remote_nat`（枚举：`Open/Cone/SymStride/SymRandom/UdpBlocked/Unknown`）
- `mode`（`FastMode` / `SafeModePlan1` / `ForceRelay`）
- `initial_route`（`LanDirect / Ipv6Direct / Ipv4P2p / CfWsRelay / AliyunUdpRelay / AliyunWsRelay`）
- `final_route`、`promoted_to_p2p: bool`、`promote_elapsed_ms: Option<u32>`
- 分段耗时（ms）：`signaling_ms`、`first_stun_ms`、`race_ms`、`quic_handshake_ms`、`first_frame_ms`
- `birthday_used: bool`、`cf_fallback_to_aliyun: bool`、`success: bool`、`fail_reason: Option<String>`

客户端在首次出画（或后台升级 P2P 完成 / 建连失败）时，**异步 Fire-and-Forget** `POST /api/telemetry/connect` 到阿里云 `qlink-hub`（超时 `2s`，失败静默忽略，绝不阻塞主流程）。

#### 5.2 阿里云 `qlink-hub` 零 DB 聚合接口
- **`crates/qlink-hub/src/lib.rs`**（复用现有 `accounts.rs` 的 `is_admin` 鉴权与 `tower_governor` 限流）：
  - `POST /api/telemetry/connect`：校验登录态或基础格式 + 限流，追加写入按天滚动的 `data/telemetry-YYYY-MM-DD.jsonl`（默认保留 14 天自动清理），同时更新内存中的滚动窗口聚合器（最近 24h / 7d）。
  - `GET /api/admin/p2p-stats`（仅管理员可访问）：直接返回 JSON 看板指标：
    - 总建连数、建连成功率、**P2P 最终占比**、**后台升回 P2P 转化率**
    - **CF 中继占比 vs 阿里云中继占比**（直观验证成本节省效果）
    - 首帧耗时与建连耗时 `P50 / P90 / P95`
    - 按 `(local_nat, remote_nat)` 组合分组的打洞成功率与生日攻击命中率
    - Top 5 失败原因分布
- **桌面端可选展示**：在现有诊断页 / 管理员设置页增加“查看实时打洞大盘”按钮，直接调用 `/api/admin/p2p-stats` 渲染表格。

#### 5.3 STUN 池按 RTT 动态排序与轻量预热
- **`crates/qlink-net/src/connector.rs`**
  - 维护进程内静态 `StunScoreBoard`（`Mutex<HashMap<SocketAddr, StunNodeStats>>`，记录 EWMA RTT 与连续超时次数）：
    - 每次 `spawn_trickle_gatherer` 优先向评分最高的 **4 个不同 IP 的 STUN 节点**首轮齐发（避免每次无脑轰炸全部 9 个节点，减少 UDP 抖动）；若 `180ms` 内未收齐 2 个回复再补发其余备用节点。
    - 超时节点自动降权，每 10 分钟衰减恢复一次避免永久拉黑。
  - **Host 侧空闲轻量预热**：`qlink-host-win` 注册在线后及每 10 分钟（或网络切换事件触发时）在后台轻量跑一次 STUN 池 RTT 刷新与 NAT 类型检测，保持 `StunScoreBoard` 与 `local_nat` 始终为热状态（注意：由于每个会话仍绑定独立端口，不缓存跨端口公网端口，只缓存 STUN 节点排名与本端 NAT 行为）。

---

## 4. 涉及文件修改清单总览

| 阶段 | 模块 / 文件 | 改动摘要 |
| :--- | :--- | :--- |
| **P0** | `crates/qlink-proto/src/control.rs` | 协议版本升级至 `V3`；预留并定义 `PunchSync` (`tag = 32`) |
| **P0** | `crates/qlink-proto/src/signaling.rs` | 扩展 `CandidateTrickle`（`candidates`、`end_of_candidates`、`nat_hint`） |
| **P0** | `crates/qlink-hub/src/lib.rs` | `CandidateTrickle` 双向转发与 `session_id` 归属校验；延长会话映射生命周期 |
| **P0** | `deploy/cf-hub/src/index.ts` | 同步补齐 `case 5` 双向转发与会话归属校验 |
| **P0** | `crates/qlink-net/src/connector.rs` | 拆分 `gather_instant_candidates` + `spawn_trickle_gatherer`；`race_free_first` 支持动态 `trickle_rx` 注入 |
| **P0** | `crates/qlink-core/src/viewer.rs` & `host.rs` | 取消建连前串行等待，接入双向 Trickle 收发管道 |
| **P1** | `crates/qlink-hub/src/lib.rs` | 新增 `QLINK_CF_RELAY_WS_URL` / `QLINK_CF_RELAY_HMAC_SECRET`，签发 `RelayGrant.relay_tls_addr` |
| **P1** | `deploy/cf-hub/src/index.ts` & `wrangler.toml` | 新增 `/ws-relay` 路由、HMAC 本地验签及按 `sid` 分片的轻量 `QlinkRelayDO` |
| **P1** | `crates/qlink-net/src/cf_relay.rs`（新增） | CF 独立 WS 中继连接器（`900ms` 速败、支持代理、对接 `MuxHandle`） |
| **P1** | `crates/qlink-net/src/mux.rs` | 区分 `CfWsRelay` / `UdpRelay` / `SignalWsRelay` 物理目标与独立热切换 |
| **P1** | `crates/qlink-net/src/migration.rs` | 新增 `StabilityGuard`（方案一自动降级守卫）+ 协同后台打洞触发逻辑 |
| **P1** | `crates/qlink-core/src/viewer.rs` & `host.rs` | 实现 CF 优先秒开 → 阿里云回退、`PunchSync` 双端协同后台打洞、方案一降级联动 |
| **P2** | `crates/qlink-net/src/connector.rs` | `StunScoreBoard` 动态 RTT 排序、首轮精选 4 节点探测 |
| **P2** | `crates/qlink-net/src/diag.rs` & `qlink-core` | 采集分段耗时/NAT/路由摘要，异步上报 `/api/telemetry/connect` |
| **P2** | `crates/qlink-hub/src/lib.rs` | 新增 `/api/telemetry/connect` 落盘 JSONL + `/api/admin/p2p-stats` 管理员聚合接口 |
| **P2** | `crates/qlink-mobile-ffi/src/lib.rs` | 透传新连接策略与建连埋点回调（确保 Android/iOS 与桌面端行为一致） |

---

## 5. 上线节奏与验证策略

1. **开发与自测顺序**：严格按 **P0 → P1 → P2** 分 3 个独立 PR/提交推进，每个阶段跑完 `cargo test --workspace` 与端到端模拟测试后再进下一阶段。
2. **部署顺序（关键）**：
   - 先部署 **CF Worker（新增 `/ws-relay` 与 `QLINK_CF_RELAY_HMAC_SECRET`）**，用脚本验证 HMAC 验签与双向二进制帧转发；
   - 再升级 **阿里云 `qlink-hub`**（配置好 `QLINK_CF_RELAY_WS_URL` 与相同密钥，开启双向 Trickle 与 `/api/admin/p2p-stats`）；
   - 最后同步发布 **Windows 桌面端 + Android/iOS 移动端（协议 V3）**。
3. **运维回滚开关**：阿里云 `qlink-hub` 只需清空环境变量 `QLINK_CF_RELAY_WS_URL` 即可瞬间关闭 CF 中继下发、全量回退阿里云 UDP Relay，无需重新发版。
