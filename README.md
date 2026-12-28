<p align="center">
  <img src="docs/img/cabecera.jpg" alt="Video-Restore: limpia, reescala y restaura vídeos de mala calidad, con o sin IA" width="100%">
</p>

<p align="center">
  <img src="https://img.shields.io/badge/Rust-1.95%2B-d9683f?logo=rust&logoColor=white" alt="Rust 1.95 o posterior">
  <img src="https://img.shields.io/badge/Windows-ventana_y_consola-48365f" alt="Windows: ventana y consola">
  <img src="https://img.shields.io/badge/Android-Termux-48365f?logo=android&logoColor=white" alt="Android con Termux">
  <img src="https://img.shields.io/badge/FFmpeg-obligatorio-48365f?logo=ffmpeg&logoColor=white" alt="FFmpeg obligatorio">
  <img src="https://img.shields.io/badge/IA_en_GPU-Vulkan-48365f?logo=vulkan&logoColor=white" alt="IA en la GPU con Vulkan">
  <a href="LICENSE"><img src="https://img.shields.io/badge/Licencia-MIT-48365f" alt="Licencia MIT"></a>
</p>

<p align="center">
  <a href="#inicio-rápido-en-windows">Inicio rápido</a> ·
  <a href="#cómo-funciona">Cómo funciona</a> ·
  <a href="#presets">Presets</a> ·
  <a href="#documentación">Documentación</a> ·
  <a href="CONTRIBUTING.md">Contribuir</a>
</p>

Restaura vídeos con ruido, bloques de compresión, parpadeo o audio sucio. Usa
FFmpeg y, si tienes una GPU compatible, IA con Real-ESRGAN y RIFE. No recupera
detalle que se haya perdido: limpia, reescala y, con IA, reconstruye de forma
aproximada.

<p align="center">
  <img src="docs/img/comparacion.png" alt="El mismo fotograma antes, con ruido y bloques, y después de restaurarlo" width="100%">
  <br>
  <sub>Resultado real del preset <code>nuclear</code> sin IA, sobre una escena dibujada y degradada para la demostración (320x240 a 640x480).</sub>
</p>

## Qué hace

<table>
  <tr>
    <td width="33%" valign="top">
      <img src="docs/img/iconos/limpieza.svg" width="32" alt=""><br>
      <b>Limpieza de imagen</b><br>
      Quita ruido, bloques, parpadeo y bandas de color, y desentrelaza.
    </td>
    <td width="33%" valign="top">
      <img src="docs/img/iconos/ia.svg" width="32" alt=""><br>
      <b>IA opcional</b><br>
      Super-resolución y el doble de FPS en la GPU. Sin IA, escala con Lanczos.
    </td>
    <td width="33%" valign="top">
      <img src="docs/img/iconos/audio.svg" width="32" alt=""><br>
      <b>Audio restaurado</b><br>
      Reduce el ruido e iguala el volumen de todas las pistas.
    </td>
  </tr>
  <tr>
    <td valign="top">
      <img src="docs/img/iconos/subtitulos.svg" width="32" alt=""><br>
      <b>Subtítulos</b><br>
      Conserva los del vídeo e incorpora los archivos sueltos y sus fuentes.
    </td>
    <td valign="top">
      <img src="docs/img/iconos/reanudar.svg" width="32" alt=""><br>
      <b>Se puede reanudar</b><br>
      Tras un corte o una cancelación, continúa por donde iba.
    </td>
    <td valign="top">
      <img src="docs/img/iconos/original.svg" width="32" alt=""><br>
      <b>Original intacto</b><br>
      Nunca modifica la entrada ni sobrescribe un archivo existente.
    </td>
  </tr>
</table>

## <img src="docs/img/iconos/inicio.svg" width="26" align="top" alt=""> Inicio rápido en Windows

Descarga una de las dos versiones para Windows en
[Releases](https://github.com/xZeroX9999x/Video-Restore/releases):

| Versión | Cómo se usa |
| --- | --- |
| **Instalador** (`…-instalador-x64.exe`) | Ábrelo y sigue los pasos. No pide permisos de administrador y descarga los componentes que elijas. |
| **Portable** (`…-portable-x64.zip`) | Descomprímelo, ejecuta una vez `descargar_componentes.bat` y abre `vidrestore-rs.exe`. |

FFmpeg es obligatorio; Real-ESRGAN y RIFE son opcionales y necesitan una GPU
compatible con Vulkan. En la ventana, arrastra los vídeos o pulsa «Abrir
archivo», elige las opciones y pulsa «Iniciar».

> [!NOTE]
> Los archivos no están firmados y Windows puede avisar al abrirlos. Puedes
> comprobarlos con `SHA256SUMS.txt`, incluido en cada versión.

<details>
<summary><b>Compilar desde el código</b></summary>

Necesitas [Rust](https://rustup.rs) 1.95 o posterior con las herramientas de
compilación MSVC o GNU. En la carpeta del proyecto:

```powershell
powershell -ExecutionPolicy Bypass -File scripts\setup_bins.ps1 -Download
cargo build --release
cargo run --release
```

La primera orden descarga FFmpeg, Real-ESRGAN y RIFE en `bin\` (unos 600 MB). La
última abre la ventana.

</details>

Desde la línea de órdenes:

```powershell
.\vidrestore-rs.exe clip.avi --preset balanced --no-ai
```

> [!TIP]
> Prueba primero con un clip corto. Con IA, una película puede tardar días.

> [!IMPORTANT]
> El proyecto está en desarrollo. Todavía no se han probado en Windows el
> instalador, la ventana, los scripts, la IA real ni la codificación por GPU.

La [guía de uso](docs/uso.md) explica todas las opciones.

**En Android**, descarga el paquete `…-android-arm64.tar.gz` de
[Releases](https://github.com/xZeroX9999x/Video-Restore/releases) y sigue la
[guía de Android](docs/android.md). Funciona en Termux, sin ventana ni IA.

## <img src="docs/img/iconos/etapas.svg" width="26" align="top" alt=""> Cómo funciona

```mermaid
flowchart LR
    E([Vídeo]) --> A[Análisis]
    A --> S[Audio<br>pista a pista]
    A --> L[Limpieza<br>por segmentos]
    L --> R[Reescalado<br>IA o Lanczos]
    R --> F[Acabado<br>nitidez, color y grano]
    F --> C[Codificación<br>hardware o CPU]
    S --> U[Unión y<br>verificación]
    C --> U
    U --> O([MP4 o MKV])
```

El vídeo se procesa en segmentos de 30 segundos para no llenar el disco. Cada
segmento terminado se guarda, y por eso se puede reanudar. Al final se unen sin
recodificar y se comprueba el resultado.

## <img src="docs/img/iconos/presets.svg" width="26" align="top" alt=""> Presets

| Preset | Para qué sirve | Modelo de IA | Lentitud con IA |
| --- | --- | --- | --- |
| `balanced` | Defectos leves | `realesr-animevideov3` | Lento |
| `aggressive` (por defecto) | Mala calidad | `realesrgan-x4plus` | Mucho más lento |
| `nuclear` | Material muy degradado | `realesrgan-x4plus` | Mucho más lento |

Los presets fuertes pueden borrar textura o detalle fino. Con escala 2x,
`aggressive` y `nuclear` escalan a 4x y reducen después. Sin IA, los tres usan
Lanczos y la diferencia de tiempo es mucho menor.

## <img src="docs/img/iconos/medidas.svg" width="26" align="top" alt=""> Resultados medidos

Clips sintéticos de 320x240, sin IA. SSIM y PSNR miden el parecido con el
original sin degradar; más es mejor.

| Clip | Degradado | `balanced` | `nuclear` |
| --- | --- | --- | --- |
| `testsrc2` | 0,804 / 27,97 dB | 0,887 / 29,86 dB | **0,914 / 30,55 dB** |
| `mandelbrot` | 0,770 / 29,20 dB | 0,827 / 29,23 dB | **0,873 / 30,25 dB** |

Son patrones generados por ordenador: estas cifras no predicen el resultado en
películas reales.

## <img src="docs/img/iconos/limites.svg" width="26" align="top" alt=""> Límites conocidos

- Solo se desentrelaza si el vídeo está marcado como entrelazado.
- Los subtítulos ocultos (CEA-608) y el teletexto se pierden.
- Con varias pistas, el audio tarda proporcionalmente más.
- Al reanudar se repite el segmento que estaba a medias.
- `restaurar_nuclear.bat` no recibe bien una ruta que contiene `&` y no tiene
  espacios. En ese caso, usa la ventana.

## <img src="docs/img/iconos/documentacion.svg" width="26" align="top" alt=""> Documentación

| Guía | Contenido |
| --- | --- |
| [Uso](docs/uso.md) | Opciones, ejemplos, versión portable y reanudación |
| [Audio y subtítulos](docs/subtitulos.md) | Formatos, nombres de archivo, idiomas y fuentes |
| [Android](docs/android.md) | Instalación y uso en Termux, sin IA |
| [Prueba en Windows](docs/prueba-windows.md) | Lista de comprobación de la versión preliminar |
| [Contribuir](CONTRIBUTING.md) | Compilación, pruebas y estructura del código |

## Licencia

Este proyecto se distribuye con la [licencia MIT](LICENSE). FFmpeg, Real-ESRGAN y
RIFE son programas de terceros con sus propias licencias y no se incluyen aquí.
