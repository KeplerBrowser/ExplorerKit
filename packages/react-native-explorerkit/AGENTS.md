# React Native package guide for agents

This guide covers `packages/react-native-explorerkit`. The package is a thin
adapter: it maps one `<ExplorerView>` API to each platform's engine. Read
[React Native](../../docs/platforms/react-native.md) for the public API and
[ARCHITECTURE.md](../../ARCHITECTURE.md) for the principles.

## What belongs here

| Layer | Owns |
| --- | --- |
| TypeScript (`src/`) | Props, events, refs, and callback ergonomics. Builds command envelopes and sends them unchanged. |
| Android (`android/`) | The Fabric view above the shared `ExplorerHostView`: event mapping, native prompt UI, back handling, and window insets. The shared Android module owns the `SurfaceView` lifecycle, input and IME translation, and frame scheduling. |
| iOS (`ios/`) | `ExplorerView.mm`: the Fabric view and event mapping. `ExplorerWebView.swift`: the view above ExplorerKitFFI's system web view (runtime, wake, attach, viewport) and the no-handler answers. Rust owns `WKWebView` and its delegates. |
| macOS (`macos/`) | The AppKit view and input translation above ExplorerKitFFI (`<ExplorerKitFFI/ExplorerKitFFI.h>`). Not shipped in the npm package. |

What does not belong here:

- Command names and payload validation beyond building the envelope. Rust's
  `ControllerCommand` owns them.
- Request identity and answer validation. The Rust controller owns them.
  Adapters may only guard against completing a native callback twice.
- Timers and made-up answers. A prompt nobody handles ends with the engine's
  own default. Known gap: Android's navigation timer in
  `NavigationPolicyCoordinator.ts` and the no-handler navigation answer in
  `ExplorerView.kt` still exist. Don't add more.
- Android host or JNI code. It belongs in
  `crates/explorerkit-host-android/android`.
- A detached TurboModule, or example app behavior.
- `WKWebView` or its delegates on iOS. Rust owns them behind ExplorerKitFFI.

## Changing the public API

- Lock exact names, provenance, non-goals, and acceptance evidence first, as
  described in the root [AGENTS.md](../../AGENTS.md#rules-for-changes).
- Props, events, and commands are declared once in the Codegen spec,
  `src/ExplorerViewNativeComponent.ts`. The mounted command is
  `sendControllerCommand`.
- Map each new event on every platform that supports it: `ExplorerViewEvents.kt`
  on Android, `emitEvent:payload:` in `ios/ExplorerView.mm`, and
  `macos/ExplorerView.mm`.
- Update [React Native](../../docs/platforms/react-native.md) and
  [What works where](../../docs/reference/capabilities.md) in the same change.

## Native artifacts

- The Android AAR in `android/libs/` comes only from
  `:explorerkit-host-android:stageReactNativeExplorerKitReleaseAar`. Never
  copy it in by hand. It is not committed.
- `ios/ExplorerKitFFI.xcframework` is the `system-webview` build of
  `distribution/apple/build-xcframework.sh`, copied in without its debug
  symbols by `scripts/stage-ios-xcframework.sh`. Never edit it by hand. Rebuild
  it whenever `crates/` changes what iOS runs, and commit it with that change.
- The packed package must not contain the Rust workspace or the host Gradle
  project. `scripts/validate-packed-consumer.mjs` enforces this.

## Validate

```sh
bun run --cwd packages/react-native-explorerkit typecheck
bun run --cwd packages/react-native-explorerkit prepare
bun test packages/react-native-explorerkit/src/__tests__
```

TypeScript tests use `bun:test` and live in `src/__tests__/*.test.ts`. Android
unit tests, the packed-package iOS build, and the Maestro end-to-end flows are
in [Testing and validation](../../docs/reference/testing.md). The end-to-end
flows run against the package's own test app in `example/`.
