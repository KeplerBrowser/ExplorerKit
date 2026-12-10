//! Webview handle and command facade exports.

pub use explorerkit_embedder::{NavigationError, NavigationRequest, WebViewCommand, WebViewHandle};

#[cfg(all(feature = "linux-webkit", target_os = "linux"))]
/// WebKitGTK child views for app-owned X11 windows.
/// With `linux-system-webview`, the module also offers a mixed Servo and WebKitGTK host.
pub mod linux;

#[cfg(all(feature = "windows-webview2", target_os = "windows"))]
/// WebView2 child views for app-owned Win32 windows.
pub mod windows;

// The system WebKit view core shared by Apple hosts. Only the macOS host uses
// it so far; iOS compiles it so its build stays checked.
#[cfg(all(feature = "macos-webkit", any(target_os = "macos", target_os = "ios")))]
#[cfg_attr(
    target_os = "ios",
    expect(dead_code, reason = "no iOS host calls the core")
)]
mod apple;

// Apple hosts re-export the identifier; a Servo-only macOS host takes one too.
#[cfg(all(any(feature = "servo", feature = "macos-webkit"), target_os = "macos"))]
mod data_store {
    /// Stable WKWebView website-data store identity supplied by the host.
    ///
    /// The identifier belongs only to WebKit. It is not a Servo profile and does
    /// not imply storage or credential transfer between engines.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
    pub struct WebKitDataStoreIdentifier(pub [u8; 16]);
}

#[cfg(all(any(feature = "servo", feature = "macos-webkit"), target_os = "macos"))]
/// macOS host adapter for create-time Servo or system-WebView selection.
pub mod macos;
