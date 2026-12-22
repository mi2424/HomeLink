//! H.264 decoding through Media Foundation's built-in decoder, which every
//! Windows 10 and 11 has. Output is RGBA, ready to draw.

use std::mem::ManuallyDrop;

use anyhow::{anyhow, bail, Context, Result};
use windows::core::Interface;
use windows::Win32::Media::MediaFoundation::{
    IMF2DBuffer, IMFTransform, MFT_MESSAGE_NOTIFY_BEGIN_STREAMING,
    MFT_MESSAGE_NOTIFY_START_OF_STREAM, MFT_OUTPUT_DATA_BUFFER, MFT_OUTPUT_STREAM_PROVIDES_SAMPLES,
    MFVideoFormat_H264, MFVideoFormat_NV12, CLSID_MSH264DecoderMFT, CODECAPI_AVLowLatencyMode,
    MF_E_TRANSFORM_NEED_MORE_INPUT, MF_E_TRANSFORM_STREAM_CHANGE, MF_MT_FRAME_SIZE, MF_MT_SUBTYPE,
};
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};

use crate::convert::nv12_to_rgba;
use crate::mf;

pub struct Decoder {
    transform: IMFTransform,
    width: usize,
    height: usize,
    /// Height of the decoder's own picture, which is rounded up to a multiple
    /// of 16 (1080 becomes 1088). The chroma plane starts after that many rows.
    coded_height: usize,
}

impl Decoder {
    /// `width` and `height` are the size of the picture the sender announced.
    pub fn new(width: u32, height: u32) -> Result<Self> {
        mf::startup()?;
        unsafe {
            let transform: IMFTransform =
                CoCreateInstance(&CLSID_MSH264DecoderMFT, None, CLSCTX_INPROC_SERVER)
                    .context("Windows has no H.264 decoder (is the Media Feature Pack installed?)")?;
            if let Ok(attributes) = transform.GetAttributes() {
                // Without this the decoder holds frames back to reorder them.
                let _ = attributes.SetUINT32(&CODECAPI_AVLowLatencyMode, 1);
            }
            let input = mf::video_type(&MFVideoFormat_H264, width, height, 60)?;
            transform.SetInputType(0, &input, 0).context("the decoder refused H.264 input")?;
            let mut decoder = Self {
                transform,
                width: width as usize,
                height: height as usize,
                coded_height: height as usize,
            };
            decoder.choose_output()?;
            decoder.transform.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
            decoder.transform.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
            Ok(decoder)
        }
    }

    /// Picks NV12 from the formats the decoder offers and notes its picture size.
    fn choose_output(&mut self) -> Result<()> {
        unsafe {
            for index in 0.. {
                let Ok(candidate) = self.transform.GetOutputAvailableType(0, index) else { break };
                if candidate.GetGUID(&MF_MT_SUBTYPE)? != MFVideoFormat_NV12 {
                    continue;
                }
                self.transform.SetOutputType(0, &candidate, 0)?;
                if let Ok(size) = candidate.GetUINT64(&MF_MT_FRAME_SIZE) {
                    self.coded_height = (size & 0xffff_ffff) as usize;
                }
                return Ok(());
            }
            bail!("the decoder offers no NV12 output")
        }
    }

    /// Decodes one frame. `rgba` is resized to `width * height * 4` and filled
    /// when a picture comes out. Returns whether it did.
    pub fn decode(&mut self, data: &[u8], ts_us: u64, rgba: &mut Vec<u8>) -> Result<bool> {
        let sample = mf::sample_from(data, ts_us as i64 * 10, 166_667)?;
        unsafe { self.transform.ProcessInput(0, &sample, 0).context("the decoder refused a frame")? };
        let mut produced = false;
        // One input normally gives one picture; drain in case it gives more.
        while self.pull(rgba)? {
            produced = true;
        }
        Ok(produced)
    }

    fn pull(&mut self, rgba: &mut Vec<u8>) -> Result<bool> {
        unsafe {
            for _ in 0..3 {
                let info = self.transform.GetOutputStreamInfo(0)?;
                let provides = info.dwFlags & MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32 != 0;
                let ours = if provides { None } else { Some(mf::empty_sample(info.cbSize)?.0) };
                let mut buffer = MFT_OUTPUT_DATA_BUFFER {
                    dwStreamID: 0,
                    pSample: ManuallyDrop::new(ours),
                    dwStatus: 0,
                    pEvents: ManuallyDrop::new(None),
                };
                let mut status = 0u32;
                let result =
                    self.transform.ProcessOutput(0, std::slice::from_mut(&mut buffer), &mut status);
                let sample = mf::take_output(&mut buffer);
                match result {
                    Ok(()) => {
                        let sample = sample.ok_or_else(|| anyhow!("the decoder returned no picture"))?;
                        self.to_rgba(&sample, rgba)?;
                        return Ok(true);
                    }
                    Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(false),
                    // Sent once the decoder has read the real picture size from the stream.
                    Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => self.choose_output()?,
                    Err(e) => bail!("decoding failed: {e}"),
                }
            }
            Ok(false)
        }
    }

    fn to_rgba(&self, sample: &windows::Win32::Media::MediaFoundation::IMFSample, rgba: &mut Vec<u8>) -> Result<()> {
        let (w, h) = (self.width, self.height);
        rgba.resize(w * h * 4, 255);
        unsafe {
            let buffer = sample.ConvertToContiguousBuffer()?;
            // The 2D interface reports the true row length; rows can be padded.
            if let Ok(buffer2d) = buffer.cast::<IMF2DBuffer>() {
                let mut scan0 = std::ptr::null_mut();
                let mut pitch = 0i32;
                buffer2d.Lock2D(&mut scan0, &mut pitch)?;
                let stride = pitch as usize;
                if pitch <= 0 || stride < w {
                    buffer2d.Unlock2D()?;
                    bail!("unexpected picture layout from the decoder");
                }
                // SAFETY: an NV12 picture is `coded_height` rows of luma followed
                // by half as many rows of chroma, each `stride` bytes long.
                let y = std::slice::from_raw_parts(scan0, stride * self.coded_height);
                let uv = std::slice::from_raw_parts(
                    scan0.add(stride * self.coded_height),
                    stride * (self.coded_height / 2),
                );
                nv12_to_rgba(y, uv, stride, w, h, rgba);
                buffer2d.Unlock2D()?;
            } else {
                let mut ptr = std::ptr::null_mut();
                let mut len = 0u32;
                buffer.Lock(&mut ptr, None, Some(&mut len))?;
                let data = std::slice::from_raw_parts(ptr, len as usize);
                let stride = w;
                let needed = stride * self.coded_height * 3 / 2;
                if data.len() < needed {
                    buffer.Unlock()?;
                    bail!("the decoder returned a short picture");
                }
                let (y, uv) = data.split_at(stride * self.coded_height);
                nv12_to_rgba(y, uv, stride, w, h, rgba);
                buffer.Unlock()?;
            }
        }
        Ok(())
    }
}
