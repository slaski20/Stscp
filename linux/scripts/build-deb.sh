#!/usr/bin/env bash

# Copyright 2026 slaski20
# SPDX-License-Identifier: Apache-2.0

# Builds portable installation packages: build/stscp_<version>_<arch>.deb for amd64 (Intel/AMD)
# and arm64 (ARM, e.g. Ubuntu in a VM on an Apple silicon Mac). Each package installs on
# Ubuntu 22.04+, Debian 12+ and other Debian-based systems with GTK 4.6+, whatever machine
# built it: the binaries are linked against glibc 2.35 and the GTK of Ubuntu 22.04 with zig.
#
# Usage: scripts/build-deb.sh [--arch amd64|arm64]...    (default: both)
# Prints the package paths. Install one with: sudo apt install ./build/stscp_<version>_<arch>.deb
#
# DEBFULLNAME / DEBEMAIL (Debian convention) name the packager.

set -euo pipefail

# shellcheck source=lib/cross-env.sh
. "$(dirname "$0")/lib/cross-env.sh"
cd "$STSCP_LINUX_DIR"

ARCHES=()
while [ $# -gt 0 ]; do
    case "$1" in
        --arch)
            [ $# -ge 2 ] || stscp_die "--arch needs a value (amd64 or arm64)"
            stscp_rust_target "$2" >/dev/null
            ARCHES+=("$2")
            shift 2
            ;;
        *) stscp_die "usage: $0 [--arch amd64|arm64]..." ;;
    esac
done
[ ${#ARCHES[@]} -gt 0 ] || ARCHES=(amd64 arm64)

for tool in dpkg-deb readelf curl xz; do
    command -v "$tool" >/dev/null 2>&1 || stscp_die "$tool not found"
done

stscp_ensure_cargo
# The host pkg-config (or the locally prepared one) answers for every target, pointed at
# per-architecture files through STSCP_PKG_CONFIG_LIBDIR / PKG_CONFIG_LIBDIR.
stscp_ensure_gtk_dev
stscp_ensure_zig
stscp_ensure_zigbuild

VERSION="$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -n 1)"
APP_ID="io.github.slaski20.stscp"
MAINTAINER="${DEBFULLNAME:-slaski20}${DEBEMAIL:+ <$DEBEMAIL>}"

build_binary() {
    local arch="$1" target libdir pcdir
    target="$(stscp_rust_target "$arch")"
    stscp_ensure_rust_target "$target"
    libdir="$(stscp_prepare_link_libs "$arch")"
    pcdir="$STSCP_BUILD_ENV/pkgconfig-$arch"
    stscp_write_cross_pkg_config "$libdir" "$pcdir"
    stscp_log "building stscp for $arch (glibc $STSCP_GLIBC)"
    STSCP_PKG_CONFIG_LIBDIR="$pcdir" PKG_CONFIG_LIBDIR="$pcdir" PKG_CONFIG_ALLOW_CROSS=1 \
        cargo zigbuild --release --locked --target "$target.$STSCP_GLIBC" >&2
    mkdir -p build
    install -m755 "target/$target/release/stscp" "build/stscp-$arch"
}

# The newest glibc symbol version the binary uses.
required_glibc() {
    readelf -W --version-info "$1" | grep -o 'GLIBC_[0-9][0-9.]*' | sed 's/GLIBC_//' | sort -Vu | tail -n 1
}

package() {
    local arch="$1" binary="build/stscp-$arch"
    local stage="$STSCP_LINUX_DIR/build/deb/stscp_${VERSION}_${arch}"
    local output="$STSCP_LINUX_DIR/build/stscp_${VERSION}_${arch}.deb"
    local glibc
    glibc="$(required_glibc "$binary")"
    [ -n "$glibc" ] || stscp_die "cannot read the glibc version required by $binary"

    stscp_log "packaging $(basename "$output") (needs glibc >= $glibc, GTK >= 4.6)"
    rm -rf "$stage"
    install -Dm755 "$binary" "$stage/usr/bin/stscp"
    install -Dm644 "data/$APP_ID.desktop" "$stage/usr/share/applications/$APP_ID.desktop"
    local size
    for size in 128 256 512; do
        install -Dm644 "data/icons/hicolor/${size}x${size}/apps/$APP_ID.png" \
            "$stage/usr/share/icons/hicolor/${size}x${size}/apps/$APP_ID.png"
    done
    install -Dm644 ../LICENSE "$stage/usr/share/doc/stscp/copyright"

    mkdir -p "$stage/DEBIAN"
    cat > "$stage/DEBIAN/control" <<EOF
Package: stscp
Version: $VERSION
Section: net
Priority: optional
Architecture: $arch
Installed-Size: $(du -sk "$stage/usr" | cut -f1)
Depends: libc6 (>= $glibc), libgtk-4-1 (>= 4.6), openssh-client (>= 1:8.4), tar, glib-networking
Maintainer: $MAINTAINER
Description: Lightweight two-pane SFTP client
 stscp shows a local file browser next to a remote one and copies or moves
 files between them over SSH. It drives the system OpenSSH client with a
 shared ControlMaster connection, supports SSH keys, ssh-agent and passwords
 (kept in memory only), and sends folders as a single tar stream.
EOF
    dpkg-deb --root-owner-group --build "$stage" "$output" >&2
    echo "$output"
}

for arch in "${ARCHES[@]}"; do
    build_binary "$arch"
    package "$arch"
done
