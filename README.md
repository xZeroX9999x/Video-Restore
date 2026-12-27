# vidrestore-rs

Restaura vídeos de mala calidad (ruido, bloques de compresión, parpadeo, audio
sucio) usando FFmpeg y, opcionalmente, IA en la GPU con Real-ESRGAN y RIFE.
Está pensado para Windows, con ventana y línea de órdenes; en Android solo hay
línea de órdenes. No recupera detalle que se haya perdido: limpia, reescala y,
con IA, reconstruye de forma aproximada.

El original no se modifica y nunca se sobrescribe un archivo existente. Por
defecto la salida es `<nombre>_restaurado.mp4`, junto a la entrada.

## Etapas

1. **Análisis** de la entrada y detección de motores y encoder.
2. **Audio** (todas las pistas, una a una): filtro paso alto, reducción de ruido, compresión y normalización a
   -16 LUFS.
3. **Vídeo, por segmentos** de 30 s para no llenar el disco:
   - limpieza previa: desentrelazado, deblock, deflicker, reducción de ruido,
     debanding y FPS constantes;
   - IA opcional: super-resolución (Real-ESRGAN) e interpolación (RIFE);
     sin Real-ESRGAN se escala con Lanczos;
   - acabado: escalado, nitidez, color y grano fino;
   - codificación con NVENC, AMF o QSV si funcionan, o con `libx264`/`libx265`.
4. **Unión** de los segmentos, el audio y los subtítulos, y verificación del
   resultado.

## Inicio rápido en Windows

Requisitos:

- Rust 1.95 o posterior ([rustup](https://rustup.rs)) con herramientas de
  compilación MSVC o GNU.
- Para la IA, una GPU compatible con Vulkan.

En la carpeta del proyecto:

```powershell
powershell -ExecutionPolicy Bypass -File scripts\setup_bins.ps1 -Download
cargo build --release
cargo run --release
```

El primer comando descarga `ffmpeg`, Real-ESRGAN y RIFE en `bin\` (unos
600 MB). Sin argumentos se abre la ventana: arrastra los vídeos, elige las
opciones y pulsa «Iniciar».

### Versión portable

Junta en una misma carpeta:

```text
vidrestore-rs.exe        (de target\release\)
bin\                     (la que creó setup_bins.ps1)
restaurar_nuclear.bat
```

El programa busca los binarios en `bin\` junto al ejecutable, en `.\bin` de la
carpeta actual y en el `PATH`. Por eso conviene usar esta disposición en lugar
de abrir directamente `target\release\vidrestore-rs.exe`.

Arrastra uno o varios vídeos sobre `restaurar_nuclear.bat` para restaurarlos con
el preset `nuclear` sin abrir la ventana. Si la IA está disponible la usa, y
puede tardar muchísimo.

## Línea de órdenes

```text
vidrestore-rs [OPCIONES] ENTRADA...
```

| Opción | Significado | Por defecto |
| --- | --- | --- |
| `-o`, `--output SALIDA` | Archivo `.mp4` o `.mkv` (solo con una entrada) | `<nombre>_restaurado.mp4` |
| `-p`, `--preset PRESET` | `balanced`, `aggressive` o `nuclear` | `aggressive` |
| `--scale N` | Escala de salida: `2` o `4` | `2` |
| `--fps2x` | Duplica los FPS con RIFE | no |
| `--codec CODEC` | `h264` o `hevc` | `h264` |
| `--chunk-seconds N` | Duración de los segmentos, de 5 a 600 | `30` |
| `--work-dir DIR` | Carpeta de temporales | la de la salida |
| `--no-ai` | No usa los motores de IA | no |
| `--restart` | Descarta el trabajo guardado y empieza de cero | no |
| `-h`, `--help` | Muestra la ayuda | |
| `-V`, `--version` | Muestra la versión | |

Ejemplos:

```powershell
# Prueba rápida, sin IA
.\vidrestore-rs.exe clip.avi --preset balanced --no-ai

# Máxima limpieza, HEVC y salida en MKV
.\vidrestore-rs.exe pelicula.mpg -p nuclear --codec hevc -o limpia.mkv

# Varios vídeos, con los temporales en otro disco
.\vidrestore-rs.exe uno.avi dos.avi --work-dir D:\temporales
```

El progreso se escribe en la salida de error y la ruta de cada resultado en la
salida estándar. Ctrl+C cancela (código de salida 130).

### Reanudar un trabajo interrumpido

Tras un corte, un fallo o una cancelación, repite la misma orden: el programa
comprueba los segmentos terminados y continúa por el siguiente. En la ventana,
usa «Reanudar» o vuelve a añadir el vídeo con las mismas opciones.

El trabajo se guarda en una carpeta `.vidrestore-…` junto a la salida (o en
`--work-dir`) si hay al menos un segmento terminado, y se borra al acabar bien.
Ocupa espacio hasta entonces; para eliminarla usa «Descartar» o bórrala a mano.
Si cambias el vídeo o las opciones, empieza un trabajo nuevo. Si cambia el
codificador o el motor de IA disponible, el programa avisa y se detiene en lugar
de mezclar segmentos distintos.

## Pistas de audio y subtítulos

Se conservan todas las pistas de audio, restauradas, y los subtítulos incluidos
en el vídeo, con su idioma, título y marcas (predeterminada, forzados...). Los
subtítulos dependen del formato de salida:

| Subtítulos | MP4 | MKV |
| --- | --- | --- |
| SRT, WebVTT, texto de MP4 | Sí | Sí |
| ASS/SSA | Sin estilos | Sí, con sus fuentes |
| De imagen: PGS, DVD, DVB | No | Sí |

El programa avisa de lo que se pierde. Para salida MKV, elige el formato en la
ventana o usa `-o nombre.mkv`. Si una pista de audio adicional o los subtítulos
no se pueden procesar, se omiten con un aviso.

### Subtítulos `.srt` y `.ass` sueltos

También se incorporan los `.srt` y `.ass` que estén en la misma carpeta y se llamen como
el vídeo. Para `peli.avi`:

| Archivo | Resultado |
| --- | --- |
| `peli.srt` | Sin idioma indicado |
| `peli.es.srt`, `peli.spa.srt`, `peli.español.srt` | Español |
| `peli.pt-BR.srt` | Portugués, con título «pt-BR» |
| `peli.es.forced.srt` | Español, forzados |
| `peli.en.sdh.srt` | Inglés, para sordos |

Con `.ass` los nombres son iguales; sus estilos solo se conservan en MKV. En ese
formato se adjuntan también las fuentes `.ttf`, `.otf` y `.ttc` que use algún
`.ass` suelto, si están en la carpeta del vídeo o en sus subcarpetas (hasta tres
niveles). Se reconocen por su nombre interno, no por
el del archivo, y se avisa de las que falten.

Con otro sufijo (`peli.parte2.srt`) no se incluye, porque puede ser de otro
vídeo. Se admiten UTF-8, UTF-16 con BOM y Windows-1252; los originales no se
modifican. Se pueden añadir antes de reanudar un trabajo interrumpido.

## Presets

| Preset | Qué hace | Modelo de IA | Lentitud con IA |
| --- | --- | --- | --- |
| `balanced` | Limpieza moderada, para defectos leves | `realesr-animevideov3` | Lento |
| `aggressive` | Limpieza fuerte, para mala calidad | `realesrgan-x4plus` | Mucho más lento |
| `nuclear` | Limpieza máxima, para material muy degradado | `realesrgan-x4plus` | Mucho más lento |

Con escala 2x, `aggressive` y `nuclear` escalan a 4x y reducen después. Sin IA
los tres usan Lanczos y la diferencia de tiempo es mucho menor.

**Prueba antes con un clip corto.** Los presets fuertes pueden borrar textura o
detalle fino, y con IA una película puede tardar días.

## Android

Versión de línea de órdenes para Termux, sin IA: ver
[docs/android.md](docs/android.md).

## Desarrollo

Antes de dar un cambio por bueno:

```sh
cargo check --no-default-features
cargo check
cargo test
```

Las pruebas con `ffmpeg` real están marcadas como ignoradas:

```sh
cargo test -- --include-ignored
```

Demostración de extremo a extremo (bash; en Windows, por ejemplo con Git Bash).
Genera un vídeo degradado, lo restaura y deja una imagen comparativa en
`prueba_e2e/`, que no debe existir de antes:

```sh
bash scripts/prueba_e2e.sh
```

Si el proyecto está en un almacenamiento `noexec` (como `/storage` en Android),
cargo no puede ejecutar ahí sus build scripts:

```sh
export CARGO_TARGET_DIR="$HOME/.cache/vidrestore-target"
```

## Resultados medidos

Clips **sintéticos** de 320x240, escalado Lanczos, sin IA (SSIM / PSNR; más es
mejor):

| Clip | Degradado | `balanced` | `nuclear` |
| --- | --- | --- | --- |
| `testsrc2` | 0,804 / 27,97 dB | 0,887 / 29,86 dB | 0,914 / 30,55 dB |
| `mandelbrot` | 0,770 / 29,20 dB | 0,827 / 29,23 dB | 0,873 / 30,25 dB |

Son patrones generados por ordenador: estas cifras no predicen el resultado en
películas reales.

## Límites y problemas conocidos

- De los subtítulos sueltos solo se incorporan los `.srt` y `.ass`. Los
  subtítulos ocultos (CEA-608) y el teletexto se pierden.
- Con varias pistas, el audio tarda proporcionalmente más.
- Al reanudar se repite el segmento que estaba a medias.
- Solo se desentrelaza si el vídeo está marcado como entrelazado.
- Con IA una película puede tardar muchas horas o días.
- `restaurar_nuclear.bat` no recibe bien una ruta que contiene `&` y no tiene
  espacios. En ese caso usa la ventana.
- La ventana no tiene botón para abrir archivos: hay que arrastrarlos.
- Todavía sin probar en Windows: la IA real, NVENC/AMF/QSV, la ventana y los
  scripts.

## Licencias

FFmpeg, Real-ESRGAN y RIFE son programas de terceros con sus propias licencias;
no se incluyen en este proyecto. Este proyecto todavía no tiene una licencia
definida.
