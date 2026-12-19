use std::borrow::Cow;

use anyhow::{Result, bail};
use image::{ImageBuffer, Rgb, RgbImage, imageops};
use imageproc::geometric_transformations::{Interpolation, Projection, warp_into};
use ndarray::Array4;

use crate::geometry::Quad;

pub(crate) fn resize_image_within_bounds(
    img: &RgbImage,
    min_side_len: u32,
    max_side_len: u32,
) -> Result<(Cow<'_, RgbImage>, f32, f32)> {
    let (original_w, original_h) = img.dimensions();
    if original_w == 0 || original_h == 0 {
        bail!("image must have non-zero dimensions");
    }

    let mut current = Cow::Borrowed(img);

    if original_w.max(original_h) > max_side_len {
        let ratio = max_side_len as f32 / original_w.max(original_h) as f32;
        let w = ((original_w as f32 * ratio).round() as u32).max(1);
        let h = ((original_h as f32 * ratio).round() as u32).max(1);
        current = Cow::Owned(imageops::resize(
            current.as_ref(),
            w,
            h,
            imageops::FilterType::Triangle,
        ));
    }

    let (w, h) = current.dimensions();
    if w.min(h) < min_side_len {
        let ratio = min_side_len as f32 / w.min(h) as f32;
        let new_w = ((w as f32 * ratio).round() as u32).max(1);
        let new_h = ((h as f32 * ratio).round() as u32).max(1);
        current = Cow::Owned(imageops::resize(
            current.as_ref(),
            new_w,
            new_h,
            imageops::FilterType::Triangle,
        ));
    }

    let (new_w, new_h) = current.dimensions();
    Ok((
        current,
        original_w as f32 / new_w as f32,
        original_h as f32 / new_h as f32,
    ))
}

pub(crate) fn apply_vertical_padding(
    img: &RgbImage,
    _width_height_ratio: f32,
    min_height: u32,
) -> (Cow<'_, RgbImage>, u32) {
    let (w, h) = img.dimensions();
    // Only pad genuinely short images up to `min_height`. Wide, thin subtitle strips are common
    // here, and padding them vertically to force a width/height ratio shrinks the glyphs and
    // produces detector boxes spanning the whole strip.
    if h >= min_height {
        return (Cow::Borrowed(img), 0);
    }

    let padding_h = (min_height - h) / 2;
    let padded_h = h.saturating_add(padding_h.saturating_mul(2));
    let mut out = ImageBuffer::from_pixel(w, padded_h, Rgb([0, 0, 0]));
    imageops::replace(&mut out, img, 0, i64::from(padding_h));
    (Cow::Owned(out), padding_h)
}

pub(crate) struct DetInput {
    pub(crate) image: RgbImage,
    pub(crate) content_size: (u32, u32),
    pub(crate) pad_offset: (u32, u32),
}

/// Prepares a detector input whose dimensions are multiples of 32 without distorting the aspect
/// ratio: resize proportionally (if still over the side limit) and pad the remaining rows/columns
/// by replicating border pixels. Independent size rounding of very short crops badly distorts
/// aspect ratio and makes the detector unreliable.
pub(crate) fn prepare_det_input(img: &RgbImage, limit_side_len: u32) -> DetInput {
    let (original_w, original_h) = img.dimensions();
    let ratio = if original_w.max(original_h) > limit_side_len {
        limit_side_len as f32 / original_w.max(original_h) as f32
    } else {
        1.0
    };
    let content_w = ((original_w as f32 * ratio).round() as u32).max(1);
    let content_h = ((original_h as f32 * ratio).round() as u32).max(1);
    let content = if content_w == original_w && content_h == original_h {
        Cow::Borrowed(img)
    } else {
        Cow::Owned(imageops::resize(
            img,
            content_w,
            content_h,
            imageops::FilterType::Triangle,
        ))
    };

    let padded_w = content_w.div_ceil(32).saturating_mul(32).max(32);
    let padded_h = content_h.div_ceil(32).saturating_mul(32).max(32);
    let pad_left = (padded_w - content_w) / 2;
    let pad_top = (padded_h - content_h) / 2;
    if padded_w == content_w && padded_h == content_h {
        return DetInput {
            image: content.into_owned(),
            content_size: (content_w, content_h),
            pad_offset: (0, 0),
        };
    }

    let mut out = RgbImage::new(padded_w, padded_h);
    let max_x = content_w.saturating_sub(1);
    let max_y = content_h.saturating_sub(1);
    for y in 0..padded_h {
        let sy = y.saturating_sub(pad_top).min(max_y);
        for x in 0..padded_w {
            let sx = x.saturating_sub(pad_left).min(max_x);
            out.put_pixel(x, y, *content.get_pixel(sx, sy));
        }
    }
    DetInput {
        image: out,
        content_size: (content_w, content_h),
        pad_offset: (pad_left, pad_top),
    }
}

pub(crate) fn rgb_to_nchw(img: &RgbImage, mean: [f32; 3], std: [f32; 3]) -> Array4<f32> {
    let (w, h) = img.dimensions();
    let mut array = Array4::<f32>::zeros((1, 3, h as usize, w as usize));
    for (x, y, pixel) in img.enumerate_pixels() {
        for c in 0..3 {
            array[[0, c, y as usize, x as usize]] =
                (f32::from(pixel[c]) / 255.0 - mean[c]) / std[c];
        }
    }
    array
}

pub(crate) fn crop_perspective(img: &RgbImage, bbox: &Quad) -> Result<RgbImage> {
    const REPLICATE_PAD: u32 = 2;
    let mut bbox = bbox.ordered();
    if is_near_image_edge(&bbox, img.width(), img.height(), REPLICATE_PAD) {
        let padded = replicate_border(img, REPLICATE_PAD);
        for point in &mut bbox.points {
            point[0] += REPLICATE_PAD as f32;
            point[1] += REPLICATE_PAD as f32;
        }
        return crop_perspective_ordered(&padded, &bbox);
    }
    crop_perspective_ordered(img, &bbox)
}

fn crop_perspective_ordered(img: &RgbImage, bbox: &Quad) -> Result<RgbImage> {
    let crop_w = bbox.crop_width();
    let crop_h = bbox.crop_height();
    if crop_w == 0 || crop_h == 0 {
        bail!("invalid perspective crop size");
    }

    let from = [
        (bbox.points[0][0], bbox.points[0][1]),
        (bbox.points[1][0], bbox.points[1][1]),
        (bbox.points[2][0], bbox.points[2][1]),
        (bbox.points[3][0], bbox.points[3][1]),
    ];
    let to = [
        (0.0, 0.0),
        (crop_w as f32, 0.0),
        (crop_w as f32, crop_h as f32),
        (0.0, crop_h as f32),
    ];

    let Some(projection) = Projection::from_control_points(from, to) else {
        let (x0, y0, x1, y1) = bbox.axis_aligned_bounds();
        let x0 = x0.min(img.width().saturating_sub(1));
        let y0 = y0.min(img.height().saturating_sub(1));
        let x1 = x1.min(img.width());
        let y1 = y1.min(img.height());
        if x1 <= x0 || y1 <= y0 {
            bail!("invalid crop bounds");
        }
        return Ok(imageops::crop_imm(img, x0, y0, x1 - x0, y1 - y0).to_image());
    };

    let mut out = ImageBuffer::from_pixel(crop_w, crop_h, Rgb([0, 0, 0]));
    warp_into(
        img,
        &projection,
        Interpolation::Bicubic,
        Rgb([0, 0, 0]),
        &mut out,
    );

    #[allow(clippy::float_cmp)]
    let tall_crop = out.height() as f32 / out.width().max(1) as f32 >= 1.5;
    if tall_crop {
        Ok(imageops::rotate270(&out))
    } else {
        Ok(out)
    }
}

fn is_near_image_edge(bbox: &Quad, width: u32, height: u32, pad: u32) -> bool {
    let max_x = width.saturating_sub(1) as f32;
    let max_y = height.saturating_sub(1) as f32;
    let pad = pad as f32;
    bbox.points.iter().any(|point| {
        point[0] < pad || point[1] < pad || point[0] > max_x - pad || point[1] > max_y - pad
    })
}

fn replicate_border(img: &RgbImage, pad: u32) -> RgbImage {
    let (width, height) = img.dimensions();
    let mut out = RgbImage::new(width + pad * 2, height + pad * 2);
    for y in 0..out.height() {
        for x in 0..out.width() {
            let src_x = x.saturating_sub(pad).min(width.saturating_sub(1));
            let src_y = y.saturating_sub(pad).min(height.saturating_sub(1));
            out.put_pixel(x, y, *img.get_pixel(src_x, src_y));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resize_preserves_aspect_and_det_padding_preserves_it_too() {
        let img = RgbImage::new(1000, 500);
        let (resized, ratio_w, ratio_h) = resize_image_within_bounds(&img, 48, 600).unwrap();
        assert_eq!(resized.dimensions(), (600, 300));
        assert!((ratio_w - 1000.0 / resized.width() as f32).abs() < 1e-4);
        assert!((ratio_h - 500.0 / resized.height() as f32).abs() < 1e-4);

        let input = prepare_det_input(&resized, 600);
        assert_eq!(input.image.width() % 32, 0);
        assert_eq!(input.image.height() % 32, 0);
        assert_eq!(input.image.dimensions(), (608, 320));
        assert_eq!(input.content_size, (600, 300));
        assert_eq!(input.pad_offset, (4, 10));
    }
}
