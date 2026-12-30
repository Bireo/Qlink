//! Pure-Rust RFC 9298 HTTP/3 MASQUE (`CONNECT-UDP`) relay transport + real-time Kill-Switch.
//!
//! Zero external `h3` / `qpack` crates: implements minimal QUIC VarInt (RFC 9000),
//! HTTP/3 control stream & `SETTINGS` / `HEADERS` framing (RFC 9114 / RFC 9297),
//! static/literal QPACK (RFC 9204, dynamic table capacity = 0), and RFC 9298
//! Quarter-Stream-ID + Context ID `0x00` HTTP/3 Datagram encapsulation over `quinn 0.11`.

use anyhow::{anyhow, bail, Context, Result};
use bytes::{BufMut, Bytes, BytesMut};
use ed25519_dalek::SigningKey;
use rand::rngs::OsRng;
use rcgen::{CertificateParams, KeyPair, PKCS_ED25519};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName, UnixTime};
use rustls::{DigitallySignedStruct, Error as TlsError, SignatureScheme};
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::sync::{mpsc, oneshot};

pub const ALPN_H3: &[u8] = b"h3";

/// Outer MASQUE QUIC initial MTU (`1352` bytes, strictly `>= 1280` and never `1200`) so
/// outer `max_datagram_size()` exceeds `1240` bytes and inner `1200`-byte QUIC `Initial`
/// packets NEVER fail with `SendDatagramError::TooLarge`.
pub const MASQUE_INITIAL_MTU: u16 = 1352;
pub const MASQUE_MIN_MTU: u16 = 1200;
pub const MASQUE_MAX_MTU: u16 = 1452;
pub const MASQUE_DGRAM_BUF_BYTES: usize = 4 * 1024 * 1024;

pub const MASQUE_DEFAULT_PATH: &str = "/.well-known/masque/udp/127.0.0.1/3479/";
pub const MASQUE_CONTEXT_ID_UDP: u64 = 0x00;

pub const MAX_QUIC_VARINT: u64 = (1u64 << 62) - 1;
const MAX_H3_CONTROL_FRAME_BYTES: usize = 64 * 1024;
const MAX_QPACK_HEADERS: usize = 64;
const MAX_QPACK_STRING_LEN: usize = 8 * 1024;
const MAX_SKIPPED_CONTROL_FRAMES: usize = 32;

// HTTP/3 unidirectional stream types (RFC 9114 §6.2 & RFC 9204 §4.2)
pub const H3_STREAM_CONTROL: u64 = 0x00;
pub const H3_STREAM_PUSH: u64 = 0x01;
pub const H3_STREAM_QPACK_ENCODER: u64 = 0x02;
pub const H3_STREAM_QPACK_DECODER: u64 = 0x03;

// HTTP/3 frame types (RFC 9114 §7.2)
pub const H3_FRAME_DATA: u64 = 0x00;
pub const H3_FRAME_HEADERS: u64 = 0x01;
pub const H3_FRAME_CANCEL_PUSH: u64 = 0x03;
pub const H3_FRAME_SETTINGS: u64 = 0x04;
pub const H3_FRAME_PUSH_PROMISE: u64 = 0x05;
pub const H3_FRAME_GOAWAY: u64 = 0x07;
pub const H3_FRAME_MAX_PUSH_ID: u64 = 0x0d;

// HTTP/3 SETTINGS identifiers (RFC 9114, RFC 9204, RFC 9220, RFC 9297)
pub const H3_SETTING_QPACK_MAX_TABLE_CAPACITY: u64 = 0x01;
pub const H3_SETTING_MAX_FIELD_SECTION_SIZE: u64 = 0x06;
pub const H3_SETTING_QPACK_BLOCKED_STREAMS: u64 = 0x07;
pub const H3_SETTING_ENABLE_CONNECT_PROTOCOL: u64 = 0x08;
pub const H3_SETTING_H3_DATAGRAM: u64 = 0x33;

/// Runtime relay transport selection driven by `QLINK_RELAY_MODE`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RelayMode {
    /// Parallel race between MASQUE `CONNECT-UDP` / `0x03` UDP relay and `cf-hub wss://`.
    Auto,
    /// Force `cf-hub wss://` (skip MASQUE and `0x03` UDP relay).
    WsOnly,
    /// Force legacy `0x03` UDP relay + `wss://` fallback (skip MASQUE).
    UdpLegacy,
}

impl RelayMode {
    pub fn allows_masque(self) -> bool {
        matches!(self, Self::Auto)
    }

    pub fn allows_udp_legacy(self) -> bool {
        matches!(self, Self::Auto | Self::UdpLegacy)
    }

    pub fn is_ws_only(self) -> bool {
        matches!(self, Self::WsOnly)
    }
}

/// Real-time kill-switch reading `QLINK_RELAY_MODE` on every invocation (no `OnceLock`).
pub fn relay_mode_from_env() -> RelayMode {
    let Some(raw) = std::env::var_os("QLINK_RELAY_MODE") else {
        return RelayMode::Auto;
    };
    let s = raw.to_string_lossy();
    let trimmed = s.trim();
    if trimmed.eq_ignore_ascii_case("ws_only") {
        RelayMode::WsOnly
    } else if trimmed.eq_ignore_ascii_case("udp_legacy") {
        RelayMode::UdpLegacy
    } else {
        RelayMode::Auto
    }
}

/// Returns `true` if `val` matches the HTTP/3 GREASE codepoint pattern `0x1f * N + 0x21`.
pub fn is_h3_grease(val: u64) -> bool {
    val >= 0x21 && (val - 0x21) % 0x1f == 0
}

// ============================================================================
// RFC 9000 QUIC Variable-Length Integer Codec
// ============================================================================

pub fn varint_len(v: u64) -> Option<usize> {
    if v < (1u64 << 6) {
        Some(1)
    } else if v < (1u64 << 14) {
        Some(2)
    } else if v < (1u64 << 30) {
        Some(4)
    } else if v <= MAX_QUIC_VARINT {
        Some(8)
    } else {
        None
    }
}

pub fn encode_varint(v: u64, out: &mut BytesMut) -> Result<()> {
    if v < (1u64 << 6) {
        out.put_u8(v as u8);
    } else if v < (1u64 << 14) {
        out.put_u16((v as u16) | 0x4000);
    } else if v < (1u64 << 30) {
        out.put_u32((v as u32) | 0x8000_0000);
    } else if v <= MAX_QUIC_VARINT {
        out.put_u64(v | 0xC000_0000_0000_0000);
    } else {
        bail!("QUIC VarInt overflow: {v}");
    }
    Ok(())
}

pub fn decode_varint(buf: &[u8]) -> Option<(u64, usize)> {
    let &first = buf.first()?;
    let len = 1usize << (first >> 6);
    if buf.len() < len {
        return None;
    }
    let val = match len {
        1 => u64::from(first & 0x3f),
        2 => u64::from(u16::from_be_bytes([first & 0x3f, buf[1]])),
        4 => u64::from(u32::from_be_bytes([first & 0x3f, buf[1], buf[2], buf[3]])),
        8 => u64::from_be_bytes([
            first & 0x3f,
            buf[1],
            buf[2],
            buf[3],
            buf[4],
            buf[5],
            buf[6],
            buf[7],
        ]),
        _ => return None,
    };
    Some((val, len))
}

pub async fn read_varint<R: AsyncRead + Unpin>(reader: &mut R) -> io::Result<Option<u64>> {
    let mut first = [0u8; 1];
    match reader.read(&mut first).await? {
        0 => return Ok(None),
        1 => {}
        _ => unreachable!(),
    }
    let len = 1usize << (first[0] >> 6);
    let mut buf = [0u8; 8];
    buf[0] = first[0];
    if len > 1 {
        reader.read_exact(&mut buf[1..len]).await?;
    }
    let (val, _) = decode_varint(&buf[..len])
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "invalid QUIC VarInt"))?;
    Ok(Some(val))
}

// ============================================================================
// HTTP/3 Frames & SETTINGS (RFC 9114 / RFC 9297)
// ============================================================================

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct H3Frame {
    pub frame_type: u64,
    pub payload: Bytes,
}

pub fn encode_h3_frame(frame_type: u64, payload: &[u8]) -> Result<Bytes> {
    let mut out = BytesMut::with_capacity(16 + payload.len());
    encode_varint(frame_type, &mut out)?;
    encode_varint(payload.len() as u64, &mut out)?;
    out.extend_from_slice(payload);
    Ok(out.freeze())
}

pub fn decode_h3_frame(buf: &[u8]) -> Option<(H3Frame, usize)> {
    let (frame_type, n1) = decode_varint(buf)?;
    let (len_u64, n2) = decode_varint(&buf[n1..])?;
    let len = usize::try_from(len_u64).ok()?;
    let start = n1.checked_add(n2)?;
    let end = start.checked_add(len)?;
    if buf.len() < end {
        return None;
    }
    Some((
        H3Frame {
            frame_type,
            payload: Bytes::copy_from_slice(&buf[start..end]),
        },
        end,
    ))
}

pub async fn read_h3_frame<R: AsyncRead + Unpin>(
    reader: &mut R,
    max_payload: usize,
) -> Result<Option<H3Frame>> {
    let Some(frame_type) = read_varint(reader).await? else {
        return Ok(None);
    };
    let len_u64 = read_varint(reader)
        .await?
        .ok_or_else(|| anyhow!("unexpected EOF reading HTTP/3 frame length"))?;
    let len = usize::try_from(len_u64).map_err(|_| anyhow!("HTTP/3 frame length overflow"))?;
    if len > max_payload {
        bail!("HTTP/3 frame payload too large: {len} > {max_payload}");
    }
    let mut payload = vec![0u8; len];
    if len > 0 {
        reader.read_exact(&mut payload).await?;
    }
    Ok(Some(H3Frame {
        frame_type,
        payload: Bytes::from(payload),
    }))
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct H3Settings {
    pub qpack_max_table_capacity: u64,
    pub qpack_blocked_streams: u64,
    pub enable_connect_protocol: bool,
    pub h3_datagram: bool,
    pub max_field_section_size: Option<u64>,
    pub extra: Vec<(u64, u64)>,
}

impl H3Settings {
    pub fn masque_default() -> Self {
        Self {
            qpack_max_table_capacity: 0,
            qpack_blocked_streams: 0,
            enable_connect_protocol: true,
            h3_datagram: true,
            max_field_section_size: None,
            extra: Vec::new(),
        }
    }
}

pub fn encode_h3_settings_frame(settings: &H3Settings) -> Result<Bytes> {
    let mut payload = BytesMut::with_capacity(32);
    encode_varint(H3_SETTING_QPACK_MAX_TABLE_CAPACITY, &mut payload)?;
    encode_varint(settings.qpack_max_table_capacity, &mut payload)?;
    encode_varint(H3_SETTING_QPACK_BLOCKED_STREAMS, &mut payload)?;
    encode_varint(settings.qpack_blocked_streams, &mut payload)?;
    encode_varint(H3_SETTING_ENABLE_CONNECT_PROTOCOL, &mut payload)?;
    encode_varint(u64::from(settings.enable_connect_protocol), &mut payload)?;
    encode_varint(H3_SETTING_H3_DATAGRAM, &mut payload)?;
    encode_varint(u64::from(settings.h3_datagram), &mut payload)?;
    if let Some(max_fs) = settings.max_field_section_size {
        encode_varint(H3_SETTING_MAX_FIELD_SECTION_SIZE, &mut payload)?;
        encode_varint(max_fs, &mut payload)?;
    }
    for &(id, val) in &settings.extra {
        encode_varint(id, &mut payload)?;
        encode_varint(val, &mut payload)?;
    }
    encode_h3_frame(H3_FRAME_SETTINGS, &payload)
}

pub fn decode_h3_settings(payload: &[u8]) -> Result<H3Settings> {
    let mut settings = H3Settings::default();
    let mut offset = 0usize;
    while offset < payload.len() {
        let (id, n1) = decode_varint(&payload[offset..])
            .ok_or_else(|| anyhow!("truncated HTTP/3 setting id"))?;
        offset += n1;
        let (val, n2) = decode_varint(&payload[offset..])
            .ok_or_else(|| anyhow!("truncated HTTP/3 setting value"))?;
        offset += n2;
        match id {
            H3_SETTING_QPACK_MAX_TABLE_CAPACITY => settings.qpack_max_table_capacity = val,
            H3_SETTING_QPACK_BLOCKED_STREAMS => settings.qpack_blocked_streams = val,
            H3_SETTING_ENABLE_CONNECT_PROTOCOL => {
                if val > 1 {
                    bail!("invalid SETTINGS_ENABLE_CONNECT_PROTOCOL value: {val}");
                }
                settings.enable_connect_protocol = val == 1;
            }
            H3_SETTING_H3_DATAGRAM => {
                if val > 1 {
                    bail!("invalid SETTINGS_H3_DATAGRAM value: {val}");
                }
                settings.h3_datagram = val == 1;
            }
            H3_SETTING_MAX_FIELD_SECTION_SIZE => settings.max_field_section_size = Some(val),
            // RFC 9114 §7.2.4 / §9: unknown and GREASE settings MUST be ignored.
            _ => settings.extra.push((id, val)),
        }
    }
    Ok(settings)
}

/// Encodes the initial HTTP/3 control stream bytes:
/// `[VarInt(0x00) | SETTINGS(QPACK_MAX_TABLE_CAPACITY=0, QPACK_BLOCKED_STREAMS=0, ENABLE_CONNECT_PROTOCOL=1, H3_DATAGRAM=1)]`.
pub fn encode_h3_control_stream_init() -> Bytes {
    let mut out = BytesMut::with_capacity(32);
    let _ = encode_varint(H3_STREAM_CONTROL, &mut out);
    let frame = encode_h3_settings_frame(&H3Settings::masque_default())
        .expect("default H3Settings fits in QUIC VarInt");
    out.extend_from_slice(&frame);
    out.freeze()
}

/// Parses an in-memory HTTP/3 control stream prefix, safely ignoring unknown / GREASE frames.
pub fn decode_h3_control_stream_init(data: &[u8]) -> Result<H3Settings> {
    let (stream_type, mut offset) =
        decode_varint(data).ok_or_else(|| anyhow!("missing HTTP/3 control stream type"))?;
    if stream_type != H3_STREAM_CONTROL {
        bail!("unexpected stream type {stream_type:#x} (expected control stream 0x00)");
    }
    for _ in 0..MAX_SKIPPED_CONTROL_FRAMES {
        if offset >= data.len() {
            break;
        }
        let (frame, used) = decode_h3_frame(&data[offset..])
            .ok_or_else(|| anyhow!("truncated frame on HTTP/3 control stream"))?;
        offset += used;
        match frame.frame_type {
            H3_FRAME_SETTINGS => return decode_h3_settings(&frame.payload),
            H3_FRAME_DATA | H3_FRAME_HEADERS | H3_FRAME_PUSH_PROMISE => {
                bail!("forbidden frame type {:#x} on HTTP/3 control stream", frame.frame_type);
            }
            _ => {
                // RFC 9114 §9: safely ignore GREASE and unknown extension frames.
                continue;
            }
        }
    }
    bail!("HTTP/3 control stream ended without SETTINGS frame")
}

/// Reads `SETTINGS` from an opened peer HTTP/3 control stream (`0x00`), ignoring GREASE/unknown frames.
pub async fn read_h3_control_stream_settings<R: AsyncRead + Unpin>(
    reader: &mut R,
) -> Result<H3Settings> {
    for _ in 0..MAX_SKIPPED_CONTROL_FRAMES {
        let Some(frame) = read_h3_frame(reader, MAX_H3_CONTROL_FRAME_BYTES).await? else {
            bail!("HTTP/3 control stream closed before SETTINGS");
        };
        match frame.frame_type {
            H3_FRAME_SETTINGS => return decode_h3_settings(&frame.payload),
            H3_FRAME_DATA | H3_FRAME_HEADERS | H3_FRAME_PUSH_PROMISE => {
                bail!(
                    "forbidden frame type {:#x} on HTTP/3 control stream",
                    frame.frame_type
                );
            }
            _ => continue,
        }
    }
    bail!("too many non-SETTINGS frames on HTTP/3 control stream")
}

/// Processes one peer-initiated HTTP/3 unidirectional stream according to RFC 9114 §6.2 & §9:
/// - `0x00` Control: extracts `H3Settings`, then continues draining unknown/GREASE frames until EOF
///   (never closing or sending `STOP_SENDING`, avoiding `H3_CLOSED_CRITICAL_STREAM`).
/// - `0x02` / `0x03` QPACK Encoder/Decoder: drains safely until EOF without erroring.
/// - `0x01` Push or unknown/GREASE stream types: safely stops/ignores without closing the connection.
pub async fn process_peer_uni_stream(
    mut recv: quinn::RecvStream,
    settings_tx: Option<Arc<Mutex<Option<oneshot::Sender<Result<H3Settings>>>>>>,
) {
    let take_tx = || {
        settings_tx
            .as_ref()
            .and_then(|slot| slot.lock().ok().and_then(|mut g| g.take()))
    };
    let stream_type = match read_varint(&mut recv).await {
        Ok(Some(t)) => t,
        Ok(None) => return,
        Err(e) => {
            tracing::debug!(error = %e, "MASQUE peer uni stream type read failed");
            return;
        }
    };

    match stream_type {
        H3_STREAM_CONTROL => {
            let res = read_h3_control_stream_settings(&mut recv).await;
            let ok = res.is_ok();
            if let Some(tx) = take_tx() {
                let _ = tx.send(res);
            }
            if ok {
                let mut discard = [0u8; 512];
                while let Ok(Some(_)) = recv.read(&mut discard).await {}
            }
        }
        H3_STREAM_QPACK_ENCODER | H3_STREAM_QPACK_DECODER => {
            // RFC 9204 §4.2: QPACK streams are critical even when capacity=0; drain without STOP_SENDING.
            let mut discard = [0u8; 512];
            while let Ok(Some(_)) = recv.read(&mut discard).await {}
        }
        _ => {
            // RFC 9114 §6.2 / §9: unknown or GREASE uni streams are safely ignored.
            let _ = recv.stop(quinn::VarInt::from_u32(0x100));
        }
    }
}

// ============================================================================
// Minimal Static/Literal QPACK Codec (RFC 9204, Zero Dynamic Table)
// ============================================================================

/// RFC 9204 Appendix A Static Table (99 entries).
const QPACK_STATIC_TABLE: [(&str, &str); 99] = [
    (":authority", ""),                                                // 0
    (":path", "/"),                                                    // 1
    ("age", "0"),                                                      // 2
    ("content-disposition", ""),                                       // 3
    ("content-length", "0"),                                           // 4
    ("cookie", ""),                                                    // 5
    ("date", ""),                                                      // 6
    ("etag", ""),                                                      // 7
    ("if-modified-since", ""),                                         // 8
    ("if-none-match", ""),                                             // 9
    ("last-modified", ""),                                             // 10
    ("link", ""),                                                      // 11
    ("location", ""),                                                  // 12
    ("referer", ""),                                                   // 13
    ("set-cookie", ""),                                                // 14
    (":method", "CONNECT"),                                            // 15
    (":method", "DELETE"),                                             // 16
    (":method", "GET"),                                                // 17
    (":method", "HEAD"),                                               // 18
    (":method", "OPTIONS"),                                            // 19
    (":method", "POST"),                                               // 20
    (":method", "PUT"),                                                // 21
    (":scheme", "http"),                                               // 22
    (":scheme", "https"),                                              // 23
    (":status", "103"),                                                // 24
    (":status", "200"),                                                // 25
    (":status", "304"),                                                // 26
    (":status", "404"),                                                // 27
    (":status", "503"),                                                // 28
    ("accept", "*/*"),                                                 // 29
    ("accept", "application/dns-message"),                             // 30
    ("accept-encoding", "gzip, deflate, br"),                          // 31
    ("accept-ranges", "bytes"),                                        // 32
    ("access-control-allow-headers", "cache-control"),                 // 33
    ("access-control-allow-headers", "content-type"),                  // 34
    ("access-control-allow-origin", "*"),                              // 35
    ("cache-control", "max-age=0"),                                    // 36
    ("cache-control", "max-age=2592000"),                              // 37
    ("cache-control", "max-age=604800"),                               // 38
    ("cache-control", "no-cache"),                                     // 39
    ("cache-control", "no-store"),                                     // 40
    ("cache-control", "public, max-age=31536000"),                     // 41
    ("content-encoding", "br"),                                        // 42
    ("content-encoding", "gzip"),                                      // 43
    ("content-type", "application/dns-message"),                       // 44
    ("content-type", "application/javascript"),                        // 45
    ("content-type", "application/json"),                              // 46
    ("content-type", "application/x-www-form-urlencoded"),             // 47
    ("content-type", "image/gif"),                                     // 48
    ("content-type", "image/jpeg"),                                    // 49
    ("content-type", "image/png"),                                     // 50
    ("content-type", "text/css"),                                      // 51
    ("content-type", "text/html; charset=utf-8"),                      // 52
    ("content-type", "text/plain"),                                    // 53
    ("content-type", "text/plain;charset=utf-8"),                      // 54
    ("range", "bytes=0-"),                                             // 55
    ("strict-transport-security", "max-age=31536000"),                 // 56
    ("strict-transport-security", "max-age=31536000; includesubdomains"), // 57
    ("strict-transport-security", "max-age=31536000; includesubdomains; preload"), // 58
    ("vary", "accept-encoding"),                                       // 59
    ("vary", "origin"),                                                // 60
    ("x-content-type-options", "nosniff"),                             // 61
    ("x-xss-protection", "1; mode=block"),                             // 62
    (":status", "100"),                                                // 63
    (":status", "204"),                                                // 64
    (":status", "206"),                                                // 65
    (":status", "302"),                                                // 66
    (":status", "400"),                                                // 67
    (":status", "403"),                                                // 68
    (":status", "421"),                                                // 69
    (":status", "425"),                                                // 70
    (":status", "500"),                                                // 71
    ("accept-language", ""),                                           // 72
    ("access-control-allow-credentials", "FALSE"),                     // 73
    ("access-control-allow-credentials", "TRUE"),                      // 74
    ("access-control-allow-headers", "*"),                             // 75
    ("access-control-allow-methods", "get"),                           // 76
    ("access-control-allow-methods", "get, post, options"),            // 77
    ("access-control-allow-methods", "options"),                       // 78
    ("access-control-expose-headers", "content-length"),               // 79
    ("access-control-request-headers", "content-type"),                // 80
    ("access-control-request-method", "get"),                          // 81
    ("access-control-request-method", "post"),                         // 82
    ("alt-svc", "clear"),                                              // 83
    ("authorization", ""),                                             // 84
    ("content-security-policy", "script-src 'none'; object-src 'none'; base-uri 'none'"), // 85
    ("early-data", "1"),                                               // 86
    ("expect-ct", ""),                                                 // 87
    ("forwarded", ""),                                                 // 88
    ("if-range", ""),                                                  // 89
    ("origin", ""),                                                    // 90
    ("purpose", "prefetch"),                                           // 91
    ("server", ""),                                                    // 92
    ("timing-allow-origin", "*"),                                      // 93
    ("upgrade-insecure-requests", "1"),                                // 94
    ("user-agent", ""),                                                // 95
    ("x-forwarded-for", ""),                                           // 96
    ("x-frame-options", "deny"),                                       // 97
    ("x-frame-options", "sameorigin"),                                 // 98
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HeaderField {
    pub name: String,
    pub value: String,
}

fn encode_qpack_int(prefix_bits: u8, first_byte_mask: u8, val: u64, out: &mut BytesMut) {
    let max_prefix = (1u64 << prefix_bits) - 1;
    if val < max_prefix {
        out.put_u8(first_byte_mask | (val as u8));
        return;
    }
    out.put_u8(first_byte_mask | (max_prefix as u8));
    let mut rem = val - max_prefix;
    while rem >= 128 {
        out.put_u8(((rem & 0x7f) as u8) | 0x80);
        rem >>= 7;
    }
    out.put_u8(rem as u8);
}

fn decode_qpack_int(prefix_bits: u8, buf: &[u8]) -> Option<(u64, usize)> {
    let &first = buf.first()?;
    let max_prefix = (1u64 << prefix_bits) - 1;
    let base = u64::from(first) & max_prefix;
    if base < max_prefix {
        return Some((base, 1));
    }
    let mut val = max_prefix;
    let mut shift = 0u32;
    let mut idx = 1usize;
    loop {
        let &b = buf.get(idx)?;
        idx += 1;
        if shift >= 63 {
            return None;
        }
        let add = u64::from(b & 0x7f).checked_shl(shift)?;
        val = val.checked_add(add)?;
        if (b & 0x80) == 0 {
            return Some((val, idx));
        }
        shift += 7;
    }
}

fn encode_qpack_str_literal(s: &str, prefix_bits: u8, first_byte_mask_no_h: u8, out: &mut BytesMut) {
    let bytes = s.as_bytes();
    encode_qpack_int(prefix_bits, first_byte_mask_no_h, bytes.len() as u64, out);
    out.extend_from_slice(bytes);
}

fn decode_qpack_str_literal(
    prefix_bits: u8,
    huffman_mask: u8,
    buf: &[u8],
) -> Result<(String, usize)> {
    let &first = buf
        .first()
        .ok_or_else(|| anyhow!("truncated QPACK string literal"))?;
    if (first & huffman_mask) != 0 {
        bail!("QPACK Huffman encoding is not supported in dynamic-table-free mode");
    }
    let (len_u64, hdr_len) =
        decode_qpack_int(prefix_bits, buf).ok_or_else(|| anyhow!("invalid QPACK string length"))?;
    let len = usize::try_from(len_u64).map_err(|_| anyhow!("QPACK string length overflow"))?;
    if len > MAX_QPACK_STRING_LEN {
        bail!("QPACK string literal exceeds maximum ({len} > {MAX_QPACK_STRING_LEN})");
    }
    let end = hdr_len
        .checked_add(len)
        .ok_or_else(|| anyhow!("QPACK string end overflow"))?;
    let slice = buf
        .get(hdr_len..end)
        .ok_or_else(|| anyhow!("truncated QPACK string bytes"))?;
    let s = std::str::from_utf8(slice)
        .map_err(|_| anyhow!("non-UTF-8 QPACK header string"))?
        .to_string();
    Ok((s, end))
}

fn find_static_exact(name: &str, value: &str) -> Option<usize> {
    QPACK_STATIC_TABLE
        .iter()
        .position(|&(n, v)| n == name && v == value)
}

fn find_static_name(name: &str) -> Option<usize> {
    QPACK_STATIC_TABLE.iter().position(|&(n, _)| n == name)
}

/// Encodes headers using RFC 9204 static table + literal strings (`Required Insert Count = 0`).
pub fn encode_qpack_headers(headers: &[(&str, &str)]) -> Result<Bytes> {
    let mut out = BytesMut::with_capacity(128);
    // Encoded Field Section Prefix: Required Insert Count = 0, S = 0, Delta Base = 0.
    out.put_u8(0x00);
    out.put_u8(0x00);

    for &(raw_name, value) in headers {
        let name = raw_name.to_ascii_lowercase();
        if let Some(idx) = find_static_exact(&name, value) {
            // Indexed Field Line (1 | T=1 | 6-bit index)
            encode_qpack_int(6, 0xC0, idx as u64, &mut out);
        } else if let Some(name_idx) = find_static_name(&name) {
            // Literal Field Line With Name Reference (0 | 1 | N=0 | T=1 | 4-bit index)
            encode_qpack_int(4, 0x50, name_idx as u64, &mut out);
            encode_qpack_str_literal(value, 7, 0x00, &mut out);
        } else {
            // Literal Field Line With Literal Name (0 | 0 | 1 | N=0 | H=0 | 3-bit name len)
            encode_qpack_str_literal(&name, 3, 0x20, &mut out);
            encode_qpack_str_literal(value, 7, 0x00, &mut out);
        }
    }
    Ok(out.freeze())
}

/// Decodes a QPACK field section with `Required Insert Count = 0` (static table + literals).
pub fn decode_qpack_headers(block: &[u8]) -> Result<Vec<HeaderField>> {
    let (req_insert_count, n1) =
        decode_qpack_int(8, block).ok_or_else(|| anyhow!("missing QPACK Required Insert Count"))?;
    if req_insert_count != 0 {
        bail!("dynamic QPACK table unsupported (Required Insert Count = {req_insert_count})");
    }
    let (_, n2) = decode_qpack_int(7, &block[n1..])
        .ok_or_else(|| anyhow!("missing QPACK Delta Base"))?;
    let mut offset = n1 + n2;
    let mut fields = Vec::new();

    while offset < block.len() {
        if fields.len() >= MAX_QPACK_HEADERS {
            bail!("too many QPACK header fields");
        }
        let first = block[offset];
        if (first & 0x80) != 0 {
            // Indexed Field Line: 1 | T | 6-bit index
            let is_static = (first & 0x40) != 0;
            if !is_static {
                bail!("dynamic QPACK indexed field unsupported");
            }
            let (idx_u64, used) = decode_qpack_int(6, &block[offset..])
                .ok_or_else(|| anyhow!("invalid QPACK static index"))?;
            offset += used;
            let idx = usize::try_from(idx_u64).map_err(|_| anyhow!("QPACK index overflow"))?;
            let &(n, v) = QPACK_STATIC_TABLE
                .get(idx)
                .ok_or_else(|| anyhow!("QPACK static table index out of bounds: {idx}"))?;
            fields.push(HeaderField {
                name: n.to_string(),
                value: v.to_string(),
            });
        } else if (first & 0x40) != 0 {
            // Literal Field Line With Name Reference: 0 | 1 | N | T | 4-bit index
            let is_static = (first & 0x10) != 0;
            if !is_static {
                bail!("dynamic QPACK name-ref field unsupported");
            }
            let (idx_u64, n_used) = decode_qpack_int(4, &block[offset..])
                .ok_or_else(|| anyhow!("invalid QPACK name-ref index"))?;
            offset += n_used;
            let idx = usize::try_from(idx_u64).map_err(|_| anyhow!("QPACK index overflow"))?;
            let &(n, _) = QPACK_STATIC_TABLE
                .get(idx)
                .ok_or_else(|| anyhow!("QPACK static table index out of bounds: {idx}"))?;
            let (val, v_used) = decode_qpack_str_literal(7, 0x80, &block[offset..])?;
            offset += v_used;
            fields.push(HeaderField {
                name: n.to_string(),
                value: val,
            });
        } else if (first & 0x20) != 0 {
            // Literal Field Line With Literal Name: 0 | 0 | 1 | N | H | 3-bit name len
            let (name, n_used) = decode_qpack_str_literal(3, 0x08, &block[offset..])?;
            offset += n_used;
            let (val, v_used) = decode_qpack_str_literal(7, 0x80, &block[offset..])?;
            offset += v_used;
            fields.push(HeaderField {
                name: name.to_ascii_lowercase(),
                value: val,
            });
        } else {
            bail!("post-base dynamic QPACK field unsupported (first={first:#04x})");
        }
    }

    Ok(fields)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConnectUdpRequest {
    pub authority: String,
    pub path: String,
    pub token_hex: String,
    pub role: String,
}

pub fn encode_connect_udp_request_frame(req: &ConnectUdpRequest) -> Result<Bytes> {
    let qpack = encode_qpack_headers(&[
        (":method", "CONNECT"),
        (":protocol", "connect-udp"),
        (":scheme", "https"),
        (":authority", &req.authority),
        (":path", &req.path),
        ("capsule-protocol", "?1"),
        ("x-qlink-token", &req.token_hex),
        ("x-qlink-role", &req.role),
    ])?;
    encode_h3_frame(H3_FRAME_HEADERS, &qpack)
}

pub fn is_valid_masque_udp_path(path: &str) -> bool {
    let trimmed = path.trim();
    trimmed.starts_with("/.well-known/masque/udp/")
        && trimmed.len() <= 512
        && !trimmed.bytes().any(|b| b.is_ascii_control() || b == b' ')
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MasquePeerRole {
    Host,
    Viewer,
}

pub fn parse_masque_role(role: &str) -> Option<MasquePeerRole> {
    match role.trim().to_ascii_lowercase().as_str() {
        "h" | "host" => Some(MasquePeerRole::Host),
        "v" | "viewer" => Some(MasquePeerRole::Viewer),
        _ => None,
    }
}

pub fn decode_connect_udp_request_headers(headers: &[HeaderField]) -> Result<ConnectUdpRequest> {
    let find = |k: &str| {
        headers
            .iter()
            .find(|h| h.name == k)
            .map(|h| h.value.as_str())
    };
    let method = find(":method").ok_or_else(|| anyhow!("missing :method"))?;
    if method != "CONNECT" {
        bail!("unsupported :method {method} (expected CONNECT)");
    }
    let protocol = find(":protocol").ok_or_else(|| anyhow!("missing :protocol"))?;
    if !protocol.eq_ignore_ascii_case("connect-udp") {
        bail!("unsupported :protocol {protocol} (expected connect-udp)");
    }
    let scheme = find(":scheme").ok_or_else(|| anyhow!("missing :scheme"))?;
    if scheme != "https" {
        bail!("unsupported :scheme {scheme} (expected https)");
    }
    if let Some(cp) = find("capsule-protocol") {
        if cp.trim() != "?1" {
            bail!("unsupported capsule-protocol header value: {cp}");
        }
    }
    let authority = find(":authority")
        .ok_or_else(|| anyhow!("missing :authority"))?
        .to_string();
    let path = find(":path")
        .ok_or_else(|| anyhow!("missing :path"))?
        .to_string();
    let token_hex = find("x-qlink-token")
        .ok_or_else(|| anyhow!("missing x-qlink-token"))?
        .trim()
        .to_string();
    let role = find("x-qlink-role")
        .unwrap_or("v")
        .trim()
        .to_string();
    Ok(ConnectUdpRequest {
        authority,
        path,
        token_hex,
        role,
    })
}

/// Reads the initial `HEADERS` frame on a server-accepted `CONNECT-UDP` bidirectional stream,
/// safely ignoring preceding unknown or GREASE frames (RFC 9114 §9).
pub async fn read_connect_udp_request(recv: &mut quinn::RecvStream) -> Result<ConnectUdpRequest> {
    for _ in 0..MAX_SKIPPED_CONTROL_FRAMES {
        let Some(frame) = read_h3_frame(recv, MAX_H3_CONTROL_FRAME_BYTES).await? else {
            bail!("MASQUE CONNECT-UDP stream closed before request HEADERS");
        };
        match frame.frame_type {
            H3_FRAME_HEADERS => {
                let fields = decode_qpack_headers(&frame.payload)?;
                return decode_connect_udp_request_headers(&fields);
            }
            H3_FRAME_DATA => {
                bail!("unexpected DATA frame before CONNECT-UDP request HEADERS");
            }
            _ => continue,
        }
    }
    bail!("too many non-HEADERS frames on MASQUE CONNECT-UDP request stream")
}

pub fn encode_connect_udp_response_frame(status: u16) -> Result<Bytes> {
    let status_str = status.to_string();
    let qpack = if status == 200 {
        encode_qpack_headers(&[(":status", &status_str), ("capsule-protocol", "?1")])?
    } else {
        encode_qpack_headers(&[(":status", &status_str)])?
    };
    encode_h3_frame(H3_FRAME_HEADERS, &qpack)
}

pub fn decode_connect_udp_response_status(headers: &[HeaderField]) -> Result<u16> {
    let status_str = headers
        .iter()
        .find(|h| h.name == ":status")
        .map(|h| h.value.as_str())
        .ok_or_else(|| anyhow!("missing :status in HTTP/3 response"))?;
    status_str
        .parse::<u16>()
        .map_err(|_| anyhow!("invalid :status value: {status_str}"))
}

pub fn decode_token_hex(token_hex: &str) -> Option<[u8; 16]> {
    let bytes = hex::decode(token_hex.trim()).ok()?;
    bytes.try_into().ok()
}

// ============================================================================
// RFC 9298 HTTP/3 Datagram Encapsulation
// ============================================================================

/// Encapsulates an inner E2EE QUIC packet in an RFC 9298 HTTP/3 Datagram:
/// `[VarInt(quarter_stream_id) | VarInt(0x00) | inner_quic_pkt]`.
pub fn wrap_masque_udp_datagram(quarter_stream_id: u64, inner_quic_pkt: &[u8]) -> Bytes {
    let q_len = varint_len(quarter_stream_id).unwrap_or(8);
    let mut out = BytesMut::with_capacity(q_len + 1 + inner_quic_pkt.len());
    let _ = encode_varint(quarter_stream_id, &mut out);
    out.put_u8(MASQUE_CONTEXT_ID_UDP as u8);
    out.extend_from_slice(inner_quic_pkt);
    out.freeze()
}

/// Unwraps an RFC 9298 HTTP/3 Datagram, returning `(quarter_stream_id, inner_quic_pkt)`.
/// Strictly enforces `Context ID == 0x00`.
pub fn unwrap_masque_udp_datagram(dgram: &[u8]) -> Option<(u64, &[u8])> {
    let (quarter_stream_id, n1) = decode_varint(dgram)?;
    let (context_id, n2) = decode_varint(&dgram[n1..])?;
    if context_id != MASQUE_CONTEXT_ID_UDP {
        return None;
    }
    Some((quarter_stream_id, &dgram[n1 + n2..]))
}

// ============================================================================
// Quinn Endpoint / Transport / TLS Config Helpers (Anti-Deadlock MTU & Fixed Bit)
// ============================================================================

/// Builds an `EndpointConfig` with `grease_quic_bit(false)` explicitly disabled so QUIC packets
/// always preserve the `0x40` Fixed Bit (or `0x80` Long Header) and remain 100% disjoint from
/// Qlink `0x03`/`0x05`/`0x06` envelopes.
pub fn masque_endpoint_config() -> quinn::EndpointConfig {
    let mut ep_cfg = quinn::EndpointConfig::default();
    ep_cfg.grease_quic_bit(false);
    ep_cfg
}

/// Builds the outer MASQUE `quinn::TransportConfig` with `initial_mtu(1352)` (anti-deadlock for
/// inner 1200B QUIC `Initial` packets), `min_mtu(1200)`, `MtuDiscoveryConfig` up to `1452`, and
/// 4 MiB datagram send/receive buffers.
pub fn masque_transport_config() -> Result<quinn::TransportConfig> {
    let mut transport = quinn::TransportConfig::default();
    transport.max_idle_timeout(Some(Duration::from_secs(30).try_into()?));
    transport.keep_alive_interval(Some(Duration::from_millis(2500)));
    transport.initial_mtu(MASQUE_INITIAL_MTU);
    transport.min_mtu(MASQUE_MIN_MTU);

    let mut mtu_cfg = quinn::MtuDiscoveryConfig::default();
    mtu_cfg
        .upper_bound(MASQUE_MAX_MTU)
        .interval(Duration::from_secs(600))
        .black_hole_cooldown(Duration::from_secs(60));
    transport.mtu_discovery_config(Some(mtu_cfg));

    transport.datagram_receive_buffer_size(Some(MASQUE_DGRAM_BUF_BYTES));
    transport.datagram_send_buffer_size(MASQUE_DGRAM_BUF_BYTES);

    let mut bbr = quinn::congestion::BbrConfig::default();
    bbr.initial_window(512 * 1024);
    transport.congestion_controller_factory(Arc::new(bbr));
    Ok(transport)
}

/// Versioned, publicly shareable TLS key identity from the *actual* listener
/// certificate. Ed25519 preserves the existing pinned-key API; the DER form
/// also supports legitimate configured RSA/ECDSA keys without weakening trust.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MasqueRelayPin {
    Ed25519([u8; 32]),
    SpkiDer(Vec<u8>),
}

const MAX_RELAY_SPKI_DER_BYTES: usize = 4096;

impl MasqueRelayPin {
    pub fn from_certificate(cert: &CertificateDer<'_>) -> Result<Self> {
        if let Some(key) = crate::identity::extract_ed25519_pubkey_from_cert(cert.as_ref()) {
            return Ok(Self::Ed25519(key));
        }
        let parsed = rustls::server::ParsedCertificate::try_from(cert)
            .context("parse MASQUE listener certificate")?;
        let spki = parsed.subject_public_key_info();
        let bytes = spki.as_ref().to_vec();
        if bytes.len() > MAX_RELAY_SPKI_DER_BYTES {
            bail!("MASQUE listener SPKI exceeds the grant size bound");
        }
        Ok(Self::SpkiDer(bytes))
    }

    pub fn to_grant_fields(&self) -> (u32, Vec<u8>) {
        match self {
            Self::Ed25519(key) => (1, key.to_vec()),
            Self::SpkiDer(der) => (2, der.clone()),
        }
    }

    /// Missing pin is a *different* trust mode (normal WebPKI), not invalid pin
    /// fallback. Explicit malformed/unknown versions fail closed.
    pub fn from_grant_fields(version: u32, pin: &[u8]) -> Result<Option<Self>> {
        match version {
            0 if pin.is_empty() => Ok(None),
            1 if pin.len() == 32 => Ok(Some(Self::Ed25519(pin.try_into().unwrap()))),
            2 if (16..=MAX_RELAY_SPKI_DER_BYTES).contains(&pin.len()) && pin.first() == Some(&0x30) =>
                Ok(Some(Self::SpkiDer(pin.to_vec()))),
            _ => bail!("invalid or unsupported MASQUE relay pin version/length"),
        }
    }

    fn matches_certificate(&self, cert: &CertificateDer<'_>) -> bool {
        match self {
            Self::Ed25519(expected) =>
                crate::identity::extract_ed25519_pubkey_from_cert(cert.as_ref()) == Some(*expected),
            Self::SpkiDer(expected) => rustls::server::ParsedCertificate::try_from(cert)
                .is_ok_and(|parsed| parsed.subject_public_key_info().as_ref() == expected.as_slice()),
        }
    }
}

/// The bearer grant must still be live immediately before CONNECT-UDP HEADERS.
/// Existing already-authorized sessions keep their normal lifetime policy.
pub fn validate_masque_grant_expiry(expires_at_unix: u64, now_unix: u64) -> Result<()> {
    if expires_at_unix <= now_unix { bail!("MASQUE grant expired or missing expiry"); }
    Ok(())
}

fn now_unix_seconds() -> Result<u64> {
    Ok(SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs())
}

#[derive(Debug)]
struct MasqueServerCertVerifier {
    expected_pin: MasqueRelayPin,
    provider: Arc<rustls::crypto::CryptoProvider>,
}

impl ServerCertVerifier for MasqueServerCertVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, TlsError> {
        if !self.expected_pin.matches_certificate(end_entity) {
            return Err(TlsError::InvalidCertificate(
                rustls::CertificateError::ApplicationVerificationFailure,
            ));
        }
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, TlsError> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, TlsError> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        vec![
            SignatureScheme::ED25519,
            SignatureScheme::ECDSA_NISTP256_SHA256,
            SignatureScheme::ECDSA_NISTP384_SHA384,
            SignatureScheme::RSA_PSS_SHA256,
            SignatureScheme::RSA_PSS_SHA384,
            SignatureScheme::RSA_PSS_SHA512,
            SignatureScheme::RSA_PKCS1_SHA256,
        ]
    }
}

/// Existing raw Ed25519 pinned API. Absence now means ordinary WebPKI, never
/// "accept arbitrary certificate".
pub fn masque_client_config(
    expected_ed25519_pubkey: Option<[u8; 32]>,
) -> Result<quinn::ClientConfig> {
    masque_client_config_for_pin(expected_ed25519_pubkey.map(MasqueRelayPin::Ed25519))
}

fn masque_client_config_for_pin(pin: Option<MasqueRelayPin>) -> Result<quinn::ClientConfig> {
    let roots = rustls::RootCertStore::from_iter(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    masque_client_config_for_trust(pin, roots)
}

fn masque_client_config_for_trust(
    pin: Option<MasqueRelayPin>, roots: rustls::RootCertStore,
) -> Result<quinn::ClientConfig> {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let builder = rustls::ClientConfig::builder_with_provider(provider.clone())
        .with_protocol_versions(&[&rustls::version::TLS13])?;
    let mut tls = match pin {
        Some(expected_pin) => builder.dangerous()
            .with_custom_certificate_verifier(Arc::new(MasqueServerCertVerifier {
                expected_pin, provider,
            }))
            .with_no_client_auth(),
        None => builder.with_root_certificates(roots).with_no_client_auth(),
    };
    tls.alpn_protocols = vec![ALPN_H3.to_vec()];

    let quic_crypto = quinn::crypto::rustls::QuicClientConfig::try_from(tls)?;
    let mut cfg = quinn::ClientConfig::new(Arc::new(quic_crypto));
    cfg.transport_config(Arc::new(masque_transport_config()?));
    Ok(cfg)
}

pub fn generate_masque_self_signed_cert() -> Result<(CertificateDer<'static>, PrivateKeyDer<'static>)> {
    const ED25519_PKCS8_PREFIX: [u8; 16] = [
        0x30, 0x2e, 0x02, 0x01, 0x00, 0x30, 0x05, 0x06,
        0x03, 0x2b, 0x65, 0x70, 0x04, 0x22, 0x04, 0x20,
    ];
    let signing_key = SigningKey::generate(&mut OsRng);
    let mut pkcs8 = Vec::with_capacity(48);
    pkcs8.extend_from_slice(&ED25519_PKCS8_PREFIX);
    pkcs8.extend_from_slice(&signing_key.to_bytes());
    let key_pair = KeyPair::from_pkcs8_der_and_sign_algo(
        &PrivatePkcs8KeyDer::from(pkcs8.clone()),
        &PKCS_ED25519,
    )
    .context("build MASQUE Ed25519 KeyPair")?;
    let params = CertificateParams::new(vec!["masque.qlink.local".into(), "localhost".into()])?;
    let cert = params.self_signed(&key_pair)?;
    Ok((
        CertificateDer::from(cert.der().to_vec()),
        PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(pkcs8)),
    ))
}

pub fn masque_server_config_with_cert(
    cert: CertificateDer<'static>,
    key: PrivateKeyDer<'static>,
) -> Result<quinn::ServerConfig> {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut tls = rustls::ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .with_no_client_auth()
        .with_single_cert(vec![cert], key)?;
    tls.alpn_protocols = vec![ALPN_H3.to_vec()];

    let quic_crypto = quinn::crypto::rustls::QuicServerConfig::try_from(tls)?;
    let mut cfg = quinn::ServerConfig::with_crypto(Arc::new(quic_crypto));
    cfg.transport_config(Arc::new(masque_transport_config()?));
    Ok(cfg)
}

pub fn masque_server_config_self_signed() -> Result<quinn::ServerConfig> {
    let (config, _) = masque_server_config_self_signed_with_pin()?;
    Ok(config)
}

/// Generate one identity and derive the public pin from exactly the certificate
/// passed to Rustls, never generate a separate certificate for the pin.
pub fn masque_server_config_self_signed_with_pin() -> Result<(quinn::ServerConfig, MasqueRelayPin)> {
    let (cert, key) = generate_masque_self_signed_cert()?;
    let pin = MasqueRelayPin::from_certificate(&cert)?;
    Ok((masque_server_config_with_cert(cert, key)?, pin))
}

// ============================================================================
// Client Tunnel Handle (`MasqueRelayHandle`)
// ============================================================================

/// Validate the real grant authority as the TLS reference name. An IP literal
/// must match an IP SAN under WebPKI; never substitute a synthetic DNS name.
fn masque_reference_name(authority: &str) -> Result<String> {
    let raw = authority.trim();
    if raw.is_empty() || raw.chars().any(|c| c.is_whitespace() || matches!(c, '/' | '\\' | '@' | '?' | '#')) {
        bail!("invalid MASQUE authority");
    }
    let host = if let Ok(sa) = raw.parse::<SocketAddr>() {
        if sa.port() == 0 { bail!("invalid MASQUE authority port"); }
        sa.ip().to_string()
    } else if let Ok(ip) = raw.parse::<IpAddr>() {
        ip.to_string()
    } else if let Some(bracketed) = raw.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
        bracketed.parse::<IpAddr>().context("invalid MASQUE bracketed address")?.to_string()
    } else if let Some((name, port)) = raw.rsplit_once(':') {
        if name.contains(':') || port.parse::<u16>().ok().filter(|p| *p != 0).is_none() {
            bail!("invalid MASQUE authority port");
        }
        name.to_string()
    } else {
        raw.to_string()
    };
    ServerName::try_from(host.clone()).map_err(|_| anyhow!("invalid MASQUE TLS reference name"))?;
    Ok(host)
}

struct ConnectCleanupGuard {
    endpoint: Option<quinn::Endpoint>,
    abort_handles: Vec<tokio::task::AbortHandle>,
}

impl ConnectCleanupGuard {
    fn new(endpoint: quinn::Endpoint) -> Self {
        Self {
            endpoint: Some(endpoint),
            abort_handles: Vec::new(),
        }
    }

    fn push_abort(&mut self, handle: tokio::task::AbortHandle) {
        self.abort_handles.push(handle);
    }

    fn disarm(&mut self) -> (quinn::Endpoint, Vec<tokio::task::AbortHandle>) {
        let ep = self
            .endpoint
            .take()
            .expect("ConnectCleanupGuard disarmed twice");
        let handles = std::mem::take(&mut self.abort_handles);
        (ep, handles)
    }
}

impl Drop for ConnectCleanupGuard {
    fn drop(&mut self) {
        for h in self.abort_handles.drain(..) {
            h.abort();
        }
        if let Some(ep) = self.endpoint.take() {
            ep.close(0u32.into(), b"masque_aborted");
        }
    }
}

struct MasqueRelayInner {
    endpoint: quinn::Endpoint,
    conn: quinn::Connection,
    server_addr: SocketAddr,
    quarter_stream_id: u64,
    _ctrl_send: Mutex<Option<quinn::SendStream>>,
    _req_send: Mutex<Option<quinn::SendStream>>,
    abort_handles: Mutex<Vec<tokio::task::AbortHandle>>,
}

impl Drop for MasqueRelayInner {
    fn drop(&mut self) {
        if let Ok(mut handles) = self.abort_handles.lock() {
            for h in handles.drain(..) {
                h.abort();
            }
        }
        self.conn.close(0u32.into(), b"masque_closed");
        self.endpoint.close(0u32.into(), b"masque_closed");
    }
}

/// Active RFC 9298 MASQUE `CONNECT-UDP` tunnel handle over an outer `h3` QUIC connection.
///
/// Inner E2EE QUIC packets are encapsulated with `[VarInt(quarter_stream_id) | VarInt(0x00)]`
/// and transmitted via QUIC `DATAGRAM` frames without TCP head-of-line blocking.
#[derive(Clone)]
pub struct MasqueRelayHandle {
    inner: Arc<MasqueRelayInner>,
}

impl std::fmt::Debug for MasqueRelayHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MasqueRelayHandle")
            .field("server_addr", &self.inner.server_addr)
            .field("quarter_stream_id", &self.inner.quarter_stream_id)
            .field("outer_max_dgram", &self.inner.conn.max_datagram_size())
            .finish()
    }
}

impl MasqueRelayHandle {
    /// Connects to a MASQUE `h3` relay endpoint, performs HTTP/3 `SETTINGS` + `CONNECT-UDP`
    /// negotiation, and optionally pumps inbound unwrapped inner QUIC datagrams into `inbound_tx`.
    pub async fn connect(
        server_addr: SocketAddr,
        authority: &str,
        session_token: [u8; 16],
        role: char,
        connect_timeout: Duration,
        inbound_tx: Option<mpsc::Sender<Vec<u8>>>,
    ) -> Result<Self> {
        Self::connect_with_pinned_key(
            server_addr,
            authority,
            session_token,
            role,
            connect_timeout,
            inbound_tx,
            None,
        )
        .await
    }

    /// Same as connect, optionally pinning the MASQUE relay Ed25519 key.
    /// No explicit pin means strict WebPKI.
    pub async fn connect_with_pinned_key(
        server_addr: SocketAddr,
        authority: &str,
        session_token: [u8; 16],
        role: char,
        connect_timeout: Duration,
        inbound_tx: Option<mpsc::Sender<Vec<u8>>>,
        expected_ed25519_pubkey: Option<[u8; 32]>,
    ) -> Result<Self> {
        Self::connect_with_relay_pin(server_addr, authority, session_token, role,
            connect_timeout, inbound_tx, expected_ed25519_pubkey.map(MasqueRelayPin::Ed25519)).await
    }

    /// Direct caller with an explicit trusted pin, or ordinary WebPKI when absent.
    pub async fn connect_with_relay_pin(
        server_addr: SocketAddr,
        authority: &str,
        session_token: [u8; 16],
        role: char,
        connect_timeout: Duration,
        inbound_tx: Option<mpsc::Sender<Vec<u8>>>,
        pin: Option<MasqueRelayPin>,
    ) -> Result<Self> {
        Self::connect_with_trust(server_addr, authority, session_token, role,
            connect_timeout, inbound_tx, pin, None).await
    }

    /// Production grant-backed dial. Check expiry before opening a socket and
    /// again after authenticated TLS, immediately before sending the bearer token.
    pub async fn connect_with_grant_pin(
        server_addr: SocketAddr,
        authority: &str,
        session_token: [u8; 16],
        role: char,
        connect_timeout: Duration,
        inbound_tx: Option<mpsc::Sender<Vec<u8>>>,
        pin: Option<MasqueRelayPin>,
        expires_at_unix: u64,
    ) -> Result<Self> {
        Self::connect_with_trust(server_addr, authority, session_token, role,
            connect_timeout, inbound_tx, pin, Some(expires_at_unix)).await
    }

    async fn connect_with_trust(
        server_addr: SocketAddr,
        authority: &str,
        session_token: [u8; 16],
        role: char,
        connect_timeout: Duration,
        inbound_tx: Option<mpsc::Sender<Vec<u8>>>,
        pin: Option<MasqueRelayPin>,
        expires_at_unix: Option<u64>,
    ) -> Result<Self> {
        if let Some(expiry) = expires_at_unix {
            validate_masque_grant_expiry(expiry, now_unix_seconds()?)?;
        }
        let reference_authority = if authority.trim().is_empty() { server_addr.to_string() } else { authority.trim().to_string() };
        let reference_name = masque_reference_name(&reference_authority)?;
        tokio::time::timeout(connect_timeout, async {
            let bind_addr: SocketAddr = if server_addr.is_ipv4() {
                SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0)
            } else {
                SocketAddr::new(IpAddr::V6(Ipv6Addr::UNSPECIFIED), 0)
            };
            let std_sock = std::net::UdpSocket::bind(bind_addr)
                .with_context(|| format!("bind MASQUE client UDP socket on {bind_addr}"))?;
            std_sock.set_nonblocking(true)?;
            let runtime = quinn::default_runtime()
                .ok_or_else(|| anyhow!("no Tokio runtime available for MASQUE client"))?;
            let mut endpoint = quinn::Endpoint::new(
                masque_endpoint_config(),
                None,
                std_sock,
                runtime,
            )?;
            endpoint.set_default_client_config(masque_client_config_for_pin(pin)?);
            let mut cleanup_guard = ConnectCleanupGuard::new(endpoint.clone());

            let conn = endpoint
                .connect(server_addr, &reference_name)
                .context("start MASQUE QUIC connect")?
                .await
                .context("MASQUE QUIC handshake failed")?;

            let outer_max = conn
                .max_datagram_size()
                .ok_or_else(|| anyhow!("MASQUE peer did not negotiate RFC 9221 DATAGRAM"))?;
            if outer_max < MASQUE_MIN_MTU as usize + 2 {
                tracing::warn!(
                    outer_max,
                    "MASQUE outer max_datagram_size below 1202B; inner MTU will be clamped"
                );
            }

            // 1) Open HTTP/3 control stream (0x00) + send SETTINGS; keep ctrl_send alive in MasqueRelayInner.
            let mut ctrl_send = conn
                .open_uni()
                .await
                .context("open MASQUE H3 control stream")?;
            let ctrl_init = encode_h3_control_stream_init();
            ctrl_send
                .write_all(&ctrl_init)
                .await
                .context("write MASQUE H3 control stream SETTINGS")?;

            // 2) Spawn peer uni-stream acceptor (captures peer SETTINGS & drains QPACK/GREASE).
            let (settings_tx, settings_rx) = oneshot::channel::<Result<H3Settings>>();
            let settings_tx_slot = Arc::new(Mutex::new(Some(settings_tx)));
            let uni_conn = conn.clone();
            let uni_task = tokio::spawn(async move {
                let slot = settings_tx_slot;
                while let Ok(recv) = uni_conn.accept_uni().await {
                    tokio::spawn(process_peer_uni_stream(recv, Some(slot.clone())));
                }
            });
            cleanup_guard.push_abort(uni_task.abort_handle());

            // 3) Open CONNECT-UDP bidirectional stream and send HEADERS.
            let (mut req_send, mut req_recv) = conn
                .open_bi()
                .await
                .context("open MASQUE CONNECT-UDP stream")?;
            let quarter_stream_id = req_send.id().index();
            let auth_hdr = if authority.trim().is_empty() {
                server_addr.to_string()
            } else {
                authority.trim().to_string()
            };
            if let Some(expiry) = expires_at_unix {
                validate_masque_grant_expiry(expiry, now_unix_seconds()?)?;
            }
            let req_frame = encode_connect_udp_request_frame(&ConnectUdpRequest {
                authority: auth_hdr,
                path: MASQUE_DEFAULT_PATH.to_string(),
                token_hex: hex::encode(session_token),
                role: role.to_string(),
            })?;
            if let Some(expiry) = expires_at_unix {
                validate_masque_grant_expiry(expiry, now_unix_seconds()?)?;
            }
            req_send
                .write_all(&req_frame)
                .await
                .context("write MASQUE CONNECT-UDP HEADERS")?;

            // 4) Fail-fast wait for peer SETTINGS and :status=200 via `try_join!`.
            let (peer_settings, status) = tokio::try_join!(
                async {
                    let s = settings_rx
                        .await
                        .map_err(|_| anyhow!("peer closed before sending HTTP/3 SETTINGS"))??;
                    if !s.h3_datagram {
                        bail!("MASQUE server did not advertise SETTINGS_H3_DATAGRAM=1");
                    }
                    if !s.enable_connect_protocol {
                        bail!("MASQUE server did not advertise SETTINGS_ENABLE_CONNECT_PROTOCOL=1");
                    }
                    Ok(s)
                },
                async {
                    let status = read_connect_udp_response_status(&mut req_recv).await?;
                    if status != 200 {
                        bail!("MASQUE CONNECT-UDP rejected with HTTP/3 status {status}");
                    }
                    Ok(status)
                }
            )?;
            let _ = (peer_settings, status);

            // 5) Monitor CONNECT-UDP recv stream without dropping critical `ctrl_send` / `req_send`.
            let watch_conn = conn.clone();
            let tunnel_watch_task = tokio::spawn(async move {
                let mut buf = [0u8; 256];
                tokio::select! {
                    _ = watch_conn.closed() => {}
                    _ = async {
                        while let Ok(Some(_)) = req_recv.read(&mut buf).await {}
                    } => {
                        watch_conn.close(0u32.into(), b"connect_udp_closed");
                    }
                }
            });
            cleanup_guard.push_abort(tunnel_watch_task.abort_handle());

            if let Some(tx) = inbound_tx {
                let rx_conn = conn.clone();
                let pump = tokio::spawn(async move {
                    while let Ok(dgram) = rx_conn.read_datagram().await {
                        if let Some((qsid, inner)) = unwrap_masque_udp_datagram(&dgram) {
                            if qsid == quarter_stream_id && !inner.is_empty() {
                                match tx.try_send(inner.to_vec()) {
                                    Ok(()) | Err(mpsc::error::TrySendError::Full(_)) => {}
                                    Err(mpsc::error::TrySendError::Closed(_)) => {
                                        rx_conn.close(0u32.into(), b"inbound_closed");
                                        break;
                                    }
                                }
                            }
                        }
                    }
                });
                cleanup_guard.push_abort(pump.abort_handle());
            }

            let (ep, abort_handles) = cleanup_guard.disarm();
            Ok(Self {
                inner: Arc::new(MasqueRelayInner {
                    endpoint: ep,
                    conn,
                    server_addr,
                    quarter_stream_id,
                    _ctrl_send: Mutex::new(Some(ctrl_send)),
                    _req_send: Mutex::new(Some(req_send)),
                    abort_handles: Mutex::new(abort_handles),
                }),
            })
        })
        .await
        .map_err(|_| anyhow!("MASQUE CONNECT-UDP connect timeout ({connect_timeout:?})"))?
    }

    /// Sends one inner E2EE QUIC datagram over the active RFC 9298 MASQUE tunnel.
    pub fn try_send_inner_datagram(&self, inner_quic_pkt: &[u8]) -> io::Result<()> {
        let wrapped = wrap_masque_udp_datagram(self.inner.quarter_stream_id, inner_quic_pkt);
        self.inner.conn.send_datagram(wrapped).map_err(|e| match e {
            quinn::SendDatagramError::TooLarge => {
                io::Error::new(io::ErrorKind::InvalidInput, format!("MASQUE datagram too large: {e}"))
            }
            quinn::SendDatagramError::UnsupportedByPeer | quinn::SendDatagramError::Disabled => {
                io::Error::new(io::ErrorKind::Unsupported, format!("MASQUE datagram disabled: {e}"))
            }
            quinn::SendDatagramError::ConnectionLost(err) => {
                io::Error::new(io::ErrorKind::ConnectionReset, format!("MASQUE connection lost: {err}"))
            }
        })
    }

    /// Receives one unwrapped inner E2EE QUIC datagram directly (used when `inbound_tx` is `None`).
    pub async fn recv_inner_datagram(&self) -> Result<Vec<u8>> {
        loop {
            let dgram = self
                .inner
                .conn
                .read_datagram()
                .await
                .context("MASQUE outer read_datagram failed")?;
            if let Some((qsid, inner)) = unwrap_masque_udp_datagram(&dgram) {
                if qsid == self.inner.quarter_stream_id && !inner.is_empty() {
                    return Ok(inner.to_vec());
                }
            }
        }
    }

    /// Strict inner datagram upper bound (`<= masque_conn.max_datagram_size() - 2`, accounting
    /// for `[VarInt(quarter_stream_id) | VarInt(0x00)]`) so inner packets never trigger `TooLarge`.
    pub fn effective_inner_max_datagram_size(&self) -> usize {
        let outer_max = self
            .inner
            .conn
            .max_datagram_size()
            .unwrap_or(MASQUE_MIN_MTU as usize);
        let prefix_len = varint_len(self.inner.quarter_stream_id).unwrap_or(8) + 1;
        outer_max.saturating_sub(prefix_len.max(2))
    }

    pub fn outer_max_datagram_size(&self) -> Option<usize> {
        self.inner.conn.max_datagram_size()
    }

    pub fn quarter_stream_id(&self) -> u64 {
        self.inner.quarter_stream_id
    }

    pub fn server_addr(&self) -> SocketAddr {
        self.inner.server_addr
    }

    pub fn rtt(&self) -> Duration {
        self.inner.conn.rtt()
    }

    pub fn connection(&self) -> &quinn::Connection {
        &self.inner.conn
    }

    pub fn is_closed(&self) -> bool {
        self.inner.conn.close_reason().is_some()
    }

    pub fn close(&self) {
        if let Ok(mut handles) = self.inner.abort_handles.lock() {
            for h in handles.drain(..) {
                h.abort();
            }
        }
        self.inner.conn.close(0u32.into(), b"masque_closed");
        self.inner.endpoint.close(0u32.into(), b"masque_closed");
    }
}

async fn read_connect_udp_response_status(recv: &mut quinn::RecvStream) -> Result<u16> {
    for _ in 0..MAX_SKIPPED_CONTROL_FRAMES {
        let Some(frame) = read_h3_frame(recv, MAX_H3_CONTROL_FRAME_BYTES).await? else {
            bail!("MASQUE CONNECT-UDP stream closed before response HEADERS");
        };
        if frame.frame_type == H3_FRAME_HEADERS {
            let fields = decode_qpack_headers(&frame.payload)?;
            return decode_connect_udp_response_status(&fields);
        }
        // RFC 9114 §9: ignore unknown / GREASE frames on request stream.
    }
    bail!("too many non-HEADERS frames on MASQUE CONNECT-UDP response stream")
}

// ============================================================================
// Unit Tests
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    struct RelayModeEnvGuard {
        prev: Option<std::ffi::OsString>,
    }

    impl RelayModeEnvGuard {
        fn set(val: Option<&str>) -> Self {
            let prev = std::env::var_os("QLINK_RELAY_MODE");
            match val {
                Some(v) => std::env::set_var("QLINK_RELAY_MODE", v),
                None => std::env::remove_var("QLINK_RELAY_MODE"),
            }
            Self { prev }
        }
    }

    impl Drop for RelayModeEnvGuard {
        fn drop(&mut self) {
            match self.prev.take() {
                Some(v) => std::env::set_var("QLINK_RELAY_MODE", v),
                None => std::env::remove_var("QLINK_RELAY_MODE"),
            }
        }
    }

    #[test]
    fn relay_mode_kill_switch_switches_realtime_without_oncelock() {
        let _lock = crate::ENV_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _guard = RelayModeEnvGuard::set(None);
        assert_eq!(relay_mode_from_env(), RelayMode::Auto);
        assert!(relay_mode_from_env().allows_masque());
        assert!(relay_mode_from_env().allows_udp_legacy());

        {
            let _g = RelayModeEnvGuard::set(Some("ws_only"));
            assert_eq!(relay_mode_from_env(), RelayMode::WsOnly);
            assert!(relay_mode_from_env().is_ws_only());
            assert!(!relay_mode_from_env().allows_masque());
            assert!(!relay_mode_from_env().allows_udp_legacy());
        }
        assert_eq!(relay_mode_from_env(), RelayMode::Auto);

        {
            let _g = RelayModeEnvGuard::set(Some(" UDP_LEGACY "));
            assert_eq!(relay_mode_from_env(), RelayMode::UdpLegacy);
            assert!(!relay_mode_from_env().allows_masque());
            assert!(relay_mode_from_env().allows_udp_legacy());
        }
        assert_eq!(relay_mode_from_env(), RelayMode::Auto);
    }

    #[test]
    fn quic_varint_roundtrips_all_widths() {
        let cases = [
            (0u64, 1usize),
            (63, 1),
            (64, 2),
            (16_383, 2),
            (16_384, 4),
            ((1 << 30) - 1, 4),
            (1 << 30, 8),
            (MAX_QUIC_VARINT, 8),
        ];
        for (val, expected_len) in cases {
            let mut buf = BytesMut::new();
            encode_varint(val, &mut buf).unwrap();
            assert_eq!(buf.len(), expected_len, "val={val}");
            assert_eq!(varint_len(val), Some(expected_len));
            let (decoded, used) = decode_varint(&buf).unwrap();
            assert_eq!(decoded, val);
            assert_eq!(used, expected_len);
        }
        let mut overflow = BytesMut::new();
        assert!(encode_varint(MAX_QUIC_VARINT + 1, &mut overflow).is_err());
        assert!(decode_varint(&[]).is_none());
        assert!(decode_varint(&[0x40]).is_none());
        assert!(decode_varint(&[0x80, 0x00, 0x01]).is_none());
    }

    #[test]
    fn h3_control_stream_settings_roundtrip_and_ignore_grease_unknown() {
        let init = encode_h3_control_stream_init();
        let settings = decode_h3_control_stream_init(&init).unwrap();
        assert_eq!(settings.qpack_max_table_capacity, 0);
        assert_eq!(settings.qpack_blocked_streams, 0);
        assert!(settings.enable_connect_protocol);
        assert!(settings.h3_datagram);

        // Inject GREASE frame (0x21 + 0x1f*2 = 0x5f) before SETTINGS containing GREASE & unknown IDs.
        let mut custom_settings_payload = BytesMut::new();
        encode_varint(0x01, &mut custom_settings_payload).unwrap();
        encode_varint(0, &mut custom_settings_payload).unwrap();
        encode_varint(0x21, &mut custom_settings_payload).unwrap(); // GREASE setting
        encode_varint(999, &mut custom_settings_payload).unwrap();
        encode_varint(0x08, &mut custom_settings_payload).unwrap();
        encode_varint(1, &mut custom_settings_payload).unwrap();
        encode_varint(0x33, &mut custom_settings_payload).unwrap();
        encode_varint(1, &mut custom_settings_payload).unwrap();
        encode_varint(0x7777, &mut custom_settings_payload).unwrap(); // Unknown setting
        encode_varint(42, &mut custom_settings_payload).unwrap();

        let mut stream_bytes = BytesMut::new();
        encode_varint(H3_STREAM_CONTROL, &mut stream_bytes).unwrap();
        stream_bytes.extend_from_slice(&encode_h3_frame(0x5f, b"grease").unwrap());
        stream_bytes.extend_from_slice(
            &encode_h3_frame(H3_FRAME_SETTINGS, &custom_settings_payload).unwrap(),
        );

        let parsed = decode_h3_control_stream_init(&stream_bytes).unwrap();
        assert!(parsed.enable_connect_protocol);
        assert!(parsed.h3_datagram);
        assert_eq!(parsed.extra, vec![(0x21, 999), (0x7777, 42)]);
        assert!(is_h3_grease(0x21));
        assert!(is_h3_grease(0x5f));
        assert!(!is_h3_grease(H3_FRAME_SETTINGS));
    }

    #[test]
    fn qpack_connect_udp_request_and_response_roundtrip() {
        let token = [0xABu8; 16];
        let req = ConnectUdpRequest {
            authority: "8.156.41.13:443".into(),
            path: MASQUE_DEFAULT_PATH.into(),
            token_hex: hex::encode(token),
            role: "h".into(),
        };
        let frame_bytes = encode_connect_udp_request_frame(&req).unwrap();
        let (frame, consumed) = decode_h3_frame(&frame_bytes).unwrap();
        assert_eq!(consumed, frame_bytes.len());
        assert_eq!(frame.frame_type, H3_FRAME_HEADERS);

        let decoded_headers = decode_qpack_headers(&frame.payload).unwrap();
        let decoded_req = decode_connect_udp_request_headers(&decoded_headers).unwrap();
        assert_eq!(decoded_req, req);
        assert_eq!(decode_token_hex(&decoded_req.token_hex), Some(token));

        for status in [200u16, 403u16, 500u16] {
            let resp_bytes = encode_connect_udp_response_frame(status).unwrap();
            let (resp_frame, used) = decode_h3_frame(&resp_bytes).unwrap();
            assert_eq!(used, resp_bytes.len());
            assert_eq!(resp_frame.frame_type, H3_FRAME_HEADERS);
            let hdrs = decode_qpack_headers(&resp_frame.payload).unwrap();
            assert_eq!(decode_connect_udp_response_status(&hdrs).unwrap(), status);
        }
    }

    #[test]
    fn masque_udp_datagram_wrap_unwrap_enforces_context_id_zero() {
        let inner = b"\x40\x01\x02\x03inner-quic-packet";
        let wrapped = wrap_masque_udp_datagram(0, inner);
        assert_eq!(&wrapped[..2], &[0x00, 0x00]);
        assert_eq!(unwrap_masque_udp_datagram(&wrapped), Some((0, &inner[..])));

        let wrapped_qsid = wrap_masque_udp_datagram(300, inner);
        assert_eq!(
            unwrap_masque_udp_datagram(&wrapped_qsid),
            Some((300, &inner[..]))
        );

        // Non-zero Context ID MUST be rejected.
        let mut bad_ctx = BytesMut::new();
        encode_varint(0, &mut bad_ctx).unwrap();
        encode_varint(1, &mut bad_ctx).unwrap();
        bad_ctx.extend_from_slice(inner);
        assert!(unwrap_masque_udp_datagram(&bad_ctx).is_none());
    }

    #[tokio::test]
    async fn masque_webpki_validates_actual_dns_or_ip_with_local_ca_and_rejects_wrong_identity() {
        // A private *test-only* CA and an ECDSA leaf. Production keeps its normal
        // WebPKI roots; no permissive test verifier or external network.
        let ca_key=KeyPair::generate_for(&PKCS_ED25519).unwrap();
        let mut ca_params=CertificateParams::new(Vec::<String>::new()).unwrap();
        ca_params.is_ca=rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
        ca_params.key_usages=vec![rcgen::KeyUsagePurpose::KeyCertSign];
        let ca=ca_params.self_signed(&ca_key).unwrap();
        let leaf_key=KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).unwrap();
        let mut leaf_params=CertificateParams::new(vec!["masque.test".into(),"127.0.0.1".into()]).unwrap();
        leaf_params.extended_key_usages=vec![rcgen::ExtendedKeyUsagePurpose::ServerAuth];
        let leaf=leaf_params.signed_by(&leaf_key,&ca,&ca_key).unwrap();
        let server_cfg=masque_server_config_with_cert(
            leaf.der().clone(),PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(leaf_key.serialize_der())),
        ).unwrap();
        let server=quinn::Endpoint::server(server_cfg,"127.0.0.1:0".parse().unwrap()).unwrap();
        let addr=server.local_addr().unwrap();
        let worker=tokio::spawn(async move {
            while let Some(incoming)=server.accept().await {
                tokio::spawn(async move {
                    if let Ok(conn)=incoming.await {
                        let _=conn.closed().await;
                    }
                });
            }
        });
        let mut roots=rustls::RootCertStore::empty();
        roots.add(ca.der().clone()).unwrap();
        let local_ca_cfg=masque_client_config_for_trust(None,roots).unwrap();
        let mut client=quinn::Endpoint::client("127.0.0.1:0".parse().unwrap()).unwrap();
        client.set_default_client_config(local_ca_cfg);
        for authority in ["masque.test:443","127.0.0.1:443"] {
            let name=masque_reference_name(authority).unwrap();
            let conn=tokio::time::timeout(Duration::from_secs(3), client.connect(addr,&name).unwrap()).await.unwrap().unwrap();
            conn.close(0u32.into(),b"fixture");
        }
        let mismatch=tokio::time::timeout(Duration::from_secs(3),client.connect(addr,"wrong.test").unwrap()).await.unwrap();
        assert!(mismatch.is_err(),"trusted CA alone does not authorize a wrong hostname");
        client.set_default_client_config(masque_client_config(None).unwrap());
        let untrusted=tokio::time::timeout(Duration::from_secs(3),client.connect(addr,"masque.test").unwrap()).await.unwrap();
        assert!(untrusted.is_err(),"public trust store cannot silently trust this local private CA");
        worker.abort();
    }

    #[tokio::test]
    async fn masque_version2_spki_pin_authorizes_actual_non_ed25519_self_signed_connect_udp() {
        let key=KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).unwrap();
        let cert=CertificateParams::new(vec!["masque.test".into()]).unwrap().self_signed(&key).unwrap();
        let pin=MasqueRelayPin::from_certificate(cert.der()).unwrap();
        assert!(matches!(pin,MasqueRelayPin::SpkiDer(_)));
        let (version,bytes)=pin.to_grant_fields();
        assert_eq!(version,2);
        assert_eq!(MasqueRelayPin::from_grant_fields(version,&bytes).unwrap(),Some(pin.clone()));
        let cfg=masque_server_config_with_cert(cert.der().clone(),
            PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key.serialize_der()))).unwrap();
        let server=quinn::Endpoint::server(cfg,"127.0.0.1:0".parse().unwrap()).unwrap();
        let addr=server.local_addr().unwrap();
        let receipts=Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let count=receipts.clone();
        let server_task=tokio::spawn(async move {
            while let Some(incoming)=server.accept().await {
                let count=count.clone();
                tokio::spawn(async move {
                    let Ok(conn)=incoming.await else {return};
                    let Ok(mut ctrl)=conn.open_uni().await else {return};
                    if ctrl.write_all(&encode_h3_control_stream_init()).await.is_err(){return}
                    if let Ok(cli_uni)=conn.accept_uni().await {
                        let (tx,_rx)=oneshot::channel();
                        tokio::spawn(process_peer_uni_stream(cli_uni,Some(Arc::new(Mutex::new(Some(tx))))));
                    }
                    let Ok((mut req_send,mut req_recv))=conn.accept_bi().await else {return};
                    let Ok(Some(frame))=read_h3_frame(&mut req_recv,64*1024).await else {return};
                    if frame.frame_type != H3_FRAME_HEADERS {return}
                    let Ok(headers)=decode_qpack_headers(&frame.payload) else {return};
                    let Ok(req)=decode_connect_udp_request_headers(&headers) else {return};
                    if req.token_hex != hex::encode([0x72;16]) || req.role!="v" {return}
                    count.fetch_add(1,std::sync::atomic::Ordering::Relaxed);
                    let _=req_send.write_all(&encode_connect_udp_response_frame(200).unwrap()).await;
                    let _=conn.closed().await;
                    drop((ctrl,req_send,req_recv));
                });
            }
        });
        let mut wrong_der=bytes.clone();
        let last=wrong_der.len()-1;
        wrong_der[last]^=1;
        let wrong=MasqueRelayHandle::connect_with_relay_pin(addr,&addr.to_string(),[0x72;16],'v',
            Duration::from_secs(3),None,Some(MasqueRelayPin::SpkiDer(wrong_der))).await;
        assert!(wrong.is_err());
        assert_eq!(receipts.load(std::sync::atomic::Ordering::Relaxed),0);
        let expired=MasqueRelayHandle::connect_with_grant_pin(addr,&addr.to_string(),[0x72;16],'v',
            Duration::from_secs(3),None,Some(pin.clone()),0).await;
        assert!(expired.is_err());
        assert_eq!(receipts.load(std::sync::atomic::Ordering::Relaxed),0);
        let good=MasqueRelayHandle::connect_with_grant_pin(addr,&addr.to_string(),[0x72;16],'v',
            Duration::from_secs(3),None,Some(pin),u64::MAX).await.unwrap();
        assert_eq!(receipts.load(std::sync::atomic::Ordering::Relaxed),1);
        good.connection().close(0u32.into(),b"fixture");
        server_task.abort();
    }

    #[tokio::test]
    async fn masque_loopback_handshake_uni_grease_and_datagram_exchange() {
        let (server_cfg, server_pin) = masque_server_config_self_signed_with_pin().unwrap();
        let std_srv = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        std_srv.set_nonblocking(true).unwrap();
        let server_addr = std_srv.local_addr().unwrap();
        let runtime = quinn::default_runtime().unwrap();
        let server_ep = quinn::Endpoint::new(
            masque_endpoint_config(),
            Some(server_cfg),
            std_srv,
            runtime,
        )
        .unwrap();

        let token = [0x5Au8; 16];
        let expected_token_hex = hex::encode(token);

        let srv_task = tokio::spawn(async move {
            let incoming = server_ep.accept().await.unwrap();
            let conn = incoming.await.unwrap();

            // Send GREASE (0x21) + QPACK encoder (0x02) BEFORE server control stream (0x00)
            // to verify order-independent uni-stream handling and tolerance.
            let mut grease_uni = conn.open_uni().await.unwrap();
            let mut grease_hdr = BytesMut::new();
            encode_varint(0x21, &mut grease_hdr).unwrap();
            grease_hdr.extend_from_slice(b"grease-data");
            grease_uni.write_all(&grease_hdr).await.unwrap();

            let mut qpack_enc = conn.open_uni().await.unwrap();
            let mut enc_hdr = BytesMut::new();
            encode_varint(H3_STREAM_QPACK_ENCODER, &mut enc_hdr).unwrap();
            qpack_enc.write_all(&enc_hdr).await.unwrap();

            let mut srv_ctrl = conn.open_uni().await.unwrap();
            srv_ctrl
                .write_all(&encode_h3_control_stream_init())
                .await
                .unwrap();

            // Accept client control stream and CONNECT-UDP request stream.
            let cli_uni = conn.accept_uni().await.unwrap();
            let (tx, rx) = oneshot::channel();
            let slot = Arc::new(Mutex::new(Some(tx)));
            tokio::spawn(process_peer_uni_stream(cli_uni, Some(slot)));
            let cli_settings = rx.await.unwrap().unwrap();
            assert!(cli_settings.h3_datagram);
            assert!(cli_settings.enable_connect_protocol);

            let (mut req_send, mut req_recv) = conn.accept_bi().await.unwrap();
            let qsid = req_recv.id().index();
            let req_frame = read_h3_frame(&mut req_recv, 64 * 1024).await.unwrap().unwrap();
            assert_eq!(req_frame.frame_type, H3_FRAME_HEADERS);
            let hdrs = decode_qpack_headers(&req_frame.payload).unwrap();
            let parsed_req = decode_connect_udp_request_headers(&hdrs).unwrap();
            assert_eq!(parsed_req.token_hex, expected_token_hex);

            req_send
                .write_all(&encode_connect_udp_response_frame(200).unwrap())
                .await
                .unwrap();

            // Echo one inner 1200-byte QUIC-like Initial datagram back to client.
            let dgram = conn.read_datagram().await.unwrap();
            let (rx_qsid, inner) = unwrap_masque_udp_datagram(&dgram).unwrap();
            assert_eq!(rx_qsid, qsid);
            assert_eq!(inner.len(), 1200);
            assert_eq!(inner[0] & 0x40, 0x40);
            conn.send_datagram(wrap_masque_udp_datagram(rx_qsid, inner))
                .unwrap();

            let _ = tokio::time::timeout(Duration::from_secs(2), conn.closed()).await;
            drop((srv_ctrl, qpack_enc, grease_uni, req_send, req_recv));
            server_ep.close(0u32.into(), b"done");
        });

        let handle = MasqueRelayHandle::connect_with_relay_pin(
            server_addr,
            &server_addr.to_string(),
            token,
            'v',
            Duration::from_secs(3),
            None,
            Some(server_pin.clone()),
        )
        .await
        .unwrap();

        let eff_max = handle.effective_inner_max_datagram_size();
        let outer_max = handle.outer_max_datagram_size().unwrap();
        assert!(eff_max <= outer_max - 2);
        assert!(
            eff_max >= 1200,
            "initial_mtu(1352) must allow >=1200B inner Initial (eff_max={eff_max}, outer_max={outer_max})"
        );

        let mut initial_like = vec![0xC0u8; 1200];
        initial_like[1..5].copy_from_slice(b"QLNK");
        handle.try_send_inner_datagram(&initial_like).unwrap();
        let echoed = tokio::time::timeout(Duration::from_secs(2), handle.recv_inner_datagram())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(echoed, initial_like);

        handle.close();
        let _ = srv_task.await;
    }

    #[test]
    fn masque_reference_name_uses_real_ipv4_ipv6_or_dns_and_rejects_malformed() {
        assert!(masque_reference_name("").is_err());
        assert_eq!(masque_reference_name("127.0.0.1:443").unwrap(), "127.0.0.1");
        assert_eq!(masque_reference_name("192.0.2.5").unwrap(), "192.0.2.5");
        assert_eq!(masque_reference_name("[::1]:443").unwrap(), "::1");
        assert_eq!(masque_reference_name("[2001:db8::1]:443").unwrap(), "2001:db8::1");
        assert_eq!(masque_reference_name("2001:db8::1").unwrap(), "2001:db8::1");
        assert_eq!(masque_reference_name("edge.example.invalid:443").unwrap(), "edge.example.invalid");
        assert!(masque_reference_name("user@edge.example.invalid:443").is_err());
        assert!(masque_reference_name("edge.example.invalid:0").is_err());
        assert!(masque_reference_name("edge.example.invalid:443/path").is_err());
    }

    #[test]
    fn masque_path_and_role_validation_works() {
        assert!(is_valid_masque_udp_path(MASQUE_DEFAULT_PATH));
        assert!(is_valid_masque_udp_path("/.well-known/masque/udp/10.0.0.1/443/"));
        assert!(!is_valid_masque_udp_path("/ws-relay"));
        assert!(!is_valid_masque_udp_path("/.well-known/masque/udp/bad path"));
        assert!(!is_valid_masque_udp_path("/.well-known/masque/udp/bad\npath"));

        assert_eq!(parse_masque_role("h"), Some(MasquePeerRole::Host));
        assert_eq!(parse_masque_role(" H "), Some(MasquePeerRole::Host));
        assert_eq!(parse_masque_role("v"), Some(MasquePeerRole::Viewer));
        assert_eq!(parse_masque_role("viewer"), Some(MasquePeerRole::Viewer));
        assert_eq!(parse_masque_role("unknown"), None);
    }

    #[tokio::test]
    async fn connect_reject_status_403_fails_fast_and_inbound_drop_closes_conn() {
        let (server_cfg, server_pin) = masque_server_config_self_signed_with_pin().unwrap();
        let std_srv = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        std_srv.set_nonblocking(true).unwrap();
        let server_addr = std_srv.local_addr().unwrap();
        let runtime = quinn::default_runtime().unwrap();
        let server_ep = quinn::Endpoint::new(
            masque_endpoint_config(),
            Some(server_cfg),
            std_srv,
            runtime,
        )
        .unwrap();

        let srv_ep_clone = server_ep.clone();
        let srv_task = tokio::spawn(async move {
            // Conn 1: send 403 immediately WITHOUT sending server SETTINGS -> client must fail-fast.
            let c1 = srv_ep_clone.accept().await.unwrap().await.unwrap();
            let (mut s1, _r1) = c1.accept_bi().await.unwrap();
            s1.write_all(&encode_connect_udp_response_frame(403).unwrap())
                .await
                .unwrap();
            let _ = tokio::time::timeout(Duration::from_millis(500), c1.closed()).await;

            // Conn 2: accept 200 and wait for client pump to close connection when rx drops.
            let c2 = srv_ep_clone.accept().await.unwrap().await.unwrap();
            let mut srv_ctrl = c2.open_uni().await.unwrap();
            srv_ctrl
                .write_all(&encode_h3_control_stream_init())
                .await
                .unwrap();
            let (mut s2, mut r2) = c2.accept_bi().await.unwrap();
            let qsid = r2.id().index();
            let req = read_connect_udp_request(&mut r2).await.unwrap();
            assert_eq!(req.role, "h");
            s2.write_all(&encode_connect_udp_response_frame(200).unwrap())
                .await
                .unwrap();
            tokio::time::sleep(Duration::from_millis(40)).await;
            let _ = c2.send_datagram(wrap_masque_udp_datagram(qsid, b"\x40hello"));
            let closed = tokio::time::timeout(Duration::from_secs(2), c2.closed()).await;
            assert!(closed.is_ok(), "dropping inbound_rx must close MASQUE conn promptly");
            drop((srv_ctrl, s2, r2));
            srv_ep_clone.close(0u32.into(), b"done");
        });

        let t0 = std::time::Instant::now();
        let err = MasqueRelayHandle::connect_with_relay_pin(
            server_addr,
            &server_addr.to_string(),
            [0x11; 16],
            'v',
            Duration::from_secs(5),
            None,
            Some(server_pin.clone()),
        )
        .await
        .unwrap_err();
        assert!(
            t0.elapsed() < Duration::from_secs(2),
            "403 rejection must fail-fast instead of waiting 5s timeout (err={err})"
        );

        let (in_tx, in_rx) = mpsc::channel(8);
        let handle = MasqueRelayHandle::connect_with_relay_pin(
            server_addr,
            &server_addr.to_string(),
            [0x22; 16],
            'h',
            Duration::from_secs(3),
            Some(in_tx),
            Some(server_pin),
        )
        .await
        .unwrap();
        drop(in_rx);
        let _ = tokio::time::timeout(Duration::from_secs(2), handle.connection().closed()).await;
        assert!(handle.is_closed());
        let _ = srv_task.await;
    }
}
