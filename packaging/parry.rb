# Homebrew formula for Parry. Goes to Formula/parry.rb in the `homebrew-tap` repo.
# Prebuilt archives from GitHub Releases (no Rust toolchain needed).
# sha256 values were computed with `shasum -a 256` on the v0.2.0 release assets
# and match the published `.sha256` files.
class Parry < Formula
  desc "Snapshot a project before every AI-agent shell command and undo in one command"
  homepage "https://github.com/Petrov-Yehor/parry"
  version "0.2.0"
  license any_of: ["MIT", "Apache-2.0"]

  on_macos do
    on_arm do
      url "https://github.com/Petrov-Yehor/parry/releases/download/v0.2.0/parry-0.2.0-aarch64-apple-darwin.tar.gz"
      sha256 "93c30cfc9fa26b8c888457693d1db5939a9487c9e0c699e500e45a91b4bb0903"
    end
    on_intel do
      url "https://github.com/Petrov-Yehor/parry/releases/download/v0.2.0/parry-0.2.0-x86_64-apple-darwin.tar.gz"
      sha256 "0d1c44ab27ab4ecfd558aefd52663532a7ae33045f35db49f65d89a18a7eebdb"
    end
  end

  on_linux do
    on_intel do
      url "https://github.com/Petrov-Yehor/parry/releases/download/v0.2.0/parry-0.2.0-x86_64-unknown-linux-gnu.tar.gz"
      sha256 "9c9fe8f595d566308afc624457971285ae5d90e0c5fc2e98c9c32cb4ccc1c72b"
    end
  end

  def install
    bin.install "parry"
  end

  test do
    assert_match version.to_s, shell_output("#{bin}/parry --version")
  end
end
