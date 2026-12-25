//! What EVY uses of one runtime: the features that the version found on this computer has.

use std::sync::{Mutex, MutexGuard, PoisonError};

use anyhow::{Context as _, Result};
use evy_contracts::fill;
use evy_contracts::runtime_names::{Feature, Features, RuntimeKind};

use crate::acp::{Unfit, UnfitInstall};
use crate::deps;
use crate::deps::installs::MESSAGES;
use crate::deps::provider::Resolved;

/// The features of the runtime `kind`, as the last look at its programs gave them.
#[derive(Debug)]
pub(super) struct FoundFeatures {
    kind: RuntimeKind,
    /// Empty until a version was found that EVY can run.
    found: Mutex<Features>,
}

impl FoundFeatures {
    pub(super) fn new(kind: RuntimeKind) -> FoundFeatures {
        FoundFeatures {
            kind,
            found: Mutex::default(),
        }
    }

    pub(super) fn get(&self) -> Features {
        self.kept().clone()
    }

    /// Before the programs are looked for again.
    pub(super) fn forget(&self) {
        *self.kept() = Features::default();
    }

    /// Works them out from the version of `program`, the runtime's
    /// [`RuntimeKind::features_program`]. Fails with [`UnfitInstall`] for one that cannot load
    /// sessions.
    pub(super) fn read(&self, program: &Resolved) -> Result<Features> {
        self.forget();
        let features = features_of(self.kind, program)?;
        self.kept().clone_from(&features);
        Ok(features)
    }

    fn kept(&self) -> MutexGuard<'_, Features> {
        self.found.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

fn features_of(kind: RuntimeKind, program: &Resolved) -> Result<Features> {
    let tool = program.tool.as_str();
    let version =
        (program.version.as_deref()).with_context(|| format!("the {tool} found has no version"))?;
    let features = kind.features_at(version)?;
    if features.has(Feature::SessionLoad) {
        return Ok(features);
    }
    let needed = kind.first_with(Feature::SessionLoad);
    let place = program.program.display().to_string();
    let values = [
        ("tool", deps::registry()?.label(tool)?),
        ("program", &place),
        ("version", version),
        ("needed", needed.context("no version loads sessions")?),
    ];
    Err(UnfitInstall {
        agent: tool.to_owned(),
        why: Unfit::TooOld(fill(&MESSAGES.too_old, &values)),
    }
    .into())
}
