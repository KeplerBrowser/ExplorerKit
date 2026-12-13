#!/usr/bin/env bash
# Copies the system-webview ExplorerKitFFI.xcframework into ios/ without its
# debug symbols, which stay in the build's output folder. Build it first:
#   EXPLORERKIT_ARTIFACT_DIR=/private/tmp/<new folder> EXPLORERKIT_FRAMEWORK_ONLY=1 \
#     distribution/apple/build-xcframework.sh system-webview
#   packages/react-native-explorerkit/scripts/stage-ios-xcframework.sh /private/tmp/<new folder>
set -euo pipefail
built="${1:?usage: $0 <EXPLORERKIT_ARTIFACT_DIR of a system-webview build>}/ExplorerKitFFI.xcframework"
target="$(cd "$(dirname "$0")/.." && pwd)/ios/ExplorerKitFFI.xcframework"

rm -rf "${target}"
xcodebuild -create-xcframework \
  -framework "${built}/ios-arm64/ExplorerKitFFI.framework" \
  -framework "${built}/ios-arm64_x86_64-simulator/ExplorerKitFFI.framework" \
  -output "${target}" > /dev/null
codesign --force --sign - "${target}"
codesign --verify --strict "${target}"
