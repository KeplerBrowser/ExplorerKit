# Desktop (Rust)

A native Rust app can embed Servo or use its platform's system web view
through the `explorerkit` crate. Your app keeps its window, event loop,
and layout. ExplorerKit draws pages into the surface you provide.

| OS | Status |
| --- | --- |
| macOS | Tested: whole windows, child views in a layout, several views, GPU frame export, and system WebKit views |
| Windows | [WebView2 in an app-owned window](#open-an-ordinary-windows-page-with-webview2). Servo should build through `winit`, but is not verified: no CI or recorded build yet. |
| Linux | [WebKitGTK in an app-owned X11 window](#embed-a-webkitgtk-page-on-linux-x11) or [composited on Wayland](#composite-webkitgtk-on-native-wayland), and [Servo beside it in one runtime](#use-servo-and-webkitgtk-in-one-linux-runtime) |

## Add ExplorerKit with Servo

ExplorerKit is not on crates.io yet. Depend on it by path or Git, with the
`servo` feature:

```toml
[dependencies]
explorerkit = { path = "../ExplorerKit/crates/explorerkit", features = ["servo"] }
```

The examples also apply the repository's `tikv-jemalloc-sys` patch so their
Servo graph matches the workspace. Copy it from
`examples/desktop-winit/Cargo.toml` if you build the same way. See
[Dependencies](../reference/dependencies.md).

Servo uses `rustls`. Call this once at startup so you don't depend on a
process-wide default being found:

```rust
let _ = explorerkit::runtime::ensure_default_rustls_crypto_provider();
```

If you need a different provider, call
`explorerkit::runtime::install_rustls_crypto_provider(...)` before creating any
surface or web view.

## Embed a Servo page in five steps

The [`desktop-winit`](../../examples/desktop-winit) example is the full,
working version of these steps.

**1. Give ExplorerKit your window.** Implement `SurfaceDelegate` and return a
`NativeSurface` built from your window's handles:

```rust
impl SurfaceDelegate for WinitSurface {
    type Frame<'a> = SurfaceFrame<'a>;

    fn render_target(
        &mut self,
        _surface: &HostSurface,
        _viewport: SurfaceViewport,
    ) -> Result<SurfaceTarget<'_>, SurfaceError> {
        let display = self.window.display_handle().map_err(|e| SurfaceError::new(e.to_string()))?;
        let window = self.window.window_handle().map_err(|e| SurfaceError::new(e.to_string()))?;
        Ok(NativeSurface::new(display, window).into())
    }
}
```

**2. Create the runtime.** Pass a waker that wakes your event loop, and a
clipboard:

```rust
let options = SurfaceHostOptions::new(waker, Rc::new(MemoryClipboard::default()));
let mut runtime = Runtime::new(SurfaceHost::new(WinitSurface { window }, options));
```

**3. Create a view, load a page, and attach the window:**

```rust
let session = runtime.create_session();
let view = runtime.create_webview(session)?;
runtime.load_url(view, "https://servo.org")?;
runtime.attach_surface_with_viewport(view, HostSurface::new("main"), viewport)?;
```

A `SurfaceViewport` carries the size in pixels and the scale factor, for
example `SurfaceViewport::new(SurfaceSize::new(w, h), scale)`.

**4. Drive it from your event loop.** Call `perform_updates` when woken and
on redraw, then handle events. Answer every navigation request, or the page
will wait:

```rust
runtime.perform_updates(view)?;
for event in runtime.drain_events() {
    match event.event {
        HostEvent::PageTitleChanged { title } => set_title(title),
        HostEvent::NavigationRequested { navigation_id, .. } => {
            runtime.resolve_navigation_request(event.webview, &navigation_id, true)?;
        }
        _ => {}
    }
}
```

Send input that belongs to the page with `runtime.dispatch_input_event(view,
HostInputEvent::...)`, using coordinates relative to the view. Send a new
viewport when the window resizes.

For Servo views, use `runtime.dispatch_keyboard_event(view, event)` to
forward an `explorerkit::input::KeyboardEvent` with the native key, code, and
modifiers. Forward modifier key presses and releases as well as the keys
pressed while a modifier is held. Use one dispatch method per key event.
Your app decides which keystrokes to keep for its own shortcuts. Servo
delivers forwarded keystrokes to the page and handles their default actions.

System web views receive keyboard input through the OS, including X11 for
WebKitGTK. The native keyboard forwarding method returns an error on those
views.

**5. Clean up.** Detach or destroy views before you close their native
windows. When your app is done with Servo for good, call `runtime.shutdown()`
on the thread that owns the engine (the main thread in these examples), before
you destroy windows or logging. Servo cannot restart in the same process.

The rules behind each step are in [Surfaces](../concepts/surfaces.md) and
[Runtime and views](../concepts/runtime.md).

## Open an ordinary Windows page with WebView2

Enable `system-webview` in your Windows dependency on `explorerkit`.
Before creating a WebView2 view, call `is_webview2_runtime_installed()` to
check for a machine-wide or current-user Evergreen registration. The query
only reads the Windows registry. It returns `Ok(false)` when Evergreen is
absent and reports registry read errors when it cannot establish whether
Evergreen is installed.

If Evergreen is missing, your app can obtain Microsoft's official bootstrapper
on demand or ship it with the app. Pass the absolute path to your trusted local
copy to `ensure_webview2_runtime(&path)` on a worker thread. This example uses a
copy beside the app executable.

```rust
use explorerkit::webview::windows::{ensure_webview2_runtime, is_webview2_runtime_installed};

if !is_webview2_runtime_installed()? {
    let bootstrapper = std::env::current_exe()?.with_file_name("MicrosoftEdgeWebview2Setup.exe");
    ensure_webview2_runtime(&bootstrapper)?;
}
```

The helper checks again before running the bootstrapper, waits for it to exit,
and verifies the registration after installation. The bootstrapper needs
internet access to download Evergreen. Run the
app with its usual user privileges for current-user setup. An elevated process
requests machine-wide setup. Microsoft's updater may promote a current-user
install to machine-wide. [Microsoft's Evergreen distribution guide](https://learn.microsoft.com/en-us/microsoft-edge/webview2/concepts/distribution#deploying-the-evergreen-webview2-runtime)

After setup succeeds, construct the host on the Win32 UI thread and keep
servicing that thread's message queue.

```rust
use explorerkit::{HostSurface, Runtime, webview::windows::WindowsWebView2Host};

let host = WindowsWebView2Host::new(
    move |slot| (slot.id() == "page").then_some(parent_hwnd),
    user_data_directory,
)?;
let mut runtime = Runtime::new(host);
let session = runtime.create_session();
let page = runtime.create_webview(session)?;
runtime.attach_surface_with_viewport(page, HostSurface::new("page"), viewport)?;
runtime.load_url(page, "https://example.com")?;
```

`parent_hwnd` is a `NonZeroIsize` holding your window's HWND.
Supply an absolute directory for WebView2 browsing data. Give
`update_surface_viewport` the slot origin and size in parent-relative physical
pixels after layout changes. By default, Win32 delivers input to the child. Call
`perform_all_updates` and drain events to receive URL, title and loading changes.
Answer each `NavigationRequested` with `resolve_navigation_request` and each
`SimpleDialogRequested` with `resolve_simple_dialog` on the originating view.
A pending decision holds that native request until you answer or destroy its
view. Navigation approval covers intercepted HTTP(S) document requests.
A host requiring approval before every navigation cannot obtain that guarantee
on Windows. A native page close delivers one `Closed` and retires the handle.
To close the page, call `destroy_webview(page)` while the parent is alive.
To reopen, create and attach a fresh view. Call `shutdown` at application exit.
See [Windows capabilities](../reference/capabilities.md#windows-webview2).

### Choose password storage for a named profile

Enable `system-webview` and `password-autofill` on Windows. Use this path
to offer [existing accounts](../reference/capabilities.md#password-autofill)
in your own picker. For accounts your app already manages, supply a trusted
provider. You can [add accounts manually](#manage-accounts-in-the-windows-vault)
to the built-in vault.

```rust
use explorerkit::passwords::PasswordProfile;
use explorerkit::Runtime;

let passwords = PasswordProfile::new(store, &app_data)?;
let host = host.with_password_profile(passwords.clone())?;
let mut runtime = Runtime::new(host);
let session = runtime.create_session();
let page = runtime.webview(session).website_store(store).create()?;
```

For custom storage, use `PasswordProfile::with_provider(store, &app_data, provider)?`.
Give each app a private directory outside the WebView2 data folder and
all web content directories. Reuse that directory and the same provider
for the same store on every launch. ExplorerKit records the choice on
first use. A conflict, damaged marker or provider failure stops the
operation. There is no automatic migration or fallback.

Register each store once on `WindowsWebView2Host`. Leave
`with_password_manager` unset on that host. Unregistered stores keep
their usual settings. Keep the profile handle for your UI.

By default the built-in vault [verifies the Windows user](../reference/capabilities.md#password-autofill)
before showing Fill choices and again before filling. If the user turns
off these checks in trusted settings, call
`passwords.set_fill_authentication_required(false)?`. Anyone at the
unlocked desktop can then choose and fill an account. The view's original
top-level window must still be in the foreground when you request labels
and when ExplorerKit sends the Fill to WebView2. Pass `true` to restore
verification. Changes apply to all clones and invalidate pending choices.
They cannot undo a write already sent to the page.

Reopening the profile restores the default. Apply the user's preference
each time you open it. Custom providers control their own authorization
and return `PasswordError::Unsupported` for this setting.

1. When the user asks to fill the active page, await
   `passwords.request_autofill(page)`. Keep pumping Win32 messages.
   An absent picker means no eligible form or account was found.
2. Show `picker.origin()` and the labels of `picker.choices()?` in your
   native picker. Drop the picker on dismissal or a change of active view.
3. Pass only the user's selection to `picker.fill(choice).await`. ExplorerKit
   checks the saved revision and target again under the current setting.
   The page can read filled values. Never retry a partial write automatically.

Supply custom storage as an `Arc<dyn PasswordProvider>`. Give each vault a
stable `id` of 1 to 128 ASCII letters, digits, dots, hyphens or underscores.
The provider owns authorization, encryption, keys and persistence. On each
worker-thread `load`, authorize the named store and exact HTTPS origin,
including its port. Return `Ok(None)` for missing records and an error for
denied access. Build `PasswordRecords::from_accounts` with a nonzero
16-byte revision and unique username and `zeroize::Zeroizing<String>`
password pairs. Change the revision whenever any record changes.
Keep unencrypted records out of UI callbacks, automation and logs.

### Manage accounts in the Windows vault

Use the built-in profile from your app's settings UI. No page or Fill
request is required. Pass a foreground top-level HWND as a
`std::num::NonZeroIsize` and a canonical HTTPS origin without a path or
trailing slash. Include a nondefault port. Keep pumping Win32 messages.

```rust
let accounts = passwords.accounts(window, "https://example.org").await?;
let origin = accounts.origin();
let usernames = accounts.labels();
```

Show the origin and usernames in trusted UI. After the user confirms one
action, call the matching method on that list. Wrap new passwords in
`zeroize::Zeroizing<String>`. The API never returns an existing password.

| User action | Call |
| --- | --- |
| Add an account | `accounts.add(username, password).await?` |
| Rename an account | `accounts.edit(username, new_username, None).await?` |
| Change a password | `accounts.edit(username, username, Some(password)).await?` |
| Delete an account | `accounts.delete(username).await?` |

Use exact, case-sensitive usernames. Each operation consumes the list.
Drop it to dismiss. Reload after a change or a stale result and ask the
user to confirm any retry. If you stop awaiting a write after its final
cancellation check, it may still complete.

### Choose a Windows password manager

Enable [the feature for your manager](../reference/crates.md#optional-system-view-scripts)
and choose it before creating the Runtime. To use a built-in vault or a
trusted provider for selected stores, [register a password profile](#choose-password-storage-for-a-named-profile).
For a host-wide manager, use `with_password_manager` as shown below.
Omitting both options preserves your existing [profiles and settings](../reference/capabilities.md#windows-webview2).

```rust
use explorerkit::webview::windows::{WindowsPasswordManager, WindowsWebView2Host};
use explorerkit::Runtime;

let host = WindowsWebView2Host::new(resolve_parent, user_data_directory)?
    .with_password_manager(WindowsPasswordManager::Host);
let mut runtime = Runtime::new(host);
```

Choose `WindowsPasswordManager::WebView2` to enable native password autosave.
WebView2 decides when to offer Save, Update and Fill. Your app receives no
password records or notifications about those decisions.

With `WindowsPasswordManager::Host`, your app owns storage and account selection.
Native password autosave must be off. If you want to [review a Fill](#review-a-windows-fill),
register your delegate before step 1.

1. When the user asks to fill, call `runtime.request_password_autofill(page)?`
   on the active view. Keep pumping Win32 messages while awaiting each result.
   Recognition returns no field values. `Ok(None)` means there is no unique
   match. `Ok(Some(request))` gives you a single-use choice.
2. Offer accounts from the active profile for the exact HTTPS origin in
   `request.origin()`, including the port. Drop the request on dismissal or
   a change of view or profile.
3. After the user selects or enters an account in your UI, check that
   `request.view()` is still active and await `request.fill(&username, &password)`
   once. The page can read the values immediately. Keep credentials out of
   logs and automation.

Exactly one login in the main HTTPS document must qualify. Both fields must
be visible and editable, share a [form owner](https://html.spec.whatwg.org/multipage/form-control-infrastructure.html#association-of-controls-and-forms)
and declare [autocomplete tokens](https://html.spec.whatwg.org/multipage/form-control-infrastructure.html#autofill).
Use `username` or `username webauthn` for the text or email field and
`current-password` for the password field. The form must target the same
origin and frame with POST. ExplorerKit rechecks the original document,
form, destination and fields before each write. It never submits the form.

Dropping the fill future cannot cancel a write. `Stale` means ExplorerKit wrote
neither field. With `Partial` or `Unknown`, the page may have received the password.
Never retry automatically, even if the result is lost.

#### Review a Windows Fill

With the user's permission, register your [password save delegate](../reference/capabilities.md#password-save-offers)
on the attached view before recognition. Call
`runtime.set_password_save_delegate(page, Some(manager))?`. After both writes
and their notifications complete, `perform_all_updates` delivers a one-use
`PasswordSaveRequest` while the view remains visible and current. It offers
the pair your app supplied to Fill. The offer does not establish submission
or a successful sign-in.

Queue the request for your trusted UI and return without re-entering the Runtime.
Check the active view, profile, store and exact origin. Use `matches_password`
to suppress unchanged offers. Drop the request on dismissal, ambiguity or error.
Ask the user to confirm **Save New** or **Update** for the exact record they
choose. Recheck the record and profile before calling `request.confirm` with
your storage callback. A Fill selection alone never authorizes an update.

Pass `None` to remove the delegate before changing profiles or locking the vault.
A delegate change, a new request, navigation or closing the view revokes
pending reviews. After revocation, comparison and confirmation return
`PasswordSaveError::Invalidated`.

### Handle shortcuts while a Windows page has focus

Register your bindings before you create the Runtime. This example queues
Ctrl+F and Ctrl+Shift+F for the app. It leaves other combinations, including
Ctrl+Alt, available to WebView2. AltGr can set both Ctrl and Alt.

```rust
let (send, pending) = std::sync::mpsc::channel();
let host = WindowsWebView2Host::new(resolve_parent, user_data_directory)?
    .with_accelerator_handler(move |view, key| {
        key.virtual_key == u32::from(b'F')
            && key.control && !key.alt && !key.windows
            && send.send((view, key.shift)).is_ok()
    });
let mut runtime = Runtime::new(host);
```

Decide immediately on the UI thread. WebView2 waits for your answer.
Do not call Runtime or pump messages inside the callback. After it returns,
drain `pending.try_iter()` in your message loop. Use the view handle to route
each action and the Shift flag to choose the command. Ignore actions for
views you have closed.

If you move focus to a native text field, the field receives subsequent input.
When you dismiss it, call `runtime.focus(view)?` to return to the same page.

### Draw over a Windows page

If your app draws a translucent menu above a page, opt into composition
before you create the Runtime.

```rust
let host = WindowsWebView2Host::new(resolve_parent, user_data_directory)?
    .with_composition();
let mut runtime = Runtime::new(host);
```

Resolve each surface to the HWND that receives mouse input. ExplorerKit
owns the [lower DirectComposition target](https://learn.microsoft.com/en-us/windows/win32/api/dcomp/nf-dcomp-idcompositiondevice-createtargetforhwnd)
on that window. Pages share the target in attachment order, newest on top.
Draw your UI in the upper target and leave the page area transparent.
You can keep your own device and visual tree. If the lower target is busy
or visual hosting is unavailable, attachment returns an error. Destroy the
last page to release the target.

Hit-test your UI first. For a page hit, subtract its viewport origin from
the client position and send the result in physical pixels. For example,
to forward a move to the selected page, use

```rust
use explorerkit::input::{HostInputEvent, PointerInputEvent};

runtime.dispatch_input_event(page, HostInputEvent::Pointer(
    PointerInputEvent::moved(local_x, local_y),
))?;
```

Send button presses and releases to the same page. Manage mouse capture
in the app and send `LeftViewport` when the pointer leaves the page or
enters your UI. Apply `HostEvent::CursorChanged` for the hovered page.
Custom cursor images fall back to the default cursor.
Positive wheel deltas scroll up or left. One line or
100 pixels maps to one wheel notch. WebView2 and the OS determine the
actual distance.

## Package WebKitGTK on Linux

On Linux, `system-webview` uses WebKitGTK. Declare WebKitGTK as a runtime
dependency in your app's Linux package so the package manager can install it
when needed. This applies to X11 and native Wayland.

## Embed a WebKitGTK page on Linux X11

Enable the `system-webview` feature on `explorerkit` and choose
`explorerkit::webview::linux::LinuxX11ViewHost` when creating the runtime. See
[Linux packaging](#package-webkitgtk-on-linux) for the runtime dependency.
On Debian, install `pkg-config`, `libgtk-3-dev`, `libx11-dev`, and
`libwebkit2gtk-4.1-dev` (2.38 or newer) to build. Install
`libwebkit2gtk-4.1-0` and its GTK 3 and X11 dependencies on the runtime
system. Run in an X11 session. If GTK would select a different backend,
launch the app with `GDK_BACKEND=x11`.

Create the host on the app's UI thread. Give it a resolver for the X11 window
ID of each surface. The visible parent may come from XCB or Xlib and must
belong to GTK's X11 display and screen. For one canvas, the app can capture
its parent ID.

```rust
let host = LinuxX11ViewHost::new(move |surface| {
    (surface.id() == "canvas").then_some(parent_xid)
})?;
let mut runtime = Runtime::new(host);
let session = runtime.create_session();
let view = runtime.create_webview(session)?;
runtime.attach_surface_with_viewport(view, HostSurface::new("canvas"), viewport)?;
runtime.load_url(view, "https://example.com")?;
```

Here `parent_xid` is a `NonZeroU32`. Pass the viewport origin and dimensions
in physical pixels relative to the parent. On layout change call
`update_surface_viewport`. X11 delivers pointer input to the child window. Call
`perform_all_updates` regularly on the UI thread to service GTK, even when the
app has no redraw pending. Call `drain_events` to read URL, title, and load
events. Detach or destroy the view before closing its parent window.

A page can close its own view with `window.close()` when the
[HTML rules](https://html.spec.whatwg.org/multipage/nav-history-apis.html#script-closable)
allow it, for example while its history has a single entry. The view then
reports `Closed`, its handle stops working, and its X11 slot is removed.
Create a fresh view to show a page there again.

WebKitGTK views without a store ID share cookies in a host. WebKitGTK saves persistent
cookies in `$XDG_DATA_HOME/<program>/explorerkit/cookies.sqlite`, using
`~/.local/share` when `XDG_DATA_HOME` is unset. The program name is GTK's
program name, normally the executable basename. WebKitGTK keeps using its
existing default location for local storage and other website data.

### Use separate sign-ins on Linux

On X11 and Wayland, choose a [website store](../concepts/runtime.md#choose-a-store-for-a-root-view)
before creating a WebKitGTK root. The app supplies and remembers the same 16 bytes
to reopen each account. On the standalone X11 host, omit the `.options(...)` line.

```rust
let store = WebsiteStoreId::try_from(saved_bytes)?;
let view = runtime.webview(session)
    .options(LinuxWebViewOptions::new(LinuxWebViewKind::SystemWebView))
    .website_store(store)
    .create()?;
```

Within a host, roots with the same ID and their native children share cookies
and localStorage. Different IDs use separate WebKitGTK data and cache directories
under the program's XDG data and cache locations. Each named store has its own
`cookies.sqlite`. Keep the program name and XDG locations stable across restarts.
One host holds the store until shutdown. Another host trying to open the same
store receives `Busy`.

When you [clear a named store](../concepts/runtime.md#clear-a-named-website-store),
WebKitGTK uses the same data and cache directories as a view with that ID.
The host creates missing directories and waits for native clearing and readback
even if no page has ever used the store.
For all sites and all time, the host requests cookies, localStorage,
sessionStorage, IndexedDB, CacheStorage, service worker registrations, and
the memory and disk HTTP caches. WebKit can also clear associated device and
media identifier salts and media cache entries. The host rejects unwritable
storage paths with `NativeWrite` and checks WebKitGTK's listing of the requested
categories after native completion. A native listing cannot confirm every
disk write. Keep your account record if the result is uncertain.

The operation leaves other stores and the named store's directory in place.
WebKitGTK 4.1 has no separate flag for origin-private file system data.
Clearing does not target HSTS, HTTP authentication credentials, passwords or
autofill. It does not guarantee physical erasure.

See [Linux WebKitGTK capabilities](../reference/capabilities.md#linux-webkitgtk).

## Use Servo and WebKitGTK in one Linux runtime

Enable `servo` and `system-webview` to compile both engines. The build
target picks the system library, so Linux and macOS share one dependency
line. See [Rust engine features](../reference/crates.md#rust-engine-features)
for target support and the names these features replace.

```toml
[target.'cfg(any(target_os = "linux", target_os = "macos"))'.dependencies]
explorerkit = { path = "../ExplorerKit/crates/explorerkit", features = ["servo", "system-webview"] }
```

The mixed host takes a Servo surface delegate and the same X11 parent
resolver as the standalone WebKitGTK host.

```rust
use explorerkit::webview::linux::{LinuxViewHost, LinuxWebViewKind, LinuxWebViewOptions};
use explorerkit::Runtime;

let mut runtime = Runtime::new(LinuxViewHost::new(servo_delegate, servo_options, resolve_xid));
let session = runtime.create_session();
let servo = runtime.create_webview(session)?;
let webkit = runtime.create_webview_with_options(
    session,
    LinuxWebViewOptions::new(LinuxWebViewKind::SystemWebView),
)?;
```

Use `LinuxWebViewKind::Servo` to select Servo explicitly. Use the returned
handles for attachment, commands, events, and destruction. Call
`perform_all_updates` on the UI thread to drive both engines. Servo uses
the supplied `SurfaceDelegate`. WebKitGTK uses the X11 parent resolver and
physical viewport bounds described above.

The mixed host initializes GTK on the first WebKitGTK request. If GTK
cannot initialize or has selected a different display backend, the request
returns a host error and Servo remains usable. See
[Linux packaging](#package-webkitgtk-on-linux) for the runtime dependency.

`SurfaceHostOptions::with_config_directory` configures Servo's process
profile. The mixed host uses the same WebKitGTK storage as the standalone
host. The Runtime session and Servo directory do not partition WebKitGTK
cookies or local storage.

## Composite WebKitGTK on native Wayland

Enable `servo` and `system-webview` and use the mixed host on the app's GTK
UI thread. GTK must select Wayland. This mode runs without XWayland. See
[Linux packaging](#package-webkitgtk-on-linux) for the runtime dependency.

```rust
let host = LinuxViewHost::new_with_wayland_webkit(
    servo_delegate,
    servo_options,
    move |view, surface, viewport, image| {
        canvas.replace_webkit_frame(view, surface, viewport, image);
    },
);
let mut runtime = Runtime::new(host);
let session = runtime.create_session();
let page = runtime.create_webview_with_options(
    session,
    LinuxWebViewOptions::new(LinuxWebViewKind::SystemWebView),
)?;
runtime.attach_surface_with_viewport(page, HostSurface::new("page"), viewport)?;
runtime.load_url(page, "https://example.com")?;
```

The callback receives an owned, tightly packed RGBA8 image in physical
viewport pixels after GTK has produced damage. Retain the latest image for
the canvas and discard it when detaching, destroying, or retiring the view.
Call `perform_all_updates` regularly on the owning thread. The callback
must not reenter the Runtime. After resizing, hit-test the new geometry when
the matching viewport has presented a frame.

The app owns hit testing and focus. After attaching, send focus transitions,
pointer motion, buttons, wheel events, logical keys, and IME events in
order with `dispatch_input_event`. Send pointer positions in view-local
physical pixels. Send wheel deltas as lines or physical pixels. Send blur
when focus leaves the page. Keyboard input targets the attached, focused
view. A successful dispatch acknowledges forwarding. WebKit controls the
timing of DOM events, so the field can receive its first key after
`focusin` and before DOM `click`.

Wait for WebKitGTK to focus an editable element before forwarding text
composition. Send `HostInputEvent::ImePreedit` with the marked text and
its cursor offset in UTF-16 code units. Send `ImeCommit` once with the
final text, or send `ImeCancel` to clear the preedit. The app collects IME
input and routes it to the focused view. Keep keys consumed by the IME in
the app's input method.

For Servo's `OffscreenSurface::new`, supply a dedicated app-owned Wayland
drawable and its display handle. The drawable can use the app's existing
Wayland connection. Keep the handles valid through detach or destroy.
Read the Servo frame in `SurfaceDelegate::present_frame` with
`SurfaceFrame::read_rgba` and composite it in the same canvas.

WebKitGTK uses software drawing for these CPU frames. The keyboard path
forwards logical keys. Ordinary views keep the same browsing context
rules as on X11.

## Accept page-created WebKitGTK views on Wayland

Add `LinuxViewHost::with_wayland_new_webview_destination_handler` to the
Wayland host. For each accepted request, prepare a slot in your canvas
and return `WaylandNewWebViewDestination::new(surface, viewport)`. The
callback runs synchronously on the GTK thread. It must not reenter
Runtime or run a nested event loop.

Enable `Runtime::set_new_webview_handler` on each source that can create
children. WebKitGTK loads the original request in its related view and
applies its opener rules. Use the ordinary child handle on the
`PopupCreated` receipt to control the page. The child's frames use the
same frame callback as ordinary views once WebKitGTK marks it ready to
show. Keep calling `perform_all_updates` and release the child's slot and
retained frame on `Closed`. Release any reserved slot for a
`PopupCreationFailed` receipt. The app owns placement, hit testing, and
focus.

## Accept page-created WebKitGTK views on Linux X11

Use `with_new_webview_destination_handler` when constructing either Linux
host. For each accepted request, return an
`X11NewWebViewDestination::new(surface, viewport)`. The host's existing X11
parent resolver must resolve that surface immediately. Keep the parent
alive until the child detaches or closes. The destination callback runs on
the GTK thread and may prepare the slot. It must not reenter Runtime or run
a nested event loop.

Enable the existing `Runtime::set_new_webview_handler` on each source whose
requests your app may accept. No handler denies by default. The app owns
placement. WebKitGTK loads the original request in the related view and
applies its own opener rules. An ordinary `target="_blank"` link has implicit
`noopener`, and a permitted `window.open` can retain its opener.

Use the ordinary handle in `ExplorerKitEvent::created_webview` on the
`PopupCreated` receipt to control the child. A native close emits `Closed` on that handle.
Keep calling `perform_all_updates` to service GTK and release closed slots.
The Linux request's `wants_popup` and `window_features` fields are unavailable.

## Examples

### `desktop-winit`: a whole window

The app owns the `winit` event loop, window, input, and a printed event log.
ExplorerKit gets the window's handles through `NativeSurface`.

```sh
python3 -m http.server 8481 --directory examples/fixtures   # optional test pages
cargo run --locked --manifest-path examples/desktop-winit/Cargo.toml
cargo run --locked --manifest-path examples/desktop-winit/Cargo.toml -- https://servo.org/
```

Without a URL, it loads `http://127.0.0.1:8481/smoke/index.html` and shows
**Smoke fixtures ready**. Links, scrolling, focus, text input, and resizing
all work. The terminal prints events like these:

```text
webview=1 surface attached 960x640
webview=1 load=Started
webview=1 url=http://127.0.0.1:8481/smoke/index.html
webview=1 focus=true
webview=1 load=Complete
```

Add `--smoke` before the URL for a scripted check that exits with code 0 when
the page finishes loading, or 1 on timeout (30 seconds by default, set with
`--smoke-timeout-ms`), error, crash, or early window close. It prints a final
line such as `smoke result=pass ...`.

To check that pages reflow on resize, drag the window across the test page's
**Viewport reflow** breakpoint. The viewport text and the narrow/wide label
should change, and the terminal should print matching `PageTitleChanged`
values. `SurfaceResized` events alone don't prove the page reflowed.

The example is its own Cargo root with its own `Cargo.lock`.

### `desktop-gpui`: one part of a layout (macOS)

[GPUI](https://www.gpui.rs) apps own their window and render a layout tree, so
ExplorerKit cannot open a window of its own. This example puts Servo in one slot
of a GPUI layout:

- GPUI owns the window, chrome, layout, focus, and input hooks.
- `explorerkit::surface::macos::AppKitChildSurface` creates a child `NSView` for
  the slot. The example sets its frame from GPUI's layout bounds and scale
  factor during prepaint.
- The example runs ExplorerKit updates from a GPUI task, forwards in-slot
  pointer, wheel, keyboard, and focus events as `HostInputEvent`s, and shows
  URL, load, title, and event status in a GPUI footer.

It uses crates.io `gpui` 0.2.2 with the `runtime_shaders` feature, and needs
two temporary dependency patches. Run commands and the shutdown check are in
[its README](../../examples/desktop-gpui/README.md).

### `multiple-native-views`: several pages (macOS)

`crates/explorerkit/examples/multiple-native-views` creates two independent
pages in separate native views, then closes, replaces, and recreates them on
one engine. See [Testing and
validation](../reference/testing.md#multiple-views-on-macos).

## More desktop features

- **Offscreen rendering:** draw pages into a buffer and composite them
  yourself, with CPU readback everywhere or zero-copy GPU frames on macOS. See
  [Surfaces](../concepts/surfaces.md#surface-types).
- **System WebKit views on macOS:** pick Servo or `WKWebView` per view, for
  sites Servo can't handle yet. See
  [macOS system web view](../reference/macos-system-webview.md).
- **Persistent profiles:** keep cookies and storage in a directory you choose.
  See [Runtime and views](../concepts/runtime.md#profiles-and-persistent-storage).

## Known limits

- The AppKit child-view helper is meant for examples and proofs. It is not a
  GPUI component crate, and ExplorerKit has no `explorerkit-gpui` crate.
- Child views are a working path, but not necessarily the fastest one. Exact
  zero-copy GPUI texture integration is still platform-specific work.
- GPUI is pre-1.0.
- Servo marks `WindowRenderingContext::set_window` and `take_window`, which
  ExplorerKit uses for attach and detach, as temporary upstream APIs.
  ExplorerKit will follow Servo when they change.
