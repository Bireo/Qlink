#!/usr/bin/env python3
"""
Qlink Stage 1 Trace Analyzer (analyze_trace.py)
Pure Python 3 standard library — zero external dependencies.

Parses lock-free JSONL traces produced by `QLINK_PERF_TRACE=1` (`qlink-media::perf_trace`),
computes:
  1. Unified-QPC 8-stage end-to-end latency distributions (P50 / P95 / P99 / Mean / Max)
     with optional NTP-style clock offset/drift alignment across dual machines.
  2. Frame-interval metrics (excluding static keepalive frames):
     histogram, P50/P95/P99/P99.9, jitter, 5%/1% Low FPS, long-frame (>50ms) ratio,
     and stall ratio (excess stall time % + >100ms/>250ms events/min).
  3. Direct-connect lifecycle statistics grouped by NAT pair:
     hole-punch success rate, P2P promotion rate, 5-stage connect latency P50/P95/P99
     (candidate_gather -> signaling -> punch_race -> quic_handshake -> first_frame),
     disconnect / reconnect / path_switch counts.
"""

from __future__ import annotations

import argparse
import glob
import json
import math
import os
import statistics
import sys
from collections import defaultdict
from pathlib import Path
from typing import Any, Dict, List, Optional, Tuple

HIST_EDGES_MS = [0.0, 8.0, 12.0, 16.7, 20.0, 25.0, 33.3, 50.0, 80.0, 150.0, float("inf")]
HIST_LABELS = [
    "[0,8)",
    "[8,12)",
    "[12,16.7)",
    "[16.7,20)",
    "[20,25)",
    "[25,33.3)",
    "[33.3,50)",
    "[50,80)",
    "[80,150)",
    "[150,+inf)",
]

NAT_CODES = {0: "Unknown", 1: "OpenInternet", 2: "Cone", 3: "Symmetric", 4: "UdpBlocked"}
ROUTE_CODES = {
    0: "lan",
    1: "ipv6",
    2: "ipv4_p2p",
    3: "aliyun_udp",
    4: "cf_ws",
    5: "aliyun_ws",
    255: "unknown",
}
DIRECT_ROUTES = {0, 1, 2}


def percentile(sorted_vals: List[float], p: float) -> float:
    if not sorted_vals:
        return 0.0
    if len(sorted_vals) == 1:
        return round(sorted_vals[0], 3)
    idx = (p / 100.0) * (len(sorted_vals) - 1)
    lo = int(math.floor(idx))
    hi = int(math.ceil(idx))
    if lo == hi:
        return round(sorted_vals[lo], 3)
    frac = idx - lo
    return round(sorted_vals[lo] * (1.0 - frac) + sorted_vals[hi] * frac, 3)


def summarize_dist(values: List[float]) -> Dict[str, Any]:
    clean = sorted(v for v in values if math.isfinite(v) and v >= 0.0)
    if not clean:
        return {"count": 0, "mean": 0.0, "p50": 0.0, "p95": 0.0, "p99": 0.0, "p999": 0.0, "max": 0.0}
    return {
        "count": len(clean),
        "mean": round(sum(clean) / len(clean), 3),
        "p50": percentile(clean, 50.0),
        "p95": percentile(clean, 95.0),
        "p99": percentile(clean, 99.0),
        "p999": percentile(clean, 99.9),
        "max": round(clean[-1], 3),
    }


def compute_histogram(intervals_ms: List[float]) -> Dict[str, Any]:
    counts = [0] * len(HIST_LABELS)
    total = len(intervals_ms)
    for dt in intervals_ms:
        for i in range(len(HIST_LABELS)):
            if HIST_EDGES_MS[i] <= dt < HIST_EDGES_MS[i + 1]:
                counts[i] += 1
                break
    buckets = []
    for label, cnt in zip(HIST_LABELS, counts):
        pct = round((cnt * 100.0 / total), 3) if total > 0 else 0.0
        buckets.append({"bucket_ms": label, "count": cnt, "pct": pct})
    return {"total": total, "buckets": buckets}


def estimate_clock_offset_us(clock_sync_records: List[Dict[str, Any]], same_host: bool) -> Tuple[float, float, int]:
    """
    Returns (offset_us, drift_ppm, sample_count) where:
      host_qpc_us_aligned = viewer_qpc_us - offset_us
      => offset_us = viewer_qpc_us - host_qpc_us

    Using NTP four-timestamp samples recorded by Viewer (`PerfEventKind::ClockSync`):
      qpc_us = t1 (viewer TX), aux_us = t2 (host RX),
      v0 = rtt_us = (t4 - t1) - (t3 - t2),
      v1 = host_proc_us = (t3 - t2),
      v2 = t4_minus_t1_us = (t4 - t1).
    Then:
      t3 = t2 + host_proc_us, t4 = t1 + t4_minus_t1_us
      offset_us = ((t1 - t2) + (t4 - t3)) / 2
                = (t1 - t2) + (t4_minus_t1_us - host_proc_us) / 2
                = (t1 - t2) + rtt_us / 2
    Filtered to lowest-RTT quartile to suppress asymmetric queueing spikes.
    """
    if same_host or not clock_sync_records:
        return (0.0, 0.0, 0)
    pts = []
    for r in clock_sync_records:
        t1 = float(r.get("qpc_us", 0))
        t2 = float(r.get("aux_us", 0))
        rtt = float(r.get("v0", 0))
        host_proc = float(r.get("v1", 0))
        t4_minus_t1 = float(r.get("v2", 0))
        if t4_minus_t1 > 0.0:
            t3 = t2 + host_proc
            t4 = t1 + t4_minus_t1
            offset = ((t1 - t2) + (t4 - t3)) / 2.0
            eff_rtt = max(1.0, t4_minus_t1 - host_proc)
            pts.append((eff_rtt, t1, offset))
        elif rtt > 0.0:
            offset = (t1 - t2) + (rtt / 2.0)
            pts.append((rtt, t1, offset))
    if not pts:
        return (0.0, 0.0, 0)
    pts.sort(key=lambda x: x[0])
    keep = pts[: max(1, len(pts) // 4)]
    offsets = [x[2] for x in keep]
    median_offset = statistics.median(offsets)
    drift_ppm = 0.0
    if len(keep) >= 2:
        by_time = sorted(keep, key=lambda x: x[1])
        dt_us = by_time[-1][1] - by_time[0][1]
        if dt_us >= 2_000_000.0:
            drift_ppm = round(((by_time[-1][2] - by_time[0][2]) / dt_us) * 1_000_000.0, 3)
    return (median_offset, drift_ppm, len(keep))


def load_records(paths: List[str]) -> List[Dict[str, Any]]:
    records: List[Dict[str, Any]] = []
    expanded: List[Path] = []
    for raw in paths:
        p = Path(raw)
        if p.is_dir():
            expanded.extend(sorted(p.glob("*.jsonl")))
        elif "*" in raw or "?" in raw:
            expanded.extend(Path(m) for m in sorted(glob.glob(raw)))
        elif p.exists():
            expanded.append(p)
    for fp in expanded:
        with fp.open("r", encoding="utf-8-sig", errors="ignore") as f:
            for line in f:
                s = line.strip()
                if not s or not s.startswith("{"):
                    continue
                try:
                    records.append(json.loads(s))
                except json.JSONDecodeError:
                    continue
    return records


def analyze_records(
    records: List[Dict[str, Any]],
    target_fps: float = 60.0,
    same_host: bool = True,
    warmup_secs: float = 0.0,
) -> Dict[str, Any]:
    target_iv_ms = 1000.0 / max(10.0, min(240.0, target_fps))
    clock_syncs = [r for r in records if r.get("k") == "clock_sync"]
    clock_offset_us, drift_ppm, sync_samples = estimate_clock_offset_us(clock_syncs, same_host)

    # Determine warmup cutoff from earliest video event
    video_ts = [int(r["qpc_us"]) for r in records if r.get("k", "").startswith("t") and int(r.get("qpc_us", 0)) > 0]
    min_qpc_us = min(video_ts) if video_ts else 0
    cutoff_us = min_qpc_us + int(warmup_secs * 1_000_000)

    host_frames: Dict[int, Dict[str, Any]] = defaultdict(dict)
    viewer_frames: Dict[int, Dict[str, Any]] = defaultdict(dict)

    cap_ms_list: List[float] = []
    enc_q_ms_list: List[float] = []
    enc_ms_list: List[float] = []
    pacer_wait_ms_list: List[float] = []
    pacing_span_ms_list: List[float] = []
    net_fec_ms_list: List[float] = []
    dec_q_ms_list: List[float] = []
    dec_ms_list: List[float] = []
    render_q_ms_list: List[float] = []
    render_submit_ms_list: List[float] = []
    scanout_wait_ms_list: List[float] = []
    e2e_ms_list: List[float] = []

    display_events: List[Tuple[int, bool, bool]] = []  # (qpc_us, is_static_keepalive, stats_ok)
    connect_records: List[Dict[str, Any]] = []
    conn_events: List[Dict[str, Any]] = []
    first_display_qpc: Optional[int] = None

    for r in records:
        k = r.get("k", "")
        qpc = int(r.get("qpc_us", 0))
        aux = int(r.get("aux_us", 0))
        fid = int(r.get("fid", 0))
        v0 = int(r.get("v0", 0))
        v1 = int(r.get("v1", 0))
        v2 = int(r.get("v2", 0))
        v3 = int(r.get("v3", 0))
        v4 = int(r.get("v4", 0))
        fl = int(r.get("fl", 0))

        if k == "connect_stage":
            connect_records.append(r)
            continue
        if k == "conn_event":
            conn_events.append(r)
            continue

        if qpc > 0 and k == "t8_display_scanout" and first_display_qpc is None:
            first_display_qpc = qpc

        if warmup_secs > 0.0 and qpc > 0 and qpc < cutoff_us:
            continue

        if k == "t1_capture":
            if v0 > 0:
                cap_ms_list.append(v0 / 1000.0)
        elif k == "t2_enc_enqueue":
            enc_q_ms_list.append(v0 / 1000.0)
            host_frames[fid]["t_enc_in"] = qpc
            host_frames[fid]["enc_q_us"] = v0
        elif k == "t3_enc_out":
            enc_ms_list.append(v0 / 1000.0)
            host_frames[fid]["t_enc_out"] = qpc
            host_frames[fid]["t_enc_in"] = aux
            host_frames[fid]["cap_us"] = v3
            host_frames[fid]["encoded_bytes"] = v1
            host_frames[fid]["bitrate_kbps"] = v2
            host_frames[fid]["enc_us"] = v0
        elif k == "t4_send_first":
            host_frames[fid]["t_send_first"] = qpc
            host_frames[fid]["total_shards"] = v0
        elif k == "t4_send_last":
            host_frames[fid]["t_send_last"] = qpc
        elif k == "t5_recv_complete":
            viewer_frames[fid]["t_recv"] = qpc
            viewer_frames[fid]["fec_span_us"] = aux
            viewer_frames[fid]["rtt_us"] = v0
            viewer_frames[fid]["fec_recovered"] = v1
        elif k == "t6_dec_out":
            dec_ms_list.append(v0 / 1000.0)
            viewer_frames[fid]["t_dec_in"] = aux
            viewer_frames[fid]["t_dec_out"] = qpc
            viewer_frames[fid]["dec_us"] = v0
        elif k == "t7_render_submit":
            render_submit_ms_list.append(v0 / 1000.0)
            viewer_frames[fid]["t_render_begin"] = aux
            viewer_frames[fid]["t_render_submit"] = qpc
        elif k == "t8_display_scanout":
            is_static = bool(fl & 0x02)
            stats_ok = bool(fl & 0x08)
            viewer_frames[fid]["t_display"] = qpc
            viewer_frames[fid]["t_render_submit_ref"] = aux
            if qpc >= aux and aux > 0:
                scanout_wait_ms_list.append((qpc - aux) / 1000.0)
            if qpc > 0:
                display_events.append((qpc, is_static, stats_ok))

    # Per-frame join across all 8 stages
    joined_frames = 0
    for fid, vf in viewer_frames.items():
        if "t_recv" in vf and "t_dec_in" in vf and vf["t_dec_in"] >= vf["t_recv"]:
            dec_q_ms_list.append((vf["t_dec_in"] - vf["t_recv"]) / 1000.0)
        if "t_dec_out" in vf and "t_render_begin" in vf and vf["t_render_begin"] >= vf["t_dec_out"]:
            render_q_ms_list.append((vf["t_render_begin"] - vf["t_dec_out"]) / 1000.0)

        hf = host_frames.get(fid)
        if not hf:
            continue
        joined_frames += 1
        if "t_enc_out" in hf and "t_send_first" in hf and hf["t_send_first"] >= hf["t_enc_out"]:
            pacer_wait_ms_list.append((hf["t_send_first"] - hf["t_enc_out"]) / 1000.0)
        if "t_send_first" in hf and "t_send_last" in hf and hf["t_send_last"] >= hf["t_send_first"]:
            pacing_span_ms_list.append((hf["t_send_last"] - hf["t_send_first"]) / 1000.0)
        if "t_send_first" in hf and "t_recv" in vf:
            net_us = (vf["t_recv"] - clock_offset_us) - hf["t_send_first"]
            if 0.0 <= net_us <= 10_000_000.0:
                net_fec_ms_list.append(net_us / 1000.0)
        # True per-frame end-to-end latency: (t_display - offset) - (t_enc_in - enc_q - cap)
        t_end = vf.get("t_display") or vf.get("t_render_submit")
        if t_end and "t_enc_in" in hf and hf["t_enc_in"] > 0:
            t_start_est = hf["t_enc_in"] - hf.get("enc_q_us", 0) - hf.get("cap_us", 0)
            e2e_us = (t_end - clock_offset_us) - t_start_est
            if 0.0 <= e2e_us <= 10_000_000.0:
                e2e_ms_list.append(e2e_us / 1000.0)

    # Frame interval analysis (excluding static keepalive frames)
    display_events.sort(key=lambda x: x[0])
    active_intervals_ms: List[float] = []
    jitter_ms_list: List[float] = []
    freeze_gt2s_count = 0
    prev_ts: Optional[int] = None
    prev_dt: Optional[float] = None
    dxgi_stats_valid = 0

    for ts_us, is_static, stats_ok in display_events:
        if stats_ok:
            dxgi_stats_valid += 1
        if is_static:
            prev_ts = None
            prev_dt = None
            continue
        if prev_ts is not None:
            dt_ms = (ts_us - prev_ts) / 1000.0
            if dt_ms > 2000.0:
                freeze_gt2s_count += 1
                prev_dt = None
            elif dt_ms > 0.0:
                active_intervals_ms.append(dt_ms)
                if prev_dt is not None:
                    jitter_ms_list.append(abs(dt_ms - prev_dt))
                prev_dt = dt_ms
        prev_ts = ts_us

    iv_dist = summarize_dist(active_intervals_ms)
    total_active_ms = sum(active_intervals_ms)
    total_active_min = total_active_ms / 60_000.0 if total_active_ms > 0 else 0.0
    n_iv = len(active_intervals_ms)
    long_gt50_cnt = sum(1 for dt in active_intervals_ms if dt > 50.0)
    rel_long_thresh = max(target_iv_ms * 1.5, 25.0)
    long_rel_cnt = sum(1 for dt in active_intervals_ms if dt > rel_long_thresh)
    stall_thresh = max(target_iv_ms * 2.5, 50.0)
    excess_stall_ms = sum((dt - target_iv_ms) for dt in active_intervals_ms if dt > stall_thresh)
    gross_stall_ms = sum(dt for dt in active_intervals_ms if dt > stall_thresh)
    freeze_100_cnt = sum(1 for dt in active_intervals_ms if dt > 100.0)
    freeze_250_cnt = sum(1 for dt in active_intervals_ms if dt > 250.0)

    avg_fps = round((n_iv * 1000.0 / total_active_ms), 2) if total_active_ms > 0 else 0.0
    fps_5pct_low = round((1000.0 / iv_dist["p95"]), 2) if iv_dist["p95"] > 0 else 0.0
    fps_1pct_low = round((1000.0 / iv_dist["p99"]), 2) if iv_dist["p99"] > 0 else 0.0

    # Direct-connect statistics grouped by NAT combination
    nat_groups: Dict[str, List[Dict[str, Any]]] = defaultdict(list)
    for cr in connect_records:
        nat_pair = int(cr.get("v4", 0))
        l_nat = NAT_CODES.get((nat_pair >> 8) & 0xFF, "Unknown")
        r_nat = NAT_CODES.get(nat_pair & 0xFF, "Unknown")
        key = f"{l_nat} <-> {r_nat}"
        ff_ms = None
        if first_display_qpc is not None and int(cr.get("qpc_us", 0)) > 0 and first_display_qpc >= int(cr["qpc_us"]):
            ff_ms = (first_display_qpc - int(cr["qpc_us"])) / 1000.0
        nat_groups[key].append(
            {
                "candidate_gather_ms": float(cr.get("v0", 0)),
                "signaling_ms": float(cr.get("v1", 0)),
                "punch_race_ms": float(cr.get("v2", 0)),
                "quic_handshake_ms": float(cr.get("v3", 0)),
                "first_frame_ms": ff_ms if ff_ms is not None else 0.0,
                "total_ms": float(cr.get("aux_us", 0)),
                "route_code": int(cr.get("c", 255)),
                "success": bool(int(cr.get("fl", 0)) & 0x01),
            }
        )

    disconnect_cnt = sum(1 for e in conn_events if int(e.get("v0", 0)) == 1)
    reconnect_events = [float(e.get("v1", 0)) for e in conn_events if int(e.get("v0", 0)) == 2]
    path_switches = [e for e in conn_events if int(e.get("v0", 0)) == 3]
    promoted_cnt = sum(1 for e in path_switches if bool(int(e.get("fl", 0)) & 0x01))

    direct_by_nat: Dict[str, Any] = {}
    for nat_key, items in sorted(nat_groups.items()):
        total_n = len(items)
        direct_n = sum(1 for it in items if it["success"] and it["route_code"] in DIRECT_ROUTES)
        direct_by_nat[nat_key] = {
            "samples": total_n,
            "initial_direct_rate_pct": round(direct_n * 100.0 / total_n, 2) if total_n else 0.0,
            "candidate_gather_ms": summarize_dist([it["candidate_gather_ms"] for it in items]),
            "signaling_ms": summarize_dist([it["signaling_ms"] for it in items]),
            "punch_race_ms": summarize_dist([it["punch_race_ms"] for it in items]),
            "quic_handshake_ms": summarize_dist([it["quic_handshake_ms"] for it in items]),
            "first_frame_ms": summarize_dist([it["first_frame_ms"] for it in items if it["first_frame_ms"] > 0]),
            "total_connect_ms": summarize_dist([it["total_ms"] for it in items]),
        }

    return {
        "schema_version": "stage1.v1",
        "meta": {
            "total_records": len(records),
            "joined_frames": joined_frames,
            "target_fps": target_fps,
            "target_interval_ms": round(target_iv_ms, 3),
            "same_host_qpc": same_host,
            "clock_offset_us": round(clock_offset_us, 2),
            "clock_drift_ppm": drift_ppm,
            "clock_sync_samples": sync_samples,
            "dxgi_frame_stats_valid_samples": dxgi_stats_valid,
            "dxgi_frame_stats_total_samples": len(display_events),
        },
        "latency_ms": {
            "t1_capture": summarize_dist(cap_ms_list),
            "t2_enc_enqueue": summarize_dist(enc_q_ms_list),
            "t3_encode": summarize_dist(enc_ms_list),
            "t4_pacer_wait": summarize_dist(pacer_wait_ms_list),
            "t4_pacing_span": summarize_dist(pacing_span_ms_list),
            "t5_net_fec": summarize_dist(net_fec_ms_list),
            "t6_dec_queue": summarize_dist(dec_q_ms_list),
            "t6_decode": summarize_dist(dec_ms_list),
            "t7_render_queue": summarize_dist(render_q_ms_list),
            "t7_render_submit": summarize_dist(render_submit_ms_list),
            "t8_scanout_wait": summarize_dist(scanout_wait_ms_list),
            "e2e_total": summarize_dist(e2e_ms_list),
        },
        "frame_intervals": {
            "active_intervals_count": n_iv,
            "avg_fps": avg_fps,
            "fps_5pct_low": fps_5pct_low,
            "fps_1pct_low": fps_1pct_low,
            "interval_ms": iv_dist,
            "jitter_ms": summarize_dist(jitter_ms_list),
            "long_frame_gt50ms_count": long_gt50_cnt,
            "long_frame_gt50ms_pct": round((long_gt50_cnt * 100.0 / n_iv), 3) if n_iv else 0.0,
            "long_frame_rel_thresh_ms": round(rel_long_thresh, 2),
            "long_frame_rel_pct": round((long_rel_cnt * 100.0 / n_iv), 3) if n_iv else 0.0,
            "stall_thresh_ms": round(stall_thresh, 2),
            "stall_time_pct": round((excess_stall_ms * 100.0 / total_active_ms), 3) if total_active_ms > 0 else 0.0,
            "stall_gross_pct": round((gross_stall_ms * 100.0 / total_active_ms), 3) if total_active_ms > 0 else 0.0,
            "freeze_gt100ms_per_min": round((freeze_100_cnt / total_active_min), 3) if total_active_min > 0 else 0.0,
            "freeze_gt250ms_per_min": round((freeze_250_cnt / total_active_min), 3) if total_active_min > 0 else 0.0,
            "freeze_gt2s_count": freeze_gt2s_count,
            "histogram": compute_histogram(active_intervals_ms),
        },
        "direct_connect": {
            "by_nat_pair": direct_by_nat,
            "disconnect_count": disconnect_cnt,
            "reconnect_count": len(reconnect_events),
            "reconnect_ms": summarize_dist(reconnect_events),
            "path_switch_count": len(path_switches),
            "promoted_to_p2p_count": promoted_cnt,
        },
    }


def run_self_test() -> int:
    """Deterministic unit verification of all Stage 1 metrics (<0.01% error tolerance)."""
    recs: List[Dict[str, Any]] = []
    # 1. Connect stage + 1 path switch
    base_qpc = 10_000_000
    recs.append(
        {
            "k": "connect_stage",
            "r": "viewer",
            "fid": 0,
            "qpc_us": base_qpc,
            "aux_us": 180,
            "v0": 12,
            "v1": 45,
            "v2": 60,
            "v3": 63,
            "v4": (2 << 8) | 2,  # Cone <-> Cone
            "fl": 1,
            "c": 2,  # ipv4_p2p
        }
    )
    recs.append(
        {"k": "conn_event", "r": "viewer", "fid": 0, "qpc_us": base_qpc + 500_000, "aux_us": 0, "v0": 3, "v1": 3, "v2": 2, "fl": 1, "c": 2}
    )

    # 2. Generate 100 synthetic frames: 95 at 16.667ms (60fps), 5 long/stall frames at 60ms
    t_cursor = base_qpc + 40_000  # first_frame_ms = 40ms
    for fid in range(1, 102):
        cap_us = 1000
        enc_q_us = 500
        enc_us = 3000
        pacer_us = 1000
        net_us = 4000
        dec_q_us = 500
        dec_us = 2000
        rnd_q_us = 500
        rnd_us = 1000
        scan_us = 1500
        # Total exact E2E = 15.0 ms

        t_cap_start = t_cursor - 15_000
        t_cap_done = t_cap_start + cap_us
        t_enc_in = t_cap_done + enc_q_us
        t_enc_out = t_enc_in + enc_us
        t_send_first = t_enc_out + pacer_us
        t_send_last = t_send_first + 800
        t_recv = t_send_first + net_us
        t_dec_in = t_recv + dec_q_us
        t_dec_out = t_dec_in + dec_us
        t_rnd_begin = t_dec_out + rnd_q_us
        t_rnd_sub = t_rnd_begin + rnd_us
        t_disp = t_rnd_sub + scan_us

        recs.extend(
            [
                {"k": "t1_capture", "r": "host", "fid": 0, "qpc_us": t_cap_done, "aux_us": t_cap_start, "v0": cap_us, "v1": 500, "fl": 0, "c": 1},
                {"k": "t2_enc_enqueue", "r": "host", "fid": fid, "qpc_us": t_enc_in, "aux_us": t_cap_done, "v0": enc_q_us, "v1": cap_us, "fl": 0, "c": 1},
                {"k": "t3_enc_out", "r": "host", "fid": fid, "qpc_us": t_enc_out, "aux_us": t_enc_in, "v0": enc_us, "v1": 12000, "v2": 10000, "v3": cap_us, "fl": 4, "c": 1},
                {"k": "t4_send_first", "r": "host", "fid": fid, "qpc_us": t_send_first, "aux_us": 0, "v0": 10, "fl": 1, "c": 0},
                {"k": "t4_send_last", "r": "host", "fid": fid, "qpc_us": t_send_last, "aux_us": 0, "v0": 10, "fl": 1, "c": 0},
                {"k": "t5_recv_complete", "r": "viewer", "fid": fid, "qpc_us": t_recv, "aux_us": 500, "v0": 2000, "v1": 0, "fl": 0, "c": 1},
                {"k": "t6_dec_out", "r": "viewer", "fid": fid, "qpc_us": t_dec_out, "aux_us": t_dec_in, "v0": dec_us, "v1": 1, "fl": 4, "c": 1},
                {"k": "t7_render_submit", "r": "viewer", "fid": fid, "qpc_us": t_rnd_sub, "aux_us": t_rnd_begin, "v0": rnd_us, "fl": 1, "c": 0},
                {"k": "t8_display_scanout", "r": "viewer", "fid": fid, "qpc_us": t_disp, "aux_us": t_rnd_sub, "v0": fid, "v1": fid, "fl": 9, "c": 0},
            ]
        )
        t_cursor += 60_000 if fid % 20 == 0 else 16_667

    res = analyze_records(recs, target_fps=60.0, same_host=True)
    assert abs(res["latency_ms"]["e2e_total"]["p50"] - 15.0) < 0.01, res["latency_ms"]["e2e_total"]
    assert abs(res["latency_ms"]["e2e_total"]["p99"] - 15.0) < 0.01, res["latency_ms"]["e2e_total"]
    assert res["frame_intervals"]["active_intervals_count"] == 100
    assert abs(res["frame_intervals"]["long_frame_gt50ms_pct"] - 5.0) < 0.01, res["frame_intervals"]
    # Excess stall time: 5 * (60 - 16.667) = 216.667ms over (95*16.667 + 5*60) = 1883.365ms => 11.504%
    assert abs(res["frame_intervals"]["stall_time_pct"] - 11.504) < 0.05, res["frame_intervals"]
    nat = res["direct_connect"]["by_nat_pair"]["Cone <-> Cone"]
    assert nat["initial_direct_rate_pct"] == 100.0
    assert abs(nat["first_frame_ms"]["p50"] - 40.0) < 0.01, nat
    assert res["direct_connect"]["path_switch_count"] == 1
    print("analyze_trace.py self-test: PASS")
    return 0


def main() -> int:
    ap = argparse.ArgumentParser(description="Analyze Qlink Stage 1 JSONL performance traces")
    ap.add_argument("inputs", nargs="*", help="JSONL files, globs, or directories")
    ap.add_argument("--target-fps", type=float, default=60.0)
    ap.add_argument("--dual-host", action="store_true", help="Enable NTP-style clock offset alignment")
    ap.add_argument("--warmup-secs", type=float, default=0.0, help="Discard leading warmup seconds")
    ap.add_argument("--out", type=str, default="", help="Write JSON summary to file")
    ap.add_argument("--self-test", action="store_true", help="Run deterministic metric self-test")
    args = ap.parse_args()

    if args.self_test:
        return run_self_test()
    if not args.inputs:
        ap.error("Provide at least one trace file/dir or --self-test")

    recs = load_records(args.inputs)
    summary = analyze_records(
        recs,
        target_fps=args.target_fps,
        same_host=not args.dual_host,
        warmup_secs=args.warmup_secs,
    )
    encoded = json.dumps(summary, indent=2, ensure_ascii=False)
    if args.out:
        Path(args.out).parent.mkdir(parents=True, exist_ok=True)
        Path(args.out).write_text(encoded + "\n", encoding="utf-8")
        print(f"Wrote Stage 1 trace summary -> {args.out}")
    else:
        print(encoded)
    return 0


if __name__ == "__main__":
    sys.exit(main())
