#!/usr/bin/env bash

# Copyright 2026 slaski20
# SPDX-License-Identifier: Apache-2.0

set -euo pipefail

ROOT_DIR="$(cd "$(dirname "$0")/.." && pwd)"
APP_NAME="stscp"
APP_DIR="build/$APP_NAME.app"
CONTENTS_DIR="$APP_DIR/Contents"
MACOS_DIR="$CONTENTS_DIR/MacOS"
RESOURCES_DIR="$CONTENTS_DIR/Resources"

cd "$ROOT_DIR"

# Clang module caches embed absolute paths; after the checkout is moved or
# renamed they fail with "was compiled with module cache path ...". Reset them.
if [[ -f ".cache/root-path" && "$(cat .cache/root-path)" != "$ROOT_DIR" ]]; then
    rm -rf ".cache" ".tmp"
fi
mkdir -p ".cache"
printf '%s' "$ROOT_DIR" > ".cache/root-path"

mkdir -p "$MACOS_DIR" "$RESOURCES_DIR" ".tmp" ".cache/clang"

if ! command -v xcrun > /dev/null 2>&1; then
    echo "xcrun not found: this script builds the macOS app and needs Xcode or the Command Line Tools" >&2
    echo "(xcode-select --install). On Linux use linux/scripts/build-app.sh or linux/run.sh." >&2
    exit 1
fi

SWIFTC="$(xcrun --find swiftc)"
SDK_PATH="${STSCP_SDK_PATH:-$(xcrun --sdk macosx --show-sdk-path)}"
TARGET="$(uname -m)-apple-macosx13.0"
export TMPDIR="$ROOT_DIR/.tmp"
export XDG_CACHE_HOME="$ROOT_DIR/.cache"
export CLANG_MODULE_CACHE_PATH="$ROOT_DIR/.cache/clang"

# Check SwiftUI macro support before compiling the application. Some CLT installs
# select a newer SDK without providing the compiler plugins that SDK requires.
supports_swiftui() {
  printf 'import SwiftUI\nstruct SDKProbe { @State var value = 0 }\n' |
    "$SWIFTC" -sdk "$1" -target "$TARGET" -swift-version 6 -typecheck - \
      > "$ROOT_DIR/.tmp/sdk-probe.log" 2>&1
}

if ! supports_swiftui "$SDK_PATH"; then
  SELECTED_SDK=""
  if [ -z "${STSCP_SDK_PATH:-}" ]; then
    SDK_DIR="$(dirname "$SDK_PATH")"
    while IFS= read -r version; do
      candidate="$SDK_DIR/MacOSX$version"
      [ -d "$candidate" ] && [ ! -L "$candidate" ] || continue
      if supports_swiftui "$candidate"; then
        SELECTED_SDK="$candidate"
        break
      fi
    done < <(for candidate in "$SDK_DIR"/MacOSX[0-9]*.sdk; do
      printf '%s\n' "${candidate##*/MacOSX}"
    done | sort -t . -k1,1nr -k2,2nr)
  fi
  if [ -z "$SELECTED_SDK" ]; then
    cat "$ROOT_DIR/.tmp/sdk-probe.log" >&2
    echo "No compatible SwiftUI SDK found. Select a complete Xcode/CLT installation or set STSCP_SDK_PATH." >&2
    exit 1
  fi
  SDK_PATH="$SELECTED_SDK"
  echo "Using compatible SDK: $SDK_PATH" >&2
fi

"$SWIFTC" \
  -sdk "$SDK_PATH" \
  -target "$TARGET" \
  -swift-version 6 \
  -parse-as-library \
  -o "$MACOS_DIR/$APP_NAME" \
  Sources/stscp/*.swift

cat > "$CONTENTS_DIR/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleExecutable</key>
  <string>$APP_NAME</string>
  <key>CFBundleIdentifier</key>
  <string>io.github.slaski20.stscp</string>
  <key>CFBundleName</key>
  <string>stscp</string>
  <key>CFBundleDisplayName</key>
  <string>stscp</string>
  <key>CFBundlePackageType</key>
  <string>APPL</string>
  <key>CFBundleShortVersionString</key>
  <string>0.2.0</string>
  <key>CFBundleVersion</key>
  <string>3</string>
  <key>LSMinimumSystemVersion</key>
  <string>13.0</string>
  <key>NSHighResolutionCapable</key>
  <true/>
  <key>CFBundleIconFile</key>
  <string>AppIcon</string>
  <key>NSDownloadsFolderUsageDescription</key>
  <string>stscp needs access to Downloads to upload, download and move your files.</string>
  <key>NSDocumentsFolderUsageDescription</key>
  <string>stscp needs access to Documents to upload, download and move your files.</string>
  <key>NSDesktopFolderUsageDescription</key>
  <string>stscp needs access to Desktop to upload, download and move your files.</string>
  <key>NSRemovableVolumesUsageDescription</key>
  <string>stscp needs access to removable volumes to transfer files stored on them.</string>
  <key>NSNetworkVolumesUsageDescription</key>
  <string>stscp needs access to network volumes to transfer files stored on them.</string>
  <key>NSAppTransportSecurity</key>
  <dict>
    <!-- Plain http:// to a local Ollama server (localhost, .local names). -->
    <key>NSAllowsLocalNetworking</key>
    <true/>
  </dict>
</dict>
</plist>
PLIST

if [ -f "Resources/AppIcon.icns" ]; then
  cp "Resources/AppIcon.icns" "$RESOURCES_DIR/AppIcon.icns"
fi

chmod +x "$MACOS_DIR/$APP_NAME"
touch "$APP_DIR"

echo "$ROOT_DIR/$APP_DIR"
