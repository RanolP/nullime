#!/usr/bin/env bash
# Builds target/macos/NullIME.app (InputMethodKit input method) with cargo + swiftc, no Xcode project.
# Usage: scripts/build-macos.sh [--install]
#   NULLIME_DICT=<path>   dictionary asset to bundle (default: ./nullime-ja.dict when present)
#   SIGN_IDENTITY=<id>    codesign identity (default: - = ad-hoc)
#   --install             kill a running NullIME and copy the app to ~/Library/Input Methods
set -euo pipefail

cd "$(dirname "$0")/.."
install=0
[ "${1:-}" = "--install" ] && install=1
step() { printf '\n==> %s\n' "$*"; }

out=target/macos
app=$out/NullIME.app
gen=$out/gen
rm -rf "$app" "$gen"
mkdir -p "$gen" "$app/Contents/MacOS" "$app/Contents/Resources"

# Only arm64 is required; x86_64 joins when its rust target is installed.
archs=(aarch64)
if rustup target list --installed | grep -qx x86_64-apple-darwin; then archs+=(x86_64); fi

for arch in "${archs[@]}"; do
  step "cargo build nullime-ffi ($arch)"
  cargo build --release -p nullime-ffi --target "$arch-apple-darwin"
done

step "uniffi swift bindings -> $gen"
cargo run --release -p nullime-ffi --bin uniffi-bindgen -- generate \
  --library "target/${archs[0]}-apple-darwin/release/libnullime_ffi.a" \
  --language swift --out-dir "$gen"

step "swiftc"
bins=()
for arch in "${archs[@]}"; do
  swift_arch=arm64; [ "$arch" = x86_64 ] && swift_arch=x86_64
  bin=$out/NullIME-$swift_arch
  swiftc -O -swift-version 5 -target "$swift_arch-apple-macos13.0" -module-name NullIME \
    -Xcc "-fmodule-map-file=$gen/nullime_ffiFFI.modulemap" -I "$gen" \
    "$gen/nullime_ffi.swift" platform/macos/Sources/*.swift \
    -L "target/$arch-apple-darwin/release" -lnullime_ffi \
    -framework Cocoa -framework InputMethodKit \
    -o "$bin"
  bins+=("$bin")
done
lipo -create "${bins[@]}" -output "$app/Contents/MacOS/NullIME"
rm -f "${bins[@]}"

step "bundle"
cp platform/macos/Info.plist "$app/Contents/Info.plist"
plutil -lint "$app/Contents/Info.plist"
dict="${NULLIME_DICT:-nullime-ja.dict}"
if [ -f "$dict" ]; then
  cp "$dict" "$app/Contents/Resources/nullime-ja.dict"
else
  echo "no dictionary at $dict: the app will run with the sample dictionary"
fi

step "codesign (${SIGN_IDENTITY:--})"
codesign --force --sign "${SIGN_IDENTITY:--}" "$app"
codesign -v "$app"
echo "built $app"

if [ "$install" = 1 ]; then
  step "install -> ~/Library/Input Methods"
  pkill -x NullIME || true
  mkdir -p "$HOME/Library/Input Methods"
  rm -rf "$HOME/Library/Input Methods/NullIME.app"
  cp -R "$app" "$HOME/Library/Input Methods/NullIME.app"
  echo "installed; enable it in System Settings > Keyboard > Input Sources > +"
fi
