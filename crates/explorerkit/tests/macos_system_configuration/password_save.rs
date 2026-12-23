//! Rerun --password-save when changing registration, view lifetime or automation.
use super::*;
use explorerkit::{PasswordSaveDelegate, PasswordSaveError as Error, PasswordSaveRequest};

struct Decline;

impl PasswordSaveDelegate for Decline {
    fn request_password_save(&self, _: PasswordSaveRequest) {
        panic!("registration alone must never create an offer");
    }
}

pub(super) fn run(store: &NSUUID, parent: Retained<NSView>) {
    let options = MacOsViewHostOptions::new(
        SurfaceHostOptions::default(),
        WebKitDataStoreIdentifier(store.as_bytes()),
    );
    let host = MacOsViewHost::new(Parent(parent.clone()), options);
    #[cfg(all(
        feature = "webkit-automation",
        feature = "password-autosave",
        feature = "private-api"
    ))]
    let automation = host.webkit_automation();
    let mut runtime = Runtime::new(host);
    let session = runtime.create_session();
    let manager = || Some(Rc::new(Decline) as Rc<dyn PasswordSaveDelegate>);
    #[cfg(feature = "servo")]
    {
        let servo = runtime.create_webview(session).unwrap();
        assert_eq!(
            runtime.set_password_save_delegate(servo, manager()),
            Err(Error::Unsupported)
        );
        runtime.destroy_webview(servo).unwrap();
    }
    let view = runtime
        .create_webview_with_options(
            session,
            MacOsWebViewOptions::new(MacOsWebViewKind::SystemWebView),
        )
        .unwrap();
    let supported = cfg!(all(feature = "password-autosave", feature = "private-api"))
        && NSProcessInfo::processInfo()
            .operatingSystemVersion()
            .majorVersion
            >= 27;
    assert_eq!(
        runtime.set_password_save_delegate(view, manager()),
        Err(if supported {
            Error::NotReady
        } else {
            Error::Unsupported
        })
    );
    let viewport = SurfaceViewport::new(SurfaceSize::new(640, 480), 1.0);
    runtime
        .attach_surface_with_viewport(view, HostSurface::new("review"), viewport)
        .unwrap();
    await_load(&mut runtime, view);
    if !supported {
        assert_eq!(
            runtime.set_password_save_delegate(view, manager()),
            Err(Error::Unsupported)
        );
        runtime.destroy_webview(view).unwrap();
        println!("WebKit password save offers unavailable as expected");
        return;
    }
    #[cfg(all(feature = "password-autosave", feature = "private-api"))]
    {
        use objc2::msg_send;
        use objc2_foundation::NSObject;
        let native = last_native(&parent);
        assert!(!native.window().unwrap().isVisible());
        // SAFETY: These inert objects and the hidden view belong to the fixture.
        // The production registration must never displace another native client.
        let owner =
            || -> Option<Retained<NSObject>> { unsafe { msg_send![&*native, _inputDelegate] } };
        let replace = |object: Option<&NSObject>| unsafe {
            let _: () = msg_send![&*native, _setInputDelegate: object];
        };
        assert!(owner().is_none());
        let sibling = runtime
            .create_webview_with_options(
                session,
                MacOsWebViewOptions::new(MacOsWebViewKind::SystemWebView),
            )
            .unwrap();
        runtime
            .attach_surface_with_viewport(sibling, HostSurface::new("sibling"), viewport)
            .unwrap();
        await_load(&mut runtime, sibling);
        let other = last_native(&parent);
        let occupied = NSObject::new();
        replace(Some(&occupied));
        assert_eq!(
            runtime.set_password_save_delegate(view, manager()),
            Err(Error::Busy)
        );
        assert!(std::ptr::eq(&*owner().unwrap(), &*occupied));
        replace(None);
        runtime.set_password_save_delegate(view, manager()).unwrap();
        assert!(owner().is_some());
        // SAFETY: This is the other fixture-owned live view on the AppKit thread.
        let peer: Option<Retained<NSObject>> = unsafe { msg_send![&*other, _inputDelegate] };
        assert!(peer.is_none());
        #[cfg(feature = "webkit-automation")]
        {
            assert!(automation.set_view_automation(view, true).is_err());
            automation.set_view_automation(sibling, true).unwrap();
            assert_eq!(
                runtime.set_password_save_delegate(sibling, manager()),
                Err(Error::Unsupported)
            );
        }
        replace(Some(&occupied));
        runtime.set_password_save_delegate(view, None).unwrap();
        assert!(std::ptr::eq(&*owner().unwrap(), &*occupied));
        replace(None);
        runtime.set_password_save_delegate(view, manager()).unwrap();
        runtime.detach_surface(view).unwrap();
        assert!(owner().is_none());
        runtime.destroy_webview(sibling).unwrap();
    }
    runtime.destroy_webview(view).unwrap();
    assert_eq!(
        runtime.set_password_save_delegate(view, manager()),
        Err(Error::UnknownWebView)
    );
    println!("WebKit password save registration and lifetime passed");
}
