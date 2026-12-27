//! Subtítulos `.srt` y `.ass` sueltos junto al vídeo.
//!
//! Se reconocen `<vídeo>.srt` y `<vídeo>.<sufijos>.srt` (igual con `.ass`),
//! donde los sufijos indican el idioma (`es`, `spa`, `español`, `pt-BR`) o una
//! marca (`forced`, `sdh`, `default`). Los originales no se tocan: en la carpeta de trabajo se
//! deja una copia en UTF-8.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::Context;

use crate::resume;
use crate::tracks::Tags;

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
}

impl Format {
    /// Formato de los archivos con `extension`, sin distinguir mayúsculas.
    pub fn from_extension(extension: &str) -> Option<Self> {
        [Format::Srt, Format::Ass]
            .into_iter()
            .find(|format| extension.eq_ignore_ascii_case(format.extension()))
    }

    /// Extensión, que es también su nombre de formato en `ffmpeg`.
    pub fn extension(self) -> &'static str {
        match self {
            Format::Srt => "srt",
            Format::Ass => "ass",
        }
    }

    /// Nombre del códec según `ffprobe`.
    pub fn codec(self) -> &'static str {
        match self {
            Format::Srt => "subrip",
            Format::Ass => "ass",
        }
    }
}

/// Archivo de subtítulos suelto.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sidecar {
    /// Ruta del original.
    pub path: PathBuf,
    /// Formato, según su extensión.
    pub format: Format,
    /// Metadatos deducidos de su nombre.
    pub tags: Tags,
}

impl Sidecar {
    /// Nombre del archivo, para los avisos.
    pub(crate) fn name(&self) -> String {
        self.path
            .file_name()
            .unwrap_or(self.path.as_os_str())
            .to_string_lossy()
            .into_owned()
    }
}

/// Código de tres letras del idioma `text`, en minúsculas.
fn language(text: &str) -> Option<&'static str> {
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

/// Formato de `name`, si es un archivo de subtítulos suelto.
fn format_of(name: &str) -> Option<Format> {
    Format::from_extension(split_extension(name).1)
}

/// Busca los `.srt` y `.ass` de `input` en su carpeta, por orden de nombre.
///
/// Devuelve también los avisos: nada de lo que falle aquí impide restaurar.
pub fn find(input: &Path) -> (Vec<Sidecar>, Vec<String>) {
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

    let listing = fs::read_dir(dir).and_then(|entries| {
        entries
            .map(|entry| entry.map(|entry| entry.path()))
            .collect::<Result<Vec<_>, _>>()
    });
    let mut files: Vec<(String, PathBuf)> = match listing {
        Ok(paths) => paths
            .into_iter()
            .filter(|path| path.is_file())
            .filter_map(|path| {
                let name = path.file_name()?.to_string_lossy().into_owned();
                Some((name, path))
            })
            .collect(),
        Err(error) => {
            warnings.push(format!(
                "no se pudieron buscar subtítulos sueltos en {}: {error}",
                dir.display()
            ));
            return (found, warnings);
        }
    };
    files.sort();

    for (name, path) in &files {
        let Some(format) = format_of(name) else {
            continue;
        };
        let base = split_extension(name).0;
        let tags = if base.eq_ignore_ascii_case(&stem) {
            Some(Tags::default())
        } else {
            let matches = base
                .get(..stem.len())
                .is_some_and(|start| start.eq_ignore_ascii_case(&stem));
            let Some(suffix) = base
                .get(stem.len()..)
                .filter(|_| matches)
                .and_then(|rest| rest.strip_prefix('.'))
            else {
                continue;
            };
            parse_suffix(suffix)
        };

        if let Some(tags) = tags {
            found.push(Sidecar {
                path: path.clone(),
                format,
                tags,
            });
            continue;
        }
        // Si hay otro archivo con ese mismo nombre, el subtítulo es suyo.
        let belongs_elsewhere = files.iter().any(|(other, _)| {
            format_of(other).is_none() && split_extension(other).0.eq_ignore_ascii_case(base)
        });
        if !belongs_elsewhere {
            let extension = format.extension();
            warnings.push(format!(
                "se ignora {name}: no se reconoce su sufijo; usa, por ejemplo, \
                 {stem}.es.{extension}"
            ));
        }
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
    if fs::metadata(&sidecar.path).with_context(context)?.len() > MAX_BYTES {
        anyhow::bail!("{name} supera los 20 MB");
    }
    let (text, assumed) = decode(&fs::read(&sidecar.path).with_context(context)?);
    let (complete, mark) = match sidecar.format {
        Format::Srt => (text.contains("-->"), "-->"),
        Format::Ass => (text.lines().any(is_dialogue), "Dialogue:"),
    };
    if !complete {
        anyhow::bail!("{name} no contiene ningún subtítulo (falta «{mark}»)");
    }
    fs::write(dir.join(resume::subtitle_name(index, sidecar.format)), text)
        .with_context(|| format!("no se pudo copiar {name}"))?;
    Ok(assumed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::File;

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
            fs::write(tmp.path().join(name), b"x").expect("crear archivo");
        }
        tmp
    }

    fn names(found: &[Sidecar]) -> Vec<String> {
        found.iter().map(Sidecar::name).collect()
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
            "peli.es.sub",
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

        assert_eq!(names(&found), ["peli.ass", "peli.es.ASS", "peli.srt"]);
        let formats: Vec<Format> = found.iter().map(|sidecar| sidecar.format).collect();
        assert_eq!(formats, [Format::Ass, Format::Ass, Format::Srt]);
        assert_eq!(found[1].tags, tags(Some("spa"), None, &[]));
        assert!(warnings.is_empty(), "{warnings:?}");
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
            format: Format::Ass,
            tags: Tags::default(),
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
            format: Format::Srt,
            tags: Tags::default(),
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
