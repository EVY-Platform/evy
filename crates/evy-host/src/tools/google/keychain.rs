//! Where the sign-ins are kept: one entry of the system's own secret store, the macOS Keychain or the
//! Linux Secret Service. It is never a file of EVY's.

use anyhow::Result;
use futures::future::BoxFuture;

use super::settings::KeychainEntry;

/// A secret store with one entry of EVY's.
pub(crate) trait Secrets: Send + Sync {
    /// `None`: there is no entry yet.
    fn read(&self) -> BoxFuture<'_, Result<Option<Vec<u8>>>>;
    fn write(&self, secret: Vec<u8>) -> BoxFuture<'_, Result<()>>;
}

pub(crate) struct SystemKeychain(pub KeychainEntry);

#[cfg(target_os = "macos")]
mod system {
    use anyhow::{Context as _, Result};
    use security_framework::base::Error;
    use security_framework::passwords::{get_generic_password, set_generic_password};

    use super::KeychainEntry;

    /// `errSecItemNotFound`.
    const NOT_FOUND: i32 = -25300;

    /// The Keychain can stop to ask the owner, so it is called off the loop.
    async fn blocking<T: Send + 'static>(
        call: impl FnOnce() -> Result<T, Error> + Send + 'static,
    ) -> Result<Result<T, Error>> {
        tokio::task::spawn_blocking(call)
            .await
            .context("the Keychain call did not end")
    }

    pub(super) async fn read(at: KeychainEntry) -> Result<Option<Vec<u8>>> {
        match blocking(move || get_generic_password(&at.service, &at.entry)).await? {
            Ok(secret) => Ok(Some(secret)),
            Err(e) if e.code() == NOT_FOUND => Ok(None),
            Err(e) => Err(e).context("reading the macOS Keychain"),
        }
    }

    pub(super) async fn write(at: KeychainEntry, secret: Vec<u8>) -> Result<()> {
        blocking(move || set_generic_password(&at.service, &at.entry, &secret))
            .await?
            .context("writing to the macOS Keychain")
    }
}

#[cfg(target_os = "linux")]
mod system {
    use std::collections::HashMap;

    use anyhow::{Context as _, Result};
    use oo7::dbus::Service;

    use super::KeychainEntry;

    fn attributes(at: &KeychainEntry) -> HashMap<&'static str, String> {
        HashMap::from([("service", at.service.clone()), ("entry", at.entry.clone())])
    }

    pub(super) async fn read(at: KeychainEntry) -> Result<Option<Vec<u8>>> {
        let service = Service::new()
            .await
            .context("reaching the Secret Service")?;
        let collection = service.default_collection().await?;
        let found = collection.search_items(&attributes(&at)).await?;
        let Some(item) = found.first() else {
            return Ok(None);
        };
        if item.is_locked().await? {
            item.unlock(None).await.context("unlocking the keyring")?;
        }
        Ok(Some(item.secret().await?.to_vec()))
    }

    pub(super) async fn write(at: KeychainEntry, secret: Vec<u8>) -> Result<()> {
        let service = Service::new()
            .await
            .context("reaching the Secret Service")?;
        let collection = service.default_collection().await?;
        if collection.is_locked().await? {
            collection
                .unlock(None)
                .await
                .context("unlocking the keyring")?;
        }
        collection
            .create_item(&at.service, &attributes(&at), secret, true, None)
            .await
            .context("writing to the keyring")?;
        Ok(())
    }
}

impl Secrets for SystemKeychain {
    fn read(&self) -> BoxFuture<'_, Result<Option<Vec<u8>>>> {
        Box::pin(system::read(self.0.clone()))
    }

    fn write(&self, secret: Vec<u8>) -> BoxFuture<'_, Result<()>> {
        Box::pin(system::write(self.0.clone(), secret))
    }
}
