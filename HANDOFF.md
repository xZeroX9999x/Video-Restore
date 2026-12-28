# HANDOFF

Última actualización: 2026-12-28 · Rama: `main`

> Nota del usuario: «guarda el progreso de este proyecto».
> Reglas en `AGENTS.md` y `CLAUDE.md`; tareas, decisiones y registro técnico en `STATE.md`. No existe `loop-constraints.md`.

## 1. Objetivo y estado actual

**Objetivo**: `vidrestore-rs`, programa en Rust que restaura vídeos de mala calidad (FFmpeg e IA opcional), con ventana para Windows y línea de órdenes para Android.

**Listo** (fusionado en `main`):
- Fases 0 a 3, `T4.1`, `T5.1` y `T6.1` (detalle en `STATE.md`).
- `T3.4` (PR #2): todas las pistas de audio, subtítulos incrustados y selector MP4/MKV en la ventana.
- `T3.5` y `T3.6` (PR #3 y #4): `.srt` y `.ass` sueltos junto al vídeo, con idioma y marcas según el nombre; los estilos, solo en MKV.
- `T3.7` y `T3.8` (PR #5 y #6): fuentes sueltas que usan los `.ass`, adjuntas en MKV (`src/fonts.rs`); también en subcarpetas (3 niveles, 20 000 entradas).
- `T3.9` (PR #7): subtítulos sueltos también en subcarpetas (`src/folders.rs`) y con nombres como `Subs/2_English.srt`. `T3.10` (PR #7): `.ssa` y `.sub` (MicroDVD o VobSub con su `.idx`).
- Corregido (PR #7): falso «ya hay otra restauración de este vídeo en curso» (`acquire`, en `src/resume.rs`).
- Rediseño del repositorio (PR #8): README, guías en `docs/`, `CONTRIBUTING.md`, plantillas e imágenes; descripción y temas en GitHub.
- Licencia MIT (PR #9), con `xZeroX9999x` como titular.
- `T4.3` (PR #10): botón «Abrir archivo» (`rfd`).
- `T4.4` (PR #10): instalador NSIS y zip portable (`scripts/empaquetar_windows.sh`, `installer/`).
- `T5.2` (PR #11): codificación por hardware en Android (MediaCodec) y opción `--no-hw`. Medidas en `docs/android.md`; probado solo en un SM8750.
- `T5.3` (PR #12): paquete para Termux (`scripts/empaquetar_android.sh`).
- Publicada `v0.1.0-beta.2` (preliminar, commit `ad58ecb`): instalador y portable de Windows, paquete de Android y `SHA256SUMS.txt`. Es la única versión en GitHub.
- `HANDOFF.md` (PR #13) y lista de prueba en Windows, `docs/prueba-windows.md` (PR #14), en el repositorio.
- Última verificación completa, sobre `T5.3`: 175 pruebas pasan, incluidas las de `ffmpeg` real; `clippy` sin avisos (con y sin ventana, y para Windows).

**Pendiente**:
- Imagen social: el usuario debe subir `docs/img/vista-previa.jpg` en Settings → Social preview (la API no lo permite).
- `T4.2` (lo más importante; aplazada hasta que el usuario esté en el PC; nada se ha ejecutado nunca en Windows): instalador y desinstalador, portable, `descargar_componentes.bat`, `restaurar_nuclear.bat`, la ventana (también «Abrir archivo» y el selector de formato), Real-ESRGAN y RIFE reales, NVENC/AMF/QSV, la reanudación y los subtítulos sueltos.
- Si `T4.2` sale bien: publicar la `0.1.0` definitiva (propuesta, sin confirmar por el usuario).
- Prueba en Termux: aplazada, el usuario no quiere instalar nada por ahora (2026-12-28). `instalar.sh` solo se ha probado en una carpeta que simula Termux.
- Sin verificar: MediaCodec en otros móviles, calidad con vídeo real, subtítulos de DVD/DVB y VobSub reales (solo se probó un VobSub sintético), y `build_android.sh --native` en Termux y la vía `cargo-ndk`.

## 2. Archivos tocados y estado de Git

**Rama**: `main`, igual que en GitHub.

**Cambios sin confirmar**: ninguno. `HANDOFF.md` está en el repositorio (público): no pongas en él datos privados.

| Archivo | Acción | Nota |
|---|---|---|
| `src/tracks.rs` | creado (T3.4) | Etiquetas, `Container` y plan de subtítulos por contenedor |
| `src/sidecar.rs` | creado (T3.5) | Búsqueda por nombre y carpeta, formato, codificación y copia |
| `src/fonts.rs` | creado (T3.7) | Fuentes usadas por los `.ass` y `.ssa` y su búsqueda |
| `src/folders.rs` | creado (T3.9) | Recorrido limitado de subcarpetas, común a subtítulos y fuentes |
| `src/pipeline.rs` | modificado | Varias pistas, avisos, unión y verificación |
| `src/resume.rs` | modificado | `audio_NN.m4a` y `subtitulo_NN.*`; espera de 1 s al bloquear la carpeta |
| `src/encoder.rs` | modificado (T5.2) | MediaCodec, su prueba previa (`probe_mediacodec`) y `--no-hw` |
| `src/audio.rs`, `src/tools.rs`, `src/gui.rs` | modificados | Sondeo por pista, `probe_streams`, selector «Formato» y «Abrir archivo» |
| `scripts/empaquetar_*.sh`, `scripts/licencias_terceros.py`, `installer/` | creados (T4.4, T5.3) | Paquetes de Windows y Android |

## 3. Decisiones clave

| Decisión | Por qué | Alternativas descartadas |
|---|---|---|
| El contenedor y los subtítulos sueltos no forman parte de `Identity` (`src/resume.rs`) | Permite reanudar cambiando de MP4 a MKV o añadiendo subtítulos | Subir `FORMAT_VERSION`: invalidaría segmentos útiles |
| MP4 por defecto; avisar de los subtítulos que se pierden | Compatibilidad | Cambiar a MKV automáticamente |
| Si falla la primera pista de audio, error; si falla otra o los subtítulos, aviso y continuar | No perder horas de trabajo ni la pista principal sin notarlo | Fallar siempre u omitir siempre |
| Un sufijo no reconocido (`peli.parte2.srt`) no se incluye | Puede ser de otro vídeo | Incluir todo lo que empiece igual |
| En subcarpetas, un subtítulo sin el nombre del vídeo solo entra si una carpeta se llama como él, o si está en una de subtítulos y no hay otro vídeo | Evita tomar los de otra película | Incluir todo lo que haya en `Subs` |
| MicroDVD: mandan los FPS del archivo; si no los trae, los del vídeo | El formato mide en fotogramas | Suponer 25 |
| VobSub: una pista por idioma y solo en MKV | MP4 no admite subtítulos de imagen | — |
| MediaCodec: VBR con límites de QP, prueba previa y recuento de fotogramas; sin reintentos con otra calidad | Ignora `cq`, puede perder fotogramas sin error, y en HEVC mezclar cabeceras corrompe la unión | Reintentar con más compresión |
| FFmpeg, Real-ESRGAN y RIFE se descargan; no van en los paquetes | Son de terceros, con sus propias licencias | Incluirlos |
| `-seek_timestamp 1` al leer los subtítulos sueltos (`assemble`, en `src/pipeline.rs`) | Evita que `ffmpeg` reste el instante del primer texto | — |
| `-disposition:v:0 default` (`assemble`, en `src/pipeline.rs`) | Al fijar las marcas de otras pistas, el vídeo quedaba sin ella en MKV | — |
| Commit al terminar cada tarea; subir, abrir PR y fusionar a petición del usuario | Así se ha hecho en todas las tareas desde T3.4 | — |

## 4. Intentos fallidos y errores reales

### Generar un vídeo de prueba con subtítulos DVD a partir de texto
```
[sost#0:2/dvdsub @ 0xb40000793606cbd0] Subtitle encoding currently only possible from text to text or bitmap to bitmap
```
Causa/estado: límite de `ffmpeg`. Se probó con un PGS sintético; DVD y DVB siguen sin verificar.

### Bloqueo de la carpeta de trabajo mientras otro hilo lanza un proceso
```
descartar: ya hay otra restauración de este vídeo en curso
```
Causa/estado: el proceso recién lanzado retiene un instante el bloqueo ya soltado. Resuelto con reintentos durante 1 s; la prueba `el_bloqueo_tolera_que_se_lancen_procesos` lo reproduce.

### MediaCodec con ruido extremo (`h264_mediacodec`, 1280x720)
```
[out#0/h264 @ 0xb400007ba5008190] Output file is empty, nothing was encoded(check -ss / -t / -frames parameters if used)
```
Causa/estado: termina con código 0 y sin fotogramas. Resuelto: se comparan los que entran con los que salen (`check_frames`, en `src/pipeline.rs`).

### Prueba de audio colgada una vez (`el_silencio_total_se_restaura_sin_normalizar`)
```
ffmpeg no terminó a tiempo: ["-v", "error", "-f", "lavfi", "-t", "3", "-i", "anullsrc=r=44100:cl=mono", "/tmp/.tmpuM4HuX/silencio.wav"]
```
Causa/estado: sin confirmar; quizá por compilar a la vez. No se repitió en 72 intentos.

### Usar `gh` para los pull requests
```
/bin/bash: line 1: gh: command not found
```
Causa/estado: no está instalado. Los PR #2 a #14 se abrieron y fusionaron con la API de GitHub y el acceso ya configurado en el repo.

## 5. Próximos pasos y cómo verificar

Antes: `. ~/.cargo/env; export CARGO_TARGET_DIR="$HOME/.cache/vidrestore-target"` (`/storage` es noexec).

1. Tras cualquier cambio → `cargo fmt --check && cargo clippy --all-targets && cargo check --no-default-features && cargo test -- --include-ignored` → sin avisos ni fallos (unos 2 minutos).
2. Empaquetar → `. ~/.cache/wintools/env.sh; CARGO_TARGET_DIR="$HOME/.cache/vidrestore-target-win" bash scripts/empaquetar_windows.sh` (NSIS y MinGW están extraídos ahí, sin instalar) → tres archivos en `dist/`. Para Android: `bash scripts/empaquetar_android.sh`, sin `CARGO_TARGET_DIR`.
3. `T4.2`, en Windows (lista completa en `docs/prueba-windows.md`) → instalar la `v0.1.0-beta.2`, abrir un clip corto con «Abrir archivo», restaurarlo sin IA y con IA, y desinstalar → el vídeo se ve bien y el desinstalador solo borra lo suyo.

<!-- AUTO:inicio (lo escribe el hook al cerrar sesión; no editar a mano) -->
## Último cierre automático
- Fecha: 2026-12-27 18:12 · Motivo: clear
- Rama: main
- Último commit: 390df31 Merge pull request #1 from xZeroX9999x/feat/reanudacion

**Cambios sin confirmar** (`git status --short`, máx. 40 líneas; o "ninguno")
```text
ninguno
```
**Archivos editados por Claude en la sesión**
- .gitattributes
- .gitignore
- Cargo.toml
- README.md
- bin/.gitkeep
- docs/android.md
- restaurar_nuclear.bat
- scripts/build_android.sh
- scripts/prueba_e2e.sh
- scripts/setup_bins.ps1
- src/ai.rs
- src/audio.rs
- src/chunker.rs
- src/cli.rs
- src/encoder.rs
- src/filters.rs
- src/gui.rs
- src/lib.rs
- src/main.rs
- src/pipeline.rs
- src/resume.rs
- src/tools.rs
- tests/e2e.rs
<!-- AUTO:fin -->

## Registro de sesiones
<!-- Una línea por sesión, más reciente al final. Resume lo antiguo si el archivo crece (~150 líneas máx). -->

- 2026-12-27 18:12 (auto): 23 archivos editados, rama main
- 2026-12-27: `T3.4`, `T3.5`, `T3.6`, `T3.7` y `T3.8` terminadas y fusionadas en `main` (PR #2 a #6).
- 2026-12-27: `T3.9` y `T3.10` fusionadas (PR #7); rediseño del repositorio fusionado el 2026-12-28 (PR #8).
- 2026-12-28: licencia MIT, `T4.3`, `T4.4`, `T5.2` y `T5.3` fusionadas (PR #9 a #12). Publicada `v0.1.0-beta.2` para Windows y Android; borrada `v0.1.0-beta.1` (versión y etiqueta) a petición del usuario.
- 2026-12-28: `HANDOFF.md` y lista de prueba en Windows fusionados (PR #13 y #14); pruebas en Windows y Termux aplazadas por el usuario.
