#!/usr/bin/env bash
# Stage the optional Ubuntu Noble GTK runtime and patch only the staged app.

set -Eeuo pipefail
export LC_ALL=C

deb=$1
target=$2
root=$3

die() {
    printf 'forge private GTK package: %s\n' "$*" >&2
    exit 1
}

[[ "$target" == x86_64-unknown-linux-gnu ]] || die 'requires x86_64-unknown-linux-gnu'
[[ "$deb" == /* && -f "$deb" && -r "$deb" ]] || die 'JTERM_GTK_X11_DEB must name an absolute readable .deb path'
for tool in dpkg-deb readelf patchelf; do
    command -v "$tool" >/dev/null || die "requires $tool"
done

version=$(dpkg-deb -f "$deb" Version)
[[ $(dpkg-deb -f "$deb" Package) == libgtk-4-1 &&
   $(dpkg-deb -f "$deb" Source) == gtk4 &&
   $(dpkg-deb -f "$deb" Architecture) == amd64 &&
   "$version" =~ ^4\.14\.5\+ds-0ubuntu0\.[0-9]+\+jterm[1-9][0-9]*$ ]] \
    || die 'expected an amd64 Ubuntu Noble gtk4 downstream runtime package'

extracted=$(mktemp -d "${root%/*}/gtk-deb.XXXXXX")
extracted=$(realpath -e -- "$extracted")
dpkg-deb -x "$deb" "$extracted"
library_dir="$extracted/usr/lib/x86_64-linux-gnu"
[[ $(realpath -e -- "$library_dir") == "$library_dir" ]] || die 'unexpected GTK library directory'
gtk_soname=libgtk-4.so.1
gtk_target=$(readlink -- "$library_dir/$gtk_soname") || die 'missing GTK SONAME link'
[[ "$gtk_target" =~ ^libgtk-4\.so\.1\.[0-9]+\.[0-9]+$ ]] || die 'unexpected GTK SONAME link'
gtk_library="$library_dir/$gtk_target"
copyright="$extracted/usr/share/doc/libgtk-4-1/copyright"
for file in "$gtk_library" "$copyright"; do
    [[ -f "$file" && -s "$file" && ! -L "$file" &&
       $(realpath -e -- "$file") == "$file" ]] || die "missing regular GTK library or copyright: $file"
done

binary="$root/bin/forge"
for file in "$binary" "$gtk_library"; do
    header=$(readelf -hW "$file")
    [[ "$header" == *ELF64* && "$header" == *'Advanced Micro Devices X86-64'* ]] \
        || die "expected an amd64 ELF: $file"
done
gtk_dynamic=$(readelf -dW "$gtk_library")
grep -Eq '\(SONAME\).*\[libgtk-4\.so\.1\]$' <<<"$gtk_dynamic" || die 'unexpected GTK ELF SONAME'
app_dynamic=$(readelf -dW "$binary")
grep -Eq '\(NEEDED\).*\[libgtk-4\.so\.1\]$' <<<"$app_dynamic" || die 'Forge must link GTK directly'
if grep -Eq '\((RPATH|RUNPATH)\)' <<<"$app_dynamic"$'\n'"$gtk_dynamic"; then
    die 'Forge and GTK must have no pre-existing RPATH or RUNPATH'
fi
[[ $(patchelf --print-interpreter "$binary") == /lib64/ld-linux-x86-64.so.2 ]] \
    || die 'Forge must use the system amd64 GNU/Linux interpreter'

digest=$(sha256sum <"$gtk_library")
digest=${digest%% *}
runtime="lib/forge/gtk-$digest"
install -Dm0644 "$gtk_library" "$root/$runtime/$gtk_soname"
install -Dm0644 "$copyright" "$root/share/doc/forge/Gtk4-COPYRIGHT"
printf 'version=%s\nsha256=%s\n' "$version" "$digest" >"$root/lib/forge/gtk-runtime"
runpath="\$ORIGIN/../$runtime"
patchelf --set-rpath "$runpath" "$binary"
[[ $(patchelf --print-rpath "$binary") == "$runpath" ]] || die 'failed to write the private GTK RUNPATH'
