//! Subtítulos `.srt`, `.ass`, `.ssa` y `.sub` sueltos junto al vídeo y en sus
//! subcarpetas.
//!
//! Un `.sub` puede ser MicroDVD (texto) o VobSub (imágenes, con su `.idx`); se
//! decide por el contenido.
//!
//! Se reconocen `<vídeo>.srt` y `<vídeo>.<sufijos>.srt` (igual con las demás
//! extensiones), donde los sufijos indican el idioma (`es`, `spa`, `español`, `pt-BR`) o una
//! marca (`forced`, `sdh`, `default`). En subcarpetas se admiten además otros
//! nombres (`Subs/2_English.srt`) cuando se sabe de qué vídeo son (ver
//! [`find`]). Los originales no se tocan: en la carpeta de trabajo se deja una
//! copia en UTF-8.

use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use anyhow::Context;

use crate::folders;
use crate::resume;
use crate::tools;
use crate::tracks::Tags;

/// Tamaño máximo del `.sub` de un VobSub.
const MAX_VOBSUB_BYTES: u64 = 500 * 1024 * 1024;

/// Comienzo de un `.sub` de VobSub (cabecera de paquete MPEG).
const PACK_HEADER: [u8; 4] = [0, 0, 1, 0xBA];

/// Extensiones de los archivos de vídeo.
pub(crate) const VIDEO_EXTENSIONS: [&str; 18] = [
    "mkv", "mp4", "m4v", "avi", "mov", "mpg", "mpeg", "ts", "m2ts", "mts", "vob", "wmv", "flv",
    "webm", "ogv", "3gp", "divx", "rmvb",
];

/// Nombres habituales de las carpetas de subtítulos.
const SUBTITLE_FOLDERS: [&str; 8] = [
    "sub",
    "subs",
    "subtitle",
    "subtitles",
    "subtitulo",
    "subtitulos",
    "subtítulo",
    "subtítulos",
];

/// Tamaño máximo: un archivo mayor no es de subtítulos.
const MAX_BYTES: u64 = 20 * 1024 * 1024;

/// Código ISO 639-2 (variante B, la de Matroska) de cada idioma, seguido de sus
/// otros códigos y de sus nombres habituales.
const LANGUAGES: [(&str, &[&str]); 39] = [
    (
        "spa",
        &["es", "español", "espanol", "spanish", "castellano"],
    ),
    ("eng", &["en", "inglés", "ingles", "english"]),
    ("fre", &["fr", "fra", "francés", "frances", "french"]),
    ("ger", &["de", "deu", "alemán", "aleman", "german"]),
    ("ita", &["it", "italiano", "italian"]),
    ("por", &["pt", "portugués", "portugues", "portuguese"]),
    ("cat", &["ca", "catalán", "catalan"]),
    ("baq", &["eu", "eus", "euskera", "vasco", "basque"]),
    ("glg", &["gl", "gallego", "galician"]),
    (
        "dut",
        &[
            "nl",
            "nld",
            "neerlandés",
            "neerlandes",
            "holandés",
            "holandes",
            "dutch",
        ],
    ),
    ("swe", &["sv", "sueco", "swedish"]),
    ("nor", &["no", "noruego", "norwegian"]),
    ("dan", &["da", "danés", "danes", "danish"]),
    (
        "fin",
        &["fi", "finés", "fines", "finlandés", "finlandes", "finnish"],
    ),
    ("ice", &["is", "isl", "islandés", "islandes", "icelandic"]),
    ("pol", &["pl", "polaco", "polish"]),
    ("cze", &["cs", "ces", "checo", "czech"]),
    ("slo", &["sk", "slk", "eslovaco", "slovak"]),
    ("hun", &["hu", "húngaro", "hungaro", "hungarian"]),
    ("rum", &["ro", "ron", "rumano", "romanian"]),
    ("bul", &["bg", "búlgaro", "bulgaro", "bulgarian"]),
    ("gre", &["el", "ell", "griego", "greek"]),
    ("rus", &["ru", "ruso", "russian"]),
    ("ukr", &["uk", "ucraniano", "ukrainian"]),
    ("srp", &["sr", "serbio", "serbian"]),
    ("hrv", &["hr", "croata", "croatian"]),
    ("slv", &["sl", "esloveno", "slovenian"]),
    ("tur", &["tr", "turco", "turkish"]),
    ("ara", &["ar", "árabe", "arabe", "arabic"]),
    ("heb", &["he", "hebreo", "hebrew"]),
    ("hin", &["hi", "hindi"]),
    ("chi", &["zh", "zho", "chino", "chinese"]),
    ("jpn", &["ja", "japonés", "japones", "japanese"]),
    ("kor", &["ko", "coreano", "korean"]),
    ("tha", &["th", "tailandés", "tailandes", "thai"]),
    ("vie", &["vi", "vietnamita", "vietnamese"]),
    ("ind", &["id", "indonesio", "indonesian"]),
    ("may", &["ms", "msa", "malayo", "malay"]),
    ("per", &["fa", "fas", "persa", "persian"]),
];

/// Formato de un archivo de subtítulos suelto.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    /// SubRip.
    Srt,
    /// Advanced SubStation Alpha.
    Ass,
    /// SubStation Alpha.
    Ssa,
    /// MicroDVD (`.sub` de texto).
    MicroDvd,
    /// VobSub (`.sub` de imágenes, con su `.idx`).
    VobSub,
}

impl Format {
    /// Formato de los archivos con `extension`, sin distinguir mayúsculas; `None`
    /// en los `.sub`, que se deciden por su contenido.
    pub fn from_extension(extension: &str) -> Option<Self> {
        [Format::Srt, Format::Ass, Format::Ssa]
            .into_iter()
            .find(|format| extension.eq_ignore_ascii_case(format.extension()))
    }

    /// Extensión de sus archivos.
    pub fn extension(self) -> &'static str {
        match self {
            Format::Srt => "srt",
            Format::Ass => "ass",
            Format::Ssa => "ssa",
            Format::MicroDvd | Format::VobSub => "sub",
        }
    }

    /// Nombre de su formato de entrada en `ffmpeg`.
    pub fn demuxer(self) -> &'static str {
        match self {
            Format::Srt => "srt",
            Format::Ass | Format::Ssa => "ass",
            Format::MicroDvd => "microdvd",
            Format::VobSub => "vobsub",
        }
    }

    /// Nombre del códec según `ffprobe`.
    pub fn codec(self) -> &'static str {
        match self {
            Format::Srt => "subrip",
            Format::Ass | Format::Ssa => "ass",
            Format::MicroDvd => "microdvd",
            Format::VobSub => "dvd_subtitle",
        }
    }
}

/// Archivo de subtítulos suelto.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sidecar {
    /// Ruta del original.
    pub path: PathBuf,
    /// Ruta relativa a la carpeta del vídeo.
    pub relative: PathBuf,
    /// Formato, según su extensión.
    pub format: Format,
    /// Metadatos deducidos de su nombre.
    pub tags: Tags,
    /// El `.idx` de un VobSub.
    pub index_file: Option<PathBuf>,
}

impl Sidecar {
    /// Ruta relativa a la carpeta del vídeo, para los avisos.
    pub(crate) fn name(&self) -> String {
        self.relative.to_string_lossy().into_owned()
    }
}

/// Código de tres letras del idioma `text`, en minúsculas.
pub(crate) fn language(text: &str) -> Option<&'static str> {
    LANGUAGES
        .iter()
        .find(|(code, aliases)| *code == text || aliases.contains(&text))
        .map(|&(code, _)| code)
}

/// Idioma de un código con región (`es-419`, `pt_BR`).
fn regional_language(text: &str) -> Option<&'static str> {
    let (base, region) = text.split_once(['-', '_'])?;
    let country = region.len() == 2 && region.bytes().all(|byte| byte.is_ascii_alphabetic());
    let area = region.len() == 3 && region.bytes().all(|byte| byte.is_ascii_digit());
    if !matches!(base.len(), 2 | 3) || !(country || area) {
        return None;
    }
    language(base)
}

/// Metadatos que indica `suffix`; `None` si alguna parte no se reconoce.
fn parse_suffix(suffix: &str) -> Option<Tags> {
    let alone = !suffix.contains('.');
    let mut tags = Tags::default();
    let (mut default, mut forced, mut impaired) = (false, false, false);

    for part in suffix.split('.') {
        let lower = part.to_lowercase();
        match lower.as_str() {
            "forced" | "forzado" | "forzados" => forced = true,
            "sdh" | "cc" => impaired = true,
            "default" => default = true,
            // Es hindi solo si va sola; tras un idioma, «hearing impaired».
            "hi" if tags.language.is_some() => impaired = true,
            "hi" if !alone => return None,
            other => {
                let code = match language(other) {
                    Some(code) => code,
                    None => {
                        let code = regional_language(other)?;
                        tags.title = Some(part.to_string());
                        code
                    }
                };
                if tags.language.replace(code.to_string()).is_some() {
                    return None;
                }
            }
        }
    }

    tags.flags = [
        ("default", default),
        ("forced", forced),
        ("hearing_impaired", impaired),
    ]
    .into_iter()
    .filter_map(|(flag, active)| active.then_some(flag))
    .collect();
    Some(tags)
}

/// Separa el nombre de un archivo y su extensión.
fn split_extension(name: &str) -> (&str, &str) {
    name.rsplit_once('.')
        .filter(|(stem, _)| !stem.is_empty())
        .unwrap_or((name, ""))
}

/// Indica si `name` es un archivo de subtítulos suelto.
fn is_subtitle(name: &str) -> bool {
    let extension = split_extension(name).1;
    Format::from_extension(extension).is_some() || extension.eq_ignore_ascii_case("sub")
}

/// Indica si `line` es un texto de un MicroDVD: empieza por `{número}{número}`.
fn is_microdvd(line: &str) -> bool {
    fn number(text: &str) -> Option<&str> {
        let (digits, rest) = text.strip_prefix('{')?.split_once('}')?;
        let valid = !digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit());
        valid.then_some(rest)
    }
    number(line.trim_start()).and_then(number).is_some()
}

/// Formato del `.sub` `path`, según su contenido; `indexed` indica si tiene su
/// `.idx`.
fn sub_format(path: &Path, indexed: bool, name: &str) -> anyhow::Result<Format> {
    let context = || format!("no se pudo leer {name}");
    let mut reader = File::open(path).with_context(context)?.take(4);
    let mut bytes = Vec::new();
    reader.read_to_end(&mut bytes).with_context(context)?;
    if bytes == PACK_HEADER {
        if indexed {
            return Ok(Format::VobSub);
        }
        anyhow::bail!("{name} parece un subtítulo de DVD y falta su .idx");
    }
    reader.set_limit(MAX_BYTES);
    reader.read_to_end(&mut bytes).with_context(context)?;
    if decode(&bytes).0.lines().any(is_microdvd) {
        return Ok(Format::MicroDvd);
    }
    anyhow::bail!("{name} no es un formato .sub admitido (MicroDVD o VobSub)")
}

/// Metadatos de un subtítulo que no lleva el nombre del vídeo, como
/// `2_Latin American Spanish`.
fn describe(base: &str) -> Tags {
    const SEPARATORS: [char; 8] = ['_', '-', '.', ' ', '(', ')', '[', ']'];

    let unnumbered = base.trim_start_matches(|letter: char| letter.is_ascii_digit());
    let name = Some(unnumbered.trim_start_matches(['_', '-', '.', ' ']))
        .filter(|name| name.len() < unnumbered.len() && !name.is_empty())
        .unwrap_or(base);

    let mut tags = Tags::default();
    let (mut forced, mut impaired) = (false, false);
    let mut others = Vec::new();
    for part in base.split(SEPARATORS) {
        if part.bytes().all(|byte| byte.is_ascii_digit()) {
            continue;
        }
        let lower = part.to_lowercase();
        match lower.as_str() {
            "forced" | "forzado" | "forzados" => forced = true,
            "sdh" | "cc" => impaired = true,
            _ => others.push(lower),
        }
    }

    // Los nombres de idioma tienen más de tres letras; los códigos, no.
    let is_name = |part: &str| part.chars().count() > 3;
    let mut unknown = false;
    if let Some(code) = regional_language(name) {
        tags.language = Some(code.to_string());
        unknown = true;
    } else {
        for part in &others {
            // Un código solo vale si va solo: `no` o `may` son palabras.
            let code = language(part).filter(|_| is_name(part) || others.len() == 1);
            match code {
                Some(code) if tags.language.is_none() => tags.language = Some(code.to_string()),
                _ => unknown = true,
            }
        }
    }
    if unknown || tags.language.is_none() {
        tags.title = Some(name.to_string());
    }

    tags.flags = [("forced", forced), ("hearing_impaired", impaired)]
        .into_iter()
        .filter_map(|(flag, active)| active.then_some(flag))
        .collect();
    tags
}

/// Indica si el vídeo `name` de la carpeta principal puede tener sus propios
/// subtítulos: no es la entrada, ni una salida del programa, ni una muestra.
fn is_other_video(name: &str, input: &str, stem: &str) -> bool {
    let name = name.to_lowercase();
    let base = split_extension(&name).0;
    let output = base
        .strip_prefix(&format!("{}_restaurado", stem.to_lowercase()))
        .is_some_and(|rest| {
            rest.is_empty()
                || rest.strip_prefix('_').is_some_and(|number| {
                    !number.is_empty() && number.bytes().all(|byte| byte.is_ascii_digit())
                })
        });
    name != input.to_lowercase() && base != "sample" && !output
}

/// Busca los `.srt`, `.ass`, `.ssa` y `.sub` de `input` en su carpeta y sus
/// subcarpetas, por niveles y por ruta.
///
/// Los que llevan el nombre del vídeo se admiten en cualquier carpeta, salvo que
/// en una subcarpeta haya un vídeo con ese nombre; de los que se llaman igual,
/// solo los de la carpeta más cercana. Los demás, solo en subcarpetas sin vídeos
/// que estén dentro de una llamada como el vídeo o, si no hay otros vídeos en la
/// principal, dentro de una de subtítulos.
///
/// Devuelve también los avisos: nada de lo que falle aquí impide restaurar.
pub fn find(input: &Path) -> (Vec<Sidecar>, Vec<String>) {
    find_limited(input, folders::MAX_ENTRIES)
}

/// [`find`] leyendo como mucho `limit` entradas.
fn find_limited(input: &Path, limit: usize) -> (Vec<Sidecar>, Vec<String>) {
    let mut found = Vec::new();
    let mut warnings = Vec::new();
    let (Some(dir), Some(stem)) = (input.parent(), input.file_stem()) else {
        return (found, warnings);
    };
    let dir = if dir.as_os_str().is_empty() {
        Path::new(".")
    } else {
        dir
    };
    let stem = stem.to_string_lossy();
    let lower_stem = stem.to_lowercase();
    let input_name = input.file_name().unwrap_or_default().to_string_lossy();

    let walk = folders::walk(dir, limit);
    if let Some(error) = &walk.error {
        warnings.push(format!(
            "no se pudieron buscar subtítulos sueltos en {}: {error}",
            dir.display()
        ));
    }
    if walk.truncated {
        warnings.push(
            "la carpeta del vídeo tiene demasiados archivos y no se revisó entera; puede \
             faltar algún subtítulo suelto"
                .to_string(),
        );
    }
    let files: Vec<(String, &PathBuf, &Path)> = walk
        .files
        .iter()
        .filter_map(|path| {
            let name = path.file_name()?.to_string_lossy().into_owned();
            Some((name, path, path.parent().unwrap_or(dir)))
        })
        .collect();

    // Lo que hay en cada carpeta, para no recorrer la lista con cada subtítulo.
    let mut companions = HashSet::new();
    let mut videos = HashSet::new();
    let mut namesakes = HashSet::new();
    let mut other_videos = false;
    let mut indexes = HashMap::new();
    for (name, path, folder) in &files {
        if is_subtitle(name) {
            continue;
        }
        let (base, extension) = split_extension(name);
        // Un `.idx` acompaña a su `.sub`; no es «otro archivo» de ese nombre.
        if extension.eq_ignore_ascii_case("idx") {
            indexes.insert((*folder, base.to_ascii_lowercase()), *path);
            continue;
        }
        companions.insert((*folder, base.to_ascii_lowercase()));
        if VIDEO_EXTENSIONS
            .iter()
            .any(|video| extension.eq_ignore_ascii_case(video))
        {
            videos.insert(*folder);
            if base.eq_ignore_ascii_case(&stem) {
                namesakes.insert(*folder);
            }
            other_videos |= *folder == dir && is_other_video(name, &input_name, &stem);
        }
    }

    // Carpeta más cercana en la que está cada nombre.
    let mut nearest = HashMap::new();
    // Subtítulos que no se sabe de qué vídeo son, y la carpeta del primero.
    let mut ambiguous = 0;
    let mut ambiguous_folder = String::new();
    for (name, path, folder) in &files {
        let (path, folder) = (*path, *folder);
        if !is_subtitle(name) {
            continue;
        }
        let (base, extension) = split_extension(name);
        let relative = path.strip_prefix(dir).unwrap_or(path).to_path_buf();
        let suffix = base
            .get(..stem.len())
            .filter(|start| start.eq_ignore_ascii_case(&stem))
            .and_then(|_| base.get(stem.len()..)?.strip_prefix('.'));

        let tags = if suffix.is_some() || base.eq_ignore_ascii_case(&stem) {
            if folder != dir && namesakes.contains(folder) || !path.is_file() {
                continue;
            }
            if *nearest.entry(name.to_lowercase()).or_insert(folder) != folder {
                continue;
            }
            suffix.map_or_else(|| Some(Tags::default()), parse_suffix)
        } else {
            if folder == dir || videos.contains(folder) {
                continue;
            }
            let folders: Vec<String> = relative
                .parent()
                .into_iter()
                .flat_map(Path::components)
                .map(|part| part.as_os_str().to_string_lossy().into_owned())
                .collect();
            let own = folders.iter().any(|part| part.to_lowercase() == lower_stem);
            let shared = folders
                .first()
                .filter(|first| SUBTITLE_FOLDERS.contains(&first.to_lowercase().as_str()));
            if !own && shared.is_none() || !path.is_file() {
                continue;
            }
            if !own && other_videos {
                if ambiguous == 0 {
                    ambiguous_folder = shared.cloned().unwrap_or_default();
                }
                ambiguous += 1;
                continue;
            }
            Some(describe(base))
        };

        let key = (folder, base.to_ascii_lowercase());
        let Some(tags) = tags else {
            // Si hay otro archivo con ese mismo nombre, el subtítulo es suyo.
            if !companions.contains(&key) {
                let shown = relative.display();
                let extension = extension.to_ascii_lowercase();
                warnings.push(format!(
                    "se ignora {shown}: no se reconoce su sufijo; usa, por ejemplo, \
                     {stem}.es.{extension}"
                ));
            }
            continue;
        };
        let index_file = indexes.get(&key).filter(|index| index.is_file());
        let format = match Format::from_extension(extension) {
            Some(format) => format,
            None => match sub_format(path, index_file.is_some(), &relative.to_string_lossy()) {
                Ok(format) => format,
                Err(error) => {
                    warnings.push(format!("{error:#}"));
                    continue;
                }
            },
        };
        found.push(Sidecar {
            path: path.clone(),
            relative,
            format,
            tags,
            index_file: index_file
                .filter(|_| format == Format::VobSub)
                .map(|&index| index.clone()),
        });
    }
    if ambiguous > 0 {
        let (verb, noun, be, give) = if ambiguous == 1 {
            ("incluye", "subtítulo", "es", "ponle")
        } else {
            ("incluyen", "subtítulos", "son", "ponles")
        };
        warnings.push(format!(
            "no se {verb} {ambiguous} {noun} de {ambiguous_folder} porque hay varios vídeos y \
             no se sabe de cuál {be}; {give} el nombre del vídeo, por ejemplo {stem}.es.srt"
        ));
    }
    (found, warnings)
}

/// Carácter de un byte en Windows-1252.
fn windows_1252(byte: u8) -> char {
    /// De 0x80 a 0x9F; el resto coincide con Unicode.
    const HIGH: [char; 32] = [
        '\u{20AC}', '\u{FFFD}', '\u{201A}', '\u{0192}', '\u{201E}', '\u{2026}', '\u{2020}',
        '\u{2021}', '\u{02C6}', '\u{2030}', '\u{0160}', '\u{2039}', '\u{0152}', '\u{FFFD}',
        '\u{017D}', '\u{FFFD}', '\u{FFFD}', '\u{2018}', '\u{2019}', '\u{201C}', '\u{201D}',
        '\u{2022}', '\u{2013}', '\u{2014}', '\u{02DC}', '\u{2122}', '\u{0161}', '\u{203A}',
        '\u{0153}', '\u{FFFD}', '\u{017E}', '\u{0178}',
    ];
    match byte {
        0x80..=0x9F => HIGH[usize::from(byte - 0x80)],
        _ => char::from(byte),
    }
}

/// Texto UTF-16 cuyas unidades se leen con `unit`.
fn utf16(bytes: &[u8], unit: fn([u8; 2]) -> u16) -> String {
    let units = bytes.as_chunks::<2>().0.iter().map(|&pair| unit(pair));
    char::decode_utf16(units)
        .map(|result| result.unwrap_or(char::REPLACEMENT_CHARACTER))
        .collect()
}

/// Convierte `bytes` a texto sin BOM; indica si hubo que suponer Windows-1252.
///
/// Reconoce UTF-8 y, con BOM, UTF-16.
pub fn decode(bytes: &[u8]) -> (String, bool) {
    if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        return (utf16(rest, u16::from_le_bytes), false);
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        return (utf16(rest, u16::from_be_bytes), false);
    }
    let bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    match std::str::from_utf8(bytes) {
        Ok(text) => (text.to_string(), false),
        Err(_) => (bytes.iter().copied().map(windows_1252).collect(), true),
    }
}

/// Indica si `line` es un texto de un ASS.
fn is_dialogue(line: &str) -> bool {
    const PREFIX: &str = "Dialogue:";
    line.trim_start()
        .get(..PREFIX.len())
        .is_some_and(|start| start.eq_ignore_ascii_case(PREFIX))
}

/// Deja en `dir` la copia en UTF-8 del subtítulo número `index`; indica si hubo
/// que suponer que estaba en Windows-1252.
///
/// # Errores
///
/// Falla si no se puede leer o escribir, si supera los 20 MB o si no contiene
/// ningún texto con sus tiempos.
pub fn prepare(sidecar: &Sidecar, dir: &Path, index: usize) -> anyhow::Result<bool> {
    let name = sidecar.name();
    let context = || format!("no se pudo leer {name}");
    let copy_context = || format!("no se pudo copiar {name}");
    let size = fs::metadata(&sidecar.path).with_context(context)?.len();
    let copy = dir.join(resume::subtitle_name(index, sidecar.format));

    if sidecar.format == Format::VobSub {
        let Some(idx) = &sidecar.index_file else {
            anyhow::bail!("{name} parece un subtítulo de DVD y falta su .idx");
        };
        if size > MAX_VOBSUB_BYTES {
            anyhow::bail!("{name} supera los 500 MB");
        }
        if fs::metadata(idx).with_context(context)?.len() > MAX_BYTES {
            anyhow::bail!("el .idx de {name} supera los 20 MB");
        }
        let text = fs::read(idx).with_context(context)?;
        fs::write(dir.join(resume::subtitle_index_name(index)), text).with_context(copy_context)?;
        // Por partes y sin `fs::copy`, que copiaría el permiso de solo lectura.
        File::open(&sidecar.path)
            .and_then(|mut source| {
                File::create(&copy).and_then(|mut target| io::copy(&mut source, &mut target))
            })
            .with_context(copy_context)?;
        return Ok(false);
    }

    if size > MAX_BYTES {
        anyhow::bail!("{name} supera los 20 MB");
    }
    let (text, assumed) = decode(&fs::read(&sidecar.path).with_context(context)?);
    let (complete, mark) = match sidecar.format {
        Format::Srt => (text.contains("-->"), "-->"),
        Format::Ass | Format::Ssa => (text.lines().any(is_dialogue), "Dialogue:"),
        // VobSub ya se ha copiado.
        Format::MicroDvd | Format::VobSub => (text.lines().any(is_microdvd), "{inicio}{fin}"),
    };
    if !complete {
        anyhow::bail!("{name} no contiene ningún subtítulo (falta «{mark}»)");
    }
    fs::write(copy, text).with_context(copy_context)?;
    Ok(assumed)
}

/// Metadatos de cada subtítulo del VobSub `sidecar`, ya copiado en `dir` con el
/// número `index`.
///
/// El idioma del nombre solo vale si hay un único flujo; el título y las marcas,
/// para todos.
///
/// # Errores
///
/// Falla si `ffprobe` no encuentra ningún subtítulo.
pub fn vobsub_tracks(
    ffprobe: &Path,
    sidecar: &Sidecar,
    dir: &Path,
    index: usize,
) -> anyhow::Result<Vec<Tags>> {
    let name = sidecar.name();
    let context = || format!("no se pudo leer ningún subtítulo de {name}");
    let streams = tools::probe_streams_with(
        ffprobe,
        &dir.join(resume::subtitle_index_name(index)),
        "s",
        "stream=index:stream_tags=language",
        &["-f", "vobsub"],
    )
    .with_context(context)?;
    if streams.is_empty() {
        anyhow::bail!(context());
    }

    let single = streams.len() == 1;
    Ok(streams
        .iter()
        .map(|entries| {
            let own = Tags::from_entries(entries)
                .language
                .and_then(|code| language(&code.to_lowercase()))
                .map(str::to_string);
            let mut tags = sidecar.tags.clone();
            tags.language = if single { tags.language.or(own) } else { own };
            tags
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tags(language: Option<&str>, title: Option<&str>, flags: &[&'static str]) -> Tags {
        Tags {
            language: language.map(str::to_string),
            title: title.map(str::to_string),
            flags: flags.to_vec(),
        }
    }

    fn folder(names: &[&str]) -> tempfile::TempDir {
        let tmp = tempfile::tempdir().expect("directorio temporal");
        for name in names {
            let path = tmp.path().join(name);
            fs::create_dir_all(path.parent().expect("carpeta")).expect("crear carpeta");
            fs::write(path, b"x").expect("crear archivo");
        }
        tmp
    }

    /// Nombres hallados, con `/` como separador en cualquier sistema.
    fn names(found: &[Sidecar]) -> Vec<String> {
        found
            .iter()
            .map(|sidecar| sidecar.name().replace('\\', "/"))
            .collect()
    }

    #[test]
    fn busca_en_las_subcarpetas() {
        let tmp = folder(&[
            "peli.avi",
            "Subs/peli.es.srt",
            "Subs/Español/peli.ass",
            "a/b/c/d/peli.srt",
        ]);

        let (found, warnings) = find(&tmp.path().join("peli.avi"));

        assert_eq!(names(&found), ["Subs/peli.es.srt", "Subs/Español/peli.ass"]);
        assert!(warnings.is_empty(), "{warnings:?}");
    }

    #[test]
    fn ignora_los_de_un_video_con_el_mismo_nombre() {
        let tmp = folder(&[
            "peli.avi",
            "Otra/Peli.AVI",
            "Otra/peli.srt",
            "Otra/peli.es.srt",
            "Otra/peli.raro.srt",
            "Info/peli.nfo",
            "Info/peli.jpg",
            "Info/peli.es.srt",
        ]);

        let (found, warnings) = find(&tmp.path().join("peli.avi"));

        assert_eq!(names(&found), ["Info/peli.es.srt"]);
        assert!(warnings.is_empty(), "{warnings:?}");
    }

    #[test]
    fn de_los_repetidos_gana_el_cercano() {
        let tmp = folder(&[
            "peli.avi",
            "peli.es.srt",
            "Subs/Peli.ES.srt",
            "Subs/peli.raro.srt",
            "Subs/Mas/peli.raro.srt",
            "Subs/Mas/peli.es.srt",
        ]);

        let (found, warnings) = find(&tmp.path().join("peli.avi"));

        assert_eq!(names(&found), ["peli.es.srt"]);
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        let shown = Path::new("Subs").join("peli.raro.srt");
        assert!(
            warnings[0].contains(&shown.display().to_string()),
            "{warnings:?}"
        );
    }

    #[test]
    fn avisa_si_no_revisa_la_carpeta_entera() {
        let tmp = folder(&["peli.srt", "peli.es.srt", "peli.fr.srt"]);
        let input = tmp.path().join("peli.avi");

        let (found, warnings) = find_limited(&input, 2);

        assert_eq!(found.len(), 2);
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(warnings[0].contains("demasiados archivos"), "{warnings:?}");
        assert!(find_limited(&input, 3).1.is_empty());
    }

    #[test]
    fn admite_otros_nombres_en_carpetas_del_video() {
        let tmp = folder(&[
            "peli.avi",
            "otro.avi",
            "Subs/Peli/2_English.srt",
            "peli/English.srt",
        ]);

        let (found, warnings) = find(&tmp.path().join("peli.avi"));

        assert_eq!(
            names(&found),
            ["peli/English.srt", "Subs/Peli/2_English.srt"]
        );
        assert!(warnings.is_empty(), "{warnings:?}");
    }

    #[test]
    fn admite_otros_nombres_en_subtitulos_si_hay_un_solo_video() {
        let tmp = folder(&[
            "Peli.avi",
            "Peli_restaurado.mp4",
            "peli_restaurado_2.mkv",
            "Sample.mkv",
            "Subs/2_English.srt",
            "Subs/peli/2_English.srt",
            "subtítulos/3_es.ass",
        ]);

        let (found, warnings) = find(&tmp.path().join("Peli.avi"));

        assert_eq!(
            names(&found),
            [
                "Subs/2_English.srt",
                "subtítulos/3_es.ass",
                "Subs/peli/2_English.srt"
            ]
        );
        assert!(warnings.is_empty(), "{warnings:?}");
    }

    #[test]
    fn con_varios_videos_avisa_una_sola_vez() {
        let tmp = folder(&[
            "peli.avi",
            "otro.mkv",
            "Subs/2_English.srt",
            "Subs/3_es.srt",
        ]);

        let (found, warnings) = find(&tmp.path().join("peli.avi"));

        assert!(found.is_empty(), "{found:?}");
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        for expected in ["2 subtítulos de Subs", "peli.es.srt"] {
            assert!(warnings[0].contains(expected), "{warnings:?}");
        }
    }

    #[test]
    fn ignora_otros_nombres_sin_saber_de_que_video_son() {
        let tmp = folder(&[
            "peli.avi",
            "English.srt",
            "Extras/English.srt",
            "Extras/Subs/English.srt",
            "Subs/otro.mp4",
            "Subs/2_English.srt",
            "peli/x.avi",
            "peli/English.srt",
        ]);

        let (found, warnings) = find(&tmp.path().join("peli.avi"));

        assert!(found.is_empty(), "{found:?}");
        assert!(warnings.is_empty(), "{warnings:?}");
    }

    #[test]
    fn describe_los_otros_nombres() {
        for (base, expected) in [
            ("2_English", tags(Some("eng"), None, &[])),
            (
                "English (SDH)",
                tags(Some("eng"), None, &["hearing_impaired"]),
            ),
            ("3_es", tags(Some("spa"), None, &[])),
            ("2_No Subs", tags(None, Some("No Subs"), &[])),
            ("2_pt-BR", tags(Some("por"), Some("pt-BR"), &[])),
            ("es_419", tags(Some("spa"), Some("es_419"), &[])),
            (
                "Latin American Spanish",
                tags(Some("spa"), Some("Latin American Spanish"), &[]),
            ),
            ("4_Spanish_forced", tags(Some("spa"), None, &["forced"])),
            ("2", tags(None, Some("2"), &[])),
        ] {
            assert_eq!(describe(base), expected, "{base}");
        }
    }

    #[test]
    fn reconoce_los_sufijos() {
        for (suffix, expected) in [
            ("es", tags(Some("spa"), None, &[])),
            ("SPA", tags(Some("spa"), None, &[])),
            ("Español", tags(Some("spa"), None, &[])),
            ("ESPAÑOL", tags(Some("spa"), None, &[])),
            ("fra", tags(Some("fre"), None, &[])),
            ("fre", tags(Some("fre"), None, &[])),
            ("deu", tags(Some("ger"), None, &[])),
            ("es-419", tags(Some("spa"), Some("es-419"), &[])),
            ("pt-BR", tags(Some("por"), Some("pt-BR"), &[])),
            ("es_MX", tags(Some("spa"), Some("es_MX"), &[])),
            ("forzados", tags(None, None, &["forced"])),
            (
                "en.SDH.default",
                tags(Some("eng"), None, &["default", "hearing_impaired"]),
            ),
            ("es.forced", tags(Some("spa"), None, &["forced"])),
            ("hi", tags(Some("hin"), None, &[])),
            ("en.hi", tags(Some("eng"), None, &["hearing_impaired"])),
        ] {
            assert_eq!(parse_suffix(suffix), Some(expected), "{suffix}");
        }
        for suffix in [
            "",
            "parte2",
            "es.en",
            "es.parte2",
            "hi.forced",
            "es-",
            "xx-BR",
        ] {
            assert_eq!(parse_suffix(suffix), None, "{suffix}");
        }
    }

    #[test]
    fn busca_los_srt_del_video() {
        let tmp = folder(&[
            "Peli.avi",
            "peli.SRT",
            "PELI.es.srt",
            "peli.parte2.avi",
            "peli.parte2.srt",
            "peli.raro.srt",
            "peli2.srt",
            "otra.es.srt",
            "peli.es.idx",
        ]);
        fs::create_dir(tmp.path().join("peli.en.srt")).expect("crear carpeta");

        let (found, warnings) = find(&tmp.path().join("Peli.avi"));

        assert_eq!(names(&found), ["PELI.es.srt", "peli.SRT"]);
        assert_eq!(found[0].tags, tags(Some("spa"), None, &[]));
        assert_eq!(found[1].tags, Tags::default());
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(warnings[0].contains("peli.raro.srt"), "{warnings:?}");
        assert!(warnings[0].contains("Peli.es.srt"), "{warnings:?}");
    }

    #[test]
    fn busca_tambien_los_ass() {
        let tmp = folder(&[
            "peli.avi",
            "peli.ass",
            "peli.srt",
            "peli.es.ASS",
            "peli.parte2.avi",
            "peli.parte2.ass",
            "peli.ssa",
        ]);

        let (found, warnings) = find(&tmp.path().join("peli.avi"));

        assert_eq!(
            names(&found),
            ["peli.ass", "peli.es.ASS", "peli.srt", "peli.ssa"]
        );
        let formats: Vec<Format> = found.iter().map(|sidecar| sidecar.format).collect();
        assert_eq!(
            formats,
            [Format::Ass, Format::Ass, Format::Srt, Format::Ssa]
        );
        assert_eq!(found[1].tags, tags(Some("spa"), None, &[]));
        assert!(warnings.is_empty(), "{warnings:?}");
    }

    #[test]
    fn un_sub_se_decide_por_su_contenido() {
        let tmp = folder(&["peli.avi"]);
        let dir = tmp.path();
        let write = |name: &str, bytes: &[u8]| {
            fs::write(dir.join(name), bytes).expect("escribir");
        };
        write("peli.SUB", b"\0\0\x01\xBAdatos");
        write("PELI.idx", b"# VobSub");
        write("peli.en.sub", b"{1}{1}23.976\n{25}{50}hola\n");
        write("peli.es.Sub", b"\xEF\xBB\xBF{25}{50}se\xC3\xB1or\n");
        write("peli.fr.sub", b"\0\0\x01\xBAsin idx");
        write("peli.it.sub", b"00:00:01,000 --> 00:00:02,000\n");
        // Solo, no es un subtítulo.
        write("peli.de.idx", b"# VobSub");

        let (found, warnings) = find(&dir.join("peli.avi"));

        assert_eq!(names(&found), ["peli.SUB", "peli.en.sub", "peli.es.Sub"]);
        let formats: Vec<Format> = found.iter().map(|sidecar| sidecar.format).collect();
        assert_eq!(
            formats,
            [Format::VobSub, Format::MicroDvd, Format::MicroDvd]
        );
        assert_eq!(found[0].index_file, Some(dir.join("PELI.idx")));
        assert_eq!(found[1].index_file, None);
        assert_eq!(warnings.len(), 2, "{warnings:?}");
        assert!(
            warnings[0].contains("peli.fr.sub") && warnings[0].contains("falta su .idx"),
            "{warnings:?}"
        );
        assert!(
            warnings[1].contains("peli.it.sub") && warnings[1].contains("MicroDVD o VobSub"),
            "{warnings:?}"
        );

        let work = tempfile::tempdir().expect("directorio temporal");
        assert!(!prepare(&found[0], work.path(), 0).expect("preparar"));
        for (copy, original) in [
            ("subtitulo_00.sub", "peli.SUB"),
            ("subtitulo_00.idx", "PELI.idx"),
        ] {
            assert_eq!(
                fs::read(work.path().join(copy)).expect("copia"),
                fs::read(dir.join(original)).expect("original"),
                "{copy}"
            );
        }
    }

    #[test]
    fn un_idx_no_justifica_un_sufijo() {
        let tmp = folder(&["peli.avi", "peli.raro.srt", "peli.raro.idx"]);

        let (found, warnings) = find(&tmp.path().join("peli.avi"));

        assert!(found.is_empty(), "{found:?}");
        assert_eq!(warnings.len(), 1, "{warnings:?}");
    }

    #[test]
    fn reconoce_los_textos_de_microdvd() {
        for line in ["{1}{1}23.976", "  {25}{50}hola"] {
            assert!(is_microdvd(line), "{line}");
        }
        for line in [
            "",
            "{25}hola",
            "{}{50}x",
            "{a}{50}x",
            "[25][50]x",
            "x{1}{2}",
        ] {
            assert!(!is_microdvd(line), "{line}");
        }
    }

    #[test]
    fn un_subtitulo_no_justifica_a_otro() {
        let tmp = folder(&["peli.avi", "peli.parte2.ass", "peli.parte2.srt"]);

        let (found, warnings) = find(&tmp.path().join("peli.avi"));

        assert!(found.is_empty(), "{found:?}");
        assert_eq!(warnings.len(), 2, "{warnings:?}");
        assert!(warnings[0].contains("peli.es.ass"), "{warnings:?}");
        assert!(warnings[1].contains("peli.es.srt"), "{warnings:?}");
    }

    #[test]
    fn un_ass_necesita_algun_dialogue() {
        let tmp = tempfile::tempdir().expect("directorio temporal");
        let sidecar = Sidecar {
            path: tmp.path().join("peli.ass"),
            relative: "peli.ass".into(),
            format: Format::Ass,
            tags: Tags::default(),
            index_file: None,
        };

        fs::write(&sidecar.path, "[Events]\n  DIALOGUE: 0,x\n").expect("escribir");
        prepare(&sidecar, tmp.path(), 0).expect("preparar");
        assert!(tmp.path().join("subtitulo_00.ass").is_file());

        fs::write(&sidecar.path, "[Events]\n00:00:01,000 --> 00:00:02,000\n").expect("escribir");
        let error = prepare(&sidecar, tmp.path(), 0).expect_err("sin textos");
        assert!(error.to_string().contains("Dialogue:"), "{error}");
    }

    #[test]
    fn una_carpeta_ilegible_es_un_aviso() {
        let tmp = tempfile::tempdir().expect("directorio temporal");

        let (found, warnings) = find(&tmp.path().join("no-existe/peli.avi"));

        assert!(found.is_empty());
        assert_eq!(warnings.len(), 1, "{warnings:?}");
    }

    #[test]
    fn decodifica() {
        let expected = "¿Qué? €";
        let le: Vec<u8> = [0xFF, 0xFE]
            .into_iter()
            .chain(expected.encode_utf16().flat_map(u16::to_le_bytes))
            .collect();
        let be: Vec<u8> = [0xFE, 0xFF]
            .into_iter()
            .chain(expected.encode_utf16().flat_map(u16::to_be_bytes))
            .collect();
        let bom = format!("\u{FEFF}{expected}");

        for bytes in [expected.as_bytes(), bom.as_bytes(), &le, &be] {
            assert_eq!(decode(bytes), (expected.to_string(), false), "{bytes:?}");
        }
        assert_eq!(decode(b"\xBFQu\xE9? \x80"), (expected.to_string(), true));
        assert_eq!(decode(b"\x81"), ("\u{FFFD}".to_string(), true));
        assert_eq!(decode(b""), (String::new(), false));
    }

    #[test]
    fn prepara_una_copia_en_utf8() {
        let tmp = tempfile::tempdir().expect("directorio temporal");
        let sidecar = Sidecar {
            path: tmp.path().join("peli.srt"),
            relative: "peli.srt".into(),
            format: Format::Srt,
            tags: Tags::default(),
            index_file: None,
        };
        let copy = tmp.path().join("subtitulo_03.srt");

        fs::write(&sidecar.path, b"00:00:01,000 --> 00:00:02,000\nse\xF1or\n").expect("escribir");
        assert!(prepare(&sidecar, tmp.path(), 3).expect("preparar"));
        assert_eq!(
            fs::read_to_string(&copy).expect("leer"),
            "00:00:01,000 --> 00:00:02,000\nseñor\n"
        );

        for content in ["", "sin tiempos"] {
            fs::write(&sidecar.path, content).expect("escribir");
            let error = prepare(&sidecar, tmp.path(), 3).expect_err("vacío");
            assert!(error.to_string().contains("peli.srt"), "{error}");
        }

        let file = File::create(&sidecar.path).expect("crear");
        file.set_len(MAX_BYTES + 1).expect("alargar");
        let error = prepare(&sidecar, tmp.path(), 3).expect_err("enorme");
        assert!(error.to_string().contains("20 MB"), "{error}");
    }
}
