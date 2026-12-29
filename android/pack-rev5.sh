#!/bin/sh
# Usage: sh android/pack-rev5.sh path/to/jarvisd-arm64 new-output-directory
set -eu
[ "$#" -eq 2 ] || { echo "Expected core path and new output directory" >&2; exit 2; }
src=$(cd "$(dirname "$0")" && pwd)
core=$1
out=$2
hash_file() {
    if command -v sha256sum >/dev/null 2>&1; then
        sha256sum "$@"
    else
        shasum -a 256 "$@"
    fi
}
expected=f0b6845f3acf3732ecce26b295085c9de981471f0d852704e6d5a64cbfdab00e
actual=$(hash_file "$core")
[ "${actual%% *}" = "$expected" ] || { echo "Expected upstream jarvisd-arm64 v0.11.7" >&2; exit 1; }
for file in aaudio-sink-arm64 vqe-bridge-arm64 mini1-pcm max-rev5.sh; do
    test -s "$src/$file" || { echo "Missing $file. Build android/ first." >&2; exit 1; }
done
mkdir "$out"
mkdir -m 700 "$out/preview"
cp "$core" "$out/preview/jarvisd"
cp "$src/aaudio-sink-arm64" "$out/preview/aaudio-sink"
cp "$src/vqe-bridge-arm64" "$out/preview/vqe-bridge"
cp "$src/mini1-pcm" "$src/max-rev5.sh" "$out/preview/"
cp "$src/MAX-REV5.md" "$out/README.md"
cp "$src/../LICENSE" "$src/../CREDITS.md" "$src/../THIRD_PARTY.md" "$out/"
cp -R "$src/../LICENSES" "$out/"
(
    cd "$out"
    chmod 700 preview/*
    hash_file preview/* > SHA256SUMS
)
