//! What a runtime reports while it prepares.

use std::fmt;
use std::sync::Arc;

/// Reports human-readable progress steps while an adapter prepares ("checking the Pi install…").
/// The engine turns each step into `RuntimeState::Preparing { step }`. Cheap to clone.
#[derive(Clone)]
pub struct ProgressSink {
    f: Option<Arc<dyn Fn(String) + Send + Sync>>,
}

impl ProgressSink {
    pub fn new(f: impl Fn(String) + Send + Sync + 'static) -> Self {
        ProgressSink {
            f: Some(Arc::new(f)),
        }
    }

    pub fn discard() -> Self {
        ProgressSink { f: None }
    }

    pub fn channel() -> (Self, tokio::sync::mpsc::UnboundedReceiver<String>) {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        (
            ProgressSink::new(move |s| {
                crate::channel::tell(&tx, s);
            }),
            rx,
        )
    }

    pub fn report(&self, step: impl Into<String>) {
        if let Some(f) = &self.f {
            f(step.into());
        }
    }
}

impl fmt::Debug for ProgressSink {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ProgressSink")
    }
}
