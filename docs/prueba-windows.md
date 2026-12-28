# Prueba en Windows

[Volver al inicio](../README.md)

Lista para comprobar la versión `0.1.0-beta.2` en un PC con Windows. Los pasos 1
a 4 son los imprescindibles.

Necesitas Windows de 64 bits, internet y dos vídeos **copiados**, no los
originales: uno de unos 10 segundos y otro de 2 minutos.

## 1. Instalar

1. Descarga `Video-Restore-0.1.0-beta.2-instalador-x64.exe` de
   [Releases](https://github.com/xZeroX9999x/Video-Restore/releases/tag/v0.1.0-beta.2).
2. Ábrelo. Si sale SmartScreen, pulsa «Más información» y «Ejecutar de todas
   formas».
3. Deja las opciones marcadas (RIFE viene desmarcado) y espera a las descargas.

- [ ] No pide permisos de administrador.
- [ ] FFmpeg y Real-ESRGAN se descargan sin errores.
- [ ] Aparecen los accesos en el menú Inicio y en el escritorio.

## 2. Ventana, sin IA

1. Abre Video-Restore, pulsa «Abrir archivo» y elige el clip corto.
2. Elige el preset `balanced`, desmarca «Usar IA» y pulsa «Iniciar».

- [ ] El selector sale por encima de la ventana y deja elegir varios vídeos.
- [ ] También se pueden añadir vídeos arrastrándolos.
- [ ] La ventana responde y el progreso avanza.
- [ ] `<nombre>_restaurado.mp4` se ve y se oye bien, sin colores raros.
- [ ] El resumen indica el codificador: `h264_nvenc`, `h264_amf`, `h264_qsv` o
      `libx264`. Anótalo.

## 3. Con IA

Repite con el mismo clip corto y «Usar IA» marcado. Puede tardar bastante.

- [ ] El resumen indica un modelo en `SR:` (por ejemplo,
      `realesr-animevideov3`), no `lanczos`.
- [ ] Termina y el resultado se ve bien.

## 4. Cancelar y reanudar

Usa el vídeo de 2 minutos, sin IA. Pulsa «Cancelar» cuando vaya por el segmento 2
o posterior y después «Reanudar» e «Iniciar».

- [ ] Continúa por donde iba y el vídeo final está completo.

## 5. Subtítulos y MKV

Pon un `.srt` junto al vídeo con el mismo nombre (`clip.mp4` y `clip.es.srt`),
elige «MKV» y restaura.

- [ ] El reproductor muestra los subtítulos en español.

## 6. Portable y `.bat`

1. Descomprime `Video-Restore-0.1.0-beta.2-portable-x64.zip` en otra carpeta y
   ejecuta `descargar_componentes.bat` (unos 600 MB, con RIFE).
2. Abre `vidrestore-rs.exe` y restaura el clip corto con «Usar IA» y «Duplicar
   FPS (RIFE)».
3. Arrastra el clip corto sobre `restaurar_nuclear.bat`.

- [ ] Las descargas terminan bien.
- [ ] El vídeo con RIFE tiene el doble de FPS.
- [ ] El `.bat` termina sin errores.

## 7. Desinstalar

Antes, deja un archivo de texto cualquiera en
`%LOCALAPPDATA%\Programs\Video-Restore`. Desinstala desde Configuración →
Aplicaciones.

- [ ] Desaparecen el programa y los accesos directos.
- [ ] El archivo de texto y los vídeos siguen ahí.

## Si algo falla

Abre una [incidencia](https://github.com/xZeroX9999x/Video-Restore/issues) con el
número del paso, una captura, la versión de Windows y la GPU. Si falla al
restaurar, abre `cmd` en la carpeta del programa y ejecuta esto con la ruta de tu
vídeo:

```bat
vidrestore-rs.exe "C:\ruta\clip.mp4" --preset balanced --no-ai 2> registro.txt
```

Adjunta `registro.txt`. Contiene la ruta del vídeo: quita antes lo que no quieras
publicar.

Si así falla, prueba también añadiendo `--no-hw`. Si entonces funciona, el
problema está en la codificación por GPU.
