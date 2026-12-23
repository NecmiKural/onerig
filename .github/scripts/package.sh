#!/usr/bin/env bash
# Builds one download: package.sh <onerig|onerig-desktop> <target triple>
# It lands in target/packages/. The name has no version, so the address
# releases/latest/download/<name> stays the same.
set -euo pipefail
package=$1 target=$2 exe=
export CARGO_TARGET_DIR=target CARGO_PROFILE_RELEASE_STRIP=true

case $package in
  onerig) from=(-p onerig -p onerig-gateway) programs=(onerig onerig-gateway) ;;
  onerig-desktop) from=(--manifest-path desktop/Cargo.toml) programs=(onerig-desktop) ;;
  *) echo "no such package: $package" >&2; exit 2 ;;
esac
if [[ $target == *-windows-msvc ]]; then
  exe=.exe
  # Otherwise the program needs a Microsoft runtime that not every Windows has.
  export RUSTFLAGS="-C target-feature=+crt-static"
fi
# `/update` in a download fetches the archive of this target.
export ONERIG_DOWNLOAD=$target
cargo build --release --locked --target "$target" "${from[@]}"

name=$package-$target
folder=target/packages/$name
mkdir -p "$folder"
cp LICENSE README.md "$folder"
for program in "${programs[@]}"; do
  cp "target/$target/release/$program$exe" "$folder"
done

# A program for another processor cannot be asked for its version here.
if [[ $package == onerig && $(rustc -vV) == *"host: $target"* ]]; then
  version=$(sed -n 's/^version = "\([^"]*\)".*/\1/p' Cargo.toml)
  built=$("$folder/onerig$exe" --version)
  [[ $built == "onerig $version" ]] || { echo "built '$built', expected onerig $version" >&2; exit 1; }
fi

files=(LICENSE README.md "${programs[@]/%/$exe}")
if [[ $exe ]]; then
  "$SYSTEMROOT/System32/tar.exe" -a -cf "target/packages/$name.zip" -C "$folder" "${files[@]}"
else
  tar -czf "target/packages/$name.tar.gz" -C "$folder" "${files[@]}"
fi
