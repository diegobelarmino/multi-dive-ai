//! WASAPI microphone capture (16 kHz mono PCM16) and pure audio helpers.
//!
//! The Windows backend captures the default console capture endpoint in shared
//! mode, downmixes/resamples to 16 kHz mono and returns small `i16` chunks.
//! Audio stays in memory only; nothing is written to disk. Pure helpers (RMS,
//! WAV encoding, downmix, resampling and format classification) are always
//! compiled and unit-tested without real audio devices.

use mda_platform::{AudioCapture, AudioChunk, PlatformError, PlatformResult};
use std::time::Duration;

/// Target sample rate for speech-to-text audio chunks.
pub const TARGET_SAMPLE_RATE: u32 = 16_000;

/// Target chunk size (30 ms at 16 kHz) for responsive level/VAD updates.
const CHUNK_SAMPLES: usize = 480;
const POLL_INTERVAL: Duration = Duration::from_millis(10);

const WAVE_FORMAT_PCM: u16 = 1;
const WAVE_FORMAT_IEEE_FLOAT: u16 = 3;
const WAVE_FORMAT_EXTENSIBLE: u16 = 0xFFFE;

/// Sample encoding supported by the capture converter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SampleEncoding {
    F32,
    I16,
}

/// Validated microphone mix format (before resampling to 16 kHz).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InputFormat {
    pub channels: u16,
    pub sample_rate: u32,
    pub encoding: SampleEncoding,
}

impl InputFormat {
    fn bytes_per_sample(self) -> usize {
        match self.encoding {
            SampleEncoding::F32 => 4,
            SampleEncoding::I16 => 2,
        }
    }

    fn block_align(self) -> usize {
        usize::from(self.channels) * self.bytes_per_sample()
    }
}

/// Resolve the supported encoding from a mix format description.
///
/// Supports 32-bit IEEE float and 16-bit PCM, both plain and
/// `WAVE_FORMAT_EXTENSIBLE` (32-bit float or 16-bit PCM subformat). Anything
/// else fails with a clear `Unsupported` error.
pub fn resolve_input_format(
    format_tag: u16,
    channels: u16,
    sample_rate: u32,
    bits_per_sample: u16,
    extensible_encoding: Option<SampleEncoding>,
) -> PlatformResult<InputFormat> {
    if channels == 0 || sample_rate == 0 {
        return Err(PlatformError::Audio(
            "WASAPI mix format has zero channels or sample rate".to_string(),
        ));
    }
    let encoding = if format_tag == WAVE_FORMAT_EXTENSIBLE {
        match extensible_encoding {
            Some(SampleEncoding::F32) if bits_per_sample == 32 => Some(SampleEncoding::F32),
            Some(SampleEncoding::I16) if bits_per_sample == 16 => Some(SampleEncoding::I16),
            _ => None,
        }
    } else {
        match format_tag {
            WAVE_FORMAT_IEEE_FLOAT if bits_per_sample == 32 => Some(SampleEncoding::F32),
            WAVE_FORMAT_PCM if bits_per_sample == 16 => Some(SampleEncoding::I16),
            _ => None,
        }
    };
    match encoding {
        Some(encoding) => Ok(InputFormat {
            channels,
            sample_rate,
            encoding,
        }),
        None => Err(PlatformError::Unsupported(format!(
            "unsupported microphone format (tag=0x{format_tag:04x}, bits={bits_per_sample}); expected 32-bit float or 16-bit PCM"
        ))),
    }
}

/// Validate the full WASAPI mix-format layout and resolve the supported
/// encoding. Beyond the format tag/bit depth checks in
/// [`resolve_input_format`], this rejects zero channels/sample rate as well as
/// a missing or inconsistent `nBlockAlign`/`nAvgBytesPerSec` so the capture
/// loop can derive frame byte lengths safely from `frames * block_align`.
pub fn resolve_mix_format(
    format_tag: u16,
    channels: u16,
    sample_rate: u32,
    block_align: u16,
    avg_bytes_per_sec: u32,
    bits_per_sample: u16,
    extensible_encoding: Option<SampleEncoding>,
) -> PlatformResult<InputFormat> {
    let format = resolve_input_format(
        format_tag,
        channels,
        sample_rate,
        bits_per_sample,
        extensible_encoding,
    )?;
    if block_align == 0 || avg_bytes_per_sec == 0 {
        return Err(PlatformError::Audio(
            "WASAPI mix format has zero block align or average byte rate".to_string(),
        ));
    }
    let expected_block_align = format.block_align();
    if expected_block_align > usize::from(u16::MAX)
        || usize::from(block_align) != expected_block_align
    {
        return Err(PlatformError::Audio(format!(
            "WASAPI mix format block align mismatch (block_align={block_align}, expected={expected_block_align})"
        )));
    }
    let expected_avg_bytes = u64::from(sample_rate) * expected_block_align as u64;
    if u64::from(avg_bytes_per_sec) != expected_avg_bytes {
        return Err(PlatformError::Audio(format!(
            "WASAPI mix format average byte rate mismatch (avg_bytes_per_sec={avg_bytes_per_sec}, expected={expected_avg_bytes})"
        )));
    }
    Ok(format)
}

/// Normalized RMS level of `i16` samples in `0..=100` (100 = full scale).
pub fn rms_level(samples: &[i16]) -> u8 {
    if samples.is_empty() {
        return 0;
    }
    let sum_squares: f64 = samples
        .iter()
        .map(|&sample| {
            let value = f64::from(sample) / 32768.0;
            value * value
        })
        .sum();
    let rms = (sum_squares / samples.len() as f64).sqrt();
    (rms * 100.0).round().clamp(0.0, 100.0) as u8
}

/// Encode mono PCM16 samples as a 44-byte RIFF/WAVE file.
pub fn encode_wav_pcm16(samples: &[i16], sample_rate: u32) -> Vec<u8> {
    const HEADER_LEN: usize = 44;
    let max_data_len = (u32::MAX as usize).saturating_sub(36);
    let requested_data_len = samples.len().saturating_mul(2);
    // Keep the data chunk even-sized and within the 32-bit RIFF size field.
    let data_len = requested_data_len.min(max_data_len) & !1;
    let usable_samples = data_len / 2;
    let byte_rate = sample_rate.saturating_mul(2);

    let mut out = Vec::with_capacity(HEADER_LEN + data_len);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&36_u32.saturating_add(data_len as u32).to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16_u32.to_le_bytes());
    out.extend_from_slice(&1_u16.to_le_bytes()); // PCM
    out.extend_from_slice(&1_u16.to_le_bytes()); // mono
    out.extend_from_slice(&sample_rate.to_le_bytes());
    out.extend_from_slice(&byte_rate.to_le_bytes());
    out.extend_from_slice(&2_u16.to_le_bytes()); // block align
    out.extend_from_slice(&16_u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&(data_len as u32).to_le_bytes());
    for sample in &samples[..usable_samples] {
        out.extend_from_slice(&sample.to_le_bytes());
    }
    out
}

/// Downmix interleaved frames to mono by averaging all channels per frame.
pub fn downmix_to_mono_f32(interleaved: &[f32], channels: u16) -> Vec<f32> {
    let channels = usize::from(channels);
    if channels == 0 {
        return Vec::new();
    }
    if channels == 1 {
        return interleaved.to_vec();
    }
    let frames = interleaved.len() / channels;
    let mut mono = Vec::with_capacity(frames);
    for frame in interleaved.chunks_exact(channels) {
        let sum: f32 = frame.iter().copied().sum();
        mono.push(sum / channels as f32);
    }
    mono
}

/// Linear-interpolation resampler. Output length is `len * to_rate / from_rate`
/// (integer floor) and the last sample is held for the final fractional step.
pub fn resample_linear(samples: &[f32], from_rate: u32, to_rate: u32) -> Vec<f32> {
    if samples.is_empty() || from_rate == 0 || to_rate == 0 {
        return Vec::new();
    }
    if from_rate == to_rate {
        return samples.to_vec();
    }
    let out_len = (samples.len() as u64 * u64::from(to_rate) / u64::from(from_rate)) as usize;
    if out_len == 0 {
        return Vec::new();
    }
    let ratio = f64::from(from_rate) / f64::from(to_rate);
    let last_index = samples.len() - 1;
    let mut out = Vec::with_capacity(out_len);
    for index in 0..out_len {
        let source = index as f64 * ratio;
        let base = source.floor() as usize;
        let fraction = (source - base as f64) as f32;
        let first = samples[base.min(last_index)];
        let second = samples[(base + 1).min(last_index)];
        out.push(first + (second - first) * fraction);
    }
    out
}

/// Stateful streaming resampler carrying fractional phase, previous sample and
/// anti-alias filter history across calls, so WASAPI packet boundaries never
/// reset the resampling phase (which previously lost the fractional remainder
/// of every packet and produced drift/discontinuities).
///
/// Output positions follow the global sample stream exactly:
/// output `k` samples the continuous input at position
/// `k * from_rate / to_rate`. A 3-tap causal low-pass (`0.25, 0.5, 0.25`) is
/// applied before interpolation when downsampling to reduce aliasing.
#[derive(Debug, Clone)]
pub struct StreamingResampler {
    from_rate: u32,
    to_rate: u32,
    in_frames: u64,
    out_frames: u64,
    prev1: f32,
    prev2: f32,
    prev_filtered: f32,
    has_prev: bool,
}

impl StreamingResampler {
    pub fn new(from_rate: u32, to_rate: u32) -> Self {
        Self {
            from_rate,
            to_rate,
            in_frames: 0,
            out_frames: 0,
            prev1: 0.0,
            prev2: 0.0,
            prev_filtered: 0.0,
            has_prev: false,
        }
    }

    pub fn reset(&mut self) {
        self.in_frames = 0;
        self.out_frames = 0;
        self.prev1 = 0.0;
        self.prev2 = 0.0;
        self.prev_filtered = 0.0;
        self.has_prev = false;
    }

    /// Push the next block of mono `f32` input samples and append resampled
    /// output samples to `out`. Outputs whose interpolation needs the next
    /// input sample are deferred to the next call (at most one output sample
    /// remains deferred at end of stream).
    pub fn push(&mut self, input: &[f32], out: &mut Vec<f32>) {
        if input.is_empty() || self.from_rate == 0 || self.to_rate == 0 {
            return;
        }
        let downsample = self.from_rate > self.to_rate;
        let filtered: Vec<f32> = if downsample {
            let mut filtered = Vec::with_capacity(input.len());
            for &sample in input {
                filtered.push(0.25 * sample + 0.5 * self.prev1 + 0.25 * self.prev2);
                self.prev2 = self.prev1;
                self.prev1 = sample;
            }
            filtered
        } else {
            input.to_vec()
        };
        let base_in = self.in_frames;
        let end_in = base_in + input.len() as u64;
        let prev_filtered = self.prev_filtered;
        let has_prev = self.has_prev;
        let from_rate = u128::from(self.from_rate);
        let to_rate = u128::from(self.to_rate);
        let mut out_frames = self.out_frames;
        loop {
            let num = u128::from(out_frames) * from_rate;
            let idx = num / to_rate;
            let rem = num % to_rate;
            if rem == 0 {
                if idx >= u128::from(end_in) {
                    break;
                }
                let idx = idx as u64;
                let sample = if has_prev && idx + 1 == base_in {
                    prev_filtered
                } else {
                    filtered[(idx - base_in) as usize]
                };
                out.push(sample);
            } else {
                if idx + 1 >= u128::from(end_in) {
                    break;
                }
                let idx = idx as u64;
                let sample_at = |position: u64| -> f32 {
                    if has_prev && position + 1 == base_in {
                        prev_filtered
                    } else {
                        filtered[(position - base_in) as usize]
                    }
                };
                let first = sample_at(idx);
                let second = sample_at(idx + 1);
                let fraction = (rem as f64 / f64::from(self.to_rate)) as f32;
                out.push(first + (second - first) * fraction);
            }
            out_frames += 1;
        }
        self.in_frames = end_in;
        self.out_frames = out_frames;
        if let Some(&last) = filtered.last() {
            self.prev_filtered = last;
        }
        self.has_prev = true;
    }
}

fn decode_to_mono(bytes: &[u8], frames: usize, format: InputFormat) -> Vec<f32> {
    let channels = usize::from(format.channels);
    if channels == 0 || frames == 0 {
        return Vec::new();
    }
    let sample_count = frames.saturating_mul(channels);
    match format.encoding {
        SampleEncoding::F32 => {
            let available = bytes.len() / 4;
            let mut interleaved = Vec::with_capacity(sample_count.min(available));
            for index in 0..sample_count.min(available) {
                let offset = index * 4;
                interleaved.push(f32::from_le_bytes([
                    bytes[offset],
                    bytes[offset + 1],
                    bytes[offset + 2],
                    bytes[offset + 3],
                ]));
            }
            downmix_to_mono_f32(&interleaved, format.channels)
        }
        SampleEncoding::I16 => {
            let available = bytes.len() / 2;
            let mut interleaved = Vec::with_capacity(sample_count.min(available));
            for index in 0..sample_count.min(available) {
                let offset = index * 2;
                let value = i16::from_le_bytes([bytes[offset], bytes[offset + 1]]);
                interleaved.push(f32::from(value) / 32768.0);
            }
            downmix_to_mono_f32(&interleaved, format.channels)
        }
    }
}

fn f32_to_i16(samples: &[f32]) -> Vec<i16> {
    samples
        .iter()
        .map(|&sample| (sample.clamp(-1.0, 1.0) * 32767.0).round() as i16)
        .collect()
}

#[cfg(test)]
fn convert_packet_to_i16(bytes: &[u8], frames: usize, format: InputFormat) -> Vec<i16> {
    let mono = decode_to_mono(bytes, frames, format);
    let resampled = resample_linear(&mono, format.sample_rate, TARGET_SAMPLE_RATE);
    f32_to_i16(&resampled)
}

#[cfg(windows)]
mod imp {
    use super::*;
    use std::ffi::c_void;
    use std::ptr;
    use std::time::Instant;
    use windows::core::GUID;
    use windows::Win32::Foundation::RPC_E_CHANGED_MODE;
    use windows::Win32::Media::Audio::{
        eCapture, eConsole, IAudioCaptureClient, IAudioClient, IMMDeviceEnumerator,
        MMDeviceEnumerator, AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED, WAVEFORMATEX,
        WAVEFORMATEXTENSIBLE,
    };
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_ALL,
        COINIT_MULTITHREADED,
    };

    const SUBTYPE_IEEE_FLOAT: GUID = GUID::from_u128(0x00000003_0000_0010_8000_00aa00389b71);
    const SUBTYPE_PCM: GUID = GUID::from_u128(0x00000001_0000_0010_8000_00aa00389b71);

    struct ComGuard {
        should_uninitialize: bool,
    }

    impl ComGuard {
        fn init() -> PlatformResult<Self> {
            let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
            if hr == RPC_E_CHANGED_MODE {
                Ok(Self {
                    should_uninitialize: false,
                })
            } else if hr.is_ok() {
                Ok(Self {
                    should_uninitialize: true,
                })
            } else {
                Err(PlatformError::Audio(format!(
                    "CoInitializeEx failed: {hr:?}"
                )))
            }
        }
    }

    impl Drop for ComGuard {
        fn drop(&mut self) {
            if self.should_uninitialize {
                unsafe {
                    CoUninitialize();
                }
            }
        }
    }

    unsafe fn parse_mix_format(format_ptr: *const WAVEFORMATEX) -> PlatformResult<InputFormat> {
        let base = unsafe { ptr::read_unaligned(format_ptr) };
        let format_tag = base.wFormatTag;
        let bits_per_sample = base.wBitsPerSample;
        let extensible_encoding = if format_tag == WAVE_FORMAT_EXTENSIBLE {
            if base.cbSize < 22 {
                return Err(PlatformError::Audio(
                    "extensible mix format is too small".to_string(),
                ));
            }
            let typed = format_ptr as *const WAVEFORMATEXTENSIBLE;
            let subformat = unsafe { ptr::read_unaligned(ptr::addr_of!((*typed).SubFormat)) };
            if subformat == SUBTYPE_IEEE_FLOAT {
                Some(SampleEncoding::F32)
            } else if subformat == SUBTYPE_PCM {
                Some(SampleEncoding::I16)
            } else {
                None
            }
        } else {
            None
        };
        resolve_mix_format(
            format_tag,
            base.nChannels,
            base.nSamplesPerSec,
            base.nBlockAlign,
            base.nAvgBytesPerSec,
            bits_per_sample,
            extensible_encoding,
        )
    }

    pub(super) struct Backend {
        client: Option<IAudioClient>,
        capture: Option<IAudioCaptureClient>,
        format: InputFormat,
        started: bool,
        pending: Vec<i16>,
        resampler: StreamingResampler,
        com: Option<ComGuard>,
    }

    impl Backend {
        pub(super) fn new() -> PlatformResult<Self> {
            let com = ComGuard::init()?;
            let enumerator: IMMDeviceEnumerator = unsafe {
                CoCreateInstance(
                    &MMDeviceEnumerator,
                    None::<&windows::core::IUnknown>,
                    CLSCTX_ALL,
                )
            }
            .map_err(|err| {
                PlatformError::Audio(format!("failed to create MMDeviceEnumerator: {err}"))
            })?;
            let device = unsafe { enumerator.GetDefaultAudioEndpoint(eCapture, eConsole) }
                .map_err(|err| {
                    PlatformError::Audio(format!("no default microphone endpoint: {err}"))
                })?;
            let client: IAudioClient =
                unsafe { device.Activate(CLSCTX_ALL, None) }.map_err(|err| {
                    PlatformError::Audio(format!("failed to activate IAudioClient: {err}"))
                })?;
            let mix_ptr = unsafe { client.GetMixFormat() }.map_err(|err| {
                PlatformError::Audio(format!("IAudioClient::GetMixFormat failed: {err}"))
            })?;
            if mix_ptr.is_null() {
                return Err(PlatformError::Audio(
                    "IAudioClient::GetMixFormat returned a null format".to_string(),
                ));
            }
            let initialized: PlatformResult<InputFormat> = (|| {
                let format = unsafe { parse_mix_format(mix_ptr) }?;
                unsafe { client.Initialize(AUDCLNT_SHAREMODE_SHARED, 0, 0, 0, mix_ptr, None) }
                    .map_err(|err| {
                        PlatformError::Audio(format!("IAudioClient::Initialize failed: {err}"))
                    })?;
                Ok(format)
            })();
            unsafe {
                CoTaskMemFree(Some(mix_ptr as *const c_void));
            }
            let format = initialized?;
            let capture: IAudioCaptureClient = unsafe { client.GetService() }.map_err(|err| {
                PlatformError::Audio(format!("failed to get IAudioCaptureClient service: {err}"))
            })?;
            let resampler = StreamingResampler::new(format.sample_rate, TARGET_SAMPLE_RATE);
            Ok(Self {
                client: Some(client),
                capture: Some(capture),
                format,
                started: false,
                pending: Vec::new(),
                resampler,
                com: Some(com),
            })
        }

        pub(super) fn start(&mut self) -> PlatformResult<()> {
            if self.started {
                return Ok(());
            }
            let client = self.client.as_ref().ok_or_else(|| {
                PlatformError::Audio("audio client is not initialized".to_string())
            })?;
            unsafe { client.Start() }.map_err(|err| {
                PlatformError::Audio(format!("IAudioClient::Start failed: {err}"))
            })?;
            self.started = true;
            Ok(())
        }

        pub(super) fn stop(&mut self) -> PlatformResult<()> {
            let mut result = Ok(());
            if self.started {
                if let Some(client) = self.client.as_ref() {
                    if let Err(err) = unsafe { client.Stop() } {
                        result = Err(PlatformError::Audio(format!(
                            "IAudioClient::Stop failed: {err}"
                        )));
                    }
                }
                self.started = false;
            }
            self.pending.fill(0);
            self.pending.clear();
            self.resampler.reset();
            result
        }

        fn drain_packets(&mut self) -> PlatformResult<()> {
            let capture = self.capture.as_ref().ok_or_else(|| {
                PlatformError::Audio("capture client is not initialized".to_string())
            })?;
            let format = self.format;
            let resampler = &mut self.resampler;
            let mut converted_samples = Vec::new();
            loop {
                let next_packet = unsafe { capture.GetNextPacketSize() }.map_err(|err| {
                    PlatformError::Audio(format!(
                        "IAudioCaptureClient::GetNextPacketSize failed: {err}"
                    ))
                })?;
                if next_packet == 0 {
                    break;
                }
                let mut data: *mut u8 = ptr::null_mut();
                let mut frames: u32 = 0;
                let mut flags: u32 = 0;
                unsafe { capture.GetBuffer(&mut data, &mut frames, &mut flags, None, None) }
                    .map_err(|err| {
                        PlatformError::Audio(format!(
                            "IAudioCaptureClient::GetBuffer failed: {err}"
                        ))
                    })?;
                let frame_count = frames as usize;
                let converted: PlatformResult<Vec<i16>> = if frame_count == 0 {
                    Ok(Vec::new())
                } else if (flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32) != 0 || data.is_null() {
                    let zeros = vec![0.0_f32; frame_count];
                    let mut resampled = Vec::new();
                    resampler.push(&zeros, &mut resampled);
                    Ok(f32_to_i16(&resampled))
                } else {
                    (|| {
                        // Derive the packet byte length from validated frames *
                        // block_align before touching the raw buffer.
                        let byte_len =
                            frame_count
                                .checked_mul(format.block_align())
                                .ok_or_else(|| {
                                    PlatformError::Audio(
                                        "audio packet byte length overflow".to_string(),
                                    )
                                })?;
                        if byte_len > isize::MAX as usize {
                            return Err(PlatformError::Audio(
                                "audio packet byte length exceeds slice bounds".to_string(),
                            ));
                        }
                        let bytes = unsafe { std::slice::from_raw_parts(data, byte_len) };
                        let mono = decode_to_mono(bytes, frame_count, format);
                        let mut resampled = Vec::new();
                        resampler.push(&mono, &mut resampled);
                        Ok(f32_to_i16(&resampled))
                    })()
                };
                let release_result = unsafe { capture.ReleaseBuffer(frames) }.map_err(|err| {
                    PlatformError::Audio(format!(
                        "IAudioCaptureClient::ReleaseBuffer failed: {err}"
                    ))
                });
                let converted = converted?;
                release_result?;
                converted_samples.extend_from_slice(&converted);
            }
            self.pending.extend_from_slice(&converted_samples);
            Ok(())
        }

        pub(super) fn read_chunk(
            &mut self,
            timeout: Duration,
        ) -> PlatformResult<Option<AudioChunk>> {
            if !self.started {
                return Err(PlatformError::Audio(
                    "audio capture is not started".to_string(),
                ));
            }
            let started = Instant::now();
            loop {
                self.drain_packets()?;
                if self.pending.len() >= CHUNK_SAMPLES {
                    break;
                }
                let elapsed = started.elapsed();
                if elapsed >= timeout {
                    break;
                }
                let remaining = timeout.saturating_sub(elapsed);
                std::thread::sleep(POLL_INTERVAL.min(remaining));
            }
            if self.pending.is_empty() {
                return Ok(None);
            }
            let samples = std::mem::take(&mut self.pending);
            Ok(Some(AudioChunk {
                sample_rate: TARGET_SAMPLE_RATE,
                samples,
            }))
        }
    }

    impl Drop for Backend {
        fn drop(&mut self) {
            if self.started {
                if let Some(client) = self.client.as_ref() {
                    let _ = unsafe { client.Stop() };
                }
                self.started = false;
            }
            self.pending.fill(0);
            self.pending.clear();
            // Release COM interfaces before uninitializing COM.
            self.capture = None;
            self.client = None;
            self.com = None;
        }
    }
}

/// WASAPI microphone capture backend.
pub struct WasapiCapture {
    #[cfg(windows)]
    backend: Option<imp::Backend>,
    #[cfg(not(windows))]
    _private: (),
}

impl WasapiCapture {
    pub fn new() -> Self {
        #[cfg(windows)]
        {
            Self { backend: None }
        }
        #[cfg(not(windows))]
        {
            Self { _private: () }
        }
    }

    /// Whether the native WASAPI backend is compiled in for this platform.
    pub fn is_supported() -> bool {
        cfg!(windows)
    }
}

impl Default for WasapiCapture {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(windows)]
impl AudioCapture for WasapiCapture {
    fn start(&mut self) -> PlatformResult<()> {
        if self.backend.is_none() {
            self.backend = Some(imp::Backend::new()?);
        }
        let start_result = match self.backend.as_mut() {
            Some(backend) => backend.start(),
            None => Err(PlatformError::Audio(
                "audio backend is unavailable".to_string(),
            )),
        };
        if let Err(err) = start_result {
            self.backend = None;
            return Err(err);
        }
        Ok(())
    }

    fn read_chunk(&mut self, timeout: Duration) -> PlatformResult<Option<AudioChunk>> {
        let backend = self
            .backend
            .as_mut()
            .ok_or_else(|| PlatformError::Audio("audio capture is not started".to_string()))?;
        backend.read_chunk(timeout)
    }

    fn stop(&mut self) -> PlatformResult<()> {
        if let Some(mut backend) = self.backend.take() {
            let result = backend.stop();
            // `backend` drops here, releasing the client and COM.
            result?;
        }
        Ok(())
    }
}

#[cfg(not(windows))]
impl AudioCapture for WasapiCapture {
    fn start(&mut self) -> PlatformResult<()> {
        Err(PlatformError::Unsupported(
            "WASAPI audio capture is only available on Windows".to_string(),
        ))
    }

    fn read_chunk(&mut self, _timeout: Duration) -> PlatformResult<Option<AudioChunk>> {
        Err(PlatformError::Unsupported(
            "WASAPI audio capture is only available on Windows".to_string(),
        ))
    }

    fn stop(&mut self) -> PlatformResult<()> {
        Err(PlatformError::Unsupported(
            "WASAPI audio capture is only available on Windows".to_string(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wav_encoder_writes_riff_header_and_pcm16_samples() {
        let samples = [1_i16, -2, 32767];
        let wav = encode_wav_pcm16(&samples, TARGET_SAMPLE_RATE);
        assert_eq!(wav.len(), 44 + samples.len() * 2);
        assert_eq!(&wav[0..4], b"RIFF");
        assert_eq!(u32::from_le_bytes(wav[4..8].try_into().unwrap()), 42);
        assert_eq!(&wav[8..12], b"WAVE");
        assert_eq!(&wav[12..16], b"fmt ");
        assert_eq!(u32::from_le_bytes(wav[16..20].try_into().unwrap()), 16);
        assert_eq!(u16::from_le_bytes(wav[20..22].try_into().unwrap()), 1);
        assert_eq!(u16::from_le_bytes(wav[22..24].try_into().unwrap()), 1);
        assert_eq!(
            u32::from_le_bytes(wav[24..28].try_into().unwrap()),
            TARGET_SAMPLE_RATE
        );
        assert_eq!(
            u32::from_le_bytes(wav[28..32].try_into().unwrap()),
            TARGET_SAMPLE_RATE * 2
        );
        assert_eq!(u16::from_le_bytes(wav[32..34].try_into().unwrap()), 2);
        assert_eq!(u16::from_le_bytes(wav[34..36].try_into().unwrap()), 16);
        assert_eq!(&wav[36..40], b"data");
        assert_eq!(u32::from_le_bytes(wav[40..44].try_into().unwrap()), 6);
        for (index, sample) in samples.iter().enumerate() {
            let offset = 44 + index * 2;
            assert_eq!(
                i16::from_le_bytes(wav[offset..offset + 2].try_into().unwrap()),
                *sample
            );
        }

        let empty = encode_wav_pcm16(&[], 8_000);
        assert_eq!(empty.len(), 44);
        assert_eq!(u32::from_le_bytes(empty[4..8].try_into().unwrap()), 36);
        assert_eq!(u32::from_le_bytes(empty[40..44].try_into().unwrap()), 0);
        assert_eq!(
            u32::from_le_bytes(empty[28..32].try_into().unwrap()),
            16_000
        );
    }

    #[test]
    fn rms_level_is_normalized_zero_to_hundred() {
        assert_eq!(rms_level(&[]), 0);
        assert_eq!(rms_level(&[0; 160]), 0);
        assert_eq!(rms_level(&[32767; 160]), 100);
        assert_eq!(rms_level(&[-32768; 160]), 100);
        assert_eq!(rms_level(&[16384; 160]), 50);
        assert_eq!(rms_level(&[-16384; 160]), 50);
        let mixed = rms_level(&[32767, 0, 32767, 0]);
        assert!(mixed > 0 && mixed < 100, "mixed level: {mixed}");
    }

    #[test]
    fn downmix_stereo_averages_channels_per_frame() {
        assert_eq!(
            downmix_to_mono_f32(&[1.0, -1.0, 0.5, 0.5], 2),
            vec![0.0, 0.5]
        );
        assert_eq!(downmix_to_mono_f32(&[0.25, 0.5], 1), vec![0.25, 0.5]);
        assert!(downmix_to_mono_f32(&[1.0, 2.0], 0).is_empty());
        // Trailing partial frame is ignored.
        assert_eq!(downmix_to_mono_f32(&[1.0, 2.0, 4.0], 2), vec![1.5]);
    }

    #[test]
    fn resample_48k_to_16k_has_expected_length_and_smooths() {
        let input: Vec<f32> = (0..480).map(|index| index as f32 / 480.0).collect();
        let output = resample_linear(&input, 48_000, 16_000);
        assert_eq!(output.len(), 160);
        assert!((output[0] - 0.0).abs() < 1e-6);
        // All interpolated samples stay within the original range and increase.
        for pair in output.windows(2) {
            assert!(pair[1] >= pair[0]);
            assert!(pair[1] <= 1.0);
        }

        let step = resample_linear(&[0.0, 1.0], 2, 4);
        assert_eq!(step.len(), 4);
        assert!((step[0] - 0.0).abs() < 1e-6);
        assert!((step[1] - 0.5).abs() < 1e-6);
        assert!((step[2] - 1.0).abs() < 1e-6);
        assert!((step[3] - 1.0).abs() < 1e-6);

        assert_eq!(resample_linear(&[0.1, 0.2], 16_000, 16_000), vec![0.1, 0.2]);
        assert!(resample_linear(&[], 48_000, 16_000).is_empty());
        assert!(resample_linear(&[0.1], 0, 16_000).is_empty());
    }

    #[test]
    fn streaming_resampler_preserves_phase_and_length_across_packets() {
        for &(src_rate, packet_len, packets) in &[
            (48_000_u32, 100_usize, 100_usize),
            (44_100, 100, 100),
            (32_000, 333, 30),
        ] {
            let total = packet_len * packets;
            let input: Vec<f32> = (0..total)
                .map(|index| (index as f32 * 0.01).sin())
                .collect();
            let mut streamed = Vec::new();
            let mut resampler = StreamingResampler::new(src_rate, TARGET_SAMPLE_RATE);
            for packet in input.chunks(packet_len) {
                let mut out = Vec::new();
                resampler.push(packet, &mut out);
                streamed.extend_from_slice(&out);
            }
            let mut single = Vec::new();
            let mut single_resampler = StreamingResampler::new(src_rate, TARGET_SAMPLE_RATE);
            single_resampler.push(&input, &mut single);

            let expected = total as f64 * f64::from(TARGET_SAMPLE_RATE) / f64::from(src_rate);
            assert!(
                (streamed.len() as f64 - expected).abs() <= 2.0,
                "rate {src_rate}: got {} samples, expected ~{expected}",
                streamed.len()
            );
            // Streaming in packets must be identical to a single push: no
            // fractional-phase reset or filter-history discontinuity.
            assert_eq!(streamed.len(), single.len());
            for (a, b) in streamed.iter().zip(single.iter()) {
                assert!(
                    (a - b).abs() < 1e-6,
                    "rate {src_rate}: packet output diverged ({a} vs {b})"
                );
            }
            // A slow sine stays smooth across packet boundaries.
            for pair in streamed.windows(2) {
                assert!(
                    (pair[1] - pair[0]).abs() < 0.5,
                    "rate {src_rate}: discontinuity {:?}",
                    pair
                );
            }
        }

        // Identity rate passes samples through without dropping any.
        let mut identity = StreamingResampler::new(TARGET_SAMPLE_RATE, TARGET_SAMPLE_RATE);
        let mut out = Vec::new();
        identity.push(&[0.1, 0.2, 0.3], &mut out);
        identity.push(&[0.4, 0.5], &mut out);
        assert_eq!(out, vec![0.1, 0.2, 0.3, 0.4, 0.5]);
    }

    #[test]
    fn mix_format_validation_rejects_invalid_block_align_and_zero_fields() {
        let float = resolve_mix_format(3, 2, 48_000, 8, 48_000 * 8, 32, None).unwrap();
        assert_eq!(
            float,
            InputFormat {
                channels: 2,
                sample_rate: 48_000,
                encoding: SampleEncoding::F32
            }
        );
        let pcm = resolve_mix_format(1, 2, 48_000, 4, 48_000 * 4, 16, None).unwrap();
        assert_eq!(pcm.encoding, SampleEncoding::I16);
        let ext = resolve_mix_format(
            0xFFFE,
            2,
            44_100,
            8,
            44_100 * 8,
            32,
            Some(SampleEncoding::F32),
        )
        .unwrap();
        assert_eq!(ext.encoding, SampleEncoding::F32);

        // nBlockAlign must equal channels * bytes_per_sample.
        assert!(matches!(
            resolve_mix_format(3, 2, 48_000, 2, 48_000 * 2, 32, None),
            Err(PlatformError::Audio(_))
        ));
        // nAvgBytesPerSec must match sample_rate * block_align.
        assert!(matches!(
            resolve_mix_format(3, 2, 48_000, 8, 48_000 * 4, 32, None),
            Err(PlatformError::Audio(_))
        ));
        // Zero block align, average byte rate, channels, or sample rate.
        assert!(matches!(
            resolve_mix_format(3, 2, 48_000, 0, 48_000 * 8, 32, None),
            Err(PlatformError::Audio(_))
        ));
        assert!(matches!(
            resolve_mix_format(3, 2, 48_000, 8, 0, 32, None),
            Err(PlatformError::Audio(_))
        ));
        assert!(matches!(
            resolve_mix_format(3, 0, 48_000, 0, 0, 32, None),
            Err(PlatformError::Audio(_))
        ));
        assert!(matches!(
            resolve_mix_format(3, 2, 0, 8, 0, 32, None),
            Err(PlatformError::Audio(_))
        ));
    }

    #[test]
    fn input_format_accepts_float32_and_pcm16_plain_or_extensible() {
        let pcm = resolve_input_format(1, 2, 48_000, 16, None).unwrap();
        assert_eq!(
            pcm,
            InputFormat {
                channels: 2,
                sample_rate: 48_000,
                encoding: SampleEncoding::I16
            }
        );
        let float = resolve_input_format(3, 1, 44_100, 32, None).unwrap();
        assert_eq!(float.encoding, SampleEncoding::F32);
        let ext_float =
            resolve_input_format(0xFFFE, 2, 48_000, 32, Some(SampleEncoding::F32)).unwrap();
        assert_eq!(ext_float.encoding, SampleEncoding::F32);
        let ext_pcm =
            resolve_input_format(0xFFFE, 2, 48_000, 16, Some(SampleEncoding::I16)).unwrap();
        assert_eq!(ext_pcm.encoding, SampleEncoding::I16);

        for (tag, bits, ext) in [
            (1, 32, None),
            (3, 16, None),
            (0xFFFE, 32, None),
            (0xFFFE, 16, Some(SampleEncoding::F32)),
            (7, 8, None),
        ] {
            let err = resolve_input_format(tag, 2, 48_000, bits, ext).unwrap_err();
            assert!(
                matches!(err, PlatformError::Unsupported(_)),
                "expected Unsupported for tag={tag} bits={bits}: {err:?}"
            );
        }
        assert!(matches!(
            resolve_input_format(1, 0, 48_000, 16, None),
            Err(PlatformError::Audio(_))
        ));
        assert!(matches!(
            resolve_input_format(1, 1, 0, 16, None),
            Err(PlatformError::Audio(_))
        ));
    }

    #[test]
    fn capture_conversion_downmixes_and_resamples_to_16k_i16() {
        let format = InputFormat {
            channels: 2,
            sample_rate: 32_000,
            encoding: SampleEncoding::F32,
        };
        // 2 stereo frames at 32 kHz -> 1 mono frame at 16 kHz.
        let mut bytes = Vec::new();
        for sample in [0.0_f32, 0.0, 1.0, 1.0] {
            bytes.extend_from_slice(&sample.to_le_bytes());
        }
        let converted = convert_packet_to_i16(&bytes, 2, format);
        assert!(!converted.is_empty());
        assert!(converted.iter().all(|sample| *sample >= 0));
    }

    #[test]
    fn wasapi_support_matches_platform() {
        assert_eq!(WasapiCapture::is_supported(), cfg!(windows));
        let capture = WasapiCapture::default();
        drop(capture);
    }

    #[cfg(not(windows))]
    #[test]
    fn non_windows_stub_reports_unsupported() {
        let mut capture = WasapiCapture::new();
        assert!(matches!(
            capture.start(),
            Err(PlatformError::Unsupported(_))
        ));
        assert!(matches!(
            capture.read_chunk(Duration::from_millis(10)),
            Err(PlatformError::Unsupported(_))
        ));
        assert!(matches!(capture.stop(), Err(PlatformError::Unsupported(_))));
    }
}
