# React Native

`react-native-explorerkit` gives React Native apps a `<ExplorerView>`
component: a web view backed by Servo on Android and by WebKit on iOS, with
one API on both.

## Platform support

| Platform | Engine | Status |
| --- | --- | --- |
| Android | Servo, through the ExplorerKit Rust runtime | Experimental |
| iOS | `WKWebView`, through a private C boundary (`ExplorerKitFFI`) | Experimental |
| macOS | Servo, through a private C boundary | Prototype, built from source only, not supported |
| Windows | None | Not started |

Why WebKit on iOS? Apple requires WebKit for most iOS apps (the EU and Japan
allow other engines only with special entitlements), and Servo does not
support iOS yet. ExplorerKit keeps the same component, commands, and Rust logic
on iOS, and drives `WKWebView` underneath. See Open Web Advocacy's
[Apple Browser Ban](https://open-web-advocacy.org/apple-browser-ban/) summary
for background.

## Install

The package is not on npm yet. Build it from this repository and install the
packed archive, or depend on `packages/react-native-explorerkit` from a
workspace. Once installed:

- React Native autolinking finds the Android library and the iOS pod. On iOS,
  run `npx pod-install ios`.
- The New Architecture must be on.
- Your app's build does not run Cargo or download native code. The package
  already contains the Android AAR and the iOS `ExplorerKitFFI.xcframework`.

Tested with:

| Target | Version |
| --- | --- |
| React Native | 0.85, New Architecture |
| Android | minSdk 24, compileSdk 36, Java 17; `arm64-v8a` and `x86_64` |
| iOS | iOS 15.1 or later; device arm64, simulator arm64 and x86_64 |

Other versions may work, but only these are tested.

## Usage

```tsx
import { useRef } from 'react';
import { ExplorerView, type ExplorerViewHandle } from 'react-native-explorerkit';

export function Browser() {
  const view = useRef<ExplorerViewHandle>(null);

  return (
    <ExplorerView
      ref={view}
      style={{ flex: 1 }}
      url="https://servo.org"
      onUrlChanged={(e) => console.log('url', e.nativeEvent.url)}
      onPageTitleChanged={(e) => console.log('title', e.nativeEvent.title)}
      onLoadStatusChanged={(e) => console.log('load', e.nativeEvent.status)}
      onShouldStartLoadWithRequest={async ({ url }) => !url.includes('blocked')}
    />
  );
}
```

## Props

`url` (required) is the page to load. All other props are optional. On iOS,
setting `url` to the page's current URL, as an app that mirrors `onUrlChanged`
into it does, loads nothing.

### Events

Event handlers receive `{ nativeEvent }`.

| Prop | `nativeEvent` | Android | iOS |
| --- | --- | :---: | :---: |
| `onUrlChanged` | `{ url }` | ✓ | ✓ |
| `onPageTitleChanged` | `{ title }` (may be null) | ✓ | ✓ |
| `onLoadStatusChanged` | `{ status }`: `'Started'`, `'HeadParsed'`, or `'Complete'` | ✓ | ✓ |
| `onHistoryChanged` | `{ entries, current, canGoBack, canGoForward }` | ✓ | ✓ |
| `onFocusChanged` | `{ isFocused }` | ✓ | ✓ |
| `onStatusTextChanged` | `{ status }` | ✓ | |
| `onCursorChanged` | `{ cursor }`, a CSS cursor name | ✓ | |
| `onFullscreenChanged` | `{ isFullscreen }` | ✓ | |
| `onClosed` | `{}` | ✓ | |
| `onCrashed` | `{ reason, backtrace }` | ✓ | ✓ |
| `onError` | `{ code, message }` | ✓ | ✓ |
| `onCreateNewWebViewRequested` | `{ parentWebViewId, parentUrl, targetUrl, windowFeatures, policy }` | ✓ | ✓ |

Nullable text fields arrive as `null` on Android and as `""` on iOS.

### Callbacks

These receive plain objects and let you answer the page.

| Prop | Purpose | Android | iOS |
| --- | --- | :---: | :---: |
| `onShouldStartLoadWithRequest({ url })` | Return `true` to allow a navigation, `false` to block it | ✓ | ✓ |
| `onJavaScriptDialog(request)` | Show your own UI for `alert`, `confirm`, and `prompt` | ✓ | ✓ |
| `onJavaScriptDialogDismissed({ dialogId })` | A pending dialog closed: the engine dismissed it, or on iOS, your answer settled it | ✓ | ✓ |
| `onBeforeShowContextMenu({ element, servoItems, show })` | Add your own items to the long-press menu | ✓ | |
| `onContextMenuItemSelected({ item, element })` | A context-menu item was picked | ✓ | |

## Methods

Get a `ExplorerViewHandle` with a ref:

| Method | What it does |
| --- | --- |
| `loadUrl(url)` | Load a URL |
| `reload()` | Reload the page |
| `goBack()` / `goForward()` | Move through history |
| `focus()` / `blur()` | Give or take keyboard focus |
| `evaluateJavaScript(script)` | Run JavaScript in the page; returns `Promise<string>` |

Each method sends one JSON command to the native view, which hands it to
ExplorerKit's Rust core unchanged. The commands and their rules are described in
[Commands, events, and page prompts](../concepts/controller.md).

## Navigation policy

`onShouldStartLoadWithRequest` maps to Servo's `request_navigation` on Android
and to `WKNavigationDelegate` on iOS. It may return a boolean or a promise.
It sees the navigations a page starts, such as a link or a form. Your own
`url` prop and `loadUrl()` calls load without asking it, as in Servo.

The navigation is **allowed** when:

- you don't pass the callback;
- the callback throws, rejects, or returns something other than a boolean;
- the view unmounts while a decision is pending;
- on Android, the callback takes longer than 5 seconds.

On iOS a slow callback is waited for, as WebKit waits for its delegate. The
request contains only `{ url }`. WebKit-specific fields are not exposed.

## JavaScript dialogs

With `onJavaScriptDialog`, you get a request and decide what to show:

```tsx
onJavaScriptDialog={(request) => {
  // request: { dialogId, kind: 'alert' | 'confirm' | 'prompt', message, defaultValue }
  if (request.kind === 'prompt') {
    request.confirm('my answer'); // omit the value to use defaultValue
  } else {
    request.confirm();
  }
  // or request.dismiss()
}}
```

Without the callback:

- **Android** shows a native Android dialog.
- **iOS** shows nothing: alerts complete, and `confirm` and `prompt` are
  cancelled.

If your callback throws, the dialog is dismissed. If the view unmounts, pending
dialogs are dismissed. There is no timeout: the page waits until you call
`confirm` or `dismiss`.

## Evaluating JavaScript

```ts
const json = await view.current?.evaluateJavaScript('document.title');
// '{"type":"string","value":"Example title"}'
```

The promise resolves with tagged JSON: every value carries its type, such as
`{"type":"string","value":"text"}` or `{"type":"null"}`. Arrays and objects
contain tagged members.

On Android (Servo), the promise rejects with one of Servo's error categories:
`DocumentNotFound`, `CompilationFailure`, `EvaluationFailure`,
`InternalError`, `WebViewNotReady`, or `SerializationError`.

On iOS (WebKit), results follow WebKit's conversion of `string`, `number`,
`boolean`, `null`, arrays, and objects. Failures are `EvaluationFailure`,
`InternalError`, `WebViewNotReady`, or `SerializationError`.

On both, unmounting the view rejects pending calls with `LifecycleError`.

This runs a script you choose, on demand. It is not a preload or user-script
system, not `injectJavaScript` from `react-native-webview`, not a way for pages
to message your app, and does not work without a mounted view.

## Context menus (Android)

Long-pressing a page shows a native menu with Servo's actions, such as copy or
open link. `onBeforeShowContextMenu` lets you add items:

```tsx
onBeforeShowContextMenu={({ element, show }) => {
  if (element.isLink) {
    show([{ label: 'Share link', action: 'share-link' }]);
  } else {
    show([]);
  }
}}
onContextMenuItemSelected={({ item, element }) => {
  if (item.type !== 'separator' && item.action === 'share-link') {
    share(element.linkUrl);
  }
}}
```

- Servo's items always come first, and your items are added after them. An
  item whose `action` matches one of Servo's items is ignored.
- If you don't call `show`, or your callback rejects, the menu shows Servo's
  items only.
- Picking one of your items closes the menu. Picking a Servo item runs its
  action. Both call `onContextMenuItemSelected`.

`element` tells you what was pressed: `isLink`, `isImage`, `isEditableText`,
`hasSelection`, `linkUrl`, `imageUrl`, and `contextType`.

## Popups and new windows

The adapter never opens new windows. When a page asks for one,
`onCreateNewWebViewRequested` reports that a popup from `parentUrl` was
blocked. On Android, Servo 0.6 doesn't expose the popup's target URL, so
`targetUrl` and `windowFeatures` are always null for now. On iOS, `targetUrl`
is WebKit's target URL.

## Other Android behavior

- Select menus, date, time, and color pickers, file pickers, and permission
  prompts use native Android UI. There are no React Native hooks for these
  yet.
- The back button first closes the keyboard, then goes back in page history
  when the focused page can go back.
- Cut, copy, paste, and select all use Android's real clipboard.

See [What works where](../reference/capabilities.md) for every capability on
every platform.

## How the package is built

| Platform | What ships | Who owns what |
| --- | --- | --- |
| Android | `android/libs/explorerkit-host-android-release.aar` (`arm64-v8a`, `x86_64`) | Rust owns browser logic. Kotlin owns the view and Android integration. |
| iOS | `ios/ExplorerView.mm`, `ios/ExplorerWebView.swift` and `ios/ExplorerKitFFI.xcframework` | The XCFramework is the `system-webview` build of `ExplorerKitFFI`: Rust owns `WKWebView` and its delegates. Swift drives the boundary; Objective-C++ is the Fabric view. |

To check the exact package builds on iOS, run this from
`packages/react-native-explorerkit`:

```sh
node scripts/validate-packed-consumer.mjs --ios-only
```

More checks are in [Testing and validation](../reference/testing.md).

The macOS adapter (`macos/ExplorerView.mm`) is not in the npm package. Local
macOS apps use the repository-only `macos/ExplorerKitMacOS.podspec`, either
with a prebuilt `ExplorerKitFFI.xcframework` and
`EXPLORERKIT_BUILD_FROM_SOURCE=1`, or with a local `ExplorerKitMacOSBinary`
pod. `distribution/apple/build-xcframework.sh servo` builds that framework
and the pod's release archive, `ExplorerKit-apple-servo-VERSION.zip`. This keeps
Servo out of the iOS pod, which vendors the `system-webview` build from the same
script.
