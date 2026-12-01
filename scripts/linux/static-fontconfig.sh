#!/usr/bin/env bash
# Makes the Linux browser link fontconfig (and what it needs: FreeType, Expat, libpng, zlib,
# Brotli, bzip2) into itself instead of loading libfontconfig.so.1, so a machine or container
# image needs no fontconfig package to run it (fonts it still needs: a system without a
# fonts.conf gets the configuration built into vendor/fontique).
#
#   eval "$(scripts/linux/static-fontconfig.sh DIR)"    # before cargo build
#
# fontconfig-sys asks pkg-config for `fontconfig`. The pkg-config crate links a library
# statically only when asked (FONTCONFIG_STATIC=1) and when its archive is outside the system's
# library directories, so this writes DIR/fontconfig.pc, which names fontconfig with all of its
# dependencies, beside links to their archives (from libfontconfig-dev and libfreetype-dev and
# what those depend on: scripts/linux/setup.sh), and prints the two variables that make the build
# use it. libm and libc stay shared.
set -euo pipefail

dir="${1:?usage: $0 DIR}"
mkdir -p "$dir"
dir="$(cd "$dir" && pwd)"
libdir="$(pkg-config --variable=libdir fontconfig)"
libs=""
for flag in $(pkg-config --static --libs-only-l fontconfig); do
    name="${flag#-l}"
    case " $libs " in *" -l$name "*) continue ;; esac
    libs="$libs -l$name"
    [[ "$name" == m || "$name" == c ]] && continue
    if [[ ! -f "$libdir/lib$name.a" ]]; then
        echo "error: no $libdir/lib$name.a to link fontconfig statically (is the -dev package of lib$name installed?)" >&2
        exit 1
    fi
    ln -sf "$libdir/lib$name.a" "$dir/lib$name.a"
done
cat > "$dir/fontconfig.pc" <<PC
Name: Fontconfig
Description: fontconfig and its dependencies as static archives (scripts/linux/static-fontconfig.sh)
Version: $(pkg-config --modversion fontconfig)
Libs: -L$dir$libs
Cflags: $(pkg-config --cflags fontconfig)
PC
echo "static-fontconfig.sh: fontconfig $(pkg-config --modversion fontconfig) with$libs from $libdir" >&2
printf 'export PKG_CONFIG_PATH=%q\n' "$dir${PKG_CONFIG_PATH:+:$PKG_CONFIG_PATH}"
echo 'export FONTCONFIG_STATIC=1'
