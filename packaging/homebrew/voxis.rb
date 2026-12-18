# Homebrew cask template, filled at release: the Release workflow sets `version`
# and `sha256` (the SHA-256 of Voxis-macOS.dmg as listed in SHA256SUMS) and
# attaches the filled voxis.rb to the release. The zero placeholder below
# never matches a real download, so an unfilled cask fails closed.
cask "voxis" do
  version "0.0.0"
  sha256 "0000000000000000000000000000000000000000000000000000000000000000"

  url "https://github.com/AM-iSMAIL/Voxis/releases/download/v#{version}/Voxis-macOS.dmg",
      verified: "github.com/AM-iSMAIL/Voxis/"
  name "Voxis"
  desc "Open-source voice and screen agent that clicks and types in your apps"
  homepage "https://github.com/AM-iSMAIL/Voxis"

  livecheck do
    url :url
    strategy :github_latest
  end

  depends_on arch: :arm64
  depends_on macos: ">= :sonoma"

  app "Voxis.app"

  zap trash: [
    "~/.config/voxis",
    "~/.voxis",
    "~/Library/Application Support/Voxis",
    "~/Library/Logs/Voxis",
    "~/Library/Preferences/ai.voxis.app.plist",
  ]

  caveats <<~EOS
    Voxis is not notarized yet. The first time you open it, macOS blocks it:
    open System Settings > Privacy & Security and click Open Anyway.
  EOS
end
