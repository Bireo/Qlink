//! Windows WASAPI Loopback Desktop Audio Capture & Low-Latency Audio Render Playback.
//! Re-exports the cross-platform pure-Rust IMA-ADPCM codec from `qlink-media`.

pub use qlink_media::audio::{
    decode_stereo_adpcm, encode_stereo_adpcm, AUDIO_CHANNELS, AUDIO_FRAME_SAMPLES,
    AUDIO_SAMPLE_RATE,
};

#[cfg(windows)]
mod wasapi {
    use super::{AUDIO_CHANNELS, AUDIO_SAMPLE_RATE};
    use anyhow::{anyhow, Result};
    use windows::Win32::Media::Audio::*;
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CLSCTX_ALL, COINIT_MULTITHREADED,
    };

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

    pub struct WasapiLoopback {
        client: IAudioClient,
        capture: IAudioCaptureClient,
    }

    impl WasapiLoopback {
        pub fn open() -> Result<Self> {
            unsafe {
                let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
                let enumerator: IMMDeviceEnumerator =
                    CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
                let device = enumerator.GetDefaultAudioEndpoint(eRender, eConsole)?;
                let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
                let fmt = pcm_48k_stereo_format();
                let flags = AUDCLNT_STREAMFLAGS_LOOPBACK
                    | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
                    | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
                client
                    .Initialize(AUDCLNT_SHAREMODE_SHARED, flags, 400_000, 0, &fmt, None)
                    .map_err(|e| anyhow!("WASAPI Loopback Initialize failed: {e}"))?;
                let capture: IAudioCaptureClient = client.GetService()?;
                client.Start()?;
                tracing::info!("WASAPI Loopback desktop audio capture started (48kHz stereo)");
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
                client
                    .Initialize(AUDCLNT_SHAREMODE_SHARED, flags, 800_000, 0, &fmt, None)
                    .map_err(|e| anyhow!("WASAPI Player Initialize failed: {e}"))?;
                let buffer_frames = client.GetBufferSize()?;
                let render: IAudioRenderClient = client.GetService()?;
                client.Start()?;
                tracing::info!(buffer_frames, "WASAPI audio playback started (48kHz stereo)");
                Ok(Self {
                    client,
                    render,
                    buffer_frames,
                })
            }
        }

        pub fn write_samples(&self, pcm: &[i16]) -> Result<()> {
            let frames_wanted = (pcm.len() / 2) as u32;
            if frames_wanted == 0 {
                return Ok(());
            }
            unsafe {
                let padding = self.client.GetCurrentPadding()?;
                let available = self.buffer_frames.saturating_sub(padding);
                if available < frames_wanted {
                    return Ok(());
                }
                let ptr = self.render.GetBuffer(frames_wanted)?;
                std::ptr::copy_nonoverlapping(
                    pcm.as_ptr(),
                    ptr as *mut i16,
                    (frames_wanted as usize) * 2,
                );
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
    pub struct LocalSpeakerMuteGuard {
        endpoint: windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume,
        original_muted: bool,
        currently_muted: bool,
        restore_on_drop: bool,
    }

    impl LocalSpeakerMuteGuard {
        pub fn acquire(initial_mute: bool) -> Result<Self> {
            use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
            unsafe {
                let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
                let enumerator: IMMDeviceEnumerator =
                    CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
                let device = enumerator.GetDefaultAudioEndpoint(eRender, eConsole)?;
                let endpoint: IAudioEndpointVolume = device.Activate(CLSCTX_ALL, None)?;
                let original_muted = endpoint.GetMute()?.as_bool();
                let mut guard = Self {
                    endpoint,
                    original_muted,
                    currently_muted: original_muted,
                    restore_on_drop: true,
                };
                if initial_mute {
                    guard.set_muted(true)?;
                }
                Ok(guard)
            }
        }

        pub fn set_muted(&mut self, mute: bool) -> Result<()> {
            unsafe {
                self.endpoint.SetMute(mute, std::ptr::null())?;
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
            if self.restore_on_drop {
                unsafe {
                    let _ = self.endpoint.SetMute(self.original_muted, std::ptr::null());
                }
            }
        }
    }
}

#[cfg(windows)]
pub use wasapi::{LocalSpeakerMuteGuard, WasapiLoopback, WasapiMicCapture, WasapiPlayer};
