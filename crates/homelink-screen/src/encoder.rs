//! H.264 encoding through Media Foundation.
//!
//! Windows lists the encoders installed with the graphics drivers (NVIDIA
//! NVENC, Intel Quick Sync, AMD AMF) plus Microsoft's software encoder. They
//! are tried in that order and the first one that really produces video is
//! used, so the same program picks the right encoder on every PC.

use std::mem::ManuallyDrop;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context, Result};
use windows::core::{Interface, GUID, PWSTR};
use windows::Win32::Foundation::{E_UNEXPECTED, HMODULE, LUID};
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_UNKNOWN};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, ID3D11Multithread, D3D11_CREATE_DEVICE_BGRA_SUPPORT,
    D3D11_CREATE_DEVICE_VIDEO_SUPPORT, D3D11_SDK_VERSION,
};
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIAdapter1, IDXGIFactory4};
use windows::Win32::Media::MediaFoundation::{
    IMFDXGIDeviceManager, MFCreateDXGIDeviceManager, MFT_ENUM_ADAPTER_LUID,
    MFT_MESSAGE_SET_D3D_MANAGER,
};
use windows::Win32::Media::MediaFoundation::{
    eAVEncCommonRateControlMode_CBR, eAVEncH264VProfile_High, ICodecAPI, IMFActivate,
    IMFMediaEventGenerator, IMFShutdown, IMFTransform, MFT_CATEGORY_VIDEO_ENCODER, MFT_ENUM_FLAG,
    MFT_ENUM_FLAG_HARDWARE, MFT_ENUM_FLAG_SORTANDFILTER, MFT_ENUM_FLAG_SYNCMFT,
    MFT_FRIENDLY_NAME_Attribute, MFT_MESSAGE_COMMAND_FLUSH, MFT_MESSAGE_NOTIFY_BEGIN_STREAMING,
    MFT_MESSAGE_NOTIFY_START_OF_STREAM, MFT_OUTPUT_DATA_BUFFER, MFT_OUTPUT_STREAM_PROVIDES_SAMPLES,
    MFT_REGISTER_TYPE_INFO, MFTEnumEx, MFMediaType_Video, MFVideoFormat_H264, MFVideoFormat_NV12,
    METransformHaveOutput, METransformNeedInput, CODECAPI_AVEncCommonMeanBitRate,
    CODECAPI_AVEncCommonRateControlMode, CODECAPI_AVEncMPVDefaultBPictureCount,
    CODECAPI_AVEncMPVGOPSize, CODECAPI_AVEncVideoForceKeyFrame, CODECAPI_AVLowLatencyMode,
    MEDIA_EVENT_GENERATOR_GET_EVENT_FLAGS, MF_E_TRANSFORM_NEED_MORE_INPUT,
    MF_E_TRANSFORM_STREAM_CHANGE, MF_LOW_LATENCY, MF_MT_AVG_BITRATE, MF_MT_MPEG2_PROFILE,
    MF_MT_MPEG_SEQUENCE_HEADER, MF_TRANSFORM_ASYNC, MF_TRANSFORM_ASYNC_UNLOCK,
};
use windows::Win32::System::Com::CoTaskMemFree;

use crate::convert::nv12_len;
use crate::mf::{self, SendPtr};

pub struct EncodedFrame {
    /// Annex B H.264. Keyframes always start with the parameter sets.
    pub data: Vec<u8>,
    pub key: bool,
    /// Capture time in microseconds since the stream started.
    pub ts_us: u64,
}

#[derive(Clone, Copy, Debug)]
pub struct EncoderConfig {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub bitrate: u32,
}

impl EncoderConfig {
    /// A bitrate generous enough for sharp text; a wired LAN has room for it.
    pub fn for_screen(width: u32, height: u32, fps: u32) -> Self {
        let bits = width as f64 * height as f64 * fps as f64 * 0.2;
        let bitrate = bits.clamp(8_000_000.0, 80_000_000.0) as u32;
        Self { width, height, fps, bitrate }
    }

    /// The same, adjusted by the viewer's choice: 0 = light on the network,
    /// 1 = normal, 2 = sharpest.
    pub fn with_quality(mut self, quality: u8) -> Self {
        let factor = match quality {
            0 => 0.35,
            1 => 1.0,
            _ => 2.0,
        };
        self.bitrate = (self.bitrate as f64 * factor).clamp(3_000_000.0, 120_000_000.0) as u32;
        self
    }
}

enum Event {
    NeedInput,
    HaveOutput,
}

pub struct Encoder {
    transform: IMFTransform,
    codec: Option<ICodecAPI>,
    /// Hardware encoders announce through events when they want input or have
    /// output. `None` for the software encoder, which is called directly.
    events: Option<Receiver<Event>>,
    /// How many frames the encoder has asked for and not yet received.
    wanted: u32,
    config: EncoderConfig,
    parameter_sets: Vec<u8>,
    /// Kept alive for as long as the encoder uses the graphics device.
    _device_manager: Option<IMFDXGIDeviceManager>,
    pub name: String,
    pub hardware: bool,
    /// Whether the encoder was given a graphics device to work on.
    pub with_device: bool,
    /// Encoders that were tried before this one and why each was rejected.
    pub rejected: Vec<String>,
}

/// The encoder that worked last time in this process, tried first next time
/// so a new viewer does not wait for the failing ones again.
static LAST_GOOD: Mutex<Option<(String, bool)>> = Mutex::new(None);

/// A graphics device for the encoder, on the adapter the encoder belongs to.
fn device_manager(activate: &IMFActivate) -> Result<IMFDXGIDeviceManager> {
    unsafe {
        let luid = activate.GetUINT64(&MFT_ENUM_ADAPTER_LUID).ok();
        tracing::debug!(?luid, "graphics adapter named by the encoder");
        let adapter: Option<IDXGIAdapter1> = luid.and_then(|luid| {
            let luid = LUID { LowPart: luid as u32, HighPart: (luid >> 32) as i32 };
            let factory: IDXGIFactory4 = CreateDXGIFactory1().ok()?;
            factory.EnumAdapterByLuid(luid).ok()
        });
        let mut device: Option<ID3D11Device> = None;
        let flags = D3D11_CREATE_DEVICE_VIDEO_SUPPORT | D3D11_CREATE_DEVICE_BGRA_SUPPORT;
        match &adapter {
            Some(adapter) => D3D11CreateDevice(
                adapter, D3D_DRIVER_TYPE_UNKNOWN, HMODULE::default(), flags, None,
                D3D11_SDK_VERSION, Some(&mut device), None, None,
            ),
            None => D3D11CreateDevice(
                None::<&windows::Win32::Graphics::Dxgi::IDXGIAdapter>, D3D_DRIVER_TYPE_HARDWARE, HMODULE::default(), flags, None,
                D3D11_SDK_VERSION, Some(&mut device), None, None,
            ),
        }
        .context("cannot create a graphics device for it")?;
        let device = device.ok_or_else(|| anyhow!("no graphics device"))?;
        // The encoder uses the device from its own threads.
        if let Ok(threads) = device.cast::<ID3D11Multithread>() {
            let _ = threads.SetMultithreadProtected(true);
        }
        let mut token = 0u32;
        let mut manager: Option<IMFDXGIDeviceManager> = None;
        MFCreateDXGIDeviceManager(&mut token, &mut manager)?;
        let manager = manager.ok_or_else(|| anyhow!("no device manager"))?;
        manager.ResetDevice(&device, token)?;
        Ok(manager)
    }
}

fn friendly_name(activate: &IMFActivate) -> String {
    unsafe {
        let mut text = PWSTR::null();
        let mut len = 0u32;
        if activate.GetAllocatedString(&MFT_FRIENDLY_NAME_Attribute, &mut text, &mut len).is_err() {
            return "unknown encoder".to_string();
        }
        let name = text.to_string().unwrap_or_default();
        CoTaskMemFree(Some(text.0 as *const _));
        name
    }
}

/// Encoders that turn NV12 into H.264, best first.
fn candidates(flags: MFT_ENUM_FLAG) -> Vec<IMFActivate> {
    let input = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: MFVideoFormat_NV12 };
    let output = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: MFVideoFormat_H264 };
    unsafe {
        let mut list: *mut Option<IMFActivate> = std::ptr::null_mut();
        let mut count = 0u32;
        if MFTEnumEx(MFT_CATEGORY_VIDEO_ENCODER, flags, Some(&input), Some(&output), &mut list, &mut count)
            .is_err()
            || list.is_null()
        {
            return Vec::new();
        }
        // SAFETY: MFTEnumEx returned `count` entries; each is moved out exactly
        // once, then the array itself is freed.
        let found = (0..count as usize).filter_map(|i| list.add(i).read()).collect();
        CoTaskMemFree(Some(list as *const _));
        found
    }
}

impl Encoder {
    /// Opens the best working encoder for this PC.
    pub fn open_best(config: EncoderConfig) -> Result<Self> {
        mf::startup()?;
        // HOMELINK_ENCODER=software skips the graphics card's encoders, for
        // testing the fallback or working around a bad driver.
        let software_only = std::env::var("HOMELINK_ENCODER").is_ok_and(|v| v.eq_ignore_ascii_case("software"));
        let hardware = if software_only {
            Vec::new()
        } else {
            candidates(MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER)
        };
        let software = candidates(MFT_ENUM_FLAG_SYNCMFT | MFT_ENUM_FLAG_SORTANDFILTER);
        // Each graphics card encoder is tried two ways: fed from ordinary
        // memory, and with a graphics device of its own. Drivers differ in
        // which of the two they accept.
        let mut attempts: Vec<(&IMFActivate, String, bool, bool)> = Vec::new();
        for activate in &hardware {
            let name = friendly_name(activate);
            attempts.push((activate, name.clone(), true, false));
            attempts.push((activate, name, true, true));
        }
        for activate in &software {
            attempts.push((activate, friendly_name(activate), false, false));
        }
        // HOMELINK_ENCODER=device tries the "with a graphics device" way first.
        if std::env::var("HOMELINK_ENCODER").is_ok_and(|v| v.eq_ignore_ascii_case("device")) {
            attempts.sort_by_key(|a| !a.3);
        }
        let last_good = LAST_GOOD.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if let Some((name, with_device)) = last_good {
            // Stable: everything else keeps its order.
            attempts.sort_by_key(|a| !(a.1 == name && a.3 == with_device));
        }

        let mut problems = Vec::new();
        for (activate, name, is_hardware, with_device) in attempts {
            let how = if with_device { " (with a graphics device)" } else { "" };
            match Self::open(activate, &name, is_hardware, with_device, config).and_then(Self::proven) {
                Ok(mut encoder) => {
                    tracing::info!(encoder = %name, hardware = is_hardware, with_device, "video encoder selected");
                    *LAST_GOOD.lock().unwrap_or_else(|e| e.into_inner()) = Some((name, with_device));
                    encoder.rejected = problems;
                    return Ok(encoder);
                }
                Err(e) => {
                    tracing::warn!("encoder {name}{how} is not usable: {e:#}");
                    problems.push(format!("{name}{how}: {e:#}"));
                    // Free the failed encoder before trying the next one.
                    unsafe {
                        let _ = activate.ShutdownObject();
                    }
                }
            }
        }
        bail!("no working H.264 encoder on this PC ({})", problems.join("; "))
    }

    fn open(
        activate: &IMFActivate,
        name: &str,
        hardware: bool,
        with_device: bool,
        config: EncoderConfig,
    ) -> Result<Self> {
        unsafe {
            let transform: IMFTransform = activate.ActivateObject().context("cannot be started")?;
            let attributes = transform.GetAttributes().ok();
            let is_async = attributes
                .as_ref()
                .and_then(|a| a.GetUINT32(&MF_TRANSFORM_ASYNC).ok())
                .unwrap_or(0)
                != 0;
            if let Some(attributes) = &attributes {
                if is_async {
                    attributes.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1)?;
                }
                let _ = attributes.SetUINT32(&MF_LOW_LATENCY, 1);
            }
            let manager = if with_device {
                let manager = device_manager(activate)?;
                transform
                    .ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, manager.as_raw() as usize)
                    .context("refused the graphics device")?;
                Some(manager)
            } else {
                None
            };

            // Encoder options. Each is best effort: encoders differ in what they accept.
            let codec = transform.cast::<ICodecAPI>().ok();
            if let Some(codec) = &codec {
                let set = |key: &GUID, value| {
                    let _ = codec.SetValue(key, &value);
                };
                set(&CODECAPI_AVEncCommonRateControlMode, mf::variant_u32(eAVEncCommonRateControlMode_CBR.0 as u32));
                set(&CODECAPI_AVEncCommonMeanBitRate, mf::variant_u32(config.bitrate));
                // Nothing held back for reordering: every frame goes out at once.
                set(&CODECAPI_AVLowLatencyMode, mf::variant_bool(true));
                set(&CODECAPI_AVEncMPVDefaultBPictureCount, mf::variant_u32(0));
                // A keyframe every 10 seconds; the connection is reliable, so
                // they are only needed to recover from a rare decoder problem.
                set(&CODECAPI_AVEncMPVGOPSize, mf::variant_u32(config.fps * 10));
            }

            let output = mf::video_type(&MFVideoFormat_H264, config.width, config.height, config.fps)?;
            output.SetUINT32(&MF_MT_AVG_BITRATE, config.bitrate)?;
            output.SetUINT32(&MF_MT_MPEG2_PROFILE, eAVEncH264VProfile_High.0 as u32)?;
            transform.SetOutputType(0, &output, 0).context("refused the H.264 output format")?;
            let input = mf::video_type(&MFVideoFormat_NV12, config.width, config.height, config.fps)?;
            transform.SetInputType(0, &input, 0).context("refused NV12 input")?;

            let events = if is_async {
                let generator: IMFMediaEventGenerator = transform.cast()?;
                let (tx, rx) = mpsc::channel();
                let generator = SendPtr(generator);
                // Waits for the encoder's events so the encoding thread can use a timeout.
                std::thread::Builder::new().name("encoder-events".into()).spawn(move || {
                    let generator = generator;
                    // Ends when the transform is shut down (see Drop).
                    while let Ok(event) = generator.0.GetEvent(MEDIA_EVENT_GENERATOR_GET_EVENT_FLAGS(0)) {
                        let kind = match event.GetType() {
                            Ok(t) if t == METransformNeedInput.0 as u32 => Event::NeedInput,
                            Ok(t) if t == METransformHaveOutput.0 as u32 => Event::HaveOutput,
                            _ => continue,
                        };
                        if tx.send(kind).is_err() {
                            break;
                        }
                    }
                })?;
                Some(rx)
            } else {
                None
            };

            let _ = transform.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0);
            transform.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
            transform.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;

            let mut encoder = Self {
                transform,
                codec,
                events,
                wanted: 0,
                config,
                parameter_sets: Vec::new(),
                _device_manager: manager,
                name: name.to_string(),
                hardware,
                with_device,
                rejected: Vec::new(),
            };
            encoder.read_parameter_sets();
            Ok(encoder)
        }
    }

    /// Encodes a few grey frames to make sure video really comes out. Some
    /// drivers list an encoder that then fails on the first frame.
    fn proven(mut self) -> Result<Self> {
        let (w, h) = (self.config.width as usize, self.config.height as usize);
        let mut grey = vec![128u8; nv12_len(w, h)];
        let started = Instant::now();
        for n in 0..30u64 {
            // Vary the picture a little so the encoder has something to do.
            grey[..w].fill((n * 8) as u8);
            let frames = self.encode(&grey, n * 16_667, n == 0)?;
            if frames.iter().any(|f| f.key && mf::has_parameter_sets(&f.data)) {
                return Ok(self);
            }
            if started.elapsed() > Duration::from_secs(3) {
                break;
            }
        }
        bail!("produced no usable video")
    }

    fn read_parameter_sets(&mut self) {
        unsafe {
            let Ok(current) = self.transform.GetOutputCurrentType(0) else { return };
            let mut ptr = std::ptr::null_mut();
            let mut len = 0u32;
            if current.GetAllocatedBlob(&MF_MT_MPEG_SEQUENCE_HEADER, &mut ptr, &mut len).is_ok() && !ptr.is_null() {
                // SAFETY: the call returned `len` bytes at `ptr`, which we then free.
                self.parameter_sets = std::slice::from_raw_parts(ptr, len as usize).to_vec();
                CoTaskMemFree(Some(ptr as *const _));
            }
        }
    }

    /// Encodes one NV12 frame. Usually returns exactly one encoded frame; it
    /// can be none while the encoder warms up.
    pub fn encode(&mut self, nv12: &[u8], ts_us: u64, force_key: bool) -> Result<Vec<EncodedFrame>> {
        let mut out = Vec::new();
        if force_key {
            if let Some(codec) = &self.codec {
                unsafe {
                    let _ = codec.SetValue(&CODECAPI_AVEncVideoForceKeyFrame, &mf::variant_u32(1));
                }
            }
        }
        let duration = 10_000_000 / self.config.fps as i64;
        let sample = mf::sample_from(nv12, ts_us as i64 * 10, duration)?;

        if self.events.is_none() {
            unsafe { self.transform.ProcessInput(0, &sample, 0).context("the encoder refused a frame")? };
            while let Some(frame) = self.pull()? {
                out.push(frame);
            }
            return Ok(out);
        }

        // Hardware encoder: wait until it asks for a frame, hand it over, then
        // wait for the result of that frame.
        let deadline = Instant::now() + Duration::from_secs(2);
        while self.wanted == 0 {
            match self.next_event(deadline)? {
                Event::NeedInput => self.wanted += 1,
                Event::HaveOutput => out.extend(self.pull()?),
            }
        }
        unsafe { self.transform.ProcessInput(0, &sample, 0).context("the encoder refused a frame")? };
        self.wanted -= 1;

        let deadline = Instant::now() + Duration::from_millis(200);
        loop {
            match self.next_event(deadline) {
                Ok(Event::HaveOutput) => {
                    out.extend(self.pull()?);
                    break;
                }
                // It wants the next frame before giving this one back.
                Ok(Event::NeedInput) => {
                    self.wanted += 1;
                    if !out.is_empty() {
                        break;
                    }
                    // Give a result that is almost ready a moment to arrive.
                    if let Some(Ok(Event::HaveOutput)) =
                        self.events.as_ref().map(|e| e.recv_timeout(Duration::from_millis(4)))
                    {
                        out.extend(self.pull()?);
                    }
                    break;
                }
                Err(_) => break,
            }
        }
        Ok(out)
    }

    fn next_event(&self, deadline: Instant) -> Result<Event> {
        let events = self.events.as_ref().expect("only called for event-driven encoders");
        match events.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            Ok(event) => Ok(event),
            Err(RecvTimeoutError::Timeout) => bail!("the encoder stopped responding"),
            Err(RecvTimeoutError::Disconnected) => bail!("the encoder shut down"),
        }
    }

    /// Takes one encoded frame out of the encoder, if it has one.
    fn pull(&mut self) -> Result<Option<EncodedFrame>> {
        unsafe {
            let mut format_changed = false;
            for _ in 0..2 {
                let info = self.transform.GetOutputStreamInfo(0)?;
                let provides = info.dwFlags & MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32 != 0;
                let ours = if provides {
                    None
                } else {
                    let room = info.cbSize.max(self.config.width * self.config.height);
                    Some(mf::empty_sample(room)?.0)
                };
                let mut buffer = MFT_OUTPUT_DATA_BUFFER {
                    dwStreamID: 0,
                    pSample: ManuallyDrop::new(ours),
                    dwStatus: 0,
                    pEvents: ManuallyDrop::new(None),
                };
                let mut status = 0u32;
                let result = self.transform.ProcessOutput(0, std::slice::from_mut(&mut buffer), &mut status);
                let sample = mf::take_output(&mut buffer);
                match result {
                    Ok(()) => {
                        let sample = sample.ok_or_else(|| anyhow!("the encoder returned no data"))?;
                        let mut data = mf::sample_bytes(&sample)?;
                        if data.is_empty() {
                            return Ok(None);
                        }
                        let key = mf::is_keyframe(&data);
                        if key && !mf::has_parameter_sets(&data) {
                            if self.parameter_sets.is_empty() {
                                self.read_parameter_sets();
                            }
                            // The decoder needs these before the first picture.
                            let mut with_sets = self.parameter_sets.clone();
                            with_sets.extend_from_slice(&data);
                            data = with_sets;
                        }
                        let ts_us = (sample.GetSampleTime().unwrap_or(0) / 10).max(0) as u64;
                        return Ok(Some(EncodedFrame { data, key, ts_us }));
                    }
                    Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(None),
                    Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                        // The encoder refined its output format; accept it and retry.
                        let refined = self.transform.GetOutputAvailableType(0, 0)?;
                        self.transform.SetOutputType(0, &refined, 0)?;
                        self.read_parameter_sets();
                        format_changed = true;
                    }
                    // After a format change some event-driven encoders hand the
                    // frame over at once and others announce it again first.
                    // The second kind answers "unexpected" here; the frame
                    // then comes with the next announcement.
                    Err(e) if format_changed && self.events.is_some() && e.code() == E_UNEXPECTED => {
                        return Ok(None);
                    }
                    Err(e) => bail!("taking the encoded frame failed: {e}"),
                }
            }
            Ok(None)
        }
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        // Shutting the transform down also ends the event thread's wait.
        unsafe {
            if let Ok(shutdown) = self.transform.cast::<IMFShutdown>() {
                let _ = shutdown.Shutdown();
            }
        }
    }
}
