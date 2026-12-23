//! One lower DirectComposition target per parent. WebView2 supplies the pixels.
use super::{
    error,
    native::{wait_for_completion, Controller},
    HostError, Store,
};
use crate::input::{PointerButton, PointerButtonAction, PointerInputEvent, PointerScrollMode};
use std::{
    cell::Cell,
    collections::HashMap,
    rc::{Rc, Weak},
};
use webview2_com::{
    CreateCoreWebView2CompositionControllerCompletedHandler, Microsoft::Web::WebView2::Win32::*,
};
use windows::{
    core::Interface,
    Win32::{
        Foundation::{E_POINTER, HWND, POINT, RECT},
        Graphics::DirectComposition::{
            DCompositionCreateDevice2, IDCompositionDesktopDevice, IDCompositionTarget,
            IDCompositionVisual2,
        },
        UI::WindowsAndMessaging::WHEEL_DELTA,
    },
};

#[derive(Default)]
pub(super) struct Targets(HashMap<isize, Weak<Target>>);

struct Target {
    device: IDCompositionDesktopDevice,
    _target: IDCompositionTarget,
    root: IDCompositionVisual2,
}

impl Target {
    /// # Safety
    /// The parent must be a live window on this thread for the target's lifetime.
    unsafe fn new(parent: HWND) -> windows::core::Result<Self> {
        // No rendering device is needed: this tree creates visuals, never surfaces.
        unsafe {
            let device: IDCompositionDesktopDevice = DCompositionCreateDevice2(None)?;
            let target = device.CreateTargetForHwnd(parent, false)?;
            let root = device.CreateVisual()?;
            target.SetRoot(&root)?;
            Ok(Self {
                device,
                _target: target,
                root,
            })
        }
    }
}

impl Targets {
    pub fn open(
        &mut self,
        parent: HWND,
        env: &ICoreWebView2Environment,
        store: Option<&Store>,
    ) -> Result<Visual, HostError> {
        self.0.retain(|_, v| v.strong_count() != 0);
        let key = parent.0 as isize;
        let target = match self.0.get(&key).and_then(Weak::upgrade) {
            Some(target) => target,
            None => {
                // The caller checked the HWND belongs to this UI thread.
                let target = Rc::new(unsafe { Target::new(parent) }.map_err(|e| {
                    error(format!(
                        "WebView2 lower composition target unavailable: {e}"
                    ))
                })?);
                self.0.insert(key, Rc::downgrade(&target));
                target
            }
        };
        let (controller, composition) = open_controller(parent, env, store)?;
        let visual = unsafe { target.device.CreateVisual() }.map_err(error)?;
        let page = Visual {
            controller,
            composition,
            target,
            visual,
            buttons: Default::default(),
            wheel_remainder: [0.; 2],
        };
        unsafe {
            // With no reference visual, false places the page above all siblings.
            page.target
                .root
                .AddVisual(&page.visual, false, None)
                .map_err(error)?;
            page.composition
                .SetRootVisualTarget(&page.visual)
                .map_err(error)?;
        }
        Ok(page)
    }
}

pub(super) fn open_controller(
    parent: HWND,
    env: &ICoreWebView2Environment,
    store: Option<&Store>,
) -> Result<(Controller, ICoreWebView2CompositionController), HostError> {
    let result = Rc::new(Cell::new(None));
    let slot = result.clone();
    let handler = CreateCoreWebView2CompositionControllerCompletedHandler::create(Box::new(
        move |status, composition| {
            slot.set(Some(status.and_then(|_| {
                let composition = composition.ok_or(E_POINTER)?;
                // A late completion after WM_QUIT must close its own controller.
                Ok((Controller(composition.cast()?), composition))
            })));
            Ok(())
        },
    ));
    unsafe {
        if let Some(store) = store {
            env.cast::<ICoreWebView2Environment10>()
                .map_err(error)?
                .CreateCoreWebView2CompositionControllerWithOptions(
                    parent,
                    &store.options,
                    &handler,
                )
        } else {
            env.cast::<ICoreWebView2Environment3>()
                .map_err(error)?
                .CreateCoreWebView2CompositionController(parent, &handler)
        }
    }
    .map_err(error)?;
    wait_for_completion(&result)
}

pub(super) struct Visual {
    pub controller: Controller,
    pub composition: ICoreWebView2CompositionController,
    target: Rc<Target>,
    visual: IDCompositionVisual2,
    buttons: COREWEBVIEW2_MOUSE_EVENT_VIRTUAL_KEYS,
    wheel_remainder: [f64; 2],
}

impl Drop for Visual {
    fn drop(&mut self) {
        // Disconnect even on partial attachment. The controller closes after this.
        unsafe {
            let _ = self.composition.SetRootVisualTarget(None);
            let _ = self.target.root.RemoveVisual(&self.visual);
            let _ = self.target.device.Commit();
        }
    }
}

impl Visual {
    pub fn place(&self, x: i32, y: i32, width: i32, height: i32) -> Result<(), HostError> {
        // WebView2 uses parent-relative bounds for native UI. The visual places the pixels.
        unsafe {
            self.controller
                .0
                .SetBounds(RECT {
                    left: x,
                    top: y,
                    right: x + width,
                    bottom: y + height,
                })
                .map_err(error)?;
            self.controller
                .0
                .NotifyParentWindowPositionChanged()
                .map_err(error)?;
            self.visual.SetOffsetX2(x as f32).map_err(error)?;
            self.visual.SetOffsetY2(y as f32).map_err(error)?;
            self.target.device.Commit().map_err(error)
        }
    }

    pub fn send(&mut self, event: PointerInputEvent) -> Result<(), HostError> {
        let point = match event {
            PointerInputEvent::Moved { x, y }
            | PointerInputEvent::Button { x, y, .. }
            | PointerInputEvent::Wheel { x, y, .. } => {
                let coordinate = |v: f32| {
                    let n = v.round();
                    if !n.is_finite() || n < i32::MIN as f32 || n >= -(i32::MIN as f32) {
                        return Err(error("invalid WebView2 mouse coordinate"));
                    }
                    Ok(n as i32)
                };
                POINT {
                    x: coordinate(x)?,
                    y: coordinate(y)?,
                }
            }
            PointerInputEvent::LeftViewport => POINT::default(),
        };
        let send = |kind, keys, data| {
            unsafe { self.composition.SendMouseInput(kind, keys, data, point) }.map_err(error)
        };
        match event {
            PointerInputEvent::Moved { .. } => {
                send(COREWEBVIEW2_MOUSE_EVENT_KIND_MOVE, self.buttons, 0)
            }
            PointerInputEvent::LeftViewport => send(
                COREWEBVIEW2_MOUSE_EVENT_KIND_LEAVE,
                COREWEBVIEW2_MOUSE_EVENT_VIRTUAL_KEYS_NONE,
                0,
            ),
            PointerInputEvent::Button { action, button, .. } => {
                let (flag, down, up, data) = match button {
                    PointerButton::Primary => (
                        COREWEBVIEW2_MOUSE_EVENT_VIRTUAL_KEYS_LEFT_BUTTON,
                        COREWEBVIEW2_MOUSE_EVENT_KIND_LEFT_BUTTON_DOWN,
                        COREWEBVIEW2_MOUSE_EVENT_KIND_LEFT_BUTTON_UP,
                        0,
                    ),
                    PointerButton::Secondary => (
                        COREWEBVIEW2_MOUSE_EVENT_VIRTUAL_KEYS_RIGHT_BUTTON,
                        COREWEBVIEW2_MOUSE_EVENT_KIND_RIGHT_BUTTON_DOWN,
                        COREWEBVIEW2_MOUSE_EVENT_KIND_RIGHT_BUTTON_UP,
                        0,
                    ),
                    PointerButton::Middle => (
                        COREWEBVIEW2_MOUSE_EVENT_VIRTUAL_KEYS_MIDDLE_BUTTON,
                        COREWEBVIEW2_MOUSE_EVENT_KIND_MIDDLE_BUTTON_DOWN,
                        COREWEBVIEW2_MOUSE_EVENT_KIND_MIDDLE_BUTTON_UP,
                        0,
                    ),
                    PointerButton::Back | PointerButton::Forward => {
                        let (flag, data) = if button == PointerButton::Back {
                            (COREWEBVIEW2_MOUSE_EVENT_VIRTUAL_KEYS_X_BUTTON1, 1)
                        } else {
                            (COREWEBVIEW2_MOUSE_EVENT_VIRTUAL_KEYS_X_BUTTON2, 2)
                        };
                        (
                            flag,
                            COREWEBVIEW2_MOUSE_EVENT_KIND_X_BUTTON_DOWN,
                            COREWEBVIEW2_MOUSE_EVENT_KIND_X_BUTTON_UP,
                            data,
                        )
                    }
                    PointerButton::Other(_) => {
                        return Err(error("unsupported WebView2 mouse button"))
                    }
                };
                let (kind, buttons) = match action {
                    PointerButtonAction::Pressed => (down, self.buttons | flag),
                    PointerButtonAction::Released => (up, self.buttons & !flag),
                };
                send(kind, buttons, data)?;
                self.buttons = buttons;
                Ok(())
            }
            PointerInputEvent::Wheel {
                delta_x,
                delta_y,
                mode,
                ..
            } => {
                // Positive horizontal input scrolls left. Win32's positive direction is right.
                let (dx, rx) = wheel(-delta_x, mode, self.wheel_remainder[0])?;
                let (dy, ry) = wheel(delta_y, mode, self.wheel_remainder[1])?;
                if dy != 0 {
                    send(COREWEBVIEW2_MOUSE_EVENT_KIND_WHEEL, self.buttons, dy as u32)?;
                }
                self.wheel_remainder[1] = ry;
                if dx != 0 {
                    send(
                        COREWEBVIEW2_MOUSE_EVENT_KIND_HORIZONTAL_WHEEL,
                        self.buttons,
                        dx as u32,
                    )?;
                }
                self.wheel_remainder[0] = rx;
                Ok(())
            }
        }
    }
}

// SendMouseInput takes integer wheel units. Keep sub-unit trackpad motion
// for the next event instead of losing every small delta to rounding.
fn wheel(delta: f64, mode: PointerScrollMode, remainder: f64) -> Result<(i32, f64), HostError> {
    let units = match mode {
        PointerScrollMode::Lines => f64::from(WHEEL_DELTA),
        PointerScrollMode::Pixels => f64::from(WHEEL_DELTA) / 100.,
    };
    let total = delta * units + remainder;
    let n = total.round();
    if !n.is_finite() || n < i32::MIN as f64 || n > i32::MAX as f64 {
        return Err(error("invalid WebView2 wheel delta"));
    }
    Ok((n as i32, total - n))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fine_wheel_motion_accumulates_in_native_units() {
        let mut remainder = 0.;
        let mut sum = 0;
        for _ in 0..400 {
            let (delta, rest) = wheel(-0.25, PointerScrollMode::Pixels, remainder).unwrap();
            sum += delta;
            remainder = rest;
        }
        assert_eq!(sum, wheel(-1., PointerScrollMode::Lines, 0.).unwrap().0);
        assert!(wheel(f64::NAN, PointerScrollMode::Lines, 0.).is_err());
    }
}
