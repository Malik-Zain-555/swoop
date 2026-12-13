#!/bin/sh
# Makes Swoop.app from the built program. Usage: packaging/mac.sh <program> <version>
set -eu
app=Swoop.app/Contents
rm -rf Swoop.app
mkdir -p "$app/MacOS" "$app/Resources" swoop.iconset
cp "$1" "$app/MacOS/Swoop"
for s in 16 32 128 256; do sips -z $s $s packaging/swoop.png --out swoop.iconset/icon_${s}x${s}.png >/dev/null; done
iconutil -c icns swoop.iconset -o "$app/Resources/swoop.icns"
rm -rf swoop.iconset
cat > "$app/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>CFBundleName</key><string>Swoop</string>
<key>CFBundleIdentifier</key><string>app.swoop</string>
<key>CFBundleExecutable</key><string>Swoop</string>
<key>CFBundleIconFile</key><string>swoop</string>
<key>CFBundlePackageType</key><string>APPL</string>
<key>CFBundleShortVersionString</key><string>$2</string>
<key>CFBundleVersion</key><string>$2</string>
<key>LSMinimumSystemVersion</key><string>11.0</string>
<key>NSHighResolutionCapable</key><true/>
</dict></plist>
EOF
codesign --force --deep --sign - Swoop.app
