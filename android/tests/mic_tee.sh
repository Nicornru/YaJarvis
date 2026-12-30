#!/bin/sh
# Прослойка микрофона на поддельной штатной библиотеке: sh android/tests/mic_tee.sh
set -eu
src=$(cd "$(dirname "$0")/.." && pwd)
cc=${CC:-cc}
dir=$(mktemp -d)
trap 'rm -rf "$dir"' EXIT
flags="-std=gnu11 -O2 -Wall -Wextra -Werror -DMIC_TEE_SOCKET=\"$dir/mic.sock\" -DMIC_TEE_RAW_SOCKET=\"$dir/raw.sock\" -DMIC_TEE_NEAR_SOCKET=\"$dir/near.sock\""
$cc $flags -shared -fPIC -fvisibility=hidden -Wl,-soname,libyandexvqe_tee.so -o "$dir/libyandexvqe.so" "$src/mic_tee.c" -ldl -lm -lpthread
$cc $flags -shared -fPIC -DFAKE_VQE -Wl,-soname,libyandexvqe.so -o "$dir/libyandexvqe.orig.so" "$src/tests/mic_tee.c"
$cc $flags -o "$dir/test" "$src/tests/mic_tee.c" -ldl -lm
"$dir/test" "$dir/libyandexvqe.so" works
$cc $flags -shared -fPIC -DFAKE_VQE -DFAKE_VERSION=0x40000 -Wl,-soname,libyandexvqe.so -o "$dir/libyandexvqe.orig.so" "$src/tests/mic_tee.c"
"$dir/test" "$dir/libyandexvqe.so" broken
rm "$dir/libyandexvqe.orig.so"
"$dir/test" "$dir/libyandexvqe.so" broken
