//! Phase 3A.3 (R12): >=4-Slot VRAM Input Ring for Host Capture / Encode Dual-Thread Decoupling.
//!
//! Architecture:
//! - Allocates `CAPTURE_VRAM_RING_SLOTS` (4) `DXGI_FORMAT_B8G8R8A8_UNORM` textures (`BIND_RENDER_TARGET | BIND_SHADER_RESOURCE`)
//!   on the shared multithread-protected `ID3D11Device`.
//! - **Capture Thread (Producer)** acquires a `Free` (or unconsumed stale `LatestReady`) slot, holds the
//!   D3D11 immediate context for **`< 0.3ms`** to run `CopyResource` (or VRAM HDR Tone-Map), flushes, and
//!   publishes the slot via `Condvar` — NEVER waiting for VideoProcessorBlt / NVENC / FEC!
//! - **Encode Thread (Consumer)** wakes immediately on `Condvar`, marks the latest slot `InUseByEncoder`
//!   (mathematically eliminating ring collisions & screen tearing!), converts + encodes + enqueues to
//!   `MicroPacer`, then releases the slot back to `Free`!

#![cfg(windows)]

use crate::gpu_convert::GpuConverter;
use anyhow::{anyhow, ensure, Result};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};
use windows::core::Interface;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;

/// 实时读取 `QLINK_DISABLE_GPU_FENCE` Kill-Switch（严禁使用 `OnceLock`/`LazyLock` 进程级缓存）。
/// 当设为 `"1"` / `"true"` / `"on"`（忽略大小写）时强制回退同步 `Flush()` 与 `KeyedMutex`。
#[inline]
pub fn is_gpu_fence_disabled() -> bool {
    std::env::var("QLINK_DISABLE_GPU_FENCE")
        .ok()
        .is_some_and(|v| {
            let s = v.trim();
            s == "1" || s.eq_ignore_ascii_case("true") || s.eq_ignore_ascii_case("on")
        })
}

/// Red-Team R12 minimum VRAM ring depth (`>= 4` slots prevents capture/encode slot collisions at 144fps).
pub const CAPTURE_VRAM_RING_SLOTS: usize = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SlotState {
    Free,
    Filling,
    LatestReady,
    InUseByEncoder,
}

/// Maximum number of per-frame DXGI dirty rectangles carried in a `CapturedSlotMeta` slot
/// without heap allocation on the capture/encode hot path.
pub const MAX_SLOT_DIRTY_RECTS: usize = 16;

/// Compact, allocation-free dirty rectangle in pixel coordinates (`[left, right) x [top, bottom)`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DirtyRect {
    pub left: u32,
    pub top: u32,
    pub right: u32,
    pub bottom: u32,
}

impl DirtyRect {
    #[inline]
    pub const fn new(left: u32, top: u32, right: u32, bottom: u32) -> Self {
        Self {
            left,
            top,
            right,
            bottom,
        }
    }

    #[inline]
    pub const fn is_empty(self) -> bool {
        self.right <= self.left || self.bottom <= self.top
    }

    #[inline]
    pub fn clamp_to_bounds(self, width: u32, height: u32) -> Option<Self> {
        let left = self.left.min(width);
        let top = self.top.min(height);
        let right = self.right.min(width);
        let bottom = self.bottom.min(height);
        if right <= left || bottom <= top {
            None
        } else {
            Some(Self {
                left,
                top,
                right,
                bottom,
            })
        }
    }

    #[inline]
    pub const fn union(self, other: Self) -> Self {
        Self {
            left: if self.left < other.left { self.left } else { other.left },
            top: if self.top < other.top { self.top } else { other.top },
            right: if self.right > other.right { self.right } else { other.right },
            bottom: if self.bottom > other.bottom { self.bottom } else { other.bottom },
        }
    }

    /// Proportionally scales this rectangle from source capture dimensions `(src_w, src_h)`
    /// into target encode dimensions `(dst_w, dst_h)` (rounding outward so edge blocks are covered).
    #[inline]
    pub fn scale(self, src_w: u32, src_h: u32, dst_w: u32, dst_h: u32) -> Option<Self> {
        if src_w == 0 || src_h == 0 || dst_w == 0 || dst_h == 0 {
            return None;
        }
        let clamped = self.clamp_to_bounds(src_w, src_h)?;
        if src_w == dst_w && src_h == dst_h {
            return Some(clamped);
        }
        let sw = u64::from(src_w);
        let sh = u64::from(src_h);
        let dw = u64::from(dst_w);
        let dh = u64::from(dst_h);
        let left = ((u64::from(clamped.left) * dw) / sw) as u32;
        let top = ((u64::from(clamped.top) * dh) / sh) as u32;
        let right = ((u64::from(clamped.right) * dw + sw - 1) / sw) as u32;
        let bottom = ((u64::from(clamped.bottom) * dh + sh - 1) / sh) as u32;
        Self {
            left,
            top,
            right,
            bottom,
        }
        .clamp_to_bounds(dst_w, dst_h)
    }
}

#[derive(Clone, Debug)]
pub struct CapturedSlotMeta {
    pub capture_started: Instant,
    pub cap_delta_10us: u16,
    pub extra_flags: u8,
    pub hdr_tonemapped: bool,
    pub cursor_baked_needed: bool,
    pub cursor_patch: Option<(i32, i32, u32, u32, Arc<[u8]>)>,
    pub force_idr: bool,
    pub ring_seq: u64,
    pub dirty_rects: [DirtyRect; MAX_SLOT_DIRTY_RECTS],
    pub dirty_rect_count: u8,
    pub dirty_src_w: u32,
    pub dirty_src_h: u32,
}

impl Default for CapturedSlotMeta {
    fn default() -> Self {
        Self {
            capture_started: Instant::now(),
            cap_delta_10us: 0,
            extra_flags: 0,
            hdr_tonemapped: false,
            cursor_baked_needed: false,
            cursor_patch: None,
            force_idr: false,
            ring_seq: 0,
            dirty_rects: [DirtyRect::default(); MAX_SLOT_DIRTY_RECTS],
            dirty_rect_count: 0,
            dirty_src_w: 0,
            dirty_src_h: 0,
        }
    }
}

impl CapturedSlotMeta {
    #[inline]
    pub fn dirty_rects_slice(&self) -> &[DirtyRect] {
        let len = (self.dirty_rect_count as usize).min(MAX_SLOT_DIRTY_RECTS);
        &self.dirty_rects[..len]
    }

    #[inline]
    pub fn clear_dirty_rects(&mut self) {
        self.dirty_rect_count = 0;
        self.dirty_src_w = 0;
        self.dirty_src_h = 0;
    }

    /// Populates up to `MAX_SLOT_DIRTY_RECTS` clamped dirty rects without heap allocation.
    /// Any overflow beyond the 16th rect is unioned into the last slot so no dirty area is dropped.
    pub fn set_dirty_rects(&mut self, rects: &[DirtyRect], src_w: u32, src_h: u32) {
        self.clear_dirty_rects();
        if src_w == 0 || src_h == 0 || rects.is_empty() {
            return;
        }
        let mut count = 0usize;
        for &r in rects {
            let Some(clamped) = r.clamp_to_bounds(src_w, src_h) else {
                continue;
            };
            if count < MAX_SLOT_DIRTY_RECTS {
                self.dirty_rects[count] = clamped;
                count += 1;
            } else {
                self.dirty_rects[MAX_SLOT_DIRTY_RECTS - 1] =
                    self.dirty_rects[MAX_SLOT_DIRTY_RECTS - 1].union(clamped);
            }
        }
        if count > 0 {
            self.dirty_rect_count = count as u8;
            self.dirty_src_w = src_w;
            self.dirty_src_h = src_h;
        }
    }

    /// Merges dirty rectangles from a superseded unconsumed slot into `self`.
    /// If either frame lacked dirty metadata (e.g. WGC/full refresh), clears dirty rects so ROI
    /// conservatively skips the frame rather than using partial coverage.
    pub fn merge_dirty_rects_from(&mut self, prev: &CapturedSlotMeta) {
        let prev_n = (prev.dirty_rect_count as usize).min(MAX_SLOT_DIRTY_RECTS);
        let cur_n = (self.dirty_rect_count as usize).min(MAX_SLOT_DIRTY_RECTS);
        if prev_n == 0 || cur_n == 0 || prev.dirty_src_w != self.dirty_src_w || prev.dirty_src_h != self.dirty_src_h {
            self.clear_dirty_rects();
            return;
        }
        let mut count = cur_n;
        for &r in &prev.dirty_rects[..prev_n] {
            if r.is_empty() {
                continue;
            }
            if count < MAX_SLOT_DIRTY_RECTS {
                self.dirty_rects[count] = r;
                count += 1;
            } else {
                self.dirty_rects[MAX_SLOT_DIRTY_RECTS - 1] =
                    self.dirty_rects[MAX_SLOT_DIRTY_RECTS - 1].union(r);
            }
        }
        self.dirty_rect_count = count as u8;
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct VramRingStats {
    pub frames_produced: u64,
    pub frames_consumed: u64,
    pub frames_superseded: u64,
    pub hdr_frames_tonemapped: u64,
    pub max_capture_copy_us: u64,
    pub last_capture_copy_us: u64,
}

/// Outcome of `VramInputRing::snapshot_latest_to_texture` for secondary (`Low`) consumers.
#[derive(Clone, Debug)]
pub enum SnapshotLatestOutcome {
    /// Copied the latest published frame into `dst_tex` and flushed the D3D11 context.
    Copied(CapturedSlotMeta),
    /// Ring is active, but no frame has been published yet.
    Empty,
    /// Ring has been shut down (`High` stopped or rebuilt); caller must exit or re-attach.
    Shutdown,
}

struct RingSlot {
    tex: ID3D11Texture2D,
    state: SlotState,
    seq: u64,
    fence_val: u64,
    meta: Option<CapturedSlotMeta>,
    snapshot_readers: u32,
}

// D3D11 textures created on a `SetMultithreadProtected(true)` device are safe to transfer across threads.
unsafe impl Send for RingSlot {}

struct RingInner {
    slots: Vec<RingSlot>,
    latest_slot: Option<usize>,
    last_valid_slot: Option<usize>,
    last_valid_meta: Option<CapturedSlotMeta>,
    last_valid_fence_val: u64,
    pending_republish: Option<CapturedSlotMeta>,
    next_seq: u64,
    shutdown: bool,
    stats: VramRingStats,
}

impl RingInner {
    /// Finds a writable slot that is neither in use by the encoder nor pinned by an in-flight
    /// `snapshot_latest_to_texture` copy, preferring `Free` slots other than `last_valid_slot`.
    fn find_free_slot(&self) -> Option<usize> {
        let keep_idx = self.last_valid_slot;
        self.slots
            .iter()
            .enumerate()
            .position(|(i, s)| {
                s.state == SlotState::Free && s.snapshot_readers == 0 && Some(i) != keep_idx
            })
            .or_else(|| {
                self.slots
                    .iter()
                    .position(|s| s.state == SlotState::Free && s.snapshot_readers == 0)
            })
            .or_else(|| {
                self.slots
                    .iter()
                    .position(|s| s.state == SlotState::LatestReady && s.snapshot_readers == 0)
            })
    }
}

/// Lease returned to the Encode consumer thread; automatically releases the VRAM slot on `Drop`!
pub struct ConsumedVramSlot {
    ring: Arc<VramInputRing>,
    slot_idx: usize,
    tex: ID3D11Texture2D,
    fence: Option<ID3D11Fence>,
    fence_val: u64,
    pub meta: CapturedSlotMeta,
}

unsafe impl Send for ConsumedVramSlot {}

impl ConsumedVramSlot {
    pub fn texture(&self) -> &ID3D11Texture2D {
        &self.tex
    }

    pub fn slot_index(&self) -> usize {
        self.slot_idx
    }

    /// 返回当前槽位对应的 GPU 异步围栏与单调序号（`QLINK_DISABLE_GPU_FENCE=1` 或硬件不支持时返回 `None`）。
    pub fn fence_sync(&self) -> Option<(&ID3D11Fence, u64)> {
        if is_gpu_fence_disabled() {
            return None;
        }
        match (&self.fence, self.fence_val) {
            (Some(f), v) if v > 0 => Some((f, v)),
            _ => None,
        }
    }

    /// 在目标 `ID3D11DeviceContext` 上执行 GPU 端 `Wait` 排队，无 CPU 阻塞。
    pub fn wait_on_context(&self, ctx: &ID3D11DeviceContext) {
        if let Some((fence, val)) = self.fence_sync() {
            if let Ok(ctx4) = ctx.cast::<ID3D11DeviceContext4>() {
                unsafe {
                    let _ = ctx4.Wait(fence, val);
                }
            }
        }
    }
}

impl Drop for ConsumedVramSlot {
    fn drop(&mut self) {
        let mut inner = self.ring.inner.lock().unwrap();
        if let Some(slot) = inner.slots.get_mut(self.slot_idx) {
            if slot.state == SlotState::InUseByEncoder {
                slot.state = SlotState::Free;
                slot.fence_val = 0;
                slot.meta = None;
            }
        }
        // Immediately promote any deferred `republish_last` (e.g. `want_idr` that arrived while
        // the encoder held this slot) so IDR turnaround never stalls waiting for the next tick!
        if !inner.shutdown && inner.latest_slot.is_none() {
            if let Some(idx) = inner.last_valid_slot {
                if inner.slots[idx].state == SlotState::Free {
                    if let Some(mut pending) = inner.pending_republish.take() {
                        let seq = inner.next_seq;
                        inner.next_seq += 1;
                        pending.ring_seq = seq;
                        inner.slots[idx].state = SlotState::LatestReady;
                        inner.slots[idx].seq = seq;
                        inner.slots[idx].fence_val = 0;
                        inner.slots[idx].meta = Some(pending.clone());
                        inner.latest_slot = Some(idx);
                        inner.last_valid_meta = Some(pending);
                        inner.stats.frames_produced += 1;
                        self.ring.ready_cv.notify_one();
                    }
                }
            }
        }
    }
}

/// >=4-slot D3D11 VRAM input ring decoupling Host capture from async GPU encode.
pub struct VramInputRing {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    fence: Option<(ID3D11DeviceContext4, ID3D11Fence)>,
    next_fence_val: AtomicU64,
    width: u32,
    height: u32,
    inner: Mutex<RingInner>,
    ready_cv: Condvar,
}

unsafe impl Send for VramInputRing {}
unsafe impl Sync for VramInputRing {}

impl VramInputRing {
    pub fn new(device: &ID3D11Device, width: u32, height: u32) -> Result<Arc<Self>> {
        ensure!(width > 0 && height > 0, "VramInputRing requires non-zero dimensions");
        unsafe {
            if let Ok(mt) = device.cast::<ID3D11Multithread>() {
                let _ = mt.SetMultithreadProtected(true);
            }
            let context = device.GetImmediateContext()?;
            // 尝试初始化 `ID3D11Device5::CreateFence` + `ID3D11DeviceContext4`；若硬件/驱动不支持则安全退回 `Flush()`。
            let fence = (|| -> Option<(ID3D11DeviceContext4, ID3D11Fence)> {
                let dev5: ID3D11Device5 = device.cast().ok()?;
                let ctx4: ID3D11DeviceContext4 = context.cast().ok()?;
                let mut fence_opt: Option<ID3D11Fence> = None;
                dev5.CreateFence(0, D3D11_FENCE_FLAG_NONE, &mut fence_opt).ok()?;
                Some((ctx4, fence_opt?))
            })();
            let mut slots = Vec::with_capacity(CAPTURE_VRAM_RING_SLOTS);
            for _ in 0..CAPTURE_VRAM_RING_SLOTS {
                let td = D3D11_TEXTURE2D_DESC {
                    Width: width,
                    Height: height,
                    MipLevels: 1,
                    ArraySize: 1,
                    Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                    Usage: D3D11_USAGE_DEFAULT,
                    BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
                    CPUAccessFlags: 0,
                    MiscFlags: 0,
                };
                let mut tex = None;
                device.CreateTexture2D(&td, None, Some(&mut tex))?;
                slots.push(RingSlot {
                    tex: tex.ok_or_else(|| anyhow!("failed to create VramInputRing slot texture"))?,
                    state: SlotState::Free,
                    seq: 0,
                    fence_val: 0,
                    meta: None,
                    snapshot_readers: 0,
                });
            }
            Ok(Arc::new(Self {
                device: device.clone(),
                context,
                fence,
                next_fence_val: AtomicU64::new(1),
                width,
                height,
                inner: Mutex::new(RingInner {
                    slots,
                    latest_slot: None,
                    last_valid_slot: None,
                    last_valid_meta: None,
                    last_valid_fence_val: 0,
                    pending_republish: None,
                    next_seq: 1,
                    shutdown: false,
                    stats: VramRingStats::default(),
                }),
                ready_cv: Condvar::new(),
            }))
        }
    }

    pub fn dimensions(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    pub fn slot_count(&self) -> usize {
        CAPTURE_VRAM_RING_SLOTS
    }

    pub fn has_published_frame(&self) -> bool {
        self.inner.lock().unwrap().last_valid_slot.is_some()
    }

    /// One-shot CPU BGRA upload (e.g. GDI static-desktop initial seed) into a free VRAM ring slot.
    pub fn publish_bgra_cpu_seed(
        &self,
        bgra: &[u8],
        stride: usize,
        mut meta: CapturedSlotMeta,
    ) -> Result<()> {
        let min_len = stride * (self.height as usize);
        ensure!(bgra.len() >= min_len, "BGRA seed buffer too small");
        let (slot_idx, dst_tex) = {
            let mut inner = self.inner.lock().unwrap();
            if inner.shutdown {
                return Err(anyhow!("VramInputRing is shut down"));
            }
            let free_idx = inner
                .find_free_slot()
                .ok_or_else(|| anyhow!("all 4 VramInputRing slots locked"))?;
            if inner.slots[free_idx].state == SlotState::LatestReady {
                if let Some(stolen_meta) = inner.slots[free_idx].meta.take() {
                    if stolen_meta.force_idr {
                        meta.force_idr = true;
                    }
                    meta.merge_dirty_rects_from(&stolen_meta);
                }
                inner.slots[free_idx].fence_val = 0;
                inner.stats.frames_superseded += 1;
                if inner.latest_slot == Some(free_idx) {
                    inner.latest_slot = None;
                }
            }
            if inner.last_valid_slot == Some(free_idx) {
                inner.last_valid_slot = None;
                inner.last_valid_meta = None;
                inner.last_valid_fence_val = 0;
            }
            inner.slots[free_idx].state = SlotState::Filling;
            (free_idx, inner.slots[free_idx].tex.clone())
        };
        let fence_val = unsafe {
            self.context.UpdateSubresource(
                &dst_tex,
                0,
                None,
                bgra.as_ptr() as *const _,
                stride as u32,
                0,
            );
            let fv = if !is_gpu_fence_disabled() {
                if let Some((ref ctx4, ref fence)) = self.fence {
                    let val = self.next_fence_val.fetch_add(1, Ordering::Relaxed);
                    if ctx4.Signal(fence, val).is_ok() {
                        val
                    } else {
                        0
                    }
                } else {
                    0
                }
            } else {
                0
            };
            // Always submit UpdateSubresource + Signal non-blockingly so cross-device/NVENC
            // consumers immediately observe the uploaded slot without waiting for lazy flush.
            self.context.Flush();
            fv
        };
        meta.hdr_tonemapped = false;
        let mut inner = self.inner.lock().unwrap();
        if inner.pending_republish.take().is_some_and(|p| p.force_idr) {
            meta.force_idr = true;
        }
        let seq = inner.next_seq;
        inner.next_seq += 1;
        meta.ring_seq = seq;
        inner.slots[slot_idx].state = SlotState::LatestReady;
        inner.slots[slot_idx].seq = seq;
        inner.slots[slot_idx].fence_val = fence_val;
        inner.slots[slot_idx].meta = Some(meta.clone());
        inner.latest_slot = Some(slot_idx);
        inner.last_valid_slot = Some(slot_idx);
        inner.last_valid_meta = Some(meta);
        inner.last_valid_fence_val = fence_val;
        inner.stats.frames_produced += 1;
        self.ready_cv.notify_one();
        Ok(())
    }

    /// Zero-copy static-desktop / cursor-only / forced-IDR re-emit of the last valid VRAM slot!
    /// Returns `true` if the encode thread was signaled to re-encode the cached desktop texture.
    pub fn republish_last(&self, mut meta: CapturedSlotMeta) -> bool {
        let mut inner = self.inner.lock().unwrap();
        if inner.shutdown {
            return false;
        }
        let Some(idx) = inner.last_valid_slot else {
            return false;
        };
        match inner.slots[idx].state {
            SlotState::Free => {
                inner.pending_republish = None;
                let seq = inner.next_seq;
                inner.next_seq += 1;
                meta.ring_seq = seq;
                inner.slots[idx].state = SlotState::LatestReady;
                inner.slots[idx].seq = seq;
                inner.slots[idx].meta = Some(meta.clone());
                inner.latest_slot = Some(idx);
                inner.last_valid_meta = Some(meta);
                inner.stats.frames_produced += 1;
                self.ready_cv.notify_one();
                true
            }
            SlotState::LatestReady => {
                // Already queued; merge force_idr & latest cursor/metadata!
                if let Some(ref mut existing) = inner.slots[idx].meta {
                    existing.force_idr |= meta.force_idr;
                    existing.extra_flags = meta.extra_flags;
                    existing.cursor_baked_needed = meta.cursor_baked_needed;
                    existing.cursor_patch = meta.cursor_patch;
                    inner.last_valid_meta = Some(existing.clone());
                }
                true
            }
            SlotState::Filling | SlotState::InUseByEncoder => {
                // Defer into `pending_republish` so `ConsumedVramSlot::drop` immediately wakes
                // the encode thread with `force_idr` preserved (zero dropped/delayed IDRs!).
                match inner.pending_republish.as_mut() {
                    Some(existing) => {
                        existing.force_idr |= meta.force_idr;
                        existing.extra_flags = meta.extra_flags;
                        existing.cursor_baked_needed = meta.cursor_baked_needed;
                        existing.cursor_patch = meta.cursor_patch;
                        existing.capture_started = meta.capture_started;
                        existing.cap_delta_10us = meta.cap_delta_10us;
                    }
                    None => inner.pending_republish = Some(meta),
                }
                true
            }
        }
    }

    /// Producer (Capture Thread): acquires a free (or stale unconsumed) VRAM slot, executes a
    /// `<0.3ms` D3D11 `CopyResource` + `Flush`, and notifies the Encode consumer thread!
    /// Never blocks waiting for the encoder (latest-frame-wins on backpressure).
    pub fn publish_bgra_texture(
        &self,
        src_tex: &ID3D11Texture2D,
        mut meta: CapturedSlotMeta,
    ) -> Result<u64> {
        // 1. Pick a Free slot (never touching a slot marked `InUseByEncoder`!)
        let (slot_idx, dst_tex) = {
            let mut inner = self.inner.lock().unwrap();
            if inner.shutdown {
                return Err(anyhow!("VramInputRing is shut down"));
            }
            let free_idx = inner
                .find_free_slot()
                .ok_or_else(|| anyhow!("all 4 VramInputRing slots unexpectedly locked"))?;
            if inner.slots[free_idx].state == SlotState::LatestReady {
                if let Some(stolen_meta) = inner.slots[free_idx].meta.take() {
                    if stolen_meta.force_idr {
                        meta.force_idr = true;
                    }
                    meta.merge_dirty_rects_from(&stolen_meta);
                }
                inner.slots[free_idx].fence_val = 0;
                inner.stats.frames_superseded += 1;
                if inner.latest_slot == Some(free_idx) {
                    inner.latest_slot = None;
                }
            }
            if inner.last_valid_slot == Some(free_idx) {
                inner.last_valid_slot = None;
                inner.last_valid_meta = None;
                inner.last_valid_fence_val = 0;
            }
            inner.slots[free_idx].state = SlotState::Filling;
            (free_idx, inner.slots[free_idx].tex.clone())
        };

        // 2. Ultra-short D3D11 copy outside ring mutex (<0.3ms R12 redline!)
        let t_copy = Instant::now();
        let fence_val = unsafe {
            let mut desc = D3D11_TEXTURE2D_DESC::default();
            src_tex.GetDesc(&mut desc);
            if desc.Width != self.width || desc.Height != self.height {
                let mut inner = self.inner.lock().unwrap();
                inner.slots[slot_idx].state = SlotState::Free;
                return Err(anyhow!(
                    "VramInputRing dimension mismatch: got {}x{}, expected {}x{}",
                    desc.Width,
                    desc.Height,
                    self.width,
                    self.height
                ));
            }
            match desc.Format {
                DXGI_FORMAT_B8G8R8A8_UNORM
                | DXGI_FORMAT_B8G8R8A8_UNORM_SRGB
                | DXGI_FORMAT_B8G8R8X8_UNORM => {
                    self.context.CopyResource(&dst_tex, src_tex);
                    let fv = if !is_gpu_fence_disabled() {
                        if let Some((ref ctx4, ref fence)) = self.fence {
                            let val = self.next_fence_val.fetch_add(1, Ordering::Relaxed);
                            if ctx4.Signal(fence, val).is_ok() {
                                val
                            } else {
                                0
                            }
                        } else {
                            0
                        }
                    } else {
                        0
                    };
                    // Always submit CopyResource + Signal non-blockingly so cross-device/NVENC
                    // consumers immediately observe the freshly copied desktop slot.
                    self.context.Flush();
                    meta.hdr_tonemapped = false;
                    fv
                }
                _ => {
                    let mut inner = self.inner.lock().unwrap();
                    inner.slots[slot_idx].state = SlotState::Free;
                    return Err(anyhow!(
                        "VramInputRing direct copy requires BGRA8 (got {:?}); use publish_with_hdr_tonemap",
                        desc.Format
                    ));
                }
            }
        };
        let copy_us = t_copy.elapsed().as_micros() as u64;
        if meta.cap_delta_10us == 0 {
            let total_cap_us = meta.capture_started.elapsed().as_micros() as u64;
            meta.cap_delta_10us = ((total_cap_us + 5) / 10).min(u16::MAX as u64) as u16;
        }

        // 3. Publish as `LatestReady` and wake Encode consumer thread immediately
        let mut inner = self.inner.lock().unwrap();
        if inner.pending_republish.take().is_some_and(|p| p.force_idr) {
            meta.force_idr = true;
        }
        if let Some(prev_idx) = inner.latest_slot {
            if prev_idx != slot_idx && inner.slots[prev_idx].state == SlotState::LatestReady {
                if let Some(prev_meta) = inner.slots[prev_idx].meta.as_ref() {
                    if prev_meta.force_idr {
                        meta.force_idr = true;
                    }
                    meta.merge_dirty_rects_from(prev_meta);
                }
                inner.slots[prev_idx].state = SlotState::Free;
                inner.slots[prev_idx].fence_val = 0;
                inner.slots[prev_idx].meta = None;
                inner.stats.frames_superseded += 1;
            }
        }
        let seq = inner.next_seq;
        inner.next_seq += 1;
        meta.ring_seq = seq;
        inner.slots[slot_idx].state = SlotState::LatestReady;
        inner.slots[slot_idx].seq = seq;
        inner.slots[slot_idx].fence_val = fence_val;
        inner.slots[slot_idx].meta = Some(meta.clone());
        inner.latest_slot = Some(slot_idx);
        inner.last_valid_slot = Some(slot_idx);
        inner.last_valid_meta = Some(meta);
        inner.last_valid_fence_val = fence_val;
        inner.stats.frames_produced += 1;
        inner.stats.last_capture_copy_us = copy_us;
        inner.stats.max_capture_copy_us = inner.stats.max_capture_copy_us.max(copy_us);
        self.ready_cv.notify_one();
        Ok(copy_us)
    }

    /// Producer helper that handles BOTH standard BGRA8 AND HDR 10-bit/FP16 textures via `GpuConverter`'s
    /// VRAM Tone-Map shader before publishing into the 4-slot ring!
    pub fn publish_with_hdr_fallback(
        &self,
        src_tex: &ID3D11Texture2D,
        hdr_converter: &GpuConverter,
        sdr_white_nits: f32,
        mut meta: CapturedSlotMeta,
    ) -> Result<u64> {
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        unsafe { src_tex.GetDesc(&mut desc) };
        if matches!(
            desc.Format,
            DXGI_FORMAT_B8G8R8A8_UNORM
                | DXGI_FORMAT_B8G8R8A8_UNORM_SRGB
                | DXGI_FORMAT_B8G8R8X8_UNORM
        ) {
            return self.publish_bgra_texture(src_tex, meta);
        }
        let t0 = Instant::now();
        let did_hdr = hdr_converter.upload_desktop_texture_hdr_aware(src_tex, sdr_white_nits)?;
        meta.hdr_tonemapped = did_hdr;
        let _ = self.publish_bgra_texture(hdr_converter.clean_desktop_texture(), meta)?;
        let elapsed_us = t0.elapsed().as_micros() as u64;
        if did_hdr {
            self.inner.lock().unwrap().stats.hdr_frames_tonemapped += 1;
        }
        Ok(elapsed_us)
    }

    /// Consumer (Async Encode Thread): blocks on `Condvar` up to `timeout`, returning an exclusive
    /// `ConsumedVramSlot` lease (protected from producer overwrite until dropped).
    pub fn acquire_latest_for_encode(
        self: &Arc<Self>,
        timeout: Duration,
    ) -> Option<ConsumedVramSlot> {
        let mut inner = self.inner.lock().unwrap();
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(idx) = inner.latest_slot.take() {
                if inner.slots[idx].state == SlotState::LatestReady {
                    inner.slots[idx].state = SlotState::InUseByEncoder;
                    let tex = inner.slots[idx].tex.clone();
                    let fence_val = inner.slots[idx].fence_val;
                    let meta = inner.slots[idx].meta.take()?;
                    inner.stats.frames_consumed += 1;
                    return Some(ConsumedVramSlot {
                        ring: self.clone(),
                        slot_idx: idx,
                        tex,
                        fence: self.fence.as_ref().map(|(_, f)| f.clone()),
                        fence_val,
                        meta,
                    });
                }
            }
            if inner.shutdown {
                return None;
            }
            let now = Instant::now();
            if now >= deadline {
                return None;
            }
            let (guard, _) = self
                .ready_cv
                .wait_timeout(inner, deadline.saturating_duration_since(now))
                .unwrap();
            inner = guard;
        }
    }

    pub fn shutdown(&self) {
        let mut inner = self.inner.lock().unwrap();
        inner.shutdown = true;
        self.ready_cv.notify_all();
    }

    /// Secondary Rendition (`Low`) zero-capture-thread consumer (Invariant I1/I2):
    /// Copies the most recently published VRAM slot into `dst_tex` via one GPU `CopyResource`
    /// (`< 0.3ms`) + `Flush` while pinning `snapshot_readers` so capture cannot overwrite the
    /// slot mid-copy, and without disturbing `High`'s exclusive `direct_consumer` lease!
    pub fn snapshot_latest_to_texture(
        &self,
        dst_tex: &ID3D11Texture2D,
    ) -> SnapshotLatestOutcome {
        struct SnapshotReaderGuard<'a> {
            ring: &'a VramInputRing,
            slot_idx: usize,
        }
        impl Drop for SnapshotReaderGuard<'_> {
            fn drop(&mut self) {
                let mut inner = self.ring.inner.lock().unwrap();
                if let Some(slot) = inner.slots.get_mut(self.slot_idx) {
                    slot.snapshot_readers = slot.snapshot_readers.saturating_sub(1);
                }
            }
        }

        let (idx, src_tex, fence_val, meta) = {
            let mut inner = self.inner.lock().unwrap();
            if inner.shutdown {
                return SnapshotLatestOutcome::Shutdown;
            }
            let chosen = if let Some(idx) = inner.latest_slot {
                if inner.slots[idx].state != SlotState::Filling {
                    inner.slots[idx].meta.clone().map(|m| {
                        (
                            idx,
                            inner.slots[idx].tex.clone(),
                            inner.slots[idx].fence_val,
                            m,
                        )
                    })
                } else {
                    None
                }
            } else {
                None
            }
            .or_else(|| {
                let idx = inner.last_valid_slot?;
                if inner.slots[idx].state == SlotState::Filling {
                    return None;
                }
                let meta = inner.last_valid_meta.clone()?;
                let fv = inner.last_valid_fence_val;
                Some((idx, inner.slots[idx].tex.clone(), fv, meta))
            });

            let Some((idx, src_tex, fence_val, meta)) = chosen else {
                return SnapshotLatestOutcome::Empty;
            };
            inner.slots[idx].snapshot_readers =
                inner.slots[idx].snapshot_readers.saturating_add(1);
            (idx, src_tex, fence_val, meta)
        };

        let _pin_guard = SnapshotReaderGuard {
            ring: self,
            slot_idx: idx,
        };
        unsafe {
            if !is_gpu_fence_disabled() && fence_val > 0 {
                if let Some((ref ctx4, ref fence)) = self.fence {
                    let _ = ctx4.Wait(fence, fence_val);
                }
            }
            self.context.CopyResource(dst_tex, &src_tex);
            self.context.Flush();
        }
        SnapshotLatestOutcome::Copied(meta)
    }

    pub fn stats(&self) -> VramRingStats {
        self.inner.lock().unwrap().stats
    }

    pub fn device(&self) -> &ID3D11Device {
        &self.device
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gpu_convert::GpuConverter;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

    #[test]
    fn phase3a_r12_4slot_vram_ring_capture_lock_under_300us_and_zero_collision_2k() -> Result<()> {
        crate::mf_h264::ensure_mf_started()?;
        let gpu = GpuConverter::new_bt709(1920, 1080, 1920, 1080, None)?;
        let ring = VramInputRing::new(gpu.device(), 1920, 1080)?;
        assert_eq!(ring.slot_count(), 4);

        // Create 2 distinct source BGRA8 VRAM textures on the shared device
        let make_src = |val: u8| -> Result<ID3D11Texture2D> {
            let pixels = vec![val; 1920 * 1080 * 4];
            let td = D3D11_TEXTURE2D_DESC {
                Width: 1920,
                Height: 1080,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
                CPUAccessFlags: 0,
                MiscFlags: 0,
            };
            let init = D3D11_SUBRESOURCE_DATA {
                pSysMem: pixels.as_ptr().cast(),
                SysMemPitch: 1920 * 4,
                SysMemSlicePitch: 0,
            };
            let mut tex = None;
            unsafe { gpu.device().CreateTexture2D(&td, Some(&init), Some(&mut tex))? };
            Ok(tex.unwrap())
        };
        let src_a = make_src(0x40)?;
        let src_b = make_src(0xC0)?;

        // Spawn consumer encode thread running concurrently with producer capture thread!
        let consumer_ring = ring.clone();
        let consumed_count = Arc::new(AtomicU64::new(0));
        let c_cnt = consumed_count.clone();
        let stop = Arc::new(AtomicBool::new(false));
        let c_stop = stop.clone();
        let dev_for_consumer = gpu.device().clone();
        let consumer = std::thread::spawn(move || {
            let conv = GpuConverter::new_bt709(1920, 1080, 1920, 1080, Some(&dev_for_consumer))
                .expect("consumer GpuConverter");
            while !c_stop.load(Ordering::Relaxed) {
                if let Some(slot) = consumer_ring.acquire_latest_for_encode(Duration::from_millis(20)) {
                    let _nv12 = conv
                        .render_bgra_texture_to_nv12_surface(slot.texture(), None)
                        .expect("VRAM ring slot render");
                    c_cnt.fetch_add(1, Ordering::Relaxed);
                }
            }
        });

        // Warm up 5 frames, then measure 120 frames of 1080p capture-side CopyResource hold time!
        let mut copy_us_samples = Vec::with_capacity(120);
        for i in 0..125u32 {
            let src = if i % 2 == 0 { &src_a } else { &src_b };
            let us = ring.publish_bgra_texture(
                src,
                CapturedSlotMeta {
                    capture_started: Instant::now(),
                    cap_delta_10us: 50,
                    extra_flags: 0,
                    hdr_tonemapped: false,
                    cursor_baked_needed: false,
                    cursor_patch: None,
                    force_idr: i == 0,
                    ..Default::default()
                },
            )?;
            if i >= 5 {
                copy_us_samples.push(us);
            }
            std::thread::sleep(Duration::from_millis(2));
        }

        stop.store(true, Ordering::Relaxed);
        ring.shutdown();
        consumer.join().unwrap();

        copy_us_samples.sort_unstable();
        let p50_us = copy_us_samples[copy_us_samples.len() / 2];
        let p95_us = copy_us_samples[(copy_us_samples.len() * 95) / 100];
        let stats = ring.stats();
        eprintln!(
            "[PHASE 3A.3 4-SLOT VRAM RING 1080p] produced={} consumed={} superseded={} copy_p50={}us copy_p95={}us max={}us",
            stats.frames_produced,
            stats.frames_consumed,
            stats.frames_superseded,
            p50_us,
            p95_us,
            stats.max_capture_copy_us
        );
        assert!(stats.frames_consumed >= 40, "concurrent encode consumer must process frames in parallel");
        assert!(
            p50_us < 300,
            "R12 redline: capture CopyResource lock hold P50 must be < 300us (<0.3ms), got {p50_us}us"
        );
        Ok(())
    }

    #[test]
    fn republish_last_while_in_use_by_encoder_promotes_idr_immediately_on_drop() -> Result<()> {
        crate::mf_h264::ensure_mf_started()?;
        let gpu = GpuConverter::new_bt709(640, 360, 640, 360, None)?;
        let ring = VramInputRing::new(gpu.device(), 640, 360)?;
        let seed = vec![0x22u8; 640 * 360 * 4];
        ring.publish_bgra_cpu_seed(
            &seed,
            640 * 4,
            CapturedSlotMeta {
                capture_started: Instant::now(),
                cap_delta_10us: 10,
                extra_flags: 0,
                hdr_tonemapped: false,
                cursor_baked_needed: false,
                cursor_patch: None,
                force_idr: false,
                ..Default::default()
            },
        )?;

        // Encoder acquires the only published slot (`InUseByEncoder`)
        let in_flight = ring
            .acquire_latest_for_encode(Duration::from_millis(50))
            .expect("must acquire seeded slot");
        assert!(!in_flight.meta.force_idr);

        // Static-desktop IDR request arrives WHILE encoder still holds the slot!
        let queued = ring.republish_last(CapturedSlotMeta {
            capture_started: Instant::now(),
            cap_delta_10us: 5,
            extra_flags: 0,
            hdr_tonemapped: false,
            cursor_baked_needed: false,
            cursor_patch: None,
            force_idr: true,
            ..Default::default()
        });
        assert!(queued, "republish_last during InUseByEncoder must queue pending_republish");

        // Releasing the in-flight slot must immediately promote the pending IDR frame!
        drop(in_flight);
        let promoted = ring
            .acquire_latest_for_encode(Duration::from_millis(20))
            .expect("pending_republish must wake encoder immediately on slot drop");
        assert!(promoted.meta.force_idr, "promoted slot must preserve force_idr=true");
        Ok(())
    }

    #[test]
    fn b1_vram_ring_4slot_fence_signal_wait_and_live_kill_switch() -> Result<()> {
        crate::mf_h264::ensure_mf_started()?;
        struct EnvReset(Option<String>);
        impl Drop for EnvReset {
            fn drop(&mut self) {
                match &self.0 {
                    Some(v) => std::env::set_var("QLINK_DISABLE_GPU_FENCE", v),
                    None => std::env::remove_var("QLINK_DISABLE_GPU_FENCE"),
                }
            }
        }
        let _guard = EnvReset(std::env::var("QLINK_DISABLE_GPU_FENCE").ok());
        std::env::set_var("QLINK_DISABLE_GPU_FENCE", "0");
        assert!(!is_gpu_fence_disabled());

        let gpu = GpuConverter::new_bt709(1920, 1080, 1920, 1080, None)?;
        let ring = VramInputRing::new(gpu.device(), 1920, 1080)?;
        let make_src = |val: u8| -> Result<ID3D11Texture2D> {
            let pixels = vec![val; 1920 * 1080 * 4];
            let td = D3D11_TEXTURE2D_DESC {
                Width: 1920,
                Height: 1080,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
                CPUAccessFlags: 0,
                MiscFlags: 0,
            };
            let init = D3D11_SUBRESOURCE_DATA {
                pSysMem: pixels.as_ptr().cast(),
                SysMemPitch: 1920 * 4,
                SysMemSlicePitch: 0,
            };
            let mut tex = None;
            unsafe { gpu.device().CreateTexture2D(&td, Some(&init), Some(&mut tex))? };
            Ok(tex.unwrap())
        };
        let src = make_src(0x7F)?;
        let make_meta = || CapturedSlotMeta {
            capture_started: Instant::now(),
            cap_delta_10us: 10,
            extra_flags: 0,
            hdr_tonemapped: false,
            cursor_baked_needed: false,
            cursor_patch: None,
            force_idr: false,
            ..Default::default()
        };

        // 1. Fence 模式：先进行 2 帧预热发布/消费，随后采集 20 帧稳态 `CopyResource+Signal` 耗时
        //    校验 `fence_sync` 单调递增、GPU 端等待及 `p50 < 300us && p95 < 300us`
        let mut prev_fv = 0u64;
        for _ in 0..2 {
            let _ = ring.publish_bgra_texture(&src, make_meta())?;
            let slot = ring
                .acquire_latest_for_encode(Duration::from_millis(50))
                .expect("must acquire warmup slot in fence mode");
            let (f, fv) = slot
                .fence_sync()
                .expect("ID3D11Fence must be active during warmup when QLINK_DISABLE_GPU_FENCE=0");
            assert!(fv > prev_fv, "fence value must strictly increase ({fv} <= {prev_fv})");
            prev_fv = fv;
            gpu.wait_gpu_fence(f, fv);
            slot.wait_on_context(gpu.context());
            let _nv12 = gpu.render_bgra_texture_to_nv12_surface(slot.texture(), None)?;
            assert!(gpu.last_output_fence().is_some());
        }

        let mut copy_us_samples = Vec::with_capacity(20);
        for _ in 0..20 {
            let copy_us = ring.publish_bgra_texture(&src, make_meta())?;
            copy_us_samples.push(copy_us);
            let slot = ring
                .acquire_latest_for_encode(Duration::from_millis(50))
                .expect("must acquire slot in fence mode");
            let (f, fv) = slot
                .fence_sync()
                .expect("ID3D11Fence must be active when QLINK_DISABLE_GPU_FENCE=0");
            assert!(fv > prev_fv, "fence value must strictly increase ({fv} <= {prev_fv})");
            prev_fv = fv;
            gpu.wait_gpu_fence(f, fv);
            slot.wait_on_context(gpu.context());
            let _nv12 = gpu.render_bgra_texture_to_nv12_surface(slot.texture(), None)?;
            assert!(gpu.last_output_fence().is_some());
        }
        copy_us_samples.sort_unstable();
        let p50_us = copy_us_samples[copy_us_samples.len() / 2];
        let p95_us = copy_us_samples[((copy_us_samples.len() - 1) * 95) / 100];
        let max_us = *copy_us_samples.last().unwrap_or(&0);
        eprintln!(
            "[B1 VRAM RING FENCE 1080p] copy_p50={p50_us}us copy_p95={p95_us}us max={max_us}us"
        );
        assert!(
            p50_us < 300 && p95_us < 300,
            "CopyResource+Signal steady-state p50/p95 must be < 300us (p50={p50_us}us, p95={p95_us}us, max={max_us}us)"
        );

        // 2. 同进程实时切换为 `QLINK_DISABLE_GPU_FENCE=1` -> 退回 `Flush()`
        std::env::set_var("QLINK_DISABLE_GPU_FENCE", "1");
        assert!(is_gpu_fence_disabled());
        let _ = ring.publish_bgra_texture(&src, make_meta())?;
        let slot_fallback = ring
            .acquire_latest_for_encode(Duration::from_millis(50))
            .expect("must acquire slot in fallback Flush mode");
        assert!(
            slot_fallback.fence_sync().is_none(),
            "fence_sync must return None immediately after QLINK_DISABLE_GPU_FENCE=1"
        );
        let _nv12_fb = gpu.render_bgra_texture_to_nv12_surface(slot_fallback.texture(), None)?;
        assert!(gpu.last_output_fence().is_none());
        drop(slot_fallback);

        // 3. 同进程切回 `QLINK_DISABLE_GPU_FENCE=0` -> 恢复 `ID3D11Fence` 信号
        std::env::set_var("QLINK_DISABLE_GPU_FENCE", "0");
        assert!(!is_gpu_fence_disabled());
        let _ = ring.publish_bgra_texture(&src, make_meta())?;
        let slot_resumed = ring
            .acquire_latest_for_encode(Duration::from_millis(50))
            .expect("must acquire slot after restoring fence mode");
        let (_, fv_resumed) = slot_resumed
            .fence_sync()
            .expect("fence_sync must resume after QLINK_DISABLE_GPU_FENCE=0");
        assert!(fv_resumed > prev_fv);
        Ok(())
    }

    #[test]
    fn c4_snapshot_latest_survives_high_consume_and_reports_empty_and_shutdown() -> Result<()> {
        crate::mf_h264::ensure_mf_started()?;
        let gpu = GpuConverter::new_bt709(320, 180, 320, 180, None)?;
        let ring = VramInputRing::new(gpu.device(), 320, 180)?;

        let td = D3D11_TEXTURE2D_DESC {
            Width: 320,
            Height: 180,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        let mut dst_tex = None;
        unsafe { gpu.device().CreateTexture2D(&td, None, Some(&mut dst_tex))? };
        let dst_tex = dst_tex.unwrap();

        // 1. Before High publishes any frame, snapshot must return Empty (not Shutdown)
        assert!(matches!(
            ring.snapshot_latest_to_texture(&dst_tex),
            SnapshotLatestOutcome::Empty
        ));

        // 2. Publish frame -> High consumes it via acquire_latest_for_encode AND drops the lease
        let seed = vec![0x55u8; 320 * 180 * 4];
        let mut meta = CapturedSlotMeta {
            capture_started: Instant::now(),
            cap_delta_10us: 42,
            extra_flags: 0x03,
            ..Default::default()
        };
        meta.set_dirty_rects(&[DirtyRect::new(10, 10, 100, 80)], 320, 180);
        ring.publish_bgra_cpu_seed(&seed, 320 * 4, meta)?;

        let consumed = ring
            .acquire_latest_for_encode(Duration::from_millis(50))
            .expect("High must acquire published slot");
        // Snapshot while High still holds `InUseByEncoder` must STILL succeed!
        match ring.snapshot_latest_to_texture(&dst_tex) {
            SnapshotLatestOutcome::Copied(snap_meta) => {
                assert_eq!(snap_meta.cap_delta_10us, 42);
                assert_eq!(snap_meta.extra_flags, 0x03);
                assert!(snap_meta.ring_seq >= 1);
                assert_eq!(snap_meta.dirty_rects_slice().len(), 1);
            }
            other => panic!("expected Copied while High holds slot, got {other:?}"),
        }

        // Snapshot AFTER High drops ConsumedVramSlot must ALSO still succeed!
        drop(consumed);
        match ring.snapshot_latest_to_texture(&dst_tex) {
            SnapshotLatestOutcome::Copied(snap_meta) => {
                assert_eq!(snap_meta.cap_delta_10us, 42);
                assert!(snap_meta.ring_seq >= 1);
            }
            other => panic!("expected Copied after High dropped slot, got {other:?}"),
        }

        // Verify snapshot_readers returned to 0 cleanly
        {
            let inner = ring.inner.lock().unwrap();
            assert!(inner.slots.iter().all(|s| s.snapshot_readers == 0));
        }

        // 3. Shutdown must report Shutdown
        ring.shutdown();
        assert!(matches!(
            ring.snapshot_latest_to_texture(&dst_tex),
            SnapshotLatestOutcome::Shutdown
        ));
        Ok(())
    }
}
