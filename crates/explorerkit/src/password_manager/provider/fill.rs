use super::*;
use crate::{PasswordAutofillError, PasswordAutofillRequest, PasswordAutofillWriteError};

impl PasswordProfile {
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
            if target.view() != view || !(owner.target.pending)() {
                return Err(Error::Stale);
            }
            owner.start(target.origin(), token)?
        };
        let records = operation.access.read().await?;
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
    fn pending(&self) -> Result<(), Error> {
        if !(self.current()?.target.pending)() {
            return Err(Error::Stale);
        }
        self.current().map(|_| ())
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
    /// Reauthorize and fill exactly one selected account. Never resubmit
    /// after a partial or unconfirmed native write.
    pub async fn fill(self, selected: PasswordChoice) -> Result<(), PasswordError> {
        self.operation.check(&selected)?;
        self.operation.pending()?;
        let snapshot = self.operation.access.read().await?;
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
