//! Carpeta de trabajo persistente, para reanudar restauraciones interrumpidas.
//!
//! La carpeta `.vidrestore-<hash>` depende de la entrada y de las opciones que
//! afectan al resultado. Contiene un manifiesto, las pistas de audio
//! (`audio_NN.m4a`) y los segmentos ya terminados, cuyo nombre incluye el número
//! de fotogramas y si fue el final del vídeo. Todo se escribe en un archivo parcial y se renombra al terminar.

use std::collections::HashMap;
use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant, UNIX_EPOCH};

use anyhow::Context;

use crate::audio::AudioInfo;
use crate::chunker::Chunk;
use crate::encoder::Codec;
use crate::filters::FrameRate;
use crate::fonts;
use crate::pipeline::Options;
use crate::sidecar::Format;
use crate::tools::{self, Cancelled};

/// Versión del formato de la carpeta. Hay que subirla si cambian los filtros o
/// la codificación, para no mezclar segmentos con aspecto distinto.
const FORMAT_VERSION: u32 = 1;

const MANIFEST: &str = "trabajo.txt";
const MANIFEST_PARTIAL: &str = "trabajo.tmp";
const LOCK: &str = "trabajo.lock";

/// Audio que guardaban versiones anteriores, con una sola pista.
const OLD_AUDIO: &str = "audio.m4a";

/// Audio a medio restaurar.
pub(crate) const AUDIO_PARTIAL: &str = "parcial_audio.m4a";

/// Fotogramas que entraron al codificador por hardware en el último segmento.
pub(crate) const ENCODER_STATS: &str = "codificador.txt";

/// Espera antes de repetir un análisis fallido.
const PROBE_RETRY: Duration = Duration::from_millis(200);

/// Tiempo que se espera a que se libere la carpeta antes de darla por ocupada.
const LOCK_WAIT: Duration = Duration::from_secs(1);

/// Espera entre dos intentos de bloquearla.
const LOCK_RETRY: Duration = Duration::from_millis(20);

/// Trabajo guardado de una restauración sin terminar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SavedJob {
    /// Segmentos terminados.
    pub done: usize,
    /// Segmentos previstos.
    pub chunks: usize,
}

/// Nombre del segmento `index` a medio codificar.
pub(crate) fn partial_name(index: usize) -> String {
    format!("parcial_{index}.mp4")
}

/// Nombre del audio restaurado de la pista `a:position`.
pub(crate) fn audio_name(position: usize) -> String {
    format!("audio_{position:02}.m4a")
}

/// Pista a la que corresponde `name`, si es un audio restaurado.
fn parse_audio_name(name: &str) -> Option<usize> {
    let position = name
        .strip_prefix("audio_")?
        .strip_suffix(".m4a")?
        .parse()
        .ok()?;
    // Solo los nombres exactos que genera el programa.
    (audio_name(position) == name).then_some(position)
}

/// Nombre de la copia de la fuente suelta número `index`.
pub(crate) fn font_name(index: usize, extension: &str) -> String {
    format!("fuente_{index:02}.{extension}")
}

/// Indica si `name` es una copia de una fuente suelta.
fn is_font_name(name: &str) -> bool {
    let Some((index, extension)) = name
        .strip_prefix("fuente_")
        .and_then(|rest| rest.split_once('.'))
    else {
        return false;
    };
    // Solo los nombres exactos que genera el programa.
    fonts::EXTENSIONS.contains(&extension)
        && index
            .parse()
            .is_ok_and(|index| font_name(index, extension) == name)
}

/// Nombre de la copia en UTF-8 del subtítulo suelto número `index`.
pub(crate) fn subtitle_name(index: usize, format: Format) -> String {
    format!("subtitulo_{index:02}.{}", format.extension())
}

/// Nombre de la copia del `.idx` del VobSub suelto número `index`.
pub(crate) fn subtitle_index_name(index: usize) -> String {
    format!("subtitulo_{index:02}.idx")
}

/// Indica si `name` es una copia de un subtítulo suelto.
fn is_subtitle_name(name: &str) -> bool {
    let Some(index) = name
        .strip_prefix("subtitulo_")
        .and_then(|rest| rest.split_once('.'))
        .and_then(|(index, _)| index.parse().ok())
    else {
        return false;
    };
    // Solo los nombres exactos que genera el programa.
    name == subtitle_index_name(index)
        || [Format::Srt, Format::Ass, Format::Ssa, Format::VobSub]
            .into_iter()
            .any(|format| subtitle_name(index, format) == name)
}

/// Hash FNV-1a de 64 bits, estable entre versiones de Rust.
fn fnv1a(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |hash, &byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
    })
}

/// Impide que un valor ocupe más de una línea del manifiesto.
fn escape(value: &str) -> String {
    value
        .replace('\\', "\\\\")
        .replace('\n', "\\n")
        .replace('\r', "\\r")
}

/// Lo que distingue un trabajo de otro. No incluye la ruta de salida.
#[derive(Debug, Clone)]
pub(crate) struct Identity {
    /// Nombre de la entrada tal como lo da el sistema.
    name: Vec<u8>,
    fields: Vec<(&'static str, String)>,
}

impl Identity {
    /// Identidad del trabajo de `options` sobre el archivo `input`.
    pub(crate) fn new(input: &Path, options: &Options) -> anyhow::Result<Self> {
        let metadata = fs::metadata(input)
            .with_context(|| format!("no se puede abrir {}", input.display()))?;
        let name = input
            .file_name()
            .with_context(|| format!("nombre de archivo no válido: {}", input.display()))?;
        // Sin fecha en el sistema de archivos, bastan los demás datos.
        let modified = metadata
            .modified()
            .ok()
            .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
            .map_or(0, |age| age.as_secs());
        let codec = match options.codec {
            Codec::H264 => "h264",
            Codec::Hevc => "hevc",
        };

        Ok(Self {
            name: name.as_encoded_bytes().to_vec(),
            fields: vec![
                ("formato", FORMAT_VERSION.to_string()),
                ("entrada", escape(&name.to_string_lossy())),
                ("tamano", metadata.len().to_string()),
                ("modificado", modified.to_string()),
                ("preset", options.preset.name().to_string()),
                ("escala", options.upscale.factor().to_string()),
                ("fps2x", options.double_fps.to_string()),
                ("codec", codec.to_string()),
                ("segundos", options.chunk_seconds.to_string()),
                ("ia", options.use_ai.to_string()),
            ],
        })
    }

    /// Nombre de la carpeta de trabajo.
    fn folder(&self) -> String {
        let mut data = self.name.clone();
        for (key, value) in self.fields.iter().filter(|(key, _)| *key != "entrada") {
            data.extend_from_slice(format!("\n{key}={value}").as_bytes());
        }
        format!(".vidrestore-{:016x}", fnv1a(&data))
    }

    fn matches(&self, manifest: &HashMap<String, String>) -> bool {
        self.fields
            .iter()
            .all(|(key, value)| manifest.get(*key) == Some(value))
    }
}

/// Motores y plan realmente usados.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Details {
    /// Nombre del encoder en `ffmpeg`.
    pub encoder: &'static str,
    /// Modelo de super-resolución, o `lanczos`.
    pub sr: &'static str,
    /// Indica si se interpolan fotogramas.
    pub interpolation: bool,
    /// Número de segmentos previstos.
    pub chunks: usize,
    /// Tamaño de salida.
    pub size: (u32, u32),
    /// Frecuencia de salida.
    pub fps: FrameRate,
}

impl Details {
    /// Claves que describen los motores.
    const ENGINES: [&str; 3] = ["encoder", "sr", "interpolacion"];

    fn fields(&self) -> [(&'static str, String); 6] {
        [
            ("encoder", self.encoder.to_string()),
            ("sr", self.sr.to_string()),
            (
                "interpolacion",
                if self.interpolation { "si" } else { "no" }.to_string(),
            ),
            ("segmentos", self.chunks.to_string()),
            ("salida", format!("{}x{}", self.size.0, self.size.1)),
            ("fps", self.fps.to_string()),
        ]
    }
}

/// Contenido del manifiesto, en líneas `clave=valor`.
fn render(identity: &Identity, details: &Details) -> String {
    identity
        .fields
        .iter()
        .cloned()
        .chain(details.fields())
        .map(|(key, value)| format!("{key}={value}\n"))
        .collect()
}

fn parse(text: &str) -> HashMap<String, String> {
    text.lines()
        .filter_map(|line| line.split_once('='))
        .map(|(key, value)| (key.to_string(), value.to_string()))
        .collect()
}

/// Manifiesto de `dir`; `None` si no hay.
fn read_manifest(dir: &Path) -> anyhow::Result<Option<HashMap<String, String>>> {
    let path = dir.join(MANIFEST);
    match fs::read(&path) {
        Ok(bytes) => Ok(Some(parse(&String::from_utf8_lossy(&bytes)))),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).with_context(|| format!("no se pudo leer {}", path.display())),
    }
}

/// Segmento terminado.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Segment {
    /// Posición, desde cero.
    pub index: usize,
    /// Fotogramas codificados.
    pub frames: u64,
    /// Indica que el vídeo terminó en él.
    pub end: bool,
}

impl Segment {
    /// Nombre de su archivo.
    pub(crate) fn name(self) -> String {
        let end = if self.end { "_fin" } else { "" };
        format!("segmento_{:05}_{}{end}.mp4", self.index, self.frames)
    }

    fn parse(name: &str) -> Option<Self> {
        let stem = name.strip_prefix("segmento_")?.strip_suffix(".mp4")?;
        let (stem, end) = match stem.strip_suffix("_fin") {
            Some(stem) => (stem, true),
            None => (stem, false),
        };
        let (index, frames) = stem.split_once('_')?;
        let segment = Self {
            index: index.parse().ok()?,
            frames: frames.parse().ok()?,
            end,
        };
        // Solo los nombres exactos que genera el programa.
        (segment.name() == name).then_some(segment)
    }
}

/// Segmentos terminados que hay en `dir`, por orden.
fn scan(dir: &Path) -> io::Result<Vec<Segment>> {
    let mut segments = Vec::new();
    for entry in fs::read_dir(dir)? {
        if let Some(segment) = entry?.file_name().to_str().and_then(Segment::parse) {
            segments.push(segment);
        }
    }
    segments.sort_by_key(|segment| segment.index);
    Ok(segments)
}

/// Segmentos seguidos desde el primero, hasta el final del vídeo si se alcanzó.
fn contiguous(segments: &[Segment]) -> Vec<Segment> {
    let mut prefix: Vec<Segment> = Vec::new();
    for &segment in segments {
        if segment.index != prefix.len() || prefix.last().is_some_and(|last| last.end) {
            break;
        }
        prefix.push(segment);
    }
    prefix
}

fn remove_file(path: &Path) -> anyhow::Result<()> {
    fs::remove_file(path).with_context(|| format!("no se pudo borrar {}", path.display()))
}

/// Borra los restos de una ejecución interrumpida y, con `everything`, también
/// el trabajo terminado. No toca nada que no haya creado el programa.
fn clean(dir: &Path, everything: bool) -> anyhow::Result<()> {
    let context = || format!("no se pudo leer {}", dir.display());
    for entry in fs::read_dir(dir).with_context(context)? {
        let entry = entry.with_context(context)?;
        let file_name = entry.file_name();
        let Some(name) = file_name.to_str() else {
            continue;
        };
        let path = entry.path();
        if entry.file_type().with_context(context)?.is_dir() {
            // Temporales de la IA.
            if name.starts_with("segmento-") {
                fs::remove_dir_all(&path)
                    .with_context(|| format!("no se pudo borrar {}", path.display()))?;
            }
            continue;
        }
        let partial = name
            .strip_prefix("parcial_")
            .and_then(|rest| rest.strip_suffix(".mp4"))
            .is_some_and(|index| index.parse::<usize>().is_ok());
        let leftover = partial
            || is_subtitle_name(name)
            || is_font_name(name)
            || [
                OLD_AUDIO,
                AUDIO_PARTIAL,
                MANIFEST_PARTIAL,
                ENCODER_STATS,
                "progreso.txt",
                "salida.mp4",
                "salida.mkv",
                "lista.txt",
            ]
            .contains(&name);
        let work =
            name == MANIFEST || parse_audio_name(name).is_some() || Segment::parse(name).is_some();
        if leftover || (everything && work) {
            remove_file(&path)?;
        }
    }
    Ok(())
}

/// Bloquea la carpeta `dir`. Devuelve `None` si el sistema de archivos no admite
/// bloqueos, en cuyo caso se trabaja sin él.
fn acquire(dir: &Path) -> anyhow::Result<Option<File>> {
    let path = dir.join(LOCK);
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&path)
        .with_context(|| format!("no se pudo crear {}", path.display()))?;
    let start = Instant::now();
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(Some(file)),
            // Un proceso lanzado por otro hilo puede retener un instante un
            // bloqueo ya soltado.
            Err(TryLockError::WouldBlock) if start.elapsed() < LOCK_WAIT => {
                thread::sleep(LOCK_RETRY);
            }
            Err(TryLockError::WouldBlock) => {
                anyhow::bail!("ya hay otra restauración de este vídeo en curso")
            }
            Err(TryLockError::Error(_)) => return Ok(None),
        }
    }
}

/// Fuerza a disco `from` y lo renombra a `to`.
pub(crate) fn commit(from: &Path, to: &Path) -> anyhow::Result<()> {
    // En Windows, `sync_all` exige abrir con escritura.
    OpenOptions::new()
        .write(true)
        .open(from)
        .and_then(|file| file.sync_all())
        .and_then(|()| fs::rename(from, to))
        .with_context(|| format!("no se pudo guardar {}", to.display()))
}

/// Ejecuta un análisis con `ffprobe`; `None` si el archivo está dañado.
fn probe<T>(
    cancel: &AtomicBool,
    attempt: impl Fn() -> anyhow::Result<T>,
) -> anyhow::Result<Option<T>> {
    // Se repite una vez: un fallo pasajero no debe costar horas de trabajo.
    for retry in [false, true] {
        if retry {
            thread::sleep(PROBE_RETRY);
        }
        let result = attempt();
        // Con Ctrl+C, `ffprobe` puede fallar sin que el archivo esté mal.
        if cancel.load(Ordering::Relaxed) {
            return Err(Cancelled.into());
        }
        match result {
            Ok(value) => return Ok(Some(value)),
            // No se pudo ejecutar: no dice nada del archivo.
            Err(error) if error.chain().any(|cause| cause.is::<io::Error>()) => return Err(error),
            Err(_) => {}
        }
    }
    Ok(None)
}

/// Carpeta de trabajo abierta y bloqueada.
///
/// Al soltarla se borra, salvo que quede algún segmento terminado y no se haya
/// completado el trabajo.
#[derive(Debug)]
pub(crate) struct WorkDir {
    path: PathBuf,
    lock: Option<File>,
    completed: bool,
}

impl WorkDir {
    /// Abre o crea en `parent` la carpeta del trabajo; con `restart`, descarta
    /// lo que hubiera guardado.
    pub(crate) fn open(parent: &Path, identity: &Identity, restart: bool) -> anyhow::Result<Self> {
        let path = parent.join(identity.folder());
        fs::create_dir_all(&path).with_context(|| {
            format!("no se pudo crear la carpeta de trabajo {}", path.display())
        })?;
        let lock = acquire(&path)?;
        if !restart && read_manifest(&path)?.is_some_and(|saved| !identity.matches(&saved)) {
            anyhow::bail!(
                "{} contiene otro trabajo o un manifiesto dañado; no se ha borrado nada. \
                 Empieza de cero con --restart",
                path.display()
            );
        }
        // Sin `restart` no se borra nada hasta comprobar los motores.
        if restart {
            clean(&path, true)?;
        }
        Ok(Self {
            path,
            lock,
            completed: false,
        })
    }

    /// Ruta de la carpeta.
    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    /// Comprueba que los motores y el plan sean los del trabajo guardado, o los
    /// anota si no hay ningún segmento terminado.
    pub(crate) fn bind(&self, identity: &Identity, details: &Details) -> anyhow::Result<()> {
        let started = !scan(&self.path)
            .with_context(|| format!("no se pudo leer {}", self.path.display()))?
            .is_empty();
        let advice = "No se ha borrado nada: recupera las condiciones anteriores y repite, \
                      o empieza de cero (--restart, o «Descartar» en la ventana)";

        if let Some(saved) = read_manifest(&self.path)? {
            let changed: Vec<(&str, String)> = details
                .fields()
                .into_iter()
                .filter(|(key, value)| saved.get(*key) != Some(value))
                .collect();
            if changed.is_empty() {
                return Ok(());
            }
            if started {
                let what = if changed
                    .iter()
                    .any(|(key, _)| Details::ENGINES.contains(key))
                {
                    "con otros motores"
                } else {
                    "con otro plan"
                };
                let differences: Vec<String> = changed
                    .iter()
                    .map(|(key, value)| {
                        let before = saved.get(*key).map_or("?", String::as_str);
                        format!("{key}: antes {before}, ahora {value}")
                    })
                    .collect();
                anyhow::bail!(
                    "el trabajo guardado en {} se hizo {what} ({}). {advice}",
                    self.path.display(),
                    differences.join("; ")
                );
            }
        } else if started {
            anyhow::bail!(
                "{} tiene segmentos sin manifiesto. {advice}",
                self.path.display()
            );
        }

        let partial = self.path.join(MANIFEST_PARTIAL);
        File::create(&partial)
            .and_then(|mut file| {
                file.write_all(render(identity, details).as_bytes())?;
                file.sync_all()
            })
            .and_then(|()| fs::rename(&partial, self.path.join(MANIFEST)))
            .context("no se pudo guardar el manifiesto del trabajo")
    }

    /// Verifica los segmentos guardados y devuelve los reutilizables; borra el
    /// primero dañado o ausente y todos los posteriores.
    ///
    /// `factor` son los fotogramas de salida por cada uno de entrada y
    /// `on_step` recibe el segmento que se va a verificar y cuántos hay.
    pub(crate) fn verify_segments(
        &self,
        ffprobe: &Path,
        chunks: &[Chunk],
        factor: u64,
        size: (u32, u32),
        cancel: &AtomicBool,
        on_step: &mut dyn FnMut(usize, usize),
    ) -> anyhow::Result<Vec<Segment>> {
        clean(&self.path, false)?;
        let all =
            scan(&self.path).with_context(|| format!("no se pudo leer {}", self.path.display()))?;
        let candidates = contiguous(&all);
        let mut good = Vec::new();
        for (number, &segment) in candidates.iter().enumerate() {
            if cancel.load(Ordering::Relaxed) {
                return Err(Cancelled.into());
            }
            on_step(number, candidates.len());
            let Some(chunk) = chunks.get(segment.index) else {
                break;
            };
            // Solo el final del vídeo puede tener menos fotogramas.
            if !segment.end && segment.frames != chunk.frames.saturating_mul(factor) {
                break;
            }
            let file = self.path.join(segment.name());
            let entries = probe(cancel, || {
                tools::probe_entries_with(
                    ffprobe,
                    &file,
                    "V:0",
                    "stream=width,height,nb_read_packets",
                    &["-count_packets"],
                )
            })?;
            let intact = entries.is_some_and(|entries| {
                let number =
                    |key: &str| entries.get(key).and_then(|value| value.parse::<u64>().ok());
                number("stream.width") == Some(u64::from(size.0))
                    && number("stream.height") == Some(u64::from(size.1))
                    && number("stream.nb_read_packets") == Some(segment.frames)
            });
            if !intact {
                break;
            }
            good.push(segment);
        }
        for segment in all.iter().filter(|segment| !good.contains(segment)) {
            remove_file(&self.path.join(segment.name()))?;
        }
        Ok(good)
    }

    /// Audio ya restaurado de la pista `a:position`, si lo hay y se puede leer.
    pub(crate) fn saved_audio(
        &self,
        ffprobe: &Path,
        position: usize,
        cancel: &AtomicBool,
    ) -> anyhow::Result<Option<PathBuf>> {
        let path = self.path.join(audio_name(position));
        if !path.is_file() {
            return Ok(None);
        }
        if probe(cancel, || AudioInfo::probe(ffprobe, &path))?
            .flatten()
            .is_some()
        {
            return Ok(Some(path));
        }
        remove_file(&path)?;
        Ok(None)
    }

    /// El trabajo terminó bien: la carpeta se borra.
    pub(crate) fn complete(mut self) {
        self.completed = true;
    }
}

impl Drop for WorkDir {
    fn drop(&mut self) {
        // Si no se puede leer, mejor conservarla.
        let keep = !self.completed
            && match scan(&self.path) {
                Ok(segments) => !segments.is_empty(),
                Err(_) => true,
            };
        if keep {
            return;
        }
        // Windows no deja borrar un archivo bloqueado.
        if cfg!(windows) {
            drop(self.lock.take());
        }
        // Un fallo al limpiar no cambia el resultado de la restauración.
        let _ = fs::remove_dir_all(&self.path);
    }
}

/// Trabajo guardado en `parent`, según los nombres y el manifiesto.
pub(crate) fn saved(parent: &Path, identity: &Identity) -> Option<SavedJob> {
    let path = parent.join(identity.folder());
    let manifest = read_manifest(&path).ok()??;
    if !identity.matches(&manifest) {
        return None;
    }
    let chunks = manifest.get("segmentos")?.parse().ok()?;
    let done = contiguous(&scan(&path).ok()?).len();
    (done > 0).then_some(SavedJob { done, chunks })
}

/// Borra el trabajo guardado en `parent`, si no está en uso.
pub(crate) fn discard(parent: &Path, identity: &Identity) -> anyhow::Result<()> {
    let path = parent.join(identity.folder());
    if !path.is_dir() {
        return Ok(());
    }
    let lock = acquire(&path)?;
    if cfg!(windows) {
        drop(lock);
    }
    fs::remove_dir_all(&path).with_context(|| format!("no se pudo borrar {}", path.display()))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::filters::{Preset, Upscale};
    use crate::tracks::Container;

    fn touch(path: &Path) {
        fs::write(path, b"x").expect("crear archivo");
    }

    fn details() -> Details {
        Details {
            encoder: "libx264",
            sr: "lanczos",
            interpolation: false,
            chunks: 4,
            size: (128, 96),
            fps: FrameRate::new(25, 1).expect("fps válido"),
        }
    }

    /// Deja guardado un trabajo de `options` con `done` de 4 segmentos.
    pub(crate) fn save_job(options: &Options, done: usize) {
        let input = &options.input;
        let parent = input.parent().expect("carpeta");
        let identity = Identity::new(input, options).expect("identidad");
        let work = WorkDir::open(parent, &identity, false).expect("abrir");
        work.bind(&identity, &details()).expect("manifiesto");
        for index in 0..done {
            let segment = Segment {
                index,
                frames: 50,
                end: false,
            };
            touch(&work.path().join(segment.name()));
        }
    }

    fn input(dir: &Path) -> (PathBuf, Identity) {
        let input = dir.join("peli.avi");
        touch(&input);
        let identity = Identity::new(&input, &Options::new(&input)).expect("identidad");
        (input, identity)
    }

    #[test]
    fn hash_estable() {
        assert_eq!(fnv1a(b""), 0xcbf2_9ce4_8422_2325);
        assert_eq!(fnv1a(b"a"), 0xaf63_dc4c_8601_ec8c);
        assert_eq!(fnv1a(b"foobar"), 0x8594_4171_f739_67e8);
    }

    #[test]
    fn el_manifiesto_va_y_vuelve() {
        let tmp = tempfile::tempdir().expect("directorio temporal");
        let (_, identity) = input(tmp.path());

        let manifest = parse(&render(&identity, &details()));

        assert!(identity.matches(&manifest));
        for (key, value) in details().fields() {
            assert_eq!(manifest.get(key), Some(&value), "{key}");
        }
        assert_eq!(escape("a\nb\\c\r"), "a\\nb\\\\c\\r");
    }

    #[test]
    fn cada_diferencia_de_identidad_cambia_la_carpeta() {
        let tmp = tempfile::tempdir().expect("directorio temporal");
        let (path, identity) = input(tmp.path());
        let folder = |options: &Options| {
            Identity::new(&options.input, options)
                .expect("identidad")
                .folder()
        };
        let base = Options::new(&path);
        assert_eq!(folder(&base), identity.folder());
        assert_eq!(identity.folder().len(), ".vidrestore-".len() + 16);

        let same = Options {
            output: Some("otra.mkv".into()),
            // Los segmentos sirven igual para MP4 que para MKV.
            container: Container::Mkv,
            restart: true,
            // El codificador se comprueba en el manifiesto.
            hardware: false,
            ..base.clone()
        };
        assert_eq!(folder(&same), identity.folder());

        let other = tmp.path().join("otra.avi");
        fs::copy(&path, &other).expect("copiar");
        let variants = [
            Options {
                input: other,
                ..base.clone()
            },
            Options {
                preset: Preset::Nuclear,
                ..base.clone()
            },
            Options {
                upscale: Upscale::X4,
                ..base.clone()
            },
            Options {
                double_fps: true,
                ..base.clone()
            },
            Options {
                codec: Codec::Hevc,
                ..base.clone()
            },
            Options {
                chunk_seconds: 10,
                ..base.clone()
            },
            Options {
                use_ai: false,
                ..base.clone()
            },
        ];
        for options in &variants {
            assert_ne!(folder(options), identity.folder(), "{options:?}");
        }

        let file = File::options().write(true).open(&path).expect("abrir");
        file.set_modified(UNIX_EPOCH + Duration::from_secs(1000))
            .expect("cambiar fecha");
        let dated = folder(&base);
        assert_ne!(dated, identity.folder());
        fs::write(&path, b"xx").expect("escribir");
        file.set_modified(UNIX_EPOCH + Duration::from_secs(1000))
            .expect("cambiar fecha");
        assert_ne!(folder(&base), dated);
    }

    #[test]
    fn nombres_de_segmento() {
        for (segment, name) in [
            ((0, 50, false), "segmento_00000_50.mp4"),
            ((12, 7, true), "segmento_00012_7_fin.mp4"),
        ] {
            let segment = Segment {
                index: segment.0,
                frames: segment.1,
                end: segment.2,
            };
            assert_eq!(segment.name(), name);
            assert_eq!(Segment::parse(name), Some(segment));
        }
        for name in [
            "segmento_0_50.mp4",
            "segmento_00000.mp4",
            "segmento_00000_50.mkv",
            "segmento_00000_50_otro.mp4",
            "parcial_0.mp4",
        ] {
            assert_eq!(Segment::parse(name), None, "{name}");
        }
    }

    #[test]
    fn nombres_de_audio() {
        for (position, name) in [
            (0, "audio_00.m4a"),
            (7, "audio_07.m4a"),
            (123, "audio_123.m4a"),
        ] {
            assert_eq!(audio_name(position), name);
            assert_eq!(parse_audio_name(name), Some(position));
        }
        for name in [
            "audio.m4a",
            "audio_1.m4a",
            "audio_001.m4a",
            "audio_+1.m4a",
            "audio_00.mp4",
            "parcial_audio.m4a",
        ] {
            assert_eq!(parse_audio_name(name), None, "{name}");
        }
    }

    #[test]
    fn la_limpieza_respeta_los_archivos_ajenos() {
        let tmp = tempfile::tempdir().expect("directorio temporal");
        let dir = tmp.path();
        let foreign = [
            "ajeno.txt",
            "parcial_mio.mp4",
            "salida.avi",
            "segmento_1.mp4",
            "audio_1.m4a",
            "audio_mio.m4a",
            "subtitulo_1.srt",
            "subtitulo_mio.srt",
            "subtitulo_1.ass",
            "subtitulo_00.ASS",
            "subtitulo_00.SUB",
            "subtitulo_1.idx",
            "subtitulo_00.vtt",
            "fuente_1.ttf",
            "fuente_00.TTF",
            "fuente_00.woff",
            "fuente_mia.otf",
        ];
        let work = [
            "audio_00.m4a",
            "audio_01.m4a",
            "segmento_00000_50.mp4",
            MANIFEST,
        ];
        let leftovers = [
            "audio.m4a",
            "subtitulo_00.srt",
            "subtitulo_12.srt",
            "subtitulo_01.ass",
            "subtitulo_02.ssa",
            "subtitulo_03.sub",
            "subtitulo_03.idx",
            "fuente_00.ttf",
            "fuente_01.otf",
            "fuente_12.ttc",
            "parcial_1.mp4",
            AUDIO_PARTIAL,
            "progreso.txt",
            ENCODER_STATS,
            "salida.mp4",
            "lista.txt",
        ];
        for name in foreign.iter().chain(&work).chain(&leftovers) {
            touch(&dir.join(name));
        }
        fs::create_dir(dir.join("segmento-abc")).expect("crear carpeta");
        touch(&dir.join("segmento-abc/1.png"));
        fs::create_dir(dir.join("fotos")).expect("crear carpeta");

        clean(dir, false).expect("limpiar");

        assert!(!dir.join("segmento-abc").exists());
        assert!(dir.join("fotos").exists());
        for name in foreign.iter().chain(&work) {
            assert!(dir.join(name).exists(), "{name}");
        }
        for name in leftovers {
            assert!(!dir.join(name).exists(), "{name}");
        }

        clean(dir, true).expect("limpiar");

        for name in foreign {
            assert!(dir.join(name).exists(), "{name}");
        }
        for name in work {
            assert!(!dir.join(name).exists(), "{name}");
        }
    }

    #[test]
    fn el_bloqueo_impide_otra_restauracion() {
        let tmp = tempfile::tempdir().expect("directorio temporal");
        let (_, identity) = input(tmp.path());
        let first = WorkDir::open(tmp.path(), &identity, false).expect("abrir");

        for restart in [false, true] {
            let error = WorkDir::open(tmp.path(), &identity, restart).expect_err("bloqueada");
            assert!(error.to_string().contains("en curso"), "{error}");
        }
        assert!(discard(tmp.path(), &identity).is_err());
        assert!(first.path().exists());

        drop(first);
        WorkDir::open(tmp.path(), &identity, false).expect("libre");
    }

    /// Un proceso recién lanzado retiene el bloqueo hasta que ejecuta su programa.
    #[cfg(unix)]
    #[test]
    fn el_bloqueo_tolera_que_se_lancen_procesos() {
        let tmp = tempfile::tempdir().expect("directorio temporal");
        let stop = AtomicBool::new(false);

        thread::scope(|scope| {
            for _ in 0..4 {
                scope.spawn(|| {
                    while !stop.load(Ordering::Relaxed) {
                        let _ = std::process::Command::new("true").status();
                    }
                });
            }
            let failures = (0..500).filter(|_| acquire(tmp.path()).is_err()).count();
            stop.store(true, Ordering::Relaxed);
            assert_eq!(failures, 0);
        });
    }

    #[test]
    fn solo_se_conserva_con_segmentos_sin_completar() {
        let tmp = tempfile::tempdir().expect("directorio temporal");
        let (path, identity) = input(tmp.path());
        let options = Options::new(&path);
        let folder = tmp.path().join(identity.folder());

        save_job(&options, 0);
        assert!(!folder.exists());
        assert_eq!(saved(tmp.path(), &identity), None);

        save_job(&options, 2);
        assert_eq!(
            saved(tmp.path(), &identity),
            Some(SavedJob { done: 2, chunks: 4 })
        );
        let work = WorkDir::open(tmp.path(), &identity, false).expect("abrir");
        let other = Details {
            encoder: "h264_nvenc",
            ..details()
        };
        let error = work.bind(&identity, &other).expect_err("otro motor");
        assert!(error.to_string().contains("libx264"), "{error}");
        work.complete();
        assert!(!folder.exists());

        save_job(&options, 1);
        discard(tmp.path(), &identity).expect("descartar");
        assert!(!folder.exists());
        discard(tmp.path(), &identity).expect("nada que descartar");
    }
}
