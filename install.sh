#!/usr/bin/env sh
set -eu

REPO="CettaOstr1xs/Cremlyn"
VERSION="${CREMLYN_VERSION:-latest}"
BIN_NAME="cremlyn"

usage() {
    cat <<'EOF'
Install Cremlyn on Linux (x86_64 / aarch64).

Usage:
  install.sh [--dir PATH] [--version TAG]

Options:
  --dir PATH       Installation directory (defaults to /usr/local/bin if writable, else ~/.local/bin)
  --version TAG    Release tag (e.g. v0.1.0) or "latest" (default: latest)
  -h, --help       Show this help text
EOF
}

INSTALL_DIR="${CREMLYN_INSTALL_DIR:-}"
while [ "$#" -gt 0 ]; do
    case "$1" in
        --dir)
            [ "$#" -ge 2 ] || { echo "error: --dir requires a path" >&2; exit 1; }
            INSTALL_DIR="$2"
            shift 2
            ;;
        --version)
            [ "$#" -ge 2 ] || { echo "error: --version requires a tag" >&2; exit 1; }
            VERSION="$2"
            shift 2
            ;;
        -h|--help)
            usage
            exit 0
            ;;
        *)
            echo "error: unknown argument: $1" >&2
            usage >&2
            exit 1
            ;;
    esac
done

OS="$(uname -s)"
if [ "$OS" != "Linux" ]; then
    echo "error: Cremlyn targets Linux (detected: $OS)" >&2
    exit 1
fi

ARCH="$(uname -m)"
case "$ARCH" in
    x86_64|amd64)
        TARGET_ARCH="x86_64"
        ;;
    aarch64|arm64)
        TARGET_ARCH="aarch64"
        ;;
    *)
        echo "error: unsupported Linux architecture: $ARCH (supported: x86_64, aarch64)" >&2
        exit 1
        ;;
esac

if ! command -v curl >/dev/null 2>&1; then
    echo "error: curl is required to download Cremlyn" >&2
    exit 1
fi

if [ -z "$INSTALL_DIR" ]; then
    if [ -w /usr/local/bin ]; then
        INSTALL_DIR="/usr/local/bin"
    else
        INSTALL_DIR="${XDG_BIN_HOME:-$HOME/.local/bin}"
    fi
fi

ARCHIVE="cremlyn-linux-${TARGET_ARCH}.tar.gz"
if [ "$VERSION" = "latest" ]; then
    BASE_URL="https://github.com/${REPO}/releases/latest/download"
else
    case "$VERSION" in
        v*) ;;
        *) VERSION="v${VERSION}" ;;
    esac
    BASE_URL="https://github.com/${REPO}/releases/download/${VERSION}"
fi

TMP_DIR="$(mktemp -d)"
trap 'rm -rf "$TMP_DIR"' EXIT INT TERM

echo "Downloading ${ARCHIVE} (${VERSION})..."
if ! curl -fsSL "${BASE_URL}/${ARCHIVE}" -o "${TMP_DIR}/${ARCHIVE}"; then
    echo "error: failed to download ${BASE_URL}/${ARCHIVE}" >&2
    echo "hint: verify a GitHub release exists, or build from source via:" >&2
    echo "  cargo install --git https://github.com/${REPO} cremlyn-cli" >&2
    exit 1
fi

if command -v sha256sum >/dev/null 2>&1; then
    if curl -fsSL "${BASE_URL}/SHA256SUMS" -o "${TMP_DIR}/SHA256SUMS"; then
        EXPECTED="$(awk -v file="$ARCHIVE" '$2 == file { print $1 }' "${TMP_DIR}/SHA256SUMS")"
        if [ -n "$EXPECTED" ]; then
            ACTUAL="$(sha256sum "${TMP_DIR}/${ARCHIVE}" | awk '{ print $1 }')"
            if [ "$EXPECTED" != "$ACTUAL" ]; then
                echo "error: checksum mismatch for ${ARCHIVE}" >&2
                exit 1
            fi
            echo "Verified SHA-256 checksum."
        fi
    fi
fi

tar -xzf "${TMP_DIR}/${ARCHIVE}" -C "${TMP_DIR}"
mkdir -p "$INSTALL_DIR"
install -m 0755 "${TMP_DIR}/${BIN_NAME}" "${INSTALL_DIR}/${BIN_NAME}"

echo "Installed ${BIN_NAME} to ${INSTALL_DIR}/${BIN_NAME}"
case ":${PATH}:" in
    *":${INSTALL_DIR}:"*) ;;
    *)
        echo "note: add ${INSTALL_DIR} to your PATH to run '${BIN_NAME}' directly:"
        echo "  export PATH=\"${INSTALL_DIR}:\$PATH\""
        ;;
esac
