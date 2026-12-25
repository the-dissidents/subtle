mod bitmap;
mod debug_crop;
mod gray;
mod impression;
mod line_trim;
mod roi;
mod signature;
#[cfg(test)]
mod tests;

pub use bitmap::{RawBitmapRect, prepare_bitmap_rects};
pub use debug_crop::{debug_crop_from_gray, debug_crop_from_rgb, debug_rgba_from_rgb};
pub use gray::GrayBuffer;
pub use impression::extract_impression;
pub use line_trim::detect_subtitle_line;
pub use roi::{RoiExtractor, compute_pixel_roi};
pub use signature::{
    FILL_MATCH_RECALL, GridBBox, RoiSignature, bbox_highpass_energy, compute_signature,
    count_emerged_fill_cells, compare_signatures, estimate_template_match, fill_presence_ratio,
    lines_to_grid_bbox,
};
