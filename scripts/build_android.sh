#!/usr/bin/env bash
# Compila vidrestore-rs (sin GUI) para Android ARM64.
# Se invoca con `bash scripts/build_android.sh`: /storage es noexec.
set -euo pipefail

readonly TARGET="aarch64-linux-android"
readonly BIN_NAME="vidrestore-rs"
readonly TERMUX_CLANG="/data/data/com.termux/files/usr/bin/clang"

usage() {
    cat <<'EOF'
Uso: bash scripts/build_android.sh [--native | --cross] [--install] [-h]

  --native    compila en el propio Termux
  --cross     compilación cruzada para aarch64-linux-android (PC o PRoot)
  --install   copia el binario a $PREFIX/bin (solo dentro de Termux)
  -h          muestra esta ayuda

Sin --native ni --cross se detecta el entorno.
EOF
}

die() {
    printf 'error: %s\n' "$*" >&2
    exit 1
}

is_termux() {
    [[ "${PREFIX:-}" == *com.termux* && "$(uname -o)" == "Android" ]]
}

mode=""
install=0
while (($#)); do
    case "$1" in
        --native | --cross)
            [[ -z "$mode" || "$mode" == "${1#--}" ]] || die "--native y --cross son incompatibles"
            mode="${1#--}"
            ;;
        --install) install=1 ;;
        -h | --help)
            usage
            exit 0
            ;;
        *)
            usage >&2
            die "opción desconocida: $1"
            ;;
    esac
    shift
done

if [[ -z "$mode" ]]; then
    if is_termux; then
        mode="native"
    else
        mode="cross"
    fi
fi

if ((install)) && ! is_termux; then
    die "--install solo funciona dentro de Termux"
fi

script_dir="$(cd -P -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd -P)"
root="$(dirname -- "$script_dir")"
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

build_args=(build --release --no-default-features)

if [[ "$mode" == "native" ]]; then
    command -v cargo >/dev/null || die "falta cargo. Instálalo con: pkg install rust"
    command -v clang >/dev/null || die "falta clang. Instálalo con: pkg install clang"
    printf 'Compilación nativa\n'
    cargo "${build_args[@]}"
    binary="$target_dir/${CARGO_BUILD_TARGET:+$CARGO_BUILD_TARGET/}release/$BIN_NAME"
else
    command -v cargo >/dev/null || die "falta cargo. Instala Rust desde https://rustup.rs"

    libdir="$(rustc --print target-libdir --target "$TARGET" 2>/dev/null || true)"
    if [[ -z "$libdir" ]] || ! compgen -G "$libdir/libstd-*" >/dev/null; then
        die "falta el target $TARGET. Instálalo con: rustup target add $TARGET"
    fi

    if command -v cargo-ndk >/dev/null && [[ -n "${ANDROID_NDK_HOME:-}${ANDROID_NDK_ROOT:-}" ]]; then
        printf 'Compilación cruzada con cargo-ndk\n'
        # --platform vale en cargo-ndk 3 y 4; la forma corta cambió entre ambos.
        cargo ndk -t arm64-v8a --platform 24 "${build_args[@]}"
    elif [[ -n "${CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER:-}" || -x "$TERMUX_CLANG" ]]; then
        export CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER="${CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER:-$TERMUX_CLANG}"
        printf 'Compilación cruzada con el linker %s\n' "$CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER"
        cargo "${build_args[@]}" --target "$TARGET"
    else
        die "no hay con qué enlazar para Android. Opciones:
  1) Instala cargo-ndk (cargo install cargo-ndk) y define ANDROID_NDK_HOME con la ruta del NDK.
  2) Define CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER con un linker para Android
     (en PRoot sobre Termux: pkg install clang, desde Termux)."
    fi
    binary="$target_dir/$TARGET/release/$BIN_NAME"
fi

[[ -f "$binary" ]] || die "la compilación terminó, pero no existe el binario $binary"
printf '\nBinario: %s (%s)\n' "$binary" "$(du -h -- "$binary" | cut -f1)"

if ((install)); then
    cp -- "$binary" "$PREFIX/bin/$BIN_NAME"
    chmod 755 "$PREFIX/bin/$BIN_NAME"
    printf 'Instalado en %s\n' "$PREFIX/bin/$BIN_NAME"
    printf 'Siguiente paso: pkg install ffmpeg (si falta) y %s -h\n' "$BIN_NAME"
elif is_termux; then
    printf 'Siguientes pasos:\n'
    printf '  cp "%s" "$PREFIX/bin/"    (o repite con --install)\n' "$binary"
    printf '  pkg install ffmpeg\n'
    printf '  %s -h\n' "$BIN_NAME"
else
    printf 'Siguientes pasos:\n'
    printf '  1) Lleva el binario al teléfono, por ejemplo a /storage/emulated/0/Download/\n'
    printf '  2) En Termux: cp /storage/emulated/0/Download/%s "$PREFIX/bin/" && chmod 755 "$PREFIX/bin/%s"\n' \
        "$BIN_NAME" "$BIN_NAME"
    printf '  3) En Termux: pkg install ffmpeg && %s -h\n' "$BIN_NAME"
fi
