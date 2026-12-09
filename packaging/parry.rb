# Homebrew formula for Parry. Goes to Formula/parry.rb in the `homebrew-tap` repo.
#
# Variant A (works right after the v0.2.0 tag): build from source.
# Replace the sha256 with the real one:
#   curl -sL https://github.com/Petrov-Yehor/parry/archive/refs/tags/v0.2.0.tar.gz | shasum -a 256
class Parry < Formula
  desc "Snapshot a project before every AI-agent shell command and undo in one command"
  homepage "https://github.com/Petrov-Yehor/parry"
  url "https://github.com/Petrov-Yehor/parry/archive/refs/tags/v0.2.0.tar.gz"
  sha256 "REPLACE_WITH_SOURCE_TARBALL_SHA256"
  license any_of: ["MIT", "Apache-2.0"]
  head "https://github.com/Petrov-Yehor/parry.git", branch: "main"

  depends_on "rust" => :build

  def install
    system "cargo", "install", *std_cargo_args
  end

  test do
    assert_match version.to_s, shell_output("#{bin}/parry --version")
  end
end

# Variant B (after the first release; prebuilt archives from GitHub Releases, no Rust needed).
# Replace the class body above with this one and fill in the sha256 values from the
# `parry-0.2.0-<target>.tar.gz.sha256` release assets:
#
# class Parry < Formula
#   desc "Snapshot a project before every AI-agent shell command and undo in one command"
#   homepage "https://github.com/Petrov-Yehor/parry"
#   version "0.2.0"
#   license any_of: ["MIT", "Apache-2.0"]
#
#   on_macos do
#     on_arm do
#       url "https://github.com/Petrov-Yehor/parry/releases/download/v0.2.0/parry-0.2.0-aarch64-apple-darwin.tar.gz"
#       sha256 "REPLACE"
#     end
#     on_intel do
#       url "https://github.com/Petrov-Yehor/parry/releases/download/v0.2.0/parry-0.2.0-x86_64-apple-darwin.tar.gz"
#       sha256 "REPLACE"
#     end
#   end
#   on_linux do
#     on_intel do
#       url "https://github.com/Petrov-Yehor/parry/releases/download/v0.2.0/parry-0.2.0-x86_64-unknown-linux-gnu.tar.gz"
#       sha256 "REPLACE"
#     end
#   end
#
#   def install
#     bin.install "parry"
#   end
#
#   test do
#     assert_match version.to_s, shell_output("#{bin}/parry --version")
#   end
# end
