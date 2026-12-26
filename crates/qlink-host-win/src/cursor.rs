//! Windows Frame Cursor Compositing & Anti-Sleep Execution State guard.

/// Prevents Windows from turning off the display or sleeping while a remote session is active.
pub struct DisplayAwakeGuard;

impl DisplayAwakeGuard {
    pub fn acquire() -> Self {
        #[cfg(windows)]
        unsafe {
            use windows::Win32::System::Power::*;
            SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED | ES_DISPLAY_REQUIRED);
        }
        Self
    }
}

impl Drop for DisplayAwakeGuard {
    fn drop(&mut self) {
        #[cfg(windows)]
        unsafe {
            use windows::Win32::System::Power::*;
            SetThreadExecutionState(ES_CONTINUOUS);
        }
    }
}

/// Applies legacy GDI AND-mask to an alpha-less color cursor, preserving XOR inverted pixels
/// (`AND != 0 && RGB != 0`) as high-contrast opaque pixels with a 1px dark outline on adjacent
/// transparent pixels so cursors never turn invisible over IDEs, CAD, or light/dark UIs.
fn apply_legacy_color_mask(bgra: &mut [u8], mask: &[u8], w: u32, h: u32) {
    let mut xor_flags = vec![false; (w as usize).saturating_mul(h as usize)];
    for (idx, (px, mp)) in bgra
        .chunks_exact_mut(4)
        .zip(mask.chunks_exact(4))
        .enumerate()
    {
        if mp[0] == 0 {
            px[3] = 255;
        } else if px[0] != 0 || px[1] != 0 || px[2] != 0 {
            // Legacy GDI XOR pixel: render bright crisp foreground so it stays visible everywhere.
            px[0] = 240;
            px[1] = 240;
            px[2] = 240;
            px[3] = 255;
            if idx < xor_flags.len() {
                xor_flags[idx] = true;
            }
        } else {
            px[3] = 0;
        }
    }
    add_dark_outline_around_xor(bgra, &xor_flags, w, h);
}

/// Adds a subtle 1px dark halo on transparent 4-neighbors of XOR pixels (e.g. white I-Beam caret)
/// so text cursors stay high-contrast on pure white documents as well as dark editors.
fn add_dark_outline_around_xor(bgra: &mut [u8], xor_flags: &[bool], w: u32, h: u32) {
    let wu = w as usize;
    let hu = h as usize;
    if wu == 0 || hu == 0 || xor_flags.len() < wu * hu || bgra.len() < wu * hu * 4 {
        return;
    }
    for y in 0..hu {
        for x in 0..wu {
            let idx = y * wu + x;
            if bgra[idx * 4 + 3] != 0 {
                continue;
            }
            let near_xor = (x > 0 && xor_flags[idx - 1])
                || (x + 1 < wu && xor_flags[idx + 1])
                || (y > 0 && xor_flags[idx - wu])
                || (y + 1 < hu && xor_flags[idx + wu]);
            if near_xor {
                bgra[idx * 4..idx * 4 + 4].copy_from_slice(&[24, 24, 24, 220]);
            }
        }
    }
}

fn bgra_has_visible_pixel(bgra: &[u8]) -> bool {
    bgra.chunks_exact(4).any(|p| p[3] > 0)
}

#[cfg(windows)]
unsafe fn extract_cursor_bgra(
    ii: &windows::Win32::UI::WindowsAndMessaging::ICONINFO,
) -> Option<(u32, u32, Vec<u8>)> {
    use windows::Win32::Graphics::Gdi::*;

    let dc = GetDC(None);
    if dc.is_invalid() {
        return None;
    }

    let out = if !ii.hbmColor.is_invalid() {
        let mut bm = BITMAP::default();
        if GetObjectW(
            ii.hbmColor,
            std::mem::size_of::<BITMAP>() as i32,
            Some(&mut bm as *mut _ as *mut _),
        ) == 0
        {
            ReleaseDC(None, dc);
            return None;
        }
        let w = bm.bmWidth.max(1) as u32;
        let h = bm.bmHeight.unsigned_abs().max(1);
        let mut bgra = vec![0u8; (w * h * 4) as usize];
        let mut bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w as i32,
                biHeight: -(h as i32),
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        if GetDIBits(
            dc,
            ii.hbmColor,
            0,
            h,
            Some(bgra.as_mut_ptr() as *mut _),
            &mut bmi,
            DIB_RGB_COLORS,
        ) == 0
        {
            ReleaseDC(None, dc);
            return None;
        }
        // Check if alpha channel is completely 0 (legacy color cursors use hbmMask for alpha)
        let has_alpha = bgra.chunks_exact(4).any(|p| p[3] != 0);
        if !has_alpha && !ii.hbmMask.is_invalid() {
            let mut mask = vec![0u8; (w * h * 4) as usize];
            if GetDIBits(
                dc,
                ii.hbmMask,
                0,
                h,
                Some(mask.as_mut_ptr() as *mut _),
                &mut bmi,
                DIB_RGB_COLORS,
            ) != 0
            {
                apply_legacy_color_mask(&mut bgra, &mask, w, h);
            }
        }
        if bgra_has_visible_pixel(&bgra) {
            Some((w, h, bgra))
        } else {
            None
        }
    } else if !ii.hbmMask.is_invalid() {
        // Monochrome cursor (e.g., I-Beam text caret / Crosshair):
        // hbmMask height is 2*H: top H rows = AND mask, bottom H rows = XOR mask
        let mut bm = BITMAP::default();
        if GetObjectW(
            ii.hbmMask,
            std::mem::size_of::<BITMAP>() as i32,
            Some(&mut bm as *mut _ as *mut _),
        ) == 0
        {
            ReleaseDC(None, dc);
            return None;
        }
        let w = bm.bmWidth.max(1) as u32;
        let full_h = bm.bmHeight.unsigned_abs();
        let h = (full_h / 2).max(1);
        let mut raw = vec![0u8; (w * full_h * 4) as usize];
        let mut bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w as i32,
                biHeight: -(full_h as i32),
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        if GetDIBits(
            dc,
            ii.hbmMask,
            0,
            full_h,
            Some(raw.as_mut_ptr() as *mut _),
            &mut bmi,
            DIB_RGB_COLORS,
        ) == 0
        {
            ReleaseDC(None, dc);
            return None;
        }
        let plane_bytes = (w * h * 4) as usize;
        let and_plane = &raw[..plane_bytes];
        let xor_plane = &raw[plane_bytes..plane_bytes * 2];
        let mut bgra = vec![0u8; plane_bytes];
        let mut xor_flags = vec![false; (w * h) as usize];
        for i in 0..(w * h) as usize {
            let p = i * 4;
            let and_white = and_plane[p] > 127;
            let xor_white = xor_plane[p] > 127;
            match (and_white, xor_white) {
                (false, false) => {
                    // Black opaque pixel
                    bgra[p..p + 4].copy_from_slice(&[0, 0, 0, 255]);
                }
                (false, true) => {
                    // White opaque pixel
                    bgra[p..p + 4].copy_from_slice(&[255, 255, 255, 255]);
                }
                (true, true) => {
                    // Inverted/XOR pixel (e.g. I-Beam text caret): render crisp light-gray/white
                    // plus 1px dark outline so text cursors stay visible on both dark & white UIs.
                    bgra[p..p + 4].copy_from_slice(&[240, 240, 240, 255]);
                    xor_flags[i] = true;
                }
                (true, false) => {
                    // Transparent
                    bgra[p..p + 4].copy_from_slice(&[0, 0, 0, 0]);
                }
            }
        }
        add_dark_outline_around_xor(&mut bgra, &xor_flags, w, h);
        if bgra_has_visible_pixel(&bgra) {
            Some((w, h, bgra))
        } else {
            None
        }
    } else {
        None
    };

    ReleaseDC(None, dc);
    out
}

#[cfg(windows)]
unsafe fn identify_standard_cursor_kind(hcursor: windows::Win32::UI::WindowsAndMessaging::HCURSOR) -> u64 {
    use qlink_proto::control::standard_cursor as sc;
    use windows::Win32::Graphics::Gdi::DeleteObject;
    use windows::Win32::UI::WindowsAndMessaging::{
        GetIconInfo, LoadCursorW, ICONINFO, IDC_APPSTARTING, IDC_ARROW, IDC_CROSS, IDC_HAND,
        IDC_IBEAM, IDC_NO, IDC_SIZEALL, IDC_SIZENESW, IDC_SIZENS, IDC_SIZENWSE, IDC_SIZEWE,
        IDC_WAIT,
    };
    let check = |id| LoadCursorW(None, id).map(|h| h == hcursor).unwrap_or(false);
    if check(IDC_IBEAM) {
        sc::IBEAM
    } else if check(IDC_HAND) {
        sc::HAND
    } else if check(IDC_WAIT) {
        sc::WAIT
    } else if check(IDC_CROSS) {
        sc::CROSS
    } else if check(IDC_SIZENS) {
        sc::SIZENS
    } else if check(IDC_SIZEWE) {
        sc::SIZEWE
    } else if check(IDC_SIZENWSE) {
        sc::SIZENWSE
    } else if check(IDC_SIZENESW) {
        sc::SIZENESW
    } else if check(IDC_SIZEALL) {
        sc::SIZEALL
    } else if check(IDC_NO) {
        sc::NO
    } else if check(IDC_APPSTARTING) {
        sc::APPSTARTING
    } else if check(IDC_ARROW) {
        sc::ARROW
    } else {
        // Custom app cursors (e.g., browser middle-click auto-scroll compass) typically have a centered hotspot.
        let mut info = ICONINFO::default();
        if GetIconInfo(hcursor, &mut info).is_ok() {
            let centered = info.xHotspot >= 8 && info.yHotspot >= 8;
            if !info.hbmMask.is_invalid() {
                let _ = DeleteObject(info.hbmMask);
            }
            if !info.hbmColor.is_invalid() {
                let _ = DeleteObject(info.hbmColor);
            }
            if centered {
                return sc::CUSTOM;
            }
        }
        sc::ARROW
    }
}

/// Real-time Windows hardware cursor compositor burned directly onto captured BGRA frames.
/// Guarantees the real Windows cursor (arrow, I-beam, hand, resize, etc.) is 100% visible on
/// every Viewer (iOS, Android, Desktop) in BOTH control mode and view-only mode!
#[cfg(windows)]
#[derive(Default)]
pub struct FrameCursorOverlay {
    cached_handle: isize,
    cached_kind: u64,
    cached_w: u32,
    cached_h: u32,
    cached_hot_x: i32,
    cached_hot_y: i32,
    cached_bgra: Vec<u8>,
    cached_bgra_arc: Option<std::sync::Arc<[u8]>>,
    last_x: i32,
    last_y: i32,
    last_visible: bool,
    cur_x: i32,
    cur_y: i32,
    cur_visible: bool,
    has_seen_visible_cursor: bool,
    deliberately_hidden: bool,
    hidden_since: Option<std::time::Instant>,
    pending_shape: Option<qlink_proto::control::CursorShape>,
}

/// Small saved rectangle (~4 KB) underneath the cursor so we can composite in-place
/// and restore without copying a 14.75 MB full 1440p frame every tick!
#[cfg(windows)]
pub struct SavedCursorPatch {
    x0: usize,
    y0: usize,
    w: usize,
    h: usize,
    pixels: Vec<u8>,
}

#[cfg(windows)]
impl FrameCursorOverlay {
    /// Returns the live cursor bitmap (`Arc<[u8]>` zero-copy) & monitor-local coordinates for VRAM compositing.
    pub fn current_cursor_for_monitor(
        &self,
        origin_left: i32,
        origin_top: i32,
    ) -> Option<(i32, i32, u32, u32, std::sync::Arc<[u8]>)> {
        if !self.cur_visible || self.cached_w == 0 || self.cached_h == 0 {
            return None;
        }
        let arc = self.cached_bgra_arc.as_ref()?;
        let draw_x = (self.cur_x - origin_left) - self.cached_hot_x;
        let draw_y = (self.cur_y - origin_top) - self.cached_hot_y;
        Some((draw_x, draw_y, self.cached_w, self.cached_h, std::sync::Arc::clone(arc)))
    }

    /// Saves the tiny background rectangle under the cursor, alpha-blends the live cursor in-place,
    /// and returns a `SavedCursorPatch` to restore right after H.264 encode (3,600x less memory bandwidth!).
    pub fn composite_with_patch(
        &self,
        dst: &mut [u8],
        width: u32,
        height: u32,
        stride: usize,
        origin_left: i32,
        origin_top: i32,
    ) -> Option<SavedCursorPatch> {
        if !self.cur_visible || self.cached_bgra.is_empty() || self.cached_w == 0 || self.cached_h == 0 {
            return None;
        }
        let origin_x = (self.cur_x - origin_left) - self.cached_hot_x;
        let origin_y = (self.cur_y - origin_top) - self.cached_hot_y;
        let fw = width as i32;
        let fh = height as i32;

        let rx0 = origin_x.max(0).min(fw) as usize;
        let ry0 = origin_y.max(0).min(fh) as usize;
        let rx1 = (origin_x + self.cached_w as i32).max(0).min(fw) as usize;
        let ry1 = (origin_y + self.cached_h as i32).max(0).min(fh) as usize;
        if rx1 <= rx0 || ry1 <= ry0 {
            return None;
        }
        let pw = rx1 - rx0;
        let ph = ry1 - ry0;
        let mut saved = Vec::with_capacity(pw * ph * 4);
        for y in ry0..ry1 {
            let start = y * stride + rx0 * 4;
            let end = start + pw * 4;
            if end <= dst.len() {
                saved.extend_from_slice(&dst[start..end]);
            }
        }
        self.composite_onto(dst, width, height, stride, origin_left, origin_top);
        Some(SavedCursorPatch {
            x0: rx0,
            y0: ry0,
            w: pw,
            h: ph,
            pixels: saved,
        })
    }

    /// Restores the tiny saved rectangle back into `dst` after H.264 encoding completes.
    pub fn restore_patch(patch: SavedCursorPatch, dst: &mut [u8], stride: usize) {
        let row_bytes = patch.w * 4;
        if patch.pixels.len() < row_bytes * patch.h {
            return;
        }
        for row in 0..patch.h {
            let dst_start = (patch.y0 + row) * stride + patch.x0 * 4;
            let dst_end = dst_start + row_bytes;
            let src_start = row * row_bytes;
            if dst_end <= dst.len() {
                dst[dst_start..dst_end].copy_from_slice(&patch.pixels[src_start..src_start + row_bytes]);
            }
        }
    }

    /// Polls the live Windows cursor position & shape without headless fallback; returns `true` if changed.
    #[allow(dead_code)]
    pub fn poll(&mut self) -> bool {
        self.poll_with_fallback(false)
    }

    /// Polls the live Windows cursor position & shape; when `fallback_allowed` is true and Windows
    /// has never reported a visible cursor (`CURSOR_SHOWING == 0` with invalid `hCursor`, e.g.
    /// headless / Solo VDD session), renders a standard arrow cursor at `ptScreenPos` while still
    /// honoring deliberate game cursor hiding once a genuine cursor transitions to hidden.
    pub fn poll_with_fallback(&mut self, fallback_allowed: bool) -> bool {
        use windows::Win32::Graphics::Gdi::DeleteObject;
        use windows::Win32::UI::WindowsAndMessaging::{
            GetCursorInfo, GetIconInfo, LoadCursorW, CURSORINFO, CURSOR_SHOWING, ICONINFO,
            IDC_ARROW,
        };

        unsafe {
            let mut ci = CURSORINFO {
                cbSize: std::mem::size_of::<CURSORINFO>() as u32,
                ..Default::default()
            };
            if GetCursorInfo(&mut ci).is_err() {
                return false;
            }
            let cursor_showing = (ci.flags.0 & CURSOR_SHOWING.0) != 0;
            let hcursor_valid = !ci.hCursor.is_invalid();
            let raw_handle = ci.hCursor.0 as isize;
            let hcursor = ci.hCursor;
            self.apply_poll_sample_at(
                cursor_showing,
                hcursor_valid,
                raw_handle,
                ci.ptScreenPos.x,
                ci.ptScreenPos.y,
                fallback_allowed,
                std::time::Instant::now(),
                std::time::Duration::from_millis(200),
                || {
                    let kind = identify_standard_cursor_kind(hcursor);
                    let mut ii = ICONINFO::default();
                    if GetIconInfo(hcursor, &mut ii).is_ok() {
                        let extracted = extract_cursor_bgra(&ii);
                        if !ii.hbmColor.is_invalid() {
                            let _ = DeleteObject(ii.hbmColor);
                        }
                        if !ii.hbmMask.is_invalid() {
                            let _ = DeleteObject(ii.hbmMask);
                        }
                        if let Some((w, h, bgra)) = extracted {
                            return Some((kind, w, h, ii.xHotspot as i32, ii.yHotspot as i32, bgra));
                        }
                    }
                    None
                },
                || {
                    if let Ok(arrow) = LoadCursorW(None, IDC_ARROW) {
                        let mut ii = ICONINFO::default();
                        if GetIconInfo(arrow, &mut ii).is_ok() {
                            let extracted = extract_cursor_bgra(&ii);
                            if !ii.hbmColor.is_invalid() {
                                let _ = DeleteObject(ii.hbmColor);
                            }
                            if !ii.hbmMask.is_invalid() {
                                let _ = DeleteObject(ii.hbmMask);
                            }
                            if let Some((w, h, bgra)) = extracted {
                                return (w, h, ii.xHotspot as i32, ii.yHotspot as i32, bgra);
                            }
                        }
                    }
                    Self::synthesize_fallback_arrow_bgra()
                },
            )
        }
    }

    #[allow(dead_code)]
    fn apply_poll_sample(
        &mut self,
        cursor_showing: bool,
        hcursor_valid: bool,
        raw_handle: isize,
        x: i32,
        y: i32,
        fallback_allowed: bool,
        load_genuine: impl FnOnce() -> Option<(u64, u32, u32, i32, i32, Vec<u8>)>,
        load_fallback: impl FnOnce() -> (u32, u32, i32, i32, Vec<u8>),
    ) -> bool {
        self.apply_poll_sample_at(
            cursor_showing,
            hcursor_valid,
            raw_handle,
            x,
            y,
            fallback_allowed,
            std::time::Instant::now(),
            std::time::Duration::ZERO,
            load_genuine,
            load_fallback,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn apply_poll_sample_at(
        &mut self,
        cursor_showing: bool,
        hcursor_valid: bool,
        raw_handle: isize,
        x: i32,
        y: i32,
        fallback_allowed: bool,
        now: std::time::Instant,
        hide_debounce: std::time::Duration,
        load_genuine: impl FnOnce() -> Option<(u64, u32, u32, i32, i32, Vec<u8>)>,
        load_fallback: impl FnOnce() -> (u32, u32, i32, i32, Vec<u8>),
    ) -> bool {
        let genuine_visible = cursor_showing && hcursor_valid;
        self.cur_x = x;
        self.cur_y = y;

        let mut changed = self.cur_x != self.last_x || self.cur_y != self.last_y;
        if genuine_visible {
            self.has_seen_visible_cursor = true;
            self.deliberately_hidden = false;
            self.hidden_since = None;
            self.cur_visible = true;
            let vis_changed = self.cur_visible != self.last_visible;
            if raw_handle != self.cached_handle || self.cached_w == 0 || self.cached_bgra.is_empty()
            {
                if let Some((kind, w, h, hx, hy, bgra)) = load_genuine() {
                    self.cached_handle = raw_handle;
                    self.cached_kind = kind;
                    self.cached_w = w;
                    self.cached_h = h;
                    self.cached_hot_x = hx;
                    self.cached_hot_y = hy;
                    self.cached_bgra_arc = Some(std::sync::Arc::from(bgra.as_slice()));
                    self.cached_bgra = bgra;
                    self.pending_shape = Some(qlink_proto::control::CursorShape {
                        shape_id: kind,
                        width: w,
                        height: h,
                        hot_x: hx,
                        hot_y: hy,
                        visible: true,
                        rgba_or_png: self.cached_bgra.clone(),
                    });
                    changed = true;
                }
            } else if vis_changed {
                self.pending_shape = Some(qlink_proto::control::CursorShape {
                    shape_id: self.cached_kind,
                    width: self.cached_w,
                    height: self.cached_h,
                    hot_x: self.cached_hot_x,
                    hot_y: self.cached_hot_y,
                    visible: true,
                    rgba_or_png: self.cached_bgra.clone(),
                });
            }
        } else {
            if self.has_seen_visible_cursor && !cursor_showing {
                let first_hidden = *self.hidden_since.get_or_insert(now);
                if now.saturating_duration_since(first_hidden) < hide_debounce
                    && self.last_visible
                    && !self.cached_bgra.is_empty()
                {
                    // Debounce transient OS pointer vanish flickers (e.g. typing vanish / UWP hover)
                    self.cur_visible = true;
                    self.last_x = self.cur_x;
                    self.last_y = self.cur_y;
                    return changed;
                }
                self.deliberately_hidden = true;
            } else {
                self.hidden_since = None;
            }
            let use_fallback =
                fallback_allowed && !self.deliberately_hidden && !cursor_showing && !hcursor_valid;
            if use_fallback {
                self.cur_visible = true;
                if self.cached_handle != -1 || self.cached_w == 0 || self.cached_bgra.is_empty() {
                    let (w, h, hx, hy, bgra) = load_fallback();
                    self.cached_handle = -1;
                    self.cached_kind = qlink_proto::control::standard_cursor::ARROW;
                    self.cached_w = w;
                    self.cached_h = h;
                    self.cached_hot_x = hx;
                    self.cached_hot_y = hy;
                    self.cached_bgra_arc = Some(std::sync::Arc::from(bgra.as_slice()));
                    self.cached_bgra = bgra;
                    self.pending_shape = Some(qlink_proto::control::CursorShape {
                        shape_id: qlink_proto::control::standard_cursor::ARROW,
                        width: w,
                        height: h,
                        hot_x: hx,
                        hot_y: hy,
                        visible: true,
                        rgba_or_png: self.cached_bgra.clone(),
                    });
                    changed = true;
                } else if !self.last_visible {
                    self.pending_shape = Some(qlink_proto::control::CursorShape {
                        shape_id: self.cached_kind,
                        width: self.cached_w,
                        height: self.cached_h,
                        hot_x: self.cached_hot_x,
                        hot_y: self.cached_hot_y,
                        visible: true,
                        rgba_or_png: self.cached_bgra.clone(),
                    });
                    changed = true;
                }
            } else {
                self.cur_visible = false;
                if self.cur_visible != self.last_visible {
                    self.pending_shape = Some(qlink_proto::control::CursorShape {
                        shape_id: self.cached_kind,
                        width: self.cached_w,
                        height: self.cached_h,
                        hot_x: self.cached_hot_x,
                        hot_y: self.cached_hot_y,
                        visible: false,
                        rgba_or_png: Vec::new(),
                    });
                }
            }
        }

        if self.cur_visible != self.last_visible {
            changed = true;
        }
        self.last_visible = self.cur_visible;
        self.last_x = self.cur_x;
        self.last_y = self.cur_y;
        changed
    }

    fn synthesize_fallback_arrow_bgra() -> (u32, u32, i32, i32, Vec<u8>) {
        // Deterministic 16x22 crisp white arrow with 1px black border (hotspot at tip 0,0).
        const ROWS: [&str; 22] = [
            "X...............",
            "XX..............",
            "XWX.............",
            "XWWX............",
            "XWWWX...........",
            "XWWWWX..........",
            "XWWWWWX.........",
            "XWWWWWWX........",
            "XWWWWWWWX.......",
            "XWWWWWWWWX......",
            "XWWWWWWWWWX.....",
            "XWWWWWWWWWWX....",
            "XWWWWWWXXXXX....",
            "XWWWXWWX........",
            "XWWX.XWWX.......",
            "XWX..XWWX.......",
            "XX....XWWX......",
            "X.....XWWX......",
            ".......XWWX.....",
            ".......XWWX.....",
            "........XX......",
            "................",
        ];
        let w = 16u32;
        let h = ROWS.len() as u32;
        let mut bgra = vec![0u8; (w * h * 4) as usize];
        for (y, row) in ROWS.iter().enumerate() {
            for (x, b) in row.bytes().enumerate() {
                let idx = (y * w as usize + x) * 4;
                match b {
                    b'X' => bgra[idx..idx + 4].copy_from_slice(&[0, 0, 0, 255]),
                    b'W' => bgra[idx..idx + 4].copy_from_slice(&[255, 255, 255, 255]),
                    _ => {}
                }
            }
        }
        (w, h, 0, 0, bgra)
    }

    pub fn take_shape_update(&mut self) -> Option<qlink_proto::control::CursorShape> {
        self.pending_shape.take()
    }

    /// Returns true if the current cursor shape is eligible for native Win32 hardware cursor
    /// passthrough on Viewer (R7: bounded to <= 64x64 so giant/custom game cursors smoothly
    /// fall back to VRAM baking!).
    pub fn cursor_eligible_for_hw_passthrough(&self) -> bool {
        if !self.cur_visible {
            return true;
        }
        self.cached_w > 0
            && self.cached_h > 0
            && self.cached_w <= 64
            && self.cached_h <= 64
            && !self.cached_bgra.is_empty()
    }

    /// Forces the current cursor shape to be re-emitted on the next `take_shape_update()`
    /// (used right after Viewer v2 `Hello` negotiates `hw_cursor_passthrough`).
    pub fn force_resend_shape(&mut self) {
        if self.cached_w > 0 && self.cached_h > 0 {
            self.pending_shape = Some(qlink_proto::control::CursorShape {
                shape_id: self.cached_kind,
                width: self.cached_w,
                height: self.cached_h,
                hot_x: self.cached_hot_x,
                hot_y: self.cached_hot_y,
                visible: self.cur_visible,
                rgba_or_png: self.cached_bgra.clone(),
            });
        }
    }

    /// Alpha-blends the cached Windows cursor onto `dst` (BGRA, `width x height`, `stride` bytes/row).
    pub fn composite_onto(
        &self,
        dst: &mut [u8],
        width: u32,
        height: u32,
        stride: usize,
        origin_left: i32,
        origin_top: i32,
    ) {
        if !self.cur_visible || self.cached_bgra.is_empty() || self.cached_w == 0 || self.cached_h == 0 {
            return;
        }
        let origin_x = (self.cur_x - origin_left) - self.cached_hot_x;
        let origin_y = (self.cur_y - origin_top) - self.cached_hot_y;
        let fw = width as i32;
        let fh = height as i32;
        let cw = self.cached_w as usize;

        for cy in 0..self.cached_h as i32 {
            let dy = origin_y + cy;
            if dy < 0 || dy >= fh {
                continue;
            }
            let dst_row = (dy as usize) * stride;
            let src_row = (cy as usize) * cw * 4;
            for cx in 0..self.cached_w as i32 {
                let dx = origin_x + cx;
                if dx < 0 || dx >= fw {
                    continue;
                }
                let sp = src_row + (cx as usize) * 4;
                let a = self.cached_bgra[sp + 3] as u32;
                if a == 0 {
                    continue;
                }
                let dp = dst_row + (dx as usize) * 4;
                if dp + 3 >= dst.len() {
                    continue;
                }
                if a == 255 {
                    dst[dp] = self.cached_bgra[sp];
                    dst[dp + 1] = self.cached_bgra[sp + 1];
                    dst[dp + 2] = self.cached_bgra[sp + 2];
                    dst[dp + 3] = 255;
                } else {
                    let inv = 255 - a;
                    dst[dp] = ((self.cached_bgra[sp] as u32 * a + dst[dp] as u32 * inv) / 255) as u8;
                    dst[dp + 1] = ((self.cached_bgra[sp + 1] as u32 * a + dst[dp + 1] as u32 * inv) / 255) as u8;
                    dst[dp + 2] = ((self.cached_bgra[sp + 2] as u32 * a + dst[dp + 2] as u32 * inv) / 255) as u8;
                    dst[dp + 3] = 255;
                }
            }
        }
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::FrameCursorOverlay;

    #[test]
    fn headless_fallback_arrow_activates_only_before_deliberate_hide() {
        let mut ov = FrameCursorOverlay::default();
        let genuine = || Some((qlink_proto::control::standard_cursor::IBEAM, 4, 4, 1, 1, vec![255; 64]));
        let fallback = FrameCursorOverlay::synthesize_fallback_arrow_bgra;

        // 1. Headless / Solo VDD: Windows never reported CURSOR_SHOWING, hCursor invalid -> fallback arrow renders
        assert!(ov.apply_poll_sample(false, false, 0, 120, 240, true, genuine, fallback));
        assert!(ov.current_cursor_for_monitor(0, 0).is_some());
        let shape = ov.take_shape_update().expect("fallback arrow shape emitted");
        assert!(shape.visible && shape.width == 16 && shape.height == 22);

        // 2. When fallback_allowed is false (e.g. Controller local cursor), fallback hides cleanly
        assert!(ov.apply_poll_sample(false, false, 0, 120, 240, false, genuine, fallback));
        assert!(ov.current_cursor_for_monitor(0, 0).is_none());

        // 3. Genuine OS cursor becomes visible -> latches has_seen_visible_cursor
        assert!(ov.apply_poll_sample(true, true, 0x1234, 200, 300, true, genuine, fallback));
        assert!(ov.current_cursor_for_monitor(0, 0).is_some());

        // 4. Game deliberately hides cursor (CURSOR_SHOWING == 0) -> MUST NOT synthesize fallback arrow!
        assert!(ov.apply_poll_sample(false, false, 0, 200, 300, true, genuine, fallback));
        assert!(ov.current_cursor_for_monitor(0, 0).is_none());

        // 5. Genuine cursor returns -> clears deliberately_hidden
        assert!(ov.apply_poll_sample(true, true, 0x1234, 210, 310, true, genuine, fallback));
        assert!(ov.current_cursor_for_monitor(0, 0).is_some());
    }

    #[test]
    fn legacy_xor_color_cursor_and_transient_hide_debounce_stay_visible() {
        let mut bgra = vec![0u8; 3 * 3 * 4];
        let mut mask = vec![255u8; 3 * 3 * 4]; // AND=1 everywhere
        // Center pixel (1,1) is legacy XOR white (AND=1, RGB!=0)
        let c = (1 * 3 + 1) * 4;
        bgra[c..c + 3].copy_from_slice(&[255, 255, 255]);
        mask[c] = 255;
        super::apply_legacy_color_mask(&mut bgra, &mask, 3, 3);
        assert_eq!(bgra[c + 3], 255, "XOR pixel must remain opaque");
        // Neighbor (1,0) gets 1px dark outline
        assert_eq!(bgra[4 + 3], 220, "XOR neighbor must get dark outline");
        assert!(super::bgra_has_visible_pixel(&bgra));

        let mut ov = FrameCursorOverlay::default();
        let genuine = || Some((qlink_proto::control::standard_cursor::IBEAM, 4, 4, 1, 1, vec![255; 64]));
        let fallback = FrameCursorOverlay::synthesize_fallback_arrow_bgra;
        let t0 = std::time::Instant::now();
        let db = std::time::Duration::from_millis(200);
        assert!(ov.apply_poll_sample_at(true, true, 0x99, 100, 100, true, t0, db, genuine, fallback));
        let _ = ov.take_shape_update();
        // Transient hide at +80ms must NOT emit visible=false
        ov.apply_poll_sample_at(false, false, 0, 100, 100, true, t0 + std::time::Duration::from_millis(80), db, genuine, fallback);
        assert!(ov.current_cursor_for_monitor(0, 0).is_some());
        assert!(ov.take_shape_update().is_none());
        // Sustained hide at +290ms (>= 200ms after first hide) DOES emit visible=false
        assert!(ov.apply_poll_sample_at(false, false, 0, 100, 100, true, t0 + std::time::Duration::from_millis(290), db, genuine, fallback));
        assert!(ov.current_cursor_for_monitor(0, 0).is_none());
        let sh = ov.take_shape_update().expect("sustained hide must broadcast");
        assert!(!sh.visible);
    }
}
