//! Restauración de las pistas de audio.
//!
//! Cada pista se restaura entera en una sola ejecución, no por segmentos como el
//! vídeo, para no crear cortes en las uniones (los filtros adaptativos y la
//! normalización necesitan continuidad).
//!
//! La sonoridad se normaliza en dos pasadas: la primera mide ([`measure`]) y la
//! segunda aplica la ganancia ([`restore_chain`]). En una sola pasada
//! `loudnorm` puede quedarse varios LUFS lejos del objetivo en clips cortos.

use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use anyhow::Context;

use crate::filters::Preset;
use crate::tools;
use crate::tracks::{self, Tags};

/// Objetivo de sonoridad de `loudnorm`, común a las dos pasadas.
const LOUDNORM: &str = "loudnorm=I=-16:TP=-1.5:LRA=11";

/// Tiempo sin avance tras el que se da por colgada la medición.
const MEASURE_STALL: Duration = Duration::from_secs(120);

/// Datos de una pista de audio.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioInfo {
    /// `N` de `a:N` en la entrada.
    pub position: usize,
    /// Metadatos.
    pub tags: Tags,
    /// Nombre del códec según `ffprobe`.
    pub codec: String,
    /// Frecuencia de muestreo en Hz.
    pub sample_rate: u32,
    /// Número de canales.
    pub channels: u32,
}

impl AudioInfo {
    /// Analiza la primera pista de audio de `input`; `None` si no tiene.
    ///
    /// # Errores
    ///
    /// Falla si `ffprobe` no puede analizar el archivo o si la pista no indica
    /// canales y frecuencia válidos.
    pub fn probe(ffprobe: &Path, input: &Path) -> anyhow::Result<Option<Self>> {
        Self::probe_all(ffprobe, input)?
            .into_iter()
            .next()
            .transpose()
    }

    /// Analiza todas las pistas de audio de `input`, por orden; cada una falla
    /// por separado si no indica canales y frecuencia válidos.
    ///
    /// # Errores
    ///
    /// Falla si `ffprobe` no puede analizar el archivo.
    pub fn probe_all(ffprobe: &Path, input: &Path) -> anyhow::Result<Vec<anyhow::Result<Self>>> {
        let entries = format!(
            "stream=index,codec_name,sample_rate,channels{}",
            tracks::ENTRIES
        );
        let streams = tools::probe_streams(ffprobe, input, "a", &entries)?;

        Ok(streams
            .iter()
            .enumerate()
            .map(|(position, entries)| {
                Self::from_entries(position, entries).with_context(|| {
                    let input = input.display();
                    if position == 0 {
                        format!("no se puede restaurar el audio de {input}")
                    } else {
                        let number = position + 1;
                        format!("no se puede restaurar la pista de audio {number} de {input}")
                    }
                })
            })
            .collect())
    }

    /// Construye los datos a partir de las entradas de `ffprobe` de un flujo.
    fn from_entries(position: usize, entries: &HashMap<String, String>) -> anyhow::Result<Self> {
        let positive = |key: &str| {
            entries
                .get(key)
                .and_then(|value| value.parse::<u32>().ok())
                .filter(|&value| value > 0)
        };
        let (Some(sample_rate), Some(channels)) =
            (positive("stream.sample_rate"), positive("stream.channels"))
        else {
            anyhow::bail!("la pista de audio no indica canales y frecuencia válidos");
        };

        Ok(Self {
            position,
            tags: Tags::from_entries(entries),
            codec: entries
                .get("stream.codec_name")
                .map_or_else(|| "unknown".to_string(), Clone::clone),
            sample_rate,
            channels,
        })
    }
}

/// Sonoridad medida por `loudnorm` en la primera pasada.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Loudness {
    /// Sonoridad integrada, en LUFS.
    pub integrated: f64,
    /// Pico real, en dBTP.
    pub true_peak: f64,
    /// Rango de sonoridad, en LU.
    pub range: f64,
    /// Umbral de puerta, en LUFS.
    pub threshold: f64,
    /// Corrección de ganancia para alcanzar el objetivo, en LU.
    pub offset: f64,
}

impl Loudness {
    /// Extrae la medición del último bloque JSON de la salida de `loudnorm`.
    ///
    /// Devuelve `None` si el audio es silencio o casi (algún valor no finito o
    /// sonoridad por debajo de -70 LUFS): no hay nada que normalizar.
    ///
    /// # Errores
    ///
    /// Falla si no hay bloque, falta una clave o un valor no es numérico.
    pub fn parse(stderr: &str) -> anyhow::Result<Option<Self>> {
        let block = stderr
            .rfind('}')
            .and_then(|end| {
                let start = stderr[..end].rfind('{')?;
                Some(&stderr[start + 1..end])
            })
            .context("ffmpeg no informó de la sonoridad")?;

        let value = |key: &str| -> anyhow::Result<f64> {
            let quoted = format!("\"{key}\"");
            let text = block
                .lines()
                .filter_map(|line| line.split_once(':'))
                .find(|(name, _)| name.trim() == quoted)
                .map(|(_, value)| value.trim().trim_end_matches(',').trim_matches('"'))
                .with_context(|| format!("falta «{key}» en la medición de sonoridad"))?;
            text.parse()
                .with_context(|| format!("valor de «{key}» no válido: {text}"))
        };
        let loudness = Self {
            integrated: value("input_i")?,
            true_peak: value("input_tp")?,
            range: value("input_lra")?,
            threshold: value("input_thresh")?,
            offset: value("target_offset")?,
        };

        let finite = [
            loudness.integrated,
            loudness.true_peak,
            loudness.range,
            loudness.threshold,
            loudness.offset,
        ]
        .into_iter()
        .all(f64::is_finite);

        Ok((finite && loudness.integrated >= -70.0).then_some(loudness))
    }
}

/// Filtros comunes a las dos pasadas.
fn base_chain(preset: Preset, channels: u32) -> String {
    let (highpass, reduction, floor, threshold, ratio) = match preset {
        Preset::Balanced => (60, 8, -45, -18, 2),
        Preset::Aggressive => (70, 12, -40, -20, 3),
        Preset::Nuclear => (80, 20, -35, -24, 4),
    };
    // Con sonido envolvente, un corte más alto eliminaría el canal LFE.
    let highpass = if channels > 2 { 20 } else { highpass };

    [
        // Va primero: rellena el inicio tardío y los huecos antes de filtrar,
        // y así se mantiene la sincronía.
        "aresample=48000:async=1:first_pts=0".to_string(),
        format!("highpass=f={highpass}"),
        format!("afftdn=nr={reduction}:nf={floor}:tn=1"),
        format!("acompressor=threshold={threshold}dB:ratio={ratio}:attack=10:release=200"),
    ]
    .join(",")
}

/// Cadena `-af` de la primera pasada, que solo mide la sonoridad.
pub fn measure_chain(preset: Preset, channels: u32) -> String {
    format!(
        "{},{LOUDNORM}:print_format=json",
        base_chain(preset, channels)
    )
}

/// Mide la sonoridad de la pista de audio `a:position` de `input`.
///
/// Devuelve `None` si la pista es silencio.
///
/// # Errores
///
/// Falla si `ffmpeg` no se puede ejecutar, termina con error, se cuelga o no
/// informa de la sonoridad, o con [`tools::Cancelled`] si `cancel` pasa a
/// `true`.
pub fn measure(
    ffmpeg: &Path,
    input: &Path,
    position: usize,
    preset: Preset,
    channels: u32,
    cancel: &AtomicBool,
) -> anyhow::Result<Option<Loudness>> {
    let context = || format!("no se pudo medir el audio de {}", input.display());
    let tmp = tempfile::tempdir().context("no se pudo crear un directorio temporal")?;
    let progress = tmp.path().join("progreso.txt");

    // Se deja el nivel de log por defecto: con `-v error` no se imprime el JSON.
    let mut command = tools::command(ffmpeg);
    command
        .args(["-hide_banner", "-nostdin", "-nostats", "-progress"])
        .arg(&progress)
        .arg("-i")
        .arg(input)
        .args(["-map", &format!("0:a:{position}"), "-vn", "-sn", "-dn"])
        .args(["-af", &measure_chain(preset, channels)])
        .args(["-f", "null", "-"]);
    let (_, stderr) = tools::run_with_progress(
        command,
        &progress,
        "out_time_us",
        cancel,
        MEASURE_STALL,
        &mut |_| {},
    )
    .with_context(context)?;

    Loudness::parse(&stderr).with_context(context)
}

/// Cadena `-af` de restauración para una pista de `channels` canales.
///
/// `loudness` es el resultado de [`measure`]; con `None` (silencio) no se
/// normaliza.
pub fn restore_chain(preset: Preset, channels: u32, loudness: Option<&Loudness>) -> String {
    let base = base_chain(preset, channels);
    let Some(measured) = loudness else {
        return base;
    };

    // Los valores se limitan a los rangos que admite `loudnorm`.
    let integrated = measured.integrated.clamp(-99.0, 0.0);
    let true_peak = measured.true_peak.clamp(-99.0, 99.0);
    let range = measured.range.clamp(0.0, 99.0);
    let threshold = measured.threshold.clamp(-99.0, 0.0);
    let offset = measured.offset.clamp(-99.0, 99.0);

    // `loudnorm` puede subir a 192 kHz, de ahí el `aresample` final.
    format!(
        "{base},{LOUDNORM}:measured_I={integrated}:measured_TP={true_peak}\
         :measured_LRA={range}:measured_thresh={threshold}:offset={offset}:linear=true,\
         aresample=48000"
    )
}

/// Argumentos de codificación AAC según el número de canales.
pub fn encode_args(channels: u32) -> Vec<String> {
    let bitrate = match channels {
        0 | 1 => "96k",
        2 => "192k",
        _ => "384k",
    };

    // El coder por defecto del AAC de ffmpeg 9.1 entra en un bucle infinito
    // (ni SIGTERM lo detiene) a 192k mono cuando la pista empieza casi en
    // silencio; de ahí `fast` y el bitrate reducido en mono.
    ["-c:a", "aac", "-aac_coder", "fast", "-b:a", bitrate]
        .map(String::from)
        .to_vec()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;
    use std::io::Read;
    use std::process::Stdio;
    use std::thread;
    use std::time::{Duration, Instant};

    fn entries(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs
            .iter()
            .map(|&(key, value)| (key.to_string(), value.to_string()))
            .collect()
    }

    /// Salida de `loudnorm` con la sonoridad y el pico dados.
    fn report(integrated: &str, true_peak: &str) -> String {
        format!(
            "Input #0, wav {{otro}}\n[Parsed_loudnorm_4 @ 0x1]\n{{\n\
             \t\"input_i\" : \"{integrated}\",\n\
             \t\"input_tp\" : \"{true_peak}\",\n\
             \t\"input_lra\" : \"2.50\",\n\
             \t\"input_thresh\" : \"-46.80\",\n\
             \t\"output_i\" : \"-16.10\",\n\
             \t\"target_offset\" : \"0.30\"\n}}\n"
        )
    }

    fn loudness() -> Loudness {
        Loudness {
            integrated: -36.64,
            true_peak: -20.5,
            range: 2.5,
            threshold: -46.8,
            offset: 0.3,
        }
    }

    #[test]
    fn parsea_la_medicion() {
        let parsed = Loudness::parse(&report("-36.64", "-20.50")).expect("medición válida");

        assert_eq!(parsed, Some(loudness()));
    }

    #[test]
    fn el_silencio_no_se_normaliza() {
        for (integrated, true_peak) in [("-inf", "-inf"), ("-30", "-inf"), ("-80", "-60")] {
            let parsed = Loudness::parse(&report(integrated, true_peak)).expect("medición válida");

            assert_eq!(parsed, None, "{integrated} {true_peak}");
        }
    }

    #[test]
    fn rechaza_una_medicion_ausente_o_incompleta() {
        assert!(Loudness::parse("sin medición").is_err());
        assert!(Loudness::parse("{\n\"input_i\" : \"-20\"\n}").is_err());
        assert!(Loudness::parse(&report("abc", "-3")).is_err());
    }

    #[test]
    fn cadenas_por_preset() {
        let expected = [
            "aresample=48000:async=1:first_pts=0,highpass=f=60,afftdn=nr=8:nf=-45:tn=1,\
             acompressor=threshold=-18dB:ratio=2:attack=10:release=200",
            "aresample=48000:async=1:first_pts=0,highpass=f=70,afftdn=nr=12:nf=-40:tn=1,\
             acompressor=threshold=-20dB:ratio=3:attack=10:release=200",
            "aresample=48000:async=1:first_pts=0,highpass=f=80,afftdn=nr=20:nf=-35:tn=1,\
             acompressor=threshold=-24dB:ratio=4:attack=10:release=200",
        ];

        for (preset, base) in Preset::ALL.into_iter().zip(expected) {
            assert_eq!(restore_chain(preset, 2, None), base, "{preset}");
            assert_eq!(
                measure_chain(preset, 2),
                format!("{base},loudnorm=I=-16:TP=-1.5:LRA=11:print_format=json"),
                "{preset}"
            );
            assert_eq!(
                restore_chain(preset, 2, Some(&loudness())),
                format!(
                    "{base},loudnorm=I=-16:TP=-1.5:LRA=11:measured_I=-36.64:measured_TP=-20.5\
                     :measured_LRA=2.5:measured_thresh=-46.8:offset=0.3:linear=true,\
                     aresample=48000"
                ),
                "{preset}"
            );
        }
    }

    #[test]
    fn limita_los_valores_medidos() {
        let extreme = Loudness {
            integrated: 3.0,
            true_peak: 120.0,
            range: -1.0,
            threshold: -120.0,
            offset: -120.0,
        };

        let chain = restore_chain(Preset::Balanced, 2, Some(&extreme));

        assert!(
            chain.contains(
                "measured_I=0:measured_TP=99:measured_LRA=0:measured_thresh=-99:offset=-99:"
            ),
            "{chain}"
        );
    }

    #[test]
    fn conserva_el_canal_lfe() {
        for preset in Preset::ALL {
            assert!(restore_chain(preset, 6, None).contains("highpass=f=20,"));
            assert!(!restore_chain(preset, 1, None).contains("highpass=f=20,"));
        }
    }

    #[test]
    fn codificacion_segun_los_canales() {
        for (channels, bitrate) in [(1, "96k"), (2, "192k"), (6, "384k")] {
            assert_eq!(
                encode_args(channels),
                ["-c:a", "aac", "-aac_coder", "fast", "-b:a", bitrate]
            );
        }
    }

    #[test]
    fn datos_de_la_pista() {
        let info = AudioInfo::from_entries(
            1,
            &entries(&[
                ("stream.codec_name", "ac3"),
                ("stream.sample_rate", "48000"),
                ("stream.channels", "6"),
                ("stream.TAG:language", "spa"),
            ]),
        )
        .expect("pista válida");

        assert_eq!(
            info,
            AudioInfo {
                position: 1,
                tags: Tags {
                    language: Some("spa".to_string()),
                    ..Tags::default()
                },
                codec: "ac3".to_string(),
                sample_rate: 48000,
                channels: 6,
            }
        );
    }

    #[test]
    fn rechaza_una_pista_invalida() {
        for pairs in [
            [("stream.sample_rate", "0"), ("stream.channels", "2")],
            [("stream.sample_rate", "44100"), ("stream.channels", "0")],
            [("stream.codec_name", "aac"), ("stream.channels", "2")],
            [
                ("stream.codec_name", "aac"),
                ("stream.sample_rate", "44100"),
            ],
        ] {
            assert!(
                AudioInfo::from_entries(0, &entries(&pairs)).is_err(),
                "{pairs:?}"
            );
        }
    }

    fn os(list: &[&str]) -> Vec<OsString> {
        list.iter().map(OsString::from).collect()
    }

    /// Ejecuta `ffmpeg` con un plazo, para que un cuelgue no bloquee el test, y
    /// devuelve su salida de error.
    fn run(ffmpeg: &Path, args: &[OsString]) -> String {
        let mut child = tools::command(ffmpeg)
            .args(["-hide_banner", "-nostdin", "-nostats", "-y"])
            .args(args)
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .expect("ejecutar ffmpeg");

        let start = Instant::now();
        let status = loop {
            if let Some(status) = child.try_wait().expect("consultar ffmpeg") {
                break status;
            }
            if start.elapsed() > Duration::from_secs(20) {
                child.kill().expect("matar ffmpeg");
                child.wait().expect("esperar a ffmpeg");
                panic!("ffmpeg no terminó a tiempo: {args:?}");
            }
            thread::sleep(Duration::from_millis(50));
        };

        // La salida es corta: cabe en la tubería sin bloquear al proceso.
        let mut stderr = String::new();
        if let Some(mut pipe) = child.stderr.take() {
            pipe.read_to_string(&mut stderr).expect("leer la salida");
        }
        assert!(status.success(), "{args:?}: {stderr}");
        stderr
    }

    /// Restaura y codifica `input` en `output`.
    fn restore(ffmpeg: &Path, input: &Path, output: &Path, chain: &str, channels: u32) {
        let mut args: Vec<OsString> = vec!["-v".into(), "error".into(), "-i".into(), input.into()];
        args.extend(os(&["-af", chain]));
        args.extend(encode_args(channels).into_iter().map(OsString::from));
        args.push(output.into());
        run(ffmpeg, &args);
    }

    #[test]
    #[ignore = "requiere ffmpeg en el PATH"]
    fn ffmpeg_normaliza_el_audio_en_dos_pasadas() {
        let toolbox = tools::Toolbox::detect().expect("ffmpeg disponible");
        let tmp = tempfile::tempdir().expect("directorio temporal");
        let source = "aevalsrc='0.1*sin(2*PI*440*t)+0.002*(random(0)*2-1)':s=44100:d=10";

        for (channels, layout) in [(1, "mono"), (2, "stereo"), (6, "5.1")] {
            let input = tmp.path().join(format!("entrada-{channels}.wav"));
            let format = format!("aformat=channel_layouts={layout}");
            let mut generate = os(&["-v", "error", "-f", "lavfi", "-i", source, "-af", &format]);
            generate.push(input.clone().into());
            run(&toolbox.ffmpeg, &generate);

            for preset in Preset::ALL {
                let cancel = AtomicBool::new(false);
                let measured = measure(&toolbox.ffmpeg, &input, 0, preset, channels, &cancel)
                    .expect("medir")
                    .expect("no es silencio");
                let output = tmp.path().join(format!("{preset}-{channels}.m4a"));
                let chain = restore_chain(preset, channels, Some(&measured));
                restore(&toolbox.ffmpeg, &input, &output, &chain, channels);

                let mut check: Vec<OsString> = vec!["-i".into(), output.into()];
                check.extend(os(&[
                    "-af",
                    "loudnorm=print_format=json",
                    "-f",
                    "null",
                    "-",
                ]));
                let result = Loudness::parse(&run(&toolbox.ffmpeg, &check))
                    .expect("medir la salida")
                    .expect("la salida no es silencio");

                assert!(
                    (-17.0..=-15.0).contains(&result.integrated),
                    "{preset} {layout}: {} LUFS",
                    result.integrated
                );
            }
        }
    }

    #[test]
    #[ignore = "requiere ffmpeg en el PATH"]
    fn la_codificacion_no_se_cuelga_con_un_inicio_casi_en_silencio() {
        let toolbox = tools::Toolbox::detect().expect("ffmpeg disponible");
        let tmp = tempfile::tempdir().expect("directorio temporal");
        let source = "aevalsrc='0.02*sin(2*PI*220*t)+0.002*(random(0)*2-1)':s=44100:d=5";

        let mut args = os(&[
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            source,
            "-af",
            "adelay=1500",
        ]);
        args.extend(encode_args(1).into_iter().map(OsString::from));
        args.push(tmp.path().join("salida.m4a").into());

        run(&toolbox.ffmpeg, &args);
    }

    #[test]
    #[ignore = "requiere ffmpeg en el PATH"]
    fn el_silencio_total_se_restaura_sin_normalizar() {
        let toolbox = tools::Toolbox::detect().expect("ffmpeg disponible");
        let tmp = tempfile::tempdir().expect("directorio temporal");
        let input = tmp.path().join("silencio.wav");
        let mut generate = os(&["-v", "error", "-f", "lavfi", "-t", "3"]);
        generate.extend(os(&["-i", "anullsrc=r=44100:cl=mono"]));
        generate.push(input.clone().into());
        run(&toolbox.ffmpeg, &generate);

        for preset in Preset::ALL {
            let cancel = AtomicBool::new(false);
            let measured = measure(&toolbox.ffmpeg, &input, 0, preset, 1, &cancel).expect("medir");
            assert_eq!(measured, None, "{preset}");

            let output = tmp.path().join(format!("{preset}.m4a"));
            let chain = restore_chain(preset, 1, None);
            restore(&toolbox.ffmpeg, &input, &output, &chain, 1);
        }
    }
}
