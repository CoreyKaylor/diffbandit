#!/usr/bin/env bash
# Generate Homebrew Formula and Arch AUR (diffbandit-bin) packaging files
# from a published release tag and its SHA256SUMS.txt file.
#
# Usage:
#   scripts/render-packages.sh <tag> <sha256sums-file> <output-dir>
#
# Example:
#   scripts/render-packages.sh v0.3.0 SHA256SUMS.txt /tmp/pkg-out

set -euo pipefail

if [ "$#" -ne 3 ]; then
  echo "Usage: $0 <tag> <sha256sums-file> <output-dir>" >&2
  exit 1
fi

TAG="$1"
SUMS_FILE="$2"
OUT_DIR="$3"
REPO="${DIFFBANDIT_REPO:-CoreyKaylor/diffbandit}"
MAINTAINER="${DIFFBANDIT_MAINTAINER:-Corey Kaylor <corey@kaylors.net>}"

case "$TAG" in
  v*) VERSION="${TAG#v}" ;;
  *)  VERSION="$TAG"; TAG="v${TAG}" ;;
esac

lookup_sha() {
  local filename="$1"
  local sha
  sha="$(awk -v f="$filename" '$2 == f { print $1 }' "$SUMS_FILE")"
  if [ -z "$sha" ]; then
    echo "error: missing checksum for ${filename} in ${SUMS_FILE}" >&2
    exit 1
  fi
  printf '%s' "$sha"
}

SHA_MAC_ARM="$(lookup_sha "diffbandit-${TAG}-aarch64-apple-darwin.tar.gz")"
SHA_MAC_X64="$(lookup_sha "diffbandit-${TAG}-x86_64-apple-darwin.tar.gz")"
SHA_LIN_ARM="$(lookup_sha "diffbandit-${TAG}-aarch64-unknown-linux-gnu.tar.gz")"
SHA_LIN_X64="$(lookup_sha "diffbandit-${TAG}-x86_64-unknown-linux-gnu.tar.gz")"

mkdir -p "${OUT_DIR}/homebrew/Formula" "${OUT_DIR}/aur/diffbandit-bin"

cat > "${OUT_DIR}/homebrew/Formula/diffbandit.rb" <<EOF
class Diffbandit < Formula
  desc "Interactive terminal diff, 3-way merge, and Git/Jujutsu/Mercurial workbench"
  homepage "https://github.com/${REPO}"
  version "${VERSION}"
  license "Apache-2.0"

  on_macos do
    on_arm do
      url "https://github.com/${REPO}/releases/download/${TAG}/diffbandit-${TAG}-aarch64-apple-darwin.tar.gz"
      sha256 "${SHA_MAC_ARM}"
    end
    on_intel do
      url "https://github.com/${REPO}/releases/download/${TAG}/diffbandit-${TAG}-x86_64-apple-darwin.tar.gz"
      sha256 "${SHA_MAC_X64}"
    end
  end

  on_linux do
    on_arm do
      url "https://github.com/${REPO}/releases/download/${TAG}/diffbandit-${TAG}-aarch64-unknown-linux-gnu.tar.gz"
      sha256 "${SHA_LIN_ARM}"
    end
    on_intel do
      url "https://github.com/${REPO}/releases/download/${TAG}/diffbandit-${TAG}-x86_64-unknown-linux-gnu.tar.gz"
      sha256 "${SHA_LIN_X64}"
    end
  end

  def install
    bin.install "diffbandit"
    lib.install Dir["libdiffbandit_ffi.*"]
    include.install "include/diffbandit.h"
    fish_completion.install "completions/diffbandit.fish" if File.exist?("completions/diffbandit.fish")
    zsh_completion.install "completions/_diffbandit" if File.exist?("completions/_diffbandit")
    bash_completion.install "completions/diffbandit.bash" => "diffbandit" if File.exist?("completions/diffbandit.bash")
  end

  test do
    assert_match version.to_s, shell_output("#{bin}/diffbandit --version")
  end
end
EOF

cat > "${OUT_DIR}/aur/diffbandit-bin/PKGBUILD" <<EOF
# Maintainer: ${MAINTAINER}
pkgname=diffbandit-bin
pkgver=${VERSION}
pkgrel=1
pkgdesc="Interactive terminal diff, 3-way merge, and Git/Jujutsu/Mercurial workbench"
arch=('x86_64' 'aarch64')
url="https://github.com/${REPO}"
license=('Apache-2.0')
depends=('gcc-libs' 'glibc')
optdepends=(
  'git: Git repository integration'
  'jujutsu: Jujutsu (jj) repository integration'
  'mercurial: Mercurial (hg) repository integration'
  'github-cli: GitHub PR browser and review mode'
)
provides=('diffbandit')
conflicts=('diffbandit' 'diffbandit-git')
source_x86_64=("https://github.com/${REPO}/releases/download/v\${pkgver}/diffbandit-v\${pkgver}-x86_64-unknown-linux-gnu.tar.gz")
source_aarch64=("https://github.com/${REPO}/releases/download/v\${pkgver}/diffbandit-v\${pkgver}-aarch64-unknown-linux-gnu.tar.gz")
sha256sums_x86_64=('${SHA_LIN_X64}')
sha256sums_aarch64=('${SHA_LIN_ARM}')

package() {
  local _arch_target
  if [ "\$CARCH" = "aarch64" ]; then
    _arch_target="aarch64-unknown-linux-gnu"
  else
    _arch_target="x86_64-unknown-linux-gnu"
  fi
  cd "\${srcdir}/diffbandit-v\${pkgver}-\${_arch_target}"
  install -Dm755 diffbandit "\${pkgdir}/usr/bin/diffbandit"
  install -Dm755 libdiffbandit_ffi.so "\${pkgdir}/usr/lib/libdiffbandit_ffi.so"
  install -Dm644 include/diffbandit.h "\${pkgdir}/usr/include/diffbandit.h"
  install -Dm644 LICENSE "\${pkgdir}/usr/share/licenses/\${pkgname}/LICENSE"
  install -Dm644 README.md "\${pkgdir}/usr/share/doc/\${pkgname}/README.md"
  if [ -d completions ]; then
    install -Dm644 completions/diffbandit.fish "\${pkgdir}/usr/share/fish/vendor_completions.d/diffbandit.fish"
    install -Dm644 completions/_diffbandit "\${pkgdir}/usr/share/zsh/site-functions/_diffbandit"
    install -Dm644 completions/diffbandit.bash "\${pkgdir}/usr/share/bash-completion/completions/diffbandit"
    install -Dm644 completions/diffbandit.usage.kdl "\${pkgdir}/usr/share/diffbandit/diffbandit.usage.kdl"
  fi
}
EOF

cat > "${OUT_DIR}/aur/diffbandit-bin/.SRCINFO" <<EOF
pkgbase = diffbandit-bin
	pkgdesc = Interactive terminal diff, 3-way merge, and Git/Jujutsu/Mercurial workbench
	pkgver = ${VERSION}
	pkgrel = 1
	url = https://github.com/${REPO}
	arch = x86_64
	arch = aarch64
	license = Apache-2.0
	depends = gcc-libs
	depends = glibc
	optdepends = git: Git repository integration
	optdepends = jujutsu: Jujutsu (jj) repository integration
	optdepends = mercurial: Mercurial (hg) repository integration
	optdepends = github-cli: GitHub PR browser and review mode
	provides = diffbandit
	conflicts = diffbandit
	conflicts = diffbandit-git
	source_x86_64 = https://github.com/${REPO}/releases/download/${TAG}/diffbandit-${TAG}-x86_64-unknown-linux-gnu.tar.gz
	sha256sums_x86_64 = ${SHA_LIN_X64}
	source_aarch64 = https://github.com/${REPO}/releases/download/${TAG}/diffbandit-${TAG}-aarch64-unknown-linux-gnu.tar.gz
	sha256sums_aarch64 = ${SHA_LIN_ARM}

pkgname = diffbandit-bin
EOF

echo "Rendered Homebrew Formula and AUR diffbandit-bin package for ${TAG} into ${OUT_DIR}"
