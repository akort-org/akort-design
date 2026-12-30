class AkortDesign < Formula
  desc "Headless UI design engine, compiler, linter, VCS toolkit, and Figma MCP server"
  homepage "https://github.com/akort-org/akort-design"
  license all_of: ["MIT", "OFL-1.1", "ISC"]

  on_macos do
    on_arm do
      url "https://github.com/akort-org/akort-design/releases/download/v1.3.0/akort-design-v1.3.0-aarch64-apple-darwin.tar.gz"
      sha256 "0000000000000000000000000000000000000000000000000000000000000000"
    end

    on_intel do
      url "https://github.com/akort-org/akort-design/releases/download/v1.3.0/akort-design-v1.3.0-x86_64-apple-darwin.tar.gz"
      sha256 "0000000000000000000000000000000000000000000000000000000000000000"
    end
  end

  on_linux do
    on_arm do
      url "https://github.com/akort-org/akort-design/releases/download/v1.3.0/akort-design-v1.3.0-aarch64-unknown-linux-gnu.tar.gz"
      sha256 "0000000000000000000000000000000000000000000000000000000000000000"
    end

    on_intel do
      url "https://github.com/akort-org/akort-design/releases/download/v1.3.0/akort-design-v1.3.0-x86_64-unknown-linux-gnu.tar.gz"
      sha256 "0000000000000000000000000000000000000000000000000000000000000000"
    end
  end

  def install
    bin.install "akort-design"
    prefix.install "LICENSE", "THIRD_PARTY_NOTICES.md", "licenses"
  end

  test do
    assert_match "akort-design #{version}", shell_output("#{bin}/akort-design --version")
  end
end
