# Audio y subtítulos

[Volver al inicio](../README.md)

## Pistas del vídeo

Se conservan todas las pistas de audio, restauradas, y los subtítulos incluidos
en el vídeo, con su idioma, título y marcas (predeterminada, forzados...). Si una
pista de audio adicional o los subtítulos no se pueden procesar, se omiten con un
aviso.

## Qué admite cada formato

| Subtítulos | MP4 | MKV |
| --- | --- | --- |
| SRT, WebVTT, texto de MP4 | Sí | Sí |
| ASS y SSA | Solo el texto | Sí, con estilos y fuentes |
| MicroDVD (`.sub` de texto) | Sí | Sí, como SRT |
| De imagen: PGS, DVD (VobSub), DVB | No | Sí |

El programa avisa de lo que se pierde. Para salida MKV, elige el formato en la
ventana o usa `-o nombre.mkv`.

## Archivos sueltos

Se incorporan los `.srt`, `.ass`, `.ssa` y `.sub` que se llamen como el vídeo,
estén en su carpeta o en sus subcarpetas (hasta tres niveles). Para `peli.avi`:

| Archivo | Resultado |
| --- | --- |
| `peli.srt` | Sin idioma indicado |
| `peli.es.srt`, `peli.spa.srt`, `peli.español.srt` | Español |
| `peli.pt-BR.srt` | Portugués, con título «pt-BR» |
| `peli.es.forced.ass` | Español, forzados |
| `Subs/peli.en.sdh.srt` | Inglés, para sordos |

Con otro sufijo (`peli.parte2.srt`) no se incluye, porque puede ser de otro
vídeo. Si en una subcarpeta hay otro vídeo con el mismo nombre, sus subtítulos
tampoco se toman.

### Archivos sin el nombre del vídeo

Los que se llaman, por ejemplo, `2_English.srt` se incluyen si la carpeta deja
claro de qué vídeo son:

- alguna carpeta de su ruta se llama como el vídeo (`Subs/peli/2_English.srt`);
- o están en una carpeta de subtítulos (`Subs`, `Subtitles`, `Subtítulos`...) y
  no hay otro vídeo junto al original.

### Archivos `.sub`

- **MicroDVD:** mide el tiempo en fotogramas. Se usan los FPS que indique el
  archivo o, si no los trae, los del vídeo.
- **VobSub:** necesita su `.idx`, con el mismo nombre y en la misma carpeta. Si
  tiene varios idiomas, cada uno es una pista.

### Codificación del texto

Se admiten UTF-8, UTF-16 con BOM y Windows-1252. Convierte antes a UTF-8 los
archivos con otra codificación antigua, como cirílico o griego. Los originales no
se modifican. Puedes añadir subtítulos antes de reanudar un trabajo interrumpido.

## Fuentes

En MKV se adjuntan las fuentes `.ttf`, `.otf` y `.ttc` que use algún `.ass` o
`.ssa` suelto, si están en la carpeta del vídeo o en sus subcarpetas (hasta tres
niveles). Se reconocen por su nombre interno, no por el del archivo, y se avisa
de las que falten. No se adjuntan las de más de 50 MB.
