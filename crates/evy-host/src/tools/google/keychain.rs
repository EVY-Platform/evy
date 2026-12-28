//! Where the sign-in is kept: one entry of the system's own secret store, the macOS Keychain or the
//! Linux Secret Service. It is never a file of EVY's.

use anyhow::Result;
use futures::future::BoxFuture;

use crate::config::google::KeychainEntry;

/// A secret store with one entry of EVY's.
pub(crate) trait Secrets: Send + Sync {
    /// `None`: there is no entry yet.
    fn read(&self) -> BoxFuture<'_, Result<Option<Vec<u8>>>>;
    fn write(&self, secret: Vec<u8>) -> BoxFuture<'_, Result<()>>;
    /// The entry is gone afterwards, also when there was none.
    fn delete(&self) -> BoxFuture<'_, Result<()>>;
}

pub(crate) struct SystemKeychain(pub KeychainEntry);

#[cfg(target_os = "macos")]
mod system {
    use anyhow::{Context as _, Result};
    use security_framework::base::Error;
    use security_framework::passwords::{
        delete_generic_password, get_generic_password, set_generic_password,
    };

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

    pub(super) async fn delete(at: KeychainEntry) -> Result<()> {
        match blocking(move || delete_generic_password(&at.service, &at.entry)).await? {
            Err(e) if e.code() != NOT_FOUND => Err(e).context("deleting from the macOS Keychain"),
            _ => Ok(()),
        }
    }
}

#[cfg(target_os = "linux")]
mod system {
    use std::collections::HashMap;

    use anyhow::{Context as _, Result};
    use oo7::dbus::{Collection, Item, Service};

    use super::KeychainEntry;

    fn attributes(at: &KeychainEntry) -> HashMap<&'static str, String> {
        HashMap::from([("service", at.service.clone()), ("entry", at.entry.clone())])
    }

    async fn keyring() -> Result<Collection> {
        let service = Service::new()
            .await
            .context("reaching the Secret Service")?;
        (service.default_collection().await).context("opening the keyring")
    }

    /// EVY's entry, unlocked.
    async fn entry(keyring: &Collection, at: &KeychainEntry) -> Result<Option<Item>> {
        let found = keyring.search_items(&attributes(at)).await?;
        let Some(item) = found.into_iter().next() else {
            return Ok(None);
        };
        if item.is_locked().await? {
            item.unlock(None).await.context("unlocking the keyring")?;
        }
        Ok(Some(item))
    }

    pub(super) async fn read(at: KeychainEntry) -> Result<Option<Vec<u8>>> {
        match entry(&keyring().await?, &at).await? {
            Some(item) => Ok(Some(item.secret().await?.to_vec())),
            None => Ok(None),
        }
    }

    pub(super) async fn write(at: KeychainEntry, secret: Vec<u8>) -> Result<()> {
        let keyring = keyring().await?;
        if keyring.is_locked().await? {
            (keyring.unlock(None).await).context("unlocking the keyring")?;
        }
        (keyring.create_item(&at.service, &attributes(&at), secret, true, None))
            .await
            .context("writing to the keyring")?;
        Ok(())
    }

    pub(super) async fn delete(at: KeychainEntry) -> Result<()> {
        if let Some(item) = entry(&keyring().await?, &at).await? {
            (item.delete(None).await).context("deleting from the keyring")?;
        }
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

    fn delete(&self) -> BoxFuture<'_, Result<()>> {
        Box::pin(system::delete(self.0.clone()))
    }
}
