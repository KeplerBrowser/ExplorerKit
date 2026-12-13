#!/bin/bash
# Builds ios_simulator_lifecycle.mm against ExplorerKitFFI.h and the iOS simulator
# static library, runs it on one booted simulator, and prints its console.
# Usage: run_ios_simulator_lifecycle.sh <simulator name or UDID>
# With EXPLORERKIT_FFI_FRAMEWORK set to a simulator ExplorerKitFFI.framework, such as
# one from the xcframework, the app embeds and links that framework instead.
# Exits 0 only when the app prints EXPLORERKIT_IOS_FFI_PROOF PASS.
set -euo pipefail
export LC_ALL=C IPHONEOS_DEPLOYMENT_TARGET=15.1
device="${1:?usage: $0 <simulator name or UDID>}"
here="$(cd "$(dirname "$0")" && pwd -P)"
root="$(cd "${here}/../../.." && pwd -P)"
target_dir="${CARGO_TARGET_DIR:-${root}/crates/target}"
name=explorerkit-ffi-ios-lifecycle
bundle_id="dev.explorerkit.${name}"
work="$(mktemp -d)"
app="${work}/${name}.app"
console="${work}/console.log"

cleanup() {
  xcrun simctl terminate "${device}" "${bundle_id}" >/dev/null 2>&1 || true
  xcrun simctl uninstall "${device}" "${bundle_id}" >/dev/null 2>&1 || true
  rm -rf "${work}"
}
trap cleanup EXIT

framework="${EXPLORERKIT_FFI_FRAMEWORK:-}"
if [ -n "${framework}" ]; then
  mkdir -p "${app}/Frameworks"
  cp -R "${framework}" "${app}/Frameworks/ExplorerKitFFI.framework"
  runtime=(-F "${app}/Frameworks" -framework ExplorerKitFFI -rpath @executable_path/Frameworks)
else
  (cd "${root}/crates" && cargo build -p explorerkit-ffi --features system-webview --target aarch64-apple-ios-sim --locked)
  runtime=("${target_dir}/aarch64-apple-ios-sim/debug/libexplorerkit_ffi.a")
fi
mkdir -p "${app}/fixtures/smoke/assets" "${app}/fixtures/controls"
cp "${root}/examples/fixtures/smoke/"{policy,index,history-start}.html "${app}/fixtures/smoke/"
cp "${root}/examples/fixtures/smoke/assets/smoke.css" "${app}/fixtures/smoke/assets/"
cp "${root}/examples/fixtures/controls/dialogs.html" "${app}/fixtures/controls/"
xcrun --sdk iphonesimulator clang++ -std=c++17 -fobjc-arc -Wall -Wextra -Werror \
  -target "arm64-apple-ios${IPHONEOS_DEPLOYMENT_TARGET}-simulator" \
  -I "${root}/crates/explorerkit-ffi/include" \
  "${here}/ios_simulator_lifecycle.mm" "${runtime[@]}" \
  -framework UIKit -framework WebKit -framework Foundation -framework CoreFoundation \
  -framework Security -framework SystemConfiguration -lobjc -liconv -lc++ \
  -o "${app}/${name}"
cat >"${app}/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleExecutable</key><string>${name}</string>
  <key>CFBundleIdentifier</key><string>${bundle_id}</string>
  <key>CFBundleName</key><string>${name}</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>1.0</string>
  <key>CFBundleVersion</key><string>1</string>
  <key>MinimumOSVersion</key><string>${IPHONEOS_DEPLOYMENT_TARGET}</string>
  <key>UIDeviceFamily</key><array><integer>1</integer></array>
  <key>UILaunchScreen</key><dict/>
  <key>NSAppTransportSecurity</key><dict>
    <key>NSAllowsLocalNetworking</key><true/>
  </dict>
  <key>UIApplicationSceneManifest</key><dict>
    <key>UIApplicationSupportsMultipleScenes</key><false/>
    <key>UISceneConfigurations</key><dict>
      <key>UIWindowSceneSessionRoleApplication</key><array><dict>
        <key>UISceneConfigurationName</key><string>Default</string>
        <key>UISceneDelegateClassName</key><string>ExplorerKitFFIProofSceneDelegate</string>
      </dict></array>
    </dict>
  </dict>
</dict>
</plist>
PLIST
if [ -n "${framework}" ]; then
  codesign --force --sign - "${app}/Frameworks/ExplorerKitFFI.framework"
fi
codesign --force --sign - "${app}"

xcrun simctl install "${device}" "${app}"
xcrun simctl launch --console-pty --terminate-running-process "${device}" "${bundle_id}" \
  >"${console}" 2>&1 &
launcher=$!
for _ in $(seq 180); do
  grep -q 'EXPLORERKIT_IOS_FFI_PROOF ' "${console}" && break
  kill -0 "${launcher}" 2>/dev/null || break
  sleep 1
done
sleep 1
cat "${console}"
grep -q 'EXPLORERKIT_IOS_FFI_PROOF PASS' "${console}"
