<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/assets/hero-dark.svg">
    <img alt="ExplorerKit: embed web engines in your app, Servo first." src="docs/assets/hero-light.svg" width="100%">
  </picture>
</p>

<p align="center">
  <a href="#status"><img alt="Status: experimental" src="https://img.shields.io/badge/status-experimental-57606a?style=flat-square"></a>
  <a href="https://crates.io/crates/servo"><img alt="Servo 0.6" src="https://img.shields.io/badge/servo-0.6-57606a?style=flat-square"></a>
  <a href="#built-by-ai-agents"><img alt="Built by AI agents" src="https://img.shields.io/badge/built_by-AI_agents-57606a?style=flat-square"></a>
  <a href="LICENSE"><img alt="License: MIT" src="https://img.shields.io/badge/license-MIT-57606a?style=flat-square"></a>
</p>

<p align="center">
  <a href="docs/getting-started.md"><b>Get started</b></a> ·
  <a href="docs/README.md"><b>Docs</b></a> ·
  <a href="ARCHITECTURE.md"><b>How it works</b></a> ·
  <a href="CONTRIBUTING.md"><b>Contribute</b></a> ·
  <a href="#built-for-kepler"><b>Built for Kepler</b></a>
</p>

You build the app: its windows, tabs, and buttons. ExplorerKit runs the web
engine, draws pages into a view you own, and gives you one small API to
control them from Rust on desktop, Kotlin on Android, or React Native on
Android and iOS.

If you know [CEF](https://github.com/chromiumembedded/cef), it's the same
idea, designed around [Servo](https://servo.org), the independent web engine
made for embedding.

## Why ExplorerKit

- **Your app stays yours.** ExplorerKit never opens windows or adds browser
  chrome. It draws into the window or view you give it.
- **Servo first, with a way out.** Build for Servo, and run a view on the
  system web view where Servo isn't ready yet, behind the same API.
- **Browser logic is written once.** Navigation rules, dialogs, and other page
  requests are handled in Rust, not rewritten per platform. This covers Servo
  views, iOS, the Windows WebView2 host, and macOS system views' navigations and
  [page dialogs](docs/reference/macos-system-webview.md#page-dialogs).
- **Platform code stays thin.** Each platform adapter does only what the
  platform requires: views, input, and threads.
- **One API across platforms.** React Native apps get one `<ExplorerView>`. Rust
  apps get one `Runtime`.

## How it fits together

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/assets/overview-dark.svg">
    <img alt="Your app sits on top, written in Rust (macOS, Linux, Windows), Kotlin (Android) or React Native (Android, iOS). ExplorerKit sits in the middle: thin platform adapters and a Rust core written once. Underneath, each web view runs on Servo first or, where Servo isn't ready yet, on the system web view: WKWebView on macOS and iOS, WebKitGTK on Linux, WebView2 on Windows." src="docs/assets/overview-light.svg" width="100%">
  </picture>
</p>

Your app asks for a web view. ExplorerKit creates the page on Servo, or on
the system web view where Servo isn't ready yet, and draws it into the window
or view you gave it. Page events, such as a new title, come back as the
same event types whichever engine runs the view.
[What works where](docs/reference/capabilities.md) lists what each platform
reports, and [How it works](ARCHITECTURE.md) covers the layers and the rules.

## Where it runs

| Platform | Engine today | Status |
| --- | --- | --- |
| macOS: Rust | Servo or the system web view (`WKWebView`), chosen per view | 🧪 Experimental |
| Linux (X11 and Wayland): Rust | Servo or the system web view (WebKitGTK), chosen per view¹ | 🧪 Experimental |
| Android: Kotlin or React Native | Servo | 🧪 Experimental |
| iOS: React Native | The system web view (`WKWebView`)² | 🧪 Experimental |
| Windows: Rust | The system web view (WebView2), in a standalone host | 🧪 Experimental |
| Windows: Rust | Servo | 🚧 Should build; not verified yet |
| macOS: React Native | Servo | 🔬 Prototype, not supported |

¹ A Linux app can [mix Servo and WebKitGTK views](docs/platforms/desktop.md#use-servo-and-webkitgtk-in-one-linux-runtime)
in one runtime. On Wayland, use the [opt-in composited host](docs/platforms/desktop.md#composite-webkitgtk-on-native-wayland).
See [What works where](docs/reference/capabilities.md#linux-webkitgtk) for the supported capabilities.

² Apple requires WebKit for most iOS apps, and Servo doesn't support iOS
yet. On iOS, ExplorerKit keeps the same `<ExplorerView>` API and the same Rust
browser logic, and drives `WKWebView` underneath.

On macOS, which should you use? Servo works best today for content you
control. For arbitrary websites, the system web view is the safer choice for
now.

See [what works where](docs/reference/capabilities.md) for the full feature list.

## Quick look

**React Native**

```tsx
import { ExplorerView } from 'react-native-explorerkit';

export function Browser() {
  return (
    <ExplorerView
      style={{ flex: 1 }}
      url="https://servo.org"
      onPageTitleChanged={(e) => console.log(e.nativeEvent.title)}
      onShouldStartLoadWithRequest={({ url }) => !url.includes('blocked')}
    />
  );
}
```

**Rust**

```rust
use explorerkit::{surface::SurfaceHost, HostEvent, HostSurface, Runtime};

// `surfaces` gives ExplorerKit your window's native handle (see examples/desktop-winit).
let mut runtime = Runtime::new(SurfaceHost::new(surfaces, options));
let session = runtime.create_session();
let view = runtime.create_webview(session)?;
runtime.load_url(view, "https://servo.org")?;
runtime.attach_surface_with_viewport(view, HostSurface::new("main"), viewport)?;

// Call these from your event loop.
runtime.perform_updates(view)?;
for event in runtime.drain_events() {
    if let HostEvent::PageTitleChanged { title } = event.event {
        println!("title: {title:?}");
    }
}
```

## Try it

The fastest path is the iOS simulator, because it needs no Rust toolchain:

```sh
bun install
(cd examples/react-native-app && bundle install)
bun run --cwd examples/react-native-app pods:ios
bun run --cwd examples/react-native-app ios
```

To see Servo itself render, run the desktop example on a Mac
(it compiles Servo, so the first build takes a while):

```sh
cargo run --locked --manifest-path examples/desktop-winit/Cargo.toml -- https://servo.org
```

Android and the other examples are covered in [Get started](docs/getting-started.md).

## Built by AI agents

ExplorerKit is built agent-first. So far, AI coding agents have written, tested,
reviewed, and merged every change, and people have steered: they choose what
to build and approve each plan. Every commit so far was co-authored by an AI
agent.

A typical change goes like this:

1. A contributor opens an issue with a problem or an idea.
2. Maintainers agree on the scope and on how to prove it works.
3. A contributor asks an AI agent to build it, and the agent builds and
   tests it.
4. A second agent reviews it.
5. The agent merges it once the checks pass.

This is the project's working style, not a requirement for contributors.
Issues, ideas, and discussion are all welcome, and none of them need code.
The rules the agents follow are public:

- [AGENTS.md](AGENTS.md): the rules every agent follows.
- [.agents/skills/development](.agents/skills/development/SKILL.md): playbooks
  for building, reviewing, and merging a change.
- [CONTRIBUTING.md](CONTRIBUTING.md): how people steer the work.

## Docs

| Page | What you'll find |
| --- | --- |
| [Get started](docs/getting-started.md) | Build and run an example app |
| [How it works](ARCHITECTURE.md) | The big picture: who owns what, and the rules we keep |
| [React Native](docs/platforms/react-native.md) | `<ExplorerView>` props, events, and methods |
| [Android](docs/platforms/android.md) | Build the Android engine and use it from Kotlin |
| [Desktop (Rust)](docs/platforms/desktop.md) | Embed Servo or the system web view in a Rust app |
| [What works where](docs/reference/capabilities.md) | Feature support on each platform |

Browse [all docs](docs/README.md). AI agents can start from [llms.txt](llms.txt).

## Status

ExplorerKit is an experiment. APIs change often, and nothing is published to
npm or crates.io yet. Servo itself can't render every website yet, which is
why the system web view is part of the design. These are not supported yet:
messaging between web pages and native code, preload scripts, and
accessibility.

ExplorerKit was called ServoKit until October 2026.

## Built for Kepler

ExplorerKit is made by the team behind [Kepler](https://keplerbrowser.com),
a spatial browser where web pages live side by side on an infinite canvas.
Kepler's desktop app shows its live pages through ExplorerKit. What Kepler
needs from a web engine is built
here, in the open, for any app to use.

## Credits

ExplorerKit is glue. The hard parts come from these projects, and we're
grateful to the people who build them.

**Web engines**

- [Servo](https://servo.org): the independent, embeddable web engine that
  ExplorerKit is designed around.
- [WebKit](https://webkit.org): the system web view on Apple platforms
  (`WKWebView`) and on Linux ([WebKitGTK](https://webkitgtk.org)).
- [WebView2](https://developer.microsoft.com/microsoft-edge/webview2/): the
  system web view on Windows, hosted directly through
  [webview2-com](https://crates.io/crates/webview2-com).

**Native bindings**

- [objc2](https://github.com/madsmtm/objc2): Rust bindings to AppKit and
  WebKit.
- [windows-rs](https://github.com/microsoft/windows-rs): Rust bindings to
  Win32.
- [gtk-rs](https://gtk-rs.org), [webkit2gtk-rs](https://github.com/tauri-apps/webkit2gtk-rs),
  and [x11rb](https://github.com/psychon/x11rb): GTK, WebKitGTK, and X11 on
  Linux.
- [surfman](https://github.com/servo/surfman) and
  [raw-window-handle](https://github.com/rust-windowing/raw-window-handle):
  GPU surfaces and native window handles.

**App frameworks**

- [React Native](https://reactnative.dev): the `<ExplorerView>` component.
- [winit](https://github.com/rust-windowing/winit) and
  [GPUI](https://www.gpui.rs): the desktop examples.

The README art is set in [Inter](https://github.com/rsms/inter) and
[JetBrains Mono](https://github.com/JetBrains/JetBrainsMono) (SIL Open Font
License 1.1).

ExplorerKit is an independent project, not affiliated with the Servo
project. Licenses are listed in
[Dependencies](docs/reference/dependencies.md#licenses).

## License

ExplorerKit's own code is [MIT](LICENSE). Dependencies keep their own licenses.
