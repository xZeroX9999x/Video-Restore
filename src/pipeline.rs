//! Orquestación de la restauración completa de un vídeo.
//!
//! El audio se restaura entero y el vídeo por segmentos, que al final se unen
//! sin recodificar. No imprime nada: informa mediante [`Event`], de modo que
//! sirve tanto a la línea de órdenes como a una interfaz gráfica.

use std::ffi::{OsStr, OsString};
use std::fs::{self, File, OpenOptions};
use std::io;
use std::path::{self, Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anyhow::Context;

use crate::ai::{self, Engine, Engines, Interpolator, Job, SrModel, Stage, SuperResolution};
use crate::audio::{self, AudioInfo};
use crate::chunker::{self, Chunk, VideoInfo};
use crate::encoder::{self, Codec, Encoder};
use crate::filters::{self, FrameRate, Preset, Upscale};
use crate::tools::{self, Cancelled, Toolbox};

/// Tiempo sin avance tras el que se da por colgada la codificación del audio.
const AUDIO_STALL: Duration = Duration::from_secs(120);

/// Igual, para un segmento: el encoder puede tardar en dar el primer fotograma.
const ENCODE_STALL: Duration = Duration::from_secs(300);

/// Igual, para la unión: `+faststart` reescribe el archivo sin informar.
const ASSEMBLE_STALL: Duration = Duration::from_secs(1800);

/// Segundos que pueden faltar respecto al plan sin avisar.
const SHORT_TOLERANCE: f64 = 2.0;

/// Frecuencia máxima que se duplica: la salida no puede pasar de 240 fps.
const MAX_FPS_TO_DOUBLE: f64 = 120.0;

/// Opciones de una restauración.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Options {
    /// Vídeo que restaurar.
    pub input: PathBuf,
    /// Archivo de salida; si falta, `<nombre>_restaurado.mp4` junto al original.
    pub output: Option<PathBuf>,
    /// Intensidad.
    pub preset: Preset,
    /// Escala de salida.
    pub upscale: Upscale,
    /// Duplicar los fotogramas por segundo (requiere RIFE).
    pub double_fps: bool,
    /// Códec de vídeo.
    pub codec: Codec,
    /// Duración de los segmentos en segundos.
    pub chunk_seconds: u32,
    /// Carpeta de temporales; por defecto, la de la salida.
    pub work_dir: Option<PathBuf>,
    /// Usar los motores de IA si están disponibles.
    pub use_ai: bool,
}

impl Options {
    /// Opciones por defecto para `input`.
    pub fn new(input: impl Into<PathBuf>) -> Self {
        Self {
            input: input.into(),
            output: None,
            preset: Preset::Aggressive,
            upscale: Upscale::X2,
            double_fps: false,
            codec: Codec::H264,
            chunk_seconds: 30,
            work_dir: None,
            use_ai: true,
        }
    }
}

/// Aviso o avance de una restauración.
#[derive(Debug, Clone)]
pub enum Event {
    /// Análisis terminado: resumen de lo que se va a hacer.
    Started {
        /// Ancho y alto de la entrada.
        input_size: (u32, u32),
        /// Ancho y alto de la salida.
        output_size: (u32, u32),
        /// Fotogramas por segundo de la salida.
        fps: FrameRate,
        /// Número de segmentos previstos.
        chunks: usize,
        /// Encoder elegido.
        encoder: Encoder,
        /// Modelo de super-resolución, si se usa.
        sr_model: Option<SrModel>,
        /// Indica si se interpolan fotogramas.
        interpolation: bool,
    },
    /// Algo no salió como se pedía, pero se continúa.
    Warning(String),
    /// Avance.
    Progress(Progress),
}

/// Avance de la restauración.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Progress {
    /// Fase en curso.
    pub phase: Phase,
    /// Segmento en curso, desde 1; cero fuera de los segmentos.
    pub chunk: usize,
    /// Número de segmentos previstos.
    pub chunks: usize,
    /// Avance del segmento (o del audio), entre 0 y 1.
    pub chunk_fraction: f64,
    /// Avance del vídeo completo, entre 0 y 1; nunca retrocede.
    pub total_fraction: f64,
    /// Tiempo transcurrido.
    pub elapsed: Duration,
    /// Tiempo restante estimado.
    pub eta: Option<Duration>,
}

/// Fase de la restauración.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Phase {
    /// Análisis de la entrada y detección de motores.
    Analyze,
    /// Restauración del audio.
    Audio,
    /// Extracción de fotogramas.
    Extract,
    /// Super-resolución.
    Upscale,
    /// Interpolación.
    Interpolate,
    /// Codificación del segmento.
    Encode,
    /// Unión de los segmentos y el audio.
    Assemble,
}

impl Phase {
    /// Nombre de la fase.
    pub fn name(self) -> &'static str {
        match self {
            Phase::Analyze => "análisis",
            Phase::Audio => "audio",
            Phase::Extract => "extracción",
            Phase::Upscale => "super-resolución",
            Phase::Interpolate => "interpolación",
            Phase::Encode => "codificación",
            Phase::Assemble => "ensamblaje",
        }
    }
}

/// Indica si `error` se debe a que se canceló la operación.
pub fn is_cancelled(error: &anyhow::Error) -> bool {
    error.downcast_ref::<Cancelled>().is_some()
        || error.chain().any(|cause| cause.is::<Cancelled>())
}

/// Restaura `options.input` y devuelve la ruta del archivo creado.
///
/// Nunca sobrescribe un archivo existente. Los temporales se borran al terminar,
/// también si hay un error.
///
/// # Errores
///
/// Falla si la entrada o la salida no son válidas, si algún proceso falla o se
/// cuelga, si el resultado no supera la verificación o, con [`Cancelled`] (ver
/// [`is_cancelled`]), si `cancel` pasa a `true`.
pub fn run(
    toolbox: &Toolbox,
    options: &Options,
    cancel: &AtomicBool,
    on_event: &mut dyn FnMut(Event),
) -> anyhow::Result<PathBuf> {
    restore(toolbox, options, cancel, on_event).map_err(|error| {
        // Con Ctrl+C, un proceso hijo puede fallar antes de que se vea la
        // cancelación.
        if cancel.load(Ordering::Relaxed) && !is_cancelled(&error) {
            error.context(Cancelled)
        } else {
            error
        }
    })
}

fn check(cancel: &AtomicBool) -> anyhow::Result<()> {
    if cancel.load(Ordering::Relaxed) {
        return Err(Cancelled.into());
    }
    Ok(())
}

/// Motores de IA listos para usar.
struct Ai {
    sr: Option<SuperResolution>,
    rife: Option<Interpolator>,
}

fn detect_ai(
    toolbox: &Toolbox,
    options: &Options,
    fps: FrameRate,
    reporter: &mut Reporter<'_>,
) -> Ai {
    let mut ai = Ai {
        sr: None,
        rife: None,
    };
    if !options.use_ai {
        if options.double_fps {
            reporter.warn("sin IA no se pueden duplicar los FPS; se conservan los originales");
        }
        return ai;
    }

    match ai::detect_super_resolution(toolbox, options.preset, options.upscale) {
        Engine::Ready(engine) => ai.sr = Some(engine),
        Engine::Unavailable(reason) => {
            reporter.warn(format!("{reason}; se usará el escalado lanczos"));
        }
    }
    if options.double_fps {
        if f64::from(fps.num()) / f64::from(fps.den()) > MAX_FPS_TO_DOUBLE {
            reporter.warn(format!(
                "el vídeo ya va a {fps} fps; se conservan los originales"
            ));
        } else {
            match ai::detect_interpolator(toolbox) {
                Engine::Ready(engine) => ai.rife = Some(engine),
                Engine::Unavailable(reason) => {
                    reporter.warn(format!("{reason}; se conservan los FPS originales"));
                }
            }
        }
    }
    ai
}

fn restore(
    toolbox: &Toolbox,
    options: &Options,
    cancel: &AtomicBool,
    on_event: &mut dyn FnMut(Event),
) -> anyhow::Result<PathBuf> {
    check(cancel)?;
    let input = validate_input(&options.input)?;
    let output = resolve_output(&input, options.output.as_deref())?;
    let extension = if has_extension(&output, "mkv") {
        "mkv"
    } else {
        "mp4"
    };

    let mut reporter = Reporter::new(on_event);
    reporter.phase(Phase::Analyze, 0.0);
    let info = VideoInfo::probe(&toolbox.ffprobe, &input)?;
    let audio_info = AudioInfo::probe(&toolbox.ffprobe, &input)?;
    let size = filters::output_size(info.width, info.height, options.upscale)?;
    let chunks = chunker::plan(&info, options.chunk_seconds)?;
    check(cancel)?;

    let ai = detect_ai(toolbox, options, info.fps, &mut reporter);
    check(cancel)?;
    let fps = match ai.rife {
        Some(_) => FrameRate::new(info.fps.num().saturating_mul(2), info.fps.den())?,
        None => info.fps,
    };
    let encoder = encoder::detect(&toolbox.ffmpeg, options.codec, size)?;
    check(cancel)?;

    reporter.chunks = chunks.len();
    reporter.emit(Event::Started {
        input_size: (info.width, info.height),
        output_size: size,
        fps,
        chunks: chunks.len(),
        encoder,
        sr_model: ai.sr.as_ref().map(SuperResolution::model),
        interpolation: ai.rife.is_some(),
    });

    let parent = match &options.work_dir {
        Some(dir) => {
            fs::create_dir_all(dir)
                .with_context(|| format!("no se pudo crear {}", dir.display()))?;
            absolute(dir)?
        }
        None => output
            .parent()
            .map(Path::to_path_buf)
            .context("la salida no tiene carpeta")?,
    };
    let tmp = tempfile::Builder::new()
        .prefix(".vidrestore-")
        .tempdir_in(&parent)
        .with_context(|| {
            format!(
                "no se pudo crear un directorio temporal en {}",
                parent.display()
            )
        })?;
    let work = Work {
        toolbox,
        options,
        cancel,
        input: &input,
        dir: tmp.path(),
        progress: tmp.path().join("progreso.txt"),
        info,
        size,
        fps,
        encoder,
    };

    let audio = match &audio_info {
        Some(audio_info) => Some(work.restore_audio(audio_info, &mut reporter)?),
        None => {
            reporter.warn("la entrada no tiene audio; la salida tampoco lo tendrá");
            None
        }
    };
    check(cancel)?;

    let (segments, frames) = work.encode_segments(&chunks, &ai, &mut reporter)?;
    if frames == 0 {
        anyhow::bail!("no se obtuvo ningún fotograma de {}", input.display());
    }
    let planned: u64 = chunks.iter().map(|chunk| chunk.frames).sum();
    let video_seconds = fps.seconds_at(frames);
    let missing = info.fps.seconds_at(planned) - video_seconds;
    if missing > SHORT_TOLERANCE {
        reporter.warn(format!(
            "el vídeo dura {missing:.1} s menos de lo que indica el archivo"
        ));
    }
    check(cancel)?;

    let assembled = work.assemble(&segments, audio.as_deref(), extension, &mut reporter)?;
    check(cancel)?;

    // En MKV la duración es la del contenedor, que incluye el audio.
    let longest = match &audio {
        Some(audio) if extension == "mkv" => {
            video_seconds.max(container_seconds(&toolbox.ffprobe, audio)?)
        }
        _ => video_seconds,
    };
    verify(&toolbox.ffprobe, &assembled, size, (video_seconds, longest))?;
    check(cancel)?;

    // El nombre por defecto se vuelve a elegir: pudo ocuparse entretanto.
    let output = resolve_output(&input, options.output.as_deref())?;
    move_file(&assembled, &output)?;
    Ok(output)
}

/// Datos comunes de una restauración en curso.
struct Work<'a> {
    toolbox: &'a Toolbox,
    options: &'a Options,
    cancel: &'a AtomicBool,
    input: &'a Path,
    /// Carpeta temporal.
    dir: &'a Path,
    /// Archivo de `-progress`.
    progress: PathBuf,
    info: VideoInfo,
    size: (u32, u32),
    fps: FrameRate,
    encoder: Encoder,
}

impl Work<'_> {
    /// Invocación de `ffmpeg` que escribe su avance en [`Work::progress`].
    fn ffmpeg(&self) -> Command {
        let mut command = tools::command(&self.toolbox.ffmpeg);
        command
            .args(["-hide_banner", "-nostdin", "-v", "error", "-y"])
            .args(["-nostats", "-progress"])
            .arg(&self.progress);
        command
    }

    /// Mide y restaura el audio; devuelve el archivo creado.
    fn restore_audio(
        &self,
        audio_info: &AudioInfo,
        reporter: &mut Reporter<'_>,
    ) -> anyhow::Result<PathBuf> {
        let preset = self.options.preset;
        reporter.phase(Phase::Audio, 0.0);
        let loudness = audio::measure(
            &self.toolbox.ffmpeg,
            self.input,
            preset,
            audio_info.channels,
            self.cancel,
        )?;
        let chain = audio::restore_chain(preset, audio_info.channels, loudness.as_ref());

        let output = self.dir.join("audio.m4a");
        let mut command = self.ffmpeg();
        command
            .arg("-i")
            .arg(self.input)
            .args(["-map", "0:a:0", "-vn", "-sn", "-dn", "-af", &chain])
            .args(audio::encode_args(audio_info.channels))
            .arg(&output);
        let microseconds = self.info.duration * 1e6;
        tools::run_with_progress(
            command,
            &self.progress,
            "out_time_us",
            self.cancel,
            AUDIO_STALL,
            // La primera mitad de la fase es la medición.
            &mut |done| {
                let fraction = (done as f64 / microseconds).min(1.0);
                reporter.phase(Phase::Audio, 0.5 + fraction / 2.0);
            },
        )
        .context("falló la restauración del audio")?;
        Ok(output)
    }

    /// Codifica los segmentos; devuelve sus nombres y el total de fotogramas.
    fn encode_segments(
        &self,
        chunks: &[Chunk],
        ai: &Ai,
        reporter: &mut Reporter<'_>,
    ) -> anyhow::Result<(Vec<String>, u64)> {
        let engines = Engines {
            sr: ai.sr.as_ref(),
            rife: ai.rife.as_ref(),
        };
        let active = Active {
            sr: ai.sr.is_some(),
            rife: ai.rife.is_some(),
        };
        let total: u64 = chunks.iter().map(|chunk| chunk.frames).sum();
        let mut before = 0;
        let mut segments = Vec::new();
        let mut frames = 0;
        reporter.segments_started = Some(Instant::now());

        for &chunk in chunks {
            check(self.cancel)?;
            let name = format!("segmento_{:05}.mp4", chunk.index);
            let position = Position {
                number: chunk.index + 1,
                before,
                frames: chunk.frames,
                total,
                active,
            };
            let (encoded, end) = self
                .encode_segment(chunk, &engines, &self.dir.join(&name), position, reporter)
                .with_context(|| {
                    format!("falló el segmento {} de {}", chunk.index + 1, chunks.len())
                })?;
            if encoded > 0 {
                segments.push(name);
                frames += encoded;
            }
            if end {
                break;
            }
            before += chunk.frames;
        }
        Ok((segments, frames))
    }

    /// Procesa un segmento; devuelve sus fotogramas y si el vídeo terminó.
    fn encode_segment(
        &self,
        chunk: Chunk,
        engines: &Engines<'_>,
        output: &Path,
        position: Position,
        reporter: &mut Reporter<'_>,
    ) -> anyhow::Result<(u64, bool)> {
        let preset = self.options.preset;
        let (width, height) = self.size;
        let master = filters::master_chain(preset, width, height);
        let sar = setsar(self.info.sample_aspect_ratio);
        let mut command = self.ffmpeg();

        // Los fotogramas se borran al soltar `processed`, tras codificarlos.
        let processed;
        let (expected, end) = if position.active.any() {
            let job = Job {
                ffmpeg: &self.toolbox.ffmpeg,
                input: self.input,
                preset,
                fps: self.info.fps,
                chunk,
                work_dir: self.dir,
            };
            let result =
                ai::process_chunk(&job, engines, self.cancel, &mut |stage, done, total| {
                    let phase = match stage {
                        Stage::Extract => Phase::Extract,
                        Stage::Upscale => Phase::Upscale,
                        Stage::Interpolate => Phase::Interpolate,
                    };
                    reporter.segment(position, phase, ratio(done, total));
                })?;
            let Some(result) = result else {
                return Ok((0, true));
            };
            processed = result;
            command
                .args(processed.frames().input_args())
                .arg("-vf")
                .arg(format!("{master},{sar}"));
            (processed.frames().count(), processed.is_end())
        } else {
            let pre = filters::pre_clean_chain(preset, self.info.fps, chunk.start_frame);
            command
                .args(chunk.input_args(self.info.fps, self.input))
                .arg("-vf")
                .arg(format!("{pre},setpts=PTS-STARTPTS,{master},{sar}"))
                .args(chunk.output_args());
            (chunk.frames, chunk.is_last)
        };

        command
            .args(["-an", "-sn", "-dn", "-c:v", self.encoder.ffmpeg_name()])
            .args(self.encoder.quality_args())
            .args(["-pix_fmt", self.encoder.pix_fmt()]);
        if self.encoder.codec() == Codec::Hevc {
            command.args(["-tag:v", "hvc1"]);
        }
        // Sin `-r`, para no alterar el número de fotogramas. La escala de tiempo
        // del MP4 hace que la unión dé instantes exactos.
        command
            .args(["-fps_mode", "passthrough", "-video_track_timescale"])
            .arg(self.fps.num().to_string())
            .arg(output);

        reporter.segment(position, Phase::Encode, 0.0);
        let (encoded, _) = tools::run_with_progress(
            command,
            &self.progress,
            "frame",
            self.cancel,
            ENCODE_STALL,
            &mut |done| reporter.segment(position, Phase::Encode, ratio(done, expected)),
        )?;

        // Sin IA, dar menos fotogramas de los pedidos indica el final.
        let short = !position.active.any() && encoded < chunk.frames;
        Ok((encoded, end || short))
    }

    /// Une los segmentos y el audio sin recodificar.
    fn assemble(
        &self,
        segments: &[String],
        audio: Option<&Path>,
        extension: &str,
        reporter: &mut Reporter<'_>,
    ) -> anyhow::Result<PathBuf> {
        reporter.assemble();
        // Nombres relativos: así no hay que escapar rutas.
        let list: String = segments
            .iter()
            .map(|name| format!("file '{name}'\n"))
            .collect();
        fs::write(self.dir.join("lista.txt"), list)
            .context("no se pudo escribir la lista de segmentos")?;

        let output = self.dir.join(format!("salida.{extension}"));
        let mut command = self.ffmpeg();
        command
            .current_dir(self.dir)
            .args(["-f", "concat", "-safe", "0", "-i", "lista.txt"]);
        if let Some(audio) = audio {
            command.arg("-i").arg(audio);
        }
        // La entrada original aporta los metadatos y capítulos.
        command.arg("-i").arg(self.input).args(["-map", "0:v:0"]);
        let original = if audio.is_some() {
            command.args(["-map", "1:a:0"]);
            "2"
        } else {
            "1"
        };
        command
            .args(["-c", "copy", "-map_metadata", original])
            // Los fotogramas ya están girados.
            .args(["-metadata:s:v:0", "rotate="]);
        if extension == "mp4" {
            command
                .args(["-movflags", "+faststart", "-video_track_timescale"])
                .arg(self.fps.num().to_string());
            if self.encoder.codec() == Codec::Hevc {
                command.args(["-tag:v", "hvc1"]);
            }
        }
        command.arg(&output);

        tools::run_with_progress(
            command,
            &self.progress,
            "frame",
            self.cancel,
            ASSEMBLE_STALL,
            &mut |_| {},
        )
        .context("falló la unión de los segmentos")?;
        Ok(output)
    }
}

/// Motores activos, que determinan el peso de cada fase.
#[derive(Debug, Clone, Copy)]
struct Active {
    sr: bool,
    rife: bool,
}

impl Active {
    fn any(self) -> bool {
        self.sr || self.rife
    }
}

/// Situación de un segmento dentro del vídeo, en fotogramas planificados.
#[derive(Debug, Clone, Copy)]
struct Position {
    /// Número del segmento, desde 1.
    number: usize,
    /// Fotogramas de los segmentos anteriores.
    before: u64,
    /// Fotogramas del segmento.
    frames: u64,
    /// Fotogramas del vídeo.
    total: u64,
    active: Active,
}

/// Fracción `done / total`, limitada a 1.
fn ratio(done: u64, total: u64) -> f64 {
    if total == 0 {
        0.0
    } else {
        (done as f64 / total as f64).min(1.0)
    }
}

/// Avance de un segmento según la fase en curso y lo que lleva de ella.
fn segment_fraction(active: Active, phase: Phase, fraction: f64) -> f64 {
    let weights = [
        (Phase::Extract, 5.0, active.any()),
        (Phase::Upscale, 70.0, active.sr),
        (Phase::Interpolate, 15.0, active.rife),
        (Phase::Encode, 10.0, true),
    ];
    let mut done = 0.0;
    let mut total = 0.0;
    let mut passed = false;
    for (step, weight, used) in weights {
        if step == phase {
            passed = true;
            if used {
                done += weight * fraction.clamp(0.0, 1.0);
            }
        } else if used && !passed {
            done += weight;
        }
        if used {
            total += weight;
        }
    }
    done / total
}

/// Avance del vídeo, pesando cada segmento por sus fotogramas.
fn total_fraction(position: Position, segment: f64) -> f64 {
    if position.total == 0 {
        return 0.0;
    }
    ((position.before as f64 + position.frames as f64 * segment) / position.total as f64)
        .clamp(0.0, 1.0)
}

/// Tiempo restante; `None` mientras haya poco avance para estimarlo.
fn estimate_eta(elapsed: Duration, fraction: f64) -> Option<Duration> {
    if fraction < 0.01 || elapsed < Duration::from_secs(5) {
        return None;
    }
    let remaining = elapsed.as_secs_f64() * (1.0 - fraction).max(0.0) / fraction;
    Duration::try_from_secs_f64(remaining).ok()
}

/// Emite los eventos y lleva la cuenta del avance.
struct Reporter<'a> {
    on_event: &'a mut dyn FnMut(Event),
    started: Instant,
    segments_started: Option<Instant>,
    chunks: usize,
    total: f64,
}

impl<'a> Reporter<'a> {
    fn new(on_event: &'a mut dyn FnMut(Event)) -> Self {
        Self {
            on_event,
            started: Instant::now(),
            segments_started: None,
            chunks: 0,
            total: 0.0,
        }
    }

    fn emit(&mut self, event: Event) {
        (self.on_event)(event);
    }

    fn warn(&mut self, message: impl Into<String>) {
        self.emit(Event::Warning(message.into()));
    }

    fn progress(&mut self, phase: Phase, chunk: usize, chunk_fraction: f64, total: f64) {
        self.total = self.total.max(total).min(1.0);
        let eta = self
            .segments_started
            .and_then(|start| estimate_eta(start.elapsed(), self.total));
        let progress = Progress {
            phase,
            chunk,
            chunks: self.chunks,
            chunk_fraction,
            total_fraction: self.total,
            elapsed: self.started.elapsed(),
            eta,
        };
        self.emit(Event::Progress(progress));
    }

    /// Avance de una fase ajena a los segmentos.
    fn phase(&mut self, phase: Phase, fraction: f64) {
        self.progress(phase, 0, fraction, 0.0);
    }

    fn segment(&mut self, position: Position, phase: Phase, fraction: f64) {
        let segment = segment_fraction(position.active, phase, fraction);
        let total = total_fraction(position, segment);
        self.progress(phase, position.number, segment, total);
    }

    fn assemble(&mut self) {
        self.progress(Phase::Assemble, 0, 0.0, 1.0);
    }
}

/// Filtro que restaura la relación de aspecto del píxel.
fn setsar(aspect: Option<(u32, u32)>) -> String {
    match aspect {
        Some((num, den)) => format!("setsar={num}/{den}"),
        None => "setsar=1".to_string(),
    }
}

fn absolute(path: &Path) -> anyhow::Result<PathBuf> {
    // Con rutas absolutas `ffmpeg` no toma «nombre:resto» como un protocolo.
    path::absolute(path).with_context(|| format!("ruta no válida: {}", path.display()))
}

/// Comprueba que `input` sea un archivo y devuelve su ruta absoluta.
fn validate_input(input: &Path) -> anyhow::Result<PathBuf> {
    let metadata =
        fs::metadata(input).with_context(|| format!("no se puede abrir {}", input.display()))?;
    if !metadata.is_file() {
        anyhow::bail!("{} no es un archivo", input.display());
    }
    absolute(input)
}

fn has_extension(path: &Path, extension: &str) -> bool {
    path.extension()
        .and_then(OsStr::to_str)
        .is_some_and(|found| found.eq_ignore_ascii_case(extension))
}

/// Indica si hay algo en `path`, aunque sea un enlace roto.
fn occupied(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
}

/// Ruta de salida: la pedida, si es válida y está libre, o la primera libre de
/// `<nombre>_restaurado.mp4`, `<nombre>_restaurado_2.mp4`...
fn resolve_output(input: &Path, explicit: Option<&Path>) -> anyhow::Result<PathBuf> {
    if let Some(output) = explicit {
        if !has_extension(output, "mp4") && !has_extension(output, "mkv") {
            anyhow::bail!("la salida debe ser .mp4 o .mkv: {}", output.display());
        }
        let output = absolute(output)?;
        if occupied(&output) {
            anyhow::bail!(
                "la salida ya existe y no se sobrescribe: {}",
                output.display()
            );
        }
        if !output.parent().is_some_and(Path::is_dir) {
            anyhow::bail!("no existe la carpeta de la salida: {}", output.display());
        }
        return Ok(output);
    }

    let stem = input
        .file_stem()
        .with_context(|| format!("nombre de archivo no válido: {}", input.display()))?;
    let mut number: u32 = 1;
    loop {
        let mut name = OsString::from(stem);
        name.push("_restaurado");
        if number > 1 {
            name.push(format!("_{number}"));
        }
        name.push(".mp4");
        let candidate = input.with_file_name(name);
        if !occupied(&candidate) {
            return Ok(candidate);
        }
        number = number
            .checked_add(1)
            .context("no queda ningún nombre de salida libre")?;
    }
}

/// Duración del contenedor de `file`.
fn container_seconds(ffprobe: &Path, file: &Path) -> anyhow::Result<f64> {
    tools::probe_entries(ffprobe, file, "a:0", "format=duration")?
        .get("format.duration")
        .and_then(|value| value.parse().ok())
        .with_context(|| format!("no se pudo leer la duración de {}", file.display()))
}

/// Comprueba el tamaño y la duración del resultado.
///
/// `seconds` son la duración mínima y máxima esperadas, con 1 s de margen.
fn verify(
    ffprobe: &Path,
    file: &Path,
    size: (u32, u32),
    seconds: (f64, f64),
) -> anyhow::Result<()> {
    let info = VideoInfo::probe(ffprobe, file).context("no se pudo verificar el resultado")?;
    if (info.width, info.height) != size {
        anyhow::bail!(
            "el resultado mide {}x{} en lugar de {}x{}",
            info.width,
            info.height,
            size.0,
            size.1
        );
    }
    if info.duration < seconds.0 - 1.0 || info.duration > seconds.1 + 1.0 {
        anyhow::bail!(
            "el resultado dura {:.2} s en lugar de {:.2} s",
            info.duration,
            seconds.0
        );
    }
    Ok(())
}

/// Mueve `from` a `to` sin sobrescribir, también entre unidades distintas.
fn move_file(from: &Path, to: &Path) -> anyhow::Result<()> {
    let context = || format!("no se pudo crear {}", to.display());
    if occupied(to) {
        anyhow::bail!("la salida ya existe y no se sobrescribe: {}", to.display());
    }
    if fs::rename(from, to).is_ok() {
        return Ok(());
    }

    let mut source = File::open(from).with_context(context)?;
    let mut target = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(to)
        .with_context(context)?;
    if let Err(error) = io::copy(&mut source, &mut target) {
        drop(target);
        // Se informa del error de copia; la salida a medias no debe quedar.
        let _ = fs::remove_file(to);
        return Err(error).with_context(context);
    }
    // El original está en el temporal, que se borra entero.
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn touch(path: &Path) {
        fs::write(path, b"x").expect("crear archivo");
    }

    #[test]
    fn la_api_se_puede_usar_desde_otro_hilo() {
        fn send<T: Send>() {}
        send::<Options>();
        send::<Event>();
        send::<Toolbox>();
    }

    #[test]
    fn nombres_de_salida_sin_colisiones() {
        let tmp = tempfile::tempdir().expect("directorio temporal");
        let input = tmp.path().join("peli.vieja.avi");

        for expected in [
            "peli.vieja_restaurado.mp4",
            "peli.vieja_restaurado_2.mp4",
            "peli.vieja_restaurado_3.mp4",
        ] {
            let output = resolve_output(&input, None).expect("salida");

            assert_eq!(output, tmp.path().join(expected));
            touch(&output);
        }
    }

    #[test]
    fn valida_la_entrada_y_la_salida() {
        let tmp = tempfile::tempdir().expect("directorio temporal");
        let input = tmp.path().join("entrada.mp4");
        assert!(validate_input(&input).is_err());
        assert!(validate_input(tmp.path()).is_err());
        touch(&input);
        assert!(validate_input(&input).is_ok());

        let resolve = |name: &str| resolve_output(&input, Some(&tmp.path().join(name)));
        assert!(resolve("salida.MKV").is_ok());
        assert!(resolve("salida.avi").is_err());
        assert!(resolve("salida").is_err());
        assert!(resolve("no-existe/salida.mp4").is_err());
        // La propia entrada existe, así que tampoco se sobrescribe.
        assert!(resolve("entrada.mp4").is_err());
    }

    #[test]
    fn mover_no_sobrescribe() {
        let tmp = tempfile::tempdir().expect("directorio temporal");
        let (from, to) = (tmp.path().join("a"), tmp.path().join("b"));
        touch(&from);
        fs::write(&to, b"original").expect("crear archivo");

        assert!(move_file(&from, &to).is_err());
        assert_eq!(fs::read(&to).expect("leer"), b"original");
    }

    #[test]
    fn pesos_de_las_fases() {
        let none = Active {
            sr: false,
            rife: false,
        };
        let both = Active {
            sr: true,
            rife: true,
        };
        let rife = Active {
            sr: false,
            rife: true,
        };

        assert_eq!(segment_fraction(none, Phase::Encode, 0.5), 0.5);
        assert_eq!(segment_fraction(both, Phase::Extract, 1.0), 0.05);
        assert_eq!(segment_fraction(both, Phase::Upscale, 0.5), 0.4);
        assert_eq!(segment_fraction(both, Phase::Interpolate, 1.0), 0.9);
        assert_eq!(segment_fraction(both, Phase::Encode, 1.0), 1.0);
        assert_eq!(segment_fraction(rife, Phase::Interpolate, 1.0), 2.0 / 3.0);
    }

    #[test]
    fn el_avance_no_retrocede_ni_pasa_de_uno() {
        let mut seen = Vec::new();
        let mut on_event = |event: Event| {
            if let Event::Progress(progress) = event {
                seen.push(progress.total_fraction);
            }
        };
        let mut reporter = Reporter::new(&mut on_event);
        let active = Active {
            sr: true,
            rife: false,
        };
        for (number, before) in [(1, 0), (2, 100)] {
            let position = Position {
                number,
                before,
                frames: 100,
                total: 200,
                active,
            };
            for phase in [Phase::Extract, Phase::Upscale, Phase::Encode] {
                for fraction in [0.0, 1.0, 0.5, 2.0] {
                    reporter.segment(position, phase, fraction);
                }
            }
        }
        reporter.phase(Phase::Audio, 0.0);

        assert!(seen.windows(2).all(|pair| pair[0] <= pair[1]), "{seen:?}");
        assert_eq!(seen.last(), Some(&1.0));
    }

    #[test]
    fn estimacion_del_tiempo_restante() {
        let seconds = Duration::from_secs;

        assert_eq!(estimate_eta(seconds(60), 0.25), Some(seconds(180)));
        assert_eq!(estimate_eta(seconds(60), 1.0), Some(seconds(0)));
        assert_eq!(estimate_eta(seconds(4), 0.5), None);
        assert_eq!(estimate_eta(seconds(60), 0.009), None);
    }

    #[test]
    fn reconoce_la_cancelacion_con_contexto() {
        let error = anyhow::Error::from(Cancelled).context("segmento");
        assert!(is_cancelled(&error));
        assert!(is_cancelled(&anyhow::anyhow!("fallo").context(Cancelled)));
        assert!(!is_cancelled(&anyhow::anyhow!("fallo")));
    }

    #[test]
    fn filtro_de_aspecto() {
        assert_eq!(setsar(Some((16, 15))), "setsar=16/15");
        assert_eq!(setsar(None), "setsar=1");
    }

    /// Pruebas de extremo a extremo con `ffmpeg` real.
    mod completo {
        use super::*;

        fn toolbox() -> Toolbox {
            Toolbox::detect().expect("ffmpeg disponible")
        }

        fn ffmpeg(toolbox: &Toolbox, dir: &Path, args: &[&str]) {
            let output = tools::command(&toolbox.ffmpeg)
                .current_dir(dir)
                .args(["-v", "error", "-nostdin"])
                .args(args)
                .output()
                .expect("ejecutar ffmpeg");

            assert!(
                output.status.success(),
                "{args:?}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
        }

        /// Instantes de los paquetes de vídeo, ordenados.
        fn video_pts(toolbox: &Toolbox, file: &Path) -> Vec<i64> {
            let output = tools::command(&toolbox.ffprobe)
                .args(["-v", "error", "-select_streams", "V:0"])
                .args(["-show_entries", "packet=pts", "-of", "csv=p=0"])
                .arg(file)
                .output()
                .expect("ejecutar ffprobe");
            assert!(output.status.success());
            let mut pts: Vec<i64> = String::from_utf8_lossy(&output.stdout)
                .lines()
                .filter_map(|line| line.trim().trim_end_matches(',').parse().ok())
                .collect();
            pts.sort_unstable();
            pts
        }

        fn options(input: &Path) -> Options {
            Options {
                chunk_seconds: 2,
                preset: Preset::Balanced,
                use_ai: false,
                ..Options::new(input)
            }
        }

        /// Restaura y devuelve la salida y los avisos.
        fn restore_ok(toolbox: &Toolbox, options: &Options) -> (PathBuf, Vec<String>) {
            let mut warnings = Vec::new();
            let output = run(toolbox, options, &AtomicBool::new(false), &mut |event| {
                if let Event::Warning(warning) = event {
                    warnings.push(warning);
                }
            })
            .expect("restaurar");
            (output, warnings)
        }

        fn entries(dir: &Path) -> Vec<OsString> {
            let mut names: Vec<OsString> = fs::read_dir(dir)
                .expect("leer carpeta")
                .map(|entry| entry.expect("entrada").file_name())
                .collect();
            names.sort();
            names
        }

        #[test]
        #[ignore = "requiere ffmpeg en el PATH"]
        fn restaura_con_audio_mas_largo_que_el_video() {
            let toolbox = toolbox();
            let tmp = tempfile::tempdir().expect("directorio temporal");
            ffmpeg(
                &toolbox,
                tmp.path(),
                &[
                    "-f",
                    "lavfi",
                    "-t",
                    "7",
                    "-i",
                    "testsrc2=s=64x48:r=30000/1001",
                    "-f",
                    "lavfi",
                    "-t",
                    "9",
                    "-i",
                    "sine=f=440:r=44100",
                    "-c:v",
                    "ffv1",
                    "-c:a",
                    "pcm_s16le",
                    "entrada.mkv",
                ],
            );
            let input = tmp.path().join("entrada.mkv");
            let original = fs::read(&input).expect("leer");

            let (output, _) = restore_ok(&toolbox, &options(&input));

            let info = VideoInfo::probe(&toolbox.ffprobe, &output).expect("analizar");
            assert_eq!((info.width, info.height), (128, 96));
            let pts = video_pts(&toolbox, &output);
            assert_eq!(pts.len(), video_pts(&toolbox, &input).len());
            assert!(
                pts.windows(2)
                    .all(|pair| pair[1] - pair[0] == pts[1] - pts[0]),
                "{pts:?}"
            );
            assert!(
                AudioInfo::probe(&toolbox.ffprobe, &output)
                    .expect("analizar")
                    .is_some()
            );
            assert_eq!(fs::read(&input).expect("leer"), original);
            assert_eq!(entries(tmp.path()).len(), 2);
        }

        /// Genera un MP4 de `seconds` sin audio, con el filtro `filter`.
        fn silent_video(toolbox: &Toolbox, dir: &Path, seconds: &str, filter: &str) -> PathBuf {
            ffmpeg(
                toolbox,
                dir,
                &[
                    "-f",
                    "lavfi",
                    "-i",
                    "testsrc2=s=64x48:r=25",
                    "-t",
                    seconds,
                    "-vf",
                    filter,
                    "-pix_fmt",
                    "yuv420p",
                    "-c:v",
                    "libx264",
                    "-preset",
                    "ultrafast",
                    "mudo.mp4",
                ],
            );
            dir.join("mudo.mp4")
        }

        #[test]
        #[ignore = "requiere ffmpeg en el PATH"]
        fn restaura_sin_audio() {
            let toolbox = toolbox();
            let tmp = tempfile::tempdir().expect("directorio temporal");
            let input = silent_video(&toolbox, tmp.path(), "7", "null");

            let (output, warnings) = restore_ok(&toolbox, &options(&input));

            assert_eq!(video_pts(&toolbox, &output).len(), 175);
            assert_eq!(
                AudioInfo::probe(&toolbox.ffprobe, &output).expect("analizar"),
                None
            );
            assert!(
                warnings.iter().any(|warning| warning.contains("audio")),
                "{warnings:?}"
            );
        }

        #[test]
        #[ignore = "requiere ffmpeg en el PATH"]
        fn un_video_girado_intercambia_las_dimensiones() {
            let toolbox = toolbox();
            let tmp = tempfile::tempdir().expect("directorio temporal");
            silent_video(&toolbox, tmp.path(), "3", "null");
            ffmpeg(
                &toolbox,
                tmp.path(),
                &[
                    "-display_rotation",
                    "90",
                    "-i",
                    "mudo.mp4",
                    "-c",
                    "copy",
                    "girado.mp4",
                ],
            );

            let (output, _) = restore_ok(&toolbox, &options(&tmp.path().join("girado.mp4")));

            let info = VideoInfo::probe(&toolbox.ffprobe, &output).expect("analizar");
            assert_eq!((info.width, info.height), (96, 128));
        }

        #[test]
        #[ignore = "requiere ffmpeg en el PATH"]
        fn conserva_la_relacion_de_aspecto_del_pixel() {
            let toolbox = toolbox();
            let tmp = tempfile::tempdir().expect("directorio temporal");
            let input = silent_video(&toolbox, tmp.path(), "3", "setsar=16/15");

            let (output, _) = restore_ok(&toolbox, &options(&input));

            let info = VideoInfo::probe(&toolbox.ffprobe, &output).expect("analizar");
            assert_eq!(info.sample_aspect_ratio, Some((16, 15)));
        }

        #[test]
        #[ignore = "requiere ffmpeg en el PATH"]
        fn cancelar_no_deja_restos() {
            let toolbox = toolbox();
            let tmp = tempfile::tempdir().expect("directorio temporal");
            let input = silent_video(&toolbox, tmp.path(), "7", "null");
            let cancel = AtomicBool::new(false);

            let error = run(&toolbox, &options(&input), &cancel, &mut |event| {
                if let Event::Progress(progress) = event
                    && progress.chunk >= 2
                {
                    cancel.store(true, Ordering::Relaxed);
                }
            })
            .expect_err("debe cancelarse");

            assert!(is_cancelled(&error), "{error:#}");
            assert_eq!(entries(tmp.path()), [OsString::from("mudo.mp4")]);
        }

        #[cfg(unix)]
        #[test]
        #[ignore = "requiere ffmpeg en el PATH"]
        fn con_ia_simulada_duplica_los_fotogramas() {
            use crate::ai::tests::simulados::{Fake, Fixture};

            let fixture = Fixture::new(Fake::Good);
            let toolbox = Toolbox {
                ffprobe: toolbox().ffprobe,
                ..fixture.toolbox.clone()
            };
            let tmp = tempfile::tempdir().expect("directorio temporal");
            let input = silent_video(&toolbox, tmp.path(), "3", "null");
            let options = Options {
                chunk_seconds: 1,
                double_fps: true,
                use_ai: true,
                ..options(&input)
            };

            let (output, warnings) = restore_ok(&toolbox, &options);

            let info = VideoInfo::probe(&toolbox.ffprobe, &output).expect("analizar");
            assert_eq!(video_pts(&toolbox, &output).len(), 150);
            assert_eq!(info.fps, FrameRate::new(50, 1).expect("fps válido"));
            assert!((info.duration - 3.0).abs() < 0.05, "{}", info.duration);
            assert!(
                !warnings.iter().any(|warning| warning.contains("lanczos")),
                "{warnings:?}"
            );
        }
    }
}
