//! Metadatos de las pistas y conservación de los subtítulos.
//!
//! Los subtítulos no se restauran: se copian de la entrada, o se convierten
//! cuando el contenedor de salida no admite su códec.

use std::collections::HashMap;
use std::path::Path;

use crate::sidecar::Format;
use crate::tools;

/// Fragmento de `-show_entries` con los metadatos que lee [`Tags`].
pub(crate) const ENTRIES: &str = ":stream_tags=language,title\
    :stream_disposition=default,forced,original,comment,dub,hearing_impaired,visual_impaired";

/// Marcas de `ffmpeg` que se conservan.
const FLAGS: [&str; 7] = [
    "default",
    "forced",
    "original",
    "comment",
    "dub",
    "hearing_impaired",
    "visual_impaired",
];

/// Metadatos de una pista.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Tags {
    /// Idioma, si se conoce.
    pub language: Option<String>,
    /// Título.
    pub title: Option<String>,
    /// Marcas activas (`-disposition`).
    pub flags: Vec<&'static str>,
}

impl Tags {
    /// Lee los metadatos de las entradas de `ffprobe` de un flujo.
    pub(crate) fn from_entries(entries: &HashMap<String, String>) -> Self {
        let tag = |key: &str| entries.get(key).filter(|value| !value.is_empty()).cloned();

        Self {
            language: tag("stream.TAG:language").filter(|language| language != "und"),
            title: tag("stream.TAG:title"),
            flags: FLAGS
                .into_iter()
                .filter(|flag| {
                    entries
                        .get(&format!("stream.DISPOSITION:{flag}"))
                        .is_some_and(|value| value == "1")
                })
                .collect(),
        }
    }

    /// Argumentos de `ffmpeg` para la pista de salida `index` del tipo `kind`
    /// (`a` o `s`).
    pub(crate) fn output_args(&self, kind: char, index: usize) -> Vec<String> {
        let mut args = Vec::new();
        let language = self.language.as_ref().map(|value| ("language", value));
        // MP4 no guarda `title`; el nombre de la pista va en `handler_name`.
        let title = self.title.as_ref().map(|value| ("title", value));
        let handler = self.title.as_ref().map(|value| ("handler_name", value));
        for (key, value) in [language, title, handler].into_iter().flatten() {
            args.push(format!("-metadata:s:{kind}:{index}"));
            args.push(format!("{key}={value}"));
        }

        args.push(format!("-disposition:{kind}:{index}"));
        args.push(if self.flags.is_empty() {
            "0".to_string()
        } else {
            self.flags.join("+")
        });
        args
    }
}

/// Contenedor de salida.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Container {
    /// MP4.
    Mp4,
    /// Matroska.
    Mkv,
}

impl Container {
    /// Extensión de sus archivos.
    pub fn extension(self) -> &'static str {
        match self {
            Container::Mp4 => "mp4",
            Container::Mkv => "mkv",
        }
    }
}

/// De dónde sale una pista de subtítulos.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    /// `N` de `s:N` en la entrada.
    Embedded(usize),
    /// Archivo suelto.
    File {
        /// Número de su copia en la carpeta de trabajo.
        index: usize,
        /// Formato del archivo.
        format: Format,
        /// Nombre del original.
        name: String,
        /// `N` de `s:N` en el archivo (solo VobSub tiene más de uno).
        stream: usize,
    },
}

/// Pista de subtítulos que se puede incluir en la salida.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Subtitle {
    /// Origen.
    pub source: Source,
    /// Nombre del códec según `ffprobe`.
    pub codec: String,
    /// Metadatos.
    pub tags: Tags,
}

impl Subtitle {
    /// Descripción para los avisos.
    fn label(&self) -> String {
        let number = match &self.source {
            Source::Embedded(position) => position + 1,
            Source::File { name, .. } => return name.clone(),
        };
        match &self.tags.language {
            Some(language) => format!("pista {number} ({language}, {})", self.codec),
            None => format!("pista {number} ({})", self.codec),
        }
    }
}

/// Analiza las pistas de subtítulos de `input`.
///
/// # Errores
///
/// Falla si `ffprobe` no puede analizar el archivo.
pub fn probe_subtitles(ffprobe: &Path, input: &Path) -> anyhow::Result<Vec<Subtitle>> {
    let entries = format!("stream=index,codec_name{ENTRIES}");
    let streams = tools::probe_streams(ffprobe, input, "s", &entries)?;

    Ok(streams
        .iter()
        .enumerate()
        .map(|(position, entries)| Subtitle {
            source: Source::Embedded(position),
            codec: entries
                .get("stream.codec_name")
                .map_or_else(|| "unknown".to_string(), Clone::clone),
            tags: Tags::from_entries(entries),
        })
        .collect())
}

/// Qué se hace con los subtítulos de la entrada.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SubtitlePlan {
    /// Pistas que se incluyen, con su códec de salida (`copy` si no cambia).
    pub kept: Vec<(Subtitle, &'static str)>,
    /// Lo que se pierde.
    pub warnings: Vec<String>,
    /// Indica si hay que copiar los adjuntos (fuentes de los ASS).
    pub attachments: bool,
}

/// Códec de salida de un subtítulo `codec`; `None` si `container` no lo admite.
fn output_codec(codec: &str, container: Container) -> Option<&'static str> {
    match (container, codec) {
        (
            Container::Mkv,
            "subrip" | "ass" | "ssa" | "webvtt" | "hdmv_pgs_subtitle" | "dvd_subtitle"
            | "dvb_subtitle",
        ) => Some("copy"),
        (Container::Mkv, "mov_text" | "text" | "microdvd") => Some("srt"),
        (Container::Mp4, "mov_text") => Some("copy"),
        (Container::Mp4, "subrip" | "ass" | "ssa" | "webvtt" | "text" | "microdvd") => {
            Some("mov_text")
        }
        _ => None,
    }
}

/// Cómo pedir una salida MKV, desde la ventana o la línea de órdenes.
const USE_MKV: &str = "para conservarlos, elige el formato MKV en la ventana o usa -o nombre.mkv";

/// Decide qué subtítulos se incluyen en una salida `container`.
pub fn plan_subtitles(subtitles: &[Subtitle], container: Container) -> SubtitlePlan {
    let mut plan = SubtitlePlan::default();
    let mut only_mkv = Vec::new();
    let mut unsupported = Vec::new();
    let mut unstyled = Vec::new();

    for subtitle in subtitles {
        let codec = subtitle.codec.as_str();
        let Some(output) = output_codec(codec, container) else {
            let list = if output_codec(codec, Container::Mkv).is_some() {
                &mut only_mkv
            } else {
                &mut unsupported
            };
            // Un archivo con varios idiomas se nombra una sola vez.
            let label = subtitle.label();
            if !list.contains(&label) {
                list.push(label);
            }
            continue;
        };
        if matches!(codec, "ass" | "ssa") {
            match container {
                Container::Mkv => plan.attachments = true,
                Container::Mp4 => unstyled.push(subtitle.label()),
            }
        }
        plan.kept.push((subtitle.clone(), output));
    }

    if !only_mkv.is_empty() {
        plan.warnings.push(format!(
            "subtítulos omitidos porque la salida MP4 no los admite: {}; {USE_MKV}",
            only_mkv.join(", ")
        ));
    }
    if !unsupported.is_empty() {
        plan.warnings.push(format!(
            "subtítulos omitidos porque no se admiten en MP4 ni en MKV: {}",
            unsupported.join(", ")
        ));
    }
    if !unstyled.is_empty() {
        plan.warnings.push(format!(
            "subtítulos convertidos a mov_text, que pierde los estilos: {}; {USE_MKV}",
            unstyled.join(", ")
        ));
    }
    plan
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entries(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs
            .iter()
            .map(|&(key, value)| (key.to_string(), value.to_string()))
            .collect()
    }

    fn subtitles(codecs: &[&str]) -> Vec<Subtitle> {
        codecs
            .iter()
            .enumerate()
            .map(|(position, codec)| Subtitle {
                source: Source::Embedded(position),
                codec: codec.to_string(),
                tags: Tags::default(),
            })
            .collect()
    }

    fn kept(plan: &SubtitlePlan) -> Vec<(usize, &'static str)> {
        plan.kept
            .iter()
            .map(|(subtitle, codec)| match subtitle.source {
                Source::Embedded(position) => (position, *codec),
                Source::File { index, .. } => (index, *codec),
            })
            .collect()
    }

    #[test]
    fn los_sueltos_se_nombran_por_su_archivo() {
        let subtitle = Subtitle {
            source: Source::File {
                index: 0,
                format: Format::Srt,
                name: "peli.es.srt".to_string(),
                stream: 0,
            },
            codec: "subrip".to_string(),
            tags: Tags::default(),
        };

        assert_eq!(subtitle.label(), "peli.es.srt");
    }

    #[test]
    fn lee_los_metadatos() {
        let tags = Tags::from_entries(&entries(&[
            ("stream.TAG:language", "spa"),
            ("stream.TAG:title", "Forzados"),
            ("stream.DISPOSITION:forced", "1"),
            ("stream.DISPOSITION:default", "1"),
            ("stream.DISPOSITION:comment", "0"),
        ]));

        assert_eq!(
            tags,
            Tags {
                language: Some("spa".to_string()),
                title: Some("Forzados".to_string()),
                flags: vec!["default", "forced"],
            }
        );
        let empty = entries(&[("stream.TAG:language", "und"), ("stream.TAG:title", "")]);
        assert_eq!(Tags::from_entries(&empty), Tags::default());
    }

    #[test]
    fn argumentos_de_salida() {
        let tags = Tags {
            language: Some("spa".to_string()),
            title: Some("Uno".to_string()),
            flags: vec!["default", "forced"],
        };

        assert_eq!(
            tags.output_args('s', 1),
            [
                "-metadata:s:s:1",
                "language=spa",
                "-metadata:s:s:1",
                "title=Uno",
                "-metadata:s:s:1",
                "handler_name=Uno",
                "-disposition:s:1",
                "default+forced",
            ]
        );
        assert_eq!(
            Tags::default().output_args('a', 0),
            ["-disposition:a:0", "0"]
        );
    }

    #[test]
    fn plan_para_mkv() {
        let list = subtitles(&["subrip", "mov_text", "hdmv_pgs_subtitle", "eia_608", "ass"]);

        let plan = plan_subtitles(&list, Container::Mkv);

        assert_eq!(
            kept(&plan),
            [(0, "copy"), (1, "srt"), (2, "copy"), (4, "copy")]
        );
        assert!(plan.attachments);
        assert_eq!(plan.warnings.len(), 1, "{:?}", plan.warnings);
        assert!(plan.warnings[0].contains("pista 4 (eia_608)"));
        assert!(!plan.warnings[0].contains("nombre.mkv"));
        assert!(!plan_subtitles(&list[..2], Container::Mkv).attachments);
    }

    #[test]
    fn plan_para_mp4() {
        let mut list = subtitles(&[
            "subrip",
            "mov_text",
            "hdmv_pgs_subtitle",
            "eia_608",
            "ass",
            "dvd_subtitle",
        ]);
        list[2].tags.language = Some("spa".to_string());

        let plan = plan_subtitles(&list, Container::Mp4);

        assert_eq!(kept(&plan), [(0, "mov_text"), (1, "copy"), (4, "mov_text")]);
        assert!(!plan.attachments);
        let [only_mkv, unsupported, unstyled] = plan.warnings.as_slice() else {
            panic!("{:?}", plan.warnings);
        };
        assert!(
            only_mkv.contains("pista 3 (spa, hdmv_pgs_subtitle), pista 6 (dvd_subtitle)"),
            "{only_mkv}"
        );
        assert!(only_mkv.contains("-o nombre.mkv"), "{only_mkv}");
        assert!(unsupported.contains("pista 4 (eia_608)"), "{unsupported}");
        assert!(unstyled.contains("pista 5 (ass)"), "{unstyled}");
        assert!(unstyled.contains("estilos"), "{unstyled}");
    }

    #[test]
    fn microdvd_se_convierte() {
        assert_eq!(output_codec("microdvd", Container::Mkv), Some("srt"));
        assert_eq!(output_codec("microdvd", Container::Mp4), Some("mov_text"));
    }

    #[test]
    fn un_vobsub_con_varios_idiomas_se_nombra_una_vez() {
        let list: Vec<Subtitle> = (0..2)
            .map(|stream| Subtitle {
                source: Source::File {
                    index: 0,
                    format: Format::VobSub,
                    name: "peli.sub".to_string(),
                    stream,
                },
                codec: "dvd_subtitle".to_string(),
                tags: Tags::default(),
            })
            .collect();

        let plan = plan_subtitles(&list, Container::Mp4);

        assert!(plan.kept.is_empty());
        let [warning] = plan.warnings.as_slice() else {
            panic!("{:?}", plan.warnings);
        };
        assert_eq!(warning.matches("peli.sub").count(), 1, "{warning}");
    }

    #[test]
    fn sin_subtitulos_no_hay_avisos() {
        for container in [Container::Mp4, Container::Mkv] {
            assert_eq!(plan_subtitles(&[], container), SubtitlePlan::default());
        }
    }
}
