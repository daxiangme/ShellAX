#!/usr/bin/env bash
# Build the release binaries and assemble Linux packages (tar.gz, plus AppImage when appimagetool is available):
#   dist/ShellAX-v<version>-<edition>-linux-<arch>.tar.gz
#   dist/ShellAX-v<version>-<edition>-linux-<arch>.AppImage   (when appimagetool is installed)
#
# Usage:
#   tools/package_linux.sh [--edition full|base] [--ext-dir <dir>] [--out <dir>] [--no-build]
set -euo pipefail

cd "$(dirname "$0")/.."

EDITION="full"
EXT_DIR=""
OUT="${OUT:-dist}"
NO_BUILD="${NOBUILD:-}"

usage() {
  cat <<'USAGE'
Usage: tools/package_linux.sh [options]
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
VER_TAG="v${VER}"

case "$(uname -m)" in
  x86_64|amd64)
    ARCH="x86_64"
    TARGET="x86_64-unknown-linux-gnu"
    ;;
  aarch64|arm64)
    ARCH="aarch64"
    TARGET="aarch64-unknown-linux-gnu"
    ;;
  *)
    ARCH="$(uname -m)"
    TARGET="${ARCH}-unknown-linux-gnu"
    ;;
esac

if [ -z "$NO_BUILD" ]; then
  cargo build --profile dist --bin shellax --bin shellax-cli
fi

for bin in target/dist/shellax target/dist/shellax-cli; do
  [ -f "$bin" ] || { echo "error: missing $bin (run without --no-build)" >&2; exit 1; }
done

mkdir -p "$OUT"
OUT_ABS="$(cd "$OUT" && pwd)"

STAGE="$(mktemp -d)"
trap 'rm -rf "$STAGE"' EXIT

APPDIR="$STAGE/AppDir"
mkdir -p \
  "$APPDIR/usr/bin" \
  "$APPDIR/usr/share/applications" \
  "$APPDIR/usr/share/icons/hicolor/256x256/apps" \
  "$APPDIR/usr/share/doc/shellax" \
  "$APPDIR/usr/share/shellax"

cp target/dist/shellax "$APPDIR/usr/bin/shellax"
cp target/dist/shellax-cli "$APPDIR/usr/bin/shellax-cli"
chmod 755 "$APPDIR/usr/bin/shellax" "$APPDIR/usr/bin/shellax-cli"

cp packaging/shellax.desktop "$APPDIR/usr/share/applications/shellax.desktop"
cp packaging/shellax-256.png "$APPDIR/usr/share/icons/hicolor/256x256/apps/shellax.png"
cp THIRD_PARTY_NOTICES.md "$APPDIR/usr/share/doc/shellax/THIRD_PARTY_NOTICES.md"

cat > "$APPDIR/usr/share/shellax/edition.json" <<EOF
{
  "edition": "${EDITION}",
  "version": "${VER}",
  "target": "${TARGET}"
}
EOF

# Bundle read-only extensions into usr/lib/shellax/extensions/ for Full edition
# (discovered automatically by src/ext/registry.rs from <prefix>/bin/shellax -> <prefix>/lib/shellax/extensions)
if [ "$EDITION" = "full" ] && [ -n "$EXT_DIR" ]; then
  mkdir -p "$APPDIR/usr/lib/shellax/extensions"
  for pack_dir in "$EXT_DIR"/*/; do
    [ -d "$pack_dir" ] || continue
    pack_id="$(basename "$pack_dir")"
    mkdir -p "$APPDIR/usr/lib/shellax/extensions/$pack_id"
    cp -R "$pack_dir/." "$APPDIR/usr/lib/shellax/extensions/$pack_id/"
    find "$APPDIR/usr/lib/shellax/extensions/$pack_id" -maxdepth 2 -type f -name 'shellax-ext-*' -exec chmod 755 {} +
  done
fi

# ---- tar.gz (FHS layout: bin/, lib/shellax/extensions/, share/...) ------------------------------------
TAR_ROOT="ShellAX-${VER_TAG}-${EDITION}-linux-${ARCH}"
mkdir -p "$STAGE/$TAR_ROOT"
cp -R "$APPDIR/usr/." "$STAGE/$TAR_ROOT/"

TARBALL="$OUT_ABS/${TAR_ROOT}.tar.gz"
rm -f "$TARBALL"
tar -czf "$TARBALL" -C "$STAGE" "$TAR_ROOT"
echo "Created $TARBALL"

# ---- AppImage (when appimagetool is available) --------------------------------------------------------
APPIMAGE_TOOL="${APPIMAGETOOL:-}"
if [ -z "$APPIMAGE_TOOL" ] && command -v appimagetool >/dev/null 2>&1; then
  APPIMAGE_TOOL="$(command -v appimagetool)"
fi

APPIMAGE=""
if [ -n "$APPIMAGE_TOOL" ] && [ -x "$APPIMAGE_TOOL" ]; then
  cp packaging/shellax.desktop "$APPDIR/shellax.desktop"
  cp packaging/shellax-256.png "$APPDIR/shellax.png"
  ln -sf shellax.png "$APPDIR/.DirIcon"
  cat > "$APPDIR/AppRun" <<'APPRUN'
#!/bin/sh
HERE="$(dirname "$(readlink -f "$0")")"
export PATH="$HERE/usr/bin:$PATH"
exec "$HERE/usr/bin/shellax" "$@"
APPRUN
  chmod 755 "$APPDIR/AppRun"

  APPIMAGE="$OUT_ABS/ShellAX-${VER_TAG}-${EDITION}-linux-${ARCH}.AppImage"
  rm -f "$APPIMAGE"
  if ! ARCH="$ARCH" "$APPIMAGE_TOOL" --no-appstream "$APPDIR" "$APPIMAGE"; then
    echo "Retrying appimagetool with APPIMAGE_EXTRACT_AND_RUN=1 (no FUSE)..."
    APPIMAGE_EXTRACT_AND_RUN=1 ARCH="$ARCH" "$APPIMAGE_TOOL" --no-appstream "$APPDIR" "$APPIMAGE"
  fi
  chmod 755 "$APPIMAGE"
  echo "Created $APPIMAGE"
else
  echo "Note: appimagetool not found; skipped .AppImage generation (tar.gz is ready)."
fi

# ---- Checksums ----------------------------------------------------------------------------------------
(
  cd "$OUT_ABS"
  files=()
  for f in ShellAX-*.tar.gz ShellAX-*.AppImage; do
    [ -f "$f" ] && files+=("$f")
  done
  if [ "${#files[@]}" -gt 0 ]; then
    if command -v sha256sum >/dev/null 2>&1; then
      sha256sum "${files[@]}" > SHA256SUMS.txt
    else
      shasum -a 256 "${files[@]}" > SHA256SUMS.txt
    fi
  fi
)

ls -lh "$TARBALL" ${APPIMAGE:+"$APPIMAGE"}
