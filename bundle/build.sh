#!/bin/sh
# Builds dist/Whiteboard.app.
set -eu
cd "$(dirname "$0")/.."
cargo build --release
app=dist/Whiteboard.app
rm -rf "$app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
cp bundle/Info.plist "$app/Contents/Info.plist"
cp bundle/AppIcon.icns "$app/Contents/Resources/AppIcon.icns"
cp target/release/whiteboard "$app/Contents/MacOS/whiteboard"
codesign --force --sign - "$app"
echo "Built $app"
echo "Install: ditto $app /Applications/Whiteboard.app && open /Applications/Whiteboard.app"
