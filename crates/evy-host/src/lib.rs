//! EVY host engine (headless; no GPUI).
//!
//! The UI contract lives in [`api`]: the app sends [`api::Command`]s, receives [`api::Event`]s,
//! watches a [`api::HostSnapshot`] and asks for saved chats with [`api::HistoryRequest`]s, all
//! through an [`engine::EngineHandle`] returned by [`engine::Engine::start`].

pub mod acp;
pub mod api;
mod channel;
pub mod config;
pub mod deps;
mod digest;
mod disk;
pub mod engine;
pub mod fresh;
pub mod host_rank;
pub mod log;
pub mod model;
mod process_group;
pub mod runtime;
pub mod store;
pub mod sync;
mod text;
mod tools;

/// The model benchmark's narrow entry point (`examples/model_benchmark`): the host's local intent
/// extractor and matcher over JSON. See `engine::intent::benchmark`.
#[cfg(feature = "test-support")]
pub use engine::intent::benchmark as intent_benchmark;

#[cfg(test)]
mod tests {
    use std::sync::LazyLock;

    use crate::config::{defaults, limits, operational, parts, timing};

    /// Loads and validates every resource this crate embeds, so a broken one fails here by name
    /// and not at the first start that happens to read it.
    #[test]
    fn packaged_resources_parse_and_validate() {
        LazyLock::force(&crate::store::projection::SCHEDULE_QUERIES);
        crate::engine::force_contracts();
        crate::deps::registry().unwrap();
        LazyLock::force(&defaults::HOST);
        LazyLock::force(&defaults::MODEL);
        LazyLock::force(&defaults::ENV);
        LazyLock::force(&defaults::DEV);
        LazyLock::force(&operational::PACKAGED);
        LazyLock::force(&timing::PACKAGED);
        LazyLock::force(&limits::PACKAGED);
        LazyLock::force(&parts::PACKAGED);
        LazyLock::force(&crate::tools::google::settings::GOOGLE);
    }
}
