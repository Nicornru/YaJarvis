#!/bin/sh
set -eu
cd "$(dirname "$0")"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
case "$(uname)" in
    Darwin) shared=-dynamiclib; dylib= ;;
    *) shared=-shared; dylib=-ldl ;;
esac
cc -Wall -Wextra -Werror "$shared" -fPIC audio.c -o "$tmp/libaaudio.so"
cc -Wall -Wextra -Werror -Iinclude ../aaudio_sink.c -o "$tmp/sink" $dylib
run() {
    LD_LIBRARY_PATH="$tmp" DYLD_LIBRARY_PATH="$tmp" "$tmp/sink" --chunk 64 --rate 24000
}
run </dev/null >"$tmp/out"
test ! -s "$tmp/out"
dd if=/dev/zero of="$tmp/pcm" bs=2 count=77 2>/dev/null
run <"$tmp/pcm" >"$tmp/out"
printf 'open 1 1 24000 1\nstop 77\ndrained\nclosed 77\n' >"$tmp/expected"
diff -u "$tmp/expected" "$tmp/out"
if (FAIL_WRITE=1 run) <"$tmp/pcm" >"$tmp/out" 2>"$tmp/error"; then exit 1; fi
grep -qx 'closed 0' "$tmp/out"
if grep -q '^stop' "$tmp/out"; then exit 1; fi
if (FAIL_WAIT=1 run) <"$tmp/pcm" >"$tmp/out" 2>"$tmp/error"; then exit 1; fi
grep -qx 'closed 77' "$tmp/out"
