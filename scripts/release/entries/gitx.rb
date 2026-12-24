class Gitx < Formula
  desc "Find, check and run developer tools from many package sources"
  homepage "https://github.com/semyonfox/gitx"
  version "{{version}}"
  license "MIT"

  on_macos do
    on_arm do
      url "https://github.com/semyonfox/gitx/releases/download/v{{version}}/gitx-v{{version}}-aarch64-apple-darwin.tar.gz"
      sha256 "{{aarch64-apple-darwin}}"
    end
    on_intel do
      url "https://github.com/semyonfox/gitx/releases/download/v{{version}}/gitx-v{{version}}-x86_64-apple-darwin.tar.gz"
      sha256 "{{x86_64-apple-darwin}}"
    end
  end

  on_linux do
    on_arm do
      url "https://github.com/semyonfox/gitx/releases/download/v{{version}}/gitx-v{{version}}-aarch64-unknown-linux-gnu.tar.gz"
      sha256 "{{aarch64-unknown-linux-gnu}}"
    end
    on_intel do
      url "https://github.com/semyonfox/gitx/releases/download/v{{version}}/gitx-v{{version}}-x86_64-unknown-linux-gnu.tar.gz"
      sha256 "{{x86_64-unknown-linux-gnu}}"
    end
  end

  def install
    bin.install "gitx"
    doc.install "THIRD-PARTY.txt", "rust-standard-library.html", "gitx.cdx.json", "BUILD.txt"
    generate_completions_from_executable(bin/"gitx", "completion")
  end

  test do
    ENV["GITX_HOME"] = testpath/"gitx"
    assert_match version.to_s, shell_output("#{bin}/gitx --version")
    assert_match "\"platform\"", shell_output("#{bin}/gitx capabilities --json")
  end
end
