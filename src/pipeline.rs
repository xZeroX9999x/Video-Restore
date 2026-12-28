//! Orquestación de la restauración completa de un vídeo.
//!
//! Cada pista de audio se restaura entera y el vídeo por segmentos, que al final
//! se unen sin recodificar, junto con los subtítulos de la entrada y los sueltos
//! (`.srt`, `.ass`, `.ssa` y `.sub`) que la acompañen. No imprime nada: informa
//! mediante [`Event`], de modo que sirve tanto a la línea de órdenes como a una
//! interfaz gráfica.
//!
//! Los segmentos terminados se guardan (ver [`crate::resume`]), de modo que
//! repetir una restauración interrumpida continúa donde se quedó.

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
use crate::fonts::{self, Font};
pub use crate::resume::SavedJob;
use crate::resume::{self, Details, Identity, Segment, WorkDir};
use crate::sidecar::{self, Format, Sidecar};
use crate::tools::{self, Cancelled, Toolbox};
use crate::tracks::{self, Container, Source, Subtitle, Tags};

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

/// A partir de cuánto se informa de la verificación de lo guardado.
const VERIFY_NOTICE: Duration = Duration::from_secs(1);

/// Opciones de una restauración.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Options {
    /// Vídeo que restaurar.
    pub input: PathBuf,
    /// Archivo de salida, cuya extensión decide el formato; si falta,
    /// `<nombre>_restaurado` junto al original, con la de [`Options::container`].
    pub output: Option<PathBuf>,
    /// Formato de la salida cuando `output` es `None`.
    pub container: Container,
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
    /// Descartar el trabajo guardado de estas opciones y empezar de cero.
    pub restart: bool,
    /// Codificar por hardware si hay un encoder utilizable.
    pub hardware: bool,
}

impl Options {
    /// Opciones por defecto para `input`.
    pub fn new(input: impl Into<PathBuf>) -> Self {
        Self {
            input: input.into(),
            output: None,
            container: Container::Mp4,
            preset: Preset::Aggressive,
            upscale: Upscale::X2,
            double_fps: false,
            codec: Codec::H264,
            chunk_seconds: 30,
            work_dir: None,
            use_ai: true,
            restart: false,
            hardware: true,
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
    /// Se reutilizan los segmentos de una ejecución anterior.
    Resumed {
        /// Segmentos ya terminados.
        done: usize,
        /// Número de segmentos previstos.
        chunks: usize,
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
    /// Comprobación de los segmentos guardados.
    Verify,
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
            Phase::Verify => "verificación",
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
/// Nunca sobrescribe un archivo existente. Los temporales se borran al terminar.
/// Si hay un error o se cancela y ya hay algún segmento terminado, el trabajo se
/// conserva y repetir la llamada lo continúa (ver [`saved_job`]).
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

/// Trabajo guardado de una restauración sin terminar con estas opciones, si lo
/// hay. Es rápido: no verifica los segmentos.
pub fn saved_job(options: &Options) -> Option<SavedJob> {
    let (parent, identity) = job_location(options).ok()?;
    resume::saved(&parent, &identity)
}

/// Borra el trabajo guardado con estas opciones; no hace nada si no lo hay.
///
/// # Errores
///
/// Falla si la entrada no se puede abrir, si el trabajo está en uso o si no se
/// puede borrar.
pub fn discard_job(options: &Options) -> anyhow::Result<()> {
    let (parent, identity) = job_location(options)?;
    resume::discard(&parent, &identity)
}

/// Dónde se guarda el trabajo de `options` y con qué identidad.
fn job_location(options: &Options) -> anyhow::Result<(PathBuf, Identity)> {
    let input = validate_input(&options.input)?;
    let output = match &options.output {
        Some(output) => absolute(output)?,
        None => input.clone(),
    };
    let parent = work_parent(options, &output)?;
    Ok((parent, Identity::new(&input, options)?))
}

/// Carpeta en la que se crea la de trabajo.
fn work_parent(options: &Options, output: &Path) -> anyhow::Result<PathBuf> {
    match &options.work_dir {
        Some(dir) => absolute(dir),
        None => output
            .parent()
            .map(Path::to_path_buf)
            .context("la salida no tiene carpeta"),
    }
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
    let output = resolve_output(&input, options.output.as_deref(), options.container)?;
    let container = if has_extension(&output, "mkv") {
        Container::Mkv
    } else {
        Container::Mp4
    };

    let mut reporter = Reporter::new(on_event);
    reporter.phase(Phase::Analyze, 0.0);
    // Antes de procesar nada: describe la entrada tal como estaba al empezar.
    let identity = Identity::new(&input, options)?;
    let info = VideoInfo::probe(&toolbox.ffprobe, &input)?;
    let (audio_infos, audio_warnings) =
        audio_tracks(AudioInfo::probe_all(&toolbox.ffprobe, &input)?)?;
    // Sin subtítulos la restauración sigue sirviendo.
    let (mut found_subtitles, probe_warning) =
        match tracks::probe_subtitles(&toolbox.ffprobe, &input) {
            Ok(found) => (found, None),
            Err(error) => {
                let warning = format!(
                    "no se pudieron analizar los subtítulos de la entrada y no se incluirán: \
                     {error:#}"
                );
                (Vec::new(), Some(warning))
            }
        };
    let (sidecars, sidecar_warnings) = sidecar::find(&input);
    let size = filters::output_size(info.width, info.height, options.upscale)?;
    let chunks = chunker::plan(&info, options.chunk_seconds)?;
    check(cancel)?;

    let ai = detect_ai(toolbox, options, info.fps, &mut reporter);
    check(cancel)?;
    let fps = match ai.rife {
        Some(_) => FrameRate::new(info.fps.num().saturating_mul(2), info.fps.den())?,
        None => info.fps,
    };
    let encoder = encoder::detect(
        &toolbox.ffmpeg,
        &toolbox.ffprobe,
        options.codec,
        size,
        fps,
        options.hardware,
    )?;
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
    // Antes de las horas de trabajo, para poder cancelar y cambiar la salida.
    for warning in probe_warning
        .iter()
        .chain(&sidecar_warnings)
        .chain(&audio_warnings)
    {
        reporter.warn(warning.as_str());
    }

    let parent = work_parent(options, &output)?;
    let work_dir = WorkDir::open(&parent, &identity, options.restart)?;
    work_dir.bind(
        &identity,
        &Details {
            encoder: encoder.ffmpeg_name(),
            sr: ai.sr.as_ref().map_or("lanczos", |sr| sr.model().name()),
            interpolation: ai.rife.is_some(),
            chunks: chunks.len(),
            size,
            fps,
        },
    )?;
    let work = Work {
        toolbox,
        options,
        cancel,
        input: &input,
        dir: work_dir.path(),
        progress: work_dir.path().join("progreso.txt"),
        info,
        size,
        fps,
        encoder,
    };

    let verifying = Instant::now();
    let saved = work_dir.verify_segments(
        &toolbox.ffprobe,
        &chunks,
        if ai.rife.is_some() { 2 } else { 1 },
        size,
        cancel,
        &mut |number, total| {
            if verifying.elapsed() >= VERIFY_NOTICE {
                reporter.phase(Phase::Verify, ratio(number as u64, total as u64));
            }
        },
    )?;
    if !saved.is_empty() {
        reporter.resume(done_fraction(&chunks, &saved));
        reporter.emit(Event::Resumed {
            done: saved.len(),
            chunks: chunks.len(),
        });
    }

    // Después de `verify_segments`, que borra las copias anteriores.
    add_sidecars(
        &toolbox.ffprobe,
        &sidecars,
        work_dir.path(),
        &mut found_subtitles,
        &mut reporter,
    );
    let subtitles = tracks::plan_subtitles(&found_subtitles, container);
    for warning in &subtitles.warnings {
        reporter.warn(warning.as_str());
    }
    // Solo MKV admite adjuntos.
    let (attached_fonts, original_attachments) = if container == Container::Mkv {
        add_fonts(
            &toolbox.ffprobe,
            &input,
            work_dir.path(),
            &subtitles.kept,
            &mut reporter,
        )
    } else {
        (Vec::new(), 0)
    };
    check(cancel)?;

    if audio_infos.is_empty() {
        reporter.warn("la entrada no tiene audio; la salida tampoco lo tendrá");
    }
    let mut audio: Vec<(PathBuf, Tags)> = Vec::with_capacity(audio_infos.len());
    for (number, info) in audio_infos.iter().enumerate() {
        check(cancel)?;
        let restored = work_dir
            .saved_audio(&toolbox.ffprobe, info.position, cancel)
            .and_then(|saved| match saved {
                Some(saved) => Ok(saved),
                None => work.restore_audio(info, (number, audio_infos.len()), &mut reporter),
            });
        match restored {
            Ok(path) => audio.push((path, info.tags.clone())),
            // Solo se puede prescindir de las pistas adicionales.
            Err(error) if info.position == 0 || is_cancelled(&error) => return Err(error),
            Err(error) => {
                check(cancel)?;
                reporter.warn(format!(
                    "se omite la pista de audio {}: {error:#}",
                    info.position + 1
                ));
            }
        }
    }
    ensure_default_audio(&mut audio);
    check(cancel)?;

    let (segments, frames) = work.encode_segments(&chunks, &ai, &saved, &mut reporter)?;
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

    let mut included = Tracks {
        container,
        audio: &audio,
        subtitles: &subtitles.kept,
        attachments: subtitles.attachments,
        fonts: &attached_fonts,
        original_attachments,
    };
    // Si la unión falla, se prescinde primero de las fuentes y después de los
    // subtítulos.
    let assembled = loop {
        let error = match work.assemble(&segments, included, &mut reporter) {
            Ok(assembled) => break assembled,
            Err(error) if is_cancelled(&error) => return Err(error),
            Err(error) => error,
        };
        check(cancel)?;
        if !included.fonts.is_empty() {
            reporter.warn(format!("no se pudieron incluir las fuentes: {error:#}"));
            included.fonts = &[];
        } else if !included.subtitles.is_empty() {
            reporter.warn(format!("no se pudieron incluir los subtítulos: {error:#}"));
            included.subtitles = &[];
            included.attachments = false;
        } else {
            return Err(error);
        }
    };
    check(cancel)?;

    // En MKV la duración es la del contenedor, que incluye el audio y los
    // subtítulos; estos pueden alargarla sin límite conocido.
    let longest = match container {
        Container::Mkv if !included.subtitles.is_empty() => f64::INFINITY,
        Container::Mkv => {
            let mut longest = video_seconds;
            for (path, _) in included.audio {
                longest = longest.max(container_seconds(&toolbox.ffprobe, path)?);
            }
            longest
        }
        Container::Mp4 => video_seconds,
    };
    verify(&toolbox.ffprobe, &assembled, size, (video_seconds, longest))?;
    verify_tracks(&toolbox.ffprobe, &assembled, included)?;
    check(cancel)?;

    // El nombre por defecto se vuelve a elegir: pudo ocuparse entretanto.
    let output = resolve_output(&input, options.output.as_deref(), options.container)?;
    move_file(&assembled, &output)?;
    work_dir.complete();
    Ok(output)
}

/// Copia en `dir` los subtítulos sueltos utilizables y los añade a `subtitles`.
fn add_sidecars(
    ffprobe: &Path,
    sidecars: &[Sidecar],
    dir: &Path,
    subtitles: &mut Vec<Subtitle>,
    reporter: &mut Reporter<'_>,
) {
    for (index, sidecar) in sidecars.iter().enumerate() {
        // Un archivo puede tener varios subtítulos (VobSub).
        let prepared = sidecar::prepare(sidecar, dir, index).and_then(|assumed| {
            let tracks = if sidecar.format == Format::VobSub {
                sidecar::vobsub_tracks(ffprobe, sidecar, dir, index)?
            } else {
                vec![sidecar.tags.clone()]
            };
            Ok((assumed, tracks))
        });
        match prepared {
            Ok((assumed, tracks)) => {
                let name = sidecar.name();
                if assumed {
                    reporter.warn(format!("{name} no está en UTF-8; se lee como Windows-1252"));
                }
                subtitles.extend(
                    tracks
                        .into_iter()
                        .enumerate()
                        .map(|(stream, tags)| Subtitle {
                            source: Source::File {
                                index,
                                format: sidecar.format,
                                name: name.clone(),
                                stream,
                            },
                            codec: sidecar.format.codec().to_string(),
                            tags,
                        }),
                );
            }
            Err(error) => reporter.warn(format!("se omite un subtítulo: {error:#}")),
        }
    }
}

/// Copia en `dir` las fuentes de la carpeta del vídeo y sus subcarpetas que usan
/// los `.ass` y `.ssa` sueltos incluidos y que este no lleve ya adjuntas.
///
/// Devuelve las copias, con su original, y cuántos adjuntos tiene la entrada
/// (cero si no hay copias).
fn add_fonts(
    ffprobe: &Path,
    input: &Path,
    dir: &Path,
    subtitles: &[(Subtitle, &'static str)],
    reporter: &mut Reporter<'_>,
) -> (Vec<(PathBuf, Font)>, usize) {
    let none = (Vec::new(), 0);
    let mut wanted: Vec<String> = Vec::new();
    for (subtitle, _) in subtitles {
        let Source::File {
            index,
            format: format @ (Format::Ass | Format::Ssa),
            name,
            ..
        } = &subtitle.source
        else {
            continue;
        };
        match fs::read_to_string(dir.join(resume::subtitle_name(*index, *format))) {
            Ok(text) => {
                for font in fonts::used(&text) {
                    let key = fonts::normalize(&font);
                    if wanted.iter().all(|other| fonts::normalize(other) != key) {
                        wanted.push(font);
                    }
                }
            }
            Err(error) => {
                reporter.warn(format!(
                    "no se pudieron leer las fuentes de {name}: {error}"
                ));
            }
        }
    }
    let Some(folder) = input.parent().filter(|_| !wanted.is_empty()) else {
        return none;
    };
    let entries = "stream=index:stream_tags=filename";
    let attached: Vec<Option<String>> = match tools::probe_streams(ffprobe, input, "t", entries) {
        Ok(streams) => streams
            .iter()
            .map(|entries| {
                entries
                    .get("stream.TAG:filename")
                    .map(|name| name.to_lowercase())
            })
            .collect(),
        Err(error) => {
            reporter.warn(format!(
                "no se pudieron analizar los adjuntos y no se incluirán fuentes: {error:#}"
            ));
            return none;
        }
    };

    let search = fonts::find(folder, &wanted);
    if !search.missing.is_empty() {
        let partial = if search.truncated {
            " (la carpeta tiene demasiados archivos y no se revisó entera)"
        } else {
            ""
        };
        reporter.warn(format!(
            "fuentes que usan los .ass o .ssa y no están en la carpeta del vídeo ni en sus \
             subcarpetas: {}; si no están instaladas ni dentro del vídeo, se verá otra \
             letra{partial}",
            search.missing.join(", ")
        ));
    }
    let mut copies = Vec::new();
    let new = search.fonts.into_iter().filter(|font| {
        let name = Some(font.file_name().to_lowercase());
        !attached.contains(&name)
    });
    for (index, font) in new.enumerate() {
        let copy = dir.join(resume::font_name(index, font.extension));
        // Sin `fs::copy`, que copiaría también el permiso de solo lectura.
        let copied = File::open(&font.path).and_then(|mut source| {
            File::create(&copy).and_then(|mut target| io::copy(&mut source, &mut target))
        });
        match copied {
            Ok(_) => copies.push((copy, font)),
            Err(error) => {
                reporter.warn(format!("se omite la fuente {}: {error}", font.file_name()))
            }
        }
    }
    if copies.is_empty() {
        return none;
    }
    (copies, attached.len())
}

/// Separa las pistas de audio utilizables de los avisos de las que no lo son.
///
/// # Errores
///
/// Falla si la que no sirve es la primera.
fn audio_tracks(
    probed: Vec<anyhow::Result<AudioInfo>>,
) -> anyhow::Result<(Vec<AudioInfo>, Vec<String>)> {
    let mut tracks = Vec::new();
    let mut warnings = Vec::new();
    for (position, track) in probed.into_iter().enumerate() {
        match track {
            Ok(info) => tracks.push(info),
            Err(error) if position == 0 => return Err(error),
            Err(error) => warnings.push(format!("se omite una pista de audio: {error:#}")),
        }
    }
    Ok((tracks, warnings))
}

/// Marca la primera pista de audio como predeterminada si ninguna lo es.
fn ensure_default_audio(audio: &mut [(PathBuf, Tags)]) {
    if audio
        .iter()
        .any(|(_, tags)| tags.flags.contains(&"default"))
    {
        return;
    }
    if let Some((_, tags)) = audio.first_mut() {
        tags.flags.insert(0, "default");
    }
}

/// Lo que acompaña al vídeo en la salida.
#[derive(Debug, Clone, Copy)]
struct Tracks<'a> {
    container: Container,
    /// Audios restaurados, con los metadatos de su pista original.
    audio: &'a [(PathBuf, Tags)],
    /// Subtítulos incluidos, con su códec de salida.
    subtitles: &'a [(Subtitle, &'static str)],
    /// Copiar los adjuntos de la entrada.
    attachments: bool,
    /// Copias de las fuentes sueltas que se adjuntan, con su original.
    fonts: &'a [(PathBuf, Font)],
    /// Adjuntos de la entrada; solo se cuentan si hay fuentes sueltas.
    original_attachments: usize,
}

impl Tracks<'_> {
    /// Adjuntos de la entrada que se copian.
    fn copied_attachments(&self) -> usize {
        if self.attachments {
            self.original_attachments
        } else {
            0
        }
    }
}

/// Parte del vídeo que cubren los segmentos guardados.
fn done_fraction(chunks: &[Chunk], saved: &[Segment]) -> f64 {
    if saved.last().is_some_and(|segment| segment.end) {
        return 1.0;
    }
    let done = chunks.iter().take(saved.len());
    ratio(
        done.map(|chunk| chunk.frames).sum(),
        chunks.iter().map(|chunk| chunk.frames).sum(),
    )
}

/// Datos comunes de una restauración en curso.
struct Work<'a> {
    toolbox: &'a Toolbox,
    options: &'a Options,
    cancel: &'a AtomicBool,
    input: &'a Path,
    /// Carpeta de trabajo.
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

    /// Mide y restaura una pista de audio; devuelve el archivo creado.
    ///
    /// `track` es su número, desde cero, y cuántas se restauran.
    fn restore_audio(
        &self,
        audio_info: &AudioInfo,
        track: (usize, usize),
        reporter: &mut Reporter<'_>,
    ) -> anyhow::Result<PathBuf> {
        let preset = self.options.preset;
        let position = audio_info.position;
        let overall = |fraction: f64| (track.0 as f64 + fraction) / track.1 as f64;
        reporter.phase(Phase::Audio, overall(0.0));
        let loudness = audio::measure(
            &self.toolbox.ffmpeg,
            self.input,
            position,
            preset,
            audio_info.channels,
            self.cancel,
        )?;
        let chain = audio::restore_chain(preset, audio_info.channels, loudness.as_ref());

        let partial = self.dir.join(resume::AUDIO_PARTIAL);
        let mut command = self.ffmpeg();
        command
            .arg("-i")
            .arg(self.input)
            .args(["-map", &format!("0:a:{position}")])
            .args(["-vn", "-sn", "-dn", "-af", &chain])
            .args(audio::encode_args(audio_info.channels))
            .arg(&partial);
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
                reporter.phase(Phase::Audio, overall(0.5 + fraction / 2.0));
            },
        )
        .context("falló la restauración del audio")?;
        // Un `ffmpeg` interrumpido puede acabar bien con un archivo a medias.
        check(self.cancel)?;
        let output = self.dir.join(resume::audio_name(position));
        resume::commit(&partial, &output)?;
        Ok(output)
    }

    /// Codifica los segmentos que faltan tras los `saved`; devuelve los nombres
    /// de todos y el total de fotogramas.
    fn encode_segments(
        &self,
        chunks: &[Chunk],
        ai: &Ai,
        saved: &[Segment],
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
        let mut before: u64 = chunks
            .iter()
            .take(saved.len())
            .map(|chunk| chunk.frames)
            .sum();
        let mut segments: Vec<String> = saved.iter().map(|segment| segment.name()).collect();
        let mut frames: u64 = saved.iter().map(|segment| segment.frames).sum();
        let finished = saved.last().is_some_and(|segment| segment.end);
        let pending = if finished { chunks.len() } else { saved.len() };
        reporter.segments_started = Some(Instant::now());
        // Cabeceras del primer segmento del trabajo; solo con MediaCodec.
        let mut headers: Option<String> = None;

        for &chunk in chunks.iter().skip(pending) {
            check(self.cancel)?;
            let partial = self.dir.join(resume::partial_name(chunk.index));
            let position = Position {
                number: chunk.index + 1,
                before,
                frames: chunk.frames,
                total,
                active,
            };
            let (encoded, end) = self
                .encode_segment(chunk, &engines, &partial, position, reporter)
                .with_context(|| {
                    format!("falló el segmento {} de {}", chunk.index + 1, chunks.len())
                })?;
            // Un `ffmpeg` interrumpido puede acabar bien con menos fotogramas.
            check(self.cancel)?;
            if encoded > 0 {
                // Con cabeceras distintas, la unión sin recodificar corrompe el vídeo.
                if self.encoder.is_mediacodec()
                    && let Some(first) = segments.first()
                {
                    let expected = match headers.take() {
                        Some(expected) => expected,
                        None => {
                            encoder::extradata_hash(&self.toolbox.ffprobe, &self.dir.join(first))?
                        }
                    };
                    if encoder::extradata_hash(&self.toolbox.ffprobe, &partial)? != expected {
                        anyhow::bail!(
                            "el codificador por hardware cambió las cabeceras en el segmento {}; \
                             repite con --no-hw --restart para usar la CPU",
                            chunk.index + 1
                        );
                    }
                    headers = Some(expected);
                }
                let segment = Segment {
                    index: chunk.index,
                    frames: encoded,
                    end: end || chunk.is_last,
                };
                let name = segment.name();
                resume::commit(&partial, &self.dir.join(&name))?;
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
            .args(self.encoder.quality_args(self.size, self.fps))
            .args(["-pix_fmt", self.encoder.pix_fmt()]);
        if self.encoder.codec() == Codec::Hevc {
            command.args(["-tag:v", "hvc1"]);
        }
        // Sin `-r`, para no alterar el número de fotogramas. La escala de tiempo
        // del MP4 hace que la unión dé instantes exactos.
        command
            .args(["-fps_mode", "passthrough", "-video_track_timescale"])
            .arg(self.fps.num().to_string());
        // MediaCodec puede perder fotogramas sin dar error: se anotan los que
        // le entran, uno por línea.
        let stats = self
            .encoder
            .is_mediacodec()
            .then(|| self.dir.join(resume::ENCODER_STATS));
        if let Some(stats) = &stats {
            // El del segmento anterior; que no exista es lo normal.
            let _ = fs::remove_file(stats);
            command
                .arg("-stats_enc_pre")
                .arg(stats)
                .args(["-stats_enc_pre_fmt", "{n}"]);
        }
        command.arg(output);

        reporter.segment(position, Phase::Encode, 0.0);
        let (encoded, _) = tools::run_with_progress(
            command,
            &self.progress,
            "frame",
            self.cancel,
            ENCODE_STALL,
            &mut |done| reporter.segment(position, Phase::Encode, ratio(done, expected)),
        )?;
        // Al cancelar faltan fotogramas sin que sea culpa del codificador.
        if let Some(stats) = &stats
            && !self.cancel.load(Ordering::Relaxed)
        {
            let entered =
                fs::read(stats).with_context(|| format!("no se pudo leer {}", stats.display()))?;
            check_frames(&entered, encoded)?;
        }

        // Sin IA, dar menos fotogramas de los pedidos indica el final.
        let short = !position.active.any() && encoded < chunk.frames;
        Ok((encoded, end || short))
    }

    /// Une los segmentos, el audio y los subtítulos sin recodificar (salvo los
    /// subtítulos que deban convertirse).
    fn assemble(
        &self,
        segments: &[String],
        tracks: Tracks<'_>,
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

        let output = self
            .dir
            .join(format!("salida.{}", tracks.container.extension()));
        let mut command = self.ffmpeg();
        command
            .current_dir(self.dir)
            .args(["-f", "concat", "-safe", "0", "-i", "lista.txt"]);
        for (path, _) in tracks.audio {
            command.arg("-i").arg(path);
        }
        // Una entrada por archivo suelto, aunque aporte varios subtítulos.
        let mut files: Vec<usize> = Vec::new();
        for (subtitle, _) in tracks.subtitles {
            if let Source::File { index, format, .. } = &subtitle.source
                && !files.contains(index)
            {
                // `-seek_timestamp 1` conserva sus tiempos: sin él, `ffmpeg`
                // puede restarles el instante del primer texto.
                command.args(["-seek_timestamp", "1"]);
                // Solo se usa si el MicroDVD no indica los suyos.
                if *format == Format::MicroDvd {
                    command.arg("-subfps").arg(self.info.fps.to_string());
                }
                let copy = match format {
                    Format::VobSub => resume::subtitle_index_name(*index),
                    _ => resume::subtitle_name(*index, *format),
                };
                command
                    .args(["-f", format.demuxer(), "-i"])
                    .arg(self.dir.join(copy));
                files.push(*index);
            }
        }
        // La entrada original aporta sus subtítulos, metadatos y capítulos.
        command.arg("-i").arg(self.input).args(["-map", "0:v:0"]);
        for input in 1..=tracks.audio.len() {
            command.args(["-map", &format!("{input}:a:0")]);
        }
        let original = (tracks.audio.len() + files.len() + 1).to_string();
        for (subtitle, _) in tracks.subtitles {
            let map = match &subtitle.source {
                Source::Embedded(position) => format!("{original}:s:{position}"),
                Source::File { index, stream, .. } => {
                    // Todos los archivos se han añadido arriba.
                    let before = files.iter().take_while(|&file| file != index).count();
                    format!("{}:s:{stream}", tracks.audio.len() + 1 + before)
                }
            };
            command.args(["-map", &map]);
        }
        if tracks.attachments {
            command.args(["-map", &format!("{original}:t?")]);
        }
        command.args(["-c", "copy"]);
        for (index, &(_, codec)) in tracks.subtitles.iter().enumerate() {
            if codec != "copy" {
                command.arg(format!("-c:s:{index}")).arg(codec);
            }
        }
        command
            .args(["-map_metadata", &original])
            // Los fotogramas ya están girados.
            .args(["-metadata:s:v:0", "rotate="])
            // Al fijar las marcas de otras pistas, `ffmpeg` no pone ninguna.
            .args(["-disposition:v:0", "default"]);
        for (index, (_, tags)) in tracks.audio.iter().enumerate() {
            command.args(tags.output_args('a', index));
        }
        for (index, (subtitle, _)) in tracks.subtitles.iter().enumerate() {
            command.args(subtitle.tags.output_args('s', index));
        }
        // Los adjuntos nuevos van detrás de los copiados de la entrada.
        for (index, (copy, font)) in (tracks.copied_attachments()..).zip(tracks.fonts) {
            command
                .arg("-attach")
                .arg(copy)
                .arg(format!("-metadata:s:t:{index}"))
                .arg(format!("mimetype={}", font.mimetype()))
                .arg(format!("-metadata:s:t:{index}"))
                .arg(format!("filename={}", font.file_name()));
        }
        if tracks.container == Container::Mp4 {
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

/// Comprueba que hayan salido todos los fotogramas que entraron al codificador,
/// anotados uno por línea en `stats`.
fn check_frames(stats: &[u8], encoded: u64) -> anyhow::Result<()> {
    let entered = stats.iter().filter(|&&byte| byte == b'\n').count() as u64;
    if encoded < entered {
        anyhow::bail!(
            "el codificador por hardware perdió fotogramas ({} de {entered}); \
             repite con --no-hw --restart para usar la CPU",
            entered - encoded
        );
    }
    Ok(())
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
///
/// `base` es lo que ya estaba hecho al empezar esta sesión, a la que
/// corresponde `elapsed`.
fn estimate_eta(elapsed: Duration, fraction: f64, base: f64) -> Option<Duration> {
    let advanced = fraction - base;
    if advanced < 0.01 || elapsed < Duration::from_secs(5) {
        return None;
    }
    let remaining = elapsed.as_secs_f64() * (1.0 - fraction).max(0.0) / advanced;
    Duration::try_from_secs_f64(remaining).ok()
}

/// Emite los eventos y lleva la cuenta del avance.
struct Reporter<'a> {
    on_event: &'a mut dyn FnMut(Event),
    started: Instant,
    segments_started: Option<Instant>,
    chunks: usize,
    total: f64,
    /// Avance que ya estaba hecho al empezar.
    base: f64,
}

impl<'a> Reporter<'a> {
    fn new(on_event: &'a mut dyn FnMut(Event)) -> Self {
        Self {
            on_event,
            started: Instant::now(),
            segments_started: None,
            chunks: 0,
            total: 0.0,
            base: 0.0,
        }
    }

    /// Parte del vídeo ya hecha por ejecuciones anteriores.
    fn resume(&mut self, fraction: f64) {
        self.base = fraction;
        self.total = fraction;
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
            .and_then(|start| estimate_eta(start.elapsed(), self.total, self.base));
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
/// `<nombre>_restaurado.mp4`, `<nombre>_restaurado_2.mp4`... (o `.mkv`, según
/// `container`).
fn resolve_output(
    input: &Path,
    explicit: Option<&Path>,
    container: Container,
) -> anyhow::Result<PathBuf> {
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
        name.push(".");
        name.push(container.extension());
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

/// Comprueba que el resultado tenga las pistas de audio y subtítulos previstas.
fn verify_tracks(ffprobe: &Path, file: &Path, tracks: Tracks<'_>) -> anyhow::Result<()> {
    for (selector, name, expected) in [
        ("a", "audio", tracks.audio.len()),
        ("s", "subtítulos", tracks.subtitles.len()),
    ] {
        let found = tools::probe_streams(ffprobe, file, selector, "stream=index")
            .context("no se pudo verificar el resultado")?
            .len();
        if found != expected {
            anyhow::bail!("el resultado tiene {found} pistas de {name} en lugar de {expected}");
        }
    }
    let expected = tracks.fonts.len() + tracks.copied_attachments();
    if expected > 0 {
        let found = tools::probe_streams(ffprobe, file, "t", "stream=index")
            .context("no se pudo verificar el resultado")?
            .len();
        if found < expected {
            anyhow::bail!("el resultado tiene {found} adjuntos en lugar de {expected}");
        }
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
            let output = resolve_output(&input, None, Container::Mp4).expect("salida");

            assert_eq!(output, tmp.path().join(expected));
            touch(&output);
        }
        // Cada formato numera por su cuenta.
        for expected in ["peli.vieja_restaurado.mkv", "peli.vieja_restaurado_2.mkv"] {
            let output = resolve_output(&input, None, Container::Mkv).expect("salida");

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

        // La extensión explícita manda sobre el formato elegido.
        let resolve =
            |name: &str| resolve_output(&input, Some(&tmp.path().join(name)), Container::Mp4);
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

        assert_eq!(estimate_eta(seconds(60), 0.25, 0.0), Some(seconds(180)));
        assert_eq!(estimate_eta(seconds(60), 1.0, 0.0), Some(seconds(0)));
        assert_eq!(estimate_eta(seconds(4), 0.5, 0.0), None);
        assert_eq!(estimate_eta(seconds(60), 0.009, 0.0), None);
        // Al reanudar solo cuenta lo avanzado en la sesión.
        assert_eq!(estimate_eta(seconds(60), 0.75, 0.5), Some(seconds(60)));
        assert_eq!(estimate_eta(seconds(60), 0.505, 0.5), None);
    }

    #[test]
    fn reconoce_la_cancelacion_con_contexto() {
        let error = anyhow::Error::from(Cancelled).context("segmento");
        assert!(is_cancelled(&error));
        assert!(is_cancelled(&anyhow::anyhow!("fallo").context(Cancelled)));
        assert!(!is_cancelled(&anyhow::anyhow!("fallo")));
    }

    #[test]
    fn solo_la_primera_pista_de_audio_es_imprescindible() {
        let info = |position| AudioInfo {
            position,
            tags: Tags::default(),
            codec: "aac".to_string(),
            sample_rate: 48000,
            channels: 2,
        };

        let (tracks, warnings) =
            audio_tracks(vec![Ok(info(0)), Err(anyhow::anyhow!("rota")), Ok(info(2))])
                .expect("la primera sirve");

        assert_eq!(tracks, [info(0), info(2)]);
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(audio_tracks(vec![Err(anyhow::anyhow!("rota")), Ok(info(1))]).is_err());
    }

    #[test]
    fn siempre_hay_un_audio_predeterminado() {
        let track = |flags: &[&'static str]| {
            let tags = Tags {
                flags: flags.to_vec(),
                ..Tags::default()
            };
            (PathBuf::new(), tags)
        };

        let mut none = [track(&["comment"]), track(&[])];
        ensure_default_audio(&mut none);
        assert_eq!(none, [track(&["default", "comment"]), track(&[])]);

        let mut second = [track(&[]), track(&["default"])];
        ensure_default_audio(&mut second);
        assert_eq!(second, [track(&[]), track(&["default"])]);
    }

    #[test]
    fn detecta_los_fotogramas_perdidos_por_el_codificador() {
        assert!(check_frames(b"0\n1\n2\n", 3).is_ok());
        // Un segmento sin fotogramas de entrada es el final del vídeo.
        assert!(check_frames(b"", 0).is_ok());

        for (encoded, lost) in [(0, "(3 de 3)"), (2, "(1 de 3)")] {
            let error = check_frames(b"0\n1\n2\n", encoded)
                .expect_err("faltan fotogramas")
                .to_string();

            assert!(error.contains(lost), "{error}");
            assert!(error.contains("--no-hw --restart"), "{error}");
        }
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

        /// Restaura y cancela al empezar el segmento `chunk` (desde 1).
        fn interrupt(toolbox: &Toolbox, options: &Options, chunk: usize) {
            let cancel = AtomicBool::new(false);

            let error = run(toolbox, options, &cancel, &mut |event| {
                if let Event::Progress(progress) = event
                    && progress.chunk >= chunk
                {
                    cancel.store(true, Ordering::Relaxed);
                }
            })
            .expect_err("debe cancelarse");

            assert!(is_cancelled(&error), "{error:#}");
        }

        /// La única carpeta de trabajo que hay en `dir`.
        fn work_folder(dir: &Path) -> PathBuf {
            let folders: Vec<OsString> = entries(dir)
                .into_iter()
                .filter(|name| name.to_string_lossy().starts_with(".vidrestore-"))
                .collect();
            assert_eq!(folders.len(), 1, "{folders:?}");
            dir.join(&folders[0])
        }

        /// Lo que se ve de una reanudación.
        #[derive(Default)]
        struct Seen {
            resumed: Option<(usize, usize)>,
            first_fraction: Option<f64>,
            /// Fechas de `files` justo antes de unir.
            dates: Vec<std::time::SystemTime>,
        }

        fn dates(files: &[PathBuf]) -> Vec<std::time::SystemTime> {
            files
                .iter()
                .map(|file| {
                    fs::metadata(file)
                        .and_then(|metadata| metadata.modified())
                        .expect("fecha")
                })
                .collect()
        }

        fn watch(toolbox: &Toolbox, options: &Options, files: &[PathBuf]) -> (PathBuf, Seen) {
            let mut seen = Seen::default();
            let output = run(
                toolbox,
                options,
                &AtomicBool::new(false),
                &mut |event| match event {
                    Event::Resumed { done, chunks } => seen.resumed = Some((done, chunks)),
                    Event::Progress(progress) => {
                        if seen.resumed.is_some() {
                            seen.first_fraction.get_or_insert(progress.total_fraction);
                        }
                        if progress.phase == Phase::Assemble {
                            seen.dates = dates(files);
                        }
                    }
                    _ => {}
                },
            )
            .expect("restaurar");
            (output, seen)
        }

        #[test]
        #[ignore = "requiere ffmpeg en el PATH"]
        fn reanudar_da_el_mismo_resultado_sin_recodificar() {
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
                    "testsrc2=s=64x48:r=25",
                    "-f",
                    "lavfi",
                    "-t",
                    "7",
                    "-i",
                    "sine=f=440:r=44100",
                    "-c:v",
                    "ffv1",
                    "-c:a",
                    "pcm_s16le",
                    "entrada.mkv",
                ],
            );
            // La CPU, para comparar las salidas byte a byte.
            let options = Options {
                hardware: false,
                ..options(&tmp.path().join("entrada.mkv"))
            };
            let (reference, _) = restore_ok(&toolbox, &options);
            assert_eq!(saved_job(&options), None);

            interrupt(&toolbox, &options, 3);
            assert_eq!(saved_job(&options), Some(SavedJob { done: 2, chunks: 4 }));
            let folder = work_folder(tmp.path());
            let files = [
                "audio_00.m4a",
                "segmento_00000_50.mp4",
                "segmento_00001_50.mp4",
            ]
            .map(|name| folder.join(name));
            let before = dates(&files);

            let (output, seen) = watch(&toolbox, &options, &files);

            assert_eq!(seen.resumed, Some((2, 4)));
            assert!(seen.first_fraction.is_some_and(|f| f >= 100.0 / 175.0));
            assert_eq!(seen.dates, before);
            assert_eq!(
                fs::read(&output).expect("leer"),
                fs::read(&reference).expect("leer")
            );
            assert_eq!(entries(tmp.path()).len(), 3);
        }

        /// Genera `entrada.mkv`, de 7 s, con dos audios y dos subtítulos.
        fn multi_track(toolbox: &Toolbox, dir: &Path) -> PathBuf {
            fs::write(
                dir.join("textos.srt"),
                "1\n00:00:01,000 --> 00:00:02,000\nuno\n\n\
                 2\n00:00:05,500 --> 00:00:06,500\ndos\n",
            )
            .expect("escribir subtítulos");
            let inputs = "-f lavfi -t 7 -i testsrc2=s=64x48:r=25 \
                          -f lavfi -t 7 -i sine=f=440:r=44100 \
                          -f lavfi -t 5 -i sine=f=880:r=44100 \
                          -i textos.srt -i textos.srt";
            let outputs = "-map 0:v -map 1:a -map 2:a -map 3:s -map 4:s \
                           -c:v ffv1 -c:a pcm_s16le -c:s:0 srt -c:s:1 ass \
                           -metadata:s:a:0 language=spa -metadata:s:a:0 title=Castellano \
                           -metadata:s:a:1 language=eng \
                           -metadata:s:s:0 language=spa \
                           -metadata:s:s:1 language=eng -metadata:s:s:1 title=Estilos \
                           -disposition:a:0 default -disposition:a:1 comment \
                           -disposition:s:0 forced -disposition:s:1 0 \
                           entrada.mkv";
            let args: Vec<&str> = inputs
                .split_whitespace()
                .chain(outputs.split_whitespace())
                .collect();
            ffmpeg(toolbox, dir, &args);
            dir.join("entrada.mkv")
        }

        /// Códec y metadatos de los flujos `selector` de `file`.
        fn streams(toolbox: &Toolbox, file: &Path, selector: &str) -> Vec<(String, Tags)> {
            let entries = format!("stream=index,codec_name{}", tracks::ENTRIES);
            tools::probe_streams(&toolbox.ffprobe, file, selector, &entries)
                .expect("analizar")
                .iter()
                .map(|entries| {
                    let codec = entries.get("stream.codec_name").expect("códec").clone();
                    (codec, Tags::from_entries(entries))
                })
                .collect()
        }

        /// El subtítulo `s:position` de `file`, convertido a SRT.
        fn subtitle_text(toolbox: &Toolbox, file: &Path, position: usize) -> String {
            extract_subtitle(toolbox, file, position, &["-f", "srt"])
        }

        /// El subtítulo `s:position` de `file`, escrito con `output_args`.
        fn extract_subtitle(
            toolbox: &Toolbox,
            file: &Path,
            position: usize,
            output_args: &[&str],
        ) -> String {
            let output = tools::command(&toolbox.ffmpeg)
                .args(["-v", "error", "-nostdin", "-i"])
                .arg(file)
                .args(["-map", &format!("0:s:{position}")])
                .args(output_args)
                .arg("-")
                .output()
                .expect("ejecutar ffmpeg");
            assert!(output.status.success());
            String::from_utf8(output.stdout).expect("UTF-8")
        }

        /// Segundo en que empieza el primer texto del subtítulo `s:position`.
        fn first_subtitle(toolbox: &Toolbox, file: &Path, position: usize) -> f64 {
            let text = subtitle_text(toolbox, file, position);
            let start = text
                .lines()
                .find_map(|line| line.split_once(" --> "))
                .unwrap_or_else(|| panic!("sin textos: {text}"))
                .0;
            start
                .trim()
                .replace(',', ".")
                .split(':')
                .fold(0.0, |total, part| {
                    total * 60.0 + part.parse::<f64>().expect("instante")
                })
        }

        fn languages(streams: &[(String, Tags)]) -> Vec<Option<&str>> {
            streams
                .iter()
                .map(|(_, tags)| tags.language.as_deref())
                .collect()
        }

        fn codecs(streams: &[(String, Tags)]) -> Vec<&str> {
            streams.iter().map(|(codec, _)| codec.as_str()).collect()
        }

        #[test]
        #[ignore = "requiere ffmpeg en el PATH"]
        fn mp4_conserva_los_audios_y_convierte_los_subtitulos() {
            let toolbox = toolbox();
            let tmp = tempfile::tempdir().expect("directorio temporal");
            let input = multi_track(&toolbox, tmp.path());

            let (output, warnings) = restore_ok(&toolbox, &options(&input));

            let audio = streams(&toolbox, &output, "a");
            assert_eq!(codecs(&audio), ["aac", "aac"]);
            assert_eq!(languages(&audio), [Some("spa"), Some("eng")]);
            assert_eq!(audio[0].1.flags, ["default"]);
            assert_eq!(audio[1].1.flags, ["comment"]);
            let subtitles = streams(&toolbox, &output, "s");
            assert_eq!(codecs(&subtitles), ["mov_text", "mov_text"]);
            assert_eq!(languages(&subtitles), [Some("spa"), Some("eng")]);
            assert!(subtitles[0].1.flags.contains(&"forced"), "{subtitles:?}");
            // El muxer MP4 activa la primera pista de cada tipo si ninguna lo está.
            assert!(!subtitles[1].1.flags.contains(&"default"), "{subtitles:?}");
            for position in 0..2 {
                let start = first_subtitle(&toolbox, &output, position);
                assert!((start - 1.0).abs() < 0.1, "{start}");
            }
            assert!(
                warnings.iter().any(|warning| warning.contains("estilos")),
                "{warnings:?}"
            );
        }

        #[test]
        #[ignore = "requiere ffmpeg en el PATH"]
        fn mkv_conserva_los_codecs_de_los_subtitulos() {
            let toolbox = toolbox();
            let tmp = tempfile::tempdir().expect("directorio temporal");
            let input = multi_track(&toolbox, tmp.path());
            let options = Options {
                output: Some(tmp.path().join("salida.mkv")),
                ..options(&input)
            };

            let (output, _) = restore_ok(&toolbox, &options);

            let audio = streams(&toolbox, &output, "a");
            assert_eq!(codecs(&audio), ["aac", "aac"]);
            assert_eq!(languages(&audio), [Some("spa"), Some("eng")]);
            assert_eq!(audio[0].1.title.as_deref(), Some("Castellano"));
            let subtitles = streams(&toolbox, &output, "s");
            assert_eq!(codecs(&subtitles), ["subrip", "ass"]);
            assert_eq!(languages(&subtitles), [Some("spa"), Some("eng")]);
            assert_eq!(subtitles[1].1.title.as_deref(), Some("Estilos"));
            assert!(subtitles[0].1.flags.contains(&"forced"), "{subtitles:?}");
        }

        #[test]
        #[ignore = "requiere ffmpeg en el PATH"]
        fn los_subtitulos_siguen_sincronizados_con_marcas_desplazadas() {
            let toolbox = toolbox();
            let tmp = tempfile::tempdir().expect("directorio temporal");
            multi_track(&toolbox, tmp.path());
            ffmpeg(
                &toolbox,
                tmp.path(),
                &[
                    "-itsoffset",
                    "50",
                    "-i",
                    "entrada.mkv",
                    "-map",
                    "0",
                    "-c",
                    "copy",
                    "-copyts",
                    "desplazada.mkv",
                ],
            );

            let input = tmp.path().join("desplazada.mkv");
            let (output, _) = restore_ok(&toolbox, &options(&input));

            for position in 0..2 {
                let start = first_subtitle(&toolbox, &output, position);
                assert!((start - 1.0).abs() < 0.1, "{start}");
            }
        }

        /// Genera `entrada.mkv`, con un subtítulo incrustado, y varios `.srt`
        /// sueltos: tres utilizables, dos que no lo son y uno de otro vídeo.
        fn with_sidecars(toolbox: &Toolbox, dir: &Path) -> PathBuf {
            let cue = "1\n00:00:01,000 --> 00:00:02,000\nhola\n";
            fs::write(dir.join("fuente.srt"), cue).expect("escribir");
            let args = "-f lavfi -t 7 -i testsrc2=s=64x48:r=25 \
                        -f lavfi -t 7 -i sine=f=440:r=44100 -i fuente.srt \
                        -map 0:v -map 1:a -map 2:s -c:v ffv1 -c:a pcm_s16le -c:s srt \
                        -metadata:s:s:0 language=eng -disposition:s:0 0 entrada.mkv";
            let args: Vec<&str> = args.split_whitespace().collect();
            ffmpeg(toolbox, dir, &args);
            let forced: &[u8] = b"1\r\n00:00:01,000 --> 00:00:02,000\r\n\
                \xBFQu\xE9 tal, se\xF1or?\r\n\r\n\
                2\r\n00:00:05,500 --> 00:00:06,500\r\n\
                \xBFQu\xE9 tal, se\xF1or?\r\n";
            for folder in ["Subs", "Otra"] {
                fs::create_dir(dir.join(folder)).expect("crear carpeta");
            }
            fs::write(dir.join("Subs/entrada.es.forced.srt"), forced).expect("escribir");
            fs::write(dir.join("Subs/2_English.srt"), cue).expect("escribir");
            fs::write(dir.join("Otra/entrada.mkv"), "otro").expect("escribir");
            fs::write(dir.join("Otra/entrada.fr.srt"), cue).expect("escribir");
            fs::write(dir.join("entrada.srt"), cue).expect("escribir");
            fs::write(dir.join("entrada.roto.srt"), cue).expect("escribir");
            fs::write(dir.join("entrada.en.srt"), "sin tiempos\n").expect("escribir");
            dir.join("entrada.mkv")
        }

        /// Archivos de `dir` y sus subcarpetas, con su ruta relativa.
        fn contents(dir: &Path) -> Vec<(OsString, Vec<u8>)> {
            let mut files = Vec::new();
            for name in entries(dir) {
                let path = dir.join(&name);
                if path.is_dir() {
                    files.extend(contents(&path).into_iter().map(|(inner, bytes)| {
                        (Path::new(&name).join(inner).into_os_string(), bytes)
                    }));
                } else {
                    files.push((name, fs::read(path).expect("leer")));
                }
            }
            files
        }

        #[test]
        #[ignore = "requiere ffmpeg en el PATH"]
        fn incluye_los_srt_sueltos() {
            let toolbox = toolbox();
            for (container, codec) in [(Container::Mp4, "mov_text"), (Container::Mkv, "subrip")] {
                let tmp = tempfile::tempdir().expect("directorio temporal");
                let input = with_sidecars(&toolbox, tmp.path());
                let before = contents(tmp.path());
                let top_level = entries(tmp.path()).len();
                let options = Options {
                    container,
                    ..options(&input)
                };

                let (output, warnings) = restore_ok(&toolbox, &options);

                // El incrustado, `entrada.srt` y los dos de `Subs/`.
                let subtitles = streams(&toolbox, &output, "s");
                assert_eq!(codecs(&subtitles), [codec; 4]);
                assert_eq!(
                    languages(&subtitles),
                    [Some("eng"), None, Some("eng"), Some("spa")]
                );
                assert!(subtitles[3].1.flags.contains(&"forced"), "{subtitles:?}");
                assert!(!subtitles[1].1.flags.contains(&"forced"), "{subtitles:?}");
                let text = subtitle_text(&toolbox, &output, 3);
                assert_eq!(text.matches("¿Qué tal, señor?").count(), 2, "{text}");
                assert!(text.contains("00:00:05,"), "{text}");
                for position in 0..4 {
                    let start = first_subtitle(&toolbox, &output, position);
                    assert!((start - 1.0).abs() < 0.1, "{position}: {start}");
                }
                for expected in ["Windows-1252", "entrada.roto.srt", "entrada.en.srt"] {
                    assert!(
                        warnings.iter().any(|warning| warning.contains(expected)),
                        "{expected}: {warnings:?}"
                    );
                }
                // Los originales no cambian y solo se añade la salida.
                let mut after = contents(tmp.path());
                after.retain(|(name, _)| Some(name.as_os_str()) != output.file_name());
                assert_eq!(after, before);
                assert_eq!(entries(tmp.path()).len(), top_level + 1);
            }
        }

        /// Genera `entrada.mkv`, de 25 fps, con un `.ssa` en Windows-1252 y dos
        /// MicroDVD sueltos, uno con su línea de fps y otro sin ella.
        fn with_ssa_and_microdvd(toolbox: &Toolbox, dir: &Path) -> PathBuf {
            let args = "-f lavfi -t 7 -i testsrc2=s=64x48:r=25 \
                        -f lavfi -t 7 -i sine=f=440:r=44100 \
                        -c:v ffv1 -c:a pcm_s16le entrada.mkv";
            let args: Vec<&str> = args.split_whitespace().collect();
            ffmpeg(toolbox, dir, &args);
            let ssa: &[u8] = b"[Script Info]\r\nScriptType: v4.00\r\n\r\n\
                [V4 Styles]\r\n\
                Format: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, \
                TertiaryColour, BackColour, Bold, Italic, BorderStyle, Outline, Shadow, \
                Alignment, MarginL, MarginR, MarginV, AlphaLevel, Encoding\r\n\
                Style: Cartel,Arial,20,16777215,65535,65535,0,0,0,1,1,2,2,10,10,10,0,1\r\n\r\n\
                [Events]\r\n\
                Format: Marked, Start, End, Style, Name, MarginL, MarginR, MarginV, \
                Effect, Text\r\n\
                Dialogue: Marked=0,0:00:01.00,0:00:02.00,Cartel,,0000,0000,0000,,\
                \xBFSe\xF1al de ni\xF1o?\r\n";
            fs::write(dir.join("entrada.ssa"), ssa).expect("escribir");
            // Manda su línea: a 50 fps, el fotograma 50 es el segundo 1.
            fs::write(dir.join("entrada.en.sub"), "{1}{1}50\n{50}{100}with rate\n")
                .expect("escribir");
            // Sin ella valen los 25 fps del vídeo.
            fs::write(dir.join("entrada.es.sub"), b"{25}{50}\xBFqu\xE9?\r\n").expect("escribir");
            dir.join("entrada.mkv")
        }

        #[test]
        #[ignore = "requiere ffmpeg en el PATH"]
        fn incluye_los_ssa_y_microdvd_sueltos() {
            let toolbox = toolbox();
            for (container, expected) in [
                (Container::Mp4, ["mov_text", "mov_text", "mov_text"]),
                (Container::Mkv, ["subrip", "subrip", "ass"]),
            ] {
                let tmp = tempfile::tempdir().expect("directorio temporal");
                let input = with_ssa_and_microdvd(&toolbox, tmp.path());
                let before = contents(tmp.path());
                let options = Options {
                    container,
                    ..options(&input)
                };

                let (output, _) = restore_ok(&toolbox, &options);

                let subtitles = streams(&toolbox, &output, "s");
                assert_eq!(codecs(&subtitles), expected);
                assert_eq!(languages(&subtitles), [Some("eng"), Some("spa"), None]);
                for (position, text) in ["with rate", "¿qué?", "¿Señal de niño?"]
                    .into_iter()
                    .enumerate()
                {
                    let found = subtitle_text(&toolbox, &output, position);
                    assert!(found.contains(text), "{found}");
                    let start = first_subtitle(&toolbox, &output, position);
                    assert!((start - 1.0).abs() < 0.1, "{position}: {start}");
                }
                if container == Container::Mkv {
                    let ass =
                        extract_subtitle(&toolbox, &output, 2, &["-c:s", "copy", "-f", "ass"]);
                    for expected in ["[V4 Styles]", "Style: Cartel"] {
                        assert!(ass.contains(expected), "{expected}: {ass}");
                    }
                }
                let mut after = contents(tmp.path());
                after.retain(|(name, _)| Some(name.as_os_str()) != output.file_name());
                assert_eq!(after, before);
            }
        }

        /// Un sector de 2048 bytes de un `.sub` de VobSub, con un subtítulo de
        /// 16x2 puntos para la pista `track`.
        fn vobsub_sector(track: u8) -> Vec<u8> {
            // Tamaño, posición del control y una línea por cada campo.
            let mut picture = vec![0, 38, 0, 8, 0, 1, 0, 1];
            // Mostrar: paleta, transparencia, área y posición de los campos.
            picture.extend([0, 0, 0, 32, 3, 0x32, 0x10, 4, 0xFF, 0xF0]);
            picture.extend([5, 0, 0, 0x0F, 0, 0, 1, 6, 0, 4, 0, 6, 1, 0xFF]);
            // Ocultar, unos dos segundos después.
            picture.extend([0, 0xAF, 0, 32, 2, 0xFF]);
            assert_eq!(picture.len(), 38);

            // Cabecera de paquete y PES privado, con su instante.
            let mut sector = vec![0, 0, 1, 0xBA, 0x44, 0, 4, 0, 4, 1, 1, 0x89, 0xC3, 0xF8];
            sector.extend([0, 0, 1, 0xBD, 0, 47, 0x81, 0x80, 5]);
            sector.extend([0x21, 0, 1, 0, 1, 0x20 + track]);
            sector.extend(picture);
            // Relleno hasta completar el sector.
            let padding = u16::try_from(2048 - sector.len() - 6).expect("cabe");
            sector.extend([0, 0, 1, 0xBE]);
            sector.extend(padding.to_be_bytes());
            sector.resize(2048, 0xFF);
            sector
        }

        /// Instantes, en segundos, de los subtítulos `s:position` de `file`.
        fn packet_times(toolbox: &Toolbox, file: &Path, position: usize) -> Vec<f64> {
            let output = tools::command(&toolbox.ffprobe)
                .args(["-v", "error", "-select_streams", &format!("s:{position}")])
                .args(["-show_entries", "packet=pts_time", "-of", "csv=p=0"])
                .arg(file)
                .output()
                .expect("ejecutar ffprobe");
            assert!(output.status.success());
            String::from_utf8_lossy(&output.stdout)
                .lines()
                .filter_map(|line| line.trim().trim_end_matches(',').parse().ok())
                .collect()
        }

        #[test]
        #[ignore = "requiere ffmpeg en el PATH"]
        fn incluye_un_vobsub_con_dos_idiomas() {
            let toolbox = toolbox();
            for container in [Container::Mp4, Container::Mkv] {
                let tmp = tempfile::tempdir().expect("directorio temporal");
                let args = "-f lavfi -t 7 -i testsrc2=s=64x48:r=25 \
                            -f lavfi -t 7 -i sine=f=440:r=44100 \
                            -c:v ffv1 -c:a pcm_s16le entrada.mkv";
                let args: Vec<&str> = args.split_whitespace().collect();
                ffmpeg(&toolbox, tmp.path(), &args);
                let sub = [vobsub_sector(0), vobsub_sector(1)].concat();
                fs::write(tmp.path().join("entrada.sub"), sub).expect("escribir");
                let palette = ["000000", "ffffff"].repeat(8).join(", ");
                let idx = format!(
                    "# VobSub index file, v7 (do not modify this line!)\n\
                     size: 720x576\npalette: {palette}\n\n\
                     id: es, index: 0\n\
                     timestamp: 00:00:01:000, filepos: 000000000\n\n\
                     id: en, index: 1\n\
                     timestamp: 00:00:01:000, filepos: 000000800\n"
                );
                fs::write(tmp.path().join("entrada.idx"), idx).expect("escribir");
                let input = tmp.path().join("entrada.mkv");
                let before = contents(tmp.path());
                let options = Options {
                    container,
                    ..options(&input)
                };

                let (output, warnings) = restore_ok(&toolbox, &options);

                let subtitles = streams(&toolbox, &output, "s");
                if container == Container::Mkv {
                    assert_eq!(codecs(&subtitles), ["dvd_subtitle"; 2], "{warnings:?}");
                    assert_eq!(languages(&subtitles), [Some("spa"), Some("eng")]);
                    for position in 0..2 {
                        let times = packet_times(&toolbox, &output, position);
                        assert!(
                            times.first().is_some_and(|time| (time - 1.0).abs() < 0.1),
                            "{position}: {times:?}"
                        );
                    }
                } else {
                    assert!(subtitles.is_empty(), "{subtitles:?}");
                    let named: Vec<&String> = warnings
                        .iter()
                        .filter(|warning| warning.contains("entrada.sub"))
                        .collect();
                    assert_eq!(named.len(), 1, "{warnings:?}");
                    assert_eq!(named[0].matches("entrada.sub").count(), 1, "{named:?}");
                }
                let mut after = contents(tmp.path());
                after.retain(|(name, _)| Some(name.as_os_str()) != output.file_name());
                assert_eq!(after, before);
            }
        }

        /// Genera `entrada.mkv` sin subtítulos, con un `.ass` en Windows-1252 y
        /// un `.srt` sueltos.
        fn with_ass(toolbox: &Toolbox, dir: &Path) -> PathBuf {
            let args = "-f lavfi -t 7 -i testsrc2=s=64x48:r=25 \
                        -f lavfi -t 7 -i sine=f=440:r=44100 \
                        -c:v ffv1 -c:a pcm_s16le entrada.mkv";
            let args: Vec<&str> = args.split_whitespace().collect();
            ffmpeg(toolbox, dir, &args);
            let ass: &[u8] = b"[Script Info]\r\nScriptType: v4.00+\r\n\
                PlayResX: 384\r\nPlayResY: 288\r\n\r\n\
                [V4+ Styles]\r\n\
                Format: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, \
                OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, \
                ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, \
                MarginL, MarginR, MarginV, Encoding\r\n\
                Style: Cartel,Arial,20,&H00FFFFFF,&H000000FF,&H00000000,&H00000000,\
                0,0,0,0,100,100,0,0,1,2,2,2,10,10,10,1\r\n\r\n\
                [Events]\r\n\
                Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, \
                Effect, Text\r\n\
                Dialogue: 0,0:00:01.00,0:00:02.00,Cartel,,0,0,0,,\
                {\\i1}\xBFSe\xF1al de ni\xF1o?\r\n\
                Dialogue: 0,0:00:05.50,0:00:06.50,Cartel,,0,0,0,,\xDAltima canci\xF3n\r\n";
            fs::write(dir.join("entrada.es.ass"), ass).expect("escribir");
            fs::write(
                dir.join("entrada.srt"),
                "1\n00:00:01,000 --> 00:00:02,000\nhola\n",
            )
            .expect("escribir");
            dir.join("entrada.mkv")
        }

        #[test]
        #[ignore = "requiere ffmpeg en el PATH"]
        fn incluye_los_ass_sueltos() {
            let toolbox = toolbox();
            for (container, expected) in [
                (Container::Mp4, ["mov_text", "mov_text"]),
                (Container::Mkv, ["ass", "subrip"]),
            ] {
                let tmp = tempfile::tempdir().expect("directorio temporal");
                let input = with_ass(&toolbox, tmp.path());
                let before = contents(tmp.path());
                let options = Options {
                    container,
                    ..options(&input)
                };

                let (output, warnings) = restore_ok(&toolbox, &options);

                let subtitles = streams(&toolbox, &output, "s");
                assert_eq!(codecs(&subtitles), expected);
                assert_eq!(languages(&subtitles), [Some("spa"), None]);
                let text = subtitle_text(&toolbox, &output, 0);
                assert!(text.contains("¿Señal de niño?"), "{text}");
                assert!(text.contains("Última canción"), "{text}");
                let start = first_subtitle(&toolbox, &output, 0);
                assert!((start - 1.0).abs() < 0.1, "{start}");
                let styles = warnings.iter().find(|warning| warning.contains("estilos"));
                if container == Container::Mkv {
                    let ass =
                        extract_subtitle(&toolbox, &output, 0, &["-c:s", "copy", "-f", "ass"]);
                    for expected in ["Style: Cartel", "{\\i1}", "¿Señal de niño?"] {
                        assert!(ass.contains(expected), "{expected}: {ass}");
                    }
                    assert_eq!(styles, None);
                } else {
                    assert!(
                        styles.is_some_and(|warning| warning.contains("entrada.es.ass")),
                        "{warnings:?}"
                    );
                }
                let mut after = contents(tmp.path());
                after.retain(|(name, _)| Some(name.as_os_str()) != output.file_name());
                assert_eq!(after, before);
                assert_eq!(entries(tmp.path()).len(), before.len() + 1);
            }
        }

        /// Genera `entrada.mkv`, con un adjunto, un `.ass` suelto y dos fuentes:
        /// la de su estilo, en una subcarpeta, y otra que no usa.
        fn with_fonts(toolbox: &Toolbox, dir: &Path) -> PathBuf {
            fs::write(dir.join("previa.ttf"), crate::fonts::tests::font("Previa"))
                .expect("escribir");
            let args = "-f lavfi -t 7 -i testsrc2=s=64x48:r=25 \
                        -f lavfi -t 7 -i sine=f=440:r=44100 \
                        -attach previa.ttf \
                        -metadata:s:t:0 mimetype=application/x-truetype-font \
                        -c:v ffv1 -c:a pcm_s16le entrada.mkv";
            let args: Vec<&str> = args.split_whitespace().collect();
            ffmpeg(toolbox, dir, &args);
            fs::remove_file(dir.join("previa.ttf")).expect("borrar");
            let ass = "[Script Info]\nScriptType: v4.00+\n\n\
                       [V4+ Styles]\n\
                       Format: Name, Fontname, Fontsize\n\
                       Style: Default,Cartel Nuevo,20\n\n\
                       [Events]\n\
                       Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, \
                       Effect, Text\n\
                       Dialogue: 0,0:00:01.00,0:00:02.00,Default,,0,0,0,,{\\fnFantasma}hola\n";
            fs::write(dir.join("entrada.es.ass"), ass).expect("escribir");
            let nested = dir.join("Fuentes").join("negritas");
            fs::create_dir_all(&nested).expect("crear carpeta");
            fs::write(
                nested.join("Mi Cartel.ttf"),
                crate::fonts::tests::font("Cartel Nuevo"),
            )
            .expect("escribir");
            fs::write(dir.join("otra.otf"), crate::fonts::tests::font("Otra")).expect("escribir");
            dir.join("entrada.mkv")
        }

        /// El adjunto `t:index` de `file`.
        fn attachment(toolbox: &Toolbox, file: &Path, index: usize) -> Vec<u8> {
            let tmp = tempfile::tempdir().expect("directorio temporal");
            let dumped = tmp.path().join("adjunto");
            let output = tools::command(&toolbox.ffmpeg)
                .args(["-v", "error", "-nostdin", "-y"])
                .arg(format!("-dump_attachment:t:{index}"))
                .arg(&dumped)
                .arg("-i")
                .arg(file)
                .args(["-map", "0:v:0", "-frames:v", "1", "-f", "null", "-"])
                .output()
                .expect("ejecutar ffmpeg");
            assert!(output.status.success());
            fs::read(dumped).expect("leer el adjunto")
        }

        #[test]
        #[ignore = "requiere ffmpeg en el PATH"]
        fn adjunta_las_fuentes_de_los_ass_sueltos() {
            let toolbox = toolbox();
            for container in [Container::Mkv, Container::Mp4] {
                let tmp = tempfile::tempdir().expect("directorio temporal");
                let input = with_fonts(&toolbox, tmp.path());
                let before = contents(tmp.path());
                let top_level = entries(tmp.path()).len();
                let options = Options {
                    container,
                    ..options(&input)
                };

                let (output, warnings) = restore_ok(&toolbox, &options);

                let fields = "stream=index:stream_tags=filename,mimetype";
                let attached =
                    tools::probe_streams(&toolbox.ffprobe, &output, "t", fields).expect("analizar");
                if container == Container::Mkv {
                    let tags = |key: &str| -> Vec<String> {
                        attached
                            .iter()
                            .map(|stream| stream.get(key).cloned().unwrap_or_default())
                            .collect()
                    };
                    assert_eq!(tags("stream.TAG:filename"), ["previa.ttf", "Mi Cartel.ttf"]);
                    assert_eq!(
                        tags("stream.TAG:mimetype"),
                        ["application/x-truetype-font"; 2]
                    );
                    for (index, family) in ["Previa", "Cartel Nuevo"].into_iter().enumerate() {
                        assert_eq!(
                            attachment(&toolbox, &output, index),
                            crate::fonts::tests::font(family),
                            "{family}"
                        );
                    }
                    assert!(
                        warnings.iter().any(|warning| warning.contains("Fantasma")
                            && !warning.contains("Cartel Nuevo")),
                        "{warnings:?}"
                    );
                } else {
                    assert!(attached.is_empty(), "{attached:?}");
                    assert!(
                        !warnings.iter().any(|warning| warning.contains("fuentes")),
                        "{warnings:?}"
                    );
                }
                let mut after = contents(tmp.path());
                after.retain(|(name, _)| Some(name.as_os_str()) != output.file_name());
                assert_eq!(after, before);
                assert_eq!(entries(tmp.path()).len(), top_level + 1);
            }
        }

        #[test]
        #[ignore = "requiere ffmpeg en el PATH"]
        fn un_srt_anadido_se_incluye_al_reanudar() {
            let toolbox = toolbox();
            let tmp = tempfile::tempdir().expect("directorio temporal");
            let input = silent_video(&toolbox, tmp.path(), "7", "null");
            let options = options(&input);
            interrupt(&toolbox, &options, 3);
            let folder = work_folder(tmp.path());
            let files =
                ["segmento_00000_50.mp4", "segmento_00001_50.mp4"].map(|name| folder.join(name));
            let before = dates(&files);
            fs::write(
                tmp.path().join("mudo.es.srt"),
                "1\n00:00:01,000 --> 00:00:02,000\nhola\n",
            )
            .expect("escribir");

            let (output, seen) = watch(&toolbox, &options, &files);

            assert_eq!(seen.resumed, Some((2, 4)));
            assert_eq!(seen.dates, before);
            let subtitles = streams(&toolbox, &output, "s");
            assert_eq!(languages(&subtitles), [Some("spa")]);
            let start = first_subtitle(&toolbox, &output, 0);
            assert!((start - 1.0).abs() < 0.1, "{start}");
            assert!(!folder.exists());
        }

        #[test]
        #[ignore = "requiere ffmpeg en el PATH"]
        fn reanudar_reutiliza_todas_las_pistas_de_audio() {
            let toolbox = toolbox();
            let tmp = tempfile::tempdir().expect("directorio temporal");
            // La CPU, para comparar las salidas byte a byte.
            let options = Options {
                hardware: false,
                ..options(&multi_track(&toolbox, tmp.path()))
            };
            let (reference, _) = restore_ok(&toolbox, &options);

            interrupt(&toolbox, &options, 3);
            let folder = work_folder(tmp.path());
            let files = ["audio_00.m4a", "audio_01.m4a"].map(|name| folder.join(name));
            let before = dates(&files);

            let (output, seen) = watch(&toolbox, &options, &files);

            assert_eq!(seen.resumed, Some((2, 4)));
            assert_eq!(seen.dates, before);
            assert_eq!(
                fs::read(&output).expect("leer"),
                fs::read(&reference).expect("leer")
            );
        }

        #[test]
        #[ignore = "requiere ffmpeg en el PATH"]
        fn un_segmento_truncado_se_rehace() {
            let toolbox = toolbox();
            let tmp = tempfile::tempdir().expect("directorio temporal");
            let input = silent_video(&toolbox, tmp.path(), "7", "null");
            // La CPU, para comparar las salidas byte a byte.
            let options = Options {
                hardware: false,
                ..options(&input)
            };
            let (reference, _) = restore_ok(&toolbox, &options);

            interrupt(&toolbox, &options, 3);
            let damaged = work_folder(tmp.path()).join("segmento_00001_50.mp4");
            let file = File::options().write(true).open(&damaged).expect("abrir");
            let length = file.metadata().expect("datos").len();
            file.set_len(length / 2).expect("truncar");
            drop(file);

            let (output, seen) = watch(&toolbox, &options, &[]);

            assert_eq!(seen.resumed, Some((1, 4)));
            assert_eq!(
                fs::read(&output).expect("leer"),
                fs::read(&reference).expect("leer")
            );
            assert_eq!(entries(tmp.path()).len(), 3);
        }

        #[test]
        #[ignore = "requiere ffmpeg en el PATH"]
        fn otro_motor_otra_entrada_y_empezar_de_cero() {
            let toolbox = toolbox();
            let tmp = tempfile::tempdir().expect("directorio temporal");
            let input = silent_video(&toolbox, tmp.path(), "7", "null");
            let options = options(&input);
            interrupt(&toolbox, &options, 2);
            let folder = work_folder(tmp.path());

            // Otro motor: error sin borrar nada.
            let manifest = folder.join("trabajo.txt");
            let original = fs::read_to_string(&manifest).expect("leer");
            let altered: String = original
                .lines()
                .map(|line| match line.starts_with("encoder=") {
                    true => "encoder=otro\n".to_string(),
                    false => format!("{line}\n"),
                })
                .collect();
            fs::write(&manifest, altered).expect("escribir");
            let before = entries(&folder);
            let error = run(&toolbox, &options, &AtomicBool::new(false), &mut |_| {})
                .expect_err("otro motor");
            assert!(
                format!("{error:#}").contains("encoder: antes otro"),
                "{error:#}"
            );
            assert_eq!(entries(&folder), before);

            // Empezar de cero.
            let restart = Options {
                restart: true,
                ..options.clone()
            };
            interrupt(&toolbox, &restart, 2);
            assert_eq!(saved_job(&options), Some(SavedJob { done: 1, chunks: 4 }));
            assert_eq!(fs::read_to_string(&manifest).expect("leer"), original);

            // Otra entrada: trabajo nuevo, y el anterior no se toca.
            File::options()
                .write(true)
                .open(&input)
                .expect("abrir")
                .set_modified(std::time::UNIX_EPOCH + Duration::from_secs(1000))
                .expect("cambiar fecha");
            assert_eq!(saved_job(&options), None);
            let (_, seen) = watch(&toolbox, &options, &[]);
            assert_eq!(seen.resumed, None);
            assert!(folder.exists());
        }

        #[test]
        #[ignore = "requiere ffmpeg en el PATH"]
        fn cancelar_antes_del_primer_segmento_no_deja_restos() {
            let toolbox = toolbox();
            let tmp = tempfile::tempdir().expect("directorio temporal");
            let input = silent_video(&toolbox, tmp.path(), "3", "null");
            let options = options(&input);

            interrupt(&toolbox, &options, 1);

            assert_eq!(saved_job(&options), None);
            assert_eq!(entries(tmp.path()), [OsString::from("mudo.mp4")]);
        }

        #[test]
        #[ignore = "requiere ffmpeg en el PATH"]
        fn los_segmentos_de_mediacodec_se_unen_sin_errores() {
            let toolbox = toolbox();
            let fps = FrameRate::new(25, 1).expect("fps válido");
            for codec in [Codec::H264, Codec::Hevc] {
                let encoder = encoder::detect(
                    &toolbox.ffmpeg,
                    &toolbox.ffprobe,
                    codec,
                    (640, 480),
                    fps,
                    true,
                )
                .expect("algún encoder funciona");
                if !encoder.is_mediacodec() {
                    eprintln!("sin MediaCodec utilizable para {codec:?}; no se prueba");
                    continue;
                }
                let tmp = tempfile::tempdir().expect("directorio temporal");
                let args = "-f lavfi -t 7 -i testsrc2=s=320x240:r=25 -c:v ffv1 entrada.mkv";
                let args: Vec<&str> = args.split_whitespace().collect();
                ffmpeg(&toolbox, tmp.path(), &args);
                let options = Options {
                    codec,
                    ..options(&tmp.path().join("entrada.mkv"))
                };

                let (output, _) = restore_ok(&toolbox, &options);

                let decoded = tools::command(&toolbox.ffmpeg)
                    .args(["-v", "error", "-nostdin", "-i"])
                    .arg(&output)
                    .args(["-f", "null", "-"])
                    .output()
                    .expect("ejecutar ffmpeg");
                let errors = String::from_utf8_lossy(&decoded.stderr);
                assert!(decoded.status.success(), "{codec:?}: {errors}");
                assert!(errors.is_empty(), "{codec:?}: {errors}");
                assert_eq!(video_pts(&toolbox, &output).len(), 175, "{codec:?}");
                let entries =
                    tools::probe_entries(&toolbox.ffprobe, &output, "v:0", "stream=color_space")
                        .expect("analizar");
                assert_eq!(
                    entries.get("stream.color_space").map(String::as_str),
                    Some("bt709"),
                    "{codec:?}"
                );
            }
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
