//! Local permission classification: four independent CatBoost heads (access, action, risk and
//! subject category) over verified, pre-execution facts. A prediction never grants anything: the
//! host combines it with the owner's request and grants in [`super::policy`].
//!
//! [`features`] projects facts onto the ordered vector the models were trained on, using the same
//! contract as `training/permissions/features.py`, so Python and Rust encode identically.

pub(crate) mod features;
