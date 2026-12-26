//! When the engine has the model server managed, and what it checks of the context it serves.

use super::Core;
use crate::config::Component;

impl Core {
    /// Starts the model manager, once: for the first runtime that accepts its settings.
    pub(super) fn start_model(&mut self) {
        if self.model_rx.is_some() {
            return;
        }
        self.model.report_to(self.failures_tx.clone());
        self.model.start(self.log.clone());
        let mut model = self.model.status();
        let now = model.borrow_and_update().clone();
        let before = std::mem::replace(&mut self.snap.model, now);
        self.model_moved(&before.state);
        self.model_rx = Some(model);
        self.check_model_context();
    }

    /// Logs a warning when the model serves less context than the selected runtime plans for: the
    /// model manager does not know which runtime is selected.
    pub(super) fn check_model_context(&mut self) {
        let expected = self.adapter(self.selected).context_window();
        if let Some(len) = self.snap.model.context_length
            && len < expected
            && self.context_warned != Some(len)
        {
            self.context_warned = Some(len);
            self.log.warn(
                Component::Engine,
                format!(
                    "the model serves a {len}-token context but {} expects {expected}; \
                     long chats may be cut short",
                    self.selected.display_name()
                ),
            );
        }
    }
}
