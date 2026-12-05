#!/usr/bin/env bash

# Copyright 2026 slaski20
# SPDX-License-Identifier: Apache-2.0

# Sourced by build-release.sh: tools for portable builds of every architecture.
#
# - zig (via cargo-zigbuild) links against an older glibc, so one binary runs on every
#   distribution with GTK 4.6+, and links for other CPUs without a cross toolchain.
# - The GTK libraries of each architecture are only needed for linking. They are taken from
#   Ubuntu 22.04 (the oldest release with GTK 4.6) and kept in linux/.build-env/.
#
# Everything is downloaded once into linux/.build-env/ (no root, nothing installed system-wide).

# shellcheck source=build-env.sh
. "$(dirname "${BASH_SOURCE[0]}")/build-env.sh"

STSCP_TOOLS="$STSCP_BUILD_ENV/tools"
STSCP_ZIG_VERSION="0.14.1"
# Oldest glibc to support: Ubuntu 22.04 (2.35) is also the first release with GTK 4.6.
STSCP_GLIBC="2.35"
STSCP_UBUNTU_BASE="jammy"

# Shared libraries the GTK bindings link against, and the Ubuntu 22.04 packages that hold them.
STSCP_LINK_PACKAGES=(libgtk-4-1 libglib2.0-0 libcairo2 libcairo-gobject2 libpango-1.0-0
                     libpangocairo-1.0-0 libgdk-pixbuf-2.0-0 libgraphene-1.0-0 libharfbuzz0b)

# Rust target and Debian architecture names.
stscp_rust_target() {
    case "$1" in
        amd64) echo x86_64-unknown-linux-gnu ;;
        arm64) echo aarch64-unknown-linux-gnu ;;
        *) stscp_die "unsupported architecture: $1 (supported: amd64 arm64)" ;;
    esac
}

stscp_ubuntu_mirror() {
    case "$1" in
        amd64) echo "http://archive.ubuntu.com/ubuntu" ;;
        *) echo "http://ports.ubuntu.com/ubuntu-ports" ;;
    esac
}

stscp_ensure_zig() {
    local host
    case "$(uname -m)" in
        x86_64) host=x86_64 ;;
        aarch64) host=aarch64 ;;
        *) stscp_die "no zig download for $(uname -m)" ;;
    esac
    local dir="$STSCP_TOOLS/zig-$host-linux-$STSCP_ZIG_VERSION"
    if [ ! -x "$dir/zig" ]; then
        stscp_log "downloading zig $STSCP_ZIG_VERSION"
        mkdir -p "$STSCP_TOOLS"
        curl -sSfL "https://ziglang.org/download/$STSCP_ZIG_VERSION/zig-$host-linux-$STSCP_ZIG_VERSION.tar.xz" |
            tar -xJ -C "$STSCP_TOOLS" || stscp_die "cannot download zig"
    fi
    export PATH="$dir:$PATH"
}

stscp_ensure_zigbuild() {
    export PATH="$STSCP_TOOLS/cargo/bin:$PATH"
    if ! command -v cargo-zigbuild >/dev/null 2>&1; then
        stscp_log "installing cargo-zigbuild into $STSCP_TOOLS"
        cargo install --locked --quiet --root "$STSCP_TOOLS/cargo" cargo-zigbuild >&2 ||
            stscp_die "cannot install cargo-zigbuild"
    fi
}

stscp_ensure_rust_target() {
    local target="$1"
    if ! rustup target list --installed 2>/dev/null | grep -qx "$target"; then
        stscp_log "adding Rust target $target"
        rustup target add "$target" >&2 || stscp_die "cannot add Rust target $target"
    fi
}

# Downloads the Ubuntu 22.04 runtime packages of `arch` and prepares a link directory with
# `lib<name>.so` links. Prints that directory.
stscp_prepare_link_libs() {
    local arch="$1"
    local root="$STSCP_BUILD_ENV/sysroot-$arch"
    local libdir="$root/lib"
    if [ -f "$libdir/.complete" ]; then
        # Links are absolute: refresh them in case the project folder moved since the download.
        stscp_link_sysroot_libs "$root" "$libdir"
        echo "$libdir"
        return
    fi
    rm -rf "$root"
    mkdir -p "$root/debs" "$root/root" "$libdir"
    local mirror index
    mirror="$(stscp_ubuntu_mirror "$arch")"
    index="$root/Packages"
    stscp_log "downloading the Ubuntu $STSCP_UBUNTU_BASE package index for $arch"
    curl -sSfL "$mirror/dists/$STSCP_UBUNTU_BASE/main/binary-$arch/Packages.xz" | xz -d > "$index" ||
        stscp_die "cannot download the package index for $arch"
    local package filename
    for package in "${STSCP_LINK_PACKAGES[@]}"; do
        filename="$(awk -v want="$package" '
            /^Package: / { current = $2 }
            /^Filename: / && current == want { print $2; exit }' "$index")"
        [ -n "$filename" ] || stscp_die "$package not found for $arch"
        stscp_log "downloading $package ($arch)"
        curl -sSfL -o "$root/debs/$(basename "$filename")" "$mirror/$filename" ||
            stscp_die "cannot download $package"
        dpkg -x "$root/debs/$(basename "$filename")" "$root/root"
    done
    stscp_link_sysroot_libs "$root" "$libdir"
    touch "$libdir/.complete"
    echo "$libdir"
}

# Points `libdir/lib<name>.so` at the libraries unpacked in `root/root`.
stscp_link_sysroot_libs() {
    local root="$1" libdir="$2" library name
    while IFS= read -r library; do
        name="$(basename "$library")"
        # libgtk-4.so.1.600.9 -> libgtk-4.so
        ln -sfn "$library" "$libdir/${name%%.so.*}.so"
    done < <(find "$root/root" -name 'lib*.so.*' -type f)
}

# pkg-config files that point the GTK bindings at `libdir` (versions from Ubuntu 22.04).
stscp_write_cross_pkg_config() {
    local libdir="$1" pcdir="$2"
    mkdir -p "$pcdir"
    local entry pc version libs
    for entry in "gtk4 4.6.9 -lgtk-4" "glib-2.0 2.72.4 -lglib-2.0" "gobject-2.0 2.72.4 -lgobject-2.0" \
                 "gio-2.0 2.72.4 -lgio-2.0" "gmodule-2.0 2.72.4 -lgmodule-2.0" "cairo 1.16.0 -lcairo" \
                 "cairo-gobject 1.16.0 -lcairo-gobject" "pango 1.50.6 -lpango-1.0" \
                 "pangocairo 1.50.6 -lpangocairo-1.0" "gdk-pixbuf-2.0 2.42.8 -lgdk_pixbuf-2.0" \
                 "graphene-1.0 1.10.8 -lgraphene-1.0" "graphene-gobject-1.0 1.10.8 -lgraphene-1.0" \
                 "harfbuzz 2.7.4 -lharfbuzz"; do
        read -r pc version libs <<<"$entry"
        printf 'Name: %s\nDescription: %s (stscp cross build stub)\nVersion: %s\nLibs: -L%s %s\nCflags:\n' \
            "$pc" "$pc" "$version" "$libdir" "$libs" > "$pcdir/$pc.pc"
    done
}
