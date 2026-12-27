//! Construcción de las cadenas `-vf` de FFmpeg para la restauración.
//!
//! Módulo puro: solo genera texto, no lanza procesos. La cadena de
//! pre-limpieza se aplica antes de la IA y la de masterización después.

use std::fmt;
use std::str::FromStr;

/// Intensidad de la restauración.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum Preset {
    /// Limpieza moderada.
    Balanced,
    /// Limpieza fuerte.
    #[default]
    Aggressive,
    /// Limpieza máxima, para material muy degradado.
    Nuclear,
}

impl Preset {
    /// Todos los presets, de menor a mayor intensidad.
    pub const ALL: [Preset; 3] = [Preset::Balanced, Preset::Aggressive, Preset::Nuclear];

    /// Nombre del preset.
    pub fn name(self) -> &'static str {
        match self {
            Preset::Balanced => "balanced",
            Preset::Aggressive => "aggressive",
            Preset::Nuclear => "nuclear",
        }
    }

    /// Factor con el que debe trabajar la IA para la escala de salida dada.
    ///
    /// Con salida 2x, los presets fuertes escalan a 4x y reducen después
    /// (supersampling).
    pub fn ai_factor(self, output: Upscale) -> u32 {
        match (output, self) {
            (Upscale::X2, Preset::Balanced) => 2,
            (Upscale::X2, Preset::Aggressive | Preset::Nuclear) | (Upscale::X4, _) => 4,
        }
    }

    /// Valores de los filtros para este preset.
    fn params(self) -> &'static Params {
        match self {
            Preset::Balanced => &BALANCED,
            Preset::Aggressive => &AGGRESSIVE,
            Preset::Nuclear => &NUCLEAR,
        }
    }
}

impl fmt::Display for Preset {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

impl FromStr for Preset {
    type Err = anyhow::Error;

    fn from_str(s: &str) -> anyhow::Result<Self> {
        Preset::ALL
            .into_iter()
            .find(|preset| preset.name().eq_ignore_ascii_case(s))
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "preset desconocido «{s}»; valores válidos: {}",
                    Preset::ALL.map(Preset::name).join(", ")
                )
            })
    }
}

/// Frecuencia de fotogramas expresada como fracción.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FrameRate {
    num: u32,
    den: u32,
}

impl FrameRate {
    /// Crea la frecuencia `num/den`.
    ///
    /// # Errores
    ///
    /// Falla si el numerador o el denominador son cero.
    pub fn new(num: u32, den: u32) -> anyhow::Result<Self> {
        if num == 0 || den == 0 {
            anyhow::bail!("frecuencia de fotogramas no válida: {num}/{den} (no puede haber ceros)");
        }
        Ok(Self { num, den })
    }

    /// Numerador.
    pub fn num(self) -> u32 {
        self.num
    }

    /// Denominador.
    pub fn den(self) -> u32 {
        self.den
    }

    /// Instante, en segundos, en el que empieza el fotograma `frame`.
    pub fn seconds_at(self, frame: u64) -> f64 {
        frame as f64 * f64::from(self.den) / f64::from(self.num)
    }
}

impl fmt::Display for FrameRate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.num, self.den)
    }
}

impl FromStr for FrameRate {
    type Err = anyhow::Error;

    fn from_str(s: &str) -> anyhow::Result<Self> {
        let (num, den) = s.split_once('/').unwrap_or((s, "1"));
        let parse = |part: &str| {
            part.parse::<u32>().map_err(|_| {
                anyhow::anyhow!(
                    "frecuencia de fotogramas no válida «{s}»; se espera «30000/1001» o «25»"
                )
            })
        };
        Self::new(parse(num)?, parse(den)?)
    }
}

/// Escala de salida respecto al video original.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Upscale {
    /// Doble de ancho y alto.
    X2,
    /// Cuádruple de ancho y alto.
    X4,
}

impl Upscale {
    /// Factor multiplicador.
    pub fn factor(self) -> u32 {
        match self {
            Upscale::X2 => 2,
            Upscale::X4 => 4,
        }
    }
}

/// Valores de los filtros de un preset.
struct Params {
    deblock_filter: &'static str,
    deblock_alpha: f64,
    /// Valor común de `beta`, `gamma` y `delta`.
    deblock_thresholds: f64,
    atadenoise_0a: f64,
    atadenoise_0b: f64,
    /// Valor común de `1a` y `2a`.
    atadenoise_chroma_a: f64,
    /// Valor común de `1b` y `2b`.
    atadenoise_chroma_b: f64,
    atadenoise_size: u32,
    /// `luma_spatial:chroma_spatial:luma_tmp:chroma_tmp`.
    hqdn3d: [f64; 4],
    gradfun_strength: f64,
    cas_strength: f64,
    contrast: f64,
    brightness: f64,
    saturation: f64,
    gamma: f64,
    grain: u32,
}

const BALANCED: Params = Params {
    deblock_filter: "weak",
    deblock_alpha: 0.098,
    deblock_thresholds: 0.05,
    atadenoise_0a: 0.02,
    atadenoise_0b: 0.04,
    atadenoise_chroma_a: 0.02,
    atadenoise_chroma_b: 0.04,
    atadenoise_size: 5,
    hqdn3d: [2.0, 1.5, 3.0, 2.25],
    gradfun_strength: 1.2,
    cas_strength: 0.3,
    contrast: 1.02,
    brightness: 0.0,
    saturation: 1.03,
    gamma: 1.0,
    grain: 3,
};

const AGGRESSIVE: Params = Params {
    deblock_filter: "strong",
    deblock_alpha: 0.14,
    deblock_thresholds: 0.08,
    atadenoise_0a: 0.03,
    atadenoise_0b: 0.08,
    atadenoise_chroma_a: 0.04,
    atadenoise_chroma_b: 0.1,
    atadenoise_size: 9,
    hqdn3d: [4.0, 3.0, 6.0, 4.5],
    gradfun_strength: 2.0,
    cas_strength: 0.45,
    contrast: 1.04,
    brightness: 0.0,
    saturation: 1.06,
    gamma: 1.02,
    grain: 5,
};

const NUCLEAR: Params = Params {
    deblock_filter: "strong",
    deblock_alpha: 0.2,
    deblock_thresholds: 0.12,
    atadenoise_0a: 0.05,
    atadenoise_0b: 0.15,
    atadenoise_chroma_a: 0.06,
    atadenoise_chroma_b: 0.2,
    atadenoise_size: 13,
    hqdn3d: [7.0, 5.0, 9.0, 7.0],
    gradfun_strength: 3.5,
    cas_strength: 0.6,
    contrast: 1.06,
    brightness: 0.0,
    saturation: 1.1,
    gamma: 1.04,
    grain: 8,
};

/// Calcula las dimensiones de salida, redondeadas a par (requisito de `yuv420p`).
///
/// # Errores
///
/// Falla si alguna dimensión es cero o si el resultado no cabe en `u32`.
pub fn output_size(width: u32, height: u32, output: Upscale) -> anyhow::Result<(u32, u32)> {
    if width == 0 || height == 0 {
        anyhow::bail!("dimensiones no válidas: {width}x{height}");
    }
    let scale = |side: u32| {
        side.checked_mul(output.factor())
            .and_then(|scaled| scaled.checked_next_multiple_of(2))
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "dimensiones demasiado grandes: {width}x{height} a {}x",
                    output.factor()
                )
            })
    };
    Ok((scale(width)?, scale(height)?))
}

/// Cadena de pre-limpieza, previa a la IA, con salida a FPS constante.
///
/// `start_frame` es el primer fotograma del segmento: ancla la rejilla CFR a su
/// instante y descarta los fotogramas del margen previo.
pub fn pre_clean_chain(preset: Preset, fps: FrameRate, start_frame: u64) -> String {
    let p = preset.params();
    let [luma_spatial, chroma_spatial, luma_tmp, chroma_tmp] = p.hqdn3d;
    let filter = p.deblock_filter;
    let alpha = p.deblock_alpha;
    let th = p.deblock_thresholds;
    let (a0, b0) = (p.atadenoise_0a, p.atadenoise_0b);
    let (ca, cb) = (p.atadenoise_chroma_a, p.atadenoise_chroma_b);
    let size = p.atadenoise_size;

    [
        // Solo toca los cuadros marcados como entrelazados.
        "bwdif=mode=send_frame:parity=auto:deint=interlaced".to_string(),
        // Antes del denoise, mientras la rejilla de bloques sigue intacta.
        format!("deblock=filter={filter}:block=8:alpha={alpha}:beta={th}:gamma={th}:delta={th}"),
        "deflicker=size=5:mode=am".to_string(),
        format!("atadenoise=0a={a0}:0b={b0}:1a={ca}:1b={cb}:2a={ca}:2b={cb}:s={size}"),
        format!("hqdn3d={luma_spatial}:{chroma_spatial}:{luma_tmp}:{chroma_tmp}"),
        format!("gradfun=strength={}:radius=16", p.gradfun_strength),
        format!(
            "fps=fps={fps}:start_time={:.6}",
            fps.seconds_at(start_frame)
        ),
    ]
    .join(",")
}

/// Cadena de masterización, posterior a la IA.
///
/// `width` y `height` son el tamaño final: el mismo `scale` sirve para el
/// supersampling 4x a 2x y para el fallback `lanczos` sin IA.
pub fn master_chain(preset: Preset, width: u32, height: u32) -> String {
    let p = preset.params();

    [
        format!(
            "scale={width}:{height}:flags=lanczos+accurate_rnd+full_chroma_int\
             :out_color_matrix=bt709:out_range=tv"
        ),
        "format=yuv420p".to_string(),
        "setparams=colorspace=bt709:range=tv".to_string(),
        // Solo luma.
        format!("cas=strength={}:planes=1", p.cas_strength),
        format!(
            "eq=contrast={}:brightness={}:saturation={}:gamma={}",
            p.contrast, p.brightness, p.saturation, p.gamma
        ),
        // Grano temporal y uniforme en luma; semilla fija para salida reproducible.
        format!("noise=c0_seed=1:c0s={}:c0f=t+u", p.grain),
    ]
    .join(",")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Nombres de los filtros de una cadena, en orden.
    fn names(chain: &str) -> Vec<&str> {
        chain
            .split(',')
            .map(|filter| filter.split_once('=').map_or(filter, |(name, _)| name))
            .collect()
    }

    /// Valor numérico que sigue a `key` en la cadena.
    fn value_after(chain: &str, key: &str) -> f64 {
        let (_, rest) = chain.split_once(key).expect("clave presente");
        rest.split([':', ','])
            .next()
            .expect("valor presente")
            .parse()
            .expect("valor numérico")
    }

    fn fps() -> FrameRate {
        FrameRate::new(30000, 1001).expect("fps válido")
    }

    #[test]
    fn orden_de_los_filtros() {
        for preset in Preset::ALL {
            assert_eq!(
                names(&pre_clean_chain(preset, fps(), 0)),
                [
                    "bwdif",
                    "deblock",
                    "deflicker",
                    "atadenoise",
                    "hqdn3d",
                    "gradfun",
                    "fps"
                ],
                "{preset}"
            );
            assert_eq!(
                names(&master_chain(preset, 640, 480)),
                ["scale", "format", "setparams", "cas", "eq", "noise"],
                "{preset}"
            );
        }
    }

    #[test]
    fn cadenas_completas_de_nuclear() {
        assert_eq!(
            pre_clean_chain(Preset::Nuclear, fps(), 900),
            "bwdif=mode=send_frame:parity=auto:deint=interlaced,\
             deblock=filter=strong:block=8:alpha=0.2:beta=0.12:gamma=0.12:delta=0.12,\
             deflicker=size=5:mode=am,\
             atadenoise=0a=0.05:0b=0.15:1a=0.06:1b=0.2:2a=0.06:2b=0.2:s=13,\
             hqdn3d=7:5:9:7,\
             gradfun=strength=3.5:radius=16,\
             fps=fps=30000/1001:start_time=30.030000"
        );
        assert_eq!(
            master_chain(Preset::Nuclear, 1440, 1080),
            "scale=1440:1080:flags=lanczos+accurate_rnd+full_chroma_int\
             :out_color_matrix=bt709:out_range=tv,\
             format=yuv420p,\
             setparams=colorspace=bt709:range=tv,\
             cas=strength=0.6:planes=1,\
             eq=contrast=1.06:brightness=0:saturation=1.1:gamma=1.04,\
             noise=c0_seed=1:c0s=8:c0f=t+u"
        );
    }

    #[test]
    fn la_intensidad_crece_con_el_preset() {
        let values = Preset::ALL.map(|preset| {
            let pre = pre_clean_chain(preset, fps(), 0);
            let master = master_chain(preset, 640, 480);
            [
                value_after(&pre, ":alpha="),
                value_after(&pre, "hqdn3d="),
                value_after(&master, "cas=strength="),
                value_after(&master, "c0s="),
            ]
        });

        for pair in values.windows(2) {
            for (lower, higher) in pair[0].iter().zip(&pair[1]) {
                assert!(lower < higher, "{values:?}");
            }
        }
    }

    #[test]
    fn factor_de_la_ia() {
        assert_eq!(Preset::Balanced.ai_factor(Upscale::X2), 2);
        assert_eq!(Preset::Aggressive.ai_factor(Upscale::X2), 4);
        assert_eq!(Preset::Nuclear.ai_factor(Upscale::X2), 4);
        for preset in Preset::ALL {
            assert_eq!(preset.ai_factor(Upscale::X4), 4, "{preset}");
        }
    }

    #[test]
    fn tamano_de_salida() {
        let size = |w, h, up| output_size(w, h, up).expect("tamaño válido");

        assert_eq!(size(720, 480, Upscale::X2), (1440, 960));
        assert_eq!(size(321, 241, Upscale::X2), (642, 482));
        assert_eq!(size(321, 241, Upscale::X4), (1284, 964));
        assert!(output_size(0, 480, Upscale::X2).is_err());
        assert!(output_size(720, 0, Upscale::X2).is_err());
        assert!(output_size(u32::MAX, 480, Upscale::X2).is_err());
        assert!(output_size(720, u32::MAX / 2, Upscale::X4).is_err());
    }

    #[test]
    fn frecuencia_de_fotogramas() {
        let fraction: FrameRate = "30000/1001".parse().expect("fracción");
        assert_eq!((fraction.num(), fraction.den()), (30000, 1001));
        let integer: FrameRate = "25".parse().expect("entero");
        assert_eq!((integer.num(), integer.den()), (25, 1));

        assert!(FrameRate::new(0, 1).is_err());
        assert!(FrameRate::new(1, 0).is_err());
        for invalid in [
            "", "abc", "0", "25/0", "0/1", "-25", "29.97", "30/", "/1", "1/2/3",
        ] {
            assert!(invalid.parse::<FrameRate>().is_err(), "{invalid}");
        }
        assert_eq!(
            fraction.to_string().parse::<FrameRate>().ok(),
            Some(fraction)
        );
        assert_eq!(integer.to_string().parse::<FrameRate>().ok(), Some(integer));
    }

    #[test]
    fn preset_desde_texto() {
        assert_eq!(Preset::default(), Preset::Aggressive);
        for preset in Preset::ALL {
            assert_eq!(preset.to_string().parse::<Preset>().ok(), Some(preset));
            assert_eq!(
                preset.name().to_uppercase().parse::<Preset>().ok(),
                Some(preset)
            );
        }

        let error = "extremo"
            .parse::<Preset>()
            .expect_err("debe fallar")
            .to_string();
        assert!(error.contains("balanced, aggressive, nuclear"), "{error}");
    }

    #[test]
    #[ignore = "requiere ffmpeg en el PATH"]
    fn ffmpeg_acepta_las_cadenas() {
        let toolbox = crate::tools::Toolbox::detect().expect("ffmpeg disponible");
        let fps = FrameRate::new(30, 1).expect("fps válido");

        for preset in Preset::ALL {
            let chain = format!(
                "{},{}",
                pre_clean_chain(preset, fps, 0),
                master_chain(preset, 640, 480)
            );
            let output = std::process::Command::new(&toolbox.ffmpeg)
                .args(["-v", "error", "-nostdin", "-f", "lavfi"])
                .args(["-i", "testsrc2=s=320x240:r=30", "-frames:v", "15"])
                .args(["-vf", &chain, "-f", "null", "-"])
                .output()
                .expect("ejecutar ffmpeg");

            assert!(
                output.status.success(),
                "{preset}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
        }
    }
}
