#!/usr/bin/env bash
set -euo pipefail

# Build self-contained static musl binaries for Linux x86_64 and/or aarch64.
# Usage:
#   ./scripts/build-musl.sh                          # defaults to x86_64-unknown-linux-musl
#   ./scripts/build-musl.sh aarch64-unknown-linux-musl
#   ./scripts/build-musl.sh all

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
DIST_DIR="${ROOT_DIR}/dist"
TARGET_ARG="${1:-x86_64-unknown-linux-musl}"

mkdir -p "${DIST_DIR}"

build_target() {
    local target="$1"
    echo "==> Building mcugs for ${target} (release, static musl)"

    if ! rustup target list --installed | grep -qx "${target}"; then
        echo "Installing rustup target ${target}..."
        rustup target add "${target}"
    fi

    local extra_env=()
    if [[ "${target}" == "aarch64-unknown-linux-musl" ]]; then
        if command -v aarch64-linux-gnu-gcc >/dev/null 2>&1; then
            extra_env+=(CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_LINKER=aarch64-linux-gnu-gcc)
        elif command -v aarch64-linux-musl-gcc >/dev/null 2>&1; then
            extra_env+=(CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_LINKER=aarch64-linux-musl-gcc)
        fi
    fi

    env "${extra_env[@]}" RUSTFLAGS="-C target-feature=+crt-static" \
        cargo build --manifest-path "${ROOT_DIR}/Cargo.toml" \
        --release --target "${target}" --bin mcugs

    local bin_src="${ROOT_DIR}/target/${target}/release/mcugs"
    local bin_dst="${DIST_DIR}/mcugs-${target}"
    cp "${bin_src}" "${bin_dst}"

    if command -v strip >/dev/null 2>&1 && [[ "${target}" == "x86_64-unknown-linux-musl" ]]; then
        strip "${bin_dst}" || true
    fi

    (
        cd "${DIST_DIR}"
        sha256sum "mcugs-${target}" > "mcugs-${target}.sha256"
    )

    if command -v file >/dev/null 2>&1; then
        file "${bin_dst}"
    fi
    echo "==> Artifact ready: ${bin_dst}"
}

if [[ "${TARGET_ARG}" == "all" ]]; then
    build_target "x86_64-unknown-linux-musl"
    build_target "aarch64-unknown-linux-musl"
else
    build_target "${TARGET_ARG}"
fi
