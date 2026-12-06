#!/usr/bin/env bash
# Build the release binaries, assemble ShellAX.app (Full or Base edition), ad-hoc sign,
# and produce both a drag-install .dmg and an auto-updater .zip:
#   dist/ShellAX.app
#   dist/ShellAX-v<version>-<edition>-macos-<arch>.dmg
#   dist/ShellAX-v<version>-<edition>-macos-<arch>.zip
#
# Usage:
#   tools/package_mac.sh [--edition full|base] [--ext-dir <dir>] [--out <dir>] [--no-build]
set -euo pipefail

cd "$(dirname "$0")/.."

EDITION="full"
EXT_DIR=""
OUT="${OUT:-dist}"
NO_BUILD="${NOBUILD:-}"

usage() {
  cat <<'USAGE'
Usage: tools/package_mac.sh [options]
  --edition full|base   Packaging edition (default: full)
  --ext-dir <dir>       Optional staged extensions directory to bundle in full edition
  --out <dir>           Output directory (default: dist)
  --no-build            Reuse target/dist/{shellax,shellax-cli} without running cargo
  -h, --help            Show this help
USAGE
}

while [ "$#" -gt 0 ]; do
  case "$1" in
    --edition)
      [ "$#" -ge 2 ] || { echo "error: --edition requires a value" >&2; exit 1; }
      EDITION="$(printf '%s' "$2" | tr '[:upper:]' '[:lower:]')"
      shift 2
      ;;
    --edition=*)
      EDITION="$(printf '%s' "${1#*=}" | tr '[:upper:]' '[:lower:]')"
      shift
      ;;
    --ext-dir)
      [ "$#" -ge 2 ] || { echo "error: --ext-dir requires a path" >&2; exit 1; }
      EXT_DIR="$2"
      shift 2
      ;;
    --ext-dir=*)
      EXT_DIR="${1#*=}"
      shift
      ;;
    --out)
      [ "$#" -ge 2 ] || { echo "error: --out requires a path" >&2; exit 1; }
      OUT="$2"
      shift 2
      ;;
    --out=*)
      OUT="${1#*=}"
      shift
      ;;
    --no-build)
      NO_BUILD="1"
      shift
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      echo "error: unknown option: $1" >&2
      usage >&2
      exit 1
      ;;
  esac
done

case "$EDITION" in
  full|base) ;;
  *) echo "error: --edition must be 'full' or 'base' (got '$EDITION')" >&2; exit 1 ;;
esac

if [ -n "$EXT_DIR" ] && [ ! -d "$EXT_DIR" ]; then
  echo "error: --ext-dir does not exist: $EXT_DIR" >&2
  exit 1
fi

VER=$(awk -F '"' '/^version = / { print $2; exit }' Cargo.toml)
NUM="${VER%%-*}" # Pre-release suffix must not appear in CFBundleShortVersionString/CFBundleVersion

case "$(uname -m)" in
  arm64|aarch64)
    ARCH="aarch64"
    TARGET="aarch64-apple-darwin"
    ARCH_LABEL="Apple Silicon / arm64"
    ;;
  x86_64)
    ARCH="x86_64"
    TARGET="x86_64-apple-darwin"
    ARCH_LABEL="Intel / x86_64"
    ;;
  *)
    ARCH="$(uname -m)"
    TARGET="${ARCH}-apple-darwin"
    ARCH_LABEL="${ARCH}"
    ;;
esac

if [ -z "$NO_BUILD" ]; then
  cargo build --profile dist --bin shellax --bin shellax-cli
fi

for bin in target/dist/shellax target/dist/shellax-cli; do
  [ -f "$bin" ] || { echo "error: missing $bin (run without --no-build)" >&2; exit 1; }
done

mkdir -p "$OUT"
APP="$OUT/ShellAX.app"
rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"

cp target/dist/shellax "$APP/Contents/MacOS/shellax"
cp target/dist/shellax-cli "$APP/Contents/MacOS/shellax-cli"
chmod 755 "$APP/Contents/MacOS/shellax" "$APP/Contents/MacOS/shellax-cli"

# Unified macOS icon & third-party notices across local builds and GitHub Actions
cp packaging/macos/AppIcon.icns "$APP/Contents/Resources/AppIcon.icns"
cp THIRD_PARTY_NOTICES.md "$APP/Contents/Resources/THIRD_PARTY_NOTICES.md"

cat > "$APP/Contents/Resources/edition.json" <<EOF
{
  "edition": "${EDITION}",
  "version": "${VER}",
  "target": "${TARGET}"
}
EOF

# Bundle extensions for Full edition:
# - Native Mach-O sidecar packs -> Contents/Helpers/<id>/ (signed individually before deep app sign)
# - WASM packs & manifests      -> Contents/Resources/extensions/<id>/
if [ "$EDITION" = "full" ] && [ -n "$EXT_DIR" ]; then
  for pack_dir in "$EXT_DIR"/*/; do
    [ -d "$pack_dir" ] || continue
    pack_id="$(basename "$pack_dir")"
    if [ -f "$pack_dir/pack.wasm" ] || ls "$pack_dir"/*.wasm >/dev/null 2>&1; then
      mkdir -p "$APP/Contents/Resources/extensions/$pack_id"
      cp -R "$pack_dir/." "$APP/Contents/Resources/extensions/$pack_id/"
    else
      mkdir -p "$APP/Contents/Helpers/$pack_id"
      cp -R "$pack_dir/." "$APP/Contents/Helpers/$pack_id/"
      # Ensure native sidecar binaries are executable before signing
      find "$APP/Contents/Helpers/$pack_id" -maxdepth 2 -type f -name 'shellax-ext-*' -exec chmod 755 {} +
    fi
  done
fi

cat > "$APP/Contents/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleDevelopmentRegion</key>
  <string>en</string>
  <key>CFBundleDisplayName</key>
  <string>ShellAX</string>
  <key>CFBundleExecutable</key>
  <string>shellax</string>
  <key>CFBundleIconFile</key>
  <string>AppIcon</string>
  <key>CFBundleIdentifier</key>
  <string>com.daxiangme.shellax</string>
  <key>CFBundleInfoDictionaryVersion</key>
  <string>6.0</string>
  <key>CFBundleName</key>
  <string>ShellAX</string>
  <key>CFBundlePackageType</key>
  <string>APPL</string>
  <key>CFBundleShortVersionString</key>
  <string>${NUM}</string>
  <key>CFBundleVersion</key>
  <string>${NUM}</string>
  <key>LSMinimumSystemVersion</key>
  <string>12.0</string>
  <key>LSApplicationCategoryType</key>
  <string>public.app-category.developer-tools</string>
  <key>NSHighResolutionCapable</key>
  <true/>
  <key>NSSupportsAutomaticTermination</key>
  <false/>
  <key>NSSupportsSuddenTermination</key>
  <false/>
</dict>
</plist>
EOF

# Ad-hoc signature so Apple Silicon launches cleanly without "damaged app" errors.
# Sign nested Mach-O helpers first, then shellax-cli, then --deep on the outer .app bundle.
xattr -cr "$APP"
if [ -d "$APP/Contents/Helpers" ]; then
  while IFS= read -r helper_bin; do
    codesign --force -s - "$helper_bin"
  done < <(find "$APP/Contents/Helpers" -type f -perm -111)
fi
codesign --force -s - "$APP/Contents/MacOS/shellax-cli"
codesign --force --deep -s - "$APP"
codesign --verify --deep --strict --verbose=2 "$APP"

VER_TAG="v${VER}"
DMG="$OUT/ShellAX-${VER_TAG}-${EDITION}-macos-${ARCH}.dmg"
ZIP_NAME="ShellAX-${VER_TAG}-${EDITION}-macos-${ARCH}.zip"
ZIP="$OUT/$ZIP_NAME"

STAGE="$(mktemp -d)"
MNT=""
cleanup() {
  if [ -n "$MNT" ] && [ -d "$MNT" ]; then
    hdiutil detach "$MNT" >/dev/null 2>&1 || true
    rmdir "$MNT" >/dev/null 2>&1 || true
  fi
  rm -rf "$STAGE"
}
trap cleanup EXIT

ditto "$APP" "$STAGE/ShellAX.app"

ok=0
if command -v create-dmg >/dev/null 2>&1; then
  for i in 1 2 3 4 5; do
    rm -f "$DMG"
    if create-dmg --volname ShellAX \
         --window-pos 200 120 --window-size 600 380 --icon-size 110 \
         --icon ShellAX.app 160 180 --hide-extension ShellAX.app \
         --app-drop-link 440 180 --no-internet-enable --hdiutil-retries 10 \
         "$DMG" "$STAGE"; then
      ok=1
      break
    fi
    echo "create-dmg attempt $i failed, retrying..."
    sleep 10
  done
fi

if [ "$ok" -eq 0 ]; then
  echo "Packaging .dmg via hdiutil"
  ln -s /Applications "$STAGE/Applications"
  cat > "$STAGE/安装说明.txt" <<EOF
ShellAX ${VER} (${EDITION}, ${ARCH_LABEL})

安装：把 ShellAX 拖到「应用程序」文件夹。
命令行：ShellAX.app/Contents/MacOS/shellax-cli

这个包仅做 ad-hoc 签名、未公证。第一次打开如果被系统拦住，
请在 Finder 里对 ShellAX 点右键选择「打开」，或执行：
  xattr -dr com.apple.quarantine /Applications/ShellAX.app
EOF
  for i in 1 2 3 4 5; do
    rm -f "$DMG"
    if hdiutil create -volname "ShellAX" -srcfolder "$STAGE" -ov -format UDZO "$DMG"; then
      ok=1
      break
    fi
    sleep 10
  done
fi
[ "$ok" -eq 1 ]

# Verify mounted DMG layout and code signature
MNT="$(mktemp -d)"
hdiutil attach -nobrowse -readonly -mountpoint "$MNT" "$DMG"
test -d "$MNT/ShellAX.app" && test -L "$MNT/Applications"
codesign --verify --deep --strict "$MNT/ShellAX.app"
for i in 1 2 3 4 5; do
  hdiutil detach "$MNT" && break || sleep 5
done
rmdir "$MNT" 2>/dev/null || true
MNT=""

rm -f "$ZIP"
(cd "$OUT" && ditto -c -k --keepParent ShellAX.app "$ZIP_NAME")

(
  cd "$OUT"
  files=()
  for f in ShellAX-*.dmg ShellAX-*.zip; do
    [ -f "$f" ] && files+=("$f")
  done
  if [ "${#files[@]}" -gt 0 ]; then
    shasum -a 256 "${files[@]}" > SHA256SUMS.txt
  fi
)

ls -lh "$APP/Contents/MacOS/shellax" "$DMG" "$ZIP"
