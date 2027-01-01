#!/bin/sh
# Builds target/Maisbot.app for macOS. Only an app folder has its own icon in the Dock and its own microphone permission.
set -eu
cd "$(dirname "$0")/../.."
cargo build --release --locked -p maisbot-ui
app=target/Maisbot.app
version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -n 1)
rm -rf "$app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
cp "${CARGO_TARGET_DIR:-target}/release/maisbot-ui" "$app/Contents/MacOS/maisbot-ui"
cp assets/logo/maisbot.icns "$app/Contents/Resources/maisbot.icns"
cat > "$app/Contents/Info.plist" <<END
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>CFBundleIdentifier</key><string>org.maisbot.app</string>
<key>CFBundleName</key><string>Maisbot</string>
<key>CFBundleExecutable</key><string>maisbot-ui</string>
<key>CFBundleIconFile</key><string>maisbot</string>
<key>CFBundlePackageType</key><string>APPL</string>
<key>CFBundleShortVersionString</key><string>$version</string>
<key>CFBundleVersion</key><string>$version</string>
<key>NSHighResolutionCapable</key><true/>
<key>NSAppTransportSecurity</key><dict><key>NSAllowsArbitraryLoadsInWebContent</key><true/></dict>
<key>NSMicrophoneUsageDescription</key><string>Maisbot writes down what you say. The sound stays on this computer.</string>
</dict></plist>
END
codesign --force --sign - "$app"
echo "$app"
