#!/usr/bin/env bash
set -euo pipefail

cd "$(dirname "$0")"

profile=debug
case "${1-}" in
  "") ;;
  --release) profile=release ;;
  *)
    printf 'Usage: %s [--release]\n' "$0" >&2
    exit 2
    ;;
esac
if [ "$#" -gt 1 ]; then
  printf 'Usage: %s [--release]\n' "$0" >&2
  exit 2
fi
if [ "$(uname -s)" != Darwin ]; then
  printf 'The bbui app bundle requires macOS.\n' >&2
  exit 1
fi

npm --prefix web ci
npm --prefix web run build

if [ "$profile" = release ]; then
  cargo build --locked --target-dir target --release
else
  cargo build --locked --target-dir target
fi

output_dir="$PWD/target/$profile"
bundle="$output_dir/bbui.app"
staging_dir="$(mktemp -d "$output_dir/.bbui.XXXXXXXX")"
trap 'rm -rf -- "$staging_dir"' EXIT
staged_bundle="$staging_dir/bbui.app"
contents="$staged_bundle/Contents"

mkdir -p "$contents/MacOS" "$contents/Resources"
cp "$output_dir/bbui" "$contents/MacOS/bbui"
cp icons/icon.icns "$contents/Resources/icon.icns"

config=tauri.conf.json
plist="$contents/Info.plist"
plutil -create xml1 "$plist"
plutil -insert CFBundleName -string "$(jq -er .productName "$config")" "$plist"
plutil -insert CFBundleIdentifier -string "$(jq -er .identifier "$config")" "$plist"
plutil -insert CFBundleExecutable -string bbui "$plist"
plutil -insert CFBundleIconFile -string icon.icns "$plist"
plutil -insert CFBundlePackageType -string APPL "$plist"
version="$(jq -er .version "$config")"
plutil -insert CFBundleShortVersionString -string "$version" "$plist"
plutil -insert CFBundleVersion -string "$version" "$plist"
plutil -insert NSHighResolutionCapable -bool YES "$plist"

codesign --force --sign - "$staged_bundle"
rm -rf -- "$bundle"
mv "$staged_bundle" "$bundle"
printf '%s\n' "$bundle"
