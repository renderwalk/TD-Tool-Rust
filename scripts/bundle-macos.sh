#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
APP_NAME="TD-Tool"
BUNDLE_ID="com.renderwalk.td-tool"
VERSION="0.3.0"
BIN_NAME="td-tool"
DIST_DIR="$ROOT_DIR/dist"
APP_DIR="$DIST_DIR/$APP_NAME.app"
ICON_PNG="$ROOT_DIR/assets/icon-1024.png"
ICON_ICNS="$ROOT_DIR/assets/TD-Tool.icns"

echo "==> Building release binary ($BIN_NAME)..."
export PATH="$HOME/.cargo/bin:$PATH"
cargo build --release --manifest-path "$ROOT_DIR/Cargo.toml" -p "$BIN_NAME"

# Generate .icns from assets/icon-1024.png if missing or older
if [[ -f "$ICON_PNG" ]] && command -v sips >/dev/null 2>&1 && command -v python3 >/dev/null 2>&1; then
    if [[ ! -f "$ICON_ICNS" || "$ICON_PNG" -nt "$ICON_ICNS" ]]; then
        echo "==> Building macOS .icns icon from $ICON_PNG..."
        ICONSET_DIR="$DIST_DIR/iconset-work"
        rm -rf "$ICONSET_DIR"
        mkdir -p "$ICONSET_DIR"
        for size in 16 32 64 128 256 512 1024; do
            sips -s format png -z "$size" "$size" "$ICON_PNG" --out "$ICONSET_DIR/${size}.png" >/dev/null
        done
        python3 - "$ICONSET_DIR" "$ICON_ICNS" <<'PY'
import os, struct, sys

src_dir, out_path = sys.argv[1], sys.argv[2]
entries = [
    (b"icp4", "16.png"),
    (b"icp5", "32.png"),
    (b"ic11", "32.png"),
    (b"icp6", "64.png"),
    (b"ic12", "64.png"),
    (b"ic07", "128.png"),
    (b"ic13", "256.png"),
    (b"ic08", "256.png"),
    (b"ic14", "512.png"),
    (b"ic09", "512.png"),
    (b"ic10", "1024.png"),
]
chunks = bytearray()
for ostype, fname in entries:
    data = open(os.path.join(src_dir, fname), "rb").read()
    chunks += ostype + struct.pack(">I", len(data) + 8) + data
with open(out_path, "wb") as f:
    f.write(b"icns" + struct.pack(">I", len(chunks) + 8) + chunks)
PY
        rm -rf "$ICONSET_DIR"
    fi
fi

echo "==> Assembling $APP_DIR..."
rm -rf "$APP_DIR"
mkdir -p "$APP_DIR/Contents/MacOS" "$APP_DIR/Contents/Resources"

cp "$ROOT_DIR/target/release/$BIN_NAME" "$APP_DIR/Contents/MacOS/$BIN_NAME"
chmod +x "$APP_DIR/Contents/MacOS/$BIN_NAME"

ICON_PLIST_ENTRY=""
if [[ -f "$ICON_ICNS" ]]; then
    cp "$ICON_ICNS" "$APP_DIR/Contents/Resources/TD-Tool.icns"
    ICON_PLIST_ENTRY="    <key>CFBundleIconFile</key>
    <string>TD-Tool</string>"
fi

cat > "$APP_DIR/Contents/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleName</key>
    <string>${APP_NAME}</string>
    <key>CFBundleDisplayName</key>
    <string>Technical Director's Tool</string>
    <key>CFBundleIdentifier</key>
    <string>${BUNDLE_ID}</string>
    <key>CFBundleVersion</key>
    <string>${VERSION}</string>
    <key>CFBundleShortVersionString</key>
    <string>${VERSION}</string>
    <key>CFBundleExecutable</key>
    <string>${BIN_NAME}</string>
    <key>CFBundlePackageType</key>
    <string>APPL</string>
    <key>LSMinimumSystemVersion</key>
    <string>11.0</string>
    <key>NSHighResolutionCapable</key>
    <true/>
    <key>CFBundleDocumentTypes</key>
    <array>
        <dict>
            <key>CFBundleTypeName</key>
            <string>Video File</string>
            <key>CFBundleTypeRole</key>
            <string>Viewer</string>
            <key>LSHandlerRank</key>
            <string>Alternate</string>
            <key>LSItemContentTypes</key>
            <array>
                <string>public.movie</string>
                <string>com.apple.quicktime-movie</string>
                <string>public.mpeg-4</string>
                <string>public.avi</string>
            </array>
            <key>CFBundleTypeExtensions</key>
            <array>
                <string>mov</string>
                <string>mp4</string>
                <string>m4v</string>
                <string>mkv</string>
                <string>avi</string>
                <string>webm</string>
                <string>mxf</string>
            </array>
        </dict>
        <dict>
            <key>CFBundleTypeName</key>
            <string>Image or Image Sequence Frame</string>
            <key>CFBundleTypeRole</key>
            <string>Viewer</string>
            <key>LSHandlerRank</key>
            <string>Alternate</string>
            <key>LSItemContentTypes</key>
            <array>
                <string>public.image</string>
                <string>public.png</string>
                <string>public.jpeg</string>
                <string>public.tiff</string>
                <string>com.ilm.openexr-image</string>
            </array>
            <key>CFBundleTypeExtensions</key>
            <array>
                <string>png</string>
                <string>jpg</string>
                <string>jpeg</string>
                <string>webp</string>
                <string>tif</string>
                <string>tiff</string>
                <string>exr</string>
                <string>tga</string>
                <string>bmp</string>
                <string>gif</string>
            </array>
        </dict>
    </array>
${ICON_PLIST_ENTRY}
</dict>
</plist>
EOF

echo "==> Ad-hoc code signing $APP_DIR..."
codesign --force --deep --sign - "$APP_DIR"

echo "==> Done! App bundle created at:"
echo "    $APP_DIR"
echo "    Run with: open \"$APP_DIR\""
