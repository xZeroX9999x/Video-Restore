# Guía de uso

[Volver al inicio](../README.md)

## Ventana

Ejecuta el programa sin argumentos, arrastra los vídeos o pulsa «Abrir archivo»,
elige las opciones y pulsa «Iniciar». Puedes elegir varios a la vez.

Por defecto, la salida es `<nombre>_restaurado.mp4`, junto a la entrada. Con el formato MKV es `<nombre>_restaurado.mkv`.

## Versión portable

Descárgala en [Releases](https://github.com/xZeroX9999x/Video-Restore/releases),
descomprímela y ejecuta una vez `descargar_componentes.bat`. Si compilas el
programa tú mismo, junta en una misma carpeta:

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
| `--no-hw` | Codifica con la CPU, sin aceleración por hardware | no |
| `--restart` | Descarta el trabajo guardado y empieza de cero | no |
| `-h`, `--help` | Muestra la ayuda | |
| `-V`, `--version` | Muestra la versión | |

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

## Codificación

El programa prueba NVENC, AMF, QSV y, en Android, MediaCodec, en ese orden, y usa
el primero que funcione. Si no hay ninguno, codifica con la CPU (`libx264` o
`libx265`). Con `--no-hw` usa siempre la CPU.

## Reanudar un trabajo interrumpido

Tras un corte, un fallo o una cancelación, repite la misma orden: el programa
comprueba los segmentos terminados y continúa por el siguiente. En la ventana,
usa «Reanudar» o vuelve a añadir el vídeo con las mismas opciones.

El trabajo se guarda en una carpeta `.vidrestore-…` junto a la salida (o en
`--work-dir`) si hay al menos un segmento terminado, y se borra al acabar bien.
Ocupa espacio hasta entonces; para eliminarla usa «Descartar» o bórrala a mano.

Si cambias el vídeo o las opciones, empieza un trabajo nuevo. El formato de
salida y los subtítulos sueltos son la excepción: puedes cambiarlos y reanudar.
Si cambia el codificador o el motor de IA disponible, el programa avisa y se
detiene en lugar de mezclar segmentos distintos.
