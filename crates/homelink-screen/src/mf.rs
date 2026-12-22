//! Small helpers shared by the Media Foundation encoder and decoder.

use std::mem::ManuallyDrop;
use std::sync::Once;

use anyhow::{Context, Result};
use windows::core::GUID;
use windows::Win32::Foundation::VARIANT_BOOL;
use windows::Win32::Media::MediaFoundation::{
    IMFMediaBuffer, IMFMediaType, IMFSample, MFCreateMediaType, MFCreateMemoryBuffer,
    MFCreateSample, MFMediaType_Video, MFStartup, MFVideoInterlace_Progressive,
    MFSTARTUP_FULL, MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE, MF_MT_INTERLACE_MODE, MF_MT_MAJOR_TYPE,
    MF_MT_PIXEL_ASPECT_RATIO, MF_MT_SUBTYPE, MF_VERSION,
};
use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};
use windows::Win32::System::Variant::{VARIANT, VT_BOOL, VT_UI4};

/// Lets a Media Foundation object move to another thread. Media Foundation
/// transforms and their event generators are free-threaded, which the Windows
/// bindings cannot express.
pub struct SendPtr<T>(pub T);
// SAFETY: only used for free-threaded Media Foundation objects (see above).
unsafe impl<T> Send for SendPtr<T> {}

/// Starts COM on the calling thread and Media Foundation for the process.
pub fn startup() -> Result<()> {
    unsafe {
        // "Already initialised" (possibly in another mode) is fine for our use.
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
    static START: Once = Once::new();
    let mut result = Ok(());
    START.call_once(|| {
        result = unsafe { MFStartup(MF_VERSION, MFSTARTUP_FULL) }
            .context("Media Foundation is not available on this Windows");
    });
    result
}

pub fn pack(high: u32, low: u32) -> u64 {
    ((high as u64) << 32) | low as u64
}

/// A video media type with the fields every encoder and decoder wants.
pub fn video_type(subtype: &GUID, width: u32, height: u32, fps: u32) -> Result<IMFMediaType> {
    unsafe {
        let t = MFCreateMediaType()?;
        t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        t.SetGUID(&MF_MT_SUBTYPE, subtype)?;
        t.SetUINT64(&MF_MT_FRAME_SIZE, pack(width, height))?;
        t.SetUINT64(&MF_MT_FRAME_RATE, pack(fps, 1))?;
        t.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack(1, 1))?;
        t.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        Ok(t)
    }
}

pub fn variant_u32(value: u32) -> VARIANT {
    let mut v = VARIANT::default();
    // SAFETY: writing the tag and the matching union member of a fresh VARIANT.
    unsafe {
        let inner = &mut *v.Anonymous.Anonymous;
        inner.vt = VT_UI4;
        inner.Anonymous.ulVal = value;
    }
    v
}

pub fn variant_bool(value: bool) -> VARIANT {
    let mut v = VARIANT::default();
    // SAFETY: as above.
    unsafe {
        let inner = &mut *v.Anonymous.Anonymous;
        inner.vt = VT_BOOL;
        inner.Anonymous.boolVal = VARIANT_BOOL(if value { -1 } else { 0 });
    }
    v
}

/// A sample holding one memory buffer of `capacity` bytes.
pub fn empty_sample(capacity: u32) -> Result<(IMFSample, IMFMediaBuffer)> {
    unsafe {
        let buffer = MFCreateMemoryBuffer(capacity)?;
        let sample = MFCreateSample()?;
        sample.AddBuffer(&buffer)?;
        Ok((sample, buffer))
    }
}

/// A sample holding a copy of `data`, stamped with a time in 100 ns units.
pub fn sample_from(data: &[u8], time: i64, duration: i64) -> Result<IMFSample> {
    unsafe {
        let (sample, buffer) = empty_sample(data.len() as u32)?;
        let mut ptr = std::ptr::null_mut();
        buffer.Lock(&mut ptr, None, None)?;
        // SAFETY: the buffer was created with room for `data.len()` bytes.
        std::ptr::copy_nonoverlapping(data.as_ptr(), ptr, data.len());
        buffer.Unlock()?;
        buffer.SetCurrentLength(data.len() as u32)?;
        sample.SetSampleTime(time)?;
        sample.SetSampleDuration(duration)?;
        Ok(sample)
    }
}

/// Copies everything in the sample into one byte vector.
pub fn sample_bytes(sample: &IMFSample) -> Result<Vec<u8>> {
    unsafe {
        let buffer = sample.ConvertToContiguousBuffer()?;
        let mut ptr = std::ptr::null_mut();
        let mut len = 0u32;
        buffer.Lock(&mut ptr, None, Some(&mut len))?;
        // SAFETY: while locked, `ptr` points at `len` valid bytes.
        let data = std::slice::from_raw_parts(ptr, len as usize).to_vec();
        buffer.Unlock()?;
        Ok(data)
    }
}

/// Takes ownership of the sample out of an output buffer and releases the rest.
pub fn take_output(
    out: &mut windows::Win32::Media::MediaFoundation::MFT_OUTPUT_DATA_BUFFER,
) -> Option<IMFSample> {
    // SAFETY: each field is taken exactly once and the struct is not used again.
    unsafe {
        ManuallyDrop::drop(&mut out.pEvents);
        ManuallyDrop::take(&mut out.pSample)
    }
}

/// Yields the type byte of each NAL unit in an Annex B H.264 stream.
pub fn nal_types(data: &[u8]) -> impl Iterator<Item = u8> + '_ {
    let mut i = 0;
    std::iter::from_fn(move || {
        while i + 3 < data.len() {
            if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
                let kind = data[i + 3] & 0x1f;
                i += 4;
                return Some(kind);
            }
            i += 1;
        }
        None
    })
}

/// True if the frame can be decoded without any earlier frame.
pub fn is_keyframe(data: &[u8]) -> bool {
    // 5 = IDR slice. Slices come last, so stop at the first one.
    nal_types(data).find(|k| (1..=5).contains(k)) == Some(5)
}

pub fn has_parameter_sets(data: &[u8]) -> bool {
    // 7 = sequence parameter set; it precedes the slices.
    nal_types(data).take_while(|k| !(1..=5).contains(k)).any(|k| k == 7)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognises_nal_units() {
        let idr = [0, 0, 0, 1, 0x67, 1, 2, 0, 0, 1, 0x68, 3, 0, 0, 1, 0x65, 9, 9];
        assert_eq!(nal_types(&idr).collect::<Vec<_>>(), vec![7, 8, 5]);
        assert!(is_keyframe(&idr) && has_parameter_sets(&idr));

        let plain = [0, 0, 0, 1, 0x41, 9, 9, 9];
        assert!(!is_keyframe(&plain) && !has_parameter_sets(&plain));

        let idr_without_sets = [0, 0, 1, 0x65, 9];
        assert!(is_keyframe(&idr_without_sets) && !has_parameter_sets(&idr_without_sets));
        assert_eq!(pack(1920, 1080), (1920u64 << 32) | 1080);
    }
}
