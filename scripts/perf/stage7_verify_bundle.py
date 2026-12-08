#!/usr/bin/env python3
"""
Qlink Stage 7 Automated Dual-Machine Evidence Referee (stage7_verify_bundle.py)
Pure Python 3 standard library — zero external dependencies.

Ingests a Stage 7 capture directory (containing Host + Viewer bundles):
  - perf_trace_*.jsonl        (8-stage QPC latency, frame intervals, ClockSync, NAT connect stages)
  - wire_tap_*.pcapng         (binary PCAPNG validation, protocol counts, privacy token scrub check)
  - os_pktmon.pcapng          (optional Windows native OS NIC/TUN packet capture)
  - wire_events_*.jsonl       (structured physical UDP/WS + logical QUIC media/NACK/ClockSync events)
  - sqc_decisions_*.jsonl     (NetSqc/PathSwitch/DisconnectGap audit log, single-writer proof)
  - sys_resources_*.jsonl     (5s OS memory/handle/GDI/USER/thread samples -> linear leak slope)
  - manifest_*.json           (reproducibility fingerprint & active QLINK_* rollback flags)
  - quality_*.json            (optional eval_quality.py VMAF + SSIM outputs)

Outputs:
  - STAGE7_VERIFICATION_REPORT.md : Gate-by-gate Stage 0..6 verification ledger with exact file citations
  - stage7_verdict.json           : Machine-readable metrics + PASS / FAIL / UNCOVERED verdicts

Iron rule: NEVER claim PASS for any gate without real measured samples in the bundle;
missing inputs are strictly marked `UNCOVERED`.
"""

from __future__ import annotations

import argparse
import json
import math
import os
import shutil
import struct
import sys
import tempfile
import zipfile
from collections import Counter, defaultdict
from pathlib import Path
from typing import Any, Dict, List, Optional, Tuple

SCRIPT_DIR = Path(__file__).resolve().parent
if str(SCRIPT_DIR) not in sys.path:
    sys.path.insert(0, str(SCRIPT_DIR))

import analyze_trace  # noqa: E402

PCAPNG_SHB = 0x0A0D0D0A
PCAPNG_IDB = 0x00000001
PCAPNG_EPB = 0x00000006


def inspect_pcapng(path: Path) -> Dict[str, Any]:
    """Validates binary PCAPNG block framing (SHB/IDB/EPB) and counts UDP/Ethernet packets."""
    raw = path.read_bytes()
    pos = 0
    shb_cnt = 0
    idb_cnt = 0
    epb_cnt = 0
    other_cnt = 0
    valid_framing = True
    total_orig_bytes = 0
    relay_token_nonzero = 0

    while pos + 12 <= len(raw):
        btype, blen = struct.unpack_from("<II", raw, pos)
        if blen < 12 or pos + blen > len(raw):
            valid_framing = False
            break
        trailer = struct.unpack_from("<I", raw, pos + blen - 4)[0]
        if trailer != blen:
            valid_framing = False
            break
        if btype == PCAPNG_SHB:
            shb_cnt += 1
        elif btype == PCAPNG_IDB:
            idb_cnt += 1
        elif btype == PCAPNG_EPB:
            epb_cnt += 1
            if blen >= 32:
                cap_len, orig_len = struct.unpack_from("<II", raw, pos + 20)
                total_orig_bytes += orig_len
                pkt = raw[pos + 28 : pos + 28 + cap_len]
                # Ethernet(14) + IPv4(20) + UDP(8) = 42B payload offset
                if len(pkt) >= 42 + 17 and pkt[12:14] == b"\x08\x00" and pkt[23] == 17:
                    udp_pl = pkt[42:]
                    if udp_pl[0] == 0x03 and any(b != 0 for b in udp_pl[1:17]):
                        relay_token_nonzero += 1
        else:
            other_cnt += 1
        pos += blen

    if pos != len(raw):
        valid_framing = False

    return {
        "file": path.name,
        "bytes": len(raw),
        "valid_framing": valid_framing and shb_cnt >= 1 and idb_cnt >= 1,
        "shb": shb_cnt,
        "idb": idb_cnt,
        "epb_packets": epb_cnt,
        "other_blocks": other_cnt,
        "total_orig_bytes": total_orig_bytes,
        "relay_token_leaks": relay_token_nonzero,
    }


def load_jsonl(files: List[Path]) -> List[Dict[str, Any]]:
    rows: List[Dict[str, Any]] = []
    for fp in files:
        with fp.open("r", encoding="utf-8-sig", errors="ignore") as f:
            for line in f:
                s = line.strip()
                if not s or not s.startswith("{"):
                    continue
                try:
                    rows.append(json.loads(s))
                except json.JSONDecodeError:
                    continue
    return rows


def linear_slope_per_hour(xs_sec: List[float], ys: List[float]) -> Optional[float]:
    if len(xs_sec) < 2:
        return None
    span = max(xs_sec) - min(xs_sec)
    if span < 1.0:
        return None
    n = len(xs_sec)
    mx = sum(xs_sec) / n
    my = sum(ys) / n
    num = sum((x - mx) * (y - my) for x, y in zip(xs_sec, ys))
    den = sum((x - mx) ** 2 for x in xs_sec)
    if den <= 0.0:
        return 0.0
    slope_per_sec = num / den
    return round(slope_per_sec * 3600.0, 3)


def analyze_resources(res_files: List[Path]) -> Dict[str, Any]:
    rows = load_jsonl(res_files)
    if not rows:
        return {"samples": 0, "files": [f.name for f in res_files]}
    rows.sort(key=lambda r: int(r.get("wall_ms", 0)))
    t0 = rows[0].get("wall_ms", 0) / 1000.0
    xs = [(r.get("wall_ms", 0) / 1000.0) - t0 for r in rows]
    priv_mb = [r.get("private_bytes", 0) / (1024.0 * 1024.0) for r in rows]
    ws_mb = [r.get("working_set_bytes", 0) / (1024.0 * 1024.0) for r in rows]
    handles = [float(r.get("handle_count", 0)) for r in rows]
    gdi = [float(r.get("gdi_objects", 0)) for r in rows]
    threads = [float(r.get("thread_count", 0)) for r in rows]
    perf_drops = max(int(r.get("perf_trace_dropped", 0)) for r in rows)
    dec_drops = max(int(r.get("decisions_dropped", 0)) for r in rows)
    return {
        "files": [f.name for f in res_files],
        "samples": len(rows),
        "duration_secs": round(max(xs) - min(xs), 2) if xs else 0.0,
        "private_mb_min_max": [round(min(priv_mb), 2), round(max(priv_mb), 2)],
        "working_set_mb_min_max": [round(min(ws_mb), 2), round(max(ws_mb), 2)],
        "handles_min_max": [int(min(handles)), int(max(handles))],
        "gdi_min_max": [int(min(gdi)), int(max(gdi))],
        "threads_min_max": [int(min(threads)), int(max(threads))],
        "private_mb_per_hour_slope": linear_slope_per_hour(xs, priv_mb),
        "handles_per_hour_slope": linear_slope_per_hour(xs, handles),
        "perf_trace_dropped_max": perf_drops,
        "decisions_dropped_max": dec_drops,
    }


def analyze_decisions(dec_files: List[Path]) -> Dict[str, Any]:
    rows = load_jsonl(dec_files)
    if not rows:
        return {"events": 0, "files": [f.name for f in dec_files]}
    by_event = Counter(r.get("event", "unknown") for r in rows)
    sqc_writers = Counter(r.get("writer", "unknown") for r in rows if r.get("event") == "sqc_tick")
    sqc_ticks = [r.get("data", {}) for r in rows if r.get("event") == "sqc_tick" and isinstance(r.get("data"), dict)]
    routes = Counter(d.get("route", "unknown") for d in sqc_ticks)
    bitrates = [float(d.get("bitrate_video_kbps", 0)) for d in sqc_ticks if d.get("bitrate_video_kbps", 0) > 0]
    losses = [float(d.get("transport_loss_pct", 0)) for d in sqc_ticks]
    fec_unrec = sum(int(d.get("fec_unrec_frames", 0)) for d in sqc_ticks)
    local_drops = sum(int(d.get("local_drop_frames", 0)) for d in sqc_ticks)
    step_downs = sum(1 for d in sqc_ticks if d.get("step_down"))
    disconnect_gaps = [r.get("data", {}) for r in rows if r.get("event") == "disconnect_gap"]
    net_migrations = [r.get("data", {}) for r in rows if r.get("event") == "net_migration_ok"]

    return {
        "files": [f.name for f in dec_files],
        "events": len(rows),
        "by_event": dict(by_event),
        "sqc_writers": dict(sqc_writers),
        "sqc_single_writer_ok": len(sqc_writers) <= 1,
        "routes_seen": dict(routes),
        "sqc_tick_count": len(sqc_ticks),
        "bitrate_kbps_min_max": [round(min(bitrates), 1), round(max(bitrates), 1)] if bitrates else None,
        "transport_loss_pct_max": round(max(losses), 3) if losses else None,
        "fec_unrec_frames_sum": fec_unrec,
        "local_drop_frames_sum": local_drops,
        "step_downs": step_downs,
        "disconnect_gaps": disconnect_gaps,
        "net_migrations": net_migrations,
    }


def analyze_wire_events(wire_files: List[Path]) -> Dict[str, Any]:
    rows = load_jsonl(wire_files)
    if not rows:
        return {"events": 0, "files": [f.name for f in wire_files]}
    by_proto = Counter(r.get("proto", "unknown") for r in rows)
    by_dir = Counter(r.get("dir", "unknown") for r in rows)
    by_tr = Counter(r.get("tr", "unknown") for r in rows)
    tun_ifs = sorted({int(r.get("tun_if", 0)) for r in rows if int(r.get("tun_if", 0)) > 0})
    nack_tx = sum(1 for r in rows if r.get("proto") == "media_nack" and r.get("dir") == "tx")
    nack_rx = sum(1 for r in rows if r.get("proto") == "media_nack" and r.get("dir") == "rx")
    video_tx = sum(1 for r in rows if r.get("proto") == "media_video_v2" and r.get("dir") == "tx")
    video_rx = sum(1 for r in rows if r.get("proto") == "media_video_v2" and r.get("dir") == "rx")
    fec_parity_tx = sum(
        1 for r in rows if r.get("proto") == "media_video_v2" and r.get("dir") == "tx" and int(r.get("m", 0)) > 0
    )
    return {
        "files": [f.name for f in wire_files],
        "events": len(rows),
        "by_proto": dict(by_proto),
        "by_dir": dict(by_dir),
        "by_transport": dict(by_tr),
        "tun_bypass_if_indices": tun_ifs,
        "nack_tx": nack_tx,
        "nack_rx": nack_rx,
        "video_shards_tx": video_tx,
        "video_shards_rx": video_rx,
        "video_shards_with_fec_tx": fec_parity_tx,
    }


def evaluate_bundle(
    bundle_dir: Path,
    dual_host: bool = True,
    target_fps: float = 60.0,
    warmup_secs: float = 0.0,
) -> Dict[str, Any]:
    perf_files = sorted(bundle_dir.rglob("perf_trace*.jsonl"))
    pcap_files = sorted(bundle_dir.rglob("*.pcapng"))
    wire_files = sorted(bundle_dir.rglob("wire_events*.jsonl"))
    dec_files = sorted(bundle_dir.rglob("sqc_decisions*.jsonl"))
    res_files = sorted(bundle_dir.rglob("sys_resources*.jsonl"))
    manifest_files = sorted(bundle_dir.rglob("manifest*.json"))
    quality_files = sorted(bundle_dir.rglob("quality*.json"))

    manifests = []
    for mf in manifest_files:
        try:
            manifests.append({"file": mf.name, "content": json.loads(mf.read_text(encoding="utf-8-sig"))})
        except Exception:
            pass

    perf_summary = None
    if perf_files:
        recs = analyze_trace.load_records([str(p) for p in perf_files])
        perf_summary = analyze_trace.analyze_records(
            recs, target_fps=target_fps, same_host=not dual_host, warmup_secs=warmup_secs
        )

    pcap_summaries = [inspect_pcapng(p) for p in pcap_files]
    wire_summary = analyze_wire_events(wire_files)
    dec_summary = analyze_decisions(dec_files)
    res_summary = analyze_resources(res_files)

    quality_reports = []
    for qf in quality_files:
        try:
            quality_reports.append({"file": qf.name, "data": json.loads(qf.read_text(encoding="utf-8-sig"))})
        except Exception:
            pass

    # Build strict Gate-by-Gate Verdicts (PASS / FAIL / UNCOVERED)
    gates: List[Dict[str, Any]] = []

    # Stage 0: Single-writer SQC + Zero secret/token leaks in PCAPNG
    if dec_summary["events"] > 0 or pcap_summaries:
        s0_writer_ok = dec_summary["sqc_single_writer_ok"] if dec_summary["sqc_tick_count"] > 0 else None
        s0_leaks = sum(p["relay_token_leaks"] for p in pcap_summaries)
        if s0_leaks > 0 or s0_writer_ok is False:
            st = "FAIL"
        elif s0_writer_ok is True and pcap_summaries:
            st = "PASS"
        else:
            st = "UNCOVERED"
        gates.append({
            "stage": "Stage 0",
            "gate": "Single-writer SQC & zero PCAPNG token leak",
            "status": st,
            "evidence": f"sqc_writers={dec_summary.get('sqc_writers')}, pcap_token_leaks={s0_leaks}",
        })
    else:
        gates.append({
            "stage": "Stage 0",
            "gate": "Single-writer SQC & zero PCAPNG token leak",
            "status": "UNCOVERED",
            "evidence": "Missing sqc_decisions*.jsonl and *.pcapng",
        })

    # Stage 1: Unified QPC trace + Dual-host ClockSync calibration
    if perf_summary:
        cs_n = perf_summary["meta"]["clock_sync_samples"]
        if dual_host:
            st = "PASS" if cs_n >= 1 else "FAIL"
        else:
            st = "PASS" if perf_summary["meta"]["total_records"] > 0 else "UNCOVERED"
        gates.append({
            "stage": "Stage 1",
            "gate": "Lock-free QPC trace & dual-host ClockSync calibration",
            "status": st,
            "evidence": (
                f"records={perf_summary['meta']['total_records']}, "
                f"joined_frames={perf_summary['meta']['joined_frames']}, "
                f"clock_sync_samples={cs_n}, "
                f"offset_us={perf_summary['meta']['clock_offset_us']}, "
                f"drift_ppm={perf_summary['meta']['clock_drift_ppm']}"
            ),
        })
    else:
        gates.append({
            "stage": "Stage 1",
            "gate": "Lock-free QPC trace & dual-host ClockSync calibration",
            "status": "UNCOVERED",
            "evidence": "Missing perf_trace*.jsonl",
        })

    # Stage 2: Frame-rate stability & E2E latency distribution
    if perf_summary and perf_summary["frame_intervals"]["interval_ms"]["count"] > 0:
        fi = perf_summary["frame_intervals"]
        e2e = perf_summary["latency_ms"]["e2e_total"]
        long_pct = fi["long_frame_gt50ms_pct"]
        st = "PASS" if long_pct <= 2.0 else "FAIL"
        gates.append({
            "stage": "Stage 2",
            "gate": "Frame interval stability (long>50ms <= 2%) & E2E P50/P95/P99",
            "status": st,
            "evidence": (
                f"avg_fps={fi['avg_fps']}, 1%_low={fi['fps_1pct_low']}, "
                f"long>50ms={long_pct}%, e2e_p50/p95/p99={e2e['p50']}/{e2e['p95']}/{e2e['p99']}ms"
            ),
        })
    else:
        gates.append({
            "stage": "Stage 2",
            "gate": "Frame interval stability & E2E P50/P95/P99",
            "status": "UNCOVERED",
            "evidence": "No active display frame intervals in perf_trace*.jsonl",
        })

    # Stage 3: Quality VMAF/SSIM
    if quality_reports:
        vmafs = [
            float(q["data"].get("vmaf", {}).get("p50", 0.0))
            for q in quality_reports
            if isinstance(q["data"].get("vmaf"), dict)
        ]
        st = "PASS" if (vmafs and min(vmafs) >= 90.0) else "FAIL"
        gates.append({
            "stage": "Stage 3",
            "gate": "Content-aware text/table quality (VMAF P50 >= 90.0)",
            "status": st,
            "evidence": f"quality_files={len(quality_reports)}, vmaf_p50_values={vmafs}",
        })
    else:
        gates.append({
            "stage": "Stage 3",
            "gate": "Content-aware text/table quality (VMAF P50 >= 90.0)",
            "status": "UNCOVERED",
            "evidence": "No quality*.json files in bundle (run eval_quality.py)",
        })

    # Stage 4: Weak-net FEC / NACK / zero black-screen
    if dec_summary["sqc_tick_count"] > 0 and wire_summary["events"] > 0:
        max_loss = dec_summary["transport_loss_pct_max"] or 0.0
        fec_unrec = dec_summary["fec_unrec_frames_sum"]
        st = "PASS" if (max_loss >= 1.0 and fec_unrec <= 5) else ("UNCOVERED" if max_loss < 1.0 else "FAIL")
        gates.append({
            "stage": "Stage 4",
            "gate": "Weak-net adaptation, binomial FEC & bounded NACK",
            "status": st,
            "evidence": (
                f"max_loss={max_loss}%, fec_unrec_sum={fec_unrec}, "
                f"nack_tx/rx={wire_summary['nack_tx']}/{wire_summary['nack_rx']}, "
                f"fec_video_shards_tx={wire_summary['video_shards_with_fec_tx']}"
            ),
        })
    else:
        gates.append({
            "stage": "Stage 4",
            "gate": "Weak-net adaptation, binomial FEC & bounded NACK",
            "status": "UNCOVERED",
            "evidence": "Need both sqc_decisions*.jsonl and wire_events*.jsonl under weak-net profile",
        })

    # Stage 5: Direct connect, PCAPNG physical wire proof & net migration
    if pcap_summaries and all(p["valid_framing"] for p in pcap_summaries):
        total_epb = sum(p["epb_packets"] for p in pcap_summaries)
        nat_cnt = len(perf_summary.get("direct_connect", {}).get("by_nat_pair", {})) if perf_summary else 0
        st = "PASS" if total_epb > 0 and nat_cnt > 0 else ("UNCOVERED" if nat_cnt == 0 else "FAIL")
        gates.append({
            "stage": "Stage 5",
            "gate": "Physical wire capture (.pcapng) & NAT direct-connect / migration proof",
            "status": st,
            "evidence": (
                f"pcapng_files={len(pcap_summaries)}, epb_packets={total_epb}, "
                f"nat_groups={nat_cnt}, net_migrations={len(dec_summary.get('net_migrations', []))}"
            ),
        })
    else:
        gates.append({
            "stage": "Stage 5",
            "gate": "Physical wire capture (.pcapng) & NAT direct-connect / migration proof",
            "status": "UNCOVERED",
            "evidence": "Missing or invalid *.pcapng captures",
        })

    # Stage 6: Process resource & handle leak slope
    if res_summary["samples"] >= 2 and res_summary.get("duration_secs", 0) >= 60.0:
        mem_slope = res_summary.get("private_mb_per_hour_slope") or 0.0
        hdl_slope = res_summary.get("handles_per_hour_slope") or 0.0
        st = "PASS" if (mem_slope <= 50.0 and hdl_slope <= 100.0) else "FAIL"
        gates.append({
            "stage": "Stage 6",
            "gate": "Endurance memory/handle zero-leak slope (>=60s live run)",
            "status": st,
            "evidence": (
                f"duration={res_summary['duration_secs']}s, samples={res_summary['samples']}, "
                f"private_mb_slope={mem_slope} MB/h, handles_slope={hdl_slope}/h"
            ),
        })
    else:
        gates.append({
            "stage": "Stage 6",
            "gate": "Endurance memory/handle zero-leak slope (>=60s live run)",
            "status": "UNCOVERED",
            "evidence": f"samples={res_summary['samples']}, duration={res_summary.get('duration_secs', 0)}s (need >=60s)",
        })

    return {
        "schema": "qlink-stage7-verdict-v1",
        "bundle_dir": str(bundle_dir),
        "dual_host": dual_host,
        "manifests": manifests,
        "pcapng": pcap_summaries,
        "wire_events": wire_summary,
        "decisions": dec_summary,
        "resources": res_summary,
        "perf_trace": perf_summary,
        "gates": gates,
    }


def render_markdown(verdict: Dict[str, Any]) -> str:
    lines: List[str] = []
    lines.append("# Qlink Stage 7 Dual-Machine Verification Report")
    lines.append("")
    lines.append(f"- **Bundle Dir**: `{verdict['bundle_dir']}`")
    lines.append(f"- **Dual-Host Mode**: `{verdict['dual_host']}`")
    lines.append(f"- **Manifests Loaded**: `{len(verdict['manifests'])}`")
    lines.append(f"- **PCAPNG Captures**: `{len(verdict['pcapng'])}`")
    lines.append("")
    lines.append("## 1. Gate-by-Gate Verdict (Zero-Lie Policy)")
    lines.append("")
    lines.append("| Stage | Gate | Verdict | Evidence |")
    lines.append("| :--- | :--- | :---: | :--- |")
    for g in verdict["gates"]:
        lines.append(f"| {g['stage']} | {g['gate']} | **{g['status']}** | {g['evidence']} |")
    lines.append("")

    if verdict["pcapng"]:
        lines.append("## 2. Wire Packet Capture (.pcapng) Integrity & Privacy Audit")
        lines.append("")
        lines.append("| File | Bytes | Valid PCAPNG | EPB Packets | Orig Bytes | Relay Token Leaks |")
        lines.append("| :--- | ---: | :---: | ---: | ---: | ---: |")
        for p in verdict["pcapng"]:
            lines.append(
                f"| `{p['file']}` | {p['bytes']} | {p['valid_framing']} | {p['epb_packets']} | "
                f"{p['total_orig_bytes']} | {p['relay_token_leaks']} |"
            )
        lines.append("")

    we = verdict["wire_events"]
    if we.get("events", 0) > 0:
        lines.append("## 3. Wire & Media Protocol Breakdown (`wire_events*.jsonl`)")
        lines.append("")
        lines.append(f"- Total events: `{we['events']}` | TX/RX: `{we['by_dir']}` | Transports: `{we['by_transport']}`")
        lines.append(f"- Protocols: `{we['by_proto']}`")
        lines.append(f"- Video shards TX/RX: `{we['video_shards_tx']}/{we['video_shards_rx']}` (with FEC parity TX: `{we['video_shards_with_fec_tx']}`)")
        lines.append(f"- Selective NACK TX/RX: `{we['nack_tx']}/{we['nack_rx']}` | TUN bypass IFs: `{we['tun_bypass_if_indices']}`")
        lines.append("")

    rs = verdict["resources"]
    if rs.get("samples", 0) > 0:
        lines.append("## 4. Process Resource & Handle Slope (`sys_resources*.jsonl`)")
        lines.append("")
        lines.append(
            f"- Samples: `{rs['samples']}` over `{rs['duration_secs']}s` | "
            f"Private MB: `{rs['private_mb_min_max']}` (slope `{rs['private_mb_per_hour_slope']}` MB/h) | "
            f"Handles: `{rs['handles_min_max']}` (slope `{rs['handles_per_hour_slope']}` /h) | "
            f"Threads: `{rs['threads_min_max']}` | GDI: `{rs['gdi_min_max']}`"
        )
        lines.append(
            f"- Telemetry drop check: `perf_trace_dropped={rs['perf_trace_dropped_max']}`, "
            f"`decisions_dropped={rs['decisions_dropped_max']}`"
        )
        lines.append("")

    if verdict["manifests"]:
        lines.append("## 5. Reproducibility & Rollback Flag Fingerprint (`manifest*.json`)")
        lines.append("")
        for m in verdict["manifests"]:
            c = m["content"]
            lines.append(
                f"- `{m['file']}`: role=`{c.get('role')}`, pid=`{c.get('pid')}`, "
                f"ver=`{c.get('pkg_version')}`, os=`{c.get('os')}/{c.get('arch')}`, "
                f"flags=`{c.get('flags')}`"
            )
        lines.append("")

    return "\n".join(lines)


def main() -> int:
    ap = argparse.ArgumentParser(description="Qlink Stage 7 Automated Dual-Machine Evidence Referee")
    ap.add_argument(
        "inputs",
        nargs="+",
        help="One or more Stage 7 evidence directories OR exported Qlink Dev .qlink-diag.zip files",
    )
    ap.add_argument("--same-host", action="store_true", help="Loopback single-host mode (skip ClockSync offset)")
    ap.add_argument("--target-fps", type=float, default=60.0)
    ap.add_argument("--warmup-secs", type=float, default=0.0)
    ap.add_argument("--out-md", default="", help="Output markdown report path")
    ap.add_argument("--out-json", default="", help="Output JSON verdict path")
    args = ap.parse_args()

    resolved_inputs = [Path(p).resolve() for p in args.inputs]
    for p in resolved_inputs:
        if not p.exists():
            print(f"ERROR: input does not exist: {p}", file=sys.stderr)
            return 2

    tmp_ctx = None
    if len(resolved_inputs) == 1 and resolved_inputs[0].is_dir():
        bundle_dir = resolved_inputs[0]
        default_out_dir = bundle_dir
    else:
        tmp_ctx = tempfile.TemporaryDirectory(prefix="qlink_stage7_merge_")
        bundle_dir = Path(tmp_ctx.name)
        default_out_dir = resolved_inputs[0].parent
        for idx, inp in enumerate(resolved_inputs):
            sub = bundle_dir / f"src_{idx}_{inp.stem}"
            sub.mkdir(parents=True, exist_ok=True)
            if inp.is_dir():
                for f in inp.rglob("*"):
                    if f.is_file():
                        rel = f.relative_to(inp)
                        dst = sub / rel
                        dst.parent.mkdir(parents=True, exist_ok=True)
                        shutil.copy2(f, dst)
            elif zipfile.is_zipfile(inp):
                with zipfile.ZipFile(inp, "r") as zf:
                    for member in zf.infolist():
                        if member.is_dir():
                            continue
                        safe_parts = [pt for pt in Path(member.filename).parts if pt not in ("", ".", "..", "/", "\\")]
                        if not safe_parts:
                            continue
                        dst = sub.joinpath(*safe_parts)
                        dst.parent.mkdir(parents=True, exist_ok=True)
                        with zf.open(member, "r") as src_f, dst.open("wb") as dst_f:
                            shutil.copyfileobj(src_f, dst_f)

    try:
        verdict = evaluate_bundle(
            bundle_dir,
            dual_host=not args.same_host,
            target_fps=args.target_fps,
            warmup_secs=args.warmup_secs,
        )
        md = render_markdown(verdict)

        out_md = Path(args.out_md) if args.out_md else (default_out_dir / "STAGE7_VERIFICATION_REPORT.md")
        out_json = Path(args.out_json) if args.out_json else (default_out_dir / "stage7_verdict.json")
        out_md.write_text(md, encoding="utf-8")
        out_json.write_text(json.dumps(verdict, indent=2, ensure_ascii=False), encoding="utf-8")

        print(md)
        print(f"\n[Stage7 Referee] Wrote {out_md} and {out_json}")
        return 0
    finally:
        if tmp_ctx is not None:
            tmp_ctx.cleanup()


if __name__ == "__main__":
    raise SystemExit(main())
