mod bitmap;
mod gray;
mod line_trim;
mod roi;
mod signature;
#[cfg(test)]
mod tests;

pub use bitmap::{RawBitmapRect, prepare_bitmap_rects};
pub use gray::GrayBuffer;
pub use line_trim::detect_subtitle_line;
pub use roi::{RoiExtractor, compute_pixel_roi};
pub use signature::{
    GLYPH_MATCH_RECALL, GridBBox, RoiSignature, bbox_highpass_energy, compute_signature,
    count_emerged_glyph_cells, compare_signatures, estimate_template_match, glyph_presence_ratio,
    lines_to_grid_bbox,
};
