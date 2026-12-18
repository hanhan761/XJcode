#!/usr/bin/env bash
set -euo pipefail

PROFILE="release"
JOBS="${JOBS:-4}"
SKIP_TESTS=0

while [[ $# -gt 0 ]]; do
    case "$1" in
        --profile)
            [[ $# -ge 2 ]] || { echo "Missing value for --profile" >&2; exit 2; }
            PROFILE="$2"
            shift 2
            ;;
        --jobs|-j)
            [[ $# -ge 2 ]] || { echo "Missing value for $1" >&2; exit 2; }
            JOBS="$2"
            shift 2
            ;;
        --skip-tests)
            SKIP_TESTS=1
            shift
            ;;
        -h|--help)
            echo "Usage: $0 [--profile dev|release] [--jobs N] [--skip-tests]"
            exit 0
            ;;
        *)
            echo "Unknown option: $1" >&2
            exit 2
            ;;
    esac
done

if [[ "${PROFILE}" != "dev" && "${PROFILE}" != "release" ]]; then
    echo "Invalid profile: ${PROFILE} (expected dev or release)" >&2
    exit 2
fi

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_DIR="$(cd "${SCRIPT_DIR}/.." && pwd)"

if command -v node >/dev/null 2>&1; then
    node "${SCRIPT_DIR}/build-xjcode-formula.mjs"
else
    echo "Warning: node not found, skipping formula.html regeneration" >&2
fi

export CARGO_PROFILE_DEV_DEBUG=0
export CARGO_PROFILE_DEV_INCREMENTAL=false

# On rolling distros where system OpenSSL is 4.x, prefer openssl-3 if installed
# so locked openssl-sys 0.9.x crates build cleanly.
if [[ -z "${OPENSSL_DIR:-}" && -z "${OPENSSL_LIB_DIR:-}" && -f /usr/lib/openssl-3/pkgconfig/openssl.pc ]]; then
    export PKG_CONFIG_PATH="/usr/lib/openssl-3/pkgconfig${PKG_CONFIG_PATH:+:${PKG_CONFIG_PATH}}"
fi

ENGINE_TARGET="${REPO_DIR}/.build/engine"
NATIVE_TARGET="${REPO_DIR}/.build/target"

BUILD_ARGS=(build --locked -j "${JOBS}")
if [[ "${PROFILE}" == "release" ]]; then
    BUILD_ARGS+=(--release)
fi

echo "==> Building codex-cli (xjcode-engine)..."
(
    cd "${REPO_DIR}/codex-rs"
    CARGO_TARGET_DIR="${ENGINE_TARGET}" cargo "${BUILD_ARGS[@]}" -p codex-cli --bin codex
    if [[ "${SKIP_TESTS}" == "0" ]]; then
        CARGO_TARGET_DIR="${ENGINE_TARGET}" cargo test --locked -p codex-core --lib xjtu::tests -j "${JOBS}"
    fi
)

echo "==> Building xjcode-native (xjcode)..."
(
    cd "${REPO_DIR}/xjcode-native"
    CARGO_TARGET_DIR="${NATIVE_TARGET}" cargo "${BUILD_ARGS[@]}" --bin xjcode
    if [[ "${SKIP_TESTS}" == "0" ]]; then
        CARGO_TARGET_DIR="${NATIVE_TARGET}" cargo test --locked --lib -j "${JOBS}"
    fi
)

ARTIFACT_PROFILE="release"
[[ "${PROFILE}" == "dev" ]] && ARTIFACT_PROFILE="debug"

OS_NAME="$(uname -s | tr '[:upper:]' '[:lower:]')"
ARCH_NAME="$(uname -m)"
VERSION="$(sed -n 's/^version = "\([^"]*\)".*/\1/p' "${REPO_DIR}/xjcode-native/Cargo.toml" | head -n 1)"
if [[ -z "${VERSION}" ]]; then
    echo "Failed to parse version from xjcode-native/Cargo.toml" >&2
    exit 1
fi

PACKAGE_DIR="${REPO_DIR}/dist/xjcode-${VERSION}-${OS_NAME}-${ARCH_NAME}-${PROFILE}"
mkdir -p "${PACKAGE_DIR}"

cp -f "${ENGINE_TARGET}/${ARTIFACT_PROFILE}/codex" "${PACKAGE_DIR}/xjcode-engine"
cp -f "${NATIVE_TARGET}/${ARTIFACT_PROFILE}/xjcode" "${PACKAGE_DIR}/xjcode"
chmod +x "${PACKAGE_DIR}/xjcode" "${PACKAGE_DIR}/xjcode-engine"

for doc in LICENSE NOTICE README-XJCODE.md THIRD_PARTY_NOTICES.md; do
    if [[ -f "${REPO_DIR}/${doc}" ]]; then
        cp -f "${REPO_DIR}/${doc}" "${PACKAGE_DIR}/"
    fi
done

(
    cd "${PACKAGE_DIR}"
    if command -v sha256sum >/dev/null 2>&1; then
        sha256sum xjcode xjcode-engine > SHA256SUMS.txt
    elif command -v shasum >/dev/null 2>&1; then
        shasum -a 256 xjcode xjcode-engine > SHA256SUMS.txt
    else
        echo "Warning: neither sha256sum nor shasum found; skipping SHA256SUMS.txt" >&2
    fi
)

echo "==> Built package: ${PACKAGE_DIR}"
