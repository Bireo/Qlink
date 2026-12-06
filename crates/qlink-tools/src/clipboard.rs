//! Bidirectional Clipboard Synchronization with BLAKE3 anti-loop deduplication.
//!
//! - Uses `GetClipboardSequenceNumber()` on Windows for near-zero CPU polling (O(1) syscall).
//! - Reads/writes `CF_UNICODETEXT` directly via Win32 APIs (pure Rust, zero external crates).
//! - Tracks the BLAKE3 digest of the last applied/sent text so Host and Viewer never echo-loop.

use qlink_proto::control::ClipboardSync;
use std::sync::atomic::{AtomicU64, Ordering};

/// Max synced clipboard text payload (1 MiB).
pub const MAX_CLIPBOARD_BYTES: usize = 1024 * 1024;

/// Directional sync policy for clipboard isolation (v2.0 M1).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClipboardDirection {
    Bidirectional,
    SendOnly,
    ReceiveOnly,
    Disabled,
}

impl ClipboardDirection {
    pub fn from_str_lossy(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "send_only" | "send-only" | "send" => Self::SendOnly,
            "receive_only" | "receive-only" | "recv_only" | "receive" => Self::ReceiveOnly,
            "disabled" | "off" | "none" => Self::Disabled,
            _ => Self::Bidirectional,
        }
    }
}

/// Detects high-risk credential patterns (private keys, JWTs, API tokens) so UI can warn before syncing.
pub fn contains_sensitive_hint(text: &str) -> bool {
    let t = text.trim();
    if t.contains("-----BEGIN ") && t.contains("PRIVATE KEY-----") {
        return true;
    }
    if t.starts_with("sk-") && t.len() >= 24 && !t.contains(char::is_whitespace) {
        return true;
    }
    if t.starts_with("AKIA") && t.len() == 20 && t.chars().all(|c| c.is_ascii_alphanumeric()) {
        return true;
    }
    if t.starts_with("eyJ") && t.matches('.').count() == 2 && t.len() >= 40 && !t.contains(char::is_whitespace) {
        return true;
    }
    false
}

/// Stateful anti-echo tracker shared by both Host and Viewer clipboard sync loops.
pub struct ClipboardTracker {
    device_id: String,
    last_hash: Option<[u8; 32]>,
    last_seq_num: u32,
    out_seq: AtomicU64,
    direction: ClipboardDirection,
}

impl ClipboardTracker {
    pub fn new(device_id: impl Into<String>) -> Self {
        Self {
            device_id: device_id.into(),
            last_hash: None,
            last_seq_num: os_clipboard_sequence(),
            out_seq: AtomicU64::new(1),
            direction: ClipboardDirection::Bidirectional,
        }
    }

    pub fn set_direction(&mut self, dir: ClipboardDirection) {
        self.direction = dir;
    }

    pub fn direction(&self) -> ClipboardDirection {
        self.direction
    }

    /// Polls the OS clipboard; returns `Some(ClipboardSync)` ONLY when local clipboard text
    /// genuinely changed (and does not match the digest we most recently received from remote).
    pub fn poll_local_change(&mut self) -> Option<ClipboardSync> {
        let seq_num = os_clipboard_sequence();
        if seq_num == self.last_seq_num {
            return None;
        }
        self.last_seq_num = seq_num;

        let text = read_os_clipboard_text()?;
        self.on_local_text(text)
    }

    /// Pure logic entrypoint (also unit-testable without touching the real OS clipboard).
    pub fn on_local_text(&mut self, text: String) -> Option<ClipboardSync> {
        if matches!(
            self.direction,
            ClipboardDirection::ReceiveOnly | ClipboardDirection::Disabled
        ) {
            return None;
        }
        if text.is_empty() || text.len() > MAX_CLIPBOARD_BYTES {
            return None;
        }
        let digest = *blake3::hash(text.as_bytes()).as_bytes();
        if self.last_hash == Some(digest) {
            return None;
        }
        self.last_hash = Some(digest);
        Some(ClipboardSync {
            seq: self.out_seq.fetch_add(1, Ordering::Relaxed),
            text,
            source_id: self.device_id.clone(),
        })
    }

    /// Applies an incoming `ClipboardSync` from the remote peer, returning `true` if applied.
    pub fn apply_remote(&mut self, msg: &ClipboardSync) -> bool {
        if matches!(
            self.direction,
            ClipboardDirection::SendOnly | ClipboardDirection::Disabled
        ) {
            return false;
        }
        if msg.source_id == self.device_id || msg.text.is_empty() || msg.text.len() > MAX_CLIPBOARD_BYTES {
            return false;
        }
        let digest = *blake3::hash(msg.text.as_bytes()).as_bytes();
        if self.last_hash == Some(digest) {
            return false;
        }
        self.last_hash = Some(digest);
        let ok = write_os_clipboard_text(&msg.text);
        self.last_seq_num = os_clipboard_sequence();
        ok
    }

    /// Pure-logic variant for unit tests (updates dedup hash without touching host OS clipboard).
    pub fn accept_remote_dry_run(&mut self, msg: &ClipboardSync) -> bool {
        if matches!(
            self.direction,
            ClipboardDirection::SendOnly | ClipboardDirection::Disabled
        ) {
            return false;
        }
        if msg.source_id == self.device_id || msg.text.is_empty() || msg.text.len() > MAX_CLIPBOARD_BYTES {
            return false;
        }
        let digest = *blake3::hash(msg.text.as_bytes()).as_bytes();
        if self.last_hash == Some(digest) {
            return false;
        }
        self.last_hash = Some(digest);
        true
    }
}

#[cfg(windows)]
const CF_UNICODETEXT: u32 = 13;

#[cfg(windows)]
pub fn os_clipboard_sequence() -> u32 {
    unsafe { windows::Win32::System::DataExchange::GetClipboardSequenceNumber() }
}

#[cfg(not(windows))]
pub fn os_clipboard_sequence() -> u32 {
    0
}

#[cfg(windows)]
pub fn read_os_clipboard_text() -> Option<String> {
    use windows::Win32::Foundation::{HGLOBAL, HWND};
    use windows::Win32::System::DataExchange::{
        CloseClipboard, GetClipboardData, IsClipboardFormatAvailable, OpenClipboard,
    };
    use windows::Win32::System::Memory::{GlobalLock, GlobalUnlock};

    unsafe {
        if IsClipboardFormatAvailable(CF_UNICODETEXT).is_err() {
            return None;
        }
        // Retry briefly if another app currently holds the clipboard lock
        let mut opened = false;
        for _ in 0..3 {
            if OpenClipboard(HWND::default()).is_ok() {
                opened = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        if !opened {
            return None;
        }

        let result = (|| {
            let handle = GetClipboardData(CF_UNICODETEXT).ok()?;
            let hglobal = HGLOBAL(handle.0);
            let ptr = GlobalLock(hglobal) as *const u16;
            if ptr.is_null() {
                return None;
            }
            let mut len = 0usize;
            while *ptr.add(len) != 0 && len < MAX_CLIPBOARD_BYTES {
                len += 1;
            }
            let slice = std::slice::from_raw_parts(ptr, len);
            let text = String::from_utf16_lossy(slice);
            let _ = GlobalUnlock(hglobal);
            Some(text)
        })();

        let _ = CloseClipboard();
        result
    }
}

#[cfg(not(windows))]
pub fn read_os_clipboard_text() -> Option<String> {
    None
}

#[cfg(windows)]
pub fn write_os_clipboard_text(text: &str) -> bool {
    use windows::Win32::Foundation::{GlobalFree, HANDLE, HWND};
    use windows::Win32::System::DataExchange::{
        CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
    };
    use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};

    let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    let byte_len = wide.len() * std::mem::size_of::<u16>();

    unsafe {
        let mut opened = false;
        for _ in 0..3 {
            if OpenClipboard(HWND::default()).is_ok() {
                opened = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        if !opened {
            return false;
        }

        let ok = (|| {
            if EmptyClipboard().is_err() {
                return false;
            }
            let Ok(hmem) = GlobalAlloc(GMEM_MOVEABLE, byte_len) else {
                return false;
            };
            let dst = GlobalLock(hmem) as *mut u16;
            if dst.is_null() {
                let _ = GlobalFree(hmem);
                return false;
            }
            std::ptr::copy_nonoverlapping(wide.as_ptr(), dst, wide.len());
            let _ = GlobalUnlock(hmem);

            if SetClipboardData(CF_UNICODETEXT, HANDLE(hmem.0)).is_err() {
                let _ = GlobalFree(hmem);
                return false;
            }
            // Ownership of hmem transferred to OS on success!
            true
        })();

        let _ = CloseClipboard();
        ok
    }
}

#[cfg(not(windows))]
pub fn write_os_clipboard_text(_text: &str) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn anti_loop_dedup_suppresses_echo() {
        let mut host = ClipboardTracker::new("QL-HOST");
        let mut viewer = ClipboardTracker::new("QL-VIEWER");

        // Local copy on viewer produces an outbound sync message
        let msg = viewer.on_local_text("hello Qlink 剪贴板".into()).unwrap();
        assert_eq!(msg.source_id, "QL-VIEWER");

        // Same text again on viewer is suppressed
        assert!(viewer.on_local_text("hello Qlink 剪贴板".into()).is_none());

        // Host accepts remote message
        assert!(host.accept_remote_dry_run(&msg));

        // When Host's OS clipboard watcher subsequently reads the same text back,
        // it MUST NOT echo it back to Viewer!
        assert!(host.on_local_text("hello Qlink 剪贴板".into()).is_none());

        // A genuinely new copy on Host DOES propagate back
        let reply = host.on_local_text("updated on host".into()).unwrap();
        assert_eq!(reply.source_id, "QL-HOST");
        assert!(viewer.accept_remote_dry_run(&reply));

        // Directional isolation + sensitive credential hint detection
        viewer.set_direction(ClipboardDirection::ReceiveOnly);
        assert!(viewer.on_local_text("blocked outbound".into()).is_none());
        host.set_direction(ClipboardDirection::SendOnly);
        assert!(!host.accept_remote_dry_run(&msg));

        assert!(contains_sensitive_hint("-----BEGIN OPENSSH PRIVATE KEY-----\nabc"));
        assert!(contains_sensitive_hint("AKIAIOSFODNN7EXAMPLE"));
        assert!(!contains_sensitive_hint("regular meeting notes 2026"));
    }
}
