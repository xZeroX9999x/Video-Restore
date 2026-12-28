//! Línea de órdenes: argumentos, progreso por consola y cancelación.

use std::io::{self, IsTerminal, Write};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use clap::{ArgAction, CommandFactory, Parser};

use crate::encoder::Codec;
use crate::filters::{Preset, Upscale};
use crate::pipeline::{self, Event, Options, Progress, SavedJob};
use crate::tools::{self, Toolbox};

/// Código de salida tras una cancelación.
const EXIT_CANCELLED: u8 = 130;

/// Pide cancelar; lo activa Ctrl+C.
static CANCEL: AtomicBool = AtomicBool::new(false);

/// Argumentos del programa.
#[derive(Debug, Parser)]
#[command(
    name = "vidrestore-rs",
    version,
    about = "Restaurador de videos de baja calidad.",
    disable_help_flag = true,
    disable_version_flag = true,
    help_template = "{about}\n\nUso: {usage}\n\nArgumentos:\n{positionals}\n\nOpciones:\n{options}"
)]
pub struct Cli {
    /// Videos que restaurar
    #[arg(value_name = "ENTRADA", required = true)]
    inputs: Vec<PathBuf>,

    /// Archivo de salida .mp4 o .mkv (solo con una entrada)
    #[arg(short, long, value_name = "SALIDA")]
    output: Option<PathBuf>,

    /// Intensidad: balanced, aggressive o nuclear
    #[arg(short, long, default_value_t = Preset::Aggressive)]
    preset: Preset,

    /// Escala de salida: 2 o 4
    #[arg(long, value_name = "N", default_value = "2", value_parser = parse_scale)]
    scale: Upscale,

    /// Duplica los fotogramas por segundo con RIFE
    #[arg(long)]
    fps2x: bool,

    /// Códec de salida: h264 o hevc
    #[arg(long, default_value = "h264", value_parser = parse_codec)]
    codec: Codec,

    /// Duración de los segmentos, de 5 a 600 segundos
    #[arg(
        long,
        value_name = "N",
        default_value_t = 30,
        value_parser = clap::value_parser!(u32).range(5..=600)
    )]
    chunk_seconds: u32,

    /// Carpeta de temporales (por defecto, la de la salida)
    #[arg(long, value_name = "DIR")]
    work_dir: Option<PathBuf>,

    /// No usa los motores de IA
    #[arg(long)]
    no_ai: bool,

    /// Descarta el trabajo guardado y empieza de cero
    #[arg(long)]
    restart: bool,

    /// Codifica con la CPU, sin aceleración por hardware
    #[arg(long)]
    no_hw: bool,

    /// Muestra esta ayuda
    #[arg(short = 'h', long = "help", action = ArgAction::Help)]
    _help: Option<bool>,

    /// Muestra la versión
    #[arg(short = 'V', long = "version", action = ArgAction::Version)]
    _version: Option<bool>,
}

fn parse_scale(value: &str) -> Result<Upscale, String> {
    match value {
        "2" => Ok(Upscale::X2),
        "4" => Ok(Upscale::X4),
        _ => Err("la escala debe ser 2 o 4".to_string()),
    }
}

fn parse_codec(value: &str) -> Result<Codec, String> {
    match value.to_ascii_lowercase().as_str() {
        "h264" => Ok(Codec::H264),
        "hevc" => Ok(Codec::Hevc),
        _ => Err("el códec debe ser h264 o hevc".to_string()),
    }
}

impl Cli {
    /// Opciones de cada entrada.
    fn jobs(&self) -> anyhow::Result<Vec<Options>> {
        if self.output.is_some() && self.inputs.len() > 1 {
            anyhow::bail!("-o solo se puede usar con una entrada");
        }
        Ok(self
            .inputs
            .iter()
            .map(|input| Options {
                output: self.output.clone(),
                preset: self.preset,
                upscale: self.scale,
                double_fps: self.fps2x,
                codec: self.codec,
                chunk_seconds: self.chunk_seconds,
                work_dir: self.work_dir.clone(),
                use_ai: !self.no_ai,
                restart: self.restart,
                hardware: !self.no_hw,
                ..Options::new(input)
            })
            .collect())
    }
}

/// Ejecuta el programa con los argumentos del proceso.
///
/// # Errores
///
/// Falla si los argumentos son incoherentes o faltan `ffmpeg` o `ffprobe`. El
/// fallo de una entrada se informa y se refleja en el código de salida.
pub fn run() -> anyhow::Result<ExitCode> {
    tools::ensure_temp_dir();
    if std::env::args_os().len() <= 1 {
        Cli::command().print_help()?;
        return Ok(ExitCode::SUCCESS);
    }

    let jobs = Cli::parse().jobs()?;
    let toolbox = Toolbox::detect()?;
    handle_interrupt();

    let mut console = Console::new(io::stderr().is_terminal());
    let (mut done, mut failed) = (0, 0);
    for options in &jobs {
        if jobs.len() > 1 {
            eprintln!("== {}", options.input.display());
        }
        let result = pipeline::run(&toolbox, options, &CANCEL, &mut |event| console.show(event));
        console.finish_line();
        match result {
            Ok(output) => {
                done += 1;
                println!("{}", output.display());
            }
            Err(error) if pipeline::is_cancelled(&error) => {
                eprintln!("operación cancelada");
                report_saved(options);
                return Ok(ExitCode::from(EXIT_CANCELLED));
            }
            Err(error) => {
                failed += 1;
                eprintln!("error: {error:#}");
                report_saved(options);
            }
        }
    }

    if jobs.len() > 1 {
        eprintln!("restaurados: {done}; con error: {failed}");
    }
    Ok(if failed == 0 {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}

/// Avisa de que quedó trabajo guardado, si lo hay.
fn report_saved(options: &Options) {
    if let Some(job) = pipeline::saved_job(options) {
        eprintln!("{}", saved_message(job, options.restart));
    }
}

fn saved_message(job: SavedJob, restart: bool) -> String {
    // Repetir con --restart descartaría lo guardado.
    let order = if restart {
        "la orden sin --restart"
    } else {
        "la misma orden"
    };
    format!(
        "trabajo guardado: {} de {} segmentos. Repite {order} para continuar",
        job.done, job.chunks
    )
}

/// Aviso de que se continúa un trabajo anterior.
pub(crate) fn resumed_message(done: usize, chunks: usize) -> String {
    format!("reanudando: {done} de {chunks} segmentos ya terminados")
}

/// Hace que el primer Ctrl+C active [`CANCEL`], para terminar ordenadamente. El
/// segundo termina el programa de inmediato.
#[cfg(any(unix, windows))]
fn handle_interrupt() {
    use std::ffi::c_int;

    const SIGINT: c_int = 2;
    const SIG_DFL: usize = 0;

    // De la biblioteca de C, presente en Linux, Android y Windows.
    unsafe extern "C" {
        fn signal(signum: c_int, handler: usize) -> usize;
    }

    extern "C" fn interrupt(_: c_int) {
        CANCEL.store(true, Ordering::Relaxed);
        // SAFETY: `signal` se puede llamar desde un manejador de señales.
        unsafe {
            signal(SIGINT, SIG_DFL);
        }
    }

    let handler = interrupt as extern "C" fn(c_int);
    // SAFETY: el manejador tiene la firma que espera C y solo usa operaciones
    // seguras dentro de una señal.
    unsafe {
        signal(SIGINT, handler as *const () as usize);
    }
}

#[cfg(not(any(unix, windows)))]
fn handle_interrupt() {}

/// Escribe los eventos en la salida de error.
struct Console {
    terminal: bool,
    /// Longitud de la línea de progreso sin terminar.
    pending: usize,
    /// Segmento, fase (fuera de ellos) y tramo de 5 % de la última línea.
    last: Option<(usize, Option<pipeline::Phase>, u32)>,
}

impl Console {
    fn new(terminal: bool) -> Self {
        Self {
            terminal,
            pending: 0,
            last: None,
        }
    }

    fn show(&mut self, event: Event) {
        match event {
            Event::Started {
                input_size,
                output_size,
                fps,
                chunks,
                encoder,
                sr_model,
                interpolation,
            } => {
                self.clear_line();
                eprintln!(
                    "{}x{} -> {}x{} a {fps} fps · {chunks} segmentos · {} · SR: {} · interpolación: {}",
                    input_size.0,
                    input_size.1,
                    output_size.0,
                    output_size.1,
                    encoder.ffmpeg_name(),
                    sr_model.map_or("lanczos", |model| model.name()),
                    if interpolation { "sí" } else { "no" },
                );
            }
            Event::Resumed { done, chunks } => {
                self.clear_line();
                eprintln!("{}", resumed_message(done, chunks));
            }
            Event::Warning(message) => {
                self.clear_line();
                eprintln!("aviso: {message}");
            }
            Event::Progress(progress) => self.progress(&progress),
        }
    }

    fn progress(&mut self, progress: &Progress) {
        let line = format_line(progress);
        if self.terminal {
            let length = line.chars().count();
            let padding = self.pending.saturating_sub(length);
            // Un fallo al pintar el progreso no debe detener la restauración.
            let _ = write!(io::stderr(), "\r{line}{:padding$}", "");
            self.pending = length;
        } else if self.is_new_step(progress) {
            eprintln!("{line}");
        }
    }

    /// Indica si toca escribir una línea cuando no hay terminal.
    fn is_new_step(&mut self, progress: &Progress) -> bool {
        let step = (
            progress.chunk,
            (progress.chunk == 0).then_some(progress.phase),
            (progress.total_fraction * 20.0) as u32,
        );
        let new = self.last != Some(step);
        self.last = Some(step);
        new
    }

    /// Borra la línea de progreso para escribir otra cosa.
    fn clear_line(&mut self) {
        if self.pending > 0 {
            let _ = write!(io::stderr(), "\r{:1$}\r", "", self.pending);
            self.pending = 0;
        }
    }

    /// Cierra la línea de progreso al acabar una entrada.
    fn finish_line(&mut self) {
        if self.pending > 0 {
            eprintln!();
            self.pending = 0;
        }
        self.last = None;
    }
}

fn format_line(progress: &Progress) -> String {
    let percent = progress.total_fraction * 100.0;
    let segment = if progress.chunk == 0 {
        String::new()
    } else {
        format!(
            "segmento {}/{} ({:.0}%) · ",
            progress.chunk,
            progress.chunks,
            progress.chunk_fraction * 100.0
        )
    };
    format!(
        "[{percent:5.1}%] {segment}{} · ETA {}",
        progress.phase.name(),
        format_eta(progress.eta)
    )
}

/// Duración como `hh:mm:ss`, o `--:--:--` si no se conoce.
pub(crate) fn format_eta(eta: Option<Duration>) -> String {
    eta.map_or_else(
        || "--:--:--".to_string(),
        |eta| {
            let seconds = eta.as_secs();
            format!(
                "{:02}:{:02}:{:02}",
                seconds / 3600,
                seconds / 60 % 60,
                seconds % 60
            )
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pipeline::Phase;

    fn parse(args: &[&str]) -> Result<Cli, clap::Error> {
        Cli::try_parse_from(std::iter::once(&"vidrestore-rs").chain(args))
    }

    #[test]
    fn la_definicion_es_coherente() {
        Cli::command().debug_assert();
    }

    #[test]
    fn valores_por_defecto() {
        let jobs = parse(&["a.avi"])
            .expect("válido")
            .jobs()
            .expect("coherente");

        assert_eq!(jobs, [Options::new("a.avi")]);
    }

    #[test]
    fn todas_las_opciones() {
        let args = [
            "a.avi",
            "-o",
            "b.mkv",
            "-p",
            "nuclear",
            "--scale",
            "4",
            "--fps2x",
            "--codec",
            "hevc",
            "--chunk-seconds",
            "10",
            "--work-dir",
            "tmp",
            "--no-ai",
            "--restart",
        ];

        let jobs = parse(&args).expect("válido").jobs().expect("coherente");

        assert_eq!(
            jobs,
            [Options {
                output: Some("b.mkv".into()),
                preset: Preset::Nuclear,
                upscale: Upscale::X4,
                double_fps: true,
                codec: Codec::Hevc,
                chunk_seconds: 10,
                work_dir: Some("tmp".into()),
                use_ai: false,
                restart: true,
                ..Options::new("a.avi")
            }]
        );
    }

    #[test]
    fn no_hw_desactiva_el_hardware() {
        let jobs = parse(&["a.avi", "--no-hw"])
            .expect("válido")
            .jobs()
            .expect("coherente");

        assert_eq!(
            jobs,
            [Options {
                hardware: false,
                ..Options::new("a.avi")
            }]
        );
    }

    #[test]
    fn mensajes_de_reanudacion() {
        let job = SavedJob {
            done: 34,
            chunks: 240,
        };

        assert_eq!(
            resumed_message(34, 240),
            "reanudando: 34 de 240 segmentos ya terminados"
        );
        assert_eq!(
            saved_message(job, false),
            "trabajo guardado: 34 de 240 segmentos. Repite la misma orden para continuar"
        );
        assert!(saved_message(job, true).contains("sin --restart"));
    }

    #[test]
    fn rechaza_argumentos_invalidos() {
        for args in [
            &["--no-ai"][..],
            &["a", "--scale", "3"],
            &["a", "--codec", "av1"],
            &["a", "--preset", "extremo"],
            &["a", "--chunk-seconds", "4"],
            &["a", "--chunk-seconds", "601"],
        ] {
            assert!(parse(args).is_err(), "{args:?}");
        }
        let several = parse(&["a", "b", "-o", "c.mp4"]).expect("sintaxis válida");
        assert!(several.jobs().is_err());
    }

    fn progress() -> Progress {
        Progress {
            phase: Phase::Upscale,
            chunk: 5,
            chunks: 240,
            chunk_fraction: 0.63,
            total_fraction: 0.423,
            elapsed: Duration::from_secs(10),
            eta: Some(Duration::from_secs(3 * 3600 + 12 * 60 + 45)),
        }
    }

    #[test]
    fn formato_de_la_linea() {
        assert_eq!(
            format_line(&progress()),
            "[ 42.3%] segmento 5/240 (63%) · super-resolución · ETA 03:12:45"
        );
        let audio = Progress {
            phase: Phase::Audio,
            chunk: 0,
            total_fraction: 0.0,
            eta: None,
            ..progress()
        };
        assert_eq!(format_line(&audio), "[  0.0%] audio · ETA --:--:--");
    }

    #[test]
    fn sin_terminal_solo_escribe_al_cambiar_de_paso() {
        let mut console = Console::new(false);
        let mut at = |chunk, total_fraction| {
            console.is_new_step(&Progress {
                chunk,
                total_fraction,
                ..progress()
            })
        };

        assert!(at(1, 0.01));
        assert!(!at(1, 0.04));
        assert!(at(1, 0.06));
        assert!(at(2, 0.06));
    }
}
