#!/usr/bin/env bash

# Copyright 2026 slaski20
# SPDX-License-Identifier: Apache-2.0

# Sourced by the build scripts: makes `cargo` and GTK 4 development files available.
#
# With `libgtk-4-dev` installed (`sudo apt install libgtk-4-dev pkg-config`) nothing else is
# needed. Without it, and without root, the development packages are downloaded with
# `apt-get download` (no installation) into linux/.build-env/ and pkg-config is pointed at
# simplified copies of their .pc files, linked against the GTK runtime already installed.
# Rust's GTK bindings only need pkg-config and the shared libraries, not the C headers.
#
# STSCP_NO_LOCAL_GTK_DEV=1 disables that fallback.

STSCP_LINUX_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
STSCP_BUILD_ENV="$STSCP_LINUX_DIR/.build-env"
STSCP_MIN_GTK="4.6"

stscp_log() {
    printf '==> %s\n' "$*" >&2
}

stscp_die() {
    printf 'error: %s\n' "$*" >&2
    exit 1
}

stscp_ensure_cargo() {
    if ! command -v cargo >/dev/null 2>&1 && [ -f "$HOME/.cargo/env" ]; then
        # shellcheck source=/dev/null
        . "$HOME/.cargo/env"
    fi
    command -v cargo >/dev/null 2>&1 || stscp_die "cargo not found. Install Rust 1.80+:
    curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh"
}

# Path of an installed shared library (e.g. libgtk-4.so.1) for `-lgtk-4`.
stscp_find_library() {
    # ldconfig lives in /sbin, which is often not on a regular user's PATH.
    local ldconfig
    ldconfig="$(command -v ldconfig || echo /sbin/ldconfig)"
    "$ldconfig" -p 2>/dev/null | awk -v want="lib$1.so." 'index($1, want) == 1 { print $NF; exit }'
}

stscp_prepare_local_gtk_dev() {
    local root="$STSCP_BUILD_ENV/gtk-dev"
    local debs="$root/debs" extracted="$root/root" pcdir="$root/pc" libdir="$root/lib" bindir="$root/bin"

    [ -n "$(stscp_find_library gtk-4)" ] ||
        stscp_die "the GTK 4 runtime (libgtk-4-1) is not installed: sudo apt install libgtk-4-1"
    command -v apt-get >/dev/null 2>&1 && command -v dpkg >/dev/null 2>&1 ||
        stscp_die "GTK 4 development files not found: install libgtk-4-dev and pkg-config"

    if [ ! -x "$bindir/pkg-config" ]; then
        stscp_log "libgtk-4-dev is not installed; preparing GTK development files locally (no root needed)"
        stscp_log "for a regular setup run: sudo apt install libgtk-4-dev pkg-config"
        rm -rf "$extracted" "$pcdir" "$libdir" "$bindir"
        mkdir -p "$debs" "$extracted" "$pcdir" "$libdir" "$bindir"

        local packages=(libgtk-4-dev libglib2.0-dev libcairo2-dev libpango1.0-dev libgdk-pixbuf-2.0-dev
                        libgraphene-1.0-dev libharfbuzz-dev)
        local real_pkg_config=""
        if command -v pkg-config >/dev/null 2>&1; then
            real_pkg_config="$(command -v pkg-config)"
        else
            packages+=(libpkgconf3)
            # Ubuntu 23.04+ ships the binary in pkgconf-bin; older releases in pkgconf.
            if apt-cache show pkgconf-bin >/dev/null 2>&1; then packages+=(pkgconf-bin); else packages+=(pkgconf); fi
        fi
        local package
        for package in "${packages[@]}"; do
            if ! ls "$debs/${package}_"*.deb >/dev/null 2>&1; then
                stscp_log "downloading $package"
                (cd "$debs" && apt-get download "$package" >/dev/null) || stscp_die "cannot download $package"
            fi
        done
        local deb
        for deb in "$debs"/*.deb; do
            dpkg -x "$deb" "$extracted"
        done

        local source_pc
        source_pc="$(dirname "$(find "$extracted" -path '*/pkgconfig/gtk4.pc' | head -n 1)")"
        [ -d "$source_pc" ] || stscp_die "gtk4.pc missing from the downloaded packages"
        local pc version libs flag name library
        for pc in gtk4 glib-2.0 gobject-2.0 gio-2.0 gmodule-2.0 cairo cairo-gobject pango pangocairo \
                  gdk-pixbuf-2.0 graphene-1.0 graphene-gobject-1.0 harfbuzz; do
            [ -f "$source_pc/$pc.pc" ] || continue
            version="$(sed -n 's/^Version:[[:space:]]*//p' "$source_pc/$pc.pc")"
            libs="$(sed -n 's/^Libs:[[:space:]]*//p' "$source_pc/$pc.pc" | grep -o -- '-l[^[:space:]]*' | tr '\n' ' ' || true)"
            for flag in $libs; do
                name="${flag#-l}"
                library="$(stscp_find_library "$name")"
                [ -n "$library" ] || stscp_die "runtime library lib$name is not installed"
                ln -sf "$library" "$libdir/lib$name.so"
            done
            # Without Requires: the real files pull in many more -dev packages (vulkan, epoxy, ...).
            printf 'Name: %s\nDescription: %s (stscp local build stub)\nVersion: %s\nLibs: -L%s %s\nCflags:\n' \
                "$pc" "$pc" "$version" "$libdir" "$libs" > "$pcdir/$pc.pc"
        done

        if [ -n "$real_pkg_config" ]; then
            printf '#!/bin/sh\nPKG_CONFIG_LIBDIR="${STSCP_PKG_CONFIG_LIBDIR:-%s}" exec %q "$@"\n' "$pcdir" "$real_pkg_config" > "$bindir/pkg-config"
        else
            local pkgconf pkgconf_lib
            pkgconf="$(find "$extracted" -type f -name pkgconf -perm -u+x | head -n 1)"
            pkgconf_lib="$(dirname "$(find "$extracted" -name 'libpkgconf.so.*' | head -n 1)")"
            [ -n "$pkgconf" ] || stscp_die "pkgconf missing from the downloaded packages"
            printf '#!/bin/sh\nLD_LIBRARY_PATH=%q PKG_CONFIG_LIBDIR="${STSCP_PKG_CONFIG_LIBDIR:-%s}" exec %q "$@"\n' \
                "$pkgconf_lib" "$pcdir" "$pkgconf" > "$bindir/pkg-config"
        fi
        chmod +x "$bindir/pkg-config"
    fi
    export PATH="$bindir:$PATH"
    "$bindir/pkg-config" --atleast-version="$STSCP_MIN_GTK" gtk4 ||
        stscp_die "the local GTK development files are older than $STSCP_MIN_GTK"
}

stscp_ensure_gtk_dev() {
    if command -v pkg-config >/dev/null 2>&1 && pkg-config --exists gtk4; then
        pkg-config --atleast-version="$STSCP_MIN_GTK" gtk4 ||
            stscp_die "GTK $(pkg-config --modversion gtk4) found; stscp needs GTK $STSCP_MIN_GTK or newer"
        return
    fi
    if [ "${STSCP_NO_LOCAL_GTK_DEV:-0}" = "1" ]; then
        stscp_die "GTK 4 development files not found: sudo apt install libgtk-4-dev pkg-config"
    fi
    stscp_prepare_local_gtk_dev
}

stscp_build_env() {
    stscp_ensure_cargo
    stscp_ensure_gtk_dev
}
