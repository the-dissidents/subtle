#[derive(Copy, Clone, Debug)]
pub struct DetectedTextBox {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    #[allow(dead_code)]
    pub score: f32,
}

#[derive(Copy, Clone, Debug, Default)]
pub struct OcrLineBox {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

#[derive(Clone, Debug)]
pub struct OcrTextBlock {
    pub text: String,
    pub confidence: f32,
    pub bbox: OcrLineBox,
}

#[derive(Clone, Debug, Default)]
pub struct OcrFrameOutput {
    pub text: String,
    pub confidence: f32,
    pub blocks: Vec<OcrTextBlock>,
}
