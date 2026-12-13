#!/bin/bash
# Builds ExplorerKitFFI.xcframework for one engine set:
#
#   distribution/apple/build-xcframework.sh <engine set>
#
# Two axes, never mixed. The engine set (the engines compiled in) decides which
# build of the library this is; the app developer picks it. Each platform the set
# is built for becomes a slice; Xcode picks it. Every build has the same header,
# module and functions; an engine that is not compiled in returns UNSUPPORTED.
# The servo set is still built by distribution/macos/build-xcframework.sh and
# joins the table below next.
set -euo pipefail
export LC_ALL=C
export TZ=UTC

known_engine_sets="system-webview"
engine_set="${1:-}"
# Engine sets: the explorerkit-ffi Cargo features each compiles in, and the
# slices it is built for.
case "${engine_set}" in
  system-webview)
    features=system-webview
    slices=(ios-arm64 ios-arm64_x86_64-simulator)
    ;;
  *)
    echo "usage: $0 <engine set>; known engine sets: ${known_engine_sets}" >&2
    exit 1
    ;;
esac
# Product, platform family and engine set: paths, SBOM and workflow artifact.
name="apple-${engine_set}"

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
root="$(cd "${here}/../.." && pwd)"
target_dir="${CARGO_TARGET_DIR:-/private/tmp/explorerkit-${name}-cargo-target}"
cargo_home="${CARGO_HOME:-${HOME}/.cargo}"

reject_path_whitespace() {
  if [[ "$2" =~ [[:space:]] ]]; then
    echo "$1 contains unsupported whitespace" >&2
    exit 1
  fi
}
reject_path_whitespace HOME "${HOME}"
reject_path_whitespace CARGO_HOME "${cargo_home}"
reject_path_whitespace root "${root}"
reject_path_whitespace CARGO_TARGET_DIR "${target_dir}"
mkdir -p -- "${target_dir}"
target_dir="$(cd -- "${target_dir}" && pwd -P)"
reject_path_whitespace "physical CARGO_TARGET_DIR" "${target_dir}"
export CARGO_TARGET_DIR="${target_dir}"

package_json="${root}/packages/react-native-explorerkit/package.json"
header="${root}/crates/explorerkit-ffi/include/ExplorerKitFFI.h"
version="$(bun -e 'console.log(require(process.argv[1]).version)' "${package_json}")"
output="${EXPLORERKIT_ARTIFACT_DIR:-/private/tmp/explorerkit-${name}-${version}}"
work="${output}/work"
stage="${output}/stage"
evidence="${output}/evidence"
xcframework="${output}/ExplorerKitFFI.xcframework"
metadata="${work}/cargo-metadata.json"
exports="${work}/ExplorerKitFFI.exports"
created="${SOURCE_DATE_EPOCH:-$(git -C "${root}" show -s --format=%ct HEAD)}"
created_iso="$(date -u -r "${created}" '+%Y-%m-%dT%H:%M:%SZ')"
privacy_manifest="${here}/PrivacyInfo.xcprivacy"

# Platform settings per slice. A macOS slice is another arm here, with the
# versioned macOS bundle layout.
slice_settings() {
  case "$1" in
    ios-arm64)
      sdk_name=iphoneos
      bundle_platform=iPhoneOS
      vtool_platform=IOS
      minimum=15.1
      slice_targets=(aarch64-apple-ios)
      expected_architectures="arm64"
      xcframework_library="ios-arm64 ios device arm64"
      ;;
    ios-arm64_x86_64-simulator)
      sdk_name=iphonesimulator
      bundle_platform=iPhoneSimulator
      vtool_platform=IOSSIMULATOR
      minimum=15.1
      slice_targets=(aarch64-apple-ios-sim x86_64-apple-ios)
      expected_architectures="arm64 x86_64"
      xcframework_library="ios-arm64_x86_64-simulator ios simulator arm64,x86_64"
      ;;
    *) echo "No platform settings for slice $1" >&2; exit 1 ;;
  esac
  case "$1" in
    ios-*)
      link_libraries=(
        -framework UIKit
        -framework WebKit
        -framework Foundation
        -framework CoreFoundation
        -framework Security
        -framework SystemConfiguration
        -lobjc
        -liconv
        -lc++
      )
      ;;
  esac
}

case "${output}" in
  /private/tmp/* | "${root}"/artifacts/*) ;;
  *) echo "EXPLORERKIT_ARTIFACT_DIR must be under /private/tmp or ${root}/artifacts" >&2; exit 1 ;;
esac
if [ -e "${output}" ]; then
  echo "${output} already exists: delete it, or set EXPLORERKIT_ARTIFACT_DIR to a new folder" >&2
  exit 1
fi
mkdir -p "${work}" "${stage}" "${evidence}"
shasum -a 256 "${header}" | awk '{print $1}' > "${evidence}/header-sha256.txt"

# Required-reason API categories, and the C symbols or Objective-C names that use them:
# https://developer.apple.com/documentation/bundleresources/describing-use-of-required-reason-api
required_reason_apis=(
  'FileTimestamp|^_(stat|fstat|fstatat|lstat|getattrlist|fgetattrlist|getattrlistat|getattrlistbulk)$|^(creationDate|contentModificationDate|fileModificationDate|NSFileCreationDate|NSFileModificationDate|NSURLCreationDateKey|NSURLContentModificationDateKey|NSURLContentAccessDateKey)$'
  'SystemBootTime|^_mach_absolute_time$|^systemUptime$'
  'DiskSpace|^_(statfs|fstatfs|statvfs|fstatvfs)$|^(volumeAvailableCapacity|NSURLVolumeAvailableCapacityKey|NSFileSystemFreeSize|NSFileSystemSize)'
  'ActiveKeyboards|^activeInputModes$'
  'UserDefaults|^NSUserDefaults$'
)
declared_apis="$(grep -Eo 'NSPrivacyAccessedAPICategory[A-Za-z]+' "${privacy_manifest}" |
  sed 's/^NSPrivacyAccessedAPICategory//' | sort -u)"

grep -Eo 'explorerkit_ffi_[a-z_]+\(' "${header}" | sort -u |
  sed -e 's/($//' -e 's/^/_/' > "${exports}"
if [ "$(wc -l < "${exports}" | tr -d ' ')" != "12" ]; then
  echo "Expected twelve ExplorerKitFFI exports in ${header}; update this count when the header adds or removes a function" >&2
  exit 1
fi

rust_targets=()
expected_libraries=()
for slice in "${slices[@]}"; do
  slice_settings "${slice}"
  rust_targets+=("${slice_targets[@]}")
  expected_libraries+=("${xcframework_library}")
done
metadata_platforms=()
for target in "${rust_targets[@]}"; do
  metadata_platforms+=(--filter-platform "${target}")
done

# Engine checks, per engine set.
case "${engine_set}" in
  system-webview)
    for target in "${rust_targets[@]}"; do
      tree="$(cargo tree --manifest-path "${root}/crates/Cargo.toml" --package explorerkit-ffi \
        --features "${features}" --locked --target "${target}" --edges normal --prefix none --format '{p}')"
      if grep -Eq '^(servo|mozjs|stylo|webrender|surfman)([-_][^ ]*)? v' <<<"${tree}"; then
        echo "${target}: Servo is in the explorerkit-ffi dependency tree" >&2
        exit 1
      fi
    done
    ;;
esac
cargo metadata --manifest-path "${root}/crates/Cargo.toml" --locked \
  --features "explorerkit-ffi/${features//,/,explorerkit-ffi/}" \
  --format-version 1 "${metadata_platforms[@]}" > "${metadata}"

export CARGO_PROFILE_RELEASE_DEBUG=1
export SOURCE_DATE_EPOCH="${created}"
export ZERO_AR_DATE=1
rust_remap_flags=(
  "--remap-path-prefix=${HOME}=/home"
  "--remap-path-prefix=${cargo_home}=/cargo"
  "--remap-path-prefix=${root}=/src/explorerkit"
  "--remap-path-prefix=${target_dir}=/target"
)
printf -v CARGO_ENCODED_RUSTFLAGS '%s\x1f' "${rust_remap_flags[@]}"
CARGO_ENCODED_RUSTFLAGS="${CARGO_ENCODED_RUSTFLAGS%$'\x1f'}"
export CARGO_ENCODED_RUSTFLAGS
export CFLAGS="${CFLAGS:+${CFLAGS} }-ffile-prefix-map=${HOME}=/home -ffile-prefix-map=${cargo_home}=/cargo -ffile-prefix-map=${root}=/src/explorerkit -ffile-prefix-map=${target_dir}=/target"

install_name="@rpath/ExplorerKitFFI.framework/ExplorerKitFFI"
frameworks=()
slice_binaries=()
: > "${evidence}/private-api-scan.txt"
# Build and platform checks, per slice.
for slice in "${slices[@]}"; do
  slice_settings "${slice}"
  sdk="$(xcrun --sdk "${sdk_name}" --show-sdk-path)"
  framework="${stage}/${slice}/ExplorerKitFFI.framework"
  binary="${framework}/ExplorerKitFFI"
  dsym="${stage}/${slice}/ExplorerKitFFI.framework.dSYM"
  mkdir -p "${framework}/Headers" "${framework}/Modules"

  target_binaries=()
  for target in "${slice_targets[@]}"; do
    case "${target}" in
      aarch64-apple-ios) clang_target="arm64-apple-ios${minimum}" ;;
      aarch64-apple-ios-sim) clang_target="arm64-apple-ios${minimum}-simulator" ;;
      x86_64-apple-ios) clang_target="x86_64-apple-ios${minimum}-simulator" ;;
      *) echo "No clang target for ${target}" >&2; exit 1 ;;
    esac
    IPHONEOS_DEPLOYMENT_TARGET="${minimum}" cargo rustc \
      --manifest-path "${root}/crates/Cargo.toml" \
      --package explorerkit-ffi \
      --features "${features}" \
      --target "${target}" \
      --release \
      --locked
    xcrun --sdk "${sdk_name}" clang \
      -dynamiclib \
      -target "${clang_target}" \
      -Wl,-force_load,"${target_dir}/${target}/release/libexplorerkit_ffi.a" \
      -Wl,-exported_symbols_list,"${exports}" \
      -Wl,-install_name,"${install_name}" \
      -Wl,-dead_strip \
      -Wl,-fatal_warnings \
      "${link_libraries[@]}" \
      -o "${work}/ExplorerKitFFI-${target}"
    target_binaries+=("${work}/ExplorerKitFFI-${target}")
  done
  xcrun lipo -create "${target_binaries[@]}" -output "${binary}"

  architectures="$(xcrun lipo -archs "${binary}" | tr ' ' '\n' | sort | paste -sd ' ' -)"
  if [ "${architectures}" != "${expected_architectures}" ]; then
    echo "${slice}: expected architectures ${expected_architectures}, got ${architectures}" >&2
    exit 1
  fi

  : > "${work}/dependencies-${slice}.txt"
  : > "${evidence}/build-versions-${slice}.txt"
  # nm, otool and vtool read only the host architecture of a universal binary unless told which.
  for architecture in ${architectures}; do
    xcrun nm -arch "${architecture}" -gjU "${binary}" | sort -u \
      > "${work}/exports-${slice}-${architecture}.txt"
    if ! cmp -s "${exports}" "${work}/exports-${slice}-${architecture}.txt"; then
      diff -u "${exports}" "${work}/exports-${slice}-${architecture}.txt" >&2
      exit 1
    fi
    if ! xcrun otool -arch "${architecture}" -D "${binary}" | tail -n +2 |
      grep -Fxq "${install_name}"; then
      echo "${slice}: unexpected install name" >&2
      exit 1
    fi
    xcrun otool -arch "${architecture}" -L "${binary}" | tail -n +2 | awk '{print $1}' \
      >> "${work}/dependencies-${slice}.txt"
    build_version="${work}/build-version-${slice}-${architecture}.txt"
    xcrun vtool -show-build -arch "${architecture}" "${binary}" > "${build_version}"
    if ! grep -Eq "platform ${vtool_platform}$" "${build_version}" ||
      ! grep -Eq "^ *minos ${minimum//./\\.}$" "${build_version}"; then
      echo "${slice} ${architecture}: expected platform ${vtool_platform} and minos ${minimum}:" >&2
      cat "${build_version}" >&2
      exit 1
    fi
    cat "${build_version}" >> "${evidence}/build-versions-${slice}.txt"
  done
  cp "${exports}" "${evidence}/exports-${slice}.txt"
  sort -u "${work}/dependencies-${slice}.txt" > "${evidence}/dependencies-${slice}.txt"
  while IFS= read -r dependency; do
    case "${dependency}" in
      "${install_name}" | /System/Library/Frameworks/* | /usr/lib/*) ;;
      *) echo "${slice}: unadmitted dynamic dependency: ${dependency}" >&2; exit 1 ;;
    esac
  done < "${evidence}/dependencies-${slice}.txt"

  bun "${here}/scan-private-api.mjs" \
    "${slice}" "${binary}" "${sdk}" "${work}/private-api-scan-${slice}.txt"
  cat "${work}/private-api-scan-${slice}.txt" >> "${evidence}/private-api-scan.txt"

  {
    for architecture in ${architectures}; do
      xcrun nm -arch "${architecture}" -u "${binary}"
      strings -a -arch "${architecture}" "${binary}"
    done
  } | sort -u > "${work}/names-${slice}.txt"
  used_apis="$(
    for api in "${required_reason_apis[@]}"; do
      if grep -Eq "${api#*|}" "${work}/names-${slice}.txt"; then
        echo "${api%%|*}"
      fi
    done | sort -u
  )"
  printf '%s\n' "${used_apis}" > "${evidence}/required-reason-apis-${slice}.txt"
  if [ "${used_apis}" != "${declared_apis}" ]; then
    echo "${slice}: required-reason APIs used (${used_apis//$'\n'/ }) differ from ${privacy_manifest} (${declared_apis//$'\n'/ })" >&2
    exit 1
  fi

  cp "${header}" "${framework}/Headers/ExplorerKitFFI.h"
  cp "${privacy_manifest}" "${framework}/PrivacyInfo.xcprivacy"
  cat > "${framework}/Modules/module.modulemap" <<'EOF'
framework module ExplorerKitFFI {
  umbrella header "ExplorerKitFFI.h"
  export *
  module * { export * }
}
EOF
  cat > "${framework}/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "https://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleDevelopmentRegion</key><string>en</string>
  <key>CFBundleExecutable</key><string>ExplorerKitFFI</string>
  <key>CFBundleIdentifier</key><string>com.kepler.explorerkit.runtime</string>
  <key>CFBundleInfoDictionaryVersion</key><string>6.0</string>
  <key>CFBundleName</key><string>ExplorerKitFFI</string>
  <key>CFBundlePackageType</key><string>FMWK</string>
  <key>CFBundleShortVersionString</key><string>${version}</string>
  <key>CFBundleSupportedPlatforms</key><array><string>${bundle_platform}</string></array>
  <key>CFBundleVersion</key><string>${version}</string>
  <key>MinimumOSVersion</key><string>${minimum}</string>
</dict>
</plist>
EOF

  xcrun dsymutil "${binary}" -o "${dsym}"
  xcrun strip -S -x "${binary}"
  for local_path in "${root}" "${target_dir}" "${cargo_home}" "${HOME}"; do
    if grep -aFq "${local_path}" "${binary}"; then
      echo "${slice}: stripped framework contains local path: ${local_path}" >&2
      exit 1
    fi
  done
  codesign --force --sign - "${framework}"
  codesign --verify --strict --verbose=2 "${framework}"

  xcrun dwarfdump --uuid "${binary}" | awk '{print $2, $3}' | sort \
    > "${evidence}/binary-uuids-${slice}.txt"
  xcrun dwarfdump --uuid "${dsym}" | awk '{print $2, $3}' | sort \
    > "${evidence}/dsym-uuids-${slice}.txt"
  cmp "${evidence}/binary-uuids-${slice}.txt" "${evidence}/dsym-uuids-${slice}.txt"
  frameworks+=(-framework "${framework}" -debug-symbols "${dsym}")
  slice_binaries+=("${slice}=${binary}")
done

xcodebuild -create-xcframework "${frameworks[@]}" -output "${xcframework}"
codesign --force --sign - "${xcframework}"
codesign --verify --strict --verbose=2 "${xcframework}"

plist_value() {
  /usr/libexec/PlistBuddy -c "Print :AvailableLibraries:$1" "${xcframework}/Info.plist" 2>/dev/null
}
libraries="$(
  index=0
  while plist_value "${index}" >/dev/null; do
    printf '%s %s %s %s\n' \
      "$(plist_value "${index}:LibraryIdentifier")" \
      "$(plist_value "${index}:SupportedPlatform")" \
      "$(plist_value "${index}:SupportedPlatformVariant" || echo device)" \
      "$(plist_value "${index}:SupportedArchitectures" | sed -e '1d' -e '$d' | sort | paste -sd ',' - | tr -d ' ')"
    index=$((index + 1))
  done | sort
)"
if [ "${libraries}" != "$(printf '%s\n' "${expected_libraries[@]}" | sort)" ]; then
  echo "XCFramework libraries differ from the expected slices:" >&2
  printf '%s\n' "${libraries}" >&2
  exit 1
fi
printf '%s\n' "${libraries}" > "${evidence}/xcframework-libraries.txt"

mkdir -p "${output}/LICENSES"
cp "${root}/LICENSE" "${output}/LICENSES/ExplorerKit.txt"
bun "${root}/distribution/macos/create-sbom.mjs" \
  "${metadata}" \
  "${output}/ExplorerKit.spdx.json" \
  "${version}" \
  "${created_iso}" \
  "${output}/LICENSES/Cargo" \
  "${output}/THIRD-PARTY-NOTICES.md" \
  "${name}" \
  "${slice_binaries[@]}"

# Opt-in: the iOS lifecycle check, linked against the packaged simulator slice. It
# needs a booted simulator, named by EXPLORERKIT_IOS_SIMULATOR (a UDID or name).
if [ -n "${EXPLORERKIT_IOS_SIMULATOR:-}" ]; then
  simulator_framework="${xcframework}/ios-arm64_x86_64-simulator/ExplorerKitFFI.framework"
  if [ ! -d "${simulator_framework}" ]; then
    echo "EXPLORERKIT_IOS_SIMULATOR is set, but the ${engine_set} set has no iOS simulator slice" >&2
    exit 1
  fi
  if ! EXPLORERKIT_FFI_FRAMEWORK="${simulator_framework}" \
    "${root}/crates/explorerkit-ffi/tests/run_ios_simulator_lifecycle.sh" \
    "${EXPLORERKIT_IOS_SIMULATOR}" > "${work}/ios-simulator-lifecycle.log" 2>&1; then
    cat "${work}/ios-simulator-lifecycle.log" >&2
    exit 1
  fi
  grep -E '^EXPLORERKIT_IOS_FFI' "${work}/ios-simulator-lifecycle.log" \
    > "${evidence}/ios-simulator-lifecycle.txt"
fi

(
  cd "${evidence}"
  shasum -a 256 ./*.txt > SHA256SUMS
)
printf 'XCFramework: %s\n' "${xcframework}"
