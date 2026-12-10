#!/bin/sh
# CloneCraft installer for Linux (Debian/Kali/Ubuntu, Alpine, Fedora, Arch...)
#
# One-line install (downloads the static binary from GitHub Releases):
#
#   curl -fsSL https://raw.githubusercontent.com/shiraininc/clonecraft/main/install.sh | bash
#
# Options:
#   PREFIX=/opt bash                      (or: sh install.sh /opt)
#   CLONECRAFT_REPO=you/clonecraft bash   (forks welcome)
#
# If a dist/<asset> binary exists next to this script (repo clone or
# downloaded kit), it is used directly; otherwise the binary is fetched
# from the latest GitHub Release and verified against SHA256SUMS.txt.
#
# The binary is fully static (musl, no libc), so it works on any distro.
set -eu

REPO="${CLONECRAFT_REPO:-shiraininc/clonecraft}"
PREFIX="${1:-${PREFIX:-/usr/local}}"
BINDIR="${PREFIX}/bin"
BASE="https://github.com/${REPO}/releases/latest/download"

ARCH=$(uname -m)
case "${ARCH}" in
    x86_64|amd64)  ASSET="clonecraft-linux-x86_64"  ;;
    aarch64|arm64) ASSET="clonecraft-linux-aarch64" ;;
    *)
        echo "clonecraft installer: unsupported architecture '${ARCH}'." >&2
        echo "Supported: x86_64, aarch64. Build from source instead:" >&2
        echo "  cargo install --git https://github.com/${REPO} clonecraft --root ~/.local" >&2
        exit 1
        ;;
esac

fetch() {
    if command -v curl >/dev/null 2>&1; then
        curl -fsSL "$1" -o "$2"
    elif command -v wget >/dev/null 2>&1; then
        wget -qO "$2" "$1"
    else
        echo "clonecraft installer: need curl or wget to download." >&2
        exit 1
    fi
}

TMP=$(mktemp -d)
trap 'rm -rf "${TMP}"' EXIT INT TERM

HERE=$(CDPATH= cd -- "$(dirname -- "$0")" 2>/dev/null && pwd || true)
SOURCE="release"
if [ -n "${HERE}" ] && [ -f "${HERE}/dist/${ASSET}" ]; then
    # Repo clone or kit folder: use the bundled binary.
    cp "${HERE}/dist/${ASSET}" "${TMP}/${ASSET}"
    [ -f "${HERE}/dist/SHA256SUMS.txt" ] && cp "${HERE}/dist/SHA256SUMS.txt" "${TMP}/SHA256SUMS.txt"
    SOURCE="bundled"
fi
if [ ! -f "${TMP}/${ASSET}" ]; then
    echo "clonecraft installer: fetching ${ASSET} from github.com/${REPO} ..."
    fetch "${BASE}/${ASSET}" "${TMP}/${ASSET}"
fi
chmod 0755 "${TMP}/${ASSET}"

# Verify the checksum. SHA256SUMS.txt covers both architectures, so match
# the line for the asset we actually have.
if [ ! -f "${TMP}/SHA256SUMS.txt" ] && [ "${SOURCE}" = "release" ]; then
    fetch "${BASE}/SHA256SUMS.txt" "${TMP}/SHA256SUMS.txt" 2>/dev/null || true
fi
if [ -f "${TMP}/SHA256SUMS.txt" ] && command -v sha256sum >/dev/null 2>&1; then
    expected=$(grep " ${ASSET}\$" "${TMP}/SHA256SUMS.txt" | cut -d' ' -f1 || true)
    actual=$(sha256sum "${TMP}/${ASSET}" | cut -d' ' -f1)
    if [ -z "${expected}" ] || [ "${expected}" != "${actual}" ]; then
        echo "clonecraft installer: checksum verification FAILED, aborting." >&2
        exit 1
    fi
    echo "clonecraft installer: SHA-256 checksum OK (${actual})."
fi

if [ -e "${BINDIR}/clonecraft" ] && [ ! -f "${BINDIR}/clonecraft" ]; then
    echo "clonecraft installer: ${BINDIR}/clonecraft exists and is not a regular file." >&2
    exit 1
fi

# Writable check must look at the deepest EXISTING ancestor of BINDIR:
# a fresh PREFIX (say ~/.local/bin) does not exist yet but can still be
# created without any privileges.
probe="${BINDIR}"
while [ ! -d "${probe}" ]; do
    parent=$(dirname "${probe}")
    [ "${parent}" = "${probe}" ] && break
    probe="${parent}"
done

if [ -w "${probe}" ]; then
    mkdir -p "${BINDIR}"
    install -m 0755 "${TMP}/${ASSET}" "${BINDIR}/clonecraft"
else
    SUDO=""
    if [ "$(id -u)" -ne 0 ]; then
        if command -v sudo >/dev/null 2>&1; then SUDO="sudo"
        elif command -v doas >/dev/null 2>&1; then SUDO="doas"
        fi
    fi
    if [ -n "${SUDO}" ]; then
        echo "clonecraft installer: need privileges to write ${BINDIR}, using ${SUDO} ..."
        ${SUDO} mkdir -p "${BINDIR}"
        ${SUDO} install -m 0755 "${TMP}/${ASSET}" "${BINDIR}/clonecraft"
    else
        echo "clonecraft installer: cannot write ${BINDIR} and no sudo/doas available." >&2
        echo "Install to a directory you own instead:" >&2
        echo "  curl -fsSL https://raw.githubusercontent.com/${REPO}/main/install.sh | PREFIX=\"\$HOME/.local/bin\" bash" >&2
        exit 1
    fi
fi

echo "clonecraft installer: installed ${BINDIR}/clonecraft"
"${BINDIR}/clonecraft" --version 2>/dev/null || true

case ":${PATH}:" in
    *":${BINDIR}:"*) ;;
    *) echo "note: '${BINDIR}' is not on your PATH; add it:  export PATH=\"${BINDIR}:\$PATH\"" ;;
esac
echo "Try it:  clonecraft record capture.har   |   clonecraft serve   |   clonecraft --help"
