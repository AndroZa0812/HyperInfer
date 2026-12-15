#!/bin/sh
# One-line installer for HyperCode (POSIX sh).
#
#   curl -fsSL https://raw.githubusercontent.com/AndroZa0812/HyperInfer/main/scripts/install.sh | sh
#
# Optional environment overrides:
#   HYPERCODE_VERSION       pin a specific release version (e.g. 0.3.0)
#   HYPERCODE_RELEASE_BASE  download base (default: GitHub releases URL)
#   HYPERCODE_API_BASE      GitHub API base (used to resolve "latest")
#   BIN_DIR                 install directory (default: ~/.hypercode/bin)
set -eu

REPO="AndroZa0812/HyperInfer"
BIN_NAME="hypercode"
RELEASE_BASE="${HYPERCODE_RELEASE_BASE:-https://github.com/${REPO}/releases}"
API_BASE="${HYPERCODE_API_BASE:-https://api.github.com}"
BIN_DIR="${BIN_DIR:-${HOME:-.}/.hypercode/bin}"

msg() { printf '%s\n' "$*"; }
die() { printf 'install.sh: error: %s\n' "$*" >&2; exit 1; }

command -v curl >/dev/null 2>&1 || die "curl is required (https://curl.se)"
command -v tar >/dev/null 2>&1 || die "tar is required"
command -v uname >/dev/null 2>&1 || die "uname is required"

# --- OS / arch detection ----------------------------------------------------
os=$(uname -s)
case "$os" in
  Linux) target_os=unknown-linux-gnu ;;
  Darwin) target_os=apple-darwin ;;
  *) die "unsupported OS: ${os} (prebuilt binaries exist for Linux, macOS, and Windows)" ;;
esac

# Musl hosts (Alpine, etc.) cannot run the glibc (gnu) builds.
if [ "$os" = "Linux" ] && ldd --version 2>/dev/null | grep -qi musl; then
  die "musl-linked Linux detected; prebuilt releases target glibc. Install from source: cargo install hypercode"
fi

arch=$(uname -m)
case "$arch" in
  x86_64|amd64) target_arch=x86_64 ;;
  aarch64|arm64) target_arch=aarch64 ;;
  *) die "unsupported architecture: ${arch} (prebuilt binaries exist for x86_64 and aarch64)" ;;
esac

target="${target_arch}-${target_os}"

# --- Resolve version --------------------------------------------------------
if [ -n "${HYPERCODE_VERSION:-}" ]; then
  version="${HYPERCODE_VERSION}"
else
  version=$(curl -fsSL "${API_BASE}/repos/${REPO}/releases/latest" \
    | sed -n 's/.*"tag_name"[[:space:]]*:[[:space:]]*"\(v\{0,1\}[0-9][^"]*\)".*/\1/p' \
    | head -n 1)
  [ -n "$version" ] || die "could not resolve the latest release from ${API_BASE} (set HYPERCODE_VERSION to pin a version)"
  version=${version#v}
fi

asset="${BIN_NAME}-v${version}-${target}.tar.gz"
download_url="${RELEASE_BASE}/download/v${version}/${asset}"

msg "Installing ${BIN_NAME} v${version} (${target})"

# --- Download ---------------------------------------------------------------
tmp=$(mktemp -d) || die "mktemp failed"
trap 'rm -rf "$tmp"' EXIT INT TERM

if ! curl -fsSL -o "$tmp/$asset" "$download_url"; then
  die "download failed: ${download_url}"
fi
if ! curl -fsSL -o "$tmp/SHA256SUMS" "${RELEASE_BASE}/download/v${version}/SHA256SUMS"; then
  die "download failed: ${RELEASE_BASE}/download/v${version}/SHA256SUMS"
fi

# --- Verify SHA-256 ---------------------------------------------------------
expected=$(grep "  ${asset}\$" "$tmp/SHA256SUMS" 2>/dev/null | head -n 1 | awk '{print $1}')
[ -n "$expected" ] || die "no checksum for ${asset} in SHA256SUMS"

if command -v sha256sum >/dev/null 2>&1; then
  actual=$(sha256sum "$tmp/$asset" | awk '{print $1}')
elif command -v shasum >/dev/null 2>&1; then
  actual=$(shasum -a 256 "$tmp/$asset" | awk '{print $1}')
else
  die "neither sha256sum nor shasum is available to verify the download"
fi

if [ "$actual" != "$expected" ]; then
  die "checksum mismatch for ${asset}: expected ${expected}, got ${actual}"
fi
msg "Checksum verified."

# --- Extract and install ----------------------------------------------------
tar -xzf "$tmp/$asset" -C "$tmp" || die "failed to extract ${asset}"
[ -f "$tmp/${BIN_NAME}" ] || die "${asset} did not contain a '${BIN_NAME}' binary"

mkdir -p "$BIN_DIR" || die "cannot create install directory: ${BIN_DIR}"
cp "$tmp/${BIN_NAME}" "${BIN_DIR}/${BIN_NAME}.new" || die "failed to copy binary to ${BIN_DIR}"
chmod 0755 "${BIN_DIR}/${BIN_NAME}.new" || die "failed to chmod ${BIN_DIR}/${BIN_NAME}.new"
mv -f "${BIN_DIR}/${BIN_NAME}.new" "${BIN_DIR}/${BIN_NAME}" || die "failed to move binary into place at ${BIN_DIR}/${BIN_NAME}"

msg "Installed ${BIN_DIR}/${BIN_NAME}"

# --- PATH guidance ----------------------------------------------------------
case ":${PATH}:" in
  *":${BIN_DIR}:"*) ;;
  *)
    msg ""
    msg "Add ${BIN_NAME} to your PATH, e.g. add this line to your shell profile:"
    msg "  export PATH=\"${BIN_DIR}:\$PATH\""
    ;;
esac

msg "Run '${BIN_NAME} --help' to get started."
