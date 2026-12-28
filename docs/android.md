# vidrestore-rs en Android (Termux)

[Volver al inicio](../README.md)

Versión de línea de órdenes para Android ARM64 (aarch64).

## Instalación rápida

1. Descarga `Video-Restore-…-android-arm64.tar.gz` de
   [Releases](https://github.com/xZeroX9999x/Video-Restore/releases).
2. En Termux, instala FFmpeg y da acceso al almacenamiento:

   ```sh
   pkg install ffmpeg
   termux-setup-storage
   ```

3. Descomprime e instala, con el nombre del archivo descargado:

   ```sh
   tar xzf ~/storage/downloads/Video-Restore-0.1.0-beta.2-android-arm64.tar.gz
   cd Video-Restore
   bash instalar.sh
   ```

Si prefieres compilarlo tú, sigue los apartados siguientes.

## Requisitos

- Termux instalado desde F-Droid o GitHub.
- `pkg install ffmpeg` (incluye `ffprobe`, `libx264` y `libx265`).
- Acceso al almacenamiento: `termux-setup-storage`.

## Compilación

El script se invoca con `bash scripts/build_android.sh` porque `/storage` es
`noexec` y no se puede ejecutar directamente desde ahí.

**Nativa, en Termux:**

```sh
pkg install rust clang
bash scripts/build_android.sh --install
```

**Cruzada, desde un PC o desde un Ubuntu PRoot:**

```sh
rustup target add aarch64-linux-android
bash scripts/build_android.sh --cross
```

Necesita una de estas dos cosas:

- `cargo-ndk` y `ANDROID_NDK_HOME` (o `ANDROID_NDK_ROOT`) con la ruta del NDK.
- Un linker en `CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER`. En PRoot se usa
  automáticamente el `clang` de Termux si está instalado (`pkg install clang`).

Si el proyecto está en `/storage` o `/sdcard` y no defines `CARGO_TARGET_DIR`,
se compila en `$HOME/.cache/vidrestore-target-android`. El script muestra la ruta
del binario al terminar.

## Instalación del binario compilado

El binario no puede ejecutarse desde `/sdcard` ni `/storage`: Android monta el
almacenamiento compartido como `noexec` y `chmod` no lo cambia. Cópialo a
Termux:

```sh
cp /storage/emulated/0/Download/vidrestore-rs "$PREFIX/bin/"
chmod 755 "$PREFIX/bin/vidrestore-rs"
```

También sirve `~/` (y entonces se ejecuta con `~/vidrestore-rs`).

## Rutas

Tras `termux-setup-storage`, el almacenamiento compartido está en
`~/storage/shared` o en `/storage/emulated/0`; los vídeos suelen estar en
`/storage/emulated/0/Movies` o `/storage/emulated/0/DCIM`.

## Ejemplo

```sh
vidrestore-rs /storage/emulated/0/Movies/viejo.mp4 \
  -o /storage/emulated/0/Movies/viejo-restaurado.mp4 \
  --preset balanced
```

## Codificación por hardware

El programa usa el codificador del teléfono (MediaCodec) en H.264 y HEVC. Antes
comprueba que funcione con el tamaño del vídeo y que respete la calidad pedida;
si no, usa la CPU.

Medido en un Snapdragon SM8750 con un clip de 24 segundos, de 640x360 a 1280x720:

| Preset y códec | Hardware | CPU (`--no-hw`) |
| --- | --- | --- |
| `balanced`, H.264 | 12,5 s · 34 MB | 16,7 s · 29 MB |
| `balanced`, HEVC | 12,5 s · 28 MB | 33,1 s · 15 MB |
| `nuclear`, H.264 | 14,3 s · 53 MB | 22,8 s · 43 MB |
| `nuclear`, HEVC | 15,0 s · 40 MB | 28,1 s · 13 MB |

También gasta entre 4 y 8 veces menos tiempo de CPU. A cambio, los archivos
ocupan más, sobre todo en HEVC: si prefieres un archivo pequeño, usa `--no-hw`.

Un trabajo que quedó a medias con la CPU se reanuda con `--no-hw`.

## Límites

- Sin IA (no hay binarios oficiales de Real-ESRGAN ni RIFE para Android): el
  escalado es Lanczos y `--fps2x` solo avisa: se conservan los FPS originales.
- Sin interfaz gráfica.
- Los filtros van por CPU: es lento y calienta el teléfono. Empieza con clips
  cortos.
- Para trabajos largos, ejecuta antes `termux-wake-lock` (y `termux-wake-unlock`
  al acabar).
- Espacio: los temporales van junto a la salida, o a la carpeta de `--work-dir`.

## Solución de problemas

- **`Permission denied`** al ejecutar: el binario o el `CARGO_TARGET_DIR` están
  en `/storage` o `/sdcard`. Usa una carpeta de Termux.
- **`Permission denied` al leer o escribir vídeos:** ejecuta
  `termux-setup-storage` y concede el permiso.
- **Faltan `ffmpeg`/`ffprobe`:** `pkg install ffmpeg`.
- **Error con el directorio temporal:** sin `TMPDIR`, el programa prueba `$HOME`
  y la carpeta del ejecutable. Si aun así falla, define una carpeta con permisos
  de escritura: `export TMPDIR="$PREFIX/tmp"`.
