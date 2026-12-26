//! When the engine has the model server managed, and what it checks of the context it serves.

use super::Core;
use crate::config::Component;
use crate::config::claude::Layer;
use crate::runtime::profiles;
use evy_contracts::parts::PartId;

impl Core {
    /// Starts the model manager, once: for the first runtime that accepts its settings.
    pub(super) fn start_model(&mut self) {
        if self.model_rx.is_some() {
            return;
        }
        self.model.report_to(self.failures_tx.clone());
        self.model.start(self.log.clone());
        let mut model = self.model.status();
        self.snap.model = model.borrow_and_update().clone();
        self.model_rx = Some(model);
        self.check_model_context();
    }

    /// The part that answers `layer`, one of the host's own questions.
    pub(super) fn part_of(&self, layer: Layer) -> PartId {
        if self.config.settings.model().layers().is_claude(layer) {
            PartId::Claude
        } else {
            PartId::LocalModel
        }
    }

    /// Logs a warning when the model serves less context than the selected runtime plans for: the
    /// model manager does not know which runtime is selected. One that chats with Claude plans for none.
    pub(super) fn check_model_context(&mut self) {
        let planned = profiles::binding(self.selected, self.config.settings.model()).context;
        if let Some(expected) = planned
            && let Some(len) = self.snap.model.context_length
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
