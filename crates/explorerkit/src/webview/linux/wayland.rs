use std::{
    cell::{Cell, RefCell},
    fmt::Display,
    rc::Rc,
};

use gtk::{
    gdk, gdk_pixbuf,
    glib::{self, translate::*},
    prelude::*,
};
use webkit2gtk::{WebView, WebViewExt};

use crate::{
    host::HostError,
    input::{
        HostInputEvent, KeyboardInputEvent, KeyboardInputKey, KeyboardInputState, KeyboardNamedKey,
        PointerButton, PointerButtonAction, PointerInputEvent, PointerScrollMode,
    },
    surface::SurfaceFrameImage,
    HostSurface, SurfaceViewport, WebViewHandle,
};

mod ime;

use ime::HostInputMethod;

pub(super) type FrameSink =
    dyn FnMut(WebViewHandle, &HostSurface, SurfaceViewport, SurfaceFrameImage);

pub(super) struct WaylandSlot {
    pub(super) widget: gtk::OffscreenWindow,
    surface: Option<(HostSurface, SurfaceViewport)>,
    damaged: Rc<Cell<bool>>,
    focused: bool,
    ime: Option<HostInputMethod>,
    buttons: gdk::ModifierType,
    pointer: (f64, f64),
}

impl WaylandSlot {
    pub(super) fn new() -> Self {
        let widget = gtk::OffscreenWindow::new();
        let damaged = Rc::new(Cell::new(false));
        let notify = damaged.clone();
        widget.connect_damage_event(move |_, _| {
            notify.set(true);
            false
        });
        Self {
            widget,
            surface: None,
            damaged,
            focused: false,
            ime: None,
            buttons: gdk::ModifierType::empty(),
            pointer: (0.0, 0.0),
        }
    }

    pub(super) fn attach(
        &mut self,
        page: &WebView,
        surface: &HostSurface,
        viewport: SurfaceViewport,
    ) -> Result<(), HostError> {
        self.size_page(page, viewport)?;
        self.surface = Some((surface.clone(), viewport));
        self.widget.show_all();
        Ok(())
    }

    pub(super) fn resize(
        &mut self,
        page: &WebView,
        viewport: SurfaceViewport,
    ) -> Result<(), HostError> {
        self.size_page(page, viewport)?;
        let (_, current) = self
            .surface
            .as_mut()
            .ok_or_else(|| error("no attached surface"))?;
        *current = viewport;
        Ok(())
    }

    fn size_page(&self, page: &WebView, viewport: SurfaceViewport) -> Result<(), HostError> {
        let (width, height) = logical_size(viewport)?;
        page.set_size_request(width, height);
        self.widget.queue_draw();
        // Wait for damage after allocation before sampling the new viewport.
        if self.surface.as_ref().is_none_or(|(_, previous)| {
            previous.size != viewport.size || previous.scale_factor != viewport.scale_factor
        }) {
            self.damaged.set(false);
        }
        Ok(())
    }

    pub(super) fn detach(&mut self, page: &WebView) {
        if self.focused {
            self.set_focus(page, false);
        }
        self.buttons = gdk::ModifierType::empty();
        self.surface = None;
        self.damaged.set(false);
        self.widget.hide();
    }

    pub(super) fn present(&self, view: WebViewHandle, sink: &RefCell<FrameSink>) {
        let Some((surface, viewport)) = &self.surface else {
            return;
        };
        if !self.damaged.get() {
            return;
        }
        let Some(pixbuf) = self.widget.pixbuf() else {
            return;
        };
        let Ok(logical) = logical_size(*viewport) else {
            return;
        };
        if (pixbuf.width(), pixbuf.height()) != logical {
            return;
        }
        let width = viewport.size.width as i32;
        let height = viewport.size.height as i32;
        let pixbuf = if logical == (width, height) {
            pixbuf
        } else {
            let Some(scaled) = pixbuf.scale_simple(width, height, gdk_pixbuf::InterpType::Bilinear)
            else {
                return;
            };
            scaled
        };
        self.damaged.set(false);
        let pixels = pixbuf.read_pixel_bytes();
        let stride = pixbuf.rowstride() as usize;
        let channels = pixbuf.n_channels() as usize;
        let mut rgba = Vec::with_capacity(width as usize * height as usize * 4);
        for row in pixels.chunks(stride) {
            for pixel in row[..width as usize * channels].chunks_exact(channels) {
                rgba.extend_from_slice(pixel);
                if channels == 3 {
                    rgba.push(255);
                }
            }
        }
        (sink.borrow_mut())(
            view,
            surface,
            *viewport,
            SurfaceFrameImage::from_rgba(width as u32, height as u32, rgba),
        );
    }

    pub(super) fn dispatch(
        &mut self,
        page: &WebView,
        event: &HostInputEvent,
    ) -> Result<(), HostError> {
        let (_, viewport) = self
            .surface
            .as_ref()
            .ok_or_else(|| error("no attached surface"))?;
        match event {
            HostInputEvent::Focus { is_focused } => self.set_focus(page, *is_focused),
            HostInputEvent::Pointer(input) => self.dispatch_pointer(page, *input, *viewport)?,
            HostInputEvent::Keyboard(input) => self.dispatch_key(page, input)?,
            HostInputEvent::ImeCommit { text } => {
                self.check_ime_text(text)?;
                if text.is_empty() {
                    return Ok(());
                }
                let context = page
                    .input_method_context()
                    .ok_or_else(|| error("the Wayland view has no input method context"))?;
                context.emit_by_name::<()>("committed", &[text]);
                self.finish_preedit();
            }
            HostInputEvent::ImePreedit { text, cursor_utf16 } => {
                self.check_ime_text(text)?;
                if *cursor_utf16 as usize > text.encode_utf16().count() {
                    return Err(error("IME cursor is outside the preedit text"));
                }
                if text.is_empty() {
                    self.finish_preedit();
                } else {
                    self.ime
                        .get_or_insert_with(|| HostInputMethod::new(page))
                        .update_preedit(text, *cursor_utf16);
                }
            }
            HostInputEvent::ImeCancel => self.finish_preedit(),
        }
        Ok(())
    }

    fn check_ime_text(&self, text: &str) -> Result<(), HostError> {
        if !self.focused {
            return Err(error("IME input requires a focused view"));
        }
        if text.contains('\0') {
            return Err(error("IME text contains a NUL character"));
        }
        Ok(())
    }

    fn finish_preedit(&self) {
        if let Some(ime) = &self.ime {
            ime.finish_preedit();
        }
    }

    fn set_focus(&mut self, page: &WebView, focused: bool) {
        if self.focused == focused {
            return;
        }
        self.focused = focused;
        if focused {
            page.grab_focus();
        } else {
            self.finish_preedit();
        }
        if let Some(window) = page.window() {
            let mut event = event_for(gdk::EventType::FocusChange, &window);
            let native: *mut gdk::ffi::GdkEvent = event.to_glib_none_mut().0;
            // SAFETY: The focus variant was allocated above and owns the window reference.
            unsafe { (*native).focus_change.in_ = i16::from(focused) };
            page.send_focus_change(&event);
        }
    }

    fn dispatch_pointer(
        &mut self,
        page: &WebView,
        input: PointerInputEvent,
        viewport: SurfaceViewport,
    ) -> Result<(), HostError> {
        let (window, seat) = input_target(page)?;
        let pointer = seat
            .pointer()
            .ok_or_else(|| error("GTK seat has no pointer"))?;
        let state = self.buttons.bits();
        let time = event_time();
        let (width, height) = logical_size(viewport)?;
        let logical = |x: f32, y: f32| {
            (
                f64::from(x) * f64::from(width) / f64::from(viewport.size.width),
                f64::from(y) * f64::from(height) / f64::from(viewport.size.height),
            )
        };
        match input {
            PointerInputEvent::Button {
                action,
                button,
                x,
                y,
            } => {
                let (button, mask) = match button {
                    PointerButton::Primary => (1, gdk::ModifierType::BUTTON1_MASK),
                    PointerButton::Middle => (2, gdk::ModifierType::BUTTON2_MASK),
                    PointerButton::Secondary => (3, gdk::ModifierType::BUTTON3_MASK),
                    PointerButton::Back => (8, gdk::ModifierType::empty()),
                    PointerButton::Forward => (9, gdk::ModifierType::empty()),
                    PointerButton::Other(_) => return Err(error("unsupported pointer button")),
                };
                let pressed = action == PointerButtonAction::Pressed;
                let kind = if pressed {
                    gdk::EventType::ButtonPress
                } else {
                    gdk::EventType::ButtonRelease
                };
                let (x, y) = logical(x, y);
                self.pointer = (x, y);
                let mut event = event_for(kind, &window);
                let native: *mut gdk::ffi::GdkEvent = event.to_glib_none_mut().0;
                // SAFETY: Both button event types use the button variant.
                unsafe {
                    let button_event = &mut (*native).button;
                    button_event.time = time;
                    button_event.button = button;
                    button_event.state = state;
                    button_event.x = x;
                    button_event.y = y;
                    button_event.x_root = x;
                    button_event.y_root = y;
                }
                self.buttons.set(mask, pressed);
                deliver(event, &pointer);
            }
            PointerInputEvent::Moved { x, y } => {
                let (x, y) = logical(x, y);
                self.pointer = (x, y);
                let mut event = event_for(gdk::EventType::MotionNotify, &window);
                let native: *mut gdk::ffi::GdkEvent = event.to_glib_none_mut().0;
                // SAFETY: MotionNotify uses the motion variant.
                unsafe {
                    let motion = &mut (*native).motion;
                    motion.time = time;
                    motion.state = state;
                    motion.x = x;
                    motion.y = y;
                    motion.x_root = x;
                    motion.y_root = y;
                }
                deliver(event, &pointer);
            }
            PointerInputEvent::LeftViewport => {
                let (x, y) = self.pointer;
                let mut event = event_for(gdk::EventType::LeaveNotify, &window);
                let native: *mut gdk::ffi::GdkEvent = event.to_glib_none_mut().0;
                // SAFETY: LeaveNotify uses the crossing variant.
                unsafe {
                    let crossing = &mut (*native).crossing;
                    crossing.time = time;
                    crossing.state = state;
                    crossing.mode = gdk::ffi::GDK_CROSSING_NORMAL;
                    crossing.detail = gdk::ffi::GDK_NOTIFY_NONLINEAR;
                    crossing.x = x;
                    crossing.y = y;
                    crossing.x_root = x;
                    crossing.y_root = y;
                }
                deliver(event, &pointer);
            }
            PointerInputEvent::Wheel {
                delta_x,
                delta_y,
                mode,
                x,
                y,
            } => {
                let (x, y) = logical(x, y);
                self.pointer = (x, y);
                let (delta_x, delta_y) = match mode {
                    PointerScrollMode::Lines => (delta_x, delta_y),
                    PointerScrollMode::Pixels => {
                        // The GTK 3 backend uses a viewport-sized step per axis in
                        // WebKit's Scrollbar::pixelsPerLineStep.
                        let scale = f64::from(viewport.scale_factor);
                        let ticks = |delta: f64, logical_size: i32| {
                            let pixels_per_tick = f64::from(logical_size).powf(2.0 / 3.0).trunc();
                            delta / scale / pixels_per_tick
                        };
                        (ticks(delta_x, width), ticks(delta_y, height))
                    }
                };
                let mut event = event_for(gdk::EventType::Scroll, &window);
                let native: *mut gdk::ffi::GdkEvent = event.to_glib_none_mut().0;
                // SAFETY: Scroll uses the scroll variant.
                unsafe {
                    let scroll = &mut (*native).scroll;
                    scroll.time = time;
                    scroll.state = state;
                    scroll.direction = gdk::ffi::GDK_SCROLL_SMOOTH;
                    scroll.x = x;
                    scroll.y = y;
                    scroll.x_root = x;
                    scroll.y_root = y;
                    // GDK and the host input API use opposite wheel directions.
                    scroll.delta_x = -delta_x;
                    scroll.delta_y = -delta_y;
                }
                deliver(event, &pointer);
            }
        }
        Ok(())
    }

    fn dispatch_key(&self, page: &WebView, input: &KeyboardInputEvent) -> Result<(), HostError> {
        if !self.focused {
            return Err(error("keyboard input requires a focused view"));
        }
        if input.is_composing {
            return Err(error(
                "send IME composition through the input method events",
            ));
        }
        let key = logical_key(&input.key)?;
        let (window, seat) = input_target(page)?;
        let device = seat
            .keyboard()
            .ok_or_else(|| error("GTK seat has no keyboard"))?;
        let kind = match input.state {
            KeyboardInputState::Pressed => gdk::EventType::KeyPress,
            KeyboardInputState::Released => gdk::EventType::KeyRelease,
        };
        let mut event = event_for(kind, &window);
        let mut buffer = [0; 4];
        let text = key
            .to_unicode()
            .map_or("", |character| character.encode_utf8(&mut buffer));
        let native: *mut gdk::ffi::GdkEvent = event.to_glib_none_mut().0;
        // SAFETY: The key variant was allocated above. GDK frees the GLib-owned string.
        unsafe {
            let key_event = &mut (*native).key;
            key_event.time = event_time();
            key_event.keyval = *key;
            key_event.length = text.len() as i32;
            key_event.string = glib::ffi::g_strndup(text.as_ptr().cast(), text.len());
        }
        // The portable event has no physical code. Leave GDK's hardware keycode unset.
        deliver(event, &device);
        Ok(())
    }
}

impl Drop for WaylandSlot {
    fn drop(&mut self) {
        // The slot owns the offscreen widget and the page in it.
        unsafe { self.widget.destroy() };
    }
}

fn logical_size(viewport: SurfaceViewport) -> Result<(i32, i32), HostError> {
    let scale = f64::from(viewport.scale_factor);
    let axis = |pixels: u32| {
        let size = (f64::from(pixels) / scale).round().max(1.0);
        if pixels != 0 && pixels <= i32::MAX as u32 / 4 && size <= f64::from(i32::MAX) {
            Some(size as i32)
        } else {
            None
        }
    };
    if let (true, Some(width), Some(height)) = (
        scale.is_finite() && scale > 0.0,
        axis(viewport.size.width),
        axis(viewport.size.height),
    ) {
        Ok((width, height))
    } else {
        Err(error("invalid Wayland viewport dimensions or scale"))
    }
}

fn logical_key(key: &KeyboardInputKey) -> Result<gdk::keys::Key, HostError> {
    use gdk::keys::constants;
    let native = match key {
        KeyboardInputKey::Character(text) => {
            let mut chars = text.chars();
            let c = chars
                .next()
                .filter(|c| !c.is_control())
                .ok_or_else(|| error("keyboard input requires a character"))?;
            if chars.next().is_some() {
                return Err(error("multi-character key input is unsupported"));
            }
            gdk::keys::Key::from_unicode(c)
        }
        KeyboardInputKey::Named(key) => match key {
            KeyboardNamedKey::Backspace => constants::BackSpace,
            KeyboardNamedKey::Delete => constants::Delete,
            KeyboardNamedKey::Enter => constants::Return,
            KeyboardNamedKey::Tab => constants::Tab,
            KeyboardNamedKey::Escape => constants::Escape,
            KeyboardNamedKey::Space => constants::space,
            KeyboardNamedKey::ArrowLeft => constants::Left,
            KeyboardNamedKey::ArrowRight => constants::Right,
            KeyboardNamedKey::ArrowUp => constants::Up,
            KeyboardNamedKey::ArrowDown => constants::Down,
        },
    };
    Ok(native)
}

fn input_target(page: &WebView) -> Result<(gdk::Window, gdk::Seat), HostError> {
    let window = page
        .window()
        .and_then(|window| window_for_widget(window, page))
        .ok_or_else(|| error("the Wayland view has no GTK input window"))?;
    let seat = page
        .display()
        .default_seat()
        .ok_or_else(|| error("GTK display has no seat"))?;
    Ok((window, seat))
}

fn window_for_widget(window: gdk::Window, page: &WebView) -> Option<gdk::Window> {
    let mut owner = std::ptr::null_mut();
    // SAFETY: This only reads an identity set by GTK; it does not dereference the user data.
    unsafe { gdk::ffi::gdk_window_get_user_data(window.to_glib_none().0, &mut owner) };
    if owner == page.as_ptr().cast() {
        return Some(window);
    }
    window
        .children()
        .into_iter()
        .find_map(|child| window_for_widget(child, page))
}

fn event_for(kind: gdk::EventType, window: &gdk::Window) -> gdk::Event {
    // SAFETY: GDK allocates the selected event. Its common header owns one window reference.
    unsafe {
        let mut event: gdk::Event = from_glib_full(gdk::ffi::gdk_event_new(kind.into_glib()));
        let native: *mut gdk::ffi::GdkEvent = event.to_glib_none_mut().0;
        let any = &mut (*native).any;
        any.window = window.clone().into_glib_ptr();
        any.send_event = 1;
        event
    }
}

fn deliver(mut event: gdk::Event, device: &gdk::Device) {
    event.set_device(Some(device));
    event.set_source_device(Some(device));
    gtk::main_do_event(&mut event);
}

fn event_time() -> u32 {
    (glib::monotonic_time() / 1000) as u32
}

pub(super) fn error(message: impl Display) -> HostError {
    HostError::new(format!("Linux Wayland WebKitGTK: {message}"))
}
