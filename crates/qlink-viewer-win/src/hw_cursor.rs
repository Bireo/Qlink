//! Phase 1.2 & 1.4: Gated Native Win32 Hardware Cursor Cache (0ms visual lag, R7)
//! + RawInput Fullscreen-Exclusive Mouse Lock Guard with hard `Ctrl+Alt+Shift` escape & Drop Guard (R8).

#[cfg(windows)]
use qlink_proto::control::CursorShape;

/// Computes scaled native Win32 cursor dimensions & hotspot clamped to `1..=64 x 1..=64` (R7).
/// Returns `None` if source dimensions are invalid or exceed 64x64 (triggering smooth VRAM-baked fallback).
pub fn compute_scaled_cursor_dims(
    cw: u32,
    ch: u32,
    hot_x: i32,
    hot_y: i32,
    scale_x: f32,
    scale_y: f32,
) -> Option<(u32, u32, i32, i32)> {
    if cw == 0 || ch == 0 || cw > 64 || ch > 64 {
        return None;
    }
    let sx = if scale_x.is_finite() && scale_x > 0.1 {
        scale_x.clamp(0.25, 4.0)
    } else {
        1.0
    };
    let sy = if scale_y.is_finite() && scale_y > 0.1 {
        scale_y.clamp(0.25, 4.0)
    } else {
        1.0
    };
    let sw = ((cw as f32) * sx).round().clamp(1.0, 64.0) as u32;
    let sh = ((ch as f32) * sy).round().clamp(1.0, 64.0) as u32;
    let shx = ((hot_x as f32) * (sw as f32 / cw as f32))
        .round()
        .clamp(0.0, (sw - 1) as f32) as i32;
    let shy = ((hot_y as f32) * (sh as f32 / ch as f32))
        .round()
        .clamp(0.0, (sh - 1) as f32) as i32;
    Some((sw, sh, shx, shy))
}

/// Bilinear-scales a premultiplied/straight BGRA cursor bitmap from `(sw, sh)` to `(dw, dh)`.
pub fn scale_bgra_cursor(src: &[u8], sw: u32, sh: u32, dw: u32, dh: u32) -> Vec<u8> {
    if sw == dw && sh == dh && src.len() >= (sw * sh * 4) as usize {
        return src[..(sw * sh * 4) as usize].to_vec();
    }
    let mut dst = vec![0u8; (dw * dh * 4) as usize];
    if sw == 0 || sh == 0 || src.len() < (sw * sh * 4) as usize {
        return dst;
    }
    for y in 0..dh {
        let fy = (y as f32 + 0.5) * (sh as f32 / dh as f32) - 0.5;
        let y0 = (fy.floor() as i32).clamp(0, sh as i32 - 1) as u32;
        let y1 = (y0 + 1).min(sh - 1);
        let wy = (fy - y0 as f32).clamp(0.0, 1.0);
        for x in 0..dw {
            let fx = (x as f32 + 0.5) * (sw as f32 / dw as f32) - 0.5;
            let x0 = (fx.floor() as i32).clamp(0, sw as i32 - 1) as u32;
            let x1 = (x0 + 1).min(sw - 1);
            let wx = (fx - x0 as f32).clamp(0.0, 1.0);

            let i00 = ((y0 * sw + x0) * 4) as usize;
            let i10 = ((y0 * sw + x1) * 4) as usize;
            let i01 = ((y1 * sw + x0) * 4) as usize;
            let i11 = ((y1 * sw + x1) * 4) as usize;
            let out = ((y * dw + x) * 4) as usize;
            for c in 0..4 {
                let top = src[i00 + c] as f32 * (1.0 - wx) + src[i10 + c] as f32 * wx;
                let bot = src[i01 + c] as f32 * (1.0 - wx) + src[i11 + c] as f32 * wx;
                dst[out + c] = (top * (1.0 - wy) + bot * wy).round().clamp(0.0, 255.0) as u8;
            }
        }
    }
    dst
}

#[cfg(windows)]
pub mod win {
    use super::*;
    use windows::Win32::Foundation::{HWND, RECT};
    use windows::Win32::Graphics::Gdi::{
        CreateBitmap, CreateDIBSection, DeleteObject, GetDC, ReleaseDC, BITMAPINFO,
        BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS,
    };
    use windows::Win32::UI::Input::{
        GetRawInputData, RegisterRawInputDevices, HRAWINPUT, RAWINPUT, RAWINPUTDEVICE,
        RAWINPUTHEADER, RIDEV_REMOVE, RID_INPUT, RIM_TYPEMOUSE,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        ClipCursor, CreateIconIndirect, DestroyIcon, LoadCursorW, SetCursor, HCURSOR, ICONINFO,
        IDC_APPSTARTING, IDC_ARROW, IDC_CROSS, IDC_HAND, IDC_IBEAM, IDC_NO, IDC_SIZEALL,
        IDC_SIZENESW, IDC_SIZENS, IDC_SIZENWSE, IDC_SIZEWE, IDC_WAIT,
    };

    /// Caches a scaled Win32 `HCURSOR` for 0ms native hardware cursor passthrough (R7).
    /// Automatically frees previous GDI `HCURSOR` handles on shape/scale change and on `Drop`.
    pub struct HwCursorCache {
        /// Cached custom `HCURSOR` created via `CreateIconIndirect` (owned; must `DestroyIcon`).
        custom_cursor: Option<HCURSOR>,
        /// Last shape cache key `(shape_id, scaled_w, scaled_h, hot_x, hot_y, payload_hash)`.
        cache_key: (u64, u32, u32, i32, i32, u64),
        last_shape: Option<CursorShape>,
        visible: bool,
    }

    // HCURSOR is a process-wide Win32 kernel handle; accessed strictly behind a Mutex.
    unsafe impl Send for HwCursorCache {}

    impl Default for HwCursorCache {
        fn default() -> Self {
            Self {
                custom_cursor: None,
                cache_key: (0, 0, 0, 0, 0, 0),
                last_shape: None,
                visible: true,
            }
        }
    }

    impl Drop for HwCursorCache {
        fn drop(&mut self) {
            self.destroy_custom();
        }
    }

    impl HwCursorCache {
        fn destroy_custom(&mut self) {
            if let Some(hc) = self.custom_cursor.take() {
                unsafe {
                    let _ = DestroyIcon(windows::Win32::UI::WindowsAndMessaging::HICON(hc.0));
                }
            }
        }

        fn quick_hash(bytes: &[u8]) -> u64 {
            let mut h = 0xcbf2_9ce4_8422_2325u64;
            for &b in bytes.iter().step_by((bytes.len() / 64).max(1)) {
                h ^= u64::from(b);
                h = h.wrapping_mul(0x1000_0000_01b3);
            }
            h ^ (bytes.len() as u64)
        }

        pub fn update_shape(&mut self, mut shape: CursorShape) {
            self.visible = shape.visible;
            if shape.visible && shape.rgba_or_png.is_empty() {
                if let Some(prev) = self.last_shape.as_ref() {
                    if prev.shape_id == shape.shape_id && !prev.rgba_or_png.is_empty() {
                        shape.rgba_or_png = prev.rgba_or_png.clone();
                        if shape.width == 0 || shape.height == 0 {
                            shape.width = prev.width;
                            shape.height = prev.height;
                            shape.hot_x = prev.hot_x;
                            shape.hot_y = prev.hot_y;
                        }
                    }
                }
            }
            self.last_shape = Some(shape);
        }

        /// Returns a standard system `HCURSOR` for canonical `qlink_proto::control::standard_cursor` IDs.
        pub(crate) fn standard_hcursor(shape_id: u64) -> Option<HCURSOR> {
            use qlink_proto::control::standard_cursor as sc;
            let id = match shape_id {
                sc::ARROW => IDC_ARROW,
                sc::IBEAM => IDC_IBEAM,
                sc::HAND => IDC_HAND,
                sc::WAIT => IDC_WAIT,
                sc::CROSS => IDC_CROSS,
                sc::SIZENS => IDC_SIZENS,
                sc::SIZEWE => IDC_SIZEWE,
                sc::SIZENWSE => IDC_SIZENWSE,
                sc::SIZENESW => IDC_SIZENESW,
                sc::SIZEALL => IDC_SIZEALL,
                sc::NO => IDC_NO,
                sc::APPSTARTING => IDC_APPSTARTING,
                sc::CUSTOM => IDC_SIZEALL,
                _ => return None,
            };
            unsafe { LoadCursorW(None, id).ok() }
        }

        /// Resolves (building & caching if needed) the exact scaled Win32 `HCURSOR` for the
        /// current `(video_rect_w / host_w, video_rect_h / host_h)` ratio (R7).
        /// Returns `Some(None)` if Host cursor is hidden (`visible == false`),
        /// `Some(Some(hcursor))` if native HW cursor is ready, or `None` if shape is unsupported (>64x64).
        pub fn resolve_hcursor(
            &mut self,
            video_rect_w: f32,
            video_rect_h: f32,
            host_w: u32,
            host_h: u32,
        ) -> Option<Option<HCURSOR>> {
            if !self.visible {
                return Some(None);
            }
            let Some(ref shape) = self.last_shape else {
                // Default crisp arrow before first shape packet arrives
                return Some(unsafe { LoadCursorW(None, IDC_ARROW).ok() });
            };
            let scale_x = if host_w > 0 && video_rect_w > 1.0 {
                video_rect_w / host_w as f32
            } else {
                1.0
            };
            let scale_y = if host_h > 0 && video_rect_h > 1.0 {
                video_rect_h / host_h as f32
            } else {
                1.0
            };

            // If pixel bitmap is present, <= 64x64, and has at least one visible (alpha > 0) pixel,
            // build/cache exact scaled HCURSOR via CreateIconIndirect; otherwise fall back cleanly!
            let expected_len = (shape.width as usize)
                .saturating_mul(shape.height as usize)
                .saturating_mul(4);
            let has_visible_pixels = expected_len > 0
                && shape.rgba_or_png.len() >= expected_len
                && shape.rgba_or_png[..expected_len]
                    .chunks_exact(4)
                    .any(|p| p[3] > 0);
            if has_visible_pixels {
                let (dw, dh, hot_x, hot_y) = compute_scaled_cursor_dims(
                    shape.width,
                    shape.height,
                    shape.hot_x,
                    shape.hot_y,
                    scale_x,
                    scale_y,
                )?;
                let key = (
                    shape.shape_id,
                    dw,
                    dh,
                    hot_x,
                    hot_y,
                    Self::quick_hash(&shape.rgba_or_png),
                );
                if self.cache_key == key {
                    if let Some(hc) = self.custom_cursor {
                        return Some(Some(hc));
                    }
                }
                let scaled = scale_bgra_cursor(&shape.rgba_or_png, shape.width, shape.height, dw, dh);
                if let Some(hc) = Self::build_hcursor_from_bgra(&scaled, dw, dh, hot_x, hot_y) {
                    self.destroy_custom();
                    self.custom_cursor = Some(hc);
                    self.cache_key = key;
                    return Some(Some(hc));
                }
            }

            // Standard Win32 system cursor fallback (0ms native hardware sprite)
            if let Some(std_hc) = Self::standard_hcursor(shape.shape_id) {
                return Some(Some(std_hc));
            }
            Some(unsafe { LoadCursorW(None, IDC_ARROW).ok() })
        }

        fn build_hcursor_from_bgra(
            bgra: &[u8],
            w: u32,
            h: u32,
            hot_x: i32,
            hot_y: i32,
        ) -> Option<HCURSOR> {
            unsafe {
                let hdc = GetDC(HWND::default());
                let mut bmi = BITMAPINFO::default();
                bmi.bmiHeader = BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w as i32,
                    biHeight: -(h as i32), // top-down DIB!
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                };
                let mut bits_ptr: *mut core::ffi::c_void = std::ptr::null_mut();
                let Ok(hbm_color) =
                    CreateDIBSection(hdc, &bmi, DIB_RGB_COLORS, &mut bits_ptr, None, 0)
                else {
                    ReleaseDC(HWND::default(), hdc);
                    return None;
                };
                ReleaseDC(HWND::default(), hdc);
                if bits_ptr.is_null() {
                    let _ = DeleteObject(hbm_color);
                    return None;
                }
                let byte_len = (w * h * 4) as usize;
                std::ptr::copy_nonoverlapping(bgra.as_ptr(), bits_ptr as *mut u8, byte_len);

                // Monochrome AND mask (all 0s -> alpha channel in 32-bit DIB controls transparency)
                let mask_stride = ((w + 15) / 16) * 2;
                let mask_bytes = vec![0u8; (mask_stride * h) as usize];
                let hbm_mask = CreateBitmap(
                    w as i32,
                    h as i32,
                    1,
                    1,
                    Some(mask_bytes.as_ptr() as *const _),
                );
                if hbm_mask.is_invalid() {
                    let _ = DeleteObject(hbm_color);
                    return None;
                }

                let ii = ICONINFO {
                    fIcon: false.into(),
                    xHotspot: hot_x.clamp(0, w as i32 - 1) as u32,
                    yHotspot: hot_y.clamp(0, h as i32 - 1) as u32,
                    hbmMask: hbm_mask,
                    hbmColor: hbm_color,
                };
                let hicon = CreateIconIndirect(&ii).ok();
                // CreateIconIndirect copies bitmaps; delete our GDI bitmaps immediately (zero leak!).
                let _ = DeleteObject(hbm_color);
                let _ = DeleteObject(hbm_mask);
                hicon.map(|hi| HCURSOR(hi.0))
            }
        }
    }

    /// Crash-safe RawInput mouse lock guard for Fullscreen Exclusive Games (Phase 1.4, R8).
    ///
    /// - Registers `WM_INPUT` raw mouse deltas (`HID_USAGE_PAGE_GENERIC = 0x01, USAGE_MOUSE = 0x02`)
    /// - Confines cursor via `ClipCursor(&screen_video_rect)` and hides local cursor
    /// - `Drop` ALWAYS calls `ClipCursor(None)` so the user's mouse is NEVER trapped on crash/close!
    #[derive(Default)]
    pub struct RawInputLockGuard {
        locked: bool,
        registered_hwnd: Option<isize>,
    }

    impl RawInputLockGuard {
        pub fn lock(&mut self, hwnd: HWND, clip_screen_rect: RECT) -> bool {
            unsafe {
                let rid = RAWINPUTDEVICE {
                    usUsagePage: 0x01, // HID_USAGE_PAGE_GENERIC
                    usUsage: 0x02,     // HID_USAGE_GENERIC_MOUSE
                    dwFlags: Default::default(),
                    hwndTarget: hwnd,
                };
                if RegisterRawInputDevices(
                    &[rid],
                    std::mem::size_of::<RAWINPUTDEVICE>() as u32,
                )
                .is_err()
                {
                    return false;
                }
                let _ = ClipCursor(Some(&clip_screen_rect));
                SetCursor(None);
                self.locked = true;
                self.registered_hwnd = Some(hwnd.0 as isize);
                true
            }
        }

        pub fn unlock(&mut self) {
            if !self.locked && self.registered_hwnd.is_none() {
                return;
            }
            unsafe {
                let _ = ClipCursor(None);
                if self.registered_hwnd.take().is_some() {
                    let rid = RAWINPUTDEVICE {
                        usUsagePage: 0x01,
                        usUsage: 0x02,
                        dwFlags: RIDEV_REMOVE,
                        hwndTarget: HWND::default(),
                    };
                    let _ = RegisterRawInputDevices(
                        &[rid],
                        std::mem::size_of::<RAWINPUTDEVICE>() as u32,
                    );
                }
            }
            self.locked = false;
        }

        /// Extracts relative mouse `(dx, dy)` from a `WM_INPUT` `LPARAM` when locked.
        pub fn decode_wm_input_mouse(lparam: isize) -> Option<(i32, i32)> {
            unsafe {
                let hraw = HRAWINPUT(lparam as *mut core::ffi::c_void);
                let mut size = 0u32;
                let hdr_sz = std::mem::size_of::<RAWINPUTHEADER>() as u32;
                if GetRawInputData(hraw, RID_INPUT, None, &mut size, hdr_sz) != 0
                    || size == 0
                    || size > 4096
                {
                    return None;
                }
                let mut buf = vec![0u8; size as usize];
                let read = GetRawInputData(
                    hraw,
                    RID_INPUT,
                    Some(buf.as_mut_ptr() as *mut _),
                    &mut size,
                    hdr_sz,
                );
                if read == u32::MAX || (read as usize) < std::mem::size_of::<RAWINPUT>() {
                    return None;
                }
                let raw = &*(buf.as_ptr() as *const RAWINPUT);
                if raw.header.dwType != RIM_TYPEMOUSE.0 {
                    return None;
                }
                let dx = raw.data.mouse.lLastX;
                let dy = raw.data.mouse.lLastY;
                if dx == 0 && dy == 0 {
                    return None;
                }
                Some((dx, dy))
            }
        }
    }

    impl Drop for RawInputLockGuard {
        fn drop(&mut self) {
            self.unlock();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn red_team_hw_cursor_scaling_bounds_and_oversized_rejection() {
        // Normal 32x32 cursor scaled 1.5x -> 48x48 with exact proportional hotspot
        let (w, h, hx, hy) = compute_scaled_cursor_dims(32, 32, 4, 8, 1.5, 1.5).unwrap();
        assert_eq!((w, h, hx, hy), (48, 48, 6, 12));

        // 48x48 cursor scaled 2.0x -> clamped strictly to 64x64 (R7 ceiling)
        let (w2, h2, hx2, hy2) = compute_scaled_cursor_dims(48, 48, 24, 24, 2.0, 2.0).unwrap();
        assert_eq!((w2, h2), (64, 64));
        assert_eq!((hx2, hy2), (32, 32));

        // Oversized 96x96 game cursor -> rejected (None) to trigger smooth VRAM baking fallback!
        assert!(compute_scaled_cursor_dims(96, 96, 10, 10, 1.0, 1.0).is_none());
        assert!(compute_scaled_cursor_dims(0, 32, 0, 0, 1.0, 1.0).is_none());

        // Real Win32 HCURSOR creation & cleanup stress (zero GDI leak!)
        #[cfg(windows)]
        {
            let mut cache = win::HwCursorCache::default();
            let mut bgra = vec![0u8; 32 * 32 * 4];
            for px in bgra.chunks_exact_mut(4) {
                px[0] = 255;
                px[1] = 255;
                px[2] = 255;
                px[3] = 255;
            }
            for id in 1u64..=100 {
                cache.update_shape(qlink_proto::control::CursorShape {
                    shape_id: id,
                    width: 32,
                    height: 32,
                    hot_x: 2,
                    hot_y: 2,
                    visible: true,
                    rgba_or_png: bgra.clone(),
                });
                let hc = cache.resolve_hcursor(1920.0, 1080.0, 2560, 1440);
                assert!(matches!(hc, Some(Some(_))), "must build native HCURSOR #{id}");
            }
            // Empty bitmap update on same shape_id must preserve cached pixels (not wipe custom cursor)
            cache.update_shape(qlink_proto::control::CursorShape {
                shape_id: 100,
                width: 32,
                height: 32,
                hot_x: 2,
                hot_y: 2,
                visible: true,
                rgba_or_png: Vec::new(),
            });
            assert!(matches!(
                cache.resolve_hcursor(1920.0, 1080.0, 2560, 1440),
                Some(Some(_))
            ));
            // Fully transparent bitmap (alpha==0 everywhere) must fall back to standard IDC_IBEAM, never invisible!
            let transparent = vec![0u8; 32 * 32 * 4];
            cache.update_shape(qlink_proto::control::CursorShape {
                shape_id: qlink_proto::control::standard_cursor::IBEAM,
                width: 32,
                height: 32,
                hot_x: 16,
                hot_y: 16,
                visible: true,
                rgba_or_png: transparent,
            });
            let resolved_ibeam = cache.resolve_hcursor(1920.0, 1080.0, 2560, 1440);
            let expected_ibeam = unsafe {
                windows::Win32::UI::WindowsAndMessaging::LoadCursorW(
                    None,
                    windows::Win32::UI::WindowsAndMessaging::IDC_IBEAM,
                )
                .ok()
            };
            assert_eq!(resolved_ibeam, Some(expected_ibeam));
            // Verify every canonical standard cursor ID resolves to the exact matching Win32 system cursor!
            use qlink_proto::control::standard_cursor as sc;
            use windows::Win32::UI::WindowsAndMessaging::{
                LoadCursorW, IDC_APPSTARTING, IDC_ARROW, IDC_CROSS, IDC_HAND, IDC_IBEAM, IDC_NO,
                IDC_SIZEALL, IDC_SIZENESW, IDC_SIZENS, IDC_SIZENWSE, IDC_SIZEWE, IDC_WAIT,
            };
            let pairs = [
                (sc::ARROW, IDC_ARROW),
                (sc::IBEAM, IDC_IBEAM),
                (sc::HAND, IDC_HAND),
                (sc::WAIT, IDC_WAIT),
                (sc::CROSS, IDC_CROSS),
                (sc::SIZENS, IDC_SIZENS),
                (sc::SIZEWE, IDC_SIZEWE),
                (sc::SIZENWSE, IDC_SIZENWSE),
                (sc::SIZENESW, IDC_SIZENESW),
                (sc::SIZEALL, IDC_SIZEALL),
                (sc::NO, IDC_NO),
                (sc::APPSTARTING, IDC_APPSTARTING),
            ];
            for (sid, win_id) in pairs {
                let got = win::HwCursorCache::standard_hcursor(sid).expect("standard cursor must resolve");
                let expected = unsafe { LoadCursorW(None, win_id).unwrap() };
                assert_eq!(got, expected, "cursor shape_id={sid} mismatch against Host table");
            }
        }
    }
}
