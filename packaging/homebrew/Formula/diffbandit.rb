class Diffbandit < Formula
  desc "Interactive terminal diff, 3-way merge, and Git/Jujutsu/Mercurial workbench"
  homepage "https://github.com/CoreyKaylor/diffbandit"
  version "0.3.0"
  license "Apache-2.0"

  on_macos do
    on_arm do
      url "https://github.com/CoreyKaylor/diffbandit/releases/download/v0.3.0/diffbandit-v0.3.0-aarch64-apple-darwin.tar.gz"
      sha256 "9a4db76db8a43aadc684c471e45fe0f7a4a18ea84fc31a1154b39606f2f45ae9"
    end
    on_intel do
      url "https://github.com/CoreyKaylor/diffbandit/releases/download/v0.3.0/diffbandit-v0.3.0-x86_64-apple-darwin.tar.gz"
      sha256 "65aaeac2df9980598ee988f28d40b573624f3986052ebdeda9405d11f543c9ca"
    end
  end

  on_linux do
    on_arm do
      url "https://github.com/CoreyKaylor/diffbandit/releases/download/v0.3.0/diffbandit-v0.3.0-aarch64-unknown-linux-gnu.tar.gz"
      sha256 "c3a799eaacfe82dd0ab2f58aaa82cf3d47728e586ef542d3389d60399b2c87e0"
    end
    on_intel do
      url "https://github.com/CoreyKaylor/diffbandit/releases/download/v0.3.0/diffbandit-v0.3.0-x86_64-unknown-linux-gnu.tar.gz"
      sha256 "455efd5de792bab04e888dca768be59942e635e418d53adf03c62c355d75b738"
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
