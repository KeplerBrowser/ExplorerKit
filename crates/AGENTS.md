# Rust crates guide for agents

This guide covers `crates/`. Read [Crates and packages](../docs/reference/crates.md)
for each crate's job, and [ARCHITECTURE.md](../ARCHITECTURE.md) for the
principles every change must respect.

## Put code in the right crate

| Change | Crate |
| --- | --- |
| Public Rust API for native apps (curated re-exports, documented items) | `explorerkit` |
| Servo delegate translation, pending prompt state, the command parser, events, the portable controller | `explorerkit-embedder` |
| Host-neutral surface types and traits | `explorerkit-host` |
| Android rendering, JNI, and Android platform services | `explorerkit-host-android` |
| ExplorerKitFFI, the C boundary for runtimes holding many views by handle (one build per engine set; see [ARCHITECTURE.md](../ARCHITECTURE.md)) | `explorerkit-ffi` |
| The old iOS controller C boundary; unused, being removed | `explorerkit-controller-ffi` |

Dependency rules:

- `explorerkit-host` must not depend on any other ExplorerKit crate.
- Only native hosts and apps (desktop and iOS) may depend on `explorerkit`.
- Servo code must sit behind the `servo` feature. `explorerkit-controller-ffi`
  must never turn it on, and the always-compiled modules of
  `explorerkit-embedder` (`controller_command`, `host_event_bridge`,
  `portable_controller`, `runtime`, `servo_adapter`) must not import Servo
  types.
- Don't add crates named `explorerkit-core`, `explorerkit-protocol`, or
  `explorerkit-jni` without an accepted decision.
- Don't `pub use` an internal crate wholesale from `explorerkit`. Every
  re-export is public API. `explorerkit` uses `#![deny(missing_docs)]`.

Before designing Servo integration, compare with upstream servoshell and the
published `servo` API. See [Dependencies](../docs/reference/dependencies.md#the-upstreamservo-submodule).

## Commands and events

- Add or change browser commands and prompt answers only in `ControllerCommand`
  (`explorerkit-embedder/src/controller_command.rs`). It is the one parser for
  every platform. Update [the controller doc](../docs/concepts/controller.md).
- Add events to `HostEvent` and to the encoder in `host_event_bridge.rs`. Then
  update every decoder that must understand them: the Kotlin
  `ExplorerHostEventBridge.kt` and the iOS and macOS adapters in
  `packages/react-native-explorerkit`.
- Request IDs, pending prompts, and answer validation belong in Rust, not in
  adapters. Don't add timers or made-up answers anywhere: a prompt nobody
  handles ends with the engine's own default.

## FFI boundaries

- Catch panics at every exported C function, as the `catch_boundary` helpers
  in `explorerkit-ffi` and `explorerkit-controller-ffi` do. In
  `explorerkit-ffi` a caught panic also retires the runtime. Known gap: the
  JNI and C exports in `explorerkit-host-android` don't catch panics yet.
- Check null pointers, lengths, and UTF-8 before use. Never pass Servo types
  across a C boundary.
- Keep the C headers in `include/` in sync with the exported functions.
- Keep ABI changes separate from behavior changes.

## Threads and the engine

Servo starts once per process and cannot move between threads. Don't move or
restart the engine. Real-Servo tests share one process, so run them with
`--test-threads=1`.

## Validate

```sh
# Quick: no Servo build
cargo test --manifest-path crates/Cargo.toml -p explorerkit-embedder -p explorerkit-host -p explorerkit-controller-ffi -p explorerkit --locked
cargo fmt --manifest-path crates/Cargo.toml --all --check

# Lints for the crate you changed
cargo clippy --manifest-path crates/Cargo.toml -p <crate> --all-targets --locked -- -D warnings

# ExplorerKitFFI names its engines: servo and system-webview on macOS, system-webview on iOS
for features in servo system-webview system-webview,private-api servo,system-webview; do
  cargo clippy --manifest-path crates/Cargo.toml -p explorerkit-ffi --features "$features" --all-targets --locked -- -D warnings
done
for target in aarch64-apple-ios aarch64-apple-ios-sim; do
  cargo clippy --manifest-path crates/Cargo.toml -p explorerkit-ffi --features system-webview --target "$target" --all-targets --locked -- -D warnings
done

# The Apple WebKit core and the iOS host, after changes under explorerkit/src/webview/apple or webview/ios
for target in aarch64-apple-ios aarch64-apple-ios-sim; do
  cargo clippy --manifest-path crates/Cargo.toml -p explorerkit --no-default-features --features system-webview --target "$target" --all-targets --locked -- -D warnings
done
```

Servo-backed, Android, and C boundary checks are in
[Testing and validation](../docs/reference/testing.md). Keep `crates/Cargo.lock`
unchanged unless the change is a dependency update.
