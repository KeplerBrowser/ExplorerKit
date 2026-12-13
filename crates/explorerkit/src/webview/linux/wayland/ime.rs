use std::{cell::RefCell, mem::MaybeUninit, os::raw::c_char, ptr, sync::OnceLock};

use gtk::glib::{self, prelude::*, translate::*};
use webkit2gtk::{ffi, InputMethodContext, WebView, WebViewExt};

pub(super) struct HostInputMethod(InputMethodContext);

struct Preedit {
    text: String,
    cursor_utf16: u32,
}

type PreeditState = RefCell<Option<Preedit>>;

impl HostInputMethod {
    pub(super) fn new(page: &WebView) -> Self {
        let context = glib::Object::with_type(context_type())
            .downcast::<InputMethodContext>()
            .expect("host input method is a WebKit input method context");
        // SAFETY: This context stores only PreeditState under this key.
        unsafe { context.set_qdata(state_key(), PreeditState::default()) };
        page.set_input_method_context(Some(&context));
        Self(context)
    }

    pub(super) fn update_preedit(&self, text: &str, cursor_utf16: u32) {
        let state = state(&self.0).expect("host input method has preedit state");
        let previous = state.replace(Some(Preedit {
            text: text.to_owned(),
            cursor_utf16,
        }));
        if previous.is_none() {
            self.0.emit_by_name::<()>("preedit-started", &[]);
        }
        self.0.emit_by_name::<()>("preedit-changed", &[]);
    }

    pub(super) fn finish_preedit(&self) {
        let state = state(&self.0).expect("host input method has preedit state");
        if state.take().is_some() {
            self.0.emit_by_name::<()>("preedit-finished", &[]);
        }
    }
}

fn state_key() -> glib::Quark {
    glib::Quark::from_str("explorerkit-wayland-input-method-preedit")
}

fn state(context: &InputMethodContext) -> Option<&PreeditState> {
    // SAFETY: The data is initialized as PreeditState and never replaced or removed.
    // It stays allocated as long as the context.
    unsafe {
        context
            .qdata::<PreeditState>(state_key())
            .map(|state| state.as_ref())
    }
}

fn context_type() -> glib::Type {
    static TYPE: OnceLock<glib::Type> = OnceLock::new();
    // SAFETY: The WebKit context is a static GObject type. This subtype keeps its
    // class and instance layout, with per-instance data held by GObject.
    *TYPE.get_or_init(|| unsafe {
        let parent = InputMethodContext::static_type().into_glib();
        let mut query = MaybeUninit::uninit();
        glib::gobject_ffi::g_type_query(parent, query.as_mut_ptr());
        let query = query.assume_init();
        from_glib(glib::gobject_ffi::g_type_register_static_simple(
            parent,
            c"ExplorerKitWaylandInputMethodContext".as_ptr(),
            query.class_size,
            Some(init_class),
            query.instance_size,
            None,
            0,
        ))
    })
}

/// # Safety
///
/// `class` must point to the class structure of a `WebKitInputMethodContext`
/// subclass. GObject passes that when it initializes the registered type.
unsafe extern "C" fn init_class(class: glib::ffi::gpointer, _data: glib::ffi::gpointer) {
    // SAFETY: GObject calls this for a subclass of WebKitInputMethodContext.
    let class = unsafe { &mut *class.cast::<ffi::WebKitInputMethodContextClass>() };
    class.get_preedit = Some(get_preedit);
    class.reset = Some(clear_preedit);
    class.notify_focus_out = Some(clear_preedit);
}

/// # Safety
///
/// `context` must be a live `InputMethodContext`, and each non-null output
/// must be writable. The caller owns the returned GLib string.
unsafe extern "C" fn get_preedit(
    context: *mut ffi::WebKitInputMethodContext,
    text: *mut *mut c_char,
    underlines: *mut *mut glib::ffi::GList,
    cursor_offset: *mut u32,
) {
    // SAFETY: WebKit supplies a live instance and writable locations for non-null outputs.
    // The caller takes ownership of the GLib-allocated string.
    unsafe {
        let context: Borrowed<InputMethodContext> = from_glib_borrow(context);
        let preedit = state(&context).map(RefCell::borrow);
        let preedit = preedit.as_deref().and_then(Option::as_ref);
        if !text.is_null() {
            let value = preedit.map_or("", |preedit| preedit.text.as_str());
            *text = glib::ffi::g_strndup(value.as_ptr().cast(), value.len());
        }
        if !underlines.is_null() {
            *underlines = ptr::null_mut();
        }
        if !cursor_offset.is_null() {
            *cursor_offset = preedit.map_or(0, |preedit| preedit.cursor_utf16);
        }
    }
}

/// # Safety
///
/// `context` must be a live `InputMethodContext`.
unsafe extern "C" fn clear_preedit(context: *mut ffi::WebKitInputMethodContext) {
    // SAFETY: WebKit supplies a live instance and has already handled the editor reset.
    let context: Borrowed<InputMethodContext> = unsafe { from_glib_borrow(context) };
    if let Some(state) = state(&context) {
        state.take();
    }
}
