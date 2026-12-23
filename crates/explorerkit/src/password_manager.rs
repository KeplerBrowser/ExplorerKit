//! Records and native storage for named password profiles.

use crate::site_data::{SiteDataOrigin, WebsiteStoreId};
use uuid::Uuid;
use zeroize::Zeroizing;

mod payload;
pub mod provider;
mod windows;

/// Password operations fail closed and never switch to another provider.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum Error {
    /// No access, failed verification or a storage failure.
    Unavailable,
    /// The target, request or saved data changed.
    Stale,
    /// Conflicting provider or ambiguous account.
    Conflict,
    /// No supported native operation is available for this view.
    Unsupported,
    /// The native engine may have written part of the pair. Never retry automatically.
    Partial,
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct Scope {
    store: WebsiteStoreId,
    origin: SiteDataOrigin,
}

impl Scope {
    fn new(store: WebsiteStoreId, url: &str) -> Result<Self, Error> {
        let origin = SiteDataOrigin::parse(url).map_err(|_| Error::Unavailable)?;
        if !origin.serialize().starts_with("https://") {
            return Err(Error::Unavailable);
        }
        Ok(Self { store, origin })
    }
}

struct Login {
    label: String,
    password: Zeroizing<String>,
}

#[derive(Default)]
struct Snapshot {
    revision: Uuid,
    accounts: Vec<Login>,
}

impl Snapshot {
    fn validate(&self) -> Result<(), Error> {
        if !self.accounts.is_empty() && self.revision.is_nil() {
            return Err(Error::Conflict);
        }
        let mut seen = std::collections::HashSet::new();
        for account in &self.accounts {
            if account.label.is_empty()
                || account.password.is_empty()
                || !seen.insert(&account.label)
            {
                return Err(Error::Conflict);
            }
        }
        Ok(())
    }
}
