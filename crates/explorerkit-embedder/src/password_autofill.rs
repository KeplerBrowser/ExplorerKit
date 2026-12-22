//! User-initiated recognition and filling of an existing account form.

use std::{future::Future, pin::Pin};

use thiserror::Error;

use crate::WebViewHandle;

/// The owned, main-thread future returned by [`crate::Runtime::request_password_autofill`].
/// `Ok(None)` means the document has no unambiguous eligible login form.
pub type PasswordAutofillFuture =
    Pin<Box<dyn Future<Output = Result<Option<PasswordAutofillRequest>, PasswordAutofillError>>>>;

/// Why the host could not complete login form recognition.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum PasswordAutofillError {
    /// The build, engine or operating system lacks password autofill support.
    #[error("password autofill is unsupported")]
    Unsupported,
    /// The view has no document ready for recognition.
    #[error("password autofill requires a ready document")]
    NotReady,
    /// The view or document changed, or a newer request superseded this one.
    #[error("password autofill request was invalidated")]
    Invalidated,
    /// The engine could not complete recognition.
    #[error("login form recognition failed")]
    Failed,
    /// A previous fill has released credentials and still awaits a reply.
    #[error("password autofill is busy")]
    Busy,
}

/// The main-thread result of [`PasswordAutofillRequest::fill`]. Dropping it cannot undo writes.
pub type WriteFuture = Pin<Box<dyn Future<Output = Result<(), PasswordAutofillWriteError>>>>;

/// How much of a password autofill attempt may have reached the page.
/// Never retry automatically, even if the result is lost.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum PasswordAutofillWriteError {
    /// The target was no longer eligible. The engine wrote neither field.
    #[error("password autofill target is stale")]
    Stale,
    /// At least one write occurred before the operation stopped.
    /// The page may have received both values, including the password.
    #[error("password autofill stopped after at least one write")]
    Partial,
    /// The engine could not confirm which writes took effect.
    #[error("password autofill could not confirm the writes")]
    Unknown,
}

type Submit = Box<dyn FnOnce(&str, &str) -> WriteFuture>;

/// A single-use choice bound to the original view, document, form and fields.
/// Drop it to dismiss the choice without filling.
pub struct PasswordAutofillRequest {
    view: WebViewHandle,
    origin: String,
    submit: Submit,
}

impl PasswordAutofillRequest {
    /// The HTTPS security origin of the main frame at recognition time.
    pub fn origin(&self) -> &str {
        &self.origin
    }

    /// The view that owns the recognized form.
    pub fn view(&self) -> WebViewHandle {
        self.view
    }

    /// Fill only after the user selects an account for this origin and view.
    /// The app owns profile policy, credential storage, matching and consent.
    /// Keep credentials out of logs, events, automation and AI tools.
    /// Calling this method releases the credentials immediately if the choice
    /// is still valid. Dropping the result cannot cancel a write.
    ///
    /// ExplorerKit rechecks the target before each write and never submits
    /// the form. Page scripts can read the values and react between writes.
    /// `Ok(())` means both writes and notifications completed on the original
    /// fields. The page can read or change either value immediately, so even
    /// success cannot confirm a sign-in.
    /// Keep the main event loop running while awaiting the result.
    /// Never retry automatically, even if the result is lost.
    pub fn fill(
        self,
        username: &str,
        password: &str,
    ) -> impl Future<Output = Result<(), PasswordAutofillWriteError>> + 'static {
        (self.submit)(username, password)
    }
}

/// The adapter captures its dismissal guard in `submit`.
#[doc(hidden)]
pub fn choice(
    view: WebViewHandle,
    origin: String,
    submit: impl FnOnce(&str, &str) -> WriteFuture + 'static,
) -> PasswordAutofillRequest {
    PasswordAutofillRequest {
        view,
        origin,
        submit: Box::new(submit),
    }
}
