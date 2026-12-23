//! Manual account management for trusted native settings UI.

use super::super::Login;
use super::{
    worker, Access, Error, PasswordError, PasswordProfile, ReadAuth, Scope, Uuid, Zeroizing,
};
use std::num::NonZeroIsize;

impl PasswordProfile {
    /// List usernames in the built-in vault for one canonical HTTPS origin.
    ///
    /// Pass your foreground top-level HWND and an origin such as
    /// `https://example.org:8443`, without a path. Keep pumping window
    /// messages. Existing records require user verification. No attached
    /// browser view is needed. Custom providers return [PasswordError::Unsupported].
    pub async fn accounts(
        &self,
        window: NonZeroIsize,
        origin: &str,
    ) -> Result<PasswordAccounts, PasswordError> {
        if self.0.storage.provider.is_some() {
            return Err(Error::Unsupported);
        }
        let scope = Scope::new(self.store(), origin)?;
        if scope.origin.serialize() != origin {
            return Err(Error::Unavailable);
        }
        let access = self.access(scope, window.get());
        worker(move |cancelled| {
            let records = access.load(ReadAuth::Verify, cancelled)?;
            Ok(PasswordAccounts {
                access,
                revision: records.revision,
                labels: records.accounts.into_iter().map(|a| a.label).collect(),
            })
        })
        .await
    }
}

/// A one-use list of account names for a single profile, origin and revision.
///
/// Show the origin and exact username in trusted UI. Invoke a mutation only
/// after explicit confirmation. Drop this list to dismiss it. Each change
/// requires fresh Windows verification. Dropping the future before the final
/// commit check cancels the write. If the result is lost after that check,
/// reload the list before retrying.
pub struct PasswordAccounts {
    access: Access,
    revision: Uuid,
    labels: Vec<String>,
}

impl PasswordAccounts {
    /// The canonical HTTPS origin for this list.
    pub fn origin(&self) -> String {
        self.access.scope.origin.serialize()
    }

    /// Exact, case-sensitive usernames. Keep them out of logs.
    pub fn labels(&self) -> &[String] {
        &self.labels
    }

    /// Add one new account. An existing username is a conflict.
    pub async fn add(
        self,
        username: &str,
        password: Zeroizing<String>,
    ) -> Result<(), PasswordError> {
        let label = username.to_owned();
        self.change(move |accounts| {
            accounts.push(Login { label, password });
            Ok(())
        })
        .await
    }

    /// Rename an existing account or change its password. Pass `None` to
    /// retain the existing password without exposing it to the caller.
    pub async fn edit(
        self,
        username: &str,
        new_username: &str,
        password: Option<Zeroizing<String>>,
    ) -> Result<(), PasswordError> {
        let username = username.to_owned();
        let label = new_username.to_owned();
        self.change(move |accounts| {
            let account = accounts
                .iter_mut()
                .find(|account| account.label == username)
                .ok_or(Error::Stale)?;
            account.label = label;
            if let Some(password) = password {
                account.password = password;
            }
            Ok(())
        })
        .await
    }

    /// Remove only the selected username at the reviewed revision.
    pub async fn delete(self, username: &str) -> Result<(), PasswordError> {
        let username = username.to_owned();
        self.change(move |accounts| {
            let index = accounts
                .iter()
                .position(|account| account.label == username)
                .ok_or(Error::Stale)?;
            accounts.remove(index);
            Ok(())
        })
        .await
    }

    async fn change(
        self,
        edit: impl FnOnce(&mut Vec<Login>) -> Result<(), Error> + Send + 'static,
    ) -> Result<(), Error> {
        let Self {
            access, revision, ..
        } = self;
        worker(move |cancelled| {
            access.storage.check()?;
            access.native().change(revision, edit, || {
                access.storage.check()?;
                if cancelled() {
                    return Err(Error::Stale);
                }
                Ok(())
            })
        })
        .await
    }
}
