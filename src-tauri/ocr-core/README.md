# subtle-ocr-core

In-repo fork of [`rapidocr-core`](https://github.com/White-NX/rapidocr-rs) 0.3.1,
stripped down for subtle's OCR use case.

Upstream source is Apache-2.0 licensed; see `LICENSE`.

Changes from upstream:

- Only the PP-OCRv6 small detection/recognition models and dictionary are supported.
- No text-line orientation classifier, TOML config loading, Tokio wrapper, or
  rich alignment/selection geometry.
- ONNX Runtime sessions are configured directly with CoreML (macOS arm64),
  DirectML (Windows), and CPU fallback.
- Detection, perspective cropping, and batched recognition are exposed as small
  independent primitives; the application owns OCR orchestration and all
  heuristics.
