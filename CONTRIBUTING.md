# Contribuir

## Antes de enviar un cambio

```sh
cargo fmt --check
cargo clippy --all-targets
cargo check --no-default-features
cargo test -- --include-ignored
```

Las pruebas ignoradas necesitan `ffmpeg` y `ffprobe` en el `PATH`; sin ellos, usa
`cargo test`. La opción `--no-default-features` compila sin la ventana, como en
Android.

Si el proyecto está en un almacenamiento `noexec` (como `/storage` en Android),
cargo no puede ejecutar ahí sus build scripts:

```sh
export CARGO_TARGET_DIR="$HOME/.cache/vidrestore-target"
```

## Demostración de extremo a extremo

Genera un vídeo degradado, lo restaura y deja una imagen comparativa en
`prueba_e2e/`, que no debe existir de antes. En Windows, ejecútala con Git Bash:

```sh
bash scripts/prueba_e2e.sh
```

## Empaquetar para Windows

Desde Linux, genera el instalador, el zip portable y sus sumas SHA-256:

```sh
bash scripts/empaquetar_windows.sh
```

Necesita NSIS, zip, MinGW-w64 y el target `x86_64-pc-windows-gnu` de Rust.

## Empaquetar para Android

Genera el paquete para Termux (ARM64) y su suma SHA-256:

```sh
bash scripts/empaquetar_android.sh
```

Necesita lo mismo que la compilación cruzada de la [guía de
Android](docs/android.md#compilación).

## Estructura del código

| Archivo | Contenido |
| --- | --- |
| `src/pipeline.rs` | Orquestación, unión y verificación |
| `src/filters.rs` | Presets y filtros de imagen |
| `src/audio.rs` | Restauración del audio |
| `src/chunker.rs` | Análisis del vídeo y segmentos |
| `src/ai.rs` | Real-ESRGAN y RIFE |
| `src/encoder.rs` | Detección de codificadores por GPU |
| `src/tracks.rs`, `src/sidecar.rs`, `src/fonts.rs`, `src/folders.rs` | Pistas, subtítulos sueltos y fuentes |
| `src/resume.rs` | Reanudación |
| `src/tools.rs` | Búsqueda y ejecución de los programas externos |
| `src/gui.rs`, `src/cli.rs` | Ventana y línea de órdenes |

Las decisiones de diseño y el registro de tareas están en [STATE.md](STATE.md).

## Informar de un error

Abre una incidencia con la orden o las opciones usadas, el mensaje completo y el
tipo de vídeo. No adjuntes material con derechos de autor.
