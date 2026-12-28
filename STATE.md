# STATE.md — Seguimiento persistente de `vidrestore-rs`

**Estado Global:** `FASE 6 - EN CURSO`
**Tarea Activa:** ninguna (`T4.2` espera la prueba en Windows)

## Decisiones de Arquitectura

- `cli.rs`: argumentos y modo headless (`clap`).
- `tools.rs`: detección de binarios externos (`./bin/`, luego `PATH`).
- `filters.rs`: presets y cadenas de filtros de video (pre-limpieza y masterización).
- `audio.rs`: sondeo y restauración de audio.
- `chunker.rs`: sondeo de FPS y segmentación CFR.
- `ai.rs`: Real-ESRGAN y RIFE vía Vulkan, con fallback Lanczos.
- `encoder.rs`: detección de encoders GPU, con fallback CPU.
- `pipeline.rs`: orquestación de etapas, ensamblaje final y progreso.
- `tracks.rs`: etiquetas de las pistas y plan de subtítulos según el contenedor.
- `sidecar.rs`: búsqueda de subtítulos sueltos (`.srt`, `.ass`, `.ssa`, `.sub`) y conversión a UTF-8.
- `fonts.rs`: fuentes que usa un `.ass` y búsqueda por nombre interno.
- `folders.rs`: recorrido limitado de la carpeta del vídeo y sus subcarpetas.
- `gui.rs`: interfaz `eframe`/`egui`, solo con la feature `gui`.

## Entorno de Desarrollo

- `/storage` es noexec: los build scripts no pueden ejecutarse ahí. Compilar siempre con `CARGO_TARGET_DIR="$HOME/.cache/vidrestore-target"` (exportado en `~/.bashrc`).
- En shells no interactivos, cargar antes `. "$HOME/.cargo/env"` y exportar `CARGO_TARGET_DIR`.
- Rust 1.101.0 vía rustup, host `aarch64-unknown-linux-gnu`.
- `cc` es el clang de Termux (Bionic) y no enlaza glibc. `~/.cargo/config.toml` usa `~/.local/bin/cc-ubuntu-gnu` con el sysroot `~/.local/vidrestore-sysroot` y las CA de Termux.
- Gates en paralelo: usar `CARGO_TARGET_DIR="$HOME/.cache/vidrestore-target-headless"` para `--no-default-features`.
- `eframe` usa el backend `glow` (sin `wgpu`) para reducir dependencias y tiempo de compilación.

## Backlog Atómico (Checklist)

### Fase 0 — Scaffolding Aislado
- [x] `T0.1`: Inicializar crate Cargo `vidrestore-rs` con feature flags (`default = ["gui"]`, núcleo sin GUI para Android), dependencias (`anyhow`, `clap`, `tempfile`, `eframe` opcional), carpeta `bin/` y `.gitignore`.

### Fase 1 — Detección de Motores y GPU
- [x] `T1.1`: Implementar `src/tools.rs` para detectar binarios portables (`./bin/` primero, luego `PATH`, con `.exe` automático en Windows) para `ffmpeg`, `ffprobe`, `realesrgan-ncnn-vulkan` y `rife-ncnn-vulkan`.
- [x] `T1.2`: Implementar `src/encoder.rs` para detectar encoders por hardware disponibles (`h264_nvenc`, `hevc_nvenc`, `h264_amf`, `hevc_amf`, `h264_qsv`, `hevc_qsv`) con fallback seguro a `libx264`/`libx265`.

### Fase 2 — Filtros Agresivos, Audio y Segmentación
- [x] `T2.1`: Implementar `src/filters.rs` con presets `Balanced`, `Aggressive` y `Nuclear` (pre-limpieza y post-masterización anti-plástico con supersampling 4x a 2x y grano orgánico).
- [x] `T2.2`: Implementar `src/audio.rs` (restauración de audio y sondeo de pista) y `src/chunker.rs` (sondeo de FPS vía `ffprobe` y segmentación CFR segura por bloques de N segundos).

### Fase 3 — Motor IA Vulkan y Orquestador de Pipeline
- [x] `T3.1`: Implementar `src/ai.rs` (extracción de frames, ejecución de Real-ESRGAN y RIFE con borrado inmediato de temporales por segmento y fallback Lanczos).
- [x] `T3.2`: Implementar `src/pipeline.rs` y `src/cli.rs` uniendo las 5 etapas, ensamblaje final `concat` + audio y reporte de progreso estructurado (porcentaje por chunk y ETA).

- [x] `T3.3` (añadida a petición del usuario, 2026-12-27): Reanudar trabajos interrumpidos. Carpeta de trabajo persistente con manifiesto y segmentos verificados (`src/resume.rs`), opción `--restart` y controles en la GUI.

- [x] `T3.4` (añadida a petición del usuario, 2026-12-27): Conservar todas las pistas de audio (restauradas una a una) y los subtítulos (`src/tracks.rs`), con idioma, título y marcas. Formato MP4/MKV elegible en la ventana.
- [x] `T3.5` (añadida a petición del usuario, 2026-12-27): Incorporar los `.srt` sueltos junto al vídeo (`src/sidecar.rs`), con idioma y marcas según el nombre y conversión a UTF-8.
- [x] `T3.6` (añadida a petición del usuario, 2026-12-27): Incorporar también los `.ass` sueltos, con sus estilos en MKV.
- [x] `T3.7` (añadida a petición del usuario, 2026-12-27): Adjuntar en MKV las fuentes sueltas de la carpeta que usen los `.ass` sueltos (`src/fonts.rs`).
- [x] `T3.8` (añadida a petición del usuario, 2026-12-27): Buscar las fuentes de los `.ass` también en subcarpetas, con límites.
- [x] `T3.9` (añadida a petición del usuario, 2026-12-27): Buscar los `.srt` y `.ass` sueltos también en subcarpetas, sin tomar los de otros vídeos; incluye nombres como `Subs/2_English.srt`.
- [x] `T3.10` (añadida a petición del usuario, 2026-12-27): Incorporar también los `.ssa` y `.sub` sueltos (MicroDVD y VobSub).

### Fase 4 — Experiencia Windows (GUI + Portabilidad)
- [x] `T4.1`: Implementar `src/gui.rs` (bajo `#[cfg(feature = "gui")]`) con `eframe`/`egui`: zona arrastrar y soltar, selector de preset/escala/FPS/códec, progreso en vivo en hilo secundario sin congelar la ventana y botón cancelar.
- [ ] `T4.2`: Crear script `restaurar_nuclear.bat` (drag & drop rápido sin GUI) y `scripts/setup_bins.ps1` para verificar o guiar la descarga de `ffmpeg`, `realesrgan-ncnn-vulkan` y `rife-ncnn-vulkan` en `./bin/`.
- [x] `T4.3` (añadida a petición del usuario, 2026-12-28): Botón «Abrir archivo» en la ventana, con el selector nativo del sistema (`rfd`) y varios vídeos a la vez.
- [x] `T4.4` (añadida a petición del usuario, 2026-12-28): Instalador (NSIS) y zip portable para Windows x64, generados desde Linux con `scripts/empaquetar_windows.sh`.

### Fase 5 — Variante Android ARM64
- [x] `T5.1`: Validar compilación headless (`cargo check --no-default-features`), crear `scripts/build_android.sh` (compilación nativa en Termux y cruzada con `cargo-ndk` para `aarch64-linux-android`) y documentar rutas de ejecución en Android.
- [x] `T5.2` (añadida a petición del usuario, 2026-12-28): Codificación por hardware en Android con MediaCodec (H.264 y HEVC), con vuelta a la CPU si no funciona o no mantiene la calidad.
- [x] `T5.3` (añadida a petición del usuario, 2026-12-28): Paquete para Android ARM64 (Termux), generado con `scripts/empaquetar_android.sh` y publicado en Releases.

### Fase 6 — Validación Real End-to-End
- [x] `T6.1`: Crear test de integración y script que genere un video sintético degradado (240p con ruido y bloques fuertes vía FFmpeg), ejecute `vidrestore-rs` en modo `nuclear`, valide salida reproducible con audio y actualice `README.md`.

## Log de Sesiones / Bloqueos

<!-- Resumen de 3 líneas por sesión. -->

### 2026-12-27 — T0.1
- Crate creado con feature `gui` opcional; ambos gates pasan y el núcleo headless no arrastra dependencias gráficas.
- Resuelto: faltaban CA para cargo y un linker glibc (ver Entorno de Desarrollo).
- Aviso esperado: `cargo::unused_dependencies` en `tempfile` (hasta T3.1) y `eframe` (hasta T4.1).

### 2026-12-27 — T1.1
- `src/tools.rs`: `Toolbox::detect()` busca en `bin/` junto al ejecutable, `./bin` y `PATH`; admite `bin/<herramienta>/` para los paquetes ncnn con modelos.
- Gates, clippy y 8 tests pasan; también `cargo check --no-default-features --target x86_64-pc-windows-gnu`. Detección real de ffmpeg/ffprobe comprobada.
- Real-ESRGAN y RIFE no están instalados en este equipo: su detección solo está cubierta por tests.

### 2026-12-27 — T1.2
- `src/encoder.rs`: `detect(ffmpeg, codec)` elige el primero que completa una codificación mínima (NVENC, AMF, QSV, CPU), con límite de 15 s por prueba.
- Gates, clippy (Linux y Windows) y tests pasan; fallback a CPU comprobado con ffmpeg real. PENDIENTE: validar NVENC/AMF/QSV en un PC con Windows.
- Idea para T5.1 (fuera del plan): `h264_mediacodec` codifica en este teléfono. Tests con ffmpeg real: `cargo test -- --include-ignored`.

### 2026-12-27 — T2.1
- `src/filters.rs`: presets, `FrameRate`, `Upscale`, `output_size`, `pre_clean_chain` y `master_chain`; `Preset::ai_factor` decide el supersampling 4x a 2x.
- Gates, clippy y 26 tests pasan. En un clip sintético MPEG-2 de 320x240, la pre-limpieza sube SSIM de 0,826 a 0,854 / 0,874 / 0,887 (balanced / aggressive / nuclear); la salida es reproducible.
- Para T3.x: conservar el SAR en píxeles no cuadrados (DVD) al pasar por PNG; `bwdif` solo actúa si el video está marcado como entrelazado. Falta probar con video real.

### 2026-12-27 — T2.2
- `src/chunker.rs`: `-ss` directo pierde fotogramas en MPG/TS; se salta 10 s antes y se recorta con `fps=...:start_time`. Los segmentos coinciden fotograma a fotograma con el video continuo (MKV, MP4, MPG, TS).
- `src/audio.rs`: audio entero en dos pasadas (`measure` y `restore_chain`) a -16 LUFS. El AAC de ffmpeg 9.1 puede colgarse con su coder por defecto: usar siempre `encode_args` (`-aac_coder fast`).
- Para T3.x: con `-copyts` cada segmento empieza en su instante absoluto (normalizar con `setpts=PTS-STARTPTS` si se codifica); vigilar los procesos de ffmpeg que dejen de avanzar y cerrarlos con kill (el cuelgue ignora SIGTERM). Los tests con `--include-ignored` tardan unos 45 s.

### 2026-12-27 — T3.1
- `src/ai.rs`: `detect_super_resolution`/`detect_interpolator` prueban el motor de verdad (modelos, GPU, imágenes negras); `process_chunk` extrae, escala e interpola borrando cada etapa. `None` o `is_end()` indican que el video acabó antes de lo previsto (audio más largo).
- `tools::run_monitored`: cancelación y cierre de procesos sin avance. Gates y 68 tests pasan, con binarios de IA SIMULADOS.
- PENDIENTE en Windows: validar Real-ESRGAN y RIFE reales y medir velocidad; `realesrgan-x4plus` (aggressive/nuclear) puede tardar muchas horas o días por película.

### 2026-12-27 — T3.2
- `src/pipeline.rs` (`run`, `Options`, `Event`, cancelación con `AtomicBool`) y `src/cli.rs`. Segmentos en MP4 unidos sin recodificar; nunca sobrescribe; temporales junto a la salida.
- Gates y 91 tests pasan. Prueba real desde la CLI: MPG degradado de 16 s, 400 fotogramas exactos, audio y video sincronizados, Ctrl+C limpio (código 130).
- Límites: solo video y primera pista de audio (sin subtítulos); no se puede reanudar un trabajo interrumpido; opciones de calidad NVENC/AMF/QSV sin validar.

### 2026-12-27 — T4.2 (escrita, falta probar en Windows)
- `scripts/setup_bins.ps1` y `restaurar_nuclear.bat` revisados pero NO ejecutados: aquí no hay Windows ni PowerShell. La orden que usa el `.bat` sí está probada con la CLI.
- Documentar en README: una ruta con `&` y sin espacios no llega bien al `.bat`; si la política de ejecución bloquea el `.ps1`, usar `powershell -ExecutionPolicy Bypass -File scripts\setup_bins.ps1`.

### 2026-12-27 — T4.1
- `src/gui.rs`: cola de videos, opciones, progreso y cancelar; la restauración corre en un hilo aparte. Sin argumentos se abre la ventana; con argumentos, la CLI.
- Gates, clippy (Linux y Windows con GUI) y 97 tests pasan, incluido el dibujo sin ventana. PENDIENTE: abrirla en Windows (aspecto, arrastrar archivos, consola al hacer doble clic).
- Propuesta sin decidir por el usuario: reanudar trabajos interrumpidos. Sin botón "Abrir archivo" (necesitaría la dependencia `rfd`).

### 2026-12-27 — T5.1
- `scripts/build_android.sh` (nativa y cruzada) y `docs/android.md`. Binario Android real compilado con el clang de Termux y probado en el teléfono: restaura videos en el almacenamiento compartido (Lanczos, CPU).
- Corregido: sin `TMPDIR` el programa abortaba en Android (`tools::ensure_temp_dir`). Gates y 93 tests headless pasan.
- Sin probar: el modo `--native` dentro de Termux y la vía `cargo-ndk`. Propuesta sin decidir: encoder `h264_mediacodec`.

### 2026-12-27 — T6.1
- `tests/e2e.rs`, `scripts/prueba_e2e.sh` y `README.md`. Video sintético de 240p con `nuclear` (sin IA): SSIM de 0,81 a 0,92, 200 fotogramas, audio a -16 LUFS y salida idéntica byte a byte al repetir.
- Corregido `restaurar_nuclear.bat`: añade `bin\` al PATH, porque al arrastrar no se encontraban los binarios con el `.exe` en `target\release`.
- Validado en una copia limpia del último commit, porque `T3.3` modificaba `src/` a la vez.

### 2026-12-27 — T3.3
- `src/resume.rs`: carpeta `.vidrestore-<hash>` con manifiesto, bloqueo y segmentos verificados. `--restart` en la CLI; Reanudar y Descartar en la GUI.
- Probado matando el proceso con SIGKILL tras 2 de 6 segmentos: reanuda y el resultado es idéntico byte a byte al de una ejecución sin cortes. Gates, clippy (también Windows y Android) y 112 tests pasan.
- Si cambian los filtros o la codificación hay que subir `FORMAT_VERSION`. Sin probar: reanudar con IA real y en Windows.

### 2026-12-27 — T3.4
- `src/tracks.rs`, `audio_NN.m4a` por pista y selector «Formato» (`Options.container`). El contenedor no forma parte de la identidad del trabajo: se puede reanudar cambiando de MP4 a MKV.
- Gates, clippy y 126 tests pasan (con ffmpeg real). Comprobado a mano desde la CLI: capítulos, adjuntos, pista de subtítulos vacía, textos espaciados, TS con dos audios y PGS sintético.
- Sin probar: el selector en Windows y subtítulos de DVD/DVB reales. Un trabajo guardado con la versión anterior conserva los segmentos y rehace el audio.

### 2026-12-27 — T3.5
- `src/sidecar.rs`: `<vídeo>.srt` y `<vídeo>.<idioma|marca>.srt`; copia en UTF-8 (`subtitulo_NN.srt`) en la carpeta de trabajo. No forman parte de la identidad del trabajo: se pueden añadir antes de reanudar.
- Los `.srt` se leen con `-seek_timestamp 1` para que `ffmpeg` no reste el instante del primer texto. Gates, clippy (también Windows) y 133 tests pasan, con ffmpeg real.
- Límites: solo `.srt`; un sufijo no reconocido se ignora con aviso; lo que no es UTF-8 ni UTF-16 con BOM se lee como Windows-1252. Sin probar en Windows.

### 2026-12-27 — T3.6
- `sidecar::Format` (`Srt`, `Ass`): mismas reglas de nombre y codificación. En MKV se copian con sus estilos; en MP4 pasan a `mov_text` con aviso.
- Gates, clippy (también Windows) y 137 tests pasan, con ffmpeg real.
- Límites: las fuentes sueltas de la carpeta no se incorporan; `.ssa` y otros formatos se ignoran. Sin probar en Windows.

### 2026-12-27 — T3.7
- `src/fonts.rs`: solo en MKV y para `.ass` sueltos; adjunta las fuentes de la carpeta cuyo nombre interno coincida con `Fontname` o `\fn`. Si la unión falla, se repite sin fuentes y después sin subtítulos.
- Gates, clippy (también Windows) y 142 tests pasan, con ffmpeg real. Comprobado con fuentes reales (dos TTF y un TTC): adjuntos idénticos byte a byte.
- Límites: sin subcarpetas; máximo 50 MB por fuente; no se analizan los ASS incrustados. El aviso de fuentes que faltan puede nombrar alguna que el vídeo ya lleve dentro. Sin probar en Windows.

### 2026-12-27 — T3.8
- `fonts::find` recorre la carpeta del vídeo y hasta 3 niveles de subcarpetas, con un máximo de 20 000 entradas; no entra en carpetas ocultas ni en enlaces. De los archivos con el mismo nombre, gana el más cercano.
- Gates, clippy (también Windows) y 146 tests pasan, con ffmpeg real. Comprobado con fuentes reales en dos niveles de subcarpetas.
- Los `.srt` y `.ass` se siguen buscando solo en la carpeta del vídeo. Sin probar en Windows.

### 2026-12-27 — T3.9 y T3.10
- Subtítulos sueltos en subcarpetas (`src/folders.rs`, mismos límites que las fuentes). Los que no llevan el nombre del vídeo (`Subs/2_English.srt`) solo entran si una carpeta se llama como él o si está en una de subtítulos y no hay otro vídeo.
- `.ssa` se lee como ASS. `.sub`: MicroDVD (con `-subfps` del vídeo como reserva) o VobSub (con su `.idx`; una pista por idioma, solo MKV).
- Corregido: el bloqueo de la carpeta de trabajo fallaba si otro hilo lanzaba un proceso en ese instante (29 de 500 intentos en la prueba); ahora se reintenta durante 1 s.
- Gates, clippy (también Windows) y 166 tests pasan, con ffmpeg real. Sin probar: VobSub de un DVD real y Windows.

### 2026-12-28 — T4.3
- Botón «Abrir archivo» con `rfd` (opcional, solo en la feature `gui`). El diálogo se crea en el hilo de la ventana, con ella como padre, y se espera en otro hilo; al cerrar el programa no se le espera.
- Gates, clippy (también Windows) y 169 tests pasan. Sin probar: el diálogo real en Windows.

### 2026-12-28 — T4.4
- Instalador por usuario, sin administrador; descarga los componentes elegidos con `setup_bins.ps1`. No se redistribuyen FFmpeg, Real-ESRGAN ni RIFE, que tienen sus propias licencias.
- El desinstalador borra solo lo instalado o descargado, nunca la carpeta entera.
- Versión `0.1.0-beta.1`: contenido, recursos y dependencias del `.exe` comprobados desde Linux. Sin ejecutar en Windows (`T4.2`).

### 2026-12-28 — T5.2
- MediaCodec para H.264 y HEVC, tras NVENC, AMF y QSV. Opción `--no-hw` para usar la CPU.
- `-bitrate_mode cq` se ignora en H.264: se usa VBR (0,25 bits por píxel) con límites de QP. La prueba previa va a tamaño real y exige que esos límites se noten (≥ 1,25 veces los bytes) y que las cabeceras no cambien con el contenido.
- Con ruido extremo, MediaCodec termina con código 0 y sin fotogramas: se comparan los que entran (`-stats_enc_pre`) con los que salen y, si faltan, es un error, no el final del vídeo.
- No se reintenta con otra calidad: en HEVC, unir segmentos con cabeceras distintas corrompe la imagen.
- Gates, clippy (también Windows) y 175 tests pasan, con MediaCodec real en un SM8750. Sin probar en otros móviles.

### 2026-12-28 — T5.3
- `scripts/empaquetar_android.sh`: `.tar.gz` con el binario, `instalar.sh`, instrucciones y licencias. Versión `0.1.0-beta.2`.
- El paquete restaura en H.264 y HEVC (MediaCodec) y con `--no-hw`, ejecutado desde PRoot en el teléfono. 175 tests pasan. Sin probar: `instalar.sh` dentro de Termux (solo en una carpeta que lo simula).
