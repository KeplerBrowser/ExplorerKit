#!/bin/bash
# Builds ExplorerKitFFI.xcframework for one engine set:
#
#   distribution/apple/build-xcframework.sh <engine set>
#
# Two axes, never mixed. The engine set (the engines compiled in) decides which
# build of the library this is; the app developer picks it. Each platform the set
# is built for becomes a slice; Xcode picks it. Every build has the same header,
# module and functions; an engine that is not compiled in returns UNSUPPORTED.
#
# Environment:
#   EXPLORERKIT_ARTIFACT_DIR       a new output folder: under /private/tmp or artifacts/,
#                                  or one named .explorerkit-source
#   EXPLORERKIT_FRAMEWORK_ONLY=1   stop after the checked, signed XCFramework
#   EXPLORERKIT_CODESIGN_IDENTITY  the signing identity; ad-hoc when unset
#   EXPLORERKIT_BINARY_VERSION     must equal the package version
#   EXPLORERKIT_BINARY_SOURCE_URL  the binary pod's download URL
#   EXPLORERKIT_IOS_SIMULATOR      a booted simulator: run the iOS lifecycle check
set -euo pipefail
export LC_ALL=C
export TZ=UTC

known_engine_sets="servo system-webview"
engine_set="${1:-}"
# Engine sets: the explorerkit-ffi Cargo features each compiles in, the slices it
# is built for, and the CocoaPods binary pod its release archive feeds, if any.
case "${engine_set}" in
  servo)
    # Servo only for now. The boundary can host the system web view on macOS too,
    # but the macOS WebKit host compiles in two private selectors, each sent only
    # when WebKit responds to it: _setIconLoadingDelegate:
    # (crates/explorerkit/src/webview/macos/favicon.rs) and _wantsPopup
    # (crates/explorerkit/src/webview/macos.rs). The row becomes servo,system-webview
    # once a set can leave them out, so the shipped framework names neither.
    features=servo
    slices=(macos-arm64_x86_64)
    binary_pod=ExplorerKitMacOSBinary
    ;;
  system-webview)
    features=system-webview
    slices=(ios-arm64 ios-arm64_x86_64-simulator)
    binary_pod=
    ;;
  *)
    echo "usage: $0 <engine set>; known engine sets: ${known_engine_sets}" >&2
    exit 1
    ;;
esac
# Product, platform family and engine set: paths, archives, SBOM and workflow artifact.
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
package_version="$(bun -e 'console.log(require(process.argv[1]).version)' "${package_json}")"
version="${EXPLORERKIT_BINARY_VERSION:-${package_version}}"
if [ "${version}" != "${package_version}" ]; then
  echo "EXPLORERKIT_BINARY_VERSION ${version} does not match package version ${package_version}" >&2
  exit 1
fi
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
signing_identity="${EXPLORERKIT_CODESIGN_IDENTITY:--}"

# Platform check: a Mach-O file, or one architecture of it, was built for the
# slice's platform and minimum.
check_build_version() {
  local build_version="$1" label="$2"
  if ! grep -Eq "platform ${vtool_platform}$" "${build_version}" ||
    ! grep -Eq "^ *minos ${minimum//./\\.}$" "${build_version}"; then
    echo "${label}: expected platform ${vtool_platform} and minos ${minimum}:" >&2
    cat "${build_version}" >&2
    exit 1
  fi
}

# Platform settings per slice.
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
    macos-arm64_x86_64)
      sdk_name=macosx
      bundle_platform=MacOSX
      vtool_platform=MACOS
      minimum=14.0
      slice_targets=(aarch64-apple-darwin x86_64-apple-darwin)
      expected_architectures="arm64 x86_64"
      xcframework_library="macos-arm64_x86_64 macos device arm64,x86_64"
      ;;
    *) echo "No platform settings for slice $1" >&2; exit 1 ;;
  esac
  case "$1" in
    ios-*)
      # The flat iOS bundle. App Store review applies: a private-API finding fails
      # the build, and the privacy manifest declares the required-reason APIs used.
      install_name="@rpath/ExplorerKitFFI.framework/ExplorerKitFFI"
      bundle_contents=
      minimum_key=MinimumOSVersion
      deployment_target=IPHONEOS_DEPLOYMENT_TARGET
      minimum_cflags=
      app_store_checks=gate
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
    macos-*)
      # The versioned macOS bundle. The private-API scan only reports, and the
      # slice carries no privacy manifest.
      install_name="@rpath/ExplorerKitFFI.framework/Versions/A/ExplorerKitFFI"
      bundle_contents=Versions/A
      minimum_key=LSMinimumSystemVersion
      deployment_target=MACOSX_DEPLOYMENT_TARGET
      minimum_cflags="-mmacosx-version-min=${minimum}"
      app_store_checks=report
      link_libraries=(
        -framework AppKit
        -framework QuartzCore
        -framework Foundation
        -framework CoreGraphics
        -framework Security
        -lc++
        -lz
        -framework CoreText
        -framework CoreFoundation
        -framework OpenGL
        -framework CoreVideo
        -framework IOSurface
        -framework Metal
        -lobjc
        -liconv
      )
      ;;
  esac
}

case "${output}" in
  /private/tmp/* | "${root}"/artifacts/* | */.explorerkit-source) ;;
  *) echo "EXPLORERKIT_ARTIFACT_DIR must be under /private/tmp or ${root}/artifacts, or end in /.explorerkit-source" >&2; exit 1 ;;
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

has_servo=0
case ",${features}," in
  *,servo,*) has_servo=1 ;;
esac

# Engine check: a set without Servo has none of it in its dependency tree.
if [ "${has_servo}" = 0 ]; then
  for target in "${rust_targets[@]}"; do
    tree="$(cargo tree --manifest-path "${root}/crates/Cargo.toml" --package explorerkit-ffi \
      --features "${features}" --locked --target "${target}" --edges normal --prefix none --format '{p}')"
    if grep -Eq '^(servo|mozjs|stylo|webrender|surfman)([-_][^ ]*)? v' <<<"${tree}"; then
      echo "${target}: Servo is in the explorerkit-ffi dependency tree" >&2
      exit 1
    fi
  done
fi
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
clang_remap_flags=(
  "-ffile-prefix-map=${HOME}=/home"
  "-ffile-prefix-map=${cargo_home}=/cargo"
  "-ffile-prefix-map=${root}=/src/explorerkit"
  "-ffile-prefix-map=${target_dir}=/target"
)
if [ "${has_servo}" = 1 ]; then
  # Servo builds SpiderMonkey from source, with its own C++ and FreeType.
  export FREETYPE2_NO_PKG_CONFIG=1
  export MOZJS_FROM_SOURCE=1
  # SpiderMonkey's unified sources include each file by a path relative to the
  # object folder that compiles it, so clang spells a Cargo home outside the
  # target directory as "./" and then "../" up to the folder both share. Its object root sits six
  # folders below the target directory, and it compiles from up to three folders
  # below that root.
  shared_parent="${target_dir}"
  until [ "${shared_parent}" = "/" ] ||
    [[ "${cargo_home}" == "${shared_parent}/"* ]]; do
    shared_parent="$(dirname -- "${shared_parent}")"
  done
  shared_prefix="${shared_parent%/}/"
  IFS=/ read -ra target_below_shared <<< "${target_dir#"${shared_prefix}"}"
  for depth in 0 1 2 3; do
    up_count=$((${#target_below_shared[@]} + 6 + depth))
    printf -v up '%*s' "${up_count}" ''
    clang_remap_flags+=(
      "-ffile-prefix-map=./${up// /../}${cargo_home#"${shared_prefix}"}=/cargo"
    )
  done
  # mozjs_sys appends CXXFLAGS directly to "-stdlib=libc++"; keep the leading separator.
  export CXXFLAGS=" ${clang_remap_flags[*]}"
fi
cflags="${CFLAGS:+${CFLAGS} }${clang_remap_flags[*]}"
# The x86_64 macOS target is cross-compiled on an Apple silicon host.
export CC_x86_64_apple_darwin="$(xcrun --find clang) --target=x86_64-apple-darwin"
export CXX_x86_64_apple_darwin="$(xcrun --find clang++) --target=x86_64-apple-darwin"
export AR_x86_64_apple_darwin="$(xcrun --find ar)"

frameworks=()
slice_binaries=()
: > "${evidence}/private-api-scan.txt"
# Build and platform checks, per slice.
for slice in "${slices[@]}"; do
  slice_settings "${slice}"
  sdk="$(xcrun --sdk "${sdk_name}" --show-sdk-path)"
  framework="${stage}/${slice}/ExplorerKitFFI.framework"
  contents="${framework}${bundle_contents:+/${bundle_contents}}"
  binary="${contents}/ExplorerKitFFI"
  dsym="${stage}/${slice}/ExplorerKitFFI.framework.dSYM"
  mkdir -p "${contents}/Headers" "${contents}/Modules"

  target_binaries=()
  for target in "${slice_targets[@]}"; do
    case "${target}" in
      aarch64-apple-ios) clang_target="arm64-apple-ios${minimum}" ;;
      aarch64-apple-ios-sim) clang_target="arm64-apple-ios${minimum}-simulator" ;;
      x86_64-apple-ios) clang_target="x86_64-apple-ios${minimum}-simulator" ;;
      aarch64-apple-darwin) clang_target="arm64-apple-macos${minimum}" ;;
      x86_64-apple-darwin) clang_target="x86_64-apple-macos${minimum}" ;;
      *) echo "No clang target for ${target}" >&2; exit 1 ;;
    esac
    env "${deployment_target}=${minimum}" CFLAGS="${minimum_cflags:+${minimum_cflags} }${cflags}" \
      cargo rustc \
      --manifest-path "${root}/crates/Cargo.toml" \
      --package explorerkit-ffi \
      --features "${features}" \
      --target "${target}" \
      --release \
      --locked
    archive="${target_dir}/${target}/release/libexplorerkit_ffi.a"

    # Engine check: SpiderMonkey's own objects carry the slice's platform and minimum.
    if [ "${has_servo}" = 1 ]; then
      for object_name in jsapi jsglue; do
        members="$(xcrun ar -t "${archive}" | grep -E "(^|-)${object_name}[.]o$" || true)"
        member_count="$(printf '%s\n' "${members}" | sed '/^$/d' | wc -l | tr -d ' ')"
        if [ "${member_count}" != "1" ]; then
          echo "Expected one ${object_name}.o member in ${archive}, got ${member_count}" >&2
          exit 1
        fi
        member="${members}"
        object_dir="${work}/objects/${target}/${object_name}"
        mkdir -p "${object_dir}"
        (
          cd "${object_dir}"
          xcrun ar -x "${archive}" "${member}"
        )
        object_build_version="${object_dir}/${member}.build-version"
        xcrun vtool -show-build "${object_dir}/${member}" > "${object_build_version}"
        check_build_version "${object_build_version}" "${target} ${member}"
        {
          printf '%s %s\n' "${target}" "${member}"
          cat "${object_build_version}"
        } >> "${evidence}/mozjs-object-build-versions.txt"
      done
    fi

    xcrun --sdk "${sdk_name}" clang \
      -dynamiclib \
      -target "${clang_target}" \
      -Wl,-force_load,"${archive}" \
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
    check_build_version "${build_version}" "${slice} ${architecture}"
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

  if ! bun "${here}/scan-private-api.mjs" \
    "${slice}" "${binary}" "${sdk}" "${work}/private-api-scan-${slice}.txt" &&
    [ "${app_store_checks}" = gate ]; then
    exit 1
  fi
  cat "${work}/private-api-scan-${slice}.txt" >> "${evidence}/private-api-scan.txt"

  if [ "${app_store_checks}" = gate ]; then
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
    declared_apis="$(grep -Eo 'NSPrivacyAccessedAPICategory[A-Za-z]+' "${privacy_manifest}" |
      sed 's/^NSPrivacyAccessedAPICategory//' | sort -u)"
    if [ "${used_apis}" != "${declared_apis}" ]; then
      echo "${slice}: required-reason APIs used (${used_apis//$'\n'/ }) differ from ${privacy_manifest} (${declared_apis//$'\n'/ })" >&2
      exit 1
    fi
    cp "${privacy_manifest}" "${contents}/PrivacyInfo.xcprivacy"
  fi

  cp "${header}" "${contents}/Headers/ExplorerKitFFI.h"
  cat > "${contents}/Modules/module.modulemap" <<'EOF'
framework module ExplorerKitFFI {
  umbrella header "ExplorerKitFFI.h"
  export *
  module * { export * }
}
EOF
  info_plist="${contents}${bundle_contents:+/Resources}/Info.plist"
  mkdir -p "$(dirname "${info_plist}")"
  cat > "${info_plist}" <<EOF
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
  <key>${minimum_key}</key><string>${minimum}</string>
</dict>
</plist>
EOF
  if [ -n "${bundle_contents}" ]; then
    ln -s A "${framework}/Versions/Current"
    for entry in ExplorerKitFFI Headers Modules Resources; do
      ln -s "Versions/Current/${entry}" "${framework}/${entry}"
    done
  fi

  xcrun dsymutil "${binary}" -o "${dsym}"
  xcrun strip -S -x "${binary}"
  for local_path in "${root}" "${target_dir}" "${cargo_home}" "${HOME}"; do
    if grep -aFq "${local_path}" "${binary}"; then
      echo "${slice}: stripped framework contains local path: ${local_path}" >&2
      exit 1
    fi
  done
  if [ "${signing_identity}" = "-" ]; then
    codesign --force --sign - "${framework}"
  else
    codesign --force --timestamp --options runtime --sign "${signing_identity}" "${framework}"
  fi
  codesign --verify --strict --verbose=2 "${framework}"

  xcrun dwarfdump --uuid "${binary}" | awk '{print $2, $3}' | sort \
    > "${evidence}/binary-uuids-${slice}.txt"
  xcrun dwarfdump --uuid "${dsym}" | awk '{print $2, $3}' | sort \
    > "${evidence}/dsym-uuids-${slice}.txt"
  cmp "${evidence}/binary-uuids-${slice}.txt" "${evidence}/dsym-uuids-${slice}.txt"

  # Platform check: the AppKit lifecycle, linked against the packaged macOS framework.
  case "${slice}" in
    macos-*)
      native_lifecycle="${work}/macos-native-lifecycle"
      xcrun clang++ -std=c++17 -fobjc-arc \
        -I "${framework}/Headers" \
        -F "${stage}/${slice}" \
        "${root}/crates/explorerkit-ffi/tests/macos_native_lifecycle.mm" \
        -framework ExplorerKitFFI \
        -framework AppKit \
        -o "${native_lifecycle}"
      DYLD_FRAMEWORK_PATH="${stage}/${slice}" "${native_lifecycle}" "${work}/macos-native-lifecycle.result"
      grep -Fxq "passed" "${work}/macos-native-lifecycle.result"
      cp "${work}/macos-native-lifecycle.result" "${evidence}/native-lifecycle-${slice}.txt"
      ;;
  esac

  # A binary pod downloads its whole archive at install, so its debug symbols ship
  # in an archive of their own, outside the XCFramework.
  if [ -n "${binary_pod}" ]; then
    frameworks+=(-framework "${framework}")
  else
    frameworks+=(-framework "${framework}" -debug-symbols "${dsym}")
  fi
  slice_binaries+=("${slice}=${binary}")
done

xcodebuild -create-xcframework "${frameworks[@]}" -output "${xcframework}"
if [ "${signing_identity}" = "-" ]; then
  codesign --force --sign - "${xcframework}"
else
  codesign --force --timestamp --sign "${signing_identity}" "${xcframework}"
fi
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

if [ "${EXPLORERKIT_FRAMEWORK_ONLY:-0}" = "1" ]; then
  printf 'XCFramework: %s\n' "${xcframework}"
  exit 0
fi

mkdir -p "${output}/LICENSES"
cp "${root}/LICENSE" "${output}/LICENSES/ExplorerKit.txt"
bun "${here}/create-sbom.mjs" \
  "${metadata}" \
  "${output}/ExplorerKit.spdx.json" \
  "${version}" \
  "${created_iso}" \
  "${output}/LICENSES/Cargo" \
  "${output}/THIRD-PARTY-NOTICES.md" \
  "${name}" \
  "${slice_binaries[@]}"

# The binary pod's release: the XCFramework with its licences and SBOM, its debug
# symbols, the podspec that pins the archive, and a manifest. The pod ships one
# slice, the one just built.
if [ -n "${binary_pod}" ]; then
  if [ "${#slices[@]}" != 1 ]; then
    echo "The ${binary_pod} release describes one slice; the ${engine_set} set has ${#slices[@]}" >&2
    exit 1
  fi
  release_zip="ExplorerKit-${name}-${version}.zip"
  dsym_zip="ExplorerKit-${name}-${version}-dSYM.zip"
  source_url="${EXPLORERKIT_BINARY_SOURCE_URL:-https://github.com/KeplerBrowser/ExplorerKit/releases/download/v${version}/${release_zip}}"
  archive_timestamp="$(date -u -r "${created}" '+%Y%m%d%H%M.%S')"
  release_files=(ExplorerKitFFI.xcframework LICENSES ExplorerKit.spdx.json THIRD-PARTY-NOTICES.md)
  (
    cd "${output}"
    find "${release_files[@]}" -exec touch -h -t "${archive_timestamp}" {} +
    find "${release_files[@]}" -print | LC_ALL=C sort | zip -X -q -y "${release_zip}" -@
  )
  (
    cd "$(dirname "${dsym}")"
    find ExplorerKitFFI.framework.dSYM -exec touch -h -t "${archive_timestamp}" {} +
    find ExplorerKitFFI.framework.dSYM -print | LC_ALL=C sort | zip -X -q -y "${output}/${dsym_zip}" -@
  )

  release_sha256="$(shasum -a 256 "${output}/${release_zip}" | awk '{print $1}')"
  sed \
    -e "s/__VERSION__/${version}/g" \
    -e "s@__SOURCE_URL__@${source_url}@g" \
    -e "s/__SHA256__/${release_sha256}/g" \
    "${here}/${binary_pod}.podspec.template" \
    > "${output}/${binary_pod}.podspec"
  if grep -Eq '__[A-Z0-9_]+__' "${output}/${binary_pod}.podspec"; then
    echo "Generated binary podspec contains an unresolved placeholder" >&2
    exit 1
  fi

  cat > "${output}/manifest.json" <<EOF
{
  "version": "${version}",
  "engineSet": "${engine_set}",
  "architectures": [$(printf '"%s", ' ${architectures} | sed 's/, $//')],
  "minimumMacOSVersion": "${minimum}",
  "installName": "${install_name}",
  "privateHeaderSHA256": "$(cat "${evidence}/header-sha256.txt")",
  "binarySHA256": "$(shasum -a 256 "${binary}" | awk '{print $1}')",
  "binarySize": $(stat -f '%z' "${binary}"),
  "releaseSHA256": "${release_sha256}",
  "releaseSize": $(stat -f '%z' "${output}/${release_zip}"),
  "dSYMReleaseSHA256": "$(shasum -a 256 "${output}/${dsym_zip}" | awk '{print $1}')",
  "dSYMReleaseSize": $(stat -f '%z' "${output}/${dsym_zip}"),
  "signing": "$([ "${signing_identity}" = "-" ] && echo ad-hoc || echo signed)",
  "mozjsBuild": "MOZJS_FROM_SOURCE=${MOZJS_FROM_SOURCE:-0}",
  "nativeLifecycleArchitecture": "$(uname -m)",
  "xcode": "$(xcodebuild -version | paste -sd ' ' -)",
  "rustc": "$(rustc --version)",
  "sourceRevision": "$(git -C "${root}" rev-parse HEAD)"
}
EOF
  (
    cd "${output}"
    shasum -a 256 "${release_zip}" "${dsym_zip}" ExplorerKit.spdx.json "${binary_pod}.podspec" > SHA256SUMS
  )
fi

(
  cd "${evidence}"
  shasum -a 256 ./*.txt > SHA256SUMS
)
printf 'XCFramework: %s\n' "${xcframework}"
