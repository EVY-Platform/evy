//! The scene of my Google accounts in the Tools panel.

use anyhow::Result;
use evy_contracts::accounts::{GoogleAccount, GoogleAccounts};

use crate::Scene;

/// Two accounts, one signed out by Google, while I connect it again and remove the other.
pub(super) fn scene_accounts(scene: &mut Scene) -> Result<()> {
    let account = |email: &str, signed_out| GoogleAccount {
        email: email.into(),
        signed_out,
    };
    scene.set_snapshot(|s| {
        s.google = GoogleAccounts {
            set_up: true,
            accounts: vec![
                account("alex@example.com", false),
                account("alex.chen@work.example.com", true),
            ],
            signing_in: true,
            failure: None,
        };
    });
    scene.cx.run_until_parked();
    scene.click("toggle-tools")?;
    scene.click("remove-account-alex@example.com")
}
