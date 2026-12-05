#!/usr/bin/env bash

# Copyright 2026 slaski20
# SPDX-License-Identifier: Apache-2.0

set -euo pipefail

ROOT_DIR="$(cd "$(dirname "$0")/.." && pwd)"
APP_NAME="stscp"
APP_DIR="build/$APP_NAME.app"
STAGING_DIR="build/dmg-staging"

cd "$ROOT_DIR"

"$ROOT_DIR/scripts/build-app.sh"

# Read the version from the freshly built bundle, not from whatever an earlier build left behind.
VERSION="$(/usr/libexec/PlistBuddy -c 'Print :CFBundleShortVersionString' "$APP_DIR/Contents/Info.plist")"
DMG_NAME="$APP_NAME-$VERSION"
DMG_PATH="build/$DMG_NAME.dmg"

# Ad-hoc sign so the bundle has a stable identity (avoids spurious "app is damaged"
# reports after the round trip through a zip/dmg); it does not satisfy notarization,
# so Gatekeeper will still require a right-click → Open on a machine other than this one.
codesign --force --deep --sign - "$APP_DIR"

rm -rf "$STAGING_DIR" "$DMG_PATH"
mkdir -p "$STAGING_DIR"
cp -R "$APP_DIR" "$STAGING_DIR/"
ln -s /Applications "$STAGING_DIR/Applications"

hdiutil create \
  -volname "$APP_NAME" \
  -srcfolder "$STAGING_DIR" \
  -ov \
  -format UDZO \
  "$DMG_PATH"

rm -rf "$STAGING_DIR"

echo "$ROOT_DIR/$DMG_PATH"
