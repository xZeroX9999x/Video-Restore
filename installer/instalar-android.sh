#!/usr/bin/env bash
# Instala vidrestore-rs en Termux (Android ARM64). Va en el paquete como instalar.sh.
# Se invoca con `bash instalar.sh`.
set -euo pipefail

readonly BIN_NAME="vidrestore-rs"

die() {
    printf 'error: %s\n' "$*" >&2
    exit 1
}

[[ "${PREFIX:-}" == *com.termux* ]] || die "este instalador solo funciona dentro de Termux"
arch="$(uname -m)"
[[ "$arch" == "aarch64" ]] || die "se necesita un equipo aarch64 (ARM64); este es $arch"

script_dir="$(cd -P -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd -P)"
source_bin="$script_dir/$BIN_NAME"
[[ -f "$source_bin" ]] || die "no se encuentra $source_bin"

# Copia temporal en la misma carpeta para que el mv sea atómico.
tmp="$(mktemp "$PREFIX/bin/.$BIN_NAME.XXXXXX")"
trap 'rm -f -- "$tmp"' EXIT
cp -- "$source_bin" "$tmp"
chmod 755 "$tmp"
mv -f -- "$tmp" "$PREFIX/bin/$BIN_NAME"
printf 'Instalado en %s\n' "$PREFIX/bin/$BIN_NAME"

if ! command -v ffmpeg >/dev/null || ! command -v ffprobe >/dev/null; then
    printf 'aviso: faltan ffmpeg o ffprobe. Instálalos con: pkg install ffmpeg\n' >&2
fi

"$PREFIX/bin/$BIN_NAME" --version
