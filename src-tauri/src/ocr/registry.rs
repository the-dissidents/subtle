use std::collections::HashMap;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use std::time::Duration;

#[derive(Clone, Debug)]
pub(crate) struct OcrDebugCrop {
    pub(crate) time: f64,
    pub(crate) anchor_idx: usize,
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) source_width: u32,
    pub(crate) source_height: u32,
    pub(crate) rgba: Vec<u8>,
}

#[derive(Clone, Debug)]
pub(crate) struct OcrDebugRecognizedLine {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) source_width: u32,
    pub(crate) source_height: u32,
    pub(crate) rgba: Vec<u8>,
    pub(crate) text: String,
    pub(crate) confidence: f32,
    pub(crate) detection_confidence: f32,
}

#[derive(Clone, Debug)]
pub(crate) struct OcrDebugRecognizerCrops {
    pub(crate) time: f64,
    pub(crate) anchor_idx: usize,
    pub(crate) lines: Vec<OcrDebugRecognizedLine>,
}

/// Shared control and debug state for one running OCR task.
pub(crate) struct OcrTaskState {
    cancel: AtomicBool,
    paused: AtomicBool,
    debug_crop: Mutex<Option<OcrDebugCrop>>,
    debug_recognizer: Mutex<Option<OcrDebugRecognizerCrops>>,
}

impl OcrTaskState {
    pub(crate) fn new() -> Self {
        Self {
            cancel: AtomicBool::new(false),
            paused: AtomicBool::new(false),
            debug_crop: Mutex::new(None),
            debug_recognizer: Mutex::new(None),
        }
    }

    pub(crate) fn is_cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }

    pub(crate) fn cancel_flag(&self) -> &AtomicBool {
        &self.cancel
    }

    /// Blocks while paused; returns `false` if the task was cancelled while waiting.
    pub(crate) fn wait_if_paused(&self) -> bool {
        if self.is_cancelled() {
            return false;
        }
        while self.paused.load(Ordering::Relaxed) {
            if self.is_cancelled() {
                return false;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        !self.is_cancelled()
    }

    pub(crate) fn set_debug_crop(&self, crop: OcrDebugCrop) {
        if let Ok(mut slot) = self.debug_crop.lock() {
            *slot = Some(crop);
        }
    }

    pub(crate) fn set_debug_recognizer_crops(&self, crops: OcrDebugRecognizerCrops) {
        if let Ok(mut slot) = self.debug_recognizer.lock() {
            *slot = Some(crops);
        }
    }
}

/// Thread-safe registry of running OCR tasks supporting cancellation, pausing, debug crop polling,
/// and RAII cleanup.
#[derive(Default)]
pub struct OcrTaskRegistry {
    tasks: HashMap<u32, Arc<OcrTaskState>>,
}

impl OcrTaskRegistry {
    pub fn new() -> Self {
        Self {
            tasks: HashMap::new(),
        }
    }

    #[cfg(not(all(target_os = "macos", target_arch = "x86_64")))]
    pub(super) fn register(&mut self, task_id: u32) -> Arc<OcrTaskState> {
        if let Some(existing) = self.tasks.remove(&task_id) {
            existing.cancel.store(true, Ordering::SeqCst);
        }
        let state = Arc::new(OcrTaskState::new());
        self.tasks.insert(task_id, Arc::clone(&state));
        state
    }

    pub(super) fn cancel(&mut self, task_id: u32) -> bool {
        if let Some(state) = self.tasks.get(&task_id) {
            state.cancel.store(true, Ordering::SeqCst);
            true
        } else {
            false
        }
    }

    pub(super) fn set_paused(&mut self, task_id: u32, paused: bool) -> bool {
        if let Some(state) = self.tasks.get(&task_id) {
            state.paused.store(paused, Ordering::SeqCst);
            true
        } else {
            false
        }
    }

    pub(super) fn debug_crop(&self, task_id: u32) -> Option<OcrDebugCrop> {
        self.tasks
            .get(&task_id)
            .and_then(|state| state.debug_crop.lock().ok())
            .and_then(|slot| slot.clone())
    }

    pub(super) fn debug_recognizer_crops(&self, task_id: u32) -> Option<OcrDebugRecognizerCrops> {
        self.tasks
            .get(&task_id)
            .and_then(|state| state.debug_recognizer.lock().ok())
            .and_then(|slot| slot.clone())
    }

    #[cfg(not(all(target_os = "macos", target_arch = "x86_64")))]
    pub(super) fn remove(&mut self, task_id: u32) {
        self.tasks.remove(&task_id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registry_tracks_pause_and_latest_debug_crop() {
        let mut registry = OcrTaskRegistry::new();
        let task = OcrTaskState::new();
        registry.tasks.insert(7, Arc::new(task));
        assert!(registry.set_paused(7, true));
        assert!(registry.set_paused(7, false));
        assert!(registry.debug_crop(7).is_none());
        registry.tasks.get(&7).unwrap().set_debug_crop(OcrDebugCrop {
            time: 1.25,
            anchor_idx: 1,
            width: 2,
            height: 2,
            source_width: 4,
            source_height: 3,
            rgba: vec![255; 16],
        });
        let crop = registry.debug_crop(7).expect("crop");
        assert_eq!(crop.anchor_idx, 1);
        assert_eq!((crop.width, crop.height), (2, 2));
        assert!(registry.debug_recognizer_crops(7).is_none());
        registry.tasks.get(&7).unwrap().set_debug_recognizer_crops(
            OcrDebugRecognizerCrops {
                time: 1.25,
                anchor_idx: 1,
                lines: vec![OcrDebugRecognizedLine {
                    width: 2,
                    height: 1,
                    source_width: 5,
                    source_height: 2,
                    rgba: vec![255; 8],
                    text: "hi".to_string(),
                    confidence: 0.9,
                    detection_confidence: 0.8,
                }],
            },
        );
        let recognizer = registry.debug_recognizer_crops(7).expect("recognizer crops");
        assert_eq!(recognizer.lines.len(), 1);
        assert_eq!(recognizer.lines[0].text, "hi");
        assert!(registry.cancel(7));
        assert!(registry.tasks.get(&7).unwrap().is_cancelled());
    }
}
