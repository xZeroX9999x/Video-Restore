//! Detección de los encoders de vídeo disponibles en `ffmpeg`.
//!
//! Se prefiere la codificación por hardware (NVENC, AMF, QSV) y se recurre a la
//! CPU si no funciona. Que un encoder aparezca en `ffmpeg -encoders` no implica
//! que haya GPU o driver, así que cada candidato se prueba de verdad.

use std::collections::HashSet;
use std::path::Path;
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::Context;

use crate::tools;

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
            Encoder::Libx264 => "libx264",
            Encoder::Libx265 => "libx265",
        }
    }

    /// Códec que produce el encoder.
    pub fn codec(self) -> Codec {
        match self {
            Encoder::H264Nvenc | Encoder::H264Amf | Encoder::H264Qsv | Encoder::Libx264 => {
                Codec::H264
            }
            Encoder::HevcNvenc | Encoder::HevcAmf | Encoder::HevcQsv | Encoder::Libx265 => {
                Codec::Hevc
            }
        }
    }

    /// Indica si el encoder usa la GPU.
    pub fn is_hardware(self) -> bool {
        !matches!(self, Encoder::Libx264 | Encoder::Libx265)
    }

    /// Candidatos para `codec` por orden de preferencia: NVENC, AMF, QSV y CPU.
    pub fn candidates(codec: Codec) -> [Encoder; 4] {
        match codec {
            Codec::H264 => [
                Encoder::H264Nvenc,
                Encoder::H264Amf,
                Encoder::H264Qsv,
                Encoder::Libx264,
            ],
            Codec::Hevc => [
                Encoder::HevcNvenc,
                Encoder::HevcAmf,
                Encoder::HevcQsv,
                Encoder::Libx265,
            ],
        }
    }

    /// Formato de píxel con el que se codifica.
    pub fn pix_fmt(self) -> &'static str {
        match self {
            Encoder::H264Qsv | Encoder::HevcQsv => "nv12",
            _ => "yuv420p",
        }
    }

    /// Opciones de calidad visualmente alta (el grano la necesita).
    pub fn quality_args(self) -> Vec<&'static str> {
        match self {
            Encoder::Libx264 => vec!["-preset", "medium", "-crf", "18"],
            Encoder::Libx265 => vec!["-preset", "medium", "-crf", "20"],
            Encoder::H264Nvenc | Encoder::HevcNvenc => {
                vec!["-preset", "p5", "-rc", "vbr", "-cq", "19", "-b:v", "0"]
            }
            Encoder::H264Amf | Encoder::HevcAmf => vec![
                "-quality", "quality", "-rc", "cqp", "-qp_i", "18", "-qp_p", "20",
            ],
            Encoder::H264Qsv | Encoder::HevcQsv => {
                vec!["-preset", "slow", "-global_quality", "19"]
            }
        }
    }
}

/// Devuelve el mejor encoder de `codec` que funciona con el `ffmpeg` dado.
///
/// `size` es el tamaño de salida: algunos encoders tienen un máximo (p. ej.
/// `h264_nvenc` no admite más de 4096 px).
///
/// # Errores
///
/// Falla si `ffmpeg` no se puede ejecutar, si no puede listar sus encoders o si
/// ningún candidato consigue codificar.
pub fn detect(ffmpeg: &Path, codec: Codec, size: (u32, u32)) -> anyhow::Result<Encoder> {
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

    select(codec, &listed, |encoder| probe(ffmpeg, encoder, size))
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

/// Elige el primer candidato de `codec` que esté listado y supere `works`.
fn select(
    codec: Codec,
    listed: &HashSet<&str>,
    mut works: impl FnMut(Encoder) -> bool,
) -> anyhow::Result<Encoder> {
    let candidates = Encoder::candidates(codec);

    candidates
        .into_iter()
        .find(|&encoder| listed.contains(encoder.ffmpeg_name()) && works(encoder))
        .with_context(|| {
            format!(
                "no funciona ningún encoder de vídeo {}; candidatos probados: {}",
                codec.name(),
                candidates.map(Encoder::ffmpeg_name).join(", ")
            )
        })
}

/// Indica si `encoder` consigue codificar unos pocos fotogramas a tiempo.
fn probe(ffmpeg: &Path, encoder: Encoder, size: (u32, u32)) -> bool {
    let (width, height) = (size.0.max(PROBE_MIN_SIDE), size.1.max(PROBE_MIN_SIDE));
    let source = format!("color=black:s={width}x{height}:r=25");
    // Con las opciones de calidad, para descartar las que el driver no admita.
    let spawned = ffmpeg_command(ffmpeg)
        .args(["-nostdin", "-v", "error"])
        .args(["-f", "lavfi", "-i", &source])
        .args(["-frames:v", "2", "-pix_fmt", encoder.pix_fmt()])
        .args(["-c:v", encoder.ffmpeg_name()])
        .args(encoder.quality_args())
        .args(["-f", "null", "-"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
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

        assert!(select(Codec::H264, &listed, |_| true).is_err());
    }

    #[test]
    fn respeta_la_prioridad_de_los_candidatos() {
        let listed = todos();

        for codec in [Codec::H264, Codec::Hevc] {
            let candidates = Encoder::candidates(codec);
            for (index, expected) in candidates.into_iter().enumerate() {
                let chosen = select(codec, &listed, |encoder| {
                    !candidates[..index].contains(&encoder)
                })
                .expect("debe elegir un encoder");

                assert_eq!(chosen, expected);
            }
        }
    }

    #[test]
    fn los_candidatos_van_en_orden_nvenc_amf_qsv_cpu() {
        assert_eq!(
            Encoder::candidates(Codec::H264).map(Encoder::ffmpeg_name),
            ["h264_nvenc", "h264_amf", "h264_qsv", "libx264"]
        );
        assert_eq!(
            Encoder::candidates(Codec::Hevc).map(Encoder::ffmpeg_name),
            ["hevc_nvenc", "hevc_amf", "hevc_qsv", "libx265"]
        );
    }

    #[test]
    fn no_prueba_un_encoder_que_no_esta_listado() {
        let listed = HashSet::from(["h264_qsv", "libx264"]);
        let mut probed = Vec::new();

        let chosen = select(Codec::H264, &listed, |encoder| {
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
            let chosen = select(codec, &listed, |encoder| !encoder.is_hardware())
                .expect("debe recurrir a la CPU");

            assert_eq!(chosen, expected);
        }
    }

    #[test]
    fn el_error_nombra_el_codec_y_los_candidatos() {
        let error = select(Codec::Hevc, &todos(), |_| false)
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
            assert!(candidates[..3].iter().all(|encoder| encoder.is_hardware()));
            assert!(!candidates[3].is_hardware());
        }
    }

    #[test]
    fn un_ffmpeg_inexistente_devuelve_error() {
        let tmp = tempfile::tempdir().expect("directorio temporal");
        let ffmpeg = tmp.path().join("no-existe");

        let error = detect(&ffmpeg, Codec::H264, (640, 480))
            .expect_err("debe fallar sin ffmpeg")
            .to_string();

        assert!(error.contains(&ffmpeg.display().to_string()), "{error}");
    }

    #[test]
    #[ignore = "requiere ffmpeg en el PATH"]
    fn detecta_un_encoder_real_para_cada_codec() {
        let toolbox = Toolbox::detect().expect("binarios disponibles");

        for codec in [Codec::H264, Codec::Hevc] {
            let encoder =
                detect(&toolbox.ffmpeg, codec, (640, 480)).expect("algún encoder funciona");

            assert_eq!(encoder.codec(), codec);
        }
    }
}
