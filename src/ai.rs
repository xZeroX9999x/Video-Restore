//! Super-resolución e interpolación por IA de cada segmento.
//!
//! Los binarios ncnn trabajan sobre carpetas de imágenes: cada segmento se
//! extrae a PNG, se procesa y se borran las imágenes intermedias en cuanto
//! dejan de hacer falta. Antes de usarlos se prueban de verdad, porque pueden
//! faltar modelos o GPU, y en algunos equipos generan imágenes negras.
//!
//! Ambos devuelven éxito aunque fallen imágenes sueltas, así que las salidas
//! siempre se cuentan.

use std::ffi::{OsStr, OsString};
use std::fs;
use std::path::{self, Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::Context;
use tempfile::TempDir;

use crate::chunker::Chunk;
use crate::filters::{FrameRate, Preset, Upscale, pre_clean_chain};
use crate::tools::{self, Cancelled, Tool, Toolbox};

/// Carpeta de modelos de Real-ESRGAN, relativa a su binario.
const SR_MODELS: &str = "models";

/// Modelo de RIFE; es también su carpeta, relativa al binario.
const RIFE_MODEL: &str = "rife-v4.6";

/// Tiempo sin imágenes nuevas tras el que se da por colgado a `ffmpeg`.
const FFMPEG_STALL: Duration = Duration::from_secs(120);

/// Tiempo sin imágenes nuevas tras el que se da por colgado un motor de IA.
const ENGINE_STALL: Duration = Duration::from_secs(300);

/// Igual que [`ENGINE_STALL`], para la prueba de detección.
const PROBE_STALL: Duration = Duration::from_secs(60);

/// Número de imágenes de la prueba de detección.
const PROBE_IMAGES: u64 = 2;

/// Diferencia máxima de luma media entre la entrada y la salida de la prueba.
const PROBE_LUMA_TOLERANCE: u8 = 40;

/// Modelo de Real-ESRGAN.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SrModel {
    /// Para imagen real; lento y solo 4x.
    Film,
    /// Rápido; 2x y 4x.
    Fast,
}

impl SrModel {
    /// Nombre del modelo para `-n`.
    pub fn name(self) -> &'static str {
        match self {
            SrModel::Film => "realesrgan-x4plus",
            SrModel::Fast => "realesr-animevideov3",
        }
    }

    /// Modelo adecuado para `preset` trabajando al factor `factor`.
    pub fn for_factor(preset: Preset, factor: u32) -> Self {
        if factor == 2 || preset == Preset::Balanced {
            SrModel::Fast
        } else {
            SrModel::Film
        }
    }

    /// Archivos del modelo que carga el binario, relativos a su carpeta.
    fn files(self, factor: u32) -> [PathBuf; 2] {
        let stem = match self {
            SrModel::Film => self.name().to_string(),
            SrModel::Fast => format!("{}-x{factor}", self.name()),
        };
        ["param", "bin"].map(|ext| Path::new(SR_MODELS).join(format!("{stem}.{ext}")))
    }
}

/// Real-ESRGAN configurado con un modelo y un factor.
#[derive(Debug, Clone)]
pub struct SuperResolution {
    binary: PathBuf,
    model: SrModel,
    factor: u32,
}

impl SuperResolution {
    /// Comprueba la combinación de modelo y factor y que el modelo exista.
    ///
    /// # Errores
    ///
    /// Falla si el factor no es 2 ni 4, si el modelo no lo admite o si faltan
    /// sus archivos junto al binario.
    pub fn new(binary: &Path, model: SrModel, factor: u32) -> anyhow::Result<Self> {
        if !matches!(factor, 2 | 4) {
            anyhow::bail!("factor de super-resolución no admitido: {factor} (debe ser 2 o 4)");
        }
        if model == SrModel::Film && factor != 4 {
            anyhow::bail!("el modelo {} solo admite el factor 4", model.name());
        }
        let binary = absolute(binary)?;
        require_files(&binary, &model.files(factor))?;

        Ok(Self {
            binary,
            model,
            factor,
        })
    }

    /// Ruta absoluta del binario.
    pub fn binary(&self) -> &Path {
        &self.binary
    }

    /// Modelo elegido.
    pub fn model(&self) -> SrModel {
        self.model
    }

    /// Factor de escalado.
    pub fn factor(&self) -> u32 {
        self.factor
    }

    /// Invocación que escala las imágenes de `input` en `output`.
    fn command(&self, input: &Path, output: &Path) -> anyhow::Result<Command> {
        let mut command = engine_command(&self.binary, input, output)?;
        command
            .args(["-n", self.model.name()])
            .args(["-s", &self.factor.to_string()])
            .args(["-m", SR_MODELS])
            .args(["-f", "jpg"]);
        Ok(command)
    }
}

/// RIFE con el modelo `rife-v4.6`.
#[derive(Debug, Clone)]
pub struct Interpolator {
    binary: PathBuf,
}

impl Interpolator {
    /// Comprueba que el modelo exista junto al binario.
    ///
    /// # Errores
    ///
    /// Falla si faltan los archivos del modelo.
    pub fn new(binary: &Path) -> anyhow::Result<Self> {
        let binary = absolute(binary)?;
        let files = ["flownet.param", "flownet.bin"].map(|name| Path::new(RIFE_MODEL).join(name));
        require_files(&binary, &files)?;

        Ok(Self { binary })
    }

    /// Ruta absoluta del binario.
    pub fn binary(&self) -> &Path {
        &self.binary
    }

    /// Invocación que genera `total` imágenes en `output` a partir de `input`.
    fn command(&self, input: &Path, output: &Path, total: u64) -> anyhow::Result<Command> {
        let mut command = engine_command(&self.binary, input, output)?;
        command
            .args(["-m", RIFE_MODEL])
            .args(["-n", &total.to_string()])
            .args(["-f", "%08d.jpg"]);
        Ok(command)
    }
}

/// Parte común de las invocaciones de los binarios ncnn.
///
/// Guardan la ruta del modelo en un búfer pequeño sin comprobarlo y la
/// resuelven respecto al directorio actual: se ejecutan en su carpeta, con el
/// modelo relativo y las carpetas de imágenes absolutas.
fn engine_command(binary: &Path, input: &Path, output: &Path) -> anyhow::Result<Command> {
    let mut command = tools::command(binary);
    if let Some(dir) = binary.parent() {
        command.current_dir(dir);
    }
    command
        .arg("-i")
        .arg(absolute(input)?)
        .arg("-o")
        .arg(absolute(output)?);
    Ok(command)
}

/// Versión absoluta de `path`.
fn absolute(path: &Path) -> anyhow::Result<PathBuf> {
    path::absolute(path).with_context(|| format!("ruta no válida: {}", path.display()))
}

/// Falla, nombrándolos, si faltan archivos junto a `binary`.
fn require_files(binary: &Path, files: &[PathBuf]) -> anyhow::Result<()> {
    let dir = binary.parent().unwrap_or(Path::new("."));
    let missing: Vec<String> = files
        .iter()
        .map(|file| dir.join(file))
        .filter(|file| !file.is_file())
        .map(|file| file.display().to_string())
        .collect();

    if !missing.is_empty() {
        anyhow::bail!("faltan archivos del modelo: {}", missing.join(", "));
    }
    Ok(())
}

/// Resultado de la detección de un motor de IA.
#[derive(Debug)]
pub enum Engine<T> {
    /// Probado y listo para usar.
    Ready(T),
    /// No se puede usar; contiene el motivo.
    Unavailable(String),
}

/// Prepara y prueba Real-ESRGAN para la escala de salida dada.
///
/// Si no está disponible, el llamante debe recurrir a `lanczos`.
pub fn detect_super_resolution(
    toolbox: &Toolbox,
    preset: Preset,
    output: Upscale,
) -> Engine<SuperResolution> {
    let factor = preset.ai_factor(output);
    let model = SrModel::for_factor(preset, factor);

    detect(
        Tool::RealEsrgan,
        toolbox.realesrgan.as_deref(),
        |binary| SuperResolution::new(binary, model, factor),
        |engine| {
            probe_engine(&toolbox.ffmpeg, PROBE_IMAGES, |input, output| {
                engine.command(input, output)
            })
        },
    )
}

/// Prepara y prueba RIFE.
///
/// Si no está disponible, el llamante debe conservar los FPS originales.
pub fn detect_interpolator(toolbox: &Toolbox) -> Engine<Interpolator> {
    detect(
        Tool::Rife,
        toolbox.rife.as_deref(),
        Interpolator::new,
        |engine| {
            probe_engine(&toolbox.ffmpeg, PROBE_IMAGES * 2, |input, output| {
                engine.command(input, output, PROBE_IMAGES * 2)
            })
        },
    )
}

/// Convierte la ausencia del binario o cualquier fallo en un motivo.
fn detect<T>(
    tool: Tool,
    binary: Option<&Path>,
    build: impl FnOnce(&Path) -> anyhow::Result<T>,
    probe: impl FnOnce(&T) -> anyhow::Result<()>,
) -> Engine<T> {
    let name = tool.name();
    let Some(binary) = binary else {
        return Engine::Unavailable(format!("no se encontró {name}"));
    };

    match build(binary) {
        Err(error) => Engine::Unavailable(format!("{name} no se puede usar: {error:#}")),
        Ok(engine) => match probe(&engine) {
            Ok(()) => Engine::Ready(engine),
            Err(error) => Engine::Unavailable(format!("falló la prueba de {name}: {error:#}")),
        },
    }
}

/// Ejecuta un motor con dos imágenes y comprueba sus `outputs` salidas.
fn probe_engine(
    ffmpeg: &Path,
    outputs: u64,
    engine: impl FnOnce(&Path, &Path) -> anyhow::Result<Command>,
) -> anyhow::Result<()> {
    let tmp = tempfile::tempdir().context("no se pudo crear un directorio temporal")?;
    let input = tmp.path().join("entrada");
    let output = tmp.path().join("salida");
    for dir in [&input, &output] {
        create_dir(dir)?;
    }
    let cancel = AtomicBool::new(false);

    // Con rutas relativas no hay que escapar los '%' del directorio temporal.
    let mut generate = tools::command(ffmpeg);
    generate
        .current_dir(tmp.path())
        .args(["-hide_banner", "-nostdin", "-v", "error"])
        .args(["-f", "lavfi", "-i", "testsrc2=s=64x64:r=2"])
        .args(["-frames:v", &PROBE_IMAGES.to_string()])
        .args(["-pix_fmt", "rgb24", "entrada/%08d.png"]);
    tools::run_monitored(generate, &cancel, FFMPEG_STALL, &mut || {
        count_images(&input, "png")
    })?;

    tools::run_monitored(engine(&input, &output)?, &cancel, PROBE_STALL, &mut || {
        count_images(&output, "jpg")
    })?;
    verify_outputs(&output, "jpg", outputs)?;

    for index in 0..outputs {
        // La salida `index` corresponde a esta entrada, con y sin interpolación.
        let source = index * PROBE_IMAGES / outputs + 1;
        let expected = mean_luma(ffmpeg, &input.join(frame_name(source, "png")))?;
        let actual = mean_luma(ffmpeg, &output.join(frame_name(index + 1, "jpg")))?;
        if expected.abs_diff(actual) > PROBE_LUMA_TOLERANCE {
            anyhow::bail!(
                "genera imágenes erróneas (negras o alteradas): luma media {actual}, \
                 se esperaba cerca de {expected}"
            );
        }
    }
    Ok(())
}

/// Luma media de una imagen.
fn mean_luma(ffmpeg: &Path, image: &Path) -> anyhow::Result<u8> {
    let (Some(dir), Some(name)) = (image.parent(), image.file_name()) else {
        anyhow::bail!("ruta de imagen no válida: {}", image.display());
    };
    let output = tools::command(ffmpeg)
        .current_dir(dir)
        .args(["-hide_banner", "-nostdin", "-v", "error", "-i"])
        .arg(name)
        .args(["-vf", "scale=1:1:flags=area,format=gray"])
        .args(["-frames:v", "1", "-f", "rawvideo", "-"])
        .output()
        .with_context(|| format!("no se pudo ejecutar {}", ffmpeg.display()))?;

    match output.stdout.first() {
        Some(&luma) if output.status.success() => Ok(luma),
        _ => anyhow::bail!(
            "no se pudo leer la imagen {}: {}",
            image.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        ),
    }
}

/// Nombre de la imagen número `index` (desde 1) de una secuencia.
fn frame_name(index: u64, extension: &str) -> String {
    format!("{index:08}.{extension}")
}

/// Número de imágenes con `extension` en `dir`; cero si no se puede leer.
fn count_images(dir: &Path, extension: &str) -> u64 {
    fs::read_dir(dir).map_or(0, |entries| {
        entries
            .flatten()
            .filter(|entry| entry.path().extension() == Some(OsStr::new(extension)))
            .count() as u64
    })
}

/// Falla si falta alguna de las imágenes `1..=expected` en `dir`.
fn verify_outputs(dir: &Path, extension: &str, expected: u64) -> anyhow::Result<()> {
    let missing = (1..=expected)
        .filter(|&index| !dir.join(frame_name(index, extension)).is_file())
        .count();

    if missing > 0 {
        anyhow::bail!("faltan {missing} de {expected} imágenes de salida");
    }
    Ok(())
}

fn create_dir(dir: &Path) -> anyhow::Result<()> {
    fs::create_dir(dir).with_context(|| format!("no se pudo crear {}", dir.display()))
}

fn remove_dir(dir: &Path) -> anyhow::Result<()> {
    fs::remove_dir_all(dir).with_context(|| format!("no se pudo borrar {}", dir.display()))
}

/// Duplica los '%' para que `ffmpeg` no los tome como parte del patrón.
#[cfg(unix)]
fn escape_percent(path: &OsStr) -> OsString {
    use std::os::unix::ffi::{OsStrExt, OsStringExt};

    let mut escaped = Vec::new();
    for &byte in path.as_bytes() {
        escaped.push(byte);
        if byte == b'%' {
            escaped.push(byte);
        }
    }
    OsString::from_vec(escaped)
}

/// Duplica los '%' para que `ffmpeg` no los tome como parte del patrón.
#[cfg(windows)]
fn escape_percent(path: &OsStr) -> OsString {
    use std::os::windows::ffi::{OsStrExt, OsStringExt};

    let mut escaped = Vec::new();
    for unit in path.encode_wide() {
        escaped.push(unit);
        if unit == u16::from(b'%') {
            escaped.push(unit);
        }
    }
    OsString::from_wide(&escaped)
}

/// Patrón `%08d` de la secuencia de imágenes de `dir`.
fn sequence_pattern(dir: &Path, extension: &str) -> OsString {
    PathBuf::from(escape_percent(dir.as_os_str()))
        .join(format!("%08d.{extension}"))
        .into_os_string()
}

/// Secuencia de imágenes numeradas desde 1.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frames {
    dir: PathBuf,
    extension: &'static str,
    count: u64,
    fps: FrameRate,
}

impl Frames {
    /// Carpeta de las imágenes.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Extensión de las imágenes, sin punto.
    pub fn extension(&self) -> &'static str {
        self.extension
    }

    /// Número de imágenes.
    pub fn count(&self) -> u64 {
        self.count
    }

    /// Frecuencia a la que deben reproducirse.
    pub fn fps(&self) -> FrameRate {
        self.fps
    }

    /// Argumentos de entrada de `ffmpeg` para leer la secuencia.
    pub fn input_args(&self) -> Vec<OsString> {
        vec![
            "-framerate".into(),
            self.fps.to_string().into(),
            "-start_number".into(),
            "1".into(),
            "-i".into(),
            sequence_pattern(&self.dir, self.extension),
        ]
    }
}

/// Fotogramas procesados de un segmento; se borran al soltarlo.
#[derive(Debug)]
pub struct ChunkFrames {
    frames: Frames,
    end: bool,
    _dir: TempDir,
}

impl ChunkFrames {
    /// Secuencia de imágenes resultante.
    pub fn frames(&self) -> &Frames {
        &self.frames
    }

    /// Indica que no se deben procesar más segmentos: es el último planificado
    /// o el vídeo se acabó antes de dar todos los fotogramas pedidos.
    pub fn is_end(&self) -> bool {
        self.end
    }
}

/// Motores de IA con los que procesar un segmento.
#[derive(Debug, Clone, Copy)]
pub struct Engines<'a> {
    /// Super-resolución, si se usa.
    pub sr: Option<&'a SuperResolution>,
    /// Interpolación a doble FPS, si se usa.
    pub rife: Option<&'a Interpolator>,
}

/// Segmento que procesar.
#[derive(Debug, Clone, Copy)]
pub struct Job<'a> {
    /// Ruta de `ffmpeg`.
    pub ffmpeg: &'a Path,
    /// Vídeo de entrada.
    pub input: &'a Path,
    /// Intensidad de la pre-limpieza.
    pub preset: Preset,
    /// Frecuencia de la rejilla de entrada.
    pub fps: FrameRate,
    /// Segmento del vídeo.
    pub chunk: Chunk,
    /// Carpeta existente donde crear los temporales.
    pub work_dir: &'a Path,
}

/// Fase del procesamiento de un segmento.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Stage {
    /// Extracción de fotogramas con pre-limpieza.
    Extract,
    /// Super-resolución.
    Upscale,
    /// Interpolación de fotogramas.
    Interpolate,
}

/// Extrae un segmento y le aplica los motores de IA.
///
/// `on_progress` recibe la fase, las imágenes terminadas y las esperadas. El
/// resultado tiene el doble de fotogramas y de FPS si hay interpolación.
///
/// Requiere al menos un motor: sin ninguno se debe codificar directamente desde
/// el original, sin extraer fotogramas.
///
/// Un fallo de la IA es un error y no se recurre a `lanczos`: mezclaría
/// segmentos con aspecto distinto.
///
/// La duración del contenedor puede superar la del vídeo (p. ej. un MKV con el
/// audio más largo), así que obtener menos fotogramas de los pedidos no es un
/// error, sino el final del vídeo ([`ChunkFrames::is_end`]). Devuelve `None` si
/// el vídeo acabó antes de este segmento. El llamante decide si avisa de un
/// final muy anticipado respecto al plan.
///
/// # Errores
///
/// Falla si no hay motores, si algún proceso falla o se cuelga, si faltan
/// imágenes en la salida de la IA o, con [`Cancelled`], si `cancel` pasa a
/// `true`. Los temporales se borran también en caso de error.
pub fn process_chunk(
    job: &Job<'_>,
    engines: &Engines<'_>,
    cancel: &AtomicBool,
    on_progress: &mut dyn FnMut(Stage, u64, u64),
) -> anyhow::Result<Option<ChunkFrames>> {
    if engines.sr.is_none() && engines.rife.is_none() {
        anyhow::bail!("no hay ningún motor de IA con el que procesar el segmento");
    }
    if cancel.load(Ordering::Relaxed) {
        return Err(Cancelled.into());
    }

    let chunk = job.chunk;
    let number = chunk.index + 1;
    let output_fps = match engines.rife {
        Some(_) => {
            let num = job
                .fps
                .num()
                .checked_mul(2)
                .context("frecuencia de fotogramas demasiado grande para duplicarla")?;
            FrameRate::new(num, job.fps.den())?
        }
        None => job.fps,
    };

    let work_dir = absolute(job.work_dir)?;
    let tmp = tempfile::Builder::new()
        .prefix("segmento-")
        .tempdir_in(&work_dir)
        .with_context(|| {
            format!(
                "no se pudo crear un directorio temporal en {}",
                work_dir.display()
            )
        })?;

    // El primer fotograma del segmento siguiente permite interpolar la unión.
    let extra = u64::from(engines.rife.is_some() && !chunk.is_last);
    let expected = chunk.frames.saturating_add(extra);

    let mut current = tmp.path().join("src");
    let mut extension = "png";
    create_dir(&current)?;

    let mut extract = tools::command(job.ffmpeg);
    extract
        .args(["-hide_banner", "-nostdin", "-v", "error"])
        .args(chunk.input_args(job.fps, job.input))
        .arg("-vf")
        .arg(pre_clean_chain(job.preset, job.fps, chunk.start_frame))
        .args(["-fps_mode", "passthrough"]);
    if !chunk.is_last {
        extract.args(["-frames:v", &expected.to_string()]);
    }
    // Los binarios solo leen 8 bits en color.
    extract
        .args(["-pix_fmt", "rgb24"])
        .arg(sequence_pattern(&current, extension));
    run_stage(
        extract,
        (&current, extension, expected),
        FFMPEG_STALL,
        cancel,
        &mut |done, total| on_progress(Stage::Extract, done, total),
    )
    .with_context(|| format!("falló la extracción del segmento {number}"))?;

    let mut count = count_images(&current, extension);
    // `fps` rellena los huecos: si faltan fotogramas es que el vídeo se acabó.
    if count == 0 {
        return Ok(None);
    }
    let end = chunk.is_last || count < expected;
    let has_extra = extra > 0 && count == expected;

    if let Some(sr) = engines.sr {
        let output = tmp.path().join("sr");
        create_dir(&output)?;
        run_stage(
            sr.command(&current, &output)?,
            (&output, "jpg", count),
            ENGINE_STALL,
            cancel,
            &mut |done, total| on_progress(Stage::Upscale, done, total),
        )
        .and_then(|()| verify_outputs(&output, "jpg", count))
        .with_context(|| format!("falló la super-resolución del segmento {number}"))?;
        remove_dir(&current)?;
        current = output;
        extension = "jpg";
    }

    if let Some(rife) = engines.rife {
        let output = tmp.path().join("rife");
        create_dir(&output)?;
        let total = count
            .checked_mul(2)
            .context("demasiados fotogramas en el segmento")?;

        if count >= 2 {
            run_stage(
                rife.command(&current, &output, total)?,
                (&output, "jpg", total),
                ENGINE_STALL,
                cancel,
                &mut |done, total| on_progress(Stage::Interpolate, done, total),
            )
            .and_then(|()| verify_outputs(&output, "jpg", total))
            .with_context(|| format!("falló la interpolación del segmento {number}"))?;
            extension = "jpg";
        } else {
            // RIFE necesita dos imágenes: se repite la única para conservar la
            // duración al doble de FPS.
            let source = current.join(frame_name(1, extension));
            for index in 1..=total {
                fs::copy(&source, output.join(frame_name(index, extension)))
                    .with_context(|| format!("no se pudo copiar {}", source.display()))?;
            }
            on_progress(Stage::Interpolate, total, total);
        }
        remove_dir(&current)?;
        current = output;
        count = total;

        // Sobran el fotograma extra y su duplicado.
        if has_extra {
            for index in [total - 1, total] {
                let file = current.join(frame_name(index, extension));
                fs::remove_file(&file)
                    .with_context(|| format!("no se pudo borrar {}", file.display()))?;
            }
            count -= 2;
        }
    }

    Ok(Some(ChunkFrames {
        frames: Frames {
            dir: current,
            extension,
            count,
            fps: output_fps,
        },
        end,
        _dir: tmp,
    }))
}

/// Ejecuta un proceso que escribe imágenes, informando de cuántas lleva.
///
/// `output` es la carpeta de salida, su extensión y las imágenes esperadas.
fn run_stage(
    command: Command,
    output: (&Path, &str, u64),
    stall: Duration,
    cancel: &AtomicBool,
    report: &mut dyn FnMut(u64, u64),
) -> anyhow::Result<()> {
    let (dir, extension, expected) = output;

    tools::run_monitored(command, cancel, stall, &mut || {
        let done = count_images(dir, extension);
        // El último segmento puede dar más fotogramas de los previstos.
        report(done, expected.max(done));
        done
    })
    .map(drop)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Crea archivos vacíos (modelos o binarios que no se ejecutan).
    fn touch(dir: &Path, files: &[&str]) {
        for file in files {
            let path = dir.join(file);
            fs::create_dir_all(path.parent().expect("carpeta")).expect("crear carpeta");
            fs::write(path, b"").expect("crear archivo");
        }
    }

    fn args(command: &Command) -> Vec<OsString> {
        command.get_args().map(OsStr::to_os_string).collect()
    }

    fn toolbox(ffmpeg: &Path) -> Toolbox {
        Toolbox {
            ffmpeg: ffmpeg.to_path_buf(),
            ffprobe: ffmpeg.to_path_buf(),
            realesrgan: None,
            rife: None,
        }
    }

    #[test]
    fn modelo_segun_preset_y_factor() {
        assert_eq!(SrModel::for_factor(Preset::Balanced, 4), SrModel::Fast);
        for preset in Preset::ALL {
            assert_eq!(SrModel::for_factor(preset, 2), SrModel::Fast, "{preset}");
        }
        for preset in [Preset::Aggressive, Preset::Nuclear] {
            assert_eq!(SrModel::for_factor(preset, 4), SrModel::Film, "{preset}");
        }
    }

    #[test]
    fn valida_factor_y_modelos() {
        let tmp = tempfile::tempdir().expect("directorio temporal");
        let binary = tmp.path().join("sr");

        let error = SuperResolution::new(&binary, SrModel::Fast, 2)
            .expect_err("sin modelos")
            .to_string();
        assert!(error.contains("realesr-animevideov3-x2.param"), "{error}");
        assert!(error.contains("realesr-animevideov3-x2.bin"), "{error}");

        touch(
            tmp.path(),
            &[
                "models/realesrgan-x4plus.param",
                "models/realesrgan-x4plus.bin",
            ],
        );
        assert!(SuperResolution::new(&binary, SrModel::Film, 4).is_ok());
        let error = SuperResolution::new(&binary, SrModel::Film, 2)
            .expect_err("Film no admite 2x")
            .to_string();
        assert!(error.contains("solo admite el factor 4"), "{error}");
        assert!(SuperResolution::new(&binary, SrModel::Film, 3).is_err());

        let error = Interpolator::new(&binary)
            .expect_err("sin modelo")
            .to_string();
        assert!(error.contains("flownet.param"), "{error}");
        assert!(error.contains("flownet.bin"), "{error}");
    }

    #[test]
    fn argumentos_de_los_binarios() {
        let tmp = tempfile::tempdir().expect("directorio temporal");
        touch(
            tmp.path(),
            &[
                "models/realesr-animevideov3-x4.param",
                "models/realesr-animevideov3-x4.bin",
                "rife-v4.6/flownet.param",
                "rife-v4.6/flownet.bin",
            ],
        );
        let binary = tmp.path().join("motor");
        let dir = absolute(tmp.path()).expect("ruta absoluta");
        let input = absolute(Path::new("entrada")).expect("ruta absoluta");
        let output = absolute(Path::new("salida")).expect("ruta absoluta");
        let expected = |rest: &[&str]| {
            let mut list: Vec<OsString> = vec![
                "-i".into(),
                input.clone().into(),
                "-o".into(),
                output.clone().into(),
            ];
            list.extend(rest.iter().map(OsString::from));
            list
        };

        let sr = SuperResolution::new(&binary, SrModel::Fast, 4).expect("modelos");
        let command = sr
            .command(Path::new("entrada"), Path::new("salida"))
            .expect("comando");
        assert_eq!(command.get_current_dir(), Some(dir.as_path()));
        assert_eq!(
            args(&command),
            expected(&[
                "-n",
                "realesr-animevideov3",
                "-s",
                "4",
                "-m",
                "models",
                "-f",
                "jpg"
            ])
        );

        let rife = Interpolator::new(&binary).expect("modelo");
        let command = rife
            .command(Path::new("entrada"), Path::new("salida"), 20)
            .expect("comando");
        assert_eq!(command.get_current_dir(), Some(dir.as_path()));
        assert_eq!(
            args(&command),
            expected(&["-m", "rife-v4.6", "-n", "20", "-f", "%08d.jpg"])
        );
    }

    #[test]
    fn argumentos_de_la_secuencia_con_porcentajes_escapados() {
        let frames = Frames {
            dir: PathBuf::from("100%/sr"),
            extension: "jpg",
            count: 3,
            fps: FrameRate::new(60000, 1001).expect("fps válido"),
        };

        let pattern = Path::new("100%%/sr").join("%08d.jpg");
        assert_eq!(
            frames.input_args(),
            [
                OsString::from("-framerate"),
                "60000/1001".into(),
                "-start_number".into(),
                "1".into(),
                "-i".into(),
                pattern.into_os_string(),
            ]
        );
    }

    #[test]
    fn sin_binarios_los_motores_no_estan_disponibles() {
        let toolbox = toolbox(Path::new("ffmpeg"));

        match detect_super_resolution(&toolbox, Preset::Nuclear, Upscale::X2) {
            Engine::Unavailable(reason) => {
                assert!(reason.contains("no se encontró realesrgan"), "{reason}");
            }
            Engine::Ready(engine) => panic!("no debía estar listo: {engine:?}"),
        }
        match detect_interpolator(&toolbox) {
            Engine::Unavailable(reason) => {
                assert!(reason.contains("no se encontró rife"), "{reason}");
            }
            Engine::Ready(engine) => panic!("no debía estar listo: {engine:?}"),
        }
    }

    /// Pruebas de extremo a extremo con binarios simulados.
    #[cfg(unix)]
    pub(crate) mod simulados {
        use std::io::Write;
        use std::process::Stdio;

        use super::*;

        /// Lee las opciones de ambos binarios.
        const OPTIONS: &str = r#"#!/bin/sh
while [ $# -gt 0 ]; do
    case "$1" in
        -i) input=$2 ;;
        -o) output=$2 ;;
        -s) scale=$2 ;;
        -m) model=$2 ;;
        -n) number=$2 ;;
        -f) format=$2 ;;
    esac
    shift 2
done
[ -d "$model" ] || exit 3
"#;

        /// Variantes del Real-ESRGAN simulado.
        #[derive(Clone, Copy, PartialEq)]
        pub(crate) enum Fake {
            Good,
            SkipsSecond,
            Black,
            Fails,
        }

        /// Escribe un script desde un proceso hijo: si lo escribiera este, otro
        /// test podría heredar el descriptor y causar `ETXTBSY`.
        fn write_script(path: &Path, body: &str) {
            let mut child = Command::new("sh")
                .args(["-c", r#"cat > "$1" && chmod 755 "$1""#, "sh"])
                .arg(path)
                .stdin(Stdio::piped())
                .spawn()
                .expect("ejecutar sh");
            child
                .stdin
                .take()
                .expect("entrada de sh")
                .write_all(body.as_bytes())
                .expect("escribir el script");

            assert!(child.wait().expect("esperar a sh").success());
        }

        pub(crate) struct Fixture {
            tmp: TempDir,
            pub(crate) toolbox: Toolbox,
        }

        impl Fixture {
            /// Binarios simulados, sus modelos y un vídeo de 30 fotogramas.
            pub(crate) fn new(fake: Fake) -> Self {
                let ffmpeg = Toolbox::detect().expect("ffmpeg disponible").ffmpeg;
                let tmp = tempfile::tempdir().expect("directorio temporal");
                let bin = tmp.path().join("bin");
                touch(
                    &bin,
                    &[
                        "models/realesr-animevideov3-x2.param",
                        "models/realesr-animevideov3-x2.bin",
                        "rife-v4.6/flownet.param",
                        "rife-v4.6/flownet.bin",
                    ],
                );
                create_dir(&tmp.path().join("work")).expect("crear carpeta");

                let convert = format!("'{}' -nostdin -v error -y -i", ffmpeg.display());
                let skip = if fake == Fake::SkipsSecond {
                    r#"[ "$name" = 00000002 ] && continue"#
                } else {
                    ""
                };
                let filter = if fake == Fake::Black {
                    ",drawbox=c=black:t=fill"
                } else {
                    ""
                };
                let fail = if fake == Fake::Fails { "exit 255" } else { "" };
                let sr = bin.join("sr");
                write_script(
                    &sr,
                    &format!(
                        r#"{OPTIONS}{fail}
for file in "$input"/*; do
    name=$(basename "$file")
    name=${{name%.*}}
    {skip}
    {convert} "$file" -vf "scale=iw*$scale:ih*$scale{filter}" -frames:v 1 -update 1 -q:v 2 "$output/$name.$format" || exit 4
done
exit 0
"#
                    ),
                );
                let rife = bin.join("rife");
                write_script(
                    &rife,
                    &format!(
                        r#"{OPTIONS}set -- "$input"/*
count=$#
i=0
while [ $i -lt $number ]; do
    index=$((i * count / number + 1))
    eval "file=\${{$index}}"
    name=$(printf "$format" $((i + 1)))
    case "$file" in
        *.jpg) cp "$file" "$output/$name" || exit 4 ;;
        *) {convert} "$file" -frames:v 1 -update 1 -q:v 2 "$output/$name" || exit 4 ;;
    esac
    i=$((i + 1))
done
"#
                    ),
                );

                let video = tools::command(&ffmpeg)
                    .args(["-nostdin", "-v", "error", "-f", "lavfi"])
                    .args(["-i", "testsrc2=s=64x64:r=10", "-frames:v", "30"])
                    .args(["-c:v", "ffv1"])
                    .arg(tmp.path().join("entrada.mkv"))
                    .status()
                    .expect("ejecutar ffmpeg");
                assert!(video.success());

                let mut toolbox = toolbox(&ffmpeg);
                toolbox.realesrgan = Some(sr);
                toolbox.rife = Some(rife);
                Self { tmp, toolbox }
            }

            fn work_dir(&self) -> PathBuf {
                self.tmp.path().join("work")
            }

            /// Procesa 10 fotogramas desde `start_frame` con ambos motores.
            fn process(
                &self,
                start_frame: u64,
                is_last: bool,
            ) -> anyhow::Result<Option<ChunkFrames>> {
                let binary = self.toolbox.realesrgan.as_deref().expect("sr");
                let sr = SuperResolution::new(binary, SrModel::Fast, 2)?;
                let rife = Interpolator::new(self.toolbox.rife.as_deref().expect("rife"))?;
                let input = self.tmp.path().join("entrada.mkv");
                let work_dir = self.work_dir();
                let job = Job {
                    ffmpeg: &self.toolbox.ffmpeg,
                    input: &input,
                    preset: Preset::Balanced,
                    fps: FrameRate::new(10, 1).expect("fps válido"),
                    chunk: Chunk {
                        index: 0,
                        start_frame,
                        frames: 10,
                        is_last,
                    },
                    work_dir: &work_dir,
                };
                let engines = Engines {
                    sr: Some(&sr),
                    rife: Some(&rife),
                };

                process_chunk(&job, &engines, &AtomicBool::new(false), &mut |_, _, _| {})
            }

            fn work_is_empty(&self) -> bool {
                fs::read_dir(self.work_dir())
                    .expect("leer carpeta")
                    .next()
                    .is_none()
            }
        }

        fn assert_frames(result: &ChunkFrames, count: u64) {
            let frames = result.frames();

            assert_eq!(frames.count(), count);
            assert_eq!(count_images(frames.dir(), "jpg"), count);
            verify_outputs(frames.dir(), "jpg", count).expect("numeración completa");
            assert_eq!(frames.fps(), FrameRate::new(20, 1).expect("fps válido"));
            let tmp = frames.dir().parent().expect("temporal del segmento");
            assert!(!tmp.join("src").exists());
            assert!(!tmp.join("sr").exists());
        }

        #[test]
        #[ignore = "requiere ffmpeg en el PATH"]
        fn procesa_segmentos_y_borra_los_temporales() {
            let fixture = Fixture::new(Fake::Good);

            // El vídeo tiene 30 fotogramas y cada segmento pide 10.
            for (start_frame, is_last, count, end) in [
                (0, false, 20, false),
                (20, true, 20, true),
                // Acaba justo en su límite: no hay fotograma extra que recortar.
                (20, false, 20, true),
                // A medias.
                (25, false, 10, true),
            ] {
                let result = fixture
                    .process(start_frame, is_last)
                    .expect("procesar")
                    .expect("con fotogramas");

                assert_eq!(result.is_end(), end, "desde {start_frame}");
                assert_frames(&result, count);
                drop(result);
                assert!(fixture.work_is_empty());
            }
        }

        #[test]
        #[ignore = "requiere ffmpeg en el PATH"]
        fn un_segmento_mas_alla_del_final_no_da_nada() {
            let fixture = Fixture::new(Fake::Good);

            for is_last in [false, true] {
                let result = fixture.process(30, is_last).expect("procesar");

                assert!(result.is_none(), "{result:?}");
                assert!(fixture.work_is_empty());
            }
        }

        #[test]
        #[ignore = "requiere ffmpeg en el PATH"]
        fn una_imagen_omitida_es_un_error() {
            let fixture = Fixture::new(Fake::SkipsSecond);

            let error = fixture.process(0, false).expect_err("falta una imagen");

            assert!(format!("{error:#}").contains("faltan 1 de 11"), "{error:#}");
            assert!(fixture.work_is_empty());
        }

        #[test]
        #[ignore = "requiere ffmpeg en el PATH"]
        fn deteccion_correcta() {
            let fixture = Fixture::new(Fake::Good);

            let sr = detect_super_resolution(&fixture.toolbox, Preset::Balanced, Upscale::X2);
            assert!(matches!(sr, Engine::Ready(_)), "{sr:?}");
            let rife = detect_interpolator(&fixture.toolbox);
            assert!(matches!(rife, Engine::Ready(_)), "{rife:?}");
        }

        #[test]
        #[ignore = "requiere ffmpeg en el PATH"]
        fn deteccion_de_binarios_defectuosos() {
            for (fake, expected) in [
                (Fake::Black, "imágenes erróneas"),
                (Fake::Fails, "código de salida 255"),
            ] {
                let fixture = Fixture::new(fake);

                match detect_super_resolution(&fixture.toolbox, Preset::Balanced, Upscale::X2) {
                    Engine::Unavailable(reason) => assert!(reason.contains(expected), "{reason}"),
                    Engine::Ready(engine) => panic!("no debía estar listo: {engine:?}"),
                }
            }
        }
    }
}
