//! Prueba de extremo a extremo: degrada un vídeo sintético, lo restaura con el
//! binario real y mide el resultado.

use std::fs;
use std::path::Path;
use std::process::{Command, Output, Stdio};

use vidrestore::tools::Toolbox;

/// Duración del vídeo de prueba, en segundos.
const SECONDS: f64 = 8.0;

/// Fotogramas del vídeo de prueba: 8 s a 25 fps.
const FRAMES: &str = "200";

/// Mejora mínima de SSIM de luma respecto al vídeo degradado.
const MIN_SSIM_GAIN: f64 = 0.05;

/// Ejecuta `program` en `dir`, exige que termine bien y devuelve su salida.
fn run_ok(program: &Path, dir: &Path, args: &[&str]) -> Output {
    let output = Command::new(program)
        .current_dir(dir)
        .stdin(Stdio::null())
        .args(args)
        .output()
        .unwrap_or_else(|error| panic!("no se pudo ejecutar {}: {error}", program.display()));

    assert!(
        output.status.success(),
        "{} {args:?}: {}",
        program.display(),
        String::from_utf8_lossy(&output.stderr)
    );
    output
}

/// Genera `referencia.mkv`, sin pérdidas, y `degradado.mpg`.
fn generate(toolbox: &Toolbox, dir: &Path) {
    // Con -v fatal: el muxer mpg avisa mucho.
    run_ok(
        &toolbox.ffmpeg,
        dir,
        &[
            "-v",
            "fatal",
            "-nostdin",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=s=320x240:r=25:d=8",
            "-pix_fmt",
            "yuv420p",
            "-c:v",
            "ffv1",
            "referencia.mkv",
        ],
    );
    run_ok(
        &toolbox.ffmpeg,
        dir,
        &[
            "-v",
            "fatal",
            "-nostdin",
            "-i",
            "referencia.mkv",
            "-f",
            "lavfi",
            "-i",
            "aevalsrc='0.05*sin(2*PI*220*t)+0.01*(random(0)*2-1)':s=44100:d=8",
            "-map",
            "0:v",
            "-map",
            "1:a",
            "-vf",
            "noise=alls=30:allf=t",
            "-c:v",
            "mpeg2video",
            "-b:v",
            "300k",
            "-maxrate",
            "300k",
            "-bufsize",
            "600k",
            "-g",
            "15",
            "-c:a",
            "mp2",
            "degradado.mpg",
        ],
    );
}

/// Restaura `degradado.mpg` en `name` y devuelve la salida de error.
fn restore(dir: &Path, name: &str) -> String {
    let input = dir.join("degradado.mpg");
    let output = dir.join(name);
    // Sin cambiar de carpeta: el programa también busca ffmpeg en ./bin.
    let result = Command::new(env!("CARGO_BIN_EXE_vidrestore-rs"))
        .stdin(Stdio::null())
        .arg(&input)
        .args(["--preset", "nuclear", "--no-ai", "--chunk-seconds", "5"])
        .arg("-o")
        .arg(&output)
        .output()
        .expect("ejecutar vidrestore-rs");
    let stderr = String::from_utf8_lossy(&result.stderr).into_owned();

    assert_eq!(result.status.code(), Some(0), "{stderr}");
    let stdout = String::from_utf8_lossy(&result.stdout);
    assert_eq!(
        Path::new(stdout.trim()),
        output,
        "stdout: {stdout}\nstderr: {stderr}"
    );
    stderr
}

/// Campos `clave=valor` que da `ffprobe` para el flujo `stream`.
fn probe(toolbox: &Toolbox, dir: &Path, file: &str, stream: &str, entries: &str) -> String {
    let output = run_ok(
        &toolbox.ffprobe,
        dir,
        &[
            "-v",
            "error",
            "-select_streams",
            stream,
            "-count_packets",
            "-show_entries",
            entries,
            "-of",
            "default=noprint_wrappers=1",
            file,
        ],
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}

/// Valor de `key` en la salida de [`probe`].
fn field<'a>(text: &'a str, key: &str) -> &'a str {
    text.lines()
        .find_map(|line| line.trim().strip_prefix(key)?.strip_prefix('='))
        .unwrap_or_else(|| panic!("falta {key} en: {text}"))
}

/// SSIM de luma de `file`, reducido a 320x240, respecto a la referencia.
fn ssim(toolbox: &Toolbox, dir: &Path, file: &str) -> f64 {
    let graph = "[0:v]scale=320:240:flags=area,settb=AVTB,setpts=PTS-STARTPTS[a];\
                 [1:v]settb=AVTB,setpts=PTS-STARTPTS[b];[a][b]ssim";
    let output = run_ok(
        &toolbox.ffmpeg,
        dir,
        &[
            "-hide_banner",
            "-nostdin",
            "-i",
            file,
            "-i",
            "referencia.mkv",
            "-lavfi",
            graph,
            "-an",
            "-f",
            "null",
            "-",
        ],
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    stderr
        .split_once("SSIM Y:")
        .and_then(|(_, rest)| rest.split_whitespace().next()?.parse().ok())
        .unwrap_or_else(|| panic!("ffmpeg no informó del SSIM: {stderr}"))
}

/// Sonoridad integrada de `file`, en LUFS.
fn loudness(toolbox: &Toolbox, dir: &Path, file: &str) -> f64 {
    let output = run_ok(
        &toolbox.ffmpeg,
        dir,
        &[
            "-hide_banner",
            "-nostdin",
            "-i",
            file,
            "-vn",
            "-af",
            "ebur128",
            "-f",
            "null",
            "-",
        ],
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    // La última línea «I:» es la del resumen.
    stderr
        .lines()
        .rev()
        .find_map(|line| {
            line.trim()
                .strip_prefix("I:")?
                .split_whitespace()
                .next()?
                .parse()
                .ok()
        })
        .unwrap_or_else(|| panic!("ffmpeg no informó de la sonoridad: {stderr}"))
}

#[test]
#[ignore = "requiere ffmpeg en el PATH"]
fn restaura_un_video_degradado() {
    let toolbox = Toolbox::detect().expect("ffmpeg disponible");
    let tmp = tempfile::tempdir().expect("directorio temporal");
    let dir = tmp.path();
    generate(&toolbox, dir);
    let original = fs::read(dir.join("degradado.mpg")).expect("leer la entrada");

    let log = restore(dir, "primera.mp4");
    restore(dir, "segunda.mp4");

    assert!(
        fs::read(dir.join("degradado.mpg")).expect("leer la entrada") == original,
        "la entrada ha cambiado"
    );

    let video = probe(
        &toolbox,
        dir,
        "primera.mp4",
        "v:0",
        "stream=width,height,nb_read_packets",
    );
    assert_eq!(field(&video, "width"), "640", "{log}");
    assert_eq!(field(&video, "height"), "480", "{log}");
    assert_eq!(field(&video, "nb_read_packets"), FRAMES, "{log}");

    let audio = probe(
        &toolbox,
        dir,
        "primera.mp4",
        "a:0",
        "stream=codec_name,duration",
    );
    assert_eq!(field(&audio, "codec_name"), "aac", "{log}");
    let duration: f64 = field(&audio, "duration")
        .parse()
        .expect("duración numérica");
    assert!(
        (duration - SECONDS).abs() <= 0.5,
        "el audio dura {duration} s\n{log}"
    );

    let leftovers: Vec<_> = fs::read_dir(dir)
        .expect("leer la carpeta")
        .map(|entry| entry.expect("entrada").file_name())
        .filter(|name| name.to_string_lossy().starts_with(".vidrestore-"))
        .collect();
    assert!(leftovers.is_empty(), "temporales sin borrar: {leftovers:?}");

    let before = ssim(&toolbox, dir, "degradado.mpg");
    let after = ssim(&toolbox, dir, "primera.mp4");
    assert!(
        after >= before + MIN_SSIM_GAIN,
        "SSIM degradado {before}, restaurado {after}\n{log}"
    );

    let integrated = loudness(&toolbox, dir, "primera.mp4");
    assert!(
        (-18.0..=-14.0).contains(&integrated),
        "sonoridad de {integrated} LUFS\n{log}"
    );

    // Los encoders por hardware no garantizan archivos idénticos.
    if log.contains("libx264") {
        let first = fs::read(dir.join("primera.mp4")).expect("leer la primera salida");
        let second = fs::read(dir.join("segunda.mp4")).expect("leer la segunda salida");
        assert!(first == second, "las dos salidas difieren\n{log}");
    } else {
        let again = probe(
            &toolbox,
            dir,
            "segunda.mp4",
            "v:0",
            "stream=nb_read_packets",
        );
        assert_eq!(field(&again, "nb_read_packets"), FRAMES, "{log}");
    }
}
