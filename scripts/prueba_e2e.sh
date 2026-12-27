#!/usr/bin/env bash
# Demostración: degrada un vídeo sintético, lo restaura y compara.
# Se invoca con `bash scripts/prueba_e2e.sh`: /storage es noexec.
set -euo pipefail

usage() {
    cat <<'EOF'
Uso: bash scripts/prueba_e2e.sh [CARPETA] [argumentos de vidrestore-rs...]

CARPETA (por defecto ./prueba_e2e) no debe existir. En ella quedan
degradado.mpg, restaurado.mp4 y comparacion.png.

El preset es siempre nuclear. Sin argumentos extra se añade --no-ai; para usar
la IA pasa cualquier otra opción, por ejemplo: --scale 2

Binario: $VIDRESTORE_BIN, vidrestore-rs del PATH o cargo run --release.
EOF
}

die() {
    printf 'error: %s\n' "$*" >&2
    exit 1
}

out="./prueba_e2e"
if (($#)); then
    case "$1" in
        -h | --help)
            usage
            exit 0
            ;;
        -*)
            usage >&2
            die "el primer argumento es la carpeta de salida, no una opción"
            ;;
        *)
            out="$1"
            shift
            ;;
    esac
fi
if (($#)); then
    extra=("$@")
else
    extra=(--no-ai)
fi

script_dir="$(cd -P -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd -P)"
root="$(dirname -- "$script_dir")"

# Si ffmpeg no está en el PATH, sirve el de bin/ del proyecto.
export PATH="$PATH:$root/bin"
command -v ffmpeg >/dev/null || die "falta ffmpeg (en el PATH o en bin/)"
command -v ffprobe >/dev/null || die "falta ffprobe (en el PATH o en bin/)"

if [[ -n "${VIDRESTORE_BIN:-}" ]]; then
    binary="$VIDRESTORE_BIN"
    # El binario se ejecuta desde la raíz del proyecto.
    if [[ "$binary" == */* && "$binary" != /* && "$binary" != ?:* ]]; then
        binary="$PWD/$binary"
    fi
    run=("$binary")
elif command -v vidrestore-rs >/dev/null; then
    run=("$(command -v vidrestore-rs)")
else
    command -v cargo >/dev/null || die "falta vidrestore-rs y cargo; define VIDRESTORE_BIN"
    # El almacenamiento compartido es noexec: cargo no puede compilar ahí.
    if [[ -z "${CARGO_TARGET_DIR:-}" ]]; then
        case "$root/" in
            /storage/* | /sdcard/*)
                export CARGO_TARGET_DIR="${HOME:?HOME no está definida}/.cache/vidrestore-target"
                ;;
        esac
    fi
    run=(cargo run --release --no-default-features --manifest-path "$root/Cargo.toml" --)
fi

[[ ! -e "$out" && ! -L "$out" ]] || die "ya existe $out; indica otra carpeta (no se borra nada)"
mkdir -p -- "$out"
out="$(cd -- "$out" && pwd)"
trap 'rm -f -- "$out/referencia.mkv"' EXIT

ff() {
    ffmpeg -hide_banner -nostdin "$@"
}

printf 'Generando el vídeo degradado...\n'
ff -v fatal -f lavfi -i 'testsrc2=s=320x240:r=25:d=8' -pix_fmt yuv420p \
    -c:v ffv1 "$out/referencia.mkv"
ff -v fatal -i "$out/referencia.mkv" \
    -f lavfi -i "aevalsrc='0.05*sin(2*PI*220*t)+0.01*(random(0)*2-1)':s=44100:d=8" \
    -map 0:v -map 1:a -vf noise=alls=30:allf=t \
    -c:v mpeg2video -b:v 300k -maxrate 300k -bufsize 600k -g 15 \
    -c:a mp2 "$out/degradado.mpg"

printf 'Restaurando...\n'
# Desde la raíz, para que el programa encuentre los motores de IA en ./bin.
(cd -- "$root" && "${run[@]}" "$out/degradado.mpg" --preset nuclear \
    -o "$out/restaurado.mp4" "${extra[@]}")

# SSIM de luma respecto a la referencia, a 320x240.
ssim() {
    ff -i "$1" -i "$out/referencia.mkv" -lavfi \
        '[0:v]scale=320:240:flags=area,settb=AVTB,setpts=PTS-STARTPTS[a];[1:v]settb=AVTB,setpts=PTS-STARTPTS[b];[a][b]ssim' \
        -an -f null - 2>&1 | sed -n 's/.*SSIM Y:\([0-9.]*\).*/\1/p'
}

size="$(ffprobe -v error -select_streams v:0 -show_entries stream=width,height \
    -of csv=s=x:p=0 "$out/restaurado.mp4" | tr -d '\r')"
width="${size%x*}"
height="${size#*x}"

# Fotograma 100 (segundo 4). Se cuenta en vez de usar -ss, impreciso en MPG.
pick='trim=start_frame=100:end_frame=101,setpts=PTS-STARTPTS'
ff -v error -i "$out/degradado.mpg" -i "$out/restaurado.mp4" -filter_complex \
    "[0:v]$pick,scale=$width:$height:flags=neighbor,format=rgb24,setsar=1[a];[1:v]$pick,format=rgb24,setsar=1[b];[a][b]hstack" \
    -frames:v 1 "$out/comparacion.png"

before="$(ssim "$out/degradado.mpg")"
after="$(ssim "$out/restaurado.mp4")"

printf '\nSSIM de luma (1 = idéntico al original)\n'
printf '  degradado:  %s\n' "$before"
printf '  restaurado: %s\n' "$after"
printf '\nArchivos en %s\n' "$out"
printf '  degradado.mpg, restaurado.mp4\n'
printf '  comparacion.png (izquierda: degradado; derecha: restaurado)\n'
