#!/bin/sh
# DiffBandit prebuilt binary installer for Linux and macOS.
#
# Usage:
#   curl -fsSL https://raw.githubusercontent.com/CoreyKaylor/diffbandit/main/install.sh | sh
#   curl -fsSL https://raw.githubusercontent.com/CoreyKaylor/diffbandit/main/install.sh | sh -s -- --version v0.3.0
#   curl -fsSL https://raw.githubusercontent.com/CoreyKaylor/diffbandit/main/install.sh | sh -s -- --bin-dir /usr/local/bin
#
# Environment variables:
#   DIFFBANDIT_VERSION      Release tag to install (default: latest published release)
#   DIFFBANDIT_INSTALL_DIR  Destination directory for the binary (default: ~/.local/bin)
#   DIFFBANDIT_REPO         GitHub repo slug (default: CoreyKaylor/diffbandit)

set -eu

REPO="${DIFFBANDIT_REPO:-CoreyKaylor/diffbandit}"
VERSION="${DIFFBANDIT_VERSION:-}"
INSTALL_DIR="${DIFFBANDIT_INSTALL_DIR:-$HOME/.local/bin}"
VERIFY_CHECKSUM=1
WITH_GIT_SUBCOMMAND=0

usage() {
  cat <<'EOF'
Install prebuilt diffbandit CLI binary from GitHub Releases.

Options:
  -v, --version TAG        Release tag to install (e.g. v0.3.0; default: latest)
  -d, --bin-dir DIR        Install directory (default: ~/.local/bin)
      --git-subcommand     Also symlink git-diffbandit so `git diffbandit` works
      --no-verify          Skip SHA-256 checksum verification
  -h, --help               Show this help message
EOF
}

say() {
  printf '%s\n' "$*"
}

err() {
  printf 'error: %s\n' "$*" >&2
  exit 1
}

need_cmd() {
  command -v "$1" >/dev/null 2>&1 || err "required command '$1' not found in PATH"
}

while [ "$#" -gt 0 ]; do
  case "$1" in
    -v|--version)
      [ "$#" -ge 2 ] || err "--version requires a value"
      VERSION="$2"
      shift 2
      ;;
    -d|--bin-dir)
      [ "$#" -ge 2 ] || err "--bin-dir requires a value"
      INSTALL_DIR="$2"
      shift 2
      ;;
    --git-subcommand)
      WITH_GIT_SUBCOMMAND=1
      shift
      ;;
    --no-verify)
      VERIFY_CHECKSUM=0
      shift
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      err "unknown option: $1 (run with --help)"
      ;;
  esac
done

need_cmd curl
need_cmd tar
need_cmd uname
need_cmd mktemp

detect_target() {
  os="$(uname -s)"
  arch="$(uname -m)"

  case "$os" in
    Linux)
      case "$arch" in
        x86_64|amd64)   printf '%s' "x86_64-unknown-linux-gnu" ;;
        aarch64|arm64)  printf '%s' "aarch64-unknown-linux-gnu" ;;
        *) err "unsupported Linux architecture: $arch" ;;
      esac
      ;;
    Darwin)
      case "$arch" in
        arm64|aarch64)  printf '%s' "aarch64-apple-darwin" ;;
        x86_64|amd64)   printf '%s' "x86_64-apple-darwin" ;;
        *) err "unsupported macOS architecture: $arch" ;;
      esac
      ;;
    *)
      err "unsupported OS: $os (use install.ps1 on Windows)"
      ;;
  esac
}

resolve_latest_version() {
  # Follow the /releases/latest HTTP redirect so we never hit GitHub API rate limits.
  effective_url="$(curl -fsSLI -o /dev/null -w '%{url_effective}' "https://github.com/${REPO}/releases/latest")"
  tag="${effective_url##*/}"
  case "$tag" in
    v*) printf '%s' "$tag" ;;
    *)  err "could not determine latest release tag from ${effective_url}" ;;
  esac
}

sha256_file() {
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$1" | awk '{print $1}'
  elif command -v shasum >/dev/null 2>&1; then
    shasum -a 256 "$1" | awk '{print $1}'
  else
    err "neither sha256sum nor shasum found (pass --no-verify to skip checksum check)"
  fi
}

TARGET="$(detect_target)"
if [ -z "$VERSION" ]; then
  VERSION="$(resolve_latest_version)"
else
  case "$VERSION" in
    v*) ;;
    *) VERSION="v${VERSION}" ;;
  esac
fi

ARCHIVE="diffbandit-${VERSION}-${TARGET}.tar.gz"
BASE_URL="https://github.com/${REPO}/releases/download/${VERSION}"

TMP_DIR="$(mktemp -d)"
cleanup() {
  rm -rf "$TMP_DIR"
}
trap cleanup EXIT INT TERM

say "Downloading diffbandit ${VERSION} (${TARGET})..."
curl -fsSL --retry 3 "${BASE_URL}/${ARCHIVE}" -o "${TMP_DIR}/${ARCHIVE}"

if [ "$VERIFY_CHECKSUM" -eq 1 ]; then
  curl -fsSL --retry 3 "${BASE_URL}/SHA256SUMS.txt" -o "${TMP_DIR}/SHA256SUMS.txt"
  expected="$(awk -v file="$ARCHIVE" '$2 == file { print $1 }' "${TMP_DIR}/SHA256SUMS.txt")"
  [ -n "$expected" ] || err "checksum entry for ${ARCHIVE} not found in SHA256SUMS.txt"
  actual="$(sha256_file "${TMP_DIR}/${ARCHIVE}")"
  if [ "$actual" != "$expected" ]; then
    err "SHA-256 mismatch for ${ARCHIVE}: expected ${expected}, got ${actual}"
  fi
  say "Verified SHA-256 checksum."
fi

tar -xzf "${TMP_DIR}/${ARCHIVE}" -C "${TMP_DIR}"
BUNDLE_DIR="${TMP_DIR}/diffbandit-${VERSION}-${TARGET}"
[ -f "${BUNDLE_DIR}/diffbandit" ] || err "extracted archive missing diffbandit binary"

mkdir -p "${INSTALL_DIR}"
TMP_BIN="${INSTALL_DIR}/.diffbandit.tmp.$$"
cp "${BUNDLE_DIR}/diffbandit" "${TMP_BIN}"
chmod 755 "${TMP_BIN}"
mv -f "${TMP_BIN}" "${INSTALL_DIR}/diffbandit"

if [ "$WITH_GIT_SUBCOMMAND" -eq 1 ]; then
  ln -sf "${INSTALL_DIR}/diffbandit" "${INSTALL_DIR}/git-diffbandit"
fi

INSTALLED_VER="$("${INSTALL_DIR}/diffbandit" --version 2>/dev/null || printf 'diffbandit %s' "$VERSION")"
say "Installed ${INSTALLED_VER} to ${INSTALL_DIR}/diffbandit"

case ":${PATH}:" in
  *":${INSTALL_DIR}:"*) ;;
  *)
    say ""
    say "Note: ${INSTALL_DIR} is not currently in your PATH."
    say "Add this to your shell profile (~/.bashrc, ~/.zshrc, or config.fish):"
    say "  export PATH=\"${INSTALL_DIR}:\$PATH\""
    ;;
esac
