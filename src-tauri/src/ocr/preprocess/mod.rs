mod bitmap;
mod gray;
mod line_trim;
mod roi;
mod signature;
#[cfg(test)]
mod tests;

pub use bitmap::{RawBitmapRect, prepare_bitmap_rects};
pub use gray::GrayBuffer;
pub use line_trim::trim_anchor_line_horizontal_span;
pub use roi::{RoiExtractor, compute_pixel_roi};
pub use signature::{
    GridBBox, RoiSignature, bbox_highpass_energy, check_active_subtitle_presence,
    compute_signature, count_emerged_glyph_cells, diff_signatures, estimate_template_fade,
    glyph_presence_ratio, lines_to_grid_bbox,
};
