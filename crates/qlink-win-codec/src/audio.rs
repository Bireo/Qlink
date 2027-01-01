//! Windows WASAPI Loopback Desktop Audio Capture & Low-Latency Audio Render Playback.
//! Re-exports the cross-platform pure-Rust IMA-ADPCM codec from `qlink-media`.

pub use qlink_media::audio::{
    decode_stereo_adpcm, encode_stereo_adpcm, AudioXorFecDecoder, AudioXorFecEncoder,
    OpusStereoDecoder, OpusStereoEncoder, StereoAdpcmEncoder, AUDIO_CHANNELS,
    AUDIO_FRAME_SAMPLES, AUDIO_SAMPLE_RATE,
};

/// Zero-allocation stereo resampling helper.
///
/// - When downsampling (`ratio > 1.05`, e.g. 96 kHz / 192 kHz -> 48 kHz), applies a Lanczos-3
///   windowed sinc anti-aliasing filter around `pos` to preserve flat 20Hz-20kHz highs without aliasing.
/// - When upsampling (`ratio <= 1.05`, e.g. 44.1 kHz -> 48 kHz), performs 4-tap Catmull-Rom cubic interpolation.
#[inline]
fn catmull_rom_f32(y0: f32, y1: f32, y2: f32, y3: f32, t: f32) -> f32 {
    let t2 = t * t;
    let t3 = t2 * t;
    0.5 * ((2.0 * y1)
        + (-y0 + y2) * t
        + (2.0 * y0 - 5.0 * y1 + 4.0 * y2 - y3) * t2
        + (-y0 + 3.0 * y1 - 3.0 * y2 + y3) * t3)
}

#[inline]
fn sinc(x: f64) -> f64 {
    if x.abs() < 1e-8 {
        1.0
    } else {
        let px = std::f64::consts::PI * x;
        px.sin() / px
    }
}

pub fn resample_stereo_sample(stereo: &[(f32, f32)], pos: f64, ratio: f64) -> (f32, f32) {
    let len = stereo.len();
    if len == 0 {
        return (0.0, 0.0);
    }
    if len == 1 {
        return stereo[0];
    }
    if ratio <= 1.05 {
        // 4-tap Catmull-Rom cubic preserves flat 20Hz-20kHz highs on 44.1kHz -> 48kHz upsampling
        // (eliminating the sinc^2 high-frequency rolloff of linear interpolation).
        let idx = (pos.floor() as isize).clamp(0, (len - 1) as isize);
        let t = (pos - idx as f64).clamp(0.0, 1.0) as f32;
        let at = |i: isize| stereo[i.clamp(0, (len - 1) as isize) as usize];
        let (l0, r0) = at(idx - 1);
        let (l1, r1) = at(idx);
        let (l2, r2) = at(idx + 1);
        let (l3, r3) = at(idx + 2);
        return (
            catmull_rom_f32(l0, l1, l2, l3, t),
            catmull_rom_f32(r0, r1, r2, r3, t),
        );
    }
    // Lanczos-3 anti-aliased windowed sinc downsampler (sharp transition near 24kHz Nyquist,
    // eliminates the >10kHz muffled droop of the previous 3-tap Hann kernel on 96/192kHz endpoints!).
    const LOBES: f64 = 3.0;
    let radius = (LOBES * ratio).ceil() as isize;
    let center = pos.floor() as isize;
    let max_idx = (len - 1) as isize;
    let mut sum_l = 0.0f64;
    let mut sum_r = 0.0f64;
    let mut w_sum = 0.0f64;
    let inv_ratio = 1.0 / ratio;
    for k in (center - radius)..=(center + radius) {
        if k < 0 || k > max_idx {
            continue;
        }
        let x = (k as f64 - pos) * inv_ratio;
        if x.abs() < LOBES {
            let w = sinc(x) * sinc(x / LOBES);
            let (sl, sr) = stereo[k as usize];
            sum_l += f64::from(sl) * w;
            sum_r += f64::from(sr) * w;
            w_sum += w;
        }
    }
    if w_sum.abs() > 1e-9 {
        ((sum_l / w_sum) as f32, (sum_r / w_sum) as f32)
    } else {
        let idx = (pos.round() as usize).min(len - 1);
        stereo[idx]
    }
}

// A WASAPI packet may be released only after a successful acquisition. An
// unsuccessful release is not a committed packet and must reach the caller.
#[cfg(any(windows, test))]
fn submit_silent_frames<E>(
    frames: u32,
    acquire: impl FnOnce(u32) -> Result<(), E>,
    release_silent: impl FnOnce(u32) -> Result<(), E>,
) -> Result<(), E> {
    if frames == 0 {
        return Ok(());
    }
    acquire(frames)?;
    release_silent(frames)
}

#[cfg(windows)]
mod wasapi {
    use super::{AUDIO_CHANNELS, AUDIO_SAMPLE_RATE};
    use anyhow::{anyhow, Result};
    use std::cell::RefCell;
    use std::time::{Duration, Instant};
    use windows::Win32::Foundation::RPC_E_CHANGED_MODE;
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
            let excess = (abs_v - 0.92) / 0.078;
            let shaped = 0.92 + 0.078 * excess.tanh();
            v.signum() * shaped
        };
        (limited.clamp(-0.999, 0.999) * 32767.0).round() as i16
    }

    #[inline]
    pub(super) fn downmix_frame_to_stereo(samples: &[f32]) -> (f32, f32) {
        match samples.len() {
            0 => (0.0, 0.0),
            1 => (samples[0], samples[0]),
            2 => (samples[0], samples[1]),
            // ITU-R BS.775 unity-gain stereo-preserving downmix: keeps front L/R at full 0 dB unity
            // (recovering +7 to +8.6 dB lost on 5.1/7.1 spatial/Dolby endpoints playing stereo apps!),
            // while our smooth `f32_to_i16` tanh soft-limiter gracefully handles multi-channel peaks >0.92.
            n => {
                let mut l = samples[0];
                let mut r = samples[1];
                if n >= 3 {
                    let c = samples[2] * 0.7071;
                    l += c;
                    r += c;
                }
                if n >= 6 {
                    l += samples[4] * 0.5;
                    r += samples[5] * 0.5;
                }
                if n >= 8 {
                    l += samples[6] * 0.5;
                    r += samples[7] * 0.5;
                }
                (l, r)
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

    /// A device may disappear for the whole time a monitor or headset is
    /// disconnected. Retry from the caller's normal loop, so stop, mute and
    /// subscriber changes always take precedence over a pending retry.
    #[derive(Default)]
    pub struct AudioReopen {
        attempts: u32,
        retry_at: Option<Instant>,
    }

    impl AudioReopen {
        pub fn open<T>(&mut self, name: &str, open: impl FnOnce() -> Result<T>) -> Option<T> {
            if self.retry_at.is_some_and(|at| Instant::now() < at) {
                return None;
            }
            match open() {
                Ok(device) => Some(device),
                Err(error) => {
                    self.failed(name, &error);
                    None
                }
            }
        }

        pub fn recovered(&mut self, name: &str) {
            if self.attempts != 0 {
                tracing::info!(name, attempts = self.attempts, "WASAPI device recovered");
                *self = Self::default();
            }
        }

        pub fn failed(&mut self, name: &str, error: &anyhow::Error) {
            let delay = Duration::from_millis((50u64 << self.attempts.min(6)).min(2_000));
            self.retry_at = Some(Instant::now() + delay);
            self.attempts = self.attempts.saturating_add(1);
            if self.attempts.is_power_of_two() {
                tracing::warn!(name, attempts = self.attempts, %error, "Retrying WASAPI device");
            }
        }
    }

    /// Streams explicitly activated on an endpoint need to follow default
    /// device changes even if the old endpoint is still usable.
    struct AudioRoute {
        id: String,
        next_probe: Instant,
    }

    impl AudioRoute {
        unsafe fn device_id(device: &IMMDevice) -> Option<String> {
            let raw = device.GetId().ok()?;
            let id = raw.to_string().ok();
            CoTaskMemFree(Some(raw.0 as *const std::ffi::c_void));
            id.filter(|value| !value.is_empty())
        }

        fn for_device(device: &IMMDevice) -> Option<Self> {
            Some(Self {
                id: unsafe { Self::device_id(device)? },
                next_probe: Instant::now() + Duration::from_secs(2),
            })
        }

        unsafe fn microphone(e: &IMMDeviceEnumerator) -> windows::core::Result<IMMDevice> {
            e.GetDefaultAudioEndpoint(eCapture, eCommunications)
                .or_else(|_| e.GetDefaultAudioEndpoint(eCapture, eConsole))
        }

        fn changed(&mut self, microphone: bool) -> bool {
            if Instant::now() < self.next_probe {
                return false;
            }
            self.next_probe = Instant::now() + Duration::from_secs(2);
            unsafe {
                let enumerator: windows::core::Result<IMMDeviceEnumerator> =
                    CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL);
                enumerator
                    .and_then(|e| if microphone {
                        Self::microphone(&e)
                    } else {
                        e.GetDefaultAudioEndpoint(eRender, eConsole)
                    })
                    .ok()
                    .and_then(|device| Self::device_id(&device))
                    .is_some_and(|id| id != self.id)
            }
        }
    }

    pub struct WasapiLoopback {
        client: IAudioClient,
        capture: IAudioCaptureClient,
        native_fmt: NativeLoopbackFormat,
        resampler: RefCell<ResampleState>,
        discontinuities: std::cell::Cell<u32>,
        process_loopback: bool,
        route: Option<AudioRoute>,
        _com_guard: ComInitGuard,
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

        // Prefer 32-bit IEEE Float on Process Loopback so >0 dBFS Windows mixer peaks flow through
        // our smooth tanh soft-limiter (`f32_to_i16`) instead of hard-clipping inside audiodg.exe!
        let f32_fmt = float32_48k_stereo_format();
        let encoding = if client
            .Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                AUDCLNT_STREAMFLAGS_LOOPBACK,
                800_000, // 80ms shared ring buffer
                0,
                &f32_fmt,
                None,
            )
            .is_ok()
        {
            SampleEncoding::Float32
        } else {
            let fmt = pcm_48k_stereo_format();
            client
                .Initialize(
                    AUDCLNT_SHAREMODE_SHARED,
                    AUDCLNT_STREAMFLAGS_LOOPBACK,
                    800_000, // 80ms shared ring buffer
                    0,
                    &fmt,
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
                let com_guard = ComInitGuard::init_mta()?;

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
                            route: None,
                            _com_guard: com_guard,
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
                    route: AudioRoute::for_device(&device),
                    _com_guard: com_guard,
                })
            }
        }

        /// Returns `true` if capturing via Windows Process Loopback (pre-mute / upstream of physical speaker mute).
        pub fn is_process_loopback(&self) -> bool {
            self.process_loopback
        }

        pub fn default_device_changed(&mut self) -> bool {
            self.route.as_mut().is_some_and(|route| route.changed(false))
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

    // These output interfaces and the associated COM count belong to the opening thread.
    struct PlaybackApartment<F: FnOnce()> {
        release: Option<F>,
        _thread: std::marker::PhantomData<std::rc::Rc<()>>,
    }

    impl<F: FnOnce()> PlaybackApartment<F> {
        fn from_init(hr: windows::core::HRESULT, release: F) -> Result<Self> {
            let release = if hr.is_ok() {
                Some(release) // Both S_OK and S_FALSE increment this thread's count.
            } else if hr == RPC_E_CHANGED_MODE {
                None // Preserve the existing apartment; we acquired no count.
            } else {
                return Err(anyhow!("CoInitializeEx failed: {hr:?}"));
            };
            Ok(Self {
                release,
                _thread: std::marker::PhantomData,
            })
        }
    }

    impl<F: FnOnce()> Drop for PlaybackApartment<F> {
        fn drop(&mut self) {
            if let Some(release) = self.release.take() {
                release();
            }
        }
    }

    // A failed IAudioClient::Initialize can leave that instance unusable for
    // another Initialize. Release it before activating one client for PCM.
    fn initialize_playback_format<C>(
        mut activate: impl FnMut() -> Result<C>,
        mut initialize: impl FnMut(&C, bool) -> Result<()>,
    ) -> Result<(C, bool)> {
        let first = activate()?;
        let float_error = match initialize(&first, true) {
            Ok(()) => return Ok((first, true)),
            Err(error) => error,
        };
        drop(first);
        let fallback = activate().map_err(|error| {
            error.context(format!("WASAPI PCM activation after float rejection: {float_error}"))
        })?;
        initialize(&fallback, false).map_err(|error| {
            error.context(format!("WASAPI PCM initialization after float rejection: {float_error}"))
        })?;
        Ok((fallback, false))
    }

    pub struct WasapiPlayer {
        client: IAudioClient,
        render: IAudioRenderClient,
        buffer_frames: u32,
        is_float: bool,
        last_write_at: RefCell<std::time::Instant>,
        route: Option<AudioRoute>,
        // Fields drop in declaration order: release the interfaces before COM.
        _apartment: PlaybackApartment<fn()>,
    }

    impl WasapiPlayer {
        fn write_silence(render: &IAudioRenderClient, frames: u32) -> windows::core::Result<()> {
            super::submit_silent_frames(
                frames,
                |n| unsafe { render.GetBuffer(n).map(|_| ()) },
                |n| unsafe { render.ReleaseBuffer(n, AUDCLNT_BUFFERFLAGS_SILENT.0 as u32) },
            )
        }

        pub fn open() -> Result<Self> {
            unsafe {
                // Early returns also drop locally acquired interfaces before COM.
                let apartment = PlaybackApartment::<fn()>::from_init(
                    CoInitializeEx(None, COINIT_MULTITHREADED),
                    || CoUninitialize(),
                )?;
                let enumerator: IMMDeviceEnumerator =
                    CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
                let device = enumerator.GetDefaultAudioEndpoint(eRender, eConsole)?;
                let (client, is_float) = initialize_playback_format(
                    || Ok(device.Activate::<IAudioClient>(CLSCTX_ALL, None)?),
                    |client, float| {
                        let (fmt, flags) = if float {
                            (float32_48k_stereo_format(), AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM)
                        } else {
                            (
                                pcm_48k_stereo_format(),
                                AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
                            )
                        };
                        Ok(client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, 2_400_000, 0, &fmt, None)?)
                    },
                )?;
                let buffer_frames = client.GetBufferSize()?;
                let render: IAudioRenderClient = client.GetService()?;
                // The ordered receiver already primes at least one 20ms block.
                let prefill = ((AUDIO_SAMPLE_RATE * 15) / 1000).min(buffer_frames / 2);
                Self::write_silence(&render, prefill)?;
                client.Start()?;
                tracing::info!(buffer_frames, prefill, is_float, "WASAPI audio playback started (48kHz stereo)");
                Ok(Self {
                    client,
                    render,
                    buffer_frames,
                    is_float,
                    last_write_at: RefCell::new(std::time::Instant::now()),
                    route: AudioRoute::for_device(&device),
                    _apartment: apartment,
                })
            }
        }

        pub fn default_device_changed(&mut self) -> bool {
            self.route.as_mut().is_some_and(|route| route.changed(false))
        }

        pub fn queued_frames(&self) -> Result<u32> {
            Ok(unsafe { self.client.GetCurrentPadding()? })
        }

        pub fn buffered_ms(&self) -> f64 {
            f64::from(self.queued_frames().unwrap_or(0)) * 1000.0 / f64::from(AUDIO_SAMPLE_RATE)
        }

        pub fn write_samples(&self, pcm: &[i16]) -> Result<()> {
            self.write_samples_counted(pcm).map(|_| ())
        }

        /// Frames accepted by the WASAPI render buffer, not frames heard at the device.
        /// A saturated buffer can accept a prefix or zero without an API failure.
        pub fn write_samples_counted(&self, pcm: &[i16]) -> Result<u32> {
            let frames_wanted = (pcm.len() / 2) as u32;
            if frames_wanted == 0 {
                return Ok(0);
            }
            let gap = self.last_write_at.borrow().elapsed();
            *self.last_write_at.borrow_mut() = std::time::Instant::now();
            unsafe {
                let mut padding = self.client.GetCurrentPadding()?;
                // Keep emergency soft cap generous (160ms = 7680 frames) and never block the async
                // audio executor for 32ms or discard entire 20ms packets on normal jitter bursts!
                let soft_cap = self.buffer_frames.min(7680).max(frames_wanted);
                if padding + frames_wanted > soft_cap {
                    for _ in 0..3 {
                        std::thread::sleep(std::time::Duration::from_millis(2));
                        padding = self.client.GetCurrentPadding()?;
                        if padding + frames_wanted <= soft_cap {
                            break;
                        }
                    }
                }
                let underran = padding == 0;
                // Only add a tiny 16ms re-cushion after a genuine silence/network pause (>= 120ms),
                // NEVER inject hard silence blocks mid-waveform!
                if underran && gap >= std::time::Duration::from_millis(120) && self.buffer_frames >= frames_wanted * 2 {
                    let cushion = ((AUDIO_SAMPLE_RATE * 16) / 1000).min(self.buffer_frames - frames_wanted);
                    if cushion > 0 {
                        Self::write_silence(&self.render, cushion)?;
                        padding = self.client.GetCurrentPadding()?;
                    }
                }
                let available = self.buffer_frames.saturating_sub(padding);
                let to_write = frames_wanted.min(available);
                if to_write == 0 {
                    return Ok(0);
                }
                let ptr = self.render.GetBuffer(to_write)?;
                let n_frames = to_write as usize;
                let ramp = if underran { n_frames.min(48) } else { 0 };
                if self.is_float {
                    let dst = std::slice::from_raw_parts_mut(ptr as *mut f32, n_frames * 2);
                    for i in 0..n_frames {
                        let g = if i < ramp { (i as f32) / (ramp as f32) } else { 1.0 };
                        dst[i * 2] = (f32::from(pcm[i * 2]) / 32768.0) * g;
                        dst[i * 2 + 1] = (f32::from(pcm[i * 2 + 1]) / 32768.0) * g;
                    }
                } else {
                    let dst = std::slice::from_raw_parts_mut(ptr as *mut i16, n_frames * 2);
                    dst.copy_from_slice(&pcm[..n_frames * 2]);
                    for i in 0..ramp {
                        let g = (i as f32) / (ramp as f32);
                        dst[i * 2] = (dst[i * 2] as f32 * g) as i16;
                        dst[i * 2 + 1] = (dst[i * 2 + 1] as f32 * g) as i16;
                    }
                }
                self.render.ReleaseBuffer(to_write, 0)?;
                Ok(to_write)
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

    #[cfg(test)]
    mod playback_format_tests {
        use super::*;
        use std::cell::Cell;

        #[test]
        fn playback_format_preferred_success_activates_once() {
            let count = Cell::new(0);
            let (client, float) = initialize_playback_format(
                || { count.set(count.get() + 1); Ok(1) },
                |_, preferred| { assert!(preferred); Ok(()) },
            ).unwrap();
            assert_eq!((client, float, count.get()), (1, true, 1));
        }

        #[test]
        fn playback_format_failed_client_released_before_pcm_activation() {
            struct Instance<'a>(usize, &'a Cell<usize>);
            impl Drop for Instance<'_> {
                fn drop(&mut self) { self.1.set(self.1.get() + 1); }
            }
            let dropped = Cell::new(0);
            let mut created = 0;
            let (client, float) = initialize_playback_format(
                || {
                    assert_eq!(dropped.get(), created);
                    created += 1;
                    Ok(Instance(created, &dropped))
                },
                |client, preferred| match (client.0, preferred) {
                    (1, true) => Err(anyhow!("synthetic float rejection")),
                    (2, false) => Ok(()),
                    _ => panic!("unexpected reused client or format"),
                },
            ).unwrap();
            assert!(!float);
            assert_eq!((created, dropped.get()), (2, 1));
            drop(client);
            assert_eq!(dropped.get(), 2);
        }

        #[test]
        fn playback_format_does_not_mask_activation_or_fallback_errors() {
            let failed = initialize_playback_format::<()>(
                || Err(anyhow!("activation unavailable")),
                |_, _| panic!("no client to initialize"),
            ).unwrap_err();
            assert!(failed.to_string().contains("activation unavailable"));

            for second_activation_ok in [false, true] {
                let mut attempts = 0;
                let mut formats = Vec::new();
                let error = initialize_playback_format(
                    || {
                        attempts += 1;
                        if attempts == 2 && !second_activation_ok {
                            Err(anyhow!("second activation unavailable"))
                        } else { Ok(()) }
                    },
                    |_, preferred| {
                        formats.push(preferred);
                        Err(anyhow!(if preferred { "float rejected" } else { "PCM rejected" }))
                    },
                ).unwrap_err();
                assert_eq!(attempts, 2);
                assert_eq!(formats, if second_activation_ok { vec![true, false] } else { vec![true] });
                let chain = format!("{error:#}");
                assert!(chain.contains("float rejected"));
                assert!(chain.contains(if second_activation_ok { "PCM rejected" } else { "second activation unavailable" }));
            }
        }
    }

    #[cfg(test)]
    mod playback_apartment_tests {
        use super::*;
        use std::cell::Cell;
        use windows::Win32::Foundation::{E_FAIL, S_FALSE, S_OK};

        #[test]
        fn playback_apartment_balances_only_successful_initializations() {
            for (status, ok, releases) in [
                (S_OK, true, 1),
                (S_FALSE, true, 1),
                (RPC_E_CHANGED_MODE, true, 0),
                (E_FAIL, false, 0),
            ] {
                let count = Cell::new(0);
                let guard = PlaybackApartment::from_init(status, || count.set(count.get() + 1));
                assert_eq!(guard.is_ok(), ok);
                assert_eq!(count.get(), 0);
                drop(guard);
                assert_eq!(count.get(), releases);
            }
        }

        #[test]
        fn playback_apartment_balances_each_failed_open_on_retry() {
            let count = Cell::new(0);
            for _ in 0..32 {
                let open = || -> Result<()> {
                    let _guard =
                        PlaybackApartment::from_init(S_FALSE, || count.set(count.get() + 1))?;
                    Err(anyhow!("synthetic render initialization failure"))
                };
                assert!(open().is_err());
            }
            assert_eq!(count.get(), 32);
        }
    }

    /// RAII guard balancing `CoInitializeEx` with `CoUninitialize` only when this caller
    /// initialized COM (`hr.is_ok()`), safely ignoring `RPC_E_CHANGED_MODE`.
    struct ComInitGuard(bool);

    impl ComInitGuard {
        unsafe fn init_mta() -> Result<Self> {
            let hr = CoInitializeEx(None, COINIT_MULTITHREADED);
            if hr.is_ok() {
                Ok(Self(true))
            } else if hr == RPC_E_CHANGED_MODE {
                Ok(Self(false))
            } else {
                Err(anyhow!("CoInitializeEx failed: {hr:?}"))
            }
        }
    }

    impl Drop for ComInitGuard {
        fn drop(&mut self) {
            if self.0 {
                unsafe {
                    CoUninitialize();
                }
            }
        }
    }

    /// Captures local microphone input via WASAPI (`eCapture`) at 48kHz stereo PCM
    /// for low-latency bidirectional remote microphone streaming (`MEDIA_MIC_ADPCM`).
    pub struct WasapiMicCapture {
        client: IAudioClient,
        capture: IAudioCaptureClient,
        route: Option<AudioRoute>,
        // Declared LAST so COM interfaces release BEFORE `CoUninitialize()`.
        _com_guard: ComInitGuard,
    }

    impl WasapiMicCapture {
        pub fn default_device_changed(&mut self) -> bool {
            self.route.as_mut().is_some_and(|route| route.changed(true))
        }

        pub fn open() -> Result<Self> {
            unsafe {
                let com_guard = ComInitGuard::init_mta()?;
                let enumerator: IMMDeviceEnumerator =
                    CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
                let device = AudioRoute::microphone(&enumerator)?;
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
                Ok(Self {
                    client,
                    capture,
                    route: AudioRoute::for_device(&device),
                    _com_guard: com_guard,
                })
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
        endpoint: windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume,
        device_id: String,
        original_muted: bool,
        currently_muted: bool,
        applied: Option<bool>,
        restore_on_drop: bool,
        _com_guard: ComInitGuard,
    }

    impl LocalSpeakerMuteGuard {
        unsafe fn open_default_endpoint() -> Result<(windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume, String)> {
            use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
            let enumerator: IMMDeviceEnumerator =
                CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
            let device = enumerator.GetDefaultAudioEndpoint(eRender, eConsole)?;
            let device_id = AudioRoute::device_id(&device).ok_or_else(|| anyhow!("Missing endpoint ID"))?;
            let endpoint: IAudioEndpointVolume = device.Activate(CLSCTX_ALL, None)?;
            Ok((endpoint, device_id))
        }

        pub fn acquire(initial_mute: bool) -> Result<Self> {
            unsafe {
                let com_guard = ComInitGuard::init_mta()?;
                let (endpoint, device_id) = Self::open_default_endpoint()?;
                let original_muted = endpoint.GetMute()?.as_bool();
                let mut guard = Self {
                    endpoint,
                    device_id,
                    original_muted,
                    currently_muted: original_muted,
                    applied: None,
                    restore_on_drop: true,
                    _com_guard: com_guard,
                };
                if initial_mute {
                    guard.set_muted(true)?;
                }
                Ok(guard)
            }
        }

        fn restore_if_owned(&self) {
            if !self.restore_on_drop { return; }
            let Some(applied) = self.applied else { return };
            unsafe {
                if self.endpoint.GetMute().is_ok_and(|current| current.as_bool() == applied) {
                    let _ = self.endpoint.SetMute(self.original_muted, std::ptr::null());
                }
            }
        }

        /// Preserve a local user's mute change and remember each device's own
        /// original state across HDMI/headset transitions.
        pub fn refresh(&mut self) -> Result<()> {
            unsafe {
                let (endpoint, id) = Self::open_default_endpoint()?;
                let muted = endpoint.GetMute()?.as_bool();
                if id != self.device_id {
                    self.restore_if_owned();
                    self.original_muted = muted;
                    self.device_id = id;
                    self.endpoint = endpoint;
                    self.currently_muted = muted;
                    if let Some(desired) = self.applied {
                        self.apply(desired)?;
                    }
                } else {
                    self.endpoint = endpoint;
                    self.currently_muted = muted;
                    if self.applied != Some(muted) {
                        self.applied = None;
                        self.original_muted = muted;
                    }
                }
            }
            Ok(())
        }

        fn apply(&mut self, mute: bool) -> Result<()> {
            unsafe { self.endpoint.SetMute(mute, std::ptr::null())?; }
            self.applied = Some(mute);
            self.currently_muted = mute;
            Ok(())
        }

        pub fn set_muted(&mut self, mute: bool) -> Result<()> {
            self.refresh()?;
            self.apply(mute)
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
            self.restore_if_owned();
        }
    }
}

#[cfg(windows)]
pub use wasapi::{AudioReopen, LocalSpeakerMuteGuard, WasapiLoopback, WasapiMicCapture, WasapiPlayer};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn render_silence_skips_zero_and_pairs_positive_frames() {
        use std::cell::RefCell;
        for n in [0, 1, 768, 1680] {
            let calls = RefCell::new(Vec::new());
            let result = submit_silent_frames(
                n,
                |k| { calls.borrow_mut().push(("acquire", k)); Ok::<(), ()>(()) },
                |k| { calls.borrow_mut().push(("release_silent", k)); Ok(()) },
            );
            assert_eq!(result, Ok(()));
            let expected = if n == 0 { vec![] } else { vec![("acquire", n), ("release_silent", n)] };
            assert_eq!(calls.into_inner(), expected);
        }
    }

    #[test]
    fn render_silence_propagates_acquire_and_release_errors() {
        assert_eq!(
            submit_silent_frames(768, |_| Err("acquire"), |_| panic!("release without buffer")),
            Err("acquire")
        );
        assert_eq!(
            submit_silent_frames(1680, |_| Ok(()), |_| Err("release")),
            Err("release")
        );
    }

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
        // 36 kHz at 192 kHz aliases to an audible 12 kHz at 48 kHz under raw decimation.
        // The old 48 kHz sine landed on zero crossings even without a filter.
        let src_rate = 192_000.0f64;
        let ratio = src_rate / f64::from(AUDIO_SAMPLE_RATE); // 4.0
        let n = 4096usize;
        let ultrasonic: Vec<(f32, f32)> = (0..n)
            .map(|i| {
                let s = ((i as f64 * 36_000.0 * std::f64::consts::TAU / src_rate).sin()) as f32;
                (s, s)
            })
            .collect();
        let mut energy = 0.0f64;
        let mut bypass_energy = 0.0f64;
        let mut count = 0usize;
        // At least 12 input samples on either side for the downsampling filter.
        let mut pos = 16.0f64;
        while pos < (n - 16) as f64 {
            let (l, _) = resample_stereo_sample(&ultrasonic, pos, ratio);
            energy += f64::from(l) * f64::from(l);
            let raw = f64::from(ultrasonic[pos as usize].0);
            bypass_energy += raw * raw;
            count += 1;
            pos += ratio;
        }
        let bypass_rms = (bypass_energy / count as f64).sqrt();
        assert!(
            (0.70..0.72).contains(&bypass_rms),
            "control must expose a strong alias without filtering; got rms={bypass_rms:.3}"
        );
        let rms = (energy / count as f64).sqrt();
        assert!(
            rms < 0.15,
            "anti-aliased 192->48kHz downsampler must strongly attenuate 36kHz ultrasonic alias, got rms={rms:.3}"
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
    fn audio_reopen_backoff_throttles_failures_and_resets_on_recovery() {
        let mut reopen = AudioReopen::default();
        let mut calls = 0usize;
        let first: Option<()> = reopen.open("test-playback", || {
            calls += 1;
            Err(anyhow::anyhow!("device busy"))
        });
        assert!(first.is_none());
        assert_eq!(calls, 1);

        // Immediate retry inside 50ms backoff window must not call open() again.
        let throttled: Option<()> = reopen.open("test-playback", || {
            calls += 1;
            Ok(())
        });
        assert!(throttled.is_none());
        assert_eq!(calls, 1);

        // Recovery clears backoff attempts and retry deadline immediately.
        reopen.recovered("test-playback");
        let reopened: Option<u32> = reopen.open("test-playback", || {
            calls += 1;
            Ok(42)
        });
        assert_eq!(reopened, Some(42));
        assert_eq!(calls, 2);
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
