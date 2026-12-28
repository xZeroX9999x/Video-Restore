#!/usr/bin/env bash
# Empaqueta vidrestore-rs (sin GUI) para Android ARM64: tar.gz para Termux.
# Se invoca con `bash scripts/empaquetar_android.sh [CARPETA_DE_SALIDA]`: /storage es noexec.
set -euo pipefail

readonly TARGET="aarch64-linux-android"
readonly BIN_NAME="vidrestore-rs"
readonly TERMUX_BIN="/data/data/com.termux/files/usr/bin"

die() {
    printf 'error: %s\n' "$*" >&2
    exit 1
}

# Primer strip/readelf que funcione: de LLVM o de binutils, en el PATH o en Termux.
find_binutil() {
    local candidate
    for candidate in "llvm-$1" "$TERMUX_BIN/llvm-$1" "$TERMUX_BIN/$1" "$1"; do
        if "$candidate" --version >/dev/null 2>&1; then
            printf '%s\n' "$candidate"
            return 0
        fi
    done
    return 1
}

missing=()
for tool in cargo python3 tar gzip sha256sum; do
    command -v "$tool" >/dev/null || missing+=("$tool")
done
strip_tool="$(find_binutil strip)" || missing+=("llvm-strip")
readelf_tool="$(find_binutil readelf)" || missing+=("llvm-readelf")
((${#missing[@]} == 0)) || die "faltan herramientas: ${missing[*]}"

(($# <= 1)) || die "uso: bash scripts/empaquetar_android.sh [CARPETA_DE_SALIDA]"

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
            export CARGO_TARGET_DIR="${HOME:?HOME no está definida}/.cache/vidrestore-target-android"
            ;;
    esac
fi
target_dir="${CARGO_TARGET_DIR:-$root/target}"
[[ "$target_dir" == /* ]] || target_dir="$root/$target_dir"
out_dir="${out_dir:-$target_dir/dist}"

# Versión: la de [package] en Cargo.toml.
version="$(sed -n '/^\[package\]/,/^\[[a-z]/s/^version *= *"\([^"]*\)".*/\1/p' Cargo.toml)"
[[ "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?$ ]] ||
    die "versión no reconocida en Cargo.toml: '$version'"

tmp="$(mktemp -d)"
trap 'rm -rf -- "$tmp"' EXIT

# Sin esto, los mensajes de error internos llevarían las rutas de este equipo.
export RUSTFLAGS="${RUSTFLAGS:-} --remap-path-prefix=${CARGO_HOME:-$HOME/.cargo}=/cargo --remap-path-prefix=$root=. --remap-path-prefix=$target_dir=/target"

printf 'Compilando %s %s para %s\n' "$BIN_NAME" "$version" "$TARGET"
bash scripts/build_android.sh --cross
binary="$target_dir/$TARGET/release/$BIN_NAME"
[[ -f "$binary" ]] || die "la compilación terminó, pero no existe $binary"

stage="$tmp/Video-Restore"
mkdir -p -- "$stage"
cp -- "$binary" "$stage/$BIN_NAME"
"$strip_tool" "$stage/$BIN_NAME"

# El binario debe ser AArch64 y depender solo de bibliotecas del sistema Android.
header="$(LC_ALL=C "$readelf_tool" -h "$stage/$BIN_NAME")"
grep -q 'Machine:.*AArch64' <<<"$header" || die "el binario no es AArch64"
dynamic="$(LC_ALL=C "$readelf_tool" -d "$stage/$BIN_NAME")"
needed="$(sed -n 's/.*(NEEDED).*\[\(.*\)\].*/\1/p' <<<"$dynamic")"
[[ -n "$needed" ]] || die "no se pudieron leer las bibliotecas del binario"
foreign="$(grep -Evx 'lib(c|m|dl|log)\.so' <<<"$needed" || true)"
[[ -z "$foreign" ]] || die "el binario depende de bibliotecas que no son del sistema Android:
$foreign"
runpath="$(grep -E '\((RUNPATH|RPATH)\).*com\.termux' <<<"$dynamic" || true)"
if [[ -n "$runpath" ]]; then
    printf 'aviso: el binario lleva una ruta de bibliotecas de Termux:\n%s\n' "$runpath" >&2
fi

cp -- installer/instalar-android.sh "$stage/instalar.sh"
cp -- installer/LEEME-android.txt "$stage/LEEME.txt"
cp -- LICENSE "$stage/LICENSE.txt"
python3 -I scripts/licencias_terceros.py "$stage/LICENCIAS-TERCEROS.txt" "$TARGET" --sin-ventana
chmod 755 "$stage" "$stage/$BIN_NAME" "$stage/instalar.sh"
chmod 644 "$stage/LEEME.txt" "$stage/LICENSE.txt" "$stage/LICENCIAS-TERCEROS.txt"

tar_name="Video-Restore-$version-android-arm64.tar.gz"
tar -C "$tmp" --owner=0 --group=0 --numeric-owner -czf "$tmp/$tar_name" Video-Restore

(cd -- "$tmp" && sha256sum -- "$tar_name" >SHA256SUMS.txt)

mkdir -p -- "$out_dir"
for file in "$tar_name" SHA256SUMS.txt; do
    cp -f -- "$tmp/$file" "$out_dir/$file"
done

printf '\nArtefactos en %s\n' "$out_dir"
cat -- "$out_dir/SHA256SUMS.txt"
