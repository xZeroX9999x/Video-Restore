#!/usr/bin/env bash
# Empaqueta vidrestore-rs para Windows x64 desde Linux: zip portable e instalador NSIS.
# Se invoca con `bash scripts/empaquetar_windows.sh [CARPETA_DE_SALIDA]`: /storage es noexec.
set -euo pipefail

readonly TARGET="x86_64-pc-windows-gnu"
readonly BIN_NAME="vidrestore-rs"
readonly WINDRES="x86_64-w64-mingw32-windres"
readonly OBJDUMP="x86_64-w64-mingw32-objdump"

die() {
    printf 'error: %s\n' "$*" >&2
    exit 1
}

missing=()
for tool in cargo python3 zip makensis x86_64-w64-mingw32-gcc "$WINDRES" "$OBJDUMP" sha256sum; do
    command -v "$tool" >/dev/null || missing+=("$tool")
done
((${#missing[@]} == 0)) || die "faltan herramientas en el PATH: ${missing[*]}"

libdir="$(rustc --print target-libdir --target "$TARGET" 2>/dev/null || true)"
if [[ -z "$libdir" ]] || ! compgen -G "$libdir/libstd-*" >/dev/null; then
    die "falta el target $TARGET. Instálalo con: rustup target add $TARGET"
fi

(($# <= 1)) || die "uso: bash scripts/empaquetar_windows.sh [CARPETA_DE_SALIDA]"

script_dir="$(cd -P -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd -P)"
root="$(dirname -- "$script_dir")"

# La salida indicada es relativa a la carpeta desde la que se llama.
out_dir="${1:-}"
if [[ -n "$out_dir" && "$out_dir" != /* ]]; then
    out_dir="$PWD/$out_dir"
fi
cd -- "$root"

# El almacenamiento compartido es noexec: cargo no puede ejecutar ahí sus build scripts.
if [[ -z "${CARGO_TARGET_DIR:-}" ]]; then
    case "$root/" in
        /storage/* | /sdcard/*)
            export CARGO_TARGET_DIR="${HOME:?HOME no está definida}/.cache/vidrestore-target-windows"
            ;;
    esac
fi
target_dir="${CARGO_TARGET_DIR:-$root/target}"
[[ "$target_dir" == /* ]] || target_dir="$root/$target_dir"
out_dir="${out_dir:-$target_dir/dist}"

# Versión: la de [package] en Cargo.toml.
version="$(sed -n '/^\[package\]/,/^\[[a-z]/s/^version *= *"\([^"]*\)".*/\1/p' Cargo.toml)"
[[ "$version" =~ ^([0-9]+)\.([0-9]+)\.([0-9]+)(-[0-9A-Za-z.-]+)?$ ]] ||
    die "versión no reconocida en Cargo.toml: '$version'"
major="${BASH_REMATCH[1]}"
minor="${BASH_REMATCH[2]}"
patch="${BASH_REMATCH[3]}"
suffix="${BASH_REMATCH[4]}"
build=0
if [[ -n "$suffix" ]]; then
    build=1
    [[ "$suffix" =~ ([0-9]+)$ ]] && build="${BASH_REMATCH[1]}"
fi
version_num="$major.$minor.$patch.$build"

tmp="$(mktemp -d)"
trap 'rm -rf -- "$tmp"' EXIT

# Recurso de Windows. Se compila dentro de la carpeta temporal, con rutas
# relativas, porque windres falla con espacios en las rutas.
cp -- installer/recursos.rc installer/icono.ico "$tmp/"
{
    printf '#define VERSION_TEXT "%s"\n' "$version"
    printf '#define VERSION_NUM %s\n' "${version_num//./,}"
} >"$tmp/version_generada.h"
(cd -- "$tmp" && "$WINDRES" -c 65001 -I . -i recursos.rc -O coff -o recursos.o)

# Sin esto, los mensajes de error internos llevarían las rutas de este equipo.
export RUSTFLAGS="${RUSTFLAGS:-} --remap-path-prefix=${CARGO_HOME:-$HOME/.cargo}=/cargo --remap-path-prefix=$root=. --remap-path-prefix=$target_dir=/target"

printf 'Compilando %s %s para %s\n' "$BIN_NAME" "$version" "$TARGET"
cargo rustc --release --locked --bin "$BIN_NAME" --target "$TARGET" -- \
    -C "link-arg=$tmp/recursos.o" -C strip=symbols
exe="$target_dir/$TARGET/release/$BIN_NAME.exe"
[[ -f "$exe" ]] || die "la compilación terminó, pero no existe $exe"

# El exe no debe necesitar DLL de MinGW, que Windows no trae.
dlls="$("$OBJDUMP" -p "$exe" | sed -n 's/^[[:space:]]*DLL Name: //p')"
if grep -Eiq '^(libgcc|libstdc\+\+|libwinpthread)' <<<"$dlls"; then
    die "el exe depende de DLL de MinGW:
$dlls"
fi

stage="$tmp/Video-Restore"
mkdir -p -- "$stage/scripts"
cp -- "$exe" "$stage/$BIN_NAME.exe"

# Copia un archivo de texto con fin de línea CRLF, sin duplicar CR.
copy_crlf() {
    sed -e 's/\r$//' -e 's/$/\r/' "$1" >"$2"
}

copy_crlf restaurar_nuclear.bat "$stage/restaurar_nuclear.bat"
copy_crlf descargar_componentes.bat "$stage/descargar_componentes.bat"
copy_crlf scripts/setup_bins.ps1 "$stage/scripts/setup_bins.ps1"
copy_crlf installer/LEEME.txt "$stage/LEEME.txt"
copy_crlf LICENSE "$stage/LICENSE.txt"
python3 -I scripts/licencias_terceros.py "$tmp/licencias.txt"
copy_crlf "$tmp/licencias.txt" "$stage/LICENCIAS-TERCEROS.txt"

# El LEEME debe llevar BOM de UTF-8.
if [[ "$(head -c 3 -- "$stage/LEEME.txt")" != $'\xef\xbb\xbf' ]]; then
    sed -i '1s/^/\xef\xbb\xbf/' "$stage/LEEME.txt"
fi

zip_name="Video-Restore-$version-portable-x64.zip"
setup_name="Video-Restore-$version-instalador-x64.exe"

(cd -- "$tmp" && zip -q -r -X "$zip_name" Video-Restore)

makensis -V2 -INPUTCHARSET UTF8 \
    "-DVERSION=$version" \
    "-DVERSION_NUM=$version_num" \
    "-DSTAGE=$stage" \
    "-DOUTPUT=$tmp/$setup_name" \
    installer/video-restore.nsi

(cd -- "$tmp" && sha256sum -- "$zip_name" "$setup_name" >SHA256SUMS.txt)

mkdir -p -- "$out_dir"
for file in "$zip_name" "$setup_name" SHA256SUMS.txt; do
    cp -f -- "$tmp/$file" "$out_dir/$file"
done

printf '\nArtefactos en %s\n' "$out_dir"
cat -- "$out_dir/SHA256SUMS.txt"
