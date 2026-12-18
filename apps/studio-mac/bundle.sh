#!/bin/bash
# Assembles "Pyro Studio.app" from the build: the app, the Rust core's dylib, the `pyro` and `studio-mcp` helpers, an Info.plist
# (usage descriptions for speech and the microphone, the pyro-studio:// URL scheme of the Boards sign-in), an icon made from
# the prototype's logo, rpaths fixed, and an ad-hoc signature with the JIT entitlement.
# Usage: bundle.sh [--no-build] [out-dir]    (default out-dir: apps/studio-mac/.build/bundle)
# The helpers sit next to the app's executable in Contents/MacOS because that is where the core looks for them
# (`pyro` for the fork server, `studio-mcp` for the assistant's tools); nothing needs to be passed from Swift.
set -eu
cd "$(dirname "$0")"
HERE=$(pwd)
ROOT=$(cd ../.. && pwd)
PROFILE=${PROFILE:-test-fast}
OUT="$ROOT/target/$PROFILE"
BUILD=1
[ "${1:-}" = "--no-build" ] && { BUILD=0; shift; }
DEST=${1:-"$HERE/.build/bundle"}
export PATH="$HOME/.cargo/bin:$PATH"

if [ "$BUILD" = 1 ]; then ./build.sh >/dev/null; (cd "$ROOT" && cargo build --profile "$PROFILE" -p pyro-studio --bin studio-mcp >/dev/null 2>&1 || true); fi
BIN=$(PYRO_STUDIO_LIB="$OUT" swift build -c release --show-bin-path 2>/dev/null)/StudioMac
for f in "$BIN" "$OUT/libpyro_studio.dylib" "$OUT/pyro" "$OUT/studio-mcp"; do [ -f "$f" ] || { echo "missing $f (build first)"; exit 2; }; done

APP="$DEST/Pyro Studio.app"
rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Frameworks" "$APP/Contents/Resources"

cp "$BIN" "$APP/Contents/MacOS/StudioMac"
cp "$OUT/pyro" "$OUT/studio-mcp" "$APP/Contents/MacOS/"
cp "$OUT/libpyro_studio.dylib" "$APP/Contents/Frameworks/libpyro_studio.dylib"

# The dylib's install name is a path inside target/: make it @rpath, point the app at Contents/Frameworks, drop the build rpaths.
LIB="$APP/Contents/Frameworks/libpyro_studio.dylib"
OLD=$(otool -D "$LIB" | tail -1)
install_name_tool -id "@rpath/libpyro_studio.dylib" "$LIB"
EXE="$APP/Contents/MacOS/StudioMac"
install_name_tool -change "$OLD" "@rpath/libpyro_studio.dylib" "$EXE"
for rp in $(otool -l "$EXE" | awk '/LC_RPATH/{f=1} f&&/path /{print $2; f=0}'); do install_name_tool -delete_rpath "$rp" "$EXE" 2>/dev/null || true; done
install_name_tool -add_rpath "@executable_path/../Frameworks" "$EXE"
if otool -L "$EXE" "$APP/Contents/MacOS/pyro" "$APP/Contents/MacOS/studio-mcp" | grep -P "^\t.*$ROOT" >/dev/null 2>&1 || otool -L "$EXE" "$APP/Contents/MacOS/pyro" "$APP/Contents/MacOS/studio-mcp" | grep -E "^[[:space:]]+$ROOT" >/dev/null; then echo "a binary still points into $ROOT:"; otool -L "$EXE" "$APP/Contents/MacOS/pyro" "$APP/Contents/MacOS/studio-mcp" | grep -E "^[[:space:]]+$ROOT"; exit 3; fi

# Info.plist: the one embedded in the binary (identifier, name, usage descriptions) plus what a bundle needs.
PL="$APP/Contents/Info.plist"
cp Info.plist "$PL"
pb() { /usr/libexec/PlistBuddy -c "$1" "$PL" 2>/dev/null || true; }
pb "Add :CFBundleExecutable string StudioMac"
pb "Add :CFBundlePackageType string APPL"
pb "Add :CFBundleDisplayName string Pyro Studio"
pb "Add :CFBundleShortVersionString string 0.1.0"
pb "Add :CFBundleVersion string 1"
pb "Add :CFBundleIconFile string AppIcon"
pb "Add :LSMinimumSystemVersion string 14.0"
pb "Add :NSHighResolutionCapable bool true"
pb "Add :NSPrincipalClass string NSApplication"
pb "Add :LSApplicationCategoryType string public.app-category.developer-tools"
# The Boards OAuth callback is pyro-studio://oauth/callback.
pb "Add :CFBundleURLTypes array"
pb "Add :CFBundleURLTypes:0 dict"
pb "Add :CFBundleURLTypes:0:CFBundleURLName string com.povio.pyro-studio.oauth"
pb "Add :CFBundleURLTypes:0:CFBundleURLSchemes array"
pb "Add :CFBundleURLTypes:0:CFBundleURLSchemes:0 string pyro-studio"
plutil -lint "$PL" >/dev/null

# Icon: the prototype's logo (apps/studio/public/favicon.svg, the same mark as ui/Logo.tsx) on a rounded tile.
SVG="$ROOT/apps/studio/public/favicon.svg"
ICONS=$(mktemp -d)
if [ -f "$SVG" ] && command -v magick >/dev/null; then
  mkdir "$ICONS/AppIcon.iconset"
  for s in 16 32 64 128 256 512 1024; do
    magick -background none -density $((s * 4)) "$SVG" -resize "$((s * 80 / 100))x$((s * 80 / 100))" -gravity center -extent "${s}x${s}" "$ICONS/p$s.png" 2>/dev/null || break
  done
  if [ -f "$ICONS/p1024.png" ]; then
    cp "$ICONS/p16.png" "$ICONS/AppIcon.iconset/icon_16x16.png";      cp "$ICONS/p32.png" "$ICONS/AppIcon.iconset/icon_16x16@2x.png"
    cp "$ICONS/p32.png" "$ICONS/AppIcon.iconset/icon_32x32.png";      cp "$ICONS/p64.png" "$ICONS/AppIcon.iconset/icon_32x32@2x.png"
    cp "$ICONS/p128.png" "$ICONS/AppIcon.iconset/icon_128x128.png";   cp "$ICONS/p256.png" "$ICONS/AppIcon.iconset/icon_128x128@2x.png"
    cp "$ICONS/p256.png" "$ICONS/AppIcon.iconset/icon_256x256.png";   cp "$ICONS/p512.png" "$ICONS/AppIcon.iconset/icon_256x256@2x.png"
    cp "$ICONS/p512.png" "$ICONS/AppIcon.iconset/icon_512x512.png";   cp "$ICONS/p1024.png" "$ICONS/AppIcon.iconset/icon_512x512@2x.png"
    iconutil -c icns "$ICONS/AppIcon.iconset" -o "$APP/Contents/Resources/AppIcon.icns" || echo "icon: iconutil failed (the app gets the default icon)"
  else echo "icon: could not render $SVG (the app gets the default icon)"; fi
else echo "icon: no svg or no ImageMagick (the app gets the default icon)"; fi
rm -rf "$ICONS"

# Ad-hoc signature: every Mach-O inside, then the bundle; JavaScriptCore's JIT needs the entitlement in each process that hosts it.
ENT="$ROOT/scripts/macos/jit.entitlements"
codesign --force --sign - "$LIB"
for b in pyro studio-mcp; do codesign --force --sign - --entitlements "$ENT" "$APP/Contents/MacOS/$b"; done
codesign --force --sign - --entitlements "$ENT" "$EXE"
codesign --force --sign - --entitlements "$ENT" "$APP"
codesign --verify --deep --strict "$APP" && echo "signed (ad hoc, JIT entitlement)"
echo "bundle: $APP"
