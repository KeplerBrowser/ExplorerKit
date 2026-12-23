//! A password manager can review a submission or a completed fill outside the event stream.
use std::{
    cell::RefCell,
    rc::{Rc, Weak},
};

use crate::WebViewHandle;
use thiserror::Error;

/// Why an offer is unavailable. No site or credential data appears in errors.
#[derive(Clone, Copy, Debug, Error, Eq, PartialEq)]
pub enum PasswordSaveError {
    /// The engine, OS, build or view policy does not support this capability.
    #[error("password save offers are unsupported")]
    Unsupported,
    /// The handle is closed or belongs to a different Runtime.
    #[error("unknown webview")]
    UnknownWebView,
    /// Attach the view before enabling offers.
    #[error("password save offers require an attached webview")]
    NotReady,
    /// Another native client owns the required delegate slot.
    #[error("password save delegate unavailable")]
    Busy,
    /// The view or the review to which the user responded is no longer current.
    #[error("password save request was invalidated")]
    Invalidated,
}

/// A trusted password manager for one view. This is an ExplorerKit extension
/// following Servo's owned delegate request pattern.
///
/// Check the active profile, store and site before presenting a suggestion.
/// Queue the request for your UI and return without re-entering the Runtime.
/// Never forward requests to automation, general events, diagnostics or AI.
pub trait PasswordSaveDelegate {
    /// Offer to save a login or update a user-selected record. Drop to decline.
    /// An offer does not establish account ownership or successful sign-in.
    fn request_password_save(&self, request: PasswordSaveRequest);
}

/// A one-use review of a WebKit login attempt or an app-supplied WebView2 fill.
/// A completed fill does not imply submission. Dismiss by dropping the request.
///
/// The original view can revoke the request while the host is showing UI.
/// Ignore stale answers. Do not log the account suggestion or the password.
pub struct PasswordSaveRequest {
    view: WebViewHandle,
    origin: String,
    username: String,
    password: Rc<RefCell<Option<String>>>,
}

impl PasswordSaveRequest {
    /// The originating view, including its Runtime identity.
    pub fn view(&self) -> WebViewHandle {
        self.view
    }

    /// The original main document's HTTPS security origin.
    pub fn origin(&self) -> &str {
        &self.origin
    }

    /// An unverified account suggestion. Never use this alone to select a record to overwrite.
    pub fn username(&self) -> &str {
        &self.username
    }

    /// Compare with an existing credential in the active profile for this origin.
    /// Suppress unchanged offers. An invalidated review is never a mismatch.
    pub fn matches_password(&self, saved: &str) -> Result<bool, PasswordSaveError> {
        self.password
            .borrow()
            .as_deref()
            .map(|p| p == saved)
            .ok_or(PasswordSaveError::Invalidated)
    }

    /// Release to the trusted password manager once, only after the user explicitly
    /// confirms Save New or Update of the exact chosen record. Recheck the profile,
    /// origin and record first. No callback runs after invalidation.
    pub fn confirm<T>(self, store: impl FnOnce(&str) -> T) -> Result<T, PasswordSaveError> {
        let password = self.password.take().ok_or(PasswordSaveError::Invalidated)?;
        Ok(store(&password))
    }
}

/// Held by the engine until the next attempt or the end of the view's lifetime.
/// A dismissed request releases its data even if the engine is idle.
#[doc(hidden)]
pub struct Revocation(Weak<RefCell<Option<String>>>);

impl Revocation {
    /// Whether the manager still holds the review, including before delivery.
    pub fn is_pending(&self) -> bool {
        self.0.strong_count() != 0
    }
}

impl Drop for Revocation {
    fn drop(&mut self) {
        if let Some(password) = self.0.upgrade() {
            password.take();
        }
    }
}

#[doc(hidden)]
pub fn offer(
    view: WebViewHandle,
    origin: String,
    username: String,
    password: String,
) -> (PasswordSaveRequest, Revocation) {
    let password = Rc::new(RefCell::new(Some(password)));
    let revoke = Revocation(Rc::downgrade(&password));
    (
        PasswordSaveRequest {
            view,
            origin,
            username,
            password,
        },
        revoke,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{PlaceholderHost, Runtime};

    #[test]
    fn dismissal_releases_and_revocation_blocks_comparison_and_confirmation() {
        let mut runtime = Runtime::new(PlaceholderHost::default());
        let session = runtime.create_session();
        let view = runtime.create_webview(session).unwrap();
        let pair = || {
            offer(
                view,
                "https://fixture.invalid".into(),
                "a".into(),
                "b".into(),
            )
        };
        let (request, revoke) = pair();
        assert!(revoke.is_pending());
        drop(request);
        assert!(!revoke.is_pending());

        let (request, revoke) = pair();
        assert_eq!(request.matches_password("a"), Ok(false));
        assert_eq!(request.matches_password("b"), Ok(true));
        drop(revoke);
        assert_eq!(
            request.matches_password("a"),
            Err(PasswordSaveError::Invalidated)
        );
        assert_eq!(
            request.confirm::<()>(|_| panic!("revoked")),
            Err(PasswordSaveError::Invalidated)
        );

        let (request, revoke) = pair();
        assert_eq!(
            request.confirm(|value| {
                drop(revoke);
                value == "b"
            }),
            Ok(true)
        );
    }
}
