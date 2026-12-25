class Nodget < Formula
  desc "Find, check and run developer tools from many package sources"
  homepage "https://github.com/semyonfox/nodget"
  license "MIT"

  on_macos do
    on_arm do
      url "https://github.com/semyonfox/nodget/releases/download/v{{version}}/nodget-v{{version}}-aarch64-apple-darwin.tar.gz"
      sha256 "{{aarch64-apple-darwin}}"
    end
    on_intel do
      url "https://github.com/semyonfox/nodget/releases/download/v{{version}}/nodget-v{{version}}-x86_64-apple-darwin.tar.gz"
      sha256 "{{x86_64-apple-darwin}}"
    end
  end

  on_linux do
    on_arm do
      url "https://github.com/semyonfox/nodget/releases/download/v{{version}}/nodget-v{{version}}-aarch64-unknown-linux-gnu.tar.gz"
      sha256 "{{aarch64-unknown-linux-gnu}}"
    end
    on_intel do
      url "https://github.com/semyonfox/nodget/releases/download/v{{version}}/nodget-v{{version}}-x86_64-unknown-linux-gnu.tar.gz"
      sha256 "{{x86_64-unknown-linux-gnu}}"
    end
  end

  def install
    bin.install "nodget"
    doc.install "THIRD-PARTY.txt", "rust-standard-library.html", "nodget.cdx.json", "BUILD.txt"
    generate_completions_from_executable(bin/"nodget", "completion")
  end

  test do
    ENV["NODGET_HOME"] = testpath/"nodget"
    assert_match version.to_s, shell_output("#{bin}/nodget --version")
    assert_match "\"platform\"", shell_output("#{bin}/nodget capabilities --json")
  end
end
