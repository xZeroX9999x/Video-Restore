# AGENTS.md — Reglas obligatorias de `vidrestore-rs`

## Objetivo del producto

Programa en **Rust** para Windows (con variante CLI headless compilable para Android ARM64) que restaura videos y películas de pésima calidad aplicando técnicas agresivas pero útiles:

1. **Pre-limpieza agresiva vía FFmpeg:** `bwdif` (desentrelazado), `deflicker`, `deblock` fuerte, doble denoise espacial/temporal `atadenoise` + `hqdn3d`, `gradfun` (debanding) y fijado CFR.
2. **Procesamiento por segmentos:** chunks de 30 s con limpieza inmediata de temporales, para restaurar películas de 2+ horas sin llenar el disco.
3. **Super-resolución IA vía GPU Vulkan:** `realesrgan-ncnn-vulkan`, 2x/4x con supersampling 4x a 2x y fallback automático a `lanczos` si no existe el binario.
4. **Interpolación IA opcional de FPS:** `rife-ncnn-vulkan` (2x FPS).
5. **Masterización post-IA anti-plástico:** `cas` (AMD FidelityFX), corrección `eq` e inyección de grano orgánico fino con `noise`.
6. **Restauración de audio:** `highpass`, `afftdn`, `acompressor` y `loudnorm` a -16 LUFS.
7. **Codificación acelerada por GPU autodetectada:** `nvenc`, `amf`, `qsv`, con fallback CPU (`libx264`/`libx265`).
8. **Feature flags en Cargo:** `gui` (interfaz nativa `eframe`/`egui` con drag & drop para Windows) separada del núcleo `core`, sin dependencias gráficas, para compilar limpio en Android (`--no-default-features`).

## Protocolo de Optimización de Tokens (OBLIGATORIO)

1. **Cero Redundancia:** prohibido imprimir archivos completos en el chat. Usa referencias `ruta/archivo.rs:L10-L45`.
2. **Memoria en Disco:** todo progreso, decisiones y bloqueos viven en `STATE.md`, nunca solo en el historial del chat.
3. **Delegación Estricta:**
   - Leer/explorar -> `explorer` (Haiku).
   - Programar -> `implementer` (Sonnet).
   - Planificar/validar -> `orchestrator` (Opus).
4. **Iteraciones Atómicas:** resuelve SOLO UNA tarea (`[ ]` -> `[x]`) por ciclo (máximo 5-10 iteraciones internas). Haz `git commit` al terminar cada tarea y detente sugiriendo `/clear`.

## Gates de Verificación

Ninguna tarea se marca `[x]` sin pasar:

- `cargo check --no-default-features`
- `cargo check`
- `cargo test` (cuando existan pruebas)
