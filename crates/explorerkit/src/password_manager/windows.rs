//! Private Windows storage. Use a separate application directory per vault.
//! DPAPI protects the current Windows user's data. It cannot authenticate
//! the foreground user or isolate two programs running as that same user.

use super::{Error, Scope, Snapshot};
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io::Read,
    path::{Path, PathBuf},
};

mod protection;
#[cfg(test)]
mod tests;
pub(super) mod verification;

use verification::Verification;

const MAX_PROTECTED: u64 = 16 * 1024;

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
    pub(super) fn authorized_read(&self) -> Result<Snapshot, Error> {
        if !self.path.try_exists().map_err(|_| Error::Unavailable)? {
            return Ok(Snapshot::default());
        }
        self.verification.require()?;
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

    #[cfg(test)]
    pub(super) fn seed(&self, snapshot: &Snapshot) {
        let protected = protection::seal(snapshot, &self.binding).unwrap();
        std::fs::write(&self.path, protected).unwrap();
    }
}
