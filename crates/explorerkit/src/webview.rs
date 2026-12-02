//! Webview handle and command facade exports.

pub use explorerkit_embedder::{NavigationError, NavigationRequest, WebViewCommand, WebViewHandle};

#[cfg(all(feature = "linux-webkit", target_os = "linux"))]
/// WebKitGTK child views for app-owned X11 windows.
/// With `linux-system-webview`, the module also offers a mixed Servo and WebKitGTK host.
pub mod linux;

#[cfg(all(any(feature = "servo", feature = "macos-webkit"), target_os = "macos"))]
/// macOS host adapter for create-time Servo or system-WebView selection.
pub mod macos;
