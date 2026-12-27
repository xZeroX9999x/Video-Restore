//! Análisis del vídeo de entrada y reparto en segmentos.
//!
//! Los segmentos se expresan en fotogramas de la rejilla CFR de salida, de modo
//! que son contiguos y su concatenación equivale al vídeo continuo.

use std::collections::HashMap;
use std::ffi::OsString;
use std::path::Path;

use anyhow::Context;

use crate::filters::FrameRate;
use crate::tools;

/// Margen que se decodifica antes del inicio de cada segmento.
///
/// En MPEG-PS/TS el salto directo de `-ss` pierde o altera fotogramas (medido:
/// faltaban 30 de 300 en un TS). Saltando 10 s antes y recortando por marca de
/// tiempo, los segmentos coinciden exactamente con el vídeo continuo y, además,
/// los filtros temporales llegan estabilizados a la unión.
pub const PREROLL_SECONDS: f64 = 10.0;

/// Frecuencias estándar a las que se ajusta la detectada.
const STANDARD_RATES: [(u32, u32); 8] = [
    (24000, 1001),
    (24, 1),
    (25, 1),
    (30000, 1001),
    (30, 1),
    (50, 1),
    (60000, 1001),
    (60, 1),
];

/// Diferencia relativa máxima para ajustar a una frecuencia estándar.
///
/// Es menor que la que separa 24 de 24000/1001 (0,1 %).
const RATE_TOLERANCE: f64 = 0.0004;

/// Duración máxima admitida: 24 horas. Una mayor delata un contenedor corrupto.
const MAX_DURATION_SECONDS: f64 = 24.0 * 3600.0;

/// Datos del vídeo de entrada.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VideoInfo {
    /// Ancho en píxeles, ya aplicada la rotación que hace `ffmpeg`.
    pub width: u32,
    /// Alto en píxeles.
    pub height: u32,
    /// Fotogramas por segundo.
    pub fps: FrameRate,
    /// Duración en segundos.
    pub duration: f64,
    /// Relación de aspecto del píxel, si no es cuadrado.
    pub sample_aspect_ratio: Option<(u32, u32)>,
}

impl VideoInfo {
    /// Analiza `input` con `ffprobe`.
    ///
    /// # Errores
    ///
    /// Falla si `ffprobe` no puede analizar el archivo, si no tiene vídeo o si
    /// sus dimensiones, duración o frecuencia no son válidas.
    pub fn probe(ffprobe: &Path, input: &Path) -> anyhow::Result<Self> {
        // La `V` mayúscula excluye las carátulas incrustadas.
        let entries = tools::probe_entries(
            ffprobe,
            input,
            "V:0",
            "stream=width,height,avg_frame_rate,r_frame_rate,duration,sample_aspect_ratio\
             :stream_side_data=rotation:format=duration",
        )?;
        Self::from_entries(&entries)
            .with_context(|| format!("no se puede restaurar {}", input.display()))
    }

    /// Construye los datos a partir de las entradas de `ffprobe`.
    fn from_entries(entries: &HashMap<String, String>) -> anyhow::Result<Self> {
        if !entries.keys().any(|key| key.starts_with("stream.")) {
            anyhow::bail!("no hay ninguna pista de vídeo");
        }

        let side = |key: &str| {
            entries
                .get(key)
                .and_then(|value| value.parse::<u32>().ok())
                .filter(|&value| value > 0)
        };
        let (Some(width), Some(height)) = (side("stream.width"), side("stream.height")) else {
            anyhow::bail!("el vídeo no indica unas dimensiones válidas");
        };

        // MKV no suele guardar la duración del flujo, solo la del contenedor.
        let duration = ["stream.duration", "format.duration"]
            .into_iter()
            .filter_map(|key| entries.get(key)?.parse::<f64>().ok())
            .find(|value| value.is_finite() && *value > 0.0)
            .context("no se pudo determinar la duración del vídeo")?;

        let fps = ["stream.avg_frame_rate", "stream.r_frame_rate"]
            .into_iter()
            .filter_map(|key| entries.get(key)?.parse::<FrameRate>().ok())
            .find(|&rate| (1.0..=240.0).contains(&rate_value(rate)))
            .context("no se pudo determinar la frecuencia de fotogramas del vídeo")?;

        let sample_aspect_ratio = entries
            .get("stream.sample_aspect_ratio")
            .and_then(|value| parse_aspect(value));

        // `ffmpeg` gira solo estos vídeos y entrega los lados intercambiados.
        let quarter_turn = entries
            .get("side_data.rotation")
            .and_then(|value| value.parse::<f64>().ok())
            .is_some_and(|degrees| (degrees.abs() % 180.0 - 90.0).abs() < 1.0);
        let (width, height, sample_aspect_ratio) = if quarter_turn {
            let inverted = sample_aspect_ratio.map(|(num, den)| (den, num));
            (height, width, inverted)
        } else {
            (width, height, sample_aspect_ratio)
        };

        Ok(Self {
            width,
            height,
            fps: snap_rate(fps)?,
            duration,
            sample_aspect_ratio,
        })
    }
}

/// Fotogramas por segundo como número real.
fn rate_value(rate: FrameRate) -> f64 {
    f64::from(rate.num()) / f64::from(rate.den())
}

/// Ajusta `rate` a la frecuencia estándar más cercana, si está en tolerancia.
fn snap_rate(rate: FrameRate) -> anyhow::Result<FrameRate> {
    let value = rate_value(rate);
    let error = |(num, den): (u32, u32)| {
        let standard = f64::from(num) / f64::from(den);
        (value - standard).abs() / standard
    };
    let nearest = STANDARD_RATES
        .into_iter()
        .min_by(|&a, &b| error(a).total_cmp(&error(b)));

    match nearest {
        Some((num, den)) if error((num, den)) <= RATE_TOLERANCE => FrameRate::new(num, den),
        _ => Ok(rate),
    }
}

/// Interpreta `N:M`; devuelve `None` si no es válido o el píxel es cuadrado.
fn parse_aspect(value: &str) -> Option<(u32, u32)> {
    let (num, den) = value.split_once(':')?;
    let (num, den): (u32, u32) = (num.parse().ok()?, den.parse().ok()?);
    (num > 0 && den > 0 && num != den).then_some((num, den))
}

/// Segmento de vídeo, en fotogramas de la rejilla de salida.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Chunk {
    /// Posición del segmento, desde cero.
    pub index: usize,
    /// Primer fotograma.
    pub start_frame: u64,
    /// Número de fotogramas.
    pub frames: u64,
    /// Indica si es el último segmento.
    pub is_last: bool,
}

/// Reparte el vídeo en segmentos contiguos de `chunk_seconds`.
///
/// Un resto final de menos de un segundo se une al segmento anterior.
///
/// # Errores
///
/// Falla si `chunk_seconds` es cero o si la duración supera las 24 horas.
pub fn plan(info: &VideoInfo, chunk_seconds: u32) -> anyhow::Result<Vec<Chunk>> {
    if chunk_seconds == 0 {
        anyhow::bail!("la duración de los segmentos debe ser mayor que cero");
    }
    // Sin este tope, la lista de segmentos podría agotar la memoria.
    if info.duration > MAX_DURATION_SECONDS {
        anyhow::bail!(
            "la duración del vídeo ({} s) supera las 24 horas; el archivo puede estar dañado",
            info.duration
        );
    }
    let fps = rate_value(info.fps);
    let total = ((info.duration * fps).round() as u64).max(1);
    let size = ((f64::from(chunk_seconds) * fps).round() as u64).max(1);

    let mut chunks = Vec::new();
    let mut start_frame = 0;
    while start_frame < total {
        let remaining = total - start_frame;
        let mut frames = size.min(remaining);
        let rest = remaining - frames;
        if rest > 0 && (rest as f64) < fps {
            frames = remaining;
        }
        chunks.push(Chunk {
            index: chunks.len(),
            start_frame,
            frames,
            is_last: frames == remaining,
        });
        start_frame += frames;
    }

    Ok(chunks)
}

impl Chunk {
    /// Argumentos de entrada de `ffmpeg` para leer el segmento.
    ///
    /// Deben acompañarse del filtro `fps` con `start_time` igual al inicio del
    /// segmento, que descarta los fotogramas del margen previo.
    pub fn input_args(self, fps: FrameRate, input: &Path) -> Vec<OsString> {
        let seek = (fps.seconds_at(self.start_frame) - PREROLL_SECONDS).max(0.0);

        vec![
            "-ss".into(),
            format!("{seek:.6}").into(),
            "-noaccurate_seek".into(),
            "-copyts".into(),
            "-start_at_zero".into(),
            "-i".into(),
            input.into(),
            "-map".into(),
            "0:V:0".into(),
        ]
    }

    /// Argumentos de salida de `ffmpeg` que acotan el segmento.
    ///
    /// El último no se limita: la duración del contenedor es aproximada y no
    /// debe recortar el final.
    pub fn output_args(self) -> Vec<OsString> {
        if self.is_last {
            Vec::new()
        } else {
            vec!["-frames:v".into(), self.frames.to_string().into()]
        }
    }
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

    /// Entradas válidas, con las claves de `changes` añadidas o sustituidas.
    fn video(changes: &[(&str, &str)]) -> HashMap<String, String> {
        let mut map = entries(&[
            ("stream.width", "720"),
            ("stream.height", "480"),
            ("stream.avg_frame_rate", "25/1"),
            ("stream.r_frame_rate", "25/1"),
            ("stream.duration", "10.0"),
        ]);
        map.extend(entries(changes));
        map
    }

    fn info(changes: &[(&str, &str)]) -> VideoInfo {
        VideoInfo::from_entries(&video(changes)).expect("vídeo válido")
    }

    fn rate(value: &str) -> FrameRate {
        value.parse().expect("fps válido")
    }

    #[test]
    fn mkv_usa_la_duracion_del_formato() {
        let mut map = video(&[("format.duration", "25.5")]);
        map.remove("stream.duration");

        let info = VideoInfo::from_entries(&map).expect("vídeo válido");

        assert_eq!((info.width, info.height), (720, 480));
        assert_eq!(info.duration, 25.5);
    }

    #[test]
    fn rechaza_datos_invalidos() {
        assert!(VideoInfo::from_entries(&entries(&[("format.duration", "5")])).is_err());
        for changes in [
            [("stream.width", "0")],
            [("stream.duration", "0")],
            [("stream.duration", "inf")],
        ] {
            assert!(
                VideoInfo::from_entries(&video(&changes)).is_err(),
                "{changes:?}"
            );
        }
        let fps = video(&[
            ("stream.avg_frame_rate", "0/0"),
            ("stream.r_frame_rate", "1000/1"),
        ]);
        assert!(VideoInfo::from_entries(&fps).is_err());
    }

    #[test]
    fn avg_invalido_recurre_a_r_frame_rate() {
        for avg in ["0/0", "1000/1", "1/2"] {
            let info = info(&[
                ("stream.avg_frame_rate", avg),
                ("stream.r_frame_rate", "50/1"),
            ]);

            assert_eq!(info.fps, rate("50/1"), "{avg}");
        }
    }

    #[test]
    fn ajusta_a_la_frecuencia_estandar_mas_cercana() {
        for (input, expected) in [
            ("2997/100", "30000/1001"),
            ("2997/125", "24000/1001"),
            ("24000/1001", "24000/1001"),
            ("24/1", "24/1"),
            ("30/1", "30/1"),
            ("243/10", "243/10"),
        ] {
            let info = info(&[("stream.avg_frame_rate", input)]);

            assert_eq!(info.fps, rate(expected), "{input}");
        }
    }

    #[test]
    fn relacion_de_aspecto_del_pixel() {
        let sar = |value| info(&[("stream.sample_aspect_ratio", value)]).sample_aspect_ratio;

        assert_eq!(sar("8:9"), Some((8, 9)));
        for value in ["1:1", "0:1", "1:0", "abc"] {
            assert_eq!(sar(value), None, "{value}");
        }
        assert_eq!(info(&[]).sample_aspect_ratio, None);
    }

    #[test]
    fn la_rotacion_intercambia_los_lados_y_el_aspecto() {
        let rotated = |degrees| {
            let info = info(&[
                ("side_data.rotation", degrees),
                ("stream.sample_aspect_ratio", "8:9"),
            ]);
            (info.width, info.height, info.sample_aspect_ratio)
        };

        for degrees in ["90", "-90", "270", "-90.000000"] {
            assert_eq!(rotated(degrees), (480, 720, Some((9, 8))), "{degrees}");
        }
        for degrees in ["0", "180", "-180", "45", "abc"] {
            assert_eq!(rotated(degrees), (720, 480, Some((8, 9))), "{degrees}");
        }
    }

    /// Segmentos de 7 s a 25 fps para la duración dada.
    fn frames_of(duration: &str) -> Vec<u64> {
        let chunks = plan(&info(&[("stream.duration", duration)]), 7).expect("plan");

        let mut next = 0;
        for (index, chunk) in chunks.iter().enumerate() {
            assert_eq!((chunk.index, chunk.start_frame), (index, next));
            assert_eq!(chunk.is_last, index + 1 == chunks.len());
            next += chunk.frames;
        }
        chunks.iter().map(|chunk| chunk.frames).collect()
    }

    #[test]
    fn plan_contiguo_y_con_suma_exacta() {
        assert_eq!(frames_of("25"), [175, 175, 175, 100]);
        assert_eq!(frames_of("14"), [175, 175]);
        assert_eq!(frames_of("15"), [175, 175, 25]);
    }

    #[test]
    fn plan_une_el_resto_corto() {
        assert_eq!(frames_of("14.96"), [175, 199]);
        assert_eq!(frames_of("7.5"), [188]);
    }

    #[test]
    fn plan_de_un_video_corto() {
        assert_eq!(frames_of("2"), [50]);
        assert_eq!(frames_of("0.001"), [1]);
    }

    #[test]
    fn plan_rechaza_cero_segundos() {
        assert!(plan(&info(&[]), 0).is_err());
    }

    #[test]
    fn plan_rechaza_mas_de_24_horas() {
        assert!(plan(&info(&[("stream.duration", "86400")]), 30).is_ok());
        assert!(plan(&info(&[("stream.duration", "86401")]), 30).is_err());
        assert!(plan(&info(&[("stream.duration", "1e18")]), 30).is_err());
    }

    #[test]
    fn argumentos_de_ffmpeg() {
        let chunk = Chunk {
            index: 1,
            start_frame: 750,
            frames: 175,
            is_last: false,
        };
        let input = Path::new("entrada.ts");

        assert_eq!(
            chunk.input_args(rate("25/1"), input),
            [
                "-ss",
                "20.000000",
                "-noaccurate_seek",
                "-copyts",
                "-start_at_zero",
                "-i",
                "entrada.ts",
                "-map",
                "0:V:0"
            ]
            .map(OsString::from)
        );
        assert_eq!(
            chunk.output_args(),
            ["-frames:v", "175"].map(OsString::from)
        );

        let first_last = Chunk {
            start_frame: 100,
            is_last: true,
            ..chunk
        };
        assert_eq!(
            first_last.input_args(rate("25/1"), input)[1],
            OsString::from("0.000000")
        );
        assert!(first_last.output_args().is_empty());
    }

    /// Ejecuta `ffmpeg` y devuelve su salida estándar.
    fn run(ffmpeg: &Path, args: &[OsString]) -> String {
        let output = tools::command(ffmpeg)
            .args(["-v", "error", "-nostdin"])
            .args(args)
            .output()
            .expect("ejecutar ffmpeg");

        assert!(
            output.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).into_owned()
    }

    /// Hashes por fotograma de una salida `framemd5`.
    fn hashes(framemd5: &str) -> Vec<String> {
        framemd5
            .lines()
            .filter(|line| !line.starts_with('#'))
            .filter_map(|line| line.rsplit(',').next())
            .map(|hash| hash.trim().to_string())
            .collect()
    }

    #[test]
    #[ignore = "requiere ffmpeg en el PATH"]
    fn los_segmentos_coinciden_con_el_video_continuo() {
        let toolbox = tools::Toolbox::detect().expect("ffmpeg disponible");
        let tmp = tempfile::tempdir().expect("directorio temporal");
        let mkv = tmp.path().join("entrada.mkv");
        let ts = tmp.path().join("entrada.ts");
        let args = |list: &[&str]| list.iter().map(OsString::from).collect::<Vec<_>>();

        let mut generate = args(&["-f", "lavfi", "-i", "testsrc2=s=160x120:r=30000/1001"]);
        generate.extend(args(&[
            "-t", "25", "-pix_fmt", "yuv420p", "-c:v", "libx264",
        ]));
        generate.extend(args(&["-preset", "ultrafast", "-bf", "2", "-g", "250"]));
        generate.push(mkv.clone().into());
        run(&toolbox.ffmpeg, &generate);

        let mut copy: Vec<OsString> = vec!["-i".into(), mkv.clone().into()];
        copy.extend(args(&["-c", "copy"]));
        copy.push(ts.clone().into());
        run(&toolbox.ffmpeg, &copy);

        for input in [mkv, ts] {
            let mut full: Vec<OsString> = vec!["-i".into(), input.clone().into()];
            full.extend(args(&["-map", "0:V:0"]));
            full.extend(args(&["-vf", "fps=30000/1001:start_time=0"]));
            full.extend(args(&["-f", "framemd5", "-"]));
            let expected = hashes(&run(&toolbox.ffmpeg, &full));
            assert!(!expected.is_empty());

            let info = VideoInfo::probe(&toolbox.ffprobe, &input).expect("analizar");
            assert_eq!(info.fps, rate("30000/1001"));

            let mut joined = Vec::new();
            for chunk in plan(&info, 7).expect("plan") {
                let start = info.fps.seconds_at(chunk.start_frame);
                let mut segment = chunk.input_args(info.fps, &input);
                segment.push("-vf".into());
                segment.push(format!("fps=30000/1001:start_time={start:.6}").into());
                segment.extend(chunk.output_args());
                segment.extend(args(&["-f", "framemd5", "-"]));
                joined.extend(hashes(&run(&toolbox.ffmpeg, &segment)));
            }

            assert_eq!(joined, expected, "{}", input.display());
        }
    }
}
