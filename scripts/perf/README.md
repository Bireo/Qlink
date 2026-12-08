# Qlink Stage 1 性能与画质可回归测量体系 SOP

> **设计原则**：纯观测零业务逻辑修改；热路径无锁 SPSC 环形缓冲（默认关闭，开启 `< 0.001ms/帧`）；严格禁止采集真实用户桌面内容、密钥、Token 或公网 IP 明文。

---

## 一、目录与脚本清单

| 文件 | 用途 |
| :--- | :--- |
| `scripts/perf/run_stage1_matrix.ps1` | Stage 1 一键调度器：跑锁无关单测、S0 等价性、合成内容生成、离线 VMAF+SSIM 及汇总 `BASELINE_REPORT.md` |
| `scripts/perf/analyze_trace.py` | 解析 Host+Viewer 无锁 JSONL：NTP 时钟对齐、8 段延迟 P50/P95/P99、帧间隔直方图/长帧/卡顿率、按 NAT 直连统计 |
| `scripts/perf/eval_quality.py` | 单遍 `ffmpeg` 计算 VMAF + SSIM (All/Y/U/V) 逐帧及 P50/P95/P99/Mean/Min |
| `scripts/perf/gen_test_content.py` | 本地合成 4 类隐私安全参考序列（`C1_TEXT` / `C2_TABLE` / `C3_SCROLL` / `C4_VIDEO`）+ 240fps 校准闪烁靶（`CALIB_BLINK`） |
| `scripts/perf/netem_profile.sh` | Linux 透明网桥 `tc netem + tbf` 3 档弱网脚本（`lan` / `metro_wan` / `poor_5pct` / `poor_10pct`） |
| `scripts/perf/clash_tun_profile.ps1` | Windows Clash/Mihomo 隔离 TUN 启动、状态查看与一键还原 |
| `scripts/perf/clash_tun_rules.yaml` | Clash TUN 测试专用规则（`Fake-IP` 与 `DIRECT` 对照，零生产密钥） |
| `scripts/perf/compare_baselines.py` | 跨阶段 A/B 回归对比器（输入两份 `matrix_summary.json`，输出改进/退化 Diff） |
| `results/baselines/TEMPLATE_BASELINE_REPORT.md` | 标准基线报告模板（含主观 5 分制评分锚点） |

---

## 二、开启无锁 8 点延迟埋点（Host & Viewer）

默认完全关闭（热路径仅 1 次 `AtomicBool::load(Relaxed)` ≈ 1–2 ns）。测量时设置环境变量：

```powershell
# Host 端（按需用 QLINK_PERF_FORCE_VENDOR 锁定硬件：nvenc | amf | qsv | sw）
$env:QLINK_PERF_TRACE = "1"
$env:QLINK_PERF_TRACE_ROLE = "host"
$env:QLINK_PERF_TRACE_DIR = "E:\qlink-traces\H1_NVENC__N1_LAN__C1_TEXT"
$env:QLINK_PERF_FORCE_VENDOR = "nvenc"

# Viewer 端
$env:QLINK_PERF_TRACE = "1"
$env:QLINK_PERF_TRACE_ROLE = "viewer"
$env:QLINK_PERF_TRACE_DIR = "E:\qlink-traces\H1_NVENC__N1_LAN__C1_TEXT"
```

采集 60 秒（前 10 秒预热）后停止进程，执行分析：

```powershell
# 单机回环（共享同一 QPC 域）
python .\scripts\perf\analyze_trace.py E:\qlink-traces\H1_NVENC__N1_LAN__C1_TEXT --target-fps 60 --warmup-secs 10 --out summary.json

# 双机环境（启用 NTP 风格时钟偏移校准）
python .\scripts\perf\analyze_trace.py E:\qlink-traces\H1_NVENC__N2_METRO_WAN__C1_TEXT --dual-host --target-fps 60 --warmup-secs 10 --out summary.json
```

---

## 三、240fps 高速相机 / LED 光电校准方案与误差估计

1. **生成校准靶**：`python .\scripts\perf\gen_test_content.py --only CALIB_BLINK --duration 30`（屏幕顶部 10% 区域 2Hz 黑白翻转方块 + 帧号）。
2. **方法 A — 240fps 高速相机（主方案）**：
   - Host 与 Viewer 屏幕并排同框，相机固定 `240fps`（`4.167 ms/帧`）、快门 `>= 1/1000s`、关闭自动曝光；
   - 录制 30 秒（至少 30 次黑白跳变），逐次记录 Host 翻转帧 $f_H$ 与 Viewer 对应翻转帧 $f_V$：$\Delta t_{G2G} = (f_V - f_H) \times 4.167\text{ ms}$；
   - **误差估计**：单次相机时间量化 $\sigma_{cam} = 4.167 / \sqrt{12} \approx 1.20\text{ ms}$（最大 $\pm 2.08\text{ ms}$）；30 次均值随机误差降至 $0.22\text{ ms}$；顶部 10% 纵坐标扫描差 $< 1.6\text{ ms}$；面板 GtG/驱动偏置 $\Delta_{panel} \approx 2\sim 8\text{ ms}$；最终软件 `t_cap -> t_display` 与物理发光固定偏置 $\Delta_{hw}$ 标定不确定度 **$\pm 1.0\text{ ms}$（均值）**。
3. **方法 B — 双光电二极管 + MCU / LED（高精度可选）**：
   - 两屏顶部同坐标贴装光电二极管接入 RP2040/STM32/逻辑分析仪（`>= 10 kHz`），测上升沿 50% 阈值时间差；总误差 **$< \pm 1.2\text{ ms}$**。
4. 将实测均值写入 `results/baselines/<id>/calibration.json`。

---

## 四、弱网与 Clash TUN 执行步骤

### A. Linux 透明网桥 `tc netem`
```bash
# 对称施加于网桥两侧数据口（保留独立管理口供 SSH）
sudo ./scripts/perf/netem_profile.sh apply lan eth1 eth2
sudo ./scripts/perf/netem_profile.sh apply metro_wan eth1 eth2
sudo ./scripts/perf/netem_profile.sh apply poor_5pct eth1 eth2
sudo ./scripts/perf/netem_profile.sh apply poor_10pct eth1 eth2
# 核对生效参数并验证 ping/iperf3 后测试，结束务必复原：
sudo ./scripts/perf/netem_profile.sh status eth1 eth2
sudo ./scripts/perf/netem_profile.sh reset eth1 eth2
```

### B. Windows Clash TUN 隔离测试
```powershell
.\scripts\perf\clash_tun_profile.ps1 -Action Start -Mode tun_fakeip -MihomoExe C:\Tools\mihomo.exe
# 运行 Qlink 建连 10 次与 60s 媒体会话，记录 TUN 绕过与直连表现后复原：
.\scripts\perf\clash_tun_profile.ps1 -Action Reset
```

---

## 五、双机真实公网 / 5G 与 4 硬件矩阵 SOP

1. **硬件准备**：`H1_NVENC`（RTX 3060）、`H2_AMF`（AMD Radeon）、`H3_QSV`（Intel 核显/Arc）、`H4_SW`（`--software-encoder` / `QLINK_PERF_FORCE_VENDOR=sw`）。缺物理机型的单元在报告中保持 `需实测` 直到真机补跑。
2. **环境冻结**：1920×1080@60fps（高刷机补测 144fps）、电源高性能模式、关闭后台网盘同步与系统更新。
3. **直连采样**：按 NAT 组合（LAN / Cone↔Cone / Cone↔5G Symmetric / 双 5G Symmetric / IPv6 / Clash TUN）各建连 **10 次**（间隔 10s），其中 3 次执行 5s 断网恢复测试，收集 `connect_stage` 与 `conn_event`。
4. **内容与画质**：仅播放 `gen_test_content.py` 生成的 4 类无隐私序列各 60s，用 `eval_quality.py` 输出 VMAF + SSIM，再按模板完成主观 5 分制打分。
5. **归档与 A/B**：将各单元 JSONL 放入 `<trace_root>/<HW>__<NET>__<CONTENT>/` 后重跑 `run_stage1_matrix.ps1 -TraceRoot <trace_root>`；后续阶段用 `compare_baselines.py` 自动生成前后 A/B 差异报告。
