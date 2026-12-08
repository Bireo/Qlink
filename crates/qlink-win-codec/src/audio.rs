//! Windows WASAPI Loopback Desktop Audio Capture & Low-Latency Audio Render Playback.
//! Re-exports the cross-platform pure-Rust IMA-ADPCM codec from `qlink-media`.

pub use qlink_media::audio::{
    decode_stereo_adpcm, encode_stereo_adpcm, AudioXorFecDecoder, AudioXorFecEncoder,
    OpusStereoDecoder, OpusStereoEncoder, StereoAdpcmEncoder, AUDIO_CHANNELS,
    AUDIO_FRAME_SAMPLES, AUDIO_SAMPLE_RATE,
};

/// Zero-allocation stereo resampling helper.
///
/// - When downsampling (`ratio > 1.0`, e.g. 96 kHz / 192 kHz -> 48 kHz), applies a Hann-windowed
///   low-pass anti-aliasing filter around `pos` (half-width = `ratio`) to prevent high-frequency
///   studio-rate content from folding back into the audible band.
/// - When upsampling (`ratio <= 1.0`, e.g. 44.1 kHz -> 48 kHz), performs smooth linear interpolation.
#[inline]
pub fn resample_stereo_sample(stereo: &[(f32, f32)], pos: f64, ratio: f64) -> (f32, f32) {
    if ratio <= 1.05 {
        let idx = (pos.floor() as usize).min(stereo.len().saturating_sub(2));
        let t = (pos - idx as f64) as f32;
        let (l0, r0) = stereo[idx];
        let (l1, r1) = stereo[idx + 1];
        return (l0 + (l1 - l0) * t, r0 + (r1 - r0) * t);
    }
    let radius = ratio.ceil() as isize;
    let center = pos.floor() as isize;
    let max_idx = (stereo.len() - 1) as isize;
    let mut sum_l = 0.0f64;
    let mut sum_r = 0.0f64;
    let mut w_sum = 0.0f64;
    let inv_radius = 1.0 / ratio;
    for k in (center - radius)..=(center + radius) {
        if k < 0 || k > max_idx {
            continue;
        }
        let d = (k as f64 - pos).abs() * inv_radius;
        if d < 1.0 {
            // Raised-cosine (Hann) low-pass kernel with cutoff matched to target Nyquist.
            let w = 0.5 * (1.0 + (std::f64::consts::PI * d).cos());
            let (sl, sr) = stereo[k as usize];
            sum_l += f64::from(sl) * w;
            sum_r += f64::from(sr) * w;
            w_sum += w;
        }
    }
    if w_sum > 1e-9 {
        ((sum_l / w_sum) as f32, (sum_r / w_sum) as f32)
    } else {
        let idx = (pos.round() as usize).min(stereo.len() - 1);
        stereo[idx]
    }
}

#[cfg(windows)]
mod wasapi {
    use super::{AUDIO_CHANNELS, AUDIO_SAMPLE_RATE};
    use anyhow::{anyhow, Result};
    use std::cell::RefCell;
    use windows::Win32::Media::Audio::*;
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_ALL,
        COINIT_MULTITHREADED,
    };

    const WAVE_FORMAT_IEEE_FLOAT_TAG: u16 = 3;
    const WAVE_FORMAT_EXTENSIBLE_TAG: u16 = 0xFFFE;
    // KSDATAFORMAT_SUBTYPE_IEEE_FLOAT = {00000003-0000-0010-8000-00AA00389B71}
    const KSDATAFORMAT_SUBTYPE_IEEE_FLOAT_BYTES: [u8; 16] = [
        0x03, 0x00, 0x00, 0x00, 0x00, 0x00, 0x10, 0x00,
        0x80, 0x00, 0x00, 0xaa, 0x00, 0x38, 0x9b, 0x71,
    ];
    // KSDATAFORMAT_SUBTYPE_PCM = {00000001-0000-0010-8000-00AA00389B71}
    const KSDATAFORMAT_SUBTYPE_PCM_BYTES: [u8; 16] = [
        0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x10, 0x00,
        0x80, 0x00, 0x00, 0xaa, 0x00, 0x38, 0x9b, 0x71,
    ];

    #[derive(Clone, Copy)]
    enum SampleEncoding {
        Float32,
        Int16,
        Int32,
    }

    #[derive(Clone, Copy)]
    struct NativeLoopbackFormat {
        sample_rate: u32,
        channels: usize,
        encoding: SampleEncoding,
    }

    pub(super) struct ResampleState {
        pub(super) prev_l: f32,
        pub(super) prev_r: f32,
        pub(super) has_prev: bool,
        pub(super) frac_pos: f64,
        /// Reusable scratch buffer to avoid per-packet heap allocations on non-48kHz endpoints.
        pub(super) scratch: Vec<(f32, f32)>,
    }

    impl Default for ResampleState {
        fn default() -> Self {
            Self {
                prev_l: 0.0,
                prev_r: 0.0,
                has_prev: false,
                frac_pos: 0.0,
                scratch: Vec::new(),
            }
        }
    }

    unsafe fn parse_mix_format(fmt_ptr: *const WAVEFORMATEX) -> Option<NativeLoopbackFormat> {
        if fmt_ptr.is_null() {
            return None;
        }
        let wf = std::ptr::read_unaligned(fmt_ptr);
        let channels = usize::from(wf.nChannels);
        let sample_rate = wf.nSamplesPerSec;
        let bits = wf.wBitsPerSample;
        if channels == 0 || channels > 8 || !(8_000..=384_000).contains(&sample_rate) {
            return None;
        }
        let tag = wf.wFormatTag;
        let encoding = if tag == WAVE_FORMAT_IEEE_FLOAT_TAG && bits == 32 {
            SampleEncoding::Float32
        } else if tag == WAVE_FORMAT_PCM as u16 && bits == 16 {
            SampleEncoding::Int16
        } else if tag == WAVE_FORMAT_PCM as u16 && bits == 32 {
            SampleEncoding::Int32
        } else if tag == WAVE_FORMAT_EXTENSIBLE_TAG && wf.cbSize >= 22 {
            let ext_bytes = std::slice::from_raw_parts(
                (fmt_ptr as *const u8).add(std::mem::size_of::<WAVEFORMATEX>()),
                22,
            );
            // WAVEFORMATEXTENSIBLE after WAVEFORMATEX: wValidBitsPerSample (2B), dwChannelMask (4B), SubFormat (16B)
            let subfmt = &ext_bytes[6..22];
            if subfmt == KSDATAFORMAT_SUBTYPE_IEEE_FLOAT_BYTES && bits == 32 {
                SampleEncoding::Float32
            } else if subfmt == KSDATAFORMAT_SUBTYPE_PCM_BYTES && bits == 16 {
                SampleEncoding::Int16
            } else if subfmt == KSDATAFORMAT_SUBTYPE_PCM_BYTES && bits == 32 {
                SampleEncoding::Int32
            } else {
                return None;
            }
        } else {
            return None;
        };
        Some(NativeLoopbackFormat {
            sample_rate,
            channels,
            encoding,
        })
    }

/// Smooth soft-limiter converting normalized float32 samples into 16-bit PCM.
    /// Values within `[-0.92, 0.92]` pass bit-exact linearly, while >1.0 float peaks
    /// from Windows mixer APOs / EQ / surround downmix roll off smoothly without hard square-wave clipping.
    #[inline]
    pub(super) fn f32_to_i16(v: f32) -> i16 {
        if !v.is_finite() {
            return 0;
        }
        let abs_v = v.abs();
        let limited = if abs_v <= 0.92 {
            v
        } else {
            let excess = (abs_v - 0.92) / 0.08;
            let shaped = 0.92 + 0.08 * excess.tanh();
            v.signum() * shaped
        };
        (limited.clamp(-1.0, 1.0) * 32767.0).round() as i16
    }

    #[inline]
    pub(super) fn downmix_frame_to_stereo(samples: &[f32]) -> (f32, f32) {
        match samples.len() {
            0 => (0.0, 0.0),
            1 => (samples[0], samples[0]),
            2 => (samples[0], samples[1]),
            // 5.1 / 7.1 / multichannel: normalize by exact channel mix weight sum so full-scale
            // multi-channel / spatial audio streams stay within unity headroom without clipping.
            n => {
                let mut l = samples[0];
                let mut r = samples[1];
                let mut w_sum = 1.0f32;
                if n >= 3 {
                    let c = samples[2] * 0.707;
                    l += c;
                    r += c;
                    w_sum += 0.707;
                }
                if n >= 6 {
                    l += samples[4] * 0.5;
                    r += samples[5] * 0.5;
                    w_sum += 0.5;
                }
                if n >= 8 {
                    l += samples[6] * 0.5;
                    r += samples[7] * 0.5;
                    w_sum += 0.5;
                }
                let scale = 1.0 / w_sum;
                (l * scale, r * scale)
            }
        }
    }

    fn pcm_48k_stereo_format() -> WAVEFORMATEX {
        let block_align = AUDIO_CHANNELS * 2;
        WAVEFORMATEX {
            wFormatTag: WAVE_FORMAT_PCM as u16,
            nChannels: AUDIO_CHANNELS,
            nSamplesPerSec: AUDIO_SAMPLE_RATE,
            nAvgBytesPerSec: AUDIO_SAMPLE_RATE * u32::from(block_align),
            nBlockAlign: block_align,
            wBitsPerSample: 16,
            cbSize: 0,
        }
    }

    fn float32_48k_stereo_format() -> WAVEFORMATEX {
        const WAVE_FORMAT_IEEE_FLOAT_TAG: u16 = 3;
        let block_align = AUDIO_CHANNELS * 4;
        WAVEFORMATEX {
            wFormatTag: WAVE_FORMAT_IEEE_FLOAT_TAG,
            nChannels: AUDIO_CHANNELS,
            nSamplesPerSec: AUDIO_SAMPLE_RATE,
            nAvgBytesPerSec: AUDIO_SAMPLE_RATE * u32::from(block_align),
            nBlockAlign: block_align,
            wBitsPerSample: 32,
            cbSize: 0,
        }
    }

    /// Resamples a contiguous stereo scratch buffer (including optional `prev` sample at index 0)
    /// into 48 kHz i16 stereo samples while preserving exact sub-sample phase across blocks.
    pub(super) fn resample_stereo_block(
        rs: &mut ResampleState,
        stereo: &[(f32, f32)],
        ratio: f64,
        out: &mut Vec<i16>,
    ) {
        if stereo.len() >= 2 {
            let mut pos = rs.frac_pos;
            let limit = (stereo.len() - 1) as f64;
            while pos < limit {
                let (l, r) = super::resample_stereo_sample(stereo, pos, ratio);
                out.push(f32_to_i16(l));
                out.push(f32_to_i16(r));
                pos += ratio;
            }
            rs.frac_pos = (pos - limit).max(0.0);
            let last = stereo[stereo.len() - 1];
            rs.prev_l = last.0;
            rs.prev_r = last.1;
            rs.has_prev = true;
        } else if let Some(&(l, r)) = stereo.last() {
            rs.prev_l = l;
            rs.prev_r = r;
            rs.has_prev = true;
        }
    }

    pub struct WasapiLoopback {
        client: IAudioClient,
        capture: IAudioCaptureClient,
        native_fmt: NativeLoopbackFormat,
        resampler: RefCell<ResampleState>,
        discontinuities: std::cell::Cell<u32>,
        process_loopback: bool,
    }

    /// Activates Windows 10 (20348+) / Windows 11 Process Loopback excluding our own process tree.
    /// Crucially, Process Loopback taps system audio UPSTREAM of the physical speaker endpoint's
    /// `IAudioEndpointVolume::SetMute(TRUE)` and master volume slider — so muting the remote Host's
    /// physical speakers ("被控端静音") NEVER silences the audio stream sent to the controlling device!
    unsafe fn try_open_process_loopback() -> Result<(IAudioClient, IAudioCaptureClient, NativeLoopbackFormat)> {
        use std::sync::mpsc;
        use std::time::Duration;
        use windows::core::{implement, Interface, HRESULT, PROPVARIANT};
        use windows::Win32::System::Com::{IAgileObject, IAgileObject_Impl, BLOB};
        use windows::Win32::System::Threading::GetCurrentProcessId;
        use windows::Win32::System::Variant::VT_BLOB;

        #[implement(IActivateAudioInterfaceCompletionHandler, IAgileObject)]
        struct ProcessLoopbackHandler {
            tx: std::sync::Mutex<Option<mpsc::Sender<Result<IAudioClient>>>>,
        }

        impl IAgileObject_Impl for ProcessLoopbackHandler_Impl {}

        impl IActivateAudioInterfaceCompletionHandler_Impl for ProcessLoopbackHandler_Impl {
            fn ActivateCompleted(
                &self,
                operation: Option<&IActivateAudioInterfaceAsyncOperation>,
            ) -> windows::core::Result<()> {
                let outcome = (|| -> Result<IAudioClient> {
                    let op = operation.ok_or_else(|| anyhow!("missing ActivateAudioInterfaceAsyncOperation"))?;
                    let mut activate_hr = HRESULT(0);
                    let mut iface = None;
                    unsafe { op.GetActivateResult(&mut activate_hr, &mut iface) }
                        .map_err(|e| anyhow!("GetActivateResult failed: {e}"))?;
                    if activate_hr.is_err() {
                        return Err(anyhow!("Process loopback activation HR={:#x}", activate_hr.0));
                    }
                    let unk = iface.ok_or_else(|| anyhow!("Process loopback returned null interface"))?;
                    unk.cast::<IAudioClient>()
                        .map_err(|e| anyhow!("QI IAudioClient failed: {e}"))
                })();
                if let Ok(mut guard) = self.tx.lock() {
                    if let Some(tx) = guard.take() {
                        let _ = tx.send(outcome);
                    }
                }
                Ok(())
            }
        }

        let mut act_params = AUDIOCLIENT_ACTIVATION_PARAMS {
            ActivationType: AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
            Anonymous: AUDIOCLIENT_ACTIVATION_PARAMS_0 {
                ProcessLoopbackParams: AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS {
                    TargetProcessId: GetCurrentProcessId(),
                    ProcessLoopbackMode: PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE,
                },
            },
        };

        // Stack-backed PROPVARIANT(VT_BLOB) with NO Drop impl so PropVariantClear never frees stack memory!
        #[repr(C)]
        struct PropVariantBlob {
            vt: u16,
            w_reserved1: u16,
            w_reserved2: u16,
            w_reserved3: u16,
            blob: BLOB,
        }
        debug_assert!(std::mem::size_of::<PropVariantBlob>() == std::mem::size_of::<PROPVARIANT>());
        let prop_var = PropVariantBlob {
            vt: VT_BLOB.0,
            w_reserved1: 0,
            w_reserved2: 0,
            w_reserved3: 0,
            blob: BLOB {
                cbSize: std::mem::size_of::<AUDIOCLIENT_ACTIVATION_PARAMS>() as u32,
                pBlobData: (&mut act_params as *mut AUDIOCLIENT_ACTIVATION_PARAMS) as *mut u8,
            },
        };

        let (tx, rx) = mpsc::channel();
        let handler: IActivateAudioInterfaceCompletionHandler = ProcessLoopbackHandler {
            tx: std::sync::Mutex::new(Some(tx)),
        }
        .into();

        let _async_op = ActivateAudioInterfaceAsync(
            VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
            &IAudioClient::IID,
            Some((&prop_var as *const PropVariantBlob) as *const PROPVARIANT),
            &handler,
        )
        .map_err(|e| anyhow!("ActivateAudioInterfaceAsync(ProcessLoopback) failed: {e}"))?;

        let client = rx
            .recv_timeout(Duration::from_secs(2))
            .map_err(|_| anyhow!("ProcessLoopback activation timed out"))??;

        // Prefer native 32-bit IEEE Float (Windows Audio Engine's native mix bus format) so
        // Process Loopback preserves full dynamic range without un-dithered 16-bit truncation;
        // fall back cleanly to 16-bit PCM if the OS rejects Float32.
        let float_fmt = float32_48k_stereo_format();
        let encoding = if client
            .Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                AUDCLNT_STREAMFLAGS_LOOPBACK,
                800_000, // 80ms shared ring buffer
                0,
                &float_fmt,
                None,
            )
            .is_ok()
        {
            SampleEncoding::Float32
        } else {
            let pcm_fmt = pcm_48k_stereo_format();
            client
                .Initialize(
                    AUDCLNT_SHAREMODE_SHARED,
                    AUDCLNT_STREAMFLAGS_LOOPBACK,
                    800_000,
                    0,
                    &pcm_fmt,
                    None,
                )
                .map_err(|e| anyhow!("ProcessLoopback IAudioClient::Initialize failed: {e}"))?;
            SampleEncoding::Int16
        };
        let capture: IAudioCaptureClient = client.GetService()?;
        client.Start()?;
        Ok((
            client,
            capture,
            NativeLoopbackFormat {
                sample_rate: AUDIO_SAMPLE_RATE,
                channels: AUDIO_CHANNELS as usize,
                encoding,
            },
        ))
    }

    impl WasapiLoopback {
        pub fn open() -> Result<Self> {
            unsafe {
                let _ = CoInitializeEx(None, COINIT_MULTITHREADED);

                // Primary path (Windows 10 20348+ / Windows 11): Process Loopback excluding our own PID.
                // Captures all desktop audio UPSTREAM of physical speaker mute (`IAudioEndpointVolume::SetMute`)
                // and vendor Spatial/Dolby APOs, so "Host Mute" silences remote speakers while Viewer still hears audio!
                match try_open_process_loopback() {
                    Ok((client, capture, native_fmt)) => {
                        tracing::info!(
                            src_rate = native_fmt.sample_rate,
                            src_channels = native_fmt.channels,
                            process_loopback = true,
                            "WASAPI Process Loopback (pre-mute) desktop audio capture started -> 48kHz stereo"
                        );
                        return Ok(Self {
                            client,
                            capture,
                            native_fmt,
                            resampler: RefCell::new(ResampleState::default()),
                            discontinuities: std::cell::Cell::new(0),
                            process_loopback: true,
                        });
                    }
                    Err(e) => {
                        tracing::info!(
                            reason = %e,
                            "Process Loopback unavailable on this OS build; falling back to endpoint WASAPI Loopback"
                        );
                    }
                }

                let enumerator: IMMDeviceEnumerator =
                    CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
                let device = enumerator.GetDefaultAudioEndpoint(eRender, eConsole)?;
                let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;

                // Align loopback buffer duration to an exact integer multiple of the endpoint's
                // native hardware period (e.g. 8 * 10.6667ms = 85.33ms / 4096 frames on Realtek 512-frame
                // endpoints) so Windows audiodg.exe + Spatial/Dolby APOs never drift out of phase.
                let mut def_period: i64 = 0;
                let mut min_period: i64 = 0;
                let aligned_hns = if client
                    .GetDevicePeriod(Some(&mut def_period), Some(&mut min_period))
                    .is_ok()
                    && def_period >= 20_000
                {
                    let mult = ((800_000 + def_period - 1) / def_period).clamp(6, 16);
                    (def_period * mult).clamp(600_000, 1_600_000)
                } else {
                    853_333
                };

                // Endpoint fallback path: capture using endpoint's native GetMixFormat() (typically 32-bit float)
                // WITHOUT AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM! Avoids Windows 11 24H2/25H2 loopback
                // SRC/downmix tearing & hoarse audio on Realtek/Dolby/Nahimic spatial audio endpoints.
                let mut opened_native: Option<NativeLoopbackFormat> = None;
                if let Ok(mix_ptr) = client.GetMixFormat() {
                    if let Some(parsed) = parse_mix_format(mix_ptr) {
                        if client
                            .Initialize(
                                AUDCLNT_SHAREMODE_SHARED,
                                AUDCLNT_STREAMFLAGS_LOOPBACK,
                                aligned_hns,
                                0,
                                mix_ptr,
                                None,
                            )
                            .is_ok()
                        {
                            opened_native = Some(parsed);
                        }
                    }
                    CoTaskMemFree(Some(mix_ptr as *const std::ffi::c_void));
                }

                let native_fmt = if let Some(nf) = opened_native {
                    nf
                } else {
                    // Fallback: let WASAPI convert if endpoint uses an exotic non-PCM/non-float format
                    let fmt = pcm_48k_stereo_format();
                    let flags = AUDCLNT_STREAMFLAGS_LOOPBACK
                        | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
                        | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
                    client
                        .Initialize(AUDCLNT_SHAREMODE_SHARED, flags, aligned_hns, 0, &fmt, None)
                        .map_err(|e| anyhow!("WASAPI Loopback Initialize failed: {e}"))?;
                    NativeLoopbackFormat {
                        sample_rate: AUDIO_SAMPLE_RATE,
                        channels: AUDIO_CHANNELS as usize,
                        encoding: SampleEncoding::Int16,
                    }
                };
                let capture: IAudioCaptureClient = client.GetService()?;
                client.Start()?;
                tracing::info!(
                    src_rate = native_fmt.sample_rate,
                    src_channels = native_fmt.channels,
                    aligned_ms = aligned_hns as f64 / 10_000.0,
                    native = opened_native.is_some(),
                    process_loopback = false,
                    "WASAPI Loopback desktop audio capture started -> 48kHz stereo"
                );
                Ok(Self {
                    client,
                    capture,
                    native_fmt,
                    resampler: RefCell::new(ResampleState::default()),
                    discontinuities: std::cell::Cell::new(0),
                    process_loopback: false,
                })
            }
        }

        /// Returns `true` if capturing via Windows Process Loopback (pre-mute / upstream of physical speaker mute).
        pub fn is_process_loopback(&self) -> bool {
            self.process_loopback
        }

        pub fn take_discontinuity_count(&self) -> u32 {
            self.discontinuities.replace(0)
        }

        pub fn drain_samples(&self, out: &mut Vec<i16>) -> Result<()> {
            let nf = self.native_fmt;
            let mut rs = self.resampler.borrow_mut();
            let mut ch_scratch = [0.0f32; 8];
            let ratio = nf.sample_rate as f64 / AUDIO_SAMPLE_RATE as f64;
            unsafe {
                loop {
                    let pkt_len = self.capture.GetNextPacketSize()?;
                    if pkt_len == 0 {
                        break;
                    }
                    let mut data_ptr = std::ptr::null_mut();
                    let mut frames = 0u32;
                    let mut flags = 0u32;
                    self.capture
                        .GetBuffer(&mut data_ptr, &mut frames, &mut flags, None, None)?;
                    let frame_count = frames as usize;
                    if (flags & (AUDCLNT_BUFFERFLAGS_DATA_DISCONTINUITY.0 as u32)) != 0 {
                        rs.has_prev = false;
                        rs.frac_pos = 0.0;
                        self.discontinuities
                            .set(self.discontinuities.get().saturating_add(1));
                    }
                    let is_silent =
                        (flags & (AUDCLNT_BUFFERFLAGS_SILENT.0 as u32)) != 0 || data_ptr.is_null();

                    if nf.sample_rate == AUDIO_SAMPLE_RATE {
                        if is_silent {
                            out.resize(out.len() + frame_count * 2, 0);
                            rs.prev_l = 0.0;
                            rs.prev_r = 0.0;
                            rs.has_prev = true;
                        } else if matches!(nf.encoding, SampleEncoding::Int16) && nf.channels == 2 {
                            let slice =
                                std::slice::from_raw_parts(data_ptr as *const i16, frame_count * 2);
                            out.extend_from_slice(slice);
                        } else {
                            out.reserve(frame_count * 2);
                            for f in 0..frame_count {
                                let base = f * nf.channels;
                                for c in 0..nf.channels {
                                    ch_scratch[c] = match nf.encoding {
                                        SampleEncoding::Float32 => {
                                            *(data_ptr as *const f32).add(base + c)
                                        }
                                        SampleEncoding::Int16 => {
                                            f32::from(*(data_ptr as *const i16).add(base + c))
                                                / 32768.0
                                        }
                                        SampleEncoding::Int32 => {
                                            (*(data_ptr as *const i32).add(base + c) as f64
                                                / 2_147_483_648.0)
                                                as f32
                                        }
                                    };
                                }
                                let (l, r) = downmix_frame_to_stereo(&ch_scratch[..nf.channels]);
                                out.push(f32_to_i16(l));
                                out.push(f32_to_i16(r));
                            }
                        }
                    } else {
                        // Continuous linear resampling from native rate (e.g. 44.1kHz / 96kHz) -> 48kHz
                        // Reuses `rs.scratch` to keep the real-time WASAPI capture thread allocation-free.
                        let mut stereo = std::mem::take(&mut rs.scratch);
                        stereo.clear();
                        if stereo.capacity() < frame_count + 1 {
                            stereo.reserve(frame_count + 1 - stereo.capacity());
                        }
                        if rs.has_prev {
                            stereo.push((rs.prev_l, rs.prev_r));
                        }
                        if is_silent {
                            for _ in 0..frame_count {
                                stereo.push((0.0, 0.0));
                            }
                        } else {
                            for f in 0..frame_count {
                                let base = f * nf.channels;
                                for c in 0..nf.channels {
                                    ch_scratch[c] = match nf.encoding {
                                        SampleEncoding::Float32 => {
                                            *(data_ptr as *const f32).add(base + c)
                                        }
                                        SampleEncoding::Int16 => {
                                            f32::from(*(data_ptr as *const i16).add(base + c))
                                                / 32768.0
                                        }
                                        SampleEncoding::Int32 => {
                                            (*(data_ptr as *const i32).add(base + c) as f64
                                                / 2_147_483_648.0)
                                                as f32
                                        }
                                    };
                                }
                                stereo.push(downmix_frame_to_stereo(&ch_scratch[..nf.channels]));
                            }
                        }
                        resample_stereo_block(&mut rs, &stereo, ratio, out);
                        rs.scratch = stereo;
                    }
                    self.capture.ReleaseBuffer(frames)?;
                }
                Ok(())
            }
        }
    }

    impl Drop for WasapiLoopback {
        fn drop(&mut self) {
            unsafe {
                let _ = self.client.Stop();
            }
        }
    }

    pub struct WasapiPlayer {
        client: IAudioClient,
        render: IAudioRenderClient,
        buffer_frames: u32,
        last_write_at: RefCell<std::time::Instant>,
    }

    impl WasapiPlayer {
        pub fn open() -> Result<Self> {
            unsafe {
                let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
                let enumerator: IMMDeviceEnumerator =
                    CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
                let device = enumerator.GetDefaultAudioEndpoint(eRender, eConsole)?;
                let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
                let fmt = pcm_48k_stereo_format();
                let flags = AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
                    | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
                // 200ms shared render ring + 40ms initial silence cushion absorbs Wi-Fi/P2P jitter cleanly
                client
                    .Initialize(AUDCLNT_SHAREMODE_SHARED, flags, 2_000_000, 0, &fmt, None)
                    .map_err(|e| anyhow!("WASAPI Player Initialize failed: {e}"))?;
                let buffer_frames = client.GetBufferSize()?;
                let render: IAudioRenderClient = client.GetService()?;
                let prefill = (AUDIO_SAMPLE_RATE / 25).min(buffer_frames / 2); // ~40ms silence jitter cushion
                if prefill > 0 {
                    if let Ok(ptr) = render.GetBuffer(prefill) {
                        std::ptr::write_bytes(ptr, 0, (prefill as usize) * (AUDIO_CHANNELS as usize) * 2);
                        let _ = render.ReleaseBuffer(prefill, 0);
                    }
                }
                client.Start()?;
                tracing::info!(buffer_frames, prefill, "WASAPI audio playback started (48kHz stereo)");
                Ok(Self {
                    client,
                    render,
                    buffer_frames,
                    last_write_at: RefCell::new(std::time::Instant::now()),
                })
            }
        }

        pub fn write_samples(&self, pcm: &[i16]) -> Result<()> {
            let frames_wanted = (pcm.len() / 2) as u32;
            if frames_wanted == 0 {
                return Ok(());
            }
            let gap = self.last_write_at.borrow().elapsed();
            *self.last_write_at.borrow_mut() = std::time::Instant::now();
            unsafe {
                let mut padding = self.client.GetCurrentPadding()?;
                // Cap max buffered audio to ~140ms (6720 frames) so playback latency stays tight without drops.
                let soft_cap = self.buffer_frames.min(6720).max(frames_wanted);
                if padding + frames_wanted > soft_cap {
                    for _ in 0..8 {
                        std::thread::sleep(std::time::Duration::from_millis(4));
                        padding = self.client.GetCurrentPadding()?;
                        if padding + frames_wanted <= soft_cap {
                            break;
                        }
                    }
                }
                let underran = padding == 0;
                // Only add a tiny 20ms re-cushion after a genuine silence/network pause (>= 80ms),
                // NEVER inject hard 20ms silence blocks mid-waveform on tiny 1-2ms scheduler hiccups!
                if underran && gap >= std::time::Duration::from_millis(80) && self.buffer_frames >= frames_wanted * 2 {
                    let cushion = (AUDIO_SAMPLE_RATE / 50).min(self.buffer_frames - frames_wanted);
                    if cushion > 0 {
                        if let Ok(zptr) = self.render.GetBuffer(cushion) {
                            std::ptr::write_bytes(
                                zptr,
                                0,
                                (cushion as usize) * (AUDIO_CHANNELS as usize) * 2,
                            );
                            let _ = self.render.ReleaseBuffer(cushion, 0);
                        }
                        padding = self.client.GetCurrentPadding()?;
                    }
                }
                let available = self.buffer_frames.saturating_sub(padding);
                if available < frames_wanted {
                    return Ok(());
                }
                let ptr = self.render.GetBuffer(frames_wanted)?;
                let dst = std::slice::from_raw_parts_mut(
                    ptr as *mut i16,
                    (frames_wanted as usize) * 2,
                );
                dst.copy_from_slice(&pcm[..(frames_wanted as usize) * 2]);
                // Apply 1ms (48-frame) click-free fade-in when resuming from an underrun
                if underran {
                    let ramp = (frames_wanted as usize).min(48);
                    for i in 0..ramp {
                        let g = (i as f32) / (ramp as f32);
                        dst[i * 2] = (dst[i * 2] as f32 * g) as i16;
                        dst[i * 2 + 1] = (dst[i * 2 + 1] as f32 * g) as i16;
                    }
                }
                self.render.ReleaseBuffer(frames_wanted, 0)?;
                Ok(())
            }
        }
    }

    impl Drop for WasapiPlayer {
        fn drop(&mut self) {
            unsafe {
                let _ = self.client.Stop();
            }
        }
    }

    /// Captures local microphone input via WASAPI (`eCapture`) at 48kHz stereo PCM
    /// for low-latency bidirectional remote microphone streaming (`MEDIA_MIC_ADPCM`).
    pub struct WasapiMicCapture {
        client: IAudioClient,
        capture: IAudioCaptureClient,
    }

    impl WasapiMicCapture {
        pub fn open() -> Result<Self> {
            unsafe {
                let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
                let enumerator: IMMDeviceEnumerator =
                    CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
                let device = enumerator.GetDefaultAudioEndpoint(eCapture, eCommunications)?;
                let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
                let fmt = pcm_48k_stereo_format();
                let flags = AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
                    | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
                client
                    .Initialize(AUDCLNT_SHAREMODE_SHARED, flags, 400_000, 0, &fmt, None)
                    .map_err(|e| anyhow!("WASAPI Mic Initialize failed: {e}"))?;
                let capture: IAudioCaptureClient = client.GetService()?;
                client.Start()?;
                tracing::info!("WASAPI microphone capture started (48kHz stereo)");
                Ok(Self { client, capture })
            }
        }

        pub fn drain_samples(&self, out: &mut Vec<i16>) -> Result<()> {
            unsafe {
                loop {
                    let pkt_len = self.capture.GetNextPacketSize()?;
                    if pkt_len == 0 {
                        break;
                    }
                    let mut data_ptr = std::ptr::null_mut();
                    let mut frames = 0u32;
                    let mut flags = 0u32;
                    self.capture
                        .GetBuffer(&mut data_ptr, &mut frames, &mut flags, None, None)?;
                    let sample_count = (frames as usize) * (AUDIO_CHANNELS as usize);
                    if (flags & (AUDCLNT_BUFFERFLAGS_SILENT.0 as u32)) != 0 || data_ptr.is_null() {
                        out.resize(out.len() + sample_count, 0);
                    } else {
                        let slice = std::slice::from_raw_parts(data_ptr as *const i16, sample_count);
                        out.extend_from_slice(slice);
                    }
                    self.capture.ReleaseBuffer(frames)?;
                }
                Ok(())
            }
        }
    }

    impl Drop for WasapiMicCapture {
        fn drop(&mut self) {
            unsafe {
                let _ = self.client.Stop();
            }
        }
    }

    /// Mutes the Host's default physical speaker endpoint during a remote session
    /// and guarantees automatic restoration to its exact original state on `Drop`.
    /// Tracks dynamic default-device switches (e.g. headphones plugged in after Host start).
    pub struct LocalSpeakerMuteGuard {
        endpoint: Option<windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume>,
        device_id: String,
        original_muted: bool,
        currently_muted: bool,
        restore_on_drop: bool,
        com_initialized: bool,
    }

    impl LocalSpeakerMuteGuard {
        unsafe fn open_default_endpoint() -> Result<(windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume, String)> {
            use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
            let enumerator: IMMDeviceEnumerator =
                CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
            let device = enumerator.GetDefaultAudioEndpoint(eRender, eConsole)?;
            let id_pwstr = device.GetId()?;
            let device_id = id_pwstr.to_string().unwrap_or_default();
            CoTaskMemFree(Some(id_pwstr.0 as *const std::ffi::c_void));
            let endpoint: IAudioEndpointVolume = device.Activate(CLSCTX_ALL, None)?;
            Ok((endpoint, device_id))
        }

        pub fn acquire(initial_mute: bool) -> Result<Self> {
            unsafe {
                let com_initialized = CoInitializeEx(None, COINIT_MULTITHREADED).is_ok();
                let (endpoint, device_id) = match Self::open_default_endpoint() {
                    Ok(v) => v,
                    Err(e) => {
                        if com_initialized {
                            CoUninitialize();
                        }
                        return Err(e);
                    }
                };
                let original_muted = match endpoint.GetMute() {
                    Ok(b) => b.as_bool(),
                    Err(e) => {
                        drop(endpoint);
                        if com_initialized {
                            CoUninitialize();
                        }
                        return Err(e.into());
                    }
                };
                let mut guard = Self {
                    endpoint: Some(endpoint),
                    device_id,
                    original_muted,
                    currently_muted: original_muted,
                    restore_on_drop: true,
                    com_initialized,
                };
                if initial_mute {
                    guard.set_muted(true)?;
                }
                Ok(guard)
            }
        }

        pub fn set_muted(&mut self, mute: bool) -> Result<()> {
            unsafe {
                // Re-resolve current default speaker in case user plugged/unplugged headphones after Host launch.
                if let Ok((cur_ep, cur_id)) = Self::open_default_endpoint() {
                    if cur_id != self.device_id {
                        if self.currently_muted {
                            if let Some(ref ep) = self.endpoint {
                                let _ = ep.SetMute(self.original_muted, std::ptr::null());
                            }
                        }
                        self.original_muted = cur_ep.GetMute().map(|b| b.as_bool()).unwrap_or(false);
                        self.endpoint = Some(cur_ep);
                        self.device_id = cur_id;
                    }
                }
                if let Some(ref ep) = self.endpoint {
                    ep.SetMute(mute, std::ptr::null())?;
                }
                self.currently_muted = mute;
                Ok(())
            }
        }

        pub fn set_restore_on_drop(&mut self, restore: bool) {
            self.restore_on_drop = restore;
        }

        pub fn is_muted(&self) -> bool {
            self.currently_muted
        }
    }

    impl Drop for LocalSpeakerMuteGuard {
        fn drop(&mut self) {
            unsafe {
                if self.restore_on_drop {
                    if let Some(ref ep) = self.endpoint {
                        let _ = ep.SetMute(self.original_muted, std::ptr::null());
                    }
                }
                // Drop COM interface pointer BEFORE CoUninitialize to prevent apartment/handle leaks!
                self.endpoint = None;
                if self.com_initialized {
                    CoUninitialize();
                }
            }
        }
    }
}

#[cfg(windows)]
pub use wasapi::{LocalSpeakerMuteGuard, WasapiLoopback, WasapiMicCapture, WasapiPlayer};

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn wasapi_loopback_opens_and_drains_cleanly() {
        let lb = WasapiLoopback::open().expect("WasapiLoopback::open should succeed on Windows");
        let mut pcm = Vec::new();
        lb.drain_samples(&mut pcm).expect("drain_samples should succeed");
        // On Windows 10 20348+ / Windows 11, Process Loopback must activate so Host Mute keeps audio alive!
        assert!(lb.is_process_loopback(), "expected Process Loopback on Windows 11");
    }

    #[test]
    fn anti_aliasing_downsampler_attenuates_ultrasonic_tone_on_192khz_to_48khz() {
        // 48 kHz ultrasonic tone sampled at 192 kHz (alias frequency for 48 kHz target = DC/0Hz under raw decimation).
        let src_rate = 192_000.0f64;
        let ratio = src_rate / f64::from(AUDIO_SAMPLE_RATE); // 4.0
        let n = 4096usize;
        let ultrasonic: Vec<(f32, f32)> = (0..n)
            .map(|i| {
                let s = ((i as f64 * 48_000.0 * std::f64::consts::TAU / src_rate).sin()) as f32;
                (s, s)
            })
            .collect();
        let mut energy = 0.0f64;
        let mut count = 0usize;
        let mut pos = 8.0f64;
        while pos < (n - 8) as f64 {
            let (l, _) = resample_stereo_sample(&ultrasonic, pos, ratio);
            energy += f64::from(l) * f64::from(l);
            count += 1;
            pos += ratio;
        }
        let rms = (energy / count as f64).sqrt();
        assert!(
            rms < 0.15,
            "anti-aliased 192->48kHz downsampler must strongly attenuate 48kHz ultrasonic alias, got rms={rms:.3}"
        );

        // Verify 1 kHz in-band signal is preserved cleanly.
        let inband: Vec<(f32, f32)> = (0..n)
            .map(|i| {
                let s = ((i as f64 * 1_000.0 * std::f64::consts::TAU / src_rate).sin()) as f32;
                (s, s)
            })
            .collect();
        let mut ib_energy = 0.0f64;
        let mut ib_count = 0usize;
        let mut pos = 8.0f64;
        while pos < (n - 8) as f64 {
            let (l, _) = resample_stereo_sample(&inband, pos, ratio);
            ib_energy += f64::from(l) * f64::from(l);
            ib_count += 1;
            pos += ratio;
        }
        let ib_rms = (ib_energy / ib_count as f64).sqrt();
        assert!(
            ib_rms > 0.65,
            "1kHz in-band tone must pass through cleanly, got rms={ib_rms:.3}"
        );
    }

    #[cfg(windows)]
    #[test]
    fn continuous_44100_to_48000_resampler_never_skips_packet_boundary_samples() {
        let ratio = 44_100.0f64 / f64::from(AUDIO_SAMPLE_RATE);
        let total_src = 441 * 4;
        let all_src: Vec<(f32, f32)> = (0..total_src)
            .map(|i| {
                let s = ((i as f64 * 440.0 * std::f64::consts::TAU / 44_100.0).sin() * 0.8) as f32;
                (s, s)
            })
            .collect();

        let mut chunked_out = Vec::new();
        let mut rs = wasapi::ResampleState::default();
        for pkt in all_src.chunks(441) {
            let mut buf = Vec::with_capacity(pkt.len() + 1);
            if rs.has_prev {
                buf.push((rs.prev_l, rs.prev_r));
            }
            buf.extend_from_slice(pkt);
            wasapi::resample_stereo_block(&mut rs, &buf, ratio, &mut chunked_out);
        }

        // Compare output frame count & zero max step discontinuity across 441-sample packet seams!
        let out_frames = chunked_out.len() / 2;
        assert!(
            (1915..=1925).contains(&out_frames),
            "4x441 @ 44.1kHz -> 48kHz must yield ~1920 frames, got {out_frames}"
        );
        let mut max_step = 0i32;
        for f in 1..out_frames {
            let diff = (i32::from(chunked_out[f * 2]) - i32::from(chunked_out[(f - 1) * 2])).abs();
            max_step = max_step.max(diff);
        }
        // Analytical max slope of 440 Hz @ 48 kHz * 0.8 * 32767 = 26214 * 2*pi*440/48000 ≈ 1510
        assert!(
            max_step < 2100,
            "packet boundary phase jump detected in resampler: max_step={max_step}"
        );
    }

    #[cfg(windows)]
    #[test]
    fn multichannel_downmix_and_soft_limiter_avoid_square_clipping() {
        // 7.1 full-scale surround input must remain strictly within [-1.0, 1.0] soft-limited range
        let surround = [0.95f32; 8];
        let (l, r) = wasapi::downmix_frame_to_stereo(&surround);
        let pcm_l = wasapi::f32_to_i16(l);
        let pcm_r = wasapi::f32_to_i16(r);
        assert!(pcm_l < 32767 && pcm_r < 32767, "7.1 downmix should leave soft-limit headroom");
    }
}
