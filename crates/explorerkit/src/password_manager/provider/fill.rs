use super::*;
use crate::{PasswordAutofillError, PasswordAutofillRequest, PasswordAutofillWriteError};

impl PasswordProfile {
    /// Choose whether the built-in vault verifies the Windows user before
    /// listing Fill choices and again before filling. Defaults to true.
    ///
    /// This setting lasts for the life of this profile and is shared by
    /// its clones. Change it only from trusted settings UI. Disabling it
    /// permits someone at the unlocked desktop to fill saved accounts.
    /// Account management still requires verification. Custom providers
    /// own their authorization and return [PasswordError::Unsupported].
    pub fn set_fill_authentication_required(&self, required: bool) -> Result<(), PasswordError> {
        if self.0.storage.provider.is_some() {
            return Err(Error::Unsupported);
        }
        let auth = if required {
            ReadAuth::Verify
        } else {
            ReadAuth::ForegroundOnly
        };
        if self.0.fill_auth.replace(auth) != auth {
            // Retiring a native request can wake its future. Release the
            // registry borrow before calling back into the adapter.
            let owners: Vec<_> = self
                .0
                .views
                .borrow()
                .values()
                .filter_map(Weak::upgrade)
                .collect();
            for owner in owners {
                owner.latest.take();
                (owner.target.retire)();
            }
        }
        Ok(())
    }

    /// Recognize a login on an attached view and authorize access to its
    /// account labels. Returns None if no eligible form or account exists.
    pub async fn request_autofill(
        &self,
        view: WebViewHandle,
    ) -> Result<Option<PasswordPicker>, PasswordError> {
        let (owner, token, request) = {
            let owner = self.attached(view)?;
            (
                Rc::downgrade(&owner),
                owner.reserve(),
                (owner.target.recognize)()?,
            )
        };
        let Some(target) = request.await.map_err(|error| match error {
            PasswordAutofillError::Unsupported => Error::Unsupported,
            PasswordAutofillError::Invalidated => Error::Stale,
            _ => Error::Unavailable,
        })?
        else {
            return Ok(None);
        };
        let operation = {
            let owner = owner.upgrade().ok_or(Error::Stale)?;
            if target.view() != view {
                return Err(Error::Stale);
            }
            owner.start(target.origin(), token)?
        };
        let records = operation.read().await?;
        operation.pending()?;
        if records.accounts.is_empty() {
            return Ok(None);
        }
        let choices = records
            .accounts
            .iter()
            .map(|record| operation.choice(record))
            .collect();
        Ok(Some(PasswordPicker {
            operation,
            target,
            revision: records.revision,
            choices,
        }))
    }
}

impl Operation {
    fn pending(&self) -> Result<std::sync::Weak<()>, Error> {
        let live = (self.current()?.target.pending)().ok_or(Error::Stale)?;
        self.current()?;
        Ok(live)
    }

    async fn read(&self) -> Result<Snapshot, Error> {
        let live = self.pending()?;
        let auth = self.current()?.profile.0.fill_auth.get();
        let access = self.access.clone();
        worker(move |cancelled| access.load(auth, &|| cancelled() || live.strong_count() == 0))
            .await
    }
}

/// Authorized labels for one native form. Drop to dismiss without writing.
pub struct PasswordPicker {
    operation: Operation,
    target: PasswordAutofillRequest,
    revision: Uuid,
    choices: Vec<PasswordChoice>,
}

impl PasswordPicker {
    /// The owning Runtime view.
    pub fn view(&self) -> WebViewHandle {
        self.target.view()
    }
    /// The exact HTTPS origin to display in the picker.
    pub fn origin(&self) -> &str {
        self.target.origin()
    }
    /// Take the account choices once while the original target is live.
    pub fn choices(&mut self) -> Result<Vec<PasswordChoice>, PasswordError> {
        self.operation.pending()?;
        Ok(std::mem::take(&mut self.choices))
    }
    /// Apply the profile's authorization policy and fill one selected account. Never resubmit
    /// after a partial or unconfirmed native write.
    pub async fn fill(self, selected: PasswordChoice) -> Result<(), PasswordError> {
        self.operation.check(&selected)?;
        let snapshot = self.operation.read().await?;
        self.operation.pending()?;
        if snapshot.revision != self.revision {
            return Err(Error::Stale);
        }
        let account = snapshot
            .accounts
            .iter()
            .find(|a| a.label == selected.label)
            .ok_or(Error::Stale)?;
        let write = self.target.fill(&account.label, &account.password);
        drop(snapshot);
        write.await.map_err(|error| match error {
            PasswordAutofillWriteError::Stale => Error::Stale,
            PasswordAutofillWriteError::Partial | PasswordAutofillWriteError::Unknown => {
                Error::Partial
            }
        })
    }
}
