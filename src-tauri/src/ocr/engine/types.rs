#[derive(Clone, Debug)]
pub struct OcrLineMetric {
    pub text: String,
    pub x: f32,
    pub y: f32,
    #[allow(dead_code)]
    pub width: f32,
    pub height: f32,
    #[allow(dead_code)]
    pub word_count: usize,
}

#[derive(Copy, Clone, Debug)]
pub struct DetectedTextBox {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    #[allow(dead_code)]
    pub score: f32,
}

#[derive(Clone, Debug, Default)]
pub struct OcrFrameOutput {
    pub text: String,
    pub confidence: f32,
    pub lines: Vec<OcrLineMetric>,
}
