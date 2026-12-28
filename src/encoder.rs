//! Detección de los encoders de vídeo disponibles en `ffmpeg`.
//!
//! Se prefiere la codificación por hardware (NVENC, AMF, QSV y, en Android,
//! MediaCodec) y se recurre a la CPU si no funciona. Que un encoder aparezca en
//! `ffmpeg -encoders` no implica que haya GPU o driver, así que cada candidato
//! se prueba de verdad. MediaCodec puede además ignorar en silencio los límites
//! de calidad o cambiar de cabeceras entre archivos, así que su prueba lo
//! comprueba.

use std::collections::HashSet;
use std::fs;
use std::path::Path;
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::Context;

use crate::filters::FrameRate;
use crate::tools;

/// Límites de cuantización de MediaCodec: con ellos la calidad iguala a la de
/// `libx264 -crf 18`.
const QP_LIMITS: [&str; 6] = ["-qp_i_max", "20", "-qp_p_max", "22", "-qp_b_max", "22"];

/// Bitrate mínimo y máximo que se pide a MediaCodec, en bits por segundo.
const MEDIACODEC_BITRATE: (u64, u64) = (2_000_000, 100_000_000);

/// Fotogramas de cada prueba de MediaCodec.
const MEDIACODEC_PROBE_FRAMES: &str = "10";

/// Tiempo máximo de la codificación de prueba.
const PROBE_TIMEOUT: Duration = Duration::from_secs(30);

/// Lado mínimo de la prueba: el hardware rechaza tamaños muy pequeños.
const PROBE_MIN_SIDE: u32 = 256;

/// Intervalo entre consultas al proceso de prueba.
const PROBE_POLL: Duration = Duration::from_millis(50);

/// Códec de vídeo de salida.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Codec {
    /// H.264 / AVC.
    H264,
    /// H.265 / HEVC.
    Hevc,
}

impl Codec {
    /// Nombre del códec para los mensajes.
    fn name(self) -> &'static str {
        match self {
            Codec::H264 => "H.264",
            Codec::Hevc => "HEVC",
        }
    }
}

/// Encoder de vídeo de `ffmpeg`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Encoder {
    /// H.264 en GPU NVIDIA.
    H264Nvenc,
    /// HEVC en GPU NVIDIA.
    HevcNvenc,
    /// H.264 en GPU AMD.
    H264Amf,
    /// HEVC en GPU AMD.
    HevcAmf,
    /// H.264 en GPU Intel.
    H264Qsv,
    /// HEVC en GPU Intel.
    HevcQsv,
    /// H.264 por hardware en Android.
    H264MediaCodec,
    /// HEVC por hardware en Android.
    HevcMediaCodec,
    /// H.264 en CPU.
    Libx264,
    /// HEVC en CPU.
    Libx265,
}

impl Encoder {
    /// Nombre con el que `ffmpeg` identifica el encoder.
    pub fn ffmpeg_name(self) -> &'static str {
        match self {
            Encoder::H264Nvenc => "h264_nvenc",
            Encoder::HevcNvenc => "hevc_nvenc",
            Encoder::H264Amf => "h264_amf",
            Encoder::HevcAmf => "hevc_amf",
            Encoder::H264Qsv => "h264_qsv",
            Encoder::HevcQsv => "hevc_qsv",
            Encoder::H264MediaCodec => "h264_mediacodec",
            Encoder::HevcMediaCodec => "hevc_mediacodec",
            Encoder::Libx264 => "libx264",
            Encoder::Libx265 => "libx265",
        }
    }

    /// Códec que produce el encoder.
    pub fn codec(self) -> Codec {
        match self {
            Encoder::H264Nvenc
            | Encoder::H264Amf
            | Encoder::H264Qsv
            | Encoder::H264MediaCodec
            | Encoder::Libx264 => Codec::H264,
            Encoder::HevcNvenc
            | Encoder::HevcAmf
            | Encoder::HevcQsv
            | Encoder::HevcMediaCodec
            | Encoder::Libx265 => Codec::Hevc,
        }
    }

    /// Indica si el encoder usa la GPU.
    pub fn is_hardware(self) -> bool {
        !matches!(self, Encoder::Libx264 | Encoder::Libx265)
    }

    /// Indica si el encoder es el de Android.
    pub fn is_mediacodec(self) -> bool {
        matches!(self, Encoder::H264MediaCodec | Encoder::HevcMediaCodec)
    }

    /// Candidatos para `codec` por orden de preferencia: NVENC, AMF, QSV,
    /// MediaCodec y CPU.
    pub fn candidates(codec: Codec) -> [Encoder; 5] {
        match codec {
            Codec::H264 => [
                Encoder::H264Nvenc,
                Encoder::H264Amf,
                Encoder::H264Qsv,
                Encoder::H264MediaCodec,
                Encoder::Libx264,
            ],
            Codec::Hevc => [
                Encoder::HevcNvenc,
                Encoder::HevcAmf,
                Encoder::HevcQsv,
                Encoder::HevcMediaCodec,
                Encoder::Libx265,
            ],
        }
    }

    /// Formato de píxel con el que se codifica.
    pub fn pix_fmt(self) -> &'static str {
        match self {
            Encoder::H264Qsv
            | Encoder::HevcQsv
            | Encoder::H264MediaCodec
            | Encoder::HevcMediaCodec => "nv12",
            _ => "yuv420p",
        }
    }

    /// Opciones de calidad visualmente alta (el grano la necesita).
    ///
    /// `size` y `fps` son los de salida: MediaCodec necesita un bitrate acorde.
    pub fn quality_args(self, size: (u32, u32), fps: FrameRate) -> Vec<String> {
        let args: &[&str] = match self {
            Encoder::Libx264 => &["-preset", "medium", "-crf", "18"],
            Encoder::Libx265 => &["-preset", "medium", "-crf", "20"],
            Encoder::H264Nvenc | Encoder::HevcNvenc => {
                &["-preset", "p5", "-rc", "vbr", "-cq", "19", "-b:v", "0"]
            }
            Encoder::H264Amf | Encoder::HevcAmf => &[
                "-quality", "quality", "-rc", "cqp", "-qp_i", "18", "-qp_p", "20",
            ],
            Encoder::H264Qsv | Encoder::HevcQsv => &["-preset", "slow", "-global_quality", "19"],
            Encoder::H264MediaCodec | Encoder::HevcMediaCodec => {
                let mut args = bitrate_args(size, fps);
                args.extend(QP_LIMITS.map(String::from));
                return args;
            }
        };
        args.iter().map(|&arg| arg.to_string()).collect()
    }
}

/// Bitrate que se pide a MediaCodec: 0,25 bits por píxel y fotograma, acotado.
fn mediacodec_bitrate(size: (u32, u32), fps: FrameRate) -> u64 {
    let pixels = u64::from(size.0).saturating_mul(u64::from(size.1));
    let rate = pixels.saturating_mul(u64::from(fps.num())) / (u64::from(fps.den()) * 4);
    rate.clamp(MEDIACODEC_BITRATE.0, MEDIACODEC_BITRATE.1)
}

/// Control de bitrate de MediaCodec, sin los límites de calidad.
fn bitrate_args(size: (u32, u32), fps: FrameRate) -> Vec<String> {
    vec![
        "-bitrate_mode".to_string(),
        "vbr".to_string(),
        "-b:v".to_string(),
        mediacodec_bitrate(size, fps).to_string(),
    ]
}

/// Devuelve el mejor encoder de `codec` que funciona con el `ffmpeg` dado.
///
/// `size` es el tamaño de salida: algunos encoders tienen un máximo (p. ej.
/// `h264_nvenc` no admite más de 4096 px). `fps` es la frecuencia de salida y,
/// sin `hardware`, solo se prueba la CPU.
///
/// # Errores
///
/// Falla si `ffmpeg` no se puede ejecutar, si no puede listar sus encoders o si
/// ningún candidato consigue codificar.
pub fn detect(
    ffmpeg: &Path,
    ffprobe: &Path,
    codec: Codec,
    size: (u32, u32),
    fps: FrameRate,
    hardware: bool,
) -> anyhow::Result<Encoder> {
    let output = ffmpeg_command(ffmpeg)
        .arg("-encoders")
        .output()
        .with_context(|| format!("no se pudo ejecutar {}", ffmpeg.display()))?;

    if !output.status.success() {
        anyhow::bail!(
            "{} -encoders terminó con error ({}): {}",
            ffmpeg.display(),
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    let listed = parse_video_encoders(&stdout);

    select(codec, hardware, &listed, |encoder| {
        if encoder.is_mediacodec() {
            probe_mediacodec(ffmpeg, ffprobe, encoder, size, fps)
        } else {
            probe(ffmpeg, encoder, size, fps)
        }
    })
}

/// Extrae los nombres de los encoders de vídeo de la salida de `-encoders`.
fn parse_video_encoders(output: &str) -> HashSet<&str> {
    output
        .lines()
        // La leyenda previa al separador también tiene líneas que empiezan por V.
        .skip_while(|line| line.trim() != "------")
        .skip(1)
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            let flags = fields.next()?;
            let name = fields.next()?;
            flags.starts_with('V').then_some(name)
        })
        .collect()
}

/// Elige el primer candidato de `codec` que esté listado y supere `works`; sin
/// `hardware`, solo cuentan los de CPU.
fn select(
    codec: Codec,
    hardware: bool,
    listed: &HashSet<&str>,
    mut works: impl FnMut(Encoder) -> bool,
) -> anyhow::Result<Encoder> {
    let candidates: Vec<Encoder> = Encoder::candidates(codec)
        .into_iter()
        .filter(|encoder| hardware || !encoder.is_hardware())
        .collect();

    candidates
        .iter()
        .copied()
        .find(|&encoder| listed.contains(encoder.ffmpeg_name()) && works(encoder))
        .with_context(|| {
            let names: Vec<&str> = candidates
                .iter()
                .map(|encoder| encoder.ffmpeg_name())
                .collect();
            format!(
                "no funciona ningún encoder de vídeo {}; candidatos probados: {}",
                codec.name(),
                names.join(", ")
            )
        })
}

/// Indica si `encoder` consigue codificar unos pocos fotogramas a tiempo.
fn probe(ffmpeg: &Path, encoder: Encoder, size: (u32, u32), fps: FrameRate) -> bool {
    let (width, height) = (size.0.max(PROBE_MIN_SIDE), size.1.max(PROBE_MIN_SIDE));
    let source = format!("color=black:s={width}x{height}:r=25");
    // Con las opciones de calidad, para descartar las que el driver no admita.
    let mut command = ffmpeg_command(ffmpeg);
    command
        .args(["-nostdin", "-v", "error"])
        .args(["-f", "lavfi", "-i", &source])
        .args(["-frames:v", "2", "-pix_fmt", encoder.pix_fmt()])
        .args(["-c:v", encoder.ffmpeg_name()])
        .args(encoder.quality_args(size, fps))
        .args(["-f", "null", "-"]);
    succeeds(command)
}

/// Prueba MediaCodec al tamaño real (puede fallar en tamaños pequeños): debe
/// respetar los límites de calidad y dar las mismas cabeceras sea cual sea el
/// contenido, porque los segmentos se unen sin recodificar.
fn probe_mediacodec(
    ffmpeg: &Path,
    ffprobe: &Path,
    encoder: Encoder,
    size: (u32, u32),
    fps: FrameRate,
) -> bool {
    let Ok(dir) = tempfile::tempdir() else {
        return false;
    };
    let (width, height) = size;
    let noise = format!("color=gray:s={width}x{height}:r=25,noise=alls=15:allf=t");
    let black = format!("color=black:s={width}x{height}:r=25");
    let [limited, free, dark] =
        ["limitado.mp4", "libre.mp4", "negro.mp4"].map(|name| dir.path().join(name));
    let command = |source: &str, quality: Vec<String>| {
        let mut command = ffmpeg_command(ffmpeg);
        command
            .args(["-nostdin", "-v", "error", "-f", "lavfi", "-i", source])
            .args(["-frames:v", MEDIACODEC_PROBE_FRAMES])
            // El mismo formato y color que los segmentos.
            .args(["-vf", "format=yuv420p,setparams=colorspace=bt709:range=tv"])
            .args(["-c:v", encoder.ffmpeg_name()])
            .args(quality)
            .args(["-pix_fmt", encoder.pix_fmt()]);
        command
    };

    // Con `-stats_enc_pre`, que la codificación necesita.
    let mut with_limits = command(&noise, encoder.quality_args(size, fps));
    with_limits
        .arg("-stats_enc_pre")
        .arg(dir.path().join("entrada.txt"))
        .args(["-stats_enc_pre_fmt", "{n}"])
        .arg(&limited);
    let mut without_limits = command(&noise, bitrate_args(size, fps));
    without_limits.arg(&free);
    let mut dark_frames = command(&black, encoder.quality_args(size, fps));
    dark_frames.arg(&dark);
    if !(succeeds(with_limits) && succeeds(without_limits) && succeeds(dark_frames)) {
        return false;
    }

    let length = |file: &Path| fs::metadata(file).map(|metadata| metadata.len());
    let (Ok(limited_length), Ok(free_length)) = (length(&limited), length(&free)) else {
        return false;
    };
    let (Ok(noise_headers), Ok(black_headers)) = (
        extradata_hash(ffprobe, &limited),
        extradata_hash(ffprobe, &dark),
    ) else {
        return false;
    };
    mediacodec_is_usable(
        (limited_length, free_length),
        (noise_headers.as_str(), black_headers.as_str()),
    )
}

/// Decide con los resultados de la prueba de MediaCodec.
///
/// `lengths` son los bytes del ruido con y sin límites: si los respeta, con
/// ellos ocupa al menos un 25 % más. `headers` son las cabeceras del ruido y de
/// los fotogramas negros.
fn mediacodec_is_usable(lengths: (u64, u64), headers: (&str, &str)) -> bool {
    let (limited, free) = lengths;
    free > 0 && limited.saturating_mul(4) >= free.saturating_mul(5) && headers.0 == headers.1
}

/// Huella de las cabeceras (`extradata`) del vídeo de `file`.
pub(crate) fn extradata_hash(ffprobe: &Path, file: &Path) -> anyhow::Result<String> {
    tools::probe_entries_with(
        ffprobe,
        file,
        "v:0",
        "stream=extradata_hash",
        &["-show_data_hash", "md5"],
    )?
    .remove("stream.extradata_hash")
    .with_context(|| format!("no se pudieron leer las cabeceras de {}", file.display()))
}

/// Ejecuta `command` sin mostrar nada; indica si termina bien y a tiempo.
fn succeeds(mut command: Command) -> bool {
    let spawned = command.stdout(Stdio::null()).stderr(Stdio::null()).spawn();
    let Ok(mut child) = spawned else {
        return false;
    };

    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return status.success(),
            Ok(None) if start.elapsed() < PROBE_TIMEOUT => thread::sleep(PROBE_POLL),
            // Plazo vencido o fallo al consultar: no se deja el proceso vivo.
            _ => {
                // Los errores se ignoran: el encoder ya se da por no funcional.
                let _ = child.kill();
                let _ = child.wait();
                return false;
            }
        }
    }
}

/// Prepara una invocación de `ffmpeg` sin la cabecera informativa.
fn ffmpeg_command(ffmpeg: &Path) -> Command {
    let mut command = tools::command(ffmpeg);
    command.arg("-hide_banner");
    command
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::Toolbox;

    const SALIDA: &str = "\
Encoders:
 V..... = Video
 A..... = Audio
 ------
 V....D libx264              libx264 H.264 / AVC / MPEG-4 AVC / MPEG-4 part 10 (codec h264)
 V....D libx264rgb           libx264 H.264 / AVC / MPEG-4 AVC / MPEG-4 part 10 RGB (codec h264)
 V..... hevc_v4l2m2m         V4L2 mem2mem HEVC encoder wrapper (codec hevc)
 A....D aac                  AAC (Advanced Audio Coding)
";

    /// Conjunto con todos los candidatos de ambos códecs.
    fn todos() -> HashSet<&'static str> {
        [Codec::H264, Codec::Hevc]
            .into_iter()
            .flat_map(Encoder::candidates)
            .map(Encoder::ffmpeg_name)
            .collect()
    }

    #[test]
    fn el_parseo_ignora_la_cabecera_y_el_audio() {
        let listed = parse_video_encoders(SALIDA);

        assert_eq!(
            listed,
            HashSet::from(["libx264", "libx264rgb", "hevc_v4l2m2m"])
        );
    }

    #[test]
    fn libx264rgb_no_cuenta_como_libx264() {
        let output = " ------\n V....D libx264rgb  descripción\n";
        let listed = parse_video_encoders(output);

        assert!(select(Codec::H264, true, &listed, |_| true).is_err());
    }

    #[test]
    fn respeta_la_prioridad_de_los_candidatos() {
        let listed = todos();

        for codec in [Codec::H264, Codec::Hevc] {
            let candidates = Encoder::candidates(codec);
            for (index, expected) in candidates.into_iter().enumerate() {
                let chosen = select(codec, true, &listed, |encoder| {
                    !candidates[..index].contains(&encoder)
                })
                .expect("debe elegir un encoder");

                assert_eq!(chosen, expected);
            }
        }
    }

    #[test]
    fn los_candidatos_van_en_orden_nvenc_amf_qsv_mediacodec_cpu() {
        assert_eq!(
            Encoder::candidates(Codec::H264).map(Encoder::ffmpeg_name),
            [
                "h264_nvenc",
                "h264_amf",
                "h264_qsv",
                "h264_mediacodec",
                "libx264"
            ]
        );
        assert_eq!(
            Encoder::candidates(Codec::Hevc).map(Encoder::ffmpeg_name),
            [
                "hevc_nvenc",
                "hevc_amf",
                "hevc_qsv",
                "hevc_mediacodec",
                "libx265"
            ]
        );
    }

    fn fps(num: u32, den: u32) -> FrameRate {
        FrameRate::new(num, den).expect("fps válido")
    }

    #[test]
    fn el_bitrate_de_mediacodec_depende_del_tamano_y_tiene_limites() {
        assert_eq!(mediacodec_bitrate((1280, 720), fps(25, 1)), 5_760_000);
        assert_eq!(mediacodec_bitrate((128, 96), fps(25, 1)), 2_000_000);
        assert_eq!(mediacodec_bitrate((7680, 4320), fps(60, 1)), 100_000_000);

        let args = Encoder::H264MediaCodec.quality_args((1280, 720), fps(25, 1));
        assert_eq!(
            args.join(" "),
            "-bitrate_mode vbr -b:v 5760000 -qp_i_max 20 -qp_p_max 22 -qp_b_max 22"
        );
    }

    #[test]
    fn mediacodec_solo_sirve_si_respeta_los_limites_y_las_cabeceras() {
        assert!(mediacodec_is_usable((125, 100), ("a", "a")));
        assert!(mediacodec_is_usable((216, 100), ("a", "a")));
        assert!(!mediacodec_is_usable((124, 100), ("a", "a")));
        assert!(!mediacodec_is_usable((100, 100), ("a", "a")));
        assert!(!mediacodec_is_usable((200, 100), ("a", "b")));
        assert!(!mediacodec_is_usable((200, 0), ("a", "a")));
    }

    #[test]
    fn sin_hardware_se_elige_la_cpu_sin_probar_nada_mas() {
        let listed = todos();

        for (codec, expected) in [
            (Codec::H264, Encoder::Libx264),
            (Codec::Hevc, Encoder::Libx265),
        ] {
            let mut probed = Vec::new();

            let chosen = select(codec, false, &listed, |encoder| {
                probed.push(encoder);
                true
            })
            .expect("debe elegir la CPU");

            assert_eq!(chosen, expected);
            assert_eq!(probed, [expected]);
        }
    }

    #[test]
    fn no_prueba_un_encoder_que_no_esta_listado() {
        let listed = HashSet::from(["h264_qsv", "libx264"]);
        let mut probed = Vec::new();

        let chosen = select(Codec::H264, true, &listed, |encoder| {
            probed.push(encoder);
            true
        })
        .expect("debe elegir un encoder");

        assert_eq!(chosen, Encoder::H264Qsv);
        assert_eq!(probed, [Encoder::H264Qsv]);
    }

    #[test]
    fn recurre_a_la_cpu_segun_el_codec() {
        let listed = todos();

        for (codec, expected) in [
            (Codec::H264, Encoder::Libx264),
            (Codec::Hevc, Encoder::Libx265),
        ] {
            let chosen = select(codec, true, &listed, |encoder| !encoder.is_hardware())
                .expect("debe recurrir a la CPU");

            assert_eq!(chosen, expected);
        }
    }

    #[test]
    fn el_error_nombra_el_codec_y_los_candidatos() {
        let error = select(Codec::Hevc, true, &todos(), |_| false)
            .expect_err("debe fallar si nada funciona")
            .to_string();

        assert!(error.contains("HEVC"), "{error}");
        for encoder in Encoder::candidates(Codec::Hevc) {
            assert!(error.contains(encoder.ffmpeg_name()), "{error}");
        }
    }

    #[test]
    fn los_candidatos_son_del_codec_y_acaban_en_cpu() {
        for codec in [Codec::H264, Codec::Hevc] {
            let candidates = Encoder::candidates(codec);

            assert!(candidates.iter().all(|encoder| encoder.codec() == codec));
            assert!(candidates[..4].iter().all(|encoder| encoder.is_hardware()));
            assert!(!candidates[4].is_hardware());
        }
    }

    #[test]
    fn un_ffmpeg_inexistente_devuelve_error() {
        let tmp = tempfile::tempdir().expect("directorio temporal");
        let ffmpeg = tmp.path().join("no-existe");

        let error = detect(&ffmpeg, &ffmpeg, Codec::H264, (640, 480), fps(25, 1), true)
            .expect_err("debe fallar sin ffmpeg")
            .to_string();

        assert!(error.contains(&ffmpeg.display().to_string()), "{error}");
    }

    #[test]
    #[ignore = "requiere ffmpeg en el PATH"]
    fn detecta_un_encoder_real_para_cada_codec() {
        let toolbox = Toolbox::detect().expect("binarios disponibles");

        for codec in [Codec::H264, Codec::Hevc] {
            let encoder = detect(
                &toolbox.ffmpeg,
                &toolbox.ffprobe,
                codec,
                (640, 480),
                fps(25, 1),
                true,
            )
            .expect("algún encoder funciona");

            assert_eq!(encoder.codec(), codec);
        }
    }
}
