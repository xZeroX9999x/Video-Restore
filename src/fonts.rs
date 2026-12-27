//! Fuentes sueltas que usan los subtítulos `.ass`.
//!
//! De cada archivo TTF, OTF o TTC solo se lee lo necesario para conocer sus
//! nombres internos: la cabecera, el directorio de tablas y la tabla `name`.
//! Los archivos pueden estar dañados o ser hostiles, así que nada de lo que
//! declaran se da por bueno.
//!
//! Se buscan en la carpeta del vídeo y en sus subcarpetas, con la profundidad y
//! el número de archivos limitados (ver [`find`]).

use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use anyhow::Context;

/// Extensiones de las fuentes admitidas.
pub(crate) const EXTENSIONS: [&str; 3] = ["ttf", "otf", "ttc"];

/// Tamaño máximo de una fuente que se adjunta.
const MAX_FILE_BYTES: u64 = 50 * 1024 * 1024;

/// Máximo de tablas de una fuente.
const MAX_TABLES: u16 = 256;

/// Tamaño máximo de la tabla `name`.
const MAX_NAME_TABLE: u32 = 1024 * 1024;

/// Máximo de fuentes que se leen de una colección.
const MAX_COLLECTION: u32 = 64;

/// Tamaño máximo de un nombre, en bytes.
const MAX_NAME: usize = 1024;

/// Máximo de nombres distintos que se recogen de un archivo.
const MAX_NAMES: usize = 256;

/// Niveles de subcarpetas en los que se buscan fuentes.
const MAX_DEPTH: usize = 3;

/// Máximo de entradas de directorio que se leen en una búsqueda.
const MAX_ENTRIES: usize = 20_000;

/// Fuente encontrada en la carpeta del vídeo o en una subcarpeta.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Font {
    /// Ruta del original.
    pub path: PathBuf,
    /// Extensión, en minúsculas.
    pub extension: &'static str,
}

impl Font {
    /// Nombre del archivo.
    pub fn file_name(&self) -> String {
        self.path
            .file_name()
            .unwrap_or(self.path.as_os_str())
            .to_string_lossy()
            .into_owned()
    }

    /// Tipo MIME con el que se adjunta.
    pub fn mimetype(&self) -> &'static str {
        if self.extension == "otf" {
            "application/vnd.ms-opentype"
        } else {
            "application/x-truetype-font"
        }
    }
}

/// Nombre sin la `@` de escritura vertical ni espacios alrededor.
fn clean_name(name: &str) -> &str {
    let name = name.trim();
    name.strip_prefix('@').unwrap_or(name).trim()
}

/// Forma en la que se comparan los nombres de fuente.
pub(crate) fn normalize(name: &str) -> String {
    clean_name(name).to_lowercase()
}

/// Resto de `line` si empieza por `prefix`, sin distinguir mayúsculas.
fn after<'a>(line: &'a str, prefix: &str) -> Option<&'a str> {
    let start = line.get(..prefix.len())?;
    start
        .eq_ignore_ascii_case(prefix)
        .then(|| &line[prefix.len()..])
}

/// Nombres de las etiquetas `\fn` de los bloques `{...}` de `text`.
fn override_fonts(mut text: &str) -> Vec<&str> {
    let mut fonts = Vec::new();
    while let Some((_, rest)) = text.split_once('{') {
        let Some((block, rest)) = rest.split_once('}') else {
            break;
        };
        fonts.extend(
            block
                .split('\\')
                .skip(1)
                .filter_map(|tag| tag.strip_prefix("fn")),
        );
        text = rest;
    }
    fonts
}

/// Fuentes que usa el texto de un `.ass`, sin repetir y por orden.
pub fn used(ass: &str) -> Vec<String> {
    let mut found: Vec<String> = Vec::new();
    let mut add = |name: &str| {
        let key = normalize(name);
        if !key.is_empty() && found.iter().all(|other| normalize(other) != key) {
            found.push(clean_name(name).to_string());
        }
    };
    let mut styles = false;
    // Sin línea `Format:`, la fuente es la segunda columna.
    let mut column = 1;

    for line in ass.lines().map(str::trim_start) {
        if line.starts_with('[') {
            styles = line.trim_end().to_ascii_lowercase().ends_with("styles]");
        } else if let Some(text) = after(line, "Dialogue:") {
            override_fonts(text).into_iter().for_each(&mut add);
        } else if styles {
            if let Some(format) = after(line, "Format:") {
                column = format
                    .split(',')
                    .position(|name| name.trim().eq_ignore_ascii_case("fontname"))
                    .unwrap_or(1);
            } else if let Some(style) = after(line, "Style:")
                && let Some(name) = style.split(',').nth(column)
            {
                add(name);
            }
        }
    }
    found
}

fn u16_at(bytes: &[u8], position: usize) -> Option<u16> {
    let chunk = bytes.get(position..)?.first_chunk()?;
    Some(u16::from_be_bytes(*chunk))
}

fn u32_at(bytes: &[u8], position: usize) -> Option<u32> {
    let chunk = bytes.get(position..)?.first_chunk()?;
    Some(u32::from_be_bytes(*chunk))
}

/// Lee `length` bytes desde `offset`; quien llama debe acotar `length`.
fn read_at(reader: &mut (impl Read + Seek), offset: u64, length: usize) -> anyhow::Result<Vec<u8>> {
    let mut bytes = vec![0; length];
    reader
        .seek(SeekFrom::Start(offset))
        .and_then(|_| reader.read_exact(&mut bytes))
        .context("fuente truncada")?;
    Ok(bytes)
}

/// Añade a `names` los de la tabla `name`.
fn name_table(table: &[u8], names: &mut Vec<String>) {
    let (Some(count), Some(strings)) = (u16_at(table, 2), u16_at(table, 4)) else {
        return;
    };
    for index in 0..usize::from(count) {
        let Some(record) = table.get(6 + 12 * index..6 + 12 * index + 12) else {
            break;
        };
        let (Some(platform), Some(id), Some(length), Some(offset)) = (
            u16_at(record, 0),
            u16_at(record, 6),
            u16_at(record, 8),
            u16_at(record, 10),
        ) else {
            break;
        };
        // Familia, nombre completo, nombre PostScript y familia tipográfica.
        if !matches!(id, 1 | 4 | 6 | 16) || usize::from(length) > MAX_NAME {
            continue;
        }
        let start = usize::from(strings) + usize::from(offset);
        let Some(bytes) = table.get(start..start + usize::from(length)) else {
            continue;
        };
        let name: String = match platform {
            0 | 3 => {
                let units = bytes.as_chunks::<2>().0.iter();
                char::decode_utf16(units.map(|&pair| u16::from_be_bytes(pair)))
                    .map(|result| result.unwrap_or(char::REPLACEMENT_CHARACTER))
                    .collect()
            }
            1 => bytes.iter().copied().map(char::from).collect(),
            _ => continue,
        };
        if names.len() < MAX_NAMES && !name.is_empty() && !names.contains(&name) {
            names.push(name);
        }
    }
}

/// Añade a `names` los de la fuente que empieza en `base`.
fn font_names(
    reader: &mut (impl Read + Seek),
    base: u64,
    names: &mut Vec<String>,
) -> anyhow::Result<()> {
    let header = read_at(reader, base, 12)?;
    if !matches!(
        header.first_chunk::<4>(),
        Some([0, 1, 0, 0] | [b'O', b'T', b'T', b'O'] | [b't', b'r', b'u', b'e'])
    ) {
        anyhow::bail!("no es una fuente TrueType ni OpenType");
    }
    let tables = u16_at(&header, 4).context("fuente truncada")?;
    if tables > MAX_TABLES {
        anyhow::bail!("la fuente declara demasiadas tablas");
    }
    let start = base.checked_add(12).context("posición no válida")?;
    let directory = read_at(reader, start, usize::from(tables) * 16)?;
    let Some(record) = directory
        .as_chunks::<16>()
        .0
        .iter()
        .find(|record| record.starts_with(b"name"))
    else {
        return Ok(());
    };
    let (Some(offset), Some(length)) = (u32_at(record, 8), u32_at(record, 12)) else {
        anyhow::bail!("fuente truncada");
    };
    if length > MAX_NAME_TABLE {
        anyhow::bail!("la tabla de nombres es demasiado grande");
    }
    let length = usize::try_from(length).context("tamaño no válido")?;
    name_table(&read_at(reader, u64::from(offset), length)?, names);
    Ok(())
}

/// Nombres internos de la fuente o colección que lee `reader`.
fn read_names(reader: &mut (impl Read + Seek)) -> anyhow::Result<Vec<String>> {
    let header = read_at(reader, 0, 12)?;
    let mut names = Vec::new();
    if !header.starts_with(b"ttcf") {
        font_names(reader, 0, &mut names)?;
        return Ok(names);
    }
    let count = u32_at(&header, 8)
        .context("fuente truncada")?
        .min(MAX_COLLECTION);
    let length = usize::try_from(count).context("tamaño no válido")? * 4;
    let offsets = read_at(reader, 12, length)?;
    for index in 0..offsets.len() / 4 {
        let offset = u32_at(&offsets, index * 4).context("fuente truncada")?;
        font_names(reader, u64::from(offset), &mut names)?;
    }
    Ok(names)
}

/// Nombres internos (familia y variantes) de la fuente `path`.
///
/// # Errores
///
/// Falla si no se puede leer o no es una fuente TrueType u OpenType válida.
pub fn names(path: &Path) -> anyhow::Result<Vec<String>> {
    let context = || format!("no se pudo leer la fuente {}", path.display());
    let mut file = File::open(path).with_context(context)?;
    read_names(&mut file).with_context(context)
}

/// Extensión admitida de `path`, en minúsculas.
fn extension_of(path: &Path) -> Option<&'static str> {
    let found = path.extension()?.to_str()?;
    EXTENSIONS
        .into_iter()
        .find(|extension| found.eq_ignore_ascii_case(extension))
}

/// Resultado de buscar fuentes.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Search {
    /// Fuentes que coinciden, de las más cercanas al vídeo a las más hondas.
    pub fonts: Vec<Font>,
    /// Nombres que no se han encontrado.
    pub missing: Vec<String>,
    /// Había más entradas que el límite y no se revisó todo.
    pub truncated: bool,
}

/// Archivos de fuentes de `dir` y sus subcarpetas, por niveles y por ruta, tras
/// leer como mucho `limit` entradas; indica si quedaron entradas sin leer.
///
/// No entra en enlaces a carpetas ni en carpetas ocultas.
fn font_files(dir: &Path, limit: usize) -> (Vec<Font>, bool) {
    let mut files = Vec::new();
    let mut level = vec![dir.to_path_buf()];
    let mut read = 0;
    let mut truncated = false;

    for depth in 0..=MAX_DEPTH {
        let mut found = Vec::new();
        let mut next = Vec::new();
        'folders: for folder in &level {
            let Ok(entries) = fs::read_dir(folder) else {
                continue;
            };
            for entry in entries {
                if read == limit {
                    truncated = true;
                    break 'folders;
                }
                read += 1;
                let Ok(entry) = entry else {
                    continue;
                };
                // `file_type` no sigue los enlaces, así que no hay ciclos.
                let Ok(kind) = entry.file_type() else {
                    continue;
                };
                let path = entry.path();
                if kind.is_dir() {
                    let hidden = entry.file_name().as_encoded_bytes().starts_with(b".");
                    if depth < MAX_DEPTH && !hidden {
                        next.push(path);
                    }
                } else if let Some(extension) = extension_of(&path)
                    && path.is_file()
                {
                    found.push(Font { path, extension });
                }
            }
        }
        found.sort_by(|a: &Font, b: &Font| a.path.cmp(&b.path));
        files.extend(found);
        if truncated {
            break;
        }
        next.sort();
        level = next;
    }
    (files, truncated)
}

/// Fuentes de la carpeta `dir` y sus subcarpetas que tienen alguno de los
/// nombres `wanted`.
///
/// Se incluyen todos los archivos que coincidan, para que entren la negrita y la
/// cursiva de una familia; de los que se llaman igual, solo el más cercano. Los
/// ilegibles se ignoran. Se miran hasta 3 niveles de subcarpetas y 20 000
/// entradas.
pub fn find(dir: &Path, wanted: &[String]) -> Search {
    find_limited(dir, wanted, MAX_ENTRIES)
}

/// [`find`] leyendo como mucho `limit` entradas.
fn find_limited(dir: &Path, wanted: &[String], limit: usize) -> Search {
    if wanted.is_empty() {
        return Search::default();
    }
    let keys: Vec<String> = wanted.iter().map(|name| normalize(name)).collect();
    let mut matched = vec![false; keys.len()];
    let mut taken = HashSet::new();

    let (mut files, truncated) = font_files(dir, limit);

    files.retain(|font| {
        let small = fs::metadata(&font.path).is_ok_and(|data| data.len() <= MAX_FILE_BYTES);
        let Some(internal) = small.then(|| names(&font.path).ok()).flatten() else {
            return false;
        };
        let internal: Vec<String> = internal.iter().map(|name| normalize(name)).collect();
        let useful = keys.iter().any(|key| internal.contains(key));
        // Uno más hondo con el mismo nombre no entra ni cuenta como hallado.
        if !useful || !taken.insert(font.file_name().to_lowercase()) {
            return false;
        }
        for (key, matched) in keys.iter().zip(&mut matched) {
            *matched |= internal.contains(key);
        }
        true
    });

    let missing = wanted
        .iter()
        .zip(matched)
        .filter(|&(_, matched)| !matched)
        .map(|(name, _)| name.clone())
        .collect();
    Search {
        fonts: files,
        missing,
        truncated,
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::io::Cursor;

    /// Registro de la tabla `name`: plataforma, identificador y texto.
    type Record<'a> = (u16, u16, &'a str);

    /// Fuente mínima, con solo la tabla `name`, que empieza en `base`.
    fn font_at(base: usize, records: &[Record<'_>]) -> Vec<u8> {
        let number = |value: usize| u16::try_from(value).expect("cabe").to_be_bytes();
        let mut table = [number(0), number(records.len())].concat();
        table.extend(number(6 + 12 * records.len()));
        let mut strings = Vec::new();
        for &(platform, id, text) in records {
            let bytes: Vec<u8> = if platform == 1 {
                text.chars()
                    .map(|c| u8::try_from(c).expect("Latin-1"))
                    .collect()
            } else {
                text.encode_utf16().flat_map(u16::to_be_bytes).collect()
            };
            for value in [platform, 1, 0, id] {
                table.extend(value.to_be_bytes());
            }
            table.extend(number(bytes.len()));
            table.extend(number(strings.len()));
            strings.extend(bytes);
        }
        table.extend(strings);

        let long = |value: usize| u32::try_from(value).expect("cabe").to_be_bytes();
        let mut font = vec![0, 1, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0];
        font.extend(b"name");
        font.extend([0; 4]);
        font.extend(long(base + 28));
        font.extend(long(table.len()));
        font.extend(table);
        font
    }

    /// Fuente mínima de la familia `family`.
    pub(crate) fn font(family: &str) -> Vec<u8> {
        font_at(0, &[(3, 1, family)])
    }

    fn collection(families: &[&str]) -> Vec<u8> {
        let long = |value: usize| u32::try_from(value).expect("cabe").to_be_bytes();
        let start = 12 + 4 * families.len();
        let mut offsets = Vec::new();
        let mut fonts = Vec::new();
        for family in families {
            let base = start + fonts.len();
            offsets.extend(long(base));
            fonts.extend(font_at(base, &[(3, 1, family)]));
        }
        let mut bytes = b"ttcf\0\x01\0\0".to_vec();
        bytes.extend(long(families.len()));
        bytes.extend(offsets);
        bytes.extend(fonts);
        bytes
    }

    fn read(bytes: &[u8]) -> anyhow::Result<Vec<String>> {
        read_names(&mut Cursor::new(bytes))
    }

    #[test]
    fn fuentes_usadas_por_un_ass() {
        let ass = "[Script Info]\nStyle: no,Fuera\n\
                   [V4+ Styles]\n\
                   Format: Name, Fontsize, Fontname\n\
                   Style: A,20,Arial\n\
                   Style: B,20,@ Mincho \n\
                   Style: C,20,ARIAL\n\
                   [Events]\n\
                   Dialogue: 0,a,b,A,,0,0,0,,\\fnFuera {\\b1\\fnCartel Nuevo\\i1}x{\\fn}y\n\
                   Dialogue: 0,a,b,A,,0,0,0,,{\\fnarial}{\\fn@Otra}z{\\fnSin cerrar\n";

        assert_eq!(used(ass), ["Arial", "Mincho", "Cartel Nuevo", "Otra"]);
        assert_eq!(used("[V4 Styles]\nStyle: A,Verdana,20\n"), ["Verdana"]);
    }

    #[test]
    fn lee_los_nombres() {
        let bytes = font_at(
            0,
            &[
                (3, 1, "Cartel Ñ"),
                (1, 4, "Cartel Ñ Bold"),
                (0, 6, "Cartel-Bold"),
                (3, 2, "Bold"),
                (3, 16, "Cartel Ñ"),
                (2, 1, "otra plataforma"),
            ],
        );

        assert_eq!(
            read(&bytes).expect("fuente válida"),
            ["Cartel Ñ", "Cartel Ñ Bold", "Cartel-Bold"]
        );
        assert_eq!(
            read(&collection(&["Uno", "Dos"])).expect("colección válida"),
            ["Uno", "Dos"]
        );
    }

    #[test]
    fn una_fuente_truncada_o_falsa_no_da_panico() {
        for bytes in [font("Cartel"), collection(&["Uno", "Dos"])] {
            for length in 0..bytes.len() {
                assert!(read(&bytes[..length]).is_err(), "{length}");
            }
        }
        assert!(read(b"esto no es una fuente").is_err());
        // Tamaños y posiciones disparatados.
        for position in [4, 20, 24, 32] {
            let mut bytes = font("Cartel");
            bytes[position..position + 2].fill(0xFF);
            assert!(read(&bytes).unwrap_or_default().is_empty(), "{position}");
        }
    }

    #[test]
    fn busca_las_fuentes_de_la_carpeta() {
        let tmp = tempfile::tempdir().expect("directorio temporal");
        let write = |name: &str, bytes: &[u8]| {
            fs::write(tmp.path().join(name), bytes).expect("escribir");
        };
        write("b negrita.TTF", &font("Cartel"));
        write("a.ttc", &collection(&["Uno", "Cartel"]));
        write("c.otf", &font("Otra"));
        write("rota.ttf", b"x");
        write("cartel.txt", &font("Cartel"));
        fs::create_dir(tmp.path().join("d.ttf")).expect("crear carpeta");
        let wanted = ["CARTEL".to_string(), "Fantasma".to_string()];

        let Search {
            fonts: found,
            missing,
            truncated,
        } = find(tmp.path(), &wanted);

        assert!(!truncated);
        let names: Vec<String> = found.iter().map(Font::file_name).collect();
        assert_eq!(names, ["a.ttc", "b negrita.TTF"]);
        assert_eq!(found[1].extension, "ttf");
        assert_eq!(found[1].mimetype(), "application/x-truetype-font");
        assert_eq!(missing, ["Fantasma"]);
        assert_eq!(find(tmp.path(), &[]), Search::default());
    }

    /// Escribe una fuente de la familia `family` en `dir/path`.
    fn place(dir: &Path, path: &str, family: &str) {
        let path = dir.join(path);
        fs::create_dir_all(path.parent().expect("carpeta")).expect("crear carpeta");
        fs::write(path, font(family)).expect("escribir");
    }

    /// Rutas halladas, relativas a `dir`.
    fn relative(dir: &Path, search: &Search) -> Vec<PathBuf> {
        search
            .fonts
            .iter()
            .map(|font| font.path.strip_prefix(dir).expect("dentro").to_path_buf())
            .collect()
    }

    #[test]
    fn busca_en_las_subcarpetas_por_niveles() {
        let tmp = tempfile::tempdir().expect("directorio temporal");
        let dir = tmp.path();
        place(dir, "fonts/negrita.ttf", "Cartel");
        place(dir, "z.ttf", "Cartel");
        place(dir, "a/b/c/honda.ttf", "Cartel");
        place(dir, "a/b/c/d/demasiado.ttf", "Cartel");
        place(dir, ".oculta/no.ttf", "Cartel");

        let search = find(dir, &["Cartel".to_string()]);

        assert_eq!(
            relative(dir, &search),
            ["z.ttf", "fonts/negrita.ttf", "a/b/c/honda.ttf"].map(PathBuf::from)
        );
        assert!(search.missing.is_empty());
        assert!(!search.truncated, "la profundidad no cuenta");
    }

    #[test]
    fn de_dos_con_el_mismo_nombre_gana_la_cercana() {
        let tmp = tempfile::tempdir().expect("directorio temporal");
        let dir = tmp.path();
        place(dir, "a/Cartel.ttf", "Cartel");
        place(dir, "cartel.TTF", "Cartel");
        // La descartada no cuenta como hallada.
        place(dir, "b/cartel.ttf", "Otra");

        let search = find(dir, &["Cartel".to_string(), "Otra".to_string()]);

        assert_eq!(relative(dir, &search), [PathBuf::from("cartel.TTF")]);
        assert_eq!(search.missing, ["Otra"]);
    }

    #[cfg(unix)]
    #[test]
    fn no_sigue_los_enlaces_a_carpetas() {
        let tmp = tempfile::tempdir().expect("directorio temporal");
        let dir = tmp.path();
        place(dir, "cartel.ttf", "Cartel");
        fs::create_dir(dir.join("sub")).expect("crear carpeta");
        std::os::unix::fs::symlink(dir, dir.join("sub/arriba")).expect("enlazar");

        let (files, truncated) = font_files(dir, 3);

        assert_eq!(files.len(), 1, "{files:?}");
        assert!(!truncated);
    }

    #[test]
    fn avisa_si_alcanza_el_limite_de_entradas() {
        let tmp = tempfile::tempdir().expect("directorio temporal");
        let dir = tmp.path();
        for name in ["a.ttf", "b.ttf", "c.ttf"] {
            place(dir, name, "Cartel");
        }
        let wanted = ["Cartel".to_string()];

        let cut = find_limited(dir, &wanted, 2);
        assert_eq!(cut.fonts.len(), 2);
        assert!(cut.truncated);
        assert!(!find_limited(dir, &wanted, 3).truncated);
    }
}
