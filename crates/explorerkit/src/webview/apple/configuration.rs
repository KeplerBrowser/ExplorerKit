use objc2::{rc::Retained, runtime::AnyClass, sel, MainThreadOnly};
#[allow(deprecated)]
use objc2_web_kit::{WKProcessPool, WKWebViewConfiguration, WKWebsiteDataStore};

use super::WKWebView;

#[allow(
    dead_code,
    reason = "The standalone configuration test only uses the context type."
)]
pub(crate) fn named_stores_available() -> bool {
    AnyClass::get(c"WKWebsiteDataStore")
        .is_some_and(|class| class.class_method(sel!(dataStoreForIdentifier:)).is_some())
}

#[allow(
    dead_code,
    reason = "The standalone configuration test only uses the context type."
)]
pub(crate) fn selected_store(
    view: &WKWebView,
    expected: Option<[u8; 16]>,
) -> Option<Retained<WKWebsiteDataStore>> {
    // SAFETY: The live view and its configuration belong to the main thread.
    // The caller has checked that named stores are available on this system.
    unsafe {
        let store = view.configuration().websiteDataStore();
        // The default store has no identifier.
        let identifier = store.identifier().map(|identifier| identifier.as_bytes());
        (identifier == expected).then_some(store)
    }
}

// WKProcessPool still owns WebKit's font-map cache on the supported native path.
#[allow(deprecated)]
pub(crate) struct SystemWebViewContext {
    process_pool: Retained<WKProcessPool>,
}

#[allow(deprecated)]
impl SystemWebViewContext {
    pub(crate) fn from_configuration(configuration: &WKWebViewConfiguration) -> Self {
        // SAFETY: The configuration and its retained objects belong to the main thread.
        unsafe {
            Self {
                process_pool: configuration.processPool(),
            }
        }
    }

    pub(crate) fn configuration(&self) -> Retained<WKWebViewConfiguration> {
        // SAFETY: Both objects belong to the main thread. Each new root selects its own store.
        unsafe {
            let configuration = WKWebViewConfiguration::new(self.process_pool.mtm());
            configuration.setProcessPool(&self.process_pool);
            configuration
        }
    }
}
