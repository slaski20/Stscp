#!/usr/bin/env bash

# Copyright 2026 slaski20
# SPDX-License-Identifier: Apache-2.0

# Builds the optimized application binary and copies it to build/stscp.
# Prints the path of the binary on success. Usage: scripts/build-app.sh [--debug]

set -euo pipefail

# shellcheck source=lib/build-env.sh
. "$(dirname "$0")/lib/build-env.sh"
cd "$STSCP_LINUX_DIR"

PROFILE="release"
if [ "${1:-}" = "--debug" ]; then
    PROFILE="debug"
elif [ $# -gt 0 ]; then
    stscp_die "usage: $0 [--debug]"
fi

stscp_build_env
stscp_log "building stscp ($PROFILE)"
if [ "$PROFILE" = "release" ]; then
    cargo build --release --locked >&2
else
    cargo build --locked >&2
fi

mkdir -p build
install -m755 "target/$PROFILE/stscp" build/stscp
echo "$STSCP_LINUX_DIR/build/stscp"
