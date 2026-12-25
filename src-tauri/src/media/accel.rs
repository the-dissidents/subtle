#![allow(clippy::cast_ptr_alignment)]

extern crate ffmpeg_next as ffmpeg;
use ffmpeg::{Frame, codec::Context};
use ffmpeg_sys_next::{
    AV_CODEC_HW_CONFIG_METHOD_HW_DEVICE_CTX, AV_HWFRAME_MAP_READ, AVBufferRef, AVCodecContext,
    AVHWDeviceType, AVHWFramesContext, AVPixelFormat, av_buffer_ref, av_buffer_unref,
    av_frame_copy_props, av_hwframe_map,
    av_frame_is_writable, av_frame_ref, av_frame_unref, av_hwdevice_ctx_create,
    av_hwdevice_find_type_by_name, av_hwdevice_get_type_name, av_hwdevice_iterate_types,
    av_hwframe_transfer_data, av_pix_fmt_desc_get, avcodec_default_get_format,
    avcodec_get_hw_config, AV_PIX_FMT_FLAG_HWACCEL,
};
use std::{
    ffi::{CStr, CString},
    ptr::{null, null_mut},
};

use crate::media::internal::MediaError;

pub struct HardwareDecoder {
    device_ctx: *mut AVBufferRef,
    name: String,
}

/// Format negotiation callback without any heap-allocated `AVCodecContext::opaque` state:
/// delegates to `FFmpeg`'s `avcodec_default_get_format`, which automatically selects the attached
/// `hw_device_ctx` pixel format when supported by the GPU and gracefully falls back to software
/// decoding when the stream profile (e.g. 10-bit H.264 `Hi10P` or 4:4:4) is unsupported in hardware.
unsafe extern "C" fn get_format_callback(
    cxt: *mut AVCodecContext,
    fmt: *const AVPixelFormat,
) -> AVPixelFormat {
    unsafe {
        let chosen = avcodec_default_get_format(cxt, fmt);
        if chosen == AVPixelFormat::AV_PIX_FMT_NONE {
            log::warn!("HardwareDecoder: no usable hardware or software pixel format found");
        } else {
            let desc = av_pix_fmt_desc_get(chosen);
            let is_hw = !desc.is_null() && ((*desc).flags & (AV_PIX_FMT_FLAG_HWACCEL as u64)) != 0;
            if is_hw {
                log::debug!("HardwareDecoder: negotiated hardware format {chosen:?}");
            } else {
                log::info!(
                    "HardwareDecoder: stream profile unsupported by GPU decoder; falling back to software format {chosen:?}"
                );
            }
        }
        chosen
    }
}

impl HardwareDecoder {
    pub fn available_types() -> Vec<String> {
        let mut result = Vec::<String>::new();
        unsafe {
            let mut hwtype = AVHWDeviceType::AV_HWDEVICE_TYPE_NONE;
            loop {
                hwtype = av_hwdevice_iterate_types(hwtype);
                if hwtype == AVHWDeviceType::AV_HWDEVICE_TYPE_NONE {
                    break;
                }
                let ptr = av_hwdevice_get_type_name(hwtype);
                if !ptr.is_null()
                    && let Ok(s) = CStr::from_ptr(ptr).to_str()
                {
                    result.push(s.to_owned());
                }
            }
        }
        result
    }

    pub fn create(name: &str, cxt: &mut Context) -> Result<HardwareDecoder, MediaError> {
        let c_name = CString::new(name)
            .map_err(|_| MediaError::InternalError(format!("invalid hwdevice name: {name}")))?;

        unsafe {
            let hwtype = av_hwdevice_find_type_by_name(c_name.as_ptr());
            if hwtype == AVHWDeviceType::AV_HWDEVICE_TYPE_NONE {
                return Err(MediaError::InternalError(format!(
                    "device not supported: {name}"
                )));
            }
            let canonical_name = CStr::from_ptr(av_hwdevice_get_type_name(hwtype))
                .to_string_lossy()
                .into_owned();

            let codec = cxt
                .codec()
                .ok_or_else(|| MediaError::InternalError("no codec found".to_owned()))?;

            let mut supports_device = false;
            let mut index = 0;
            loop {
                let config = avcodec_get_hw_config(codec.as_ptr(), index);
                if config.is_null() {
                    break;
                }
                if ((*config).methods & (AV_CODEC_HW_CONFIG_METHOD_HW_DEVICE_CTX as i32)) != 0
                    && (*config).device_type == hwtype
                {
                    supports_device = true;
                    break;
                }
                index += 1;
            }
            if !supports_device {
                return Err(MediaError::InternalError(format!(
                    "device {} not supported by decoder {}",
                    canonical_name,
                    codec.name()
                )));
            }

            let mut device_ctx: *mut AVBufferRef = null_mut();
            let err = av_hwdevice_ctx_create(&raw mut device_ctx, hwtype, null(), null_mut(), 0);
            if err < 0 || device_ctx.is_null() {
                return Err(MediaError::InternalError(format!(
                    "failed to create hardware device {canonical_name} (err={err})"
                )));
            }

            let hw_ref = av_buffer_ref(device_ctx);
            if hw_ref.is_null() {
                av_buffer_unref(&raw mut device_ctx);
                return Err(MediaError::InternalError(
                    "failed to reference hardware device context".to_owned(),
                ));
            }

            let cxt_ptr = cxt.as_mut_ptr();
            if !(*cxt_ptr).hw_device_ctx.is_null() {
                av_buffer_unref(&raw mut (*cxt_ptr).hw_device_ctx);
            }
            (*cxt_ptr).hw_device_ctx = hw_ref;
            (*cxt_ptr).get_format = Some(get_format_callback);

            Ok(HardwareDecoder {
                device_ctx,
                name: canonical_name,
            })
        }
    }

    /// Returns `true` when `frame` is backed by a GPU hardware surface (`hw_frames_ctx != NULL`).
    /// Returns `false` if `FFmpeg` transparently fell back to software decoding for this stream.
    #[inline]
    pub fn is_hw_frame(frame: &Frame) -> bool {
        unsafe {
            let ptr = frame.as_ptr();
            !ptr.is_null() && !(*ptr).hw_frames_ctx.is_null()
        }
    }

    /// Transfers a GPU-decoded hardware frame into CPU memory (`dst`), preserving all frame
    /// metadata (`pts`, `pkt_pos`, BT.709 `colorspace`, `color_range`, `sample_aspect_ratio`)
    /// and safely reusing `dst`'s existing allocation across frames when dimensions & format match.
    pub fn transfer_frame(src: &Frame, dst: &mut Frame) -> Result<(), ffmpeg::Error> {
        unsafe {
            let src_ptr = src.as_ptr();
            let dst_ptr = dst.as_mut_ptr();
            if src_ptr.is_null() || dst_ptr.is_null() {
                return Err(ffmpeg::Error::InvalidData);
            }

            // Graceful pass-through if FFmpeg fell back to software decoding mid-stream
            if (*src_ptr).hw_frames_ctx.is_null() {
                av_frame_unref(dst_ptr);
                let ref_err = av_frame_ref(dst_ptr, src_ptr);
                if ref_err < 0 {
                    return Err(ffmpeg::Error::from(ref_err));
                }
                return Ok(());
            }

            // When `dst` is reused across frames, verify its existing buffer still matches
            // the incoming hardware surface's software pixel format, dimensions, and writability.
            if !(*dst_ptr).buf[0].is_null() {
                let frames_ctx = (*(*src_ptr).hw_frames_ctx)
                    .data
                    .cast::<AVHWFramesContext>();
                let expected_sw_fmt = if frames_ctx.is_null() {
                    AVPixelFormat::AV_PIX_FMT_NONE
                } else {
                    (*frames_ctx).sw_format
                };
                let reusable = (*dst_ptr).hw_frames_ctx.is_null()
                    && (*dst_ptr).width == (*src_ptr).width
                    && (*dst_ptr).height == (*src_ptr).height
                    && (expected_sw_fmt == AVPixelFormat::AV_PIX_FMT_NONE
                        || (*dst_ptr).format == expected_sw_fmt as i32)
                    && av_frame_is_writable(dst_ptr) != 0;

                if !reusable {
                    av_frame_unref(dst_ptr);
                }
            }

            let err = av_hwframe_transfer_data(dst_ptr, src_ptr, 0);
            if err < 0 {
                return Err(ffmpeg::Error::from(err));
            }

            // Copy PTS, packet byte position, BT.709/BT.2020 colorspace, color_range & SAR
            let prop_err = av_frame_copy_props(dst_ptr, src_ptr);
            if prop_err < 0 {
                return Err(ffmpeg::Error::from(prop_err));
            }

            Ok(())
        }
    }

    /// Maps a GPU-decoded frame to CPU-accessible planes without copying pixel data when the
    /// backend supports zero-copy mapping (e.g. `VideoToolbox` on unified memory). The mapped frame
    /// holds its own reference to the source buffer and unlocks it when dropped.
    pub fn map_frame(src: &Frame, dst: &mut Frame) -> Result<(), ffmpeg::Error> {
        unsafe {
            let src_ptr = src.as_ptr();
            let dst_ptr = dst.as_mut_ptr();
            if src_ptr.is_null() || dst_ptr.is_null() {
                return Err(ffmpeg::Error::InvalidData);
            }
            av_frame_unref(dst_ptr);
            let err = av_hwframe_map(
                dst_ptr,
                src_ptr,
                AV_HWFRAME_MAP_READ as i32,
            );
            if err < 0 {
                return Err(ffmpeg::Error::from(err));
            }
            Ok(())
        }
    }

    pub fn name(&self) -> String {
        self.name.clone()
    }
}

// `AVBufferRef` is atomically reference-counted in FFmpeg: `AVCodecContext::hw_device_ctx` and
// any derived `hw_frames_ctx` / in-flight `AVFrame`s hold their own `av_buffer_ref` references,
// so releasing `HardwareDecoder`'s own reference on drop is safe regardless of drop order.
impl Drop for HardwareDecoder {
    fn drop(&mut self) {
        unsafe {
            if !self.device_ctx.is_null() {
                av_buffer_unref(&raw mut self.device_ctx);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn software_frame_detection_and_passthrough_preserve_metadata_and_pixels() {
        let mut src = ffmpeg::frame::Video::new(ffmpeg::format::Pixel::YUV420P, 64, 32);
        src.set_pts(Some(12345));
        src.data_mut(0)[0] = 210;

        assert!(!HardwareDecoder::is_hw_frame(&src));

        let mut dst = ffmpeg::frame::Video::empty();
        HardwareDecoder::transfer_frame(&src, &mut dst).expect("software fallback transfer failed");

        assert_eq!(dst.pts(), Some(12345));
        assert_eq!(dst.width(), 64);
        assert_eq!(dst.height(), 32);
        assert_eq!(dst.data(0)[0], 210);
    }

    #[test]
    fn available_hw_types_returns_valid_non_empty_names() {
        let types = HardwareDecoder::available_types();
        assert!(types.iter().all(|t| !t.is_empty()));
    }
}
