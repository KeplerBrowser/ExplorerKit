//! Private Windows storage. Use a separate application directory per vault.
//! DPAPI protects the current Windows user's data. It cannot authenticate
//! the foreground user or isolate two programs running as that same user.

use super::{Error, Login, Scope, Snapshot, Uuid};
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io::{Read, Write},
    os::windows::fs::OpenOptionsExt,
    path::{Path, PathBuf},
};
use tempfile::NamedTempFile;

mod protection;
#[cfg(test)]
mod tests;
pub(super) mod verification;

use verification::Verification;

const MAX_PROTECTED: u64 = 16 * 1024;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ReadAuth {
    Verify,
    ForegroundOnly,
}

pub(super) struct WindowsVault {
    binding: [u8; 32],
    path: PathBuf,
    verification: Verification,
}

impl WindowsVault {
    // The directory belongs to this application. Never use a WebView2 user
    // data directory, page-controlled path or a credential-store export.
    pub(super) fn open(
        directory: &Path,
        application: &str,
        scope: &Scope,
        verification: Verification,
    ) -> Self {
        let mut context = Sha256::new();
        context.update(b"ExplorerKit.password.v1\0");
        context.update((application.len() as u64).to_be_bytes());
        context.update(application.as_bytes());
        context.update(scope.store.into_bytes());
        context.update(scope.origin.serialize().as_bytes());
        let digest = context.finalize();
        Self {
            binding: digest.into(),
            path: directory.join(format!("{digest:x}.vault")),
            verification,
        }
    }

    // Only an absent file denotes an empty vault. Never replace a damaged
    // or unreadable item with a new one.
    pub(super) fn authorized_read(
        &self,
        auth: ReadAuth,
        current: &dyn Fn() -> Result<(), Error>,
    ) -> Result<Snapshot, Error> {
        if !self.path.try_exists().map_err(|_| Error::Unavailable)? {
            return Ok(Snapshot::default());
        }
        match auth {
            ReadAuth::Verify => self.verification.require(current)?,
            ReadAuth::ForegroundOnly => self.verification.check_window()?,
        }
        let records = self.read()?;
        self.verification.check_window()?;
        Ok(records)
    }

    fn read(&self) -> Result<Snapshot, Error> {
        let file = File::open(&self.path).map_err(|_| Error::Unavailable)?;
        let mut bytes = Vec::new();
        file.take(MAX_PROTECTED + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| Error::Unavailable)?;
        if bytes.is_empty() || bytes.len() as u64 > MAX_PROTECTED {
            return Err(Error::Unavailable);
        }
        protection::open(&bytes, &self.binding)
    }

    pub(super) fn change(
        &self,
        expected: Uuid,
        edit: impl FnOnce(&mut Vec<Login>) -> Result<(), Error>,
        current: impl Fn() -> Result<(), Error>,
    ) -> Result<(), Error> {
        // Even an empty vault requires verification for its first write.
        // Never hold the writer lock while waiting for Windows UI.
        self.verification.require(&current)?;
        // The lock path stays stable when the encrypted file is replaced.
        let _writer = File::options()
            .write(true)
            .create(true)
            .truncate(false)
            .share_mode(0)
            .open(self.path.with_extension("lock"))
            .map_err(|_| Error::Unavailable)?;
        let mut records = if self.path.try_exists().map_err(|_| Error::Unavailable)? {
            self.read()?
        } else {
            Snapshot::default()
        };
        if records.revision != expected {
            return Err(Error::Stale);
        }
        edit(&mut records.accounts)?;
        // Keep an encrypted revision after the last deletion. An older
        // editor opened on an empty vault must never become valid again.
        records.revision = Uuid::new_v4();
        let protected = protection::seal(&records, &self.binding)?;
        drop(records);
        let directory = self.path.parent().ok_or(Error::Unavailable)?;
        let mut next = NamedTempFile::new_in(directory).map_err(|_| Error::Unavailable)?;
        next.write_all(&protected)
            .and_then(|_| next.as_file().sync_all())
            .map_err(|_| Error::Unavailable)?;
        self.verification.check_window()?;
        current()?;
        next.persist(&self.path).map_err(|_| Error::Unavailable)?;
        Ok(())
    }
}
