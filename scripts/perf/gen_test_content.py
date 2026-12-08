#!/usr/bin/env python3
"""
Qlink Stage 1 Deterministic Content Generator (gen_test_content.py)
Generates 4 privacy-safe synthetic 1080p60 reference sequences + 240fps/LED blink target:
  - C1_TEXT   : High-density sharp colored subpixel-style code/text with blinking cursor & frame counter
  - C2_TABLE  : Dense 1px grid financial/spreadsheet pattern with red/green numeric cells & cell ticks
  - C3_SCROLL : Continuous smooth vertical scroll (300 px/s & 1200 px/s) over structured text/boxes
  - C4_VIDEO  : High-motion complex texture test pattern (`testsrc2` + moving detail overlays)
  - CALIB_BLINK: Top-10% high-contrast black/white 2Hz blink patch for 240fps camera / photodiode calibration

Uses local `ffmpeg` only — zero user desktop capture, zero external downloads.
"""

from __future__ import annotations

import argparse
import subprocess
import sys
from pathlib import Path


def run_ffmpeg(ffmpeg_bin: str, args: list[str]) -> None:
    cmd = [ffmpeg_bin, "-y", "-hide_banner", "-loglevel", "error", *args]
    proc = subprocess.run(cmd, capture_output=True, text=True)
    if proc.returncode != 0:
        raise RuntimeError(f"ffmpeg error: {proc.stderr.strip()}")


def resolve_fontfile_opt() -> str:
    candidates = [
        Path("C:/Windows/Fonts/consola.ttf"),
        Path("C:/Windows/Fonts/arial.ttf"),
        Path("/usr/share/fonts/truetype/dejavu/DejaVuSansMono.ttf"),
        Path("/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf"),
    ]
    for p in candidates:
        if p.exists():
            esc = str(p).replace("\\", "/").replace(":", "\\:")
            return f"fontfile='{esc}':"
    return ""


def generate_content(
    out_dir: Path,
    content_id: str,
    width: int = 1920,
    height: int = 1080,
    fps: int = 60,
    duration: int = 10,
    ffmpeg_bin: str = "ffmpeg",
) -> Path:
    out_dir.mkdir(parents=True, exist_ok=True)
    out_path = out_dir / f"{content_id}_{width}x{height}_{fps}fps.mp4"
    ff = resolve_fontfile_opt()

    if content_id == "C1_TEXT":
        # High-contrast dark IDE canvas with crisp colored text lines & animated cursor
        vf = (
            f"color=c=#111622:s={width}x{height}:r={fps}:d={duration},"
            "drawgrid=width=16:height=24:thickness=1:color=#1c2436@0.35,"
            f"drawtext={ff}text='fn open_best_video_encoder(codec\\: Hevc444, kbps\\: 12000) -> Result<Encoder>':x=48:y=60:fontsize=18:fontcolor=#7ee787,"
            f"drawtext={ff}text='RED_SUBPIXEL_10PT_CHECK 0123456789 ABCDEFGHIJKLMNOPQRSTUVWXYZ abcdefghijklmnopqrstuvwxyz':x=48:y=110:fontsize=14:fontcolor=#ff5555,"
            f"drawtext={ff}text='CYAN_CHROMA_444_CHECK   | P50 / P95 / P99 Latency & Sharpness Anchor Frame %{{n}}':x=48:y=148:fontsize=16:fontcolor=#56d4dd,"
            f"drawtext={ff}text='WHITE_SMALL_TEXT_12PT   The quick brown fox jumps over the lazy dog 0xDEADBEEF':x=48:y=190:fontsize=15:fontcolor=#f0f6fc,"
            f"drawtext={ff}text='BLUE_ON_DARK_CHROMA_STRESS  #388bfd Fine Glyph Edge Integrity Test':x=48:y=230:fontsize=14:fontcolor=#388bfd,"
            f"drawtext={ff}text='_':x='48+mod(n*12,1500)':y=280:fontsize=24:fontcolor=#ffffff:box=1:boxcolor=#ffffff"
        )
        src_args = ["-f", "lavfi", "-i", vf]
    elif content_id == "C2_TABLE":
        # 1px dense spreadsheet grid + alternating colored numeric cells & ticking highlight
        vf = (
            f"color=c=#ffffff:s={width}x{height}:r={fps}:d={duration},"
            "drawgrid=width=120:height=28:thickness=1:color=#9aa5b1,"
            "drawbox=x=0:y=0:w=iw:h=28:color=#1f2937:t=fill,"
            f"drawtext={ff}text='SYM | BID | ASK | CHG_PCT | VOL | P50_MS | P95_MS | P99_MS | FRAME %{{n}}':x=16:y=7:fontsize=14:fontcolor=#ffffff,"
            f"drawtext={ff}text='+12.48pct   -3.91pct   +0.04pct   -8.72pct   104289   14.2ms   19.8ms   24.5ms':x=16:y=36:fontsize=14:fontcolor=#d92d20,"
            f"drawtext={ff}text='+0.88pct    +4.12pct   -1.05pct   +2.64pct   998102   13.9ms   18.4ms   22.1ms':x=16:y=64:fontsize=14:fontcolor=#067647,"
            f"drawtext={ff}text=' TICK %{{n}} ':x='120*mod(floor(n/10),12)':y='28*(2+mod(floor(n/20),28))':fontsize=14:fontcolor=#065f46:box=1:boxcolor=#bbf7d0"
        )
        src_args = ["-f", "lavfi", "-i", vf]
    elif content_id == "C3_SCROLL":
        # Smooth continuous scroll combining 300px/s (5px/f @60fps) and 1200px/s (20px/f @60fps)
        vf = (
            f"color=c=#0f172a:s={width}x{height}:r={fps}:d={duration},"
            "drawgrid=width=160:height=80:thickness=1:color=#334155,"
            f"drawtext={ff}text='  SMOOTH SCROLL TEST LINE A (300px/s) Frame=%{{n}}  |  0123456789 ABCDEF  ':x=110:y='mod(n*5,h-40)':fontsize=22:fontcolor=#f8fafc:box=1:boxcolor=#1e293b:boxborderw=10,"
            f"drawtext={ff}text='  FAST SCROLL TEST LINE B (1200px/s) Frame=%{{n}}  |  Chroma & Motion Check  ':x=110:y='mod(n*20+240,h-40)':fontsize=22:fontcolor=#fde047:box=1:boxcolor=#1d4ed8:boxborderw=10"
        )
        src_args = ["-f", "lavfi", "-i", vf]
    elif content_id == "C4_VIDEO":
        # Complex moving texture + fine motion + sharp overlay counter
        vf = (
            f"testsrc2=size={width}x{height}:rate={fps}:duration={duration},"
            f"drawtext={ff}text='C4_VIDEO_60FPS Frame=%{{n}}':x=24:y=24:fontsize=24:fontcolor=#ffffff:box=1:boxcolor=#000000@0.6"
        )
        src_args = ["-f", "lavfi", "-i", vf]
    elif content_id == "CALIB_BLINK":
        # Top-10% high-contrast 2Hz blink patch (every 30 frames @60fps) for 240fps camera / photodiode calibration
        vf = (
            f"color=c=#000000:s={width}x{height}:r={fps}:d={duration},"
            "drawbox=x=32:y=16:w=256:h=96:color=#ffffff:t=fill:enable='lt(mod(n,60),30)',"
            f"drawtext={ff}text='CALIB_FRAME=%{{n}}':x=320:y=40:fontsize=36:fontcolor=#00ff00"
        )
        src_args = ["-f", "lavfi", "-i", vf]
    else:
        raise ValueError(f"Unknown content_id: {content_id}")

    # Visually lossless master (yuv444p CRF 0) so both 4:4:4 and 4:2:0 pipelines can be evaluated cleanly
    run_ffmpeg(
        ffmpeg_bin,
        [
            *src_args,
            "-c:v",
            "libx264",
            "-preset",
            "ultrafast",
            "-crf",
            "0",
            "-pix_fmt",
            "yuv444p",
            str(out_path),
        ],
    )
    return out_path


def main() -> int:
    ap = argparse.ArgumentParser(description="Generate Stage 1 synthetic reference test content")
    ap.add_argument("--out-dir", type=Path, default=Path("results/baselines/test_content"))
    ap.add_argument("--width", type=int, default=1920)
    ap.add_argument("--height", type=int, default=1080)
    ap.add_argument("--fps", type=int, default=60)
    ap.add_argument("--duration", type=int, default=5)
    ap.add_argument("--ffmpeg", type=str, default="ffmpeg")
    ap.add_argument(
        "--only",
        nargs="*",
        default=["C1_TEXT", "C2_TABLE", "C3_SCROLL", "C4_VIDEO", "CALIB_BLINK"],
    )
    args = ap.parse_args()

    for cid in args.only:
        p = generate_content(args.out_dir, cid, args.width, args.height, args.fps, args.duration, args.ffmpeg)
        print(f"Generated {cid} -> {p}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
