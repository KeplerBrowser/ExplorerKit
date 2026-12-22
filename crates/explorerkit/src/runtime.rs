//! Runtime/session facade exports.

#[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
pub use explorerkit_embedder::{FindAction, FindError, FindOutcome, FindRequest};
pub use explorerkit_embedder::{
    PasswordAutofillError, PasswordAutofillFuture, PasswordAutofillRequest,
    PasswordAutofillWriteError,
};
pub use explorerkit_embedder::{PasswordSaveDelegate, PasswordSaveError, PasswordSaveRequest};

pub use explorerkit_embedder::{
    NewWebViewDecision, NewWebViewRequest, Runtime, RuntimeError, RuntimeError as ExplorerKitError,
    SessionHandle, WebViewBuilder,
};

#[cfg(all(
    feature = "servo",
    any(
        target_os = "android",
        target_os = "macos",
        target_os = "windows",
        target_os = "linux"
    )
))]
pub use explorerkit_embedder::{
    ensure_default_rustls_crypto_provider, install_rustls_crypto_provider,
    RustlsCryptoProviderStatus,
};
