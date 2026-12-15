use std::collections::HashMap;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

/// Thread-safe registry of running OCR tasks supporting instant cancellation and RAII cleanup.
#[derive(Default)]
pub struct OcrTaskRegistry {
    tasks: HashMap<u32, Arc<AtomicBool>>,
}

impl OcrTaskRegistry {
    pub fn new() -> Self {
        Self {
            tasks: HashMap::new(),
        }
    }

    #[cfg(not(all(target_os = "macos", target_arch = "x86_64")))]
    pub(super) fn register(&mut self, task_id: u32) -> Arc<AtomicBool> {
        if let Some(existing) = self.tasks.remove(&task_id) {
            existing.store(true, Ordering::SeqCst);
        }
        let flag = Arc::new(AtomicBool::new(false));
        self.tasks.insert(task_id, Arc::clone(&flag));
        flag
    }

    pub(super) fn cancel(&mut self, task_id: u32) -> bool {
        if let Some(flag) = self.tasks.get(&task_id) {
            flag.store(true, Ordering::SeqCst);
            true
        } else {
            false
        }
    }

    #[cfg(not(all(target_os = "macos", target_arch = "x86_64")))]
    pub(super) fn remove(&mut self, task_id: u32) {
        self.tasks.remove(&task_id);
    }
}
