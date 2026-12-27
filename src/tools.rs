//! Detección y ejecución de los binarios externos que usa la restauración.
//!
//! Cada herramienta se busca, en este orden, en la carpeta `bin/` situada junto
//! al ejecutable, en `./bin` del directorio actual y en el `PATH`.

use std::collections::{BTreeMap, HashMap};
use std::env;
use std::error::Error;
use std::fmt;
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{self, Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::Context;

/// Intervalo entre consultas a un proceso vigilado.
const MONITOR_POLL: Duration = Duration::from_millis(100);

/// Intervalo entre consultas del avance de un proceso vigilado.
const PROGRESS_INTERVAL: Duration = Duration::from_secs(1);

/// Bytes finales de `stderr` que se incluyen en los errores.
const STDERR_TAIL: u64 = 8192;

/// Bytes finales del archivo de `-progress` que se leen en cada consulta.
const PROGRESS_TAIL: u64 = 4096;

/// Binario externo que puede usar el programa.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Tool {
    /// Filtrado y codificación.
    Ffmpeg,
    /// Análisis de los archivos de entrada.
    Ffprobe,
    /// Super-resolución por IA (opcional).
    RealEsrgan,
    /// Interpolación de fotogramas por IA (opcional).
    Rife,
}

impl Tool {
    /// Todas las herramientas conocidas.
    pub const ALL: [Tool; 4] = [Tool::Ffmpeg, Tool::Ffprobe, Tool::RealEsrgan, Tool::Rife];

    /// Nombre de la herramienta, sin extensión.
    pub fn name(self) -> &'static str {
        match self {
            Tool::Ffmpeg => "ffmpeg",
            Tool::Ffprobe => "ffprobe",
            Tool::RealEsrgan => "realesrgan-ncnn-vulkan",
            Tool::Rife => "rife-ncnn-vulkan",
        }
    }

    /// Nombre del archivo ejecutable en la plataforma actual.
    pub fn file_name(self) -> String {
        format!("{}{}", self.name(), env::consts::EXE_SUFFIX)
    }

    /// Indica si el programa no puede funcionar sin la herramienta.
    ///
    /// Las de IA son opcionales: sin super-resolución se recurre a `lanczos`.
    pub fn is_required(self) -> bool {
        matches!(self, Tool::Ffmpeg | Tool::Ffprobe)
    }
}

/// Rutas absolutas de los binarios localizados.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Toolbox {
    /// Ruta de `ffmpeg`.
    pub ffmpeg: PathBuf,
    /// Ruta de `ffprobe`.
    pub ffprobe: PathBuf,
    /// Ruta de `realesrgan-ncnn-vulkan`, si está disponible.
    pub realesrgan: Option<PathBuf>,
    /// Ruta de `rife-ncnn-vulkan`, si está disponible.
    pub rife: Option<PathBuf>,
}

impl Toolbox {
    /// Localiza los binarios en `bin/` y en el `PATH`.
    ///
    /// # Errores
    ///
    /// Falla si no se encuentra alguna herramienta obligatoria; el mensaje
    /// nombra todas las que faltan y los lugares donde se buscó.
    pub fn detect() -> anyhow::Result<Self> {
        // Junto al ejecutable va primero: al arrastrar archivos sobre el
        // portable, el directorio actual puede ser cualquier otro.
        let mut bin_dirs = Vec::new();
        if let Ok(exe) = env::current_exe()
            && let Some(dir) = exe.parent()
        {
            bin_dirs.push(dir.join("bin"));
        }
        bin_dirs.push(PathBuf::from("bin"));

        let path_dirs: Vec<PathBuf> = env::var_os("PATH")
            .map(|value| env::split_paths(&value).collect())
            .unwrap_or_default();

        Self::detect_in(&bin_dirs, &path_dirs)
    }

    /// Igual que [`Toolbox::detect`], pero con los directorios dados.
    fn detect_in(bin_dirs: &[PathBuf], path_dirs: &[PathBuf]) -> anyhow::Result<Self> {
        let find = |tool| find_tool(tool, bin_dirs, path_dirs);

        match (find(Tool::Ffmpeg), find(Tool::Ffprobe)) {
            (Some(ffmpeg), Some(ffprobe)) => Ok(Self {
                ffmpeg,
                ffprobe,
                realesrgan: find(Tool::RealEsrgan),
                rife: find(Tool::Rife),
            }),
            _ => {
                let missing: Vec<&str> = Tool::ALL
                    .into_iter()
                    .filter(|&tool| tool.is_required() && find(tool).is_none())
                    .map(Tool::name)
                    .collect();
                let searched: Vec<String> = bin_dirs
                    .iter()
                    .map(|dir| {
                        path::absolute(dir)
                            .unwrap_or_else(|_| dir.clone())
                            .display()
                            .to_string()
                    })
                    .collect();
                anyhow::bail!(
                    "faltan binarios obligatorios: {}. Se buscó en las carpetas bin/ ({}) y en el PATH",
                    missing.join(", "),
                    searched.join(", ")
                )
            }
        }
    }
}

/// Si el directorio temporal del sistema no sirve (en Android sin `TMPDIR` es
/// `/data/local/tmp`, inaccesible), usa para `tempfile` la carpeta `$HOME` o la
/// del ejecutable.
///
/// Si ninguna vale no hace nada: el error posterior ya lo explica.
pub(crate) fn ensure_temp_dir() {
    let home = env::var_os("HOME").map(PathBuf::from);
    let exe_dir = env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(Path::to_path_buf));
    let candidates = home.into_iter().chain(exe_dir);

    if let Some(dir) = fallback_temp_dir(&env::temp_dir(), candidates, is_usable_temp_dir) {
        // Solo falla si ya se había fijado otro, que entonces se conserva.
        let _ = tempfile::env::override_temp_dir(&dir);
    }
}

/// Primera candidata utilizable, o `None` si `current` ya sirve o ninguna vale.
fn fallback_temp_dir(
    current: &Path,
    candidates: impl IntoIterator<Item = PathBuf>,
    usable: impl Fn(&Path) -> bool,
) -> Option<PathBuf> {
    if usable(current) {
        return None;
    }
    candidates.into_iter().find(|dir| usable(dir))
}

/// Indica si en `dir` se puede crear un archivo temporal.
fn is_usable_temp_dir(dir: &Path) -> bool {
    dir.is_dir() && tempfile::tempfile_in(dir).is_ok()
}

/// Prepara una invocación de `program` sin entrada estándar ni consola.
pub(crate) fn command(program: &Path) -> Command {
    let mut command = Command::new(program);
    command.stdin(Stdio::null());

    // Evita que la interfaz gráfica abra una consola por cada proceso.
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;

        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }

    command
}

/// Error que indica que el usuario canceló la operación.
///
/// Se reconoce con `error.downcast_ref::<Cancelled>()`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cancelled;

impl fmt::Display for Cancelled {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("operación cancelada")
    }
}

impl Error for Cancelled {}

/// Proceso hijo que se cierra y se recoge al soltarlo, también ante un pánico.
struct ChildGuard(Child);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        // Si el proceso ya se recogió, `kill` no envía ninguna señal.
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Ejecuta `command` vigilando que avance y que no se cancele.
///
/// `progress` devuelve una medida del trabajo hecho; se consulta cada segundo y
/// una última vez si el proceso termina bien. La salida estándar se descarta y
/// se devuelven las últimas líneas de `stderr`.
///
/// # Errores
///
/// Falla si el proceso no arranca o termina con error, si la medida no cambia
/// durante `stall` o, con [`Cancelled`], si `cancel` pasa a `true`. En los dos
/// últimos casos el proceso se mata.
pub(crate) fn run_monitored(
    mut command: Command,
    cancel: &AtomicBool,
    stall: Duration,
    progress: &mut dyn FnMut() -> u64,
) -> anyhow::Result<String> {
    if cancel.load(Ordering::Relaxed) {
        return Err(Cancelled.into());
    }

    let program = Path::new(command.get_program())
        .file_name()
        .unwrap_or(command.get_program())
        .to_string_lossy()
        .into_owned();
    // Un archivo y no una tubería: sin nadie que la vacíe, el proceso se
    // bloquearía al llenarla.
    let mut stderr = tempfile::tempfile().context("no se pudo crear un archivo temporal")?;
    let child_stderr = stderr
        .try_clone()
        .context("no se pudo duplicar el archivo temporal")?;
    command.stdout(Stdio::null()).stderr(child_stderr);

    let child = command
        .spawn()
        .with_context(|| format!("no se pudo ejecutar {program}"))?;
    let mut child = ChildGuard(child);

    let mut value = progress();
    let mut changed = Instant::now();
    let mut polled = changed;
    let status = loop {
        if let Some(status) = child
            .0
            .try_wait()
            .with_context(|| format!("no se pudo consultar el estado de {program}"))?
        {
            break status;
        }
        if cancel.load(Ordering::Relaxed) {
            return Err(Cancelled.into());
        }

        let stalled = changed.elapsed() >= stall;
        if stalled || polled.elapsed() >= PROGRESS_INTERVAL {
            let current = progress();
            polled = Instant::now();
            if current != value {
                value = current;
                changed = polled;
            } else if stalled {
                drop(child);
                anyhow::bail!(
                    "{program} se detuvo: sin avance durante {} s\n{}",
                    stall.as_secs_f64(),
                    stderr_tail(&mut stderr)
                );
            }
        }
        thread::sleep(MONITOR_POLL);
    };

    if !status.success() {
        let code = status.code().map_or_else(
            || status.to_string(),
            |code| format!("código de salida {code}"),
        );
        anyhow::bail!(
            "{program} terminó con error ({code})\n{}",
            stderr_tail(&mut stderr)
        );
    }

    progress();
    Ok(stderr_tail(&mut stderr))
}

/// Ejecuta con [`run_monitored`] un `ffmpeg` que escribe su avance en
/// `progress_file` (opción `-progress`, que debe incluir ya `command`).
///
/// El avance es el último valor de `key`, que se pasa a `report`. Devuelve el
/// valor final y las últimas líneas de `stderr`.
///
/// # Errores
///
/// Los mismos que [`run_monitored`].
pub(crate) fn run_with_progress(
    command: Command,
    progress_file: &Path,
    key: &str,
    cancel: &AtomicBool,
    stall: Duration,
    report: &mut dyn FnMut(u64),
) -> anyhow::Result<(u64, String)> {
    // Un archivo de una ejecución anterior daría un avance falso al empezar.
    // Que no exista es lo normal.
    let _ = fs::remove_file(progress_file);

    let stderr = run_monitored(command, cancel, stall, &mut || {
        let value = progress_value(progress_file, key);
        report(value);
        value
    })?;

    Ok((progress_value(progress_file, key), stderr))
}

/// Último valor de `key` en un archivo de `-progress`; cero si aún no lo hay.
fn progress_value(path: &Path, key: &str) -> u64 {
    File::open(path).map_or(0, |mut file| {
        let bytes = read_tail(&mut file, PROGRESS_TAIL);
        parse_progress(&String::from_utf8_lossy(&bytes), key).unwrap_or(0)
    })
}

/// Último valor numérico de `key` entre las líneas completas de `text`.
fn parse_progress(text: &str, key: &str) -> Option<u64> {
    // La última línea puede estar a medio escribir.
    text[..text.rfind('\n')?].lines().rev().find_map(|line| {
        line.trim()
            .strip_prefix(key)?
            .strip_prefix('=')?
            .parse()
            .ok()
    })
}

/// Últimos `length` bytes de `file`, o lo que se pueda leer.
fn read_tail(file: &mut File, length: u64) -> Vec<u8> {
    let mut bytes = Vec::new();
    if let Ok(size) = file.seek(SeekFrom::End(0))
        && file
            .seek(SeekFrom::Start(size.saturating_sub(length)))
            .is_ok()
    {
        let _ = file.read_to_end(&mut bytes);
    }
    bytes
}

/// Últimas líneas escritas en `file`.
///
/// Si no se puede leer devuelve lo que haya: solo completa un mensaje de error.
fn stderr_tail(file: &mut File) -> String {
    let bytes = read_tail(file, STDERR_TAIL);

    // Los contadores de progreso se reescriben con '\r'.
    String::from_utf8_lossy(&bytes)
        .split(['\n', '\r'])
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

/// Consulta con `ffprobe` las entradas `entries` de los flujos `stream`.
///
/// Las claves devueltas llevan el prefijo de su sección (`stream.width`,
/// `format.duration`). Los valores `N/A` se omiten.
///
/// # Errores
///
/// Falla si `ffprobe` no se puede ejecutar o si termina con error.
pub(crate) fn probe_entries(
    ffprobe: &Path,
    input: &Path,
    stream: &str,
    entries: &str,
) -> anyhow::Result<HashMap<String, String>> {
    probe_entries_with(ffprobe, input, stream, entries, &[])
}

/// Igual que [`probe_entries`], con los argumentos adicionales `extra`.
///
/// # Errores
///
/// Los mismos que [`probe_entries`].
pub(crate) fn probe_entries_with(
    ffprobe: &Path,
    input: &Path,
    stream: &str,
    entries: &str,
    extra: &[&str],
) -> anyhow::Result<HashMap<String, String>> {
    probe_output(ffprobe, input, stream, entries, extra).map(|output| parse_sections(&output))
}

/// Consulta las entradas `entries` de cada flujo de `selector`; un mapa por
/// flujo, ordenados por índice. `entries` debe incluir `index`.
///
/// Las claves son las de [`probe_entries`] (`stream.TAG:language`).
///
/// # Errores
///
/// Los mismos que [`probe_entries`].
pub(crate) fn probe_streams(
    ffprobe: &Path,
    input: &Path,
    selector: &str,
    entries: &str,
) -> anyhow::Result<Vec<HashMap<String, String>>> {
    probe_streams_with(ffprobe, input, selector, entries, &[])
}

/// [`probe_streams`] con los argumentos `extra` para leer la entrada.
///
/// # Errores
///
/// Los mismos que [`probe_entries`].
pub(crate) fn probe_streams_with(
    ffprobe: &Path,
    input: &Path,
    selector: &str,
    entries: &str,
    extra: &[&str],
) -> anyhow::Result<Vec<HashMap<String, String>>> {
    probe_output(ffprobe, input, selector, entries, extra).map(|output| parse_streams(&output))
}

/// Ejecuta `ffprobe` y devuelve su salida estándar.
fn probe_output(
    ffprobe: &Path,
    input: &Path,
    stream: &str,
    entries: &str,
    extra: &[&str],
) -> anyhow::Result<String> {
    let output = command(ffprobe)
        .args(["-v", "error", "-select_streams", stream])
        .args(extra)
        .args(["-show_entries", entries])
        .args(["-of", "default=noprint_wrappers=0"])
        .arg(input)
        .output()
        .with_context(|| {
            format!(
                "no se pudo ejecutar {} para analizar {}",
                ffprobe.display(),
                input.display()
            )
        })?;

    if !output.status.success() {
        anyhow::bail!(
            "{} no pudo analizar {} ({}): {}",
            ffprobe.display(),
            input.display(),
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }

    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Separa las secciones `[STREAM]` de `ffprobe`, una por índice de flujo.
///
/// Si un flujo se repite (en los TS) se conserva la primera aparición.
fn parse_streams(output: &str) -> Vec<HashMap<String, String>> {
    let mut open: Vec<&str> = Vec::new();
    let mut current = HashMap::new();
    let mut streams = BTreeMap::new();

    for line in output.lines().map(str::trim) {
        if let Some(tag) = line
            .strip_prefix('[')
            .and_then(|rest| rest.strip_suffix(']'))
        {
            if !tag.starts_with('/') {
                open.push(tag);
            } else if open.pop() == Some("STREAM") {
                let entries: HashMap<String, String> = std::mem::take(&mut current);
                if let Some(index) = entries
                    .get("stream.index")
                    .and_then(|value| value.parse::<u32>().ok())
                {
                    streams.entry(index).or_insert(entries);
                }
            }
            continue;
        }

        if open.last() == Some(&"STREAM")
            && let Some((key, value)) = line.split_once('=')
            && value != "N/A"
        {
            current.insert(format!("stream.{key}"), value.to_string());
        }
    }

    streams.into_values().collect()
}

/// Extrae las claves de las secciones `[STREAM]`, `[FORMAT]` y `[SIDE_DATA]`
/// (con prefijo `side_data`) de `ffprobe`.
///
/// Si una clave se repite (los TS listan el flujo dos veces) se conserva la
/// primera.
fn parse_sections(output: &str) -> HashMap<String, String> {
    // Pila de secciones abiertas: pueden anidarse (p. ej. en `[PROGRAM]`).
    let mut open: Vec<&str> = Vec::new();
    let mut entries = HashMap::new();

    for line in output.lines().map(str::trim) {
        if let Some(tag) = line
            .strip_prefix('[')
            .and_then(|rest| rest.strip_suffix(']'))
        {
            if tag.starts_with('/') {
                open.pop();
            } else {
                open.push(tag);
            }
            continue;
        }

        let prefix = match open.last() {
            Some(&"STREAM") => "stream",
            Some(&"FORMAT") => "format",
            Some(&"SIDE_DATA") => "side_data",
            _ => continue,
        };
        if let Some((key, value)) = line.split_once('=')
            && value != "N/A"
        {
            entries
                .entry(format!("{prefix}.{key}"))
                .or_insert_with(|| value.to_string());
        }
    }

    entries
}

/// Devuelve la ruta absoluta del primer candidato válido de `tool`.
fn find_tool(tool: Tool, bin_dirs: &[PathBuf], path_dirs: &[PathBuf]) -> Option<PathBuf> {
    let file_name = tool.file_name();

    // En `bin/` se admite también la subcarpeta del paquete ncnn, que incluye
    // los modelos junto al binario.
    let in_bin = bin_dirs
        .iter()
        .flat_map(|dir| [dir.join(&file_name), dir.join(tool.name()).join(&file_name)]);
    let in_path = path_dirs
        .iter()
        .filter(|dir| !dir.as_os_str().is_empty())
        .map(|dir| dir.join(&file_name));

    in_bin
        .chain(in_path)
        .filter(|candidate| is_executable_file(candidate))
        .find_map(|candidate| path::absolute(candidate).ok())
}

/// Indica si `path` es un archivo regular (siguiendo enlaces) ejecutable.
fn is_executable_file(path: &path::Path) -> bool {
    fs::metadata(path).is_ok_and(|meta| meta.is_file() && has_exec_permission(&meta))
}

#[cfg(unix)]
fn has_exec_permission(meta: &fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt;

    meta.permissions().mode() & 0o111 != 0
}

#[cfg(not(unix))]
fn has_exec_permission(_meta: &fs::Metadata) -> bool {
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    mod vigilado {
        use super::*;

        /// Plazo holgado para comprobar que no se espera al proceso.
        const SOON: Duration = Duration::from_secs(10);

        fn run(script: &str, cancel: &AtomicBool, stall: Duration) -> anyhow::Result<()> {
            let mut shell = command(Path::new("sh"));
            shell.args(["-c", script]);
            run_monitored(shell, cancel, stall, &mut || 0).map(drop)
        }

        #[test]
        fn termina_bien() {
            run("exit 0", &AtomicBool::new(false), SOON).expect("sin error");
        }

        #[test]
        fn el_fallo_incluye_programa_codigo_y_stderr() {
            let script = "echo uno >&2; printf 'dos\\rtres' >&2; exit 3";

            let error = run(script, &AtomicBool::new(false), SOON)
                .expect_err("debe fallar")
                .to_string();

            assert!(error.starts_with("sh "), "{error}");
            assert!(error.contains("código de salida 3"), "{error}");
            assert!(error.ends_with("uno\ndos\ntres"), "{error}");
        }

        #[test]
        fn mata_el_proceso_sin_avance() {
            let start = Instant::now();

            let error = run(
                "exec sleep 30",
                &AtomicBool::new(false),
                Duration::from_millis(300),
            )
            .expect_err("debe fallar")
            .to_string();

            assert!(error.contains("sin avance"), "{error}");
            assert!(start.elapsed() < SOON);
        }

        #[test]
        fn mata_el_proceso_al_cancelar() {
            let cancel = AtomicBool::new(false);
            let start = Instant::now();

            let error = thread::scope(|scope| {
                scope.spawn(|| {
                    thread::sleep(Duration::from_millis(300));
                    cancel.store(true, Ordering::Relaxed);
                });
                run("exec sleep 30", &cancel, SOON * 3)
            })
            .expect_err("debe cancelarse");

            assert!(error.downcast_ref::<Cancelled>().is_some(), "{error}");
            assert!(start.elapsed() < SOON);
        }

        #[test]
        fn mucho_stderr_no_bloquea() {
            let script = "yes error | head -c 2000000 >&2; exit 1";

            let error = run(script, &AtomicBool::new(false), SOON)
                .expect_err("debe fallar")
                .to_string();

            assert!(error.contains("código de salida 1"), "{error}");
            assert!(error.len() < 10_000, "{}", error.len());
        }
    }

    #[test]
    fn elige_temporal_solo_si_el_actual_no_sirve() {
        let candidates = || ["mala", "buena", "otra"].map(PathBuf::from);
        let choose = |current: &str, usable: &[&str]| {
            fallback_temp_dir(Path::new(current), candidates(), |dir| {
                usable.iter().any(|&name| dir == Path::new(name))
            })
        };

        assert_eq!(choose("actual", &["actual", "buena"]), None);
        assert_eq!(
            choose("actual", &["buena", "otra"]),
            Some(PathBuf::from("buena"))
        );
        assert_eq!(choose("actual", &[]), None);
    }

    #[test]
    fn un_temporal_debe_ser_un_directorio_escribible() {
        let tmp = tempfile::tempdir().expect("directorio temporal");
        let file = tmp.path().join("archivo");
        fs::write(&file, b"").expect("crear archivo");

        assert!(is_usable_temp_dir(tmp.path()));
        assert!(!is_usable_temp_dir(&file));
        assert!(!is_usable_temp_dir(&tmp.path().join("no-existe")));
    }

    #[test]
    fn parsea_las_secciones_con_prefijo() {
        let entries =
            parse_sections("[STREAM]\nwidth=720\n[/STREAM]\n[FORMAT]\nduration=10.5\n[/FORMAT]\n");

        assert_eq!(
            entries,
            HashMap::from([
                ("stream.width".to_string(), "720".to_string()),
                ("format.duration".to_string(), "10.5".to_string()),
            ])
        );
    }

    #[test]
    fn ignora_otras_secciones_y_conserva_la_primera_clave() {
        let entries = parse_sections(
            "[PROGRAM]\nnb_streams=1\n[STREAM]\nwidth=720\n[/STREAM]\n[/PROGRAM]\n\
             [STREAM]\nwidth=999\n[SIDE_DATA]\nrotation=90\n[/SIDE_DATA]\nheight=480\n[/STREAM]\n",
        );

        assert_eq!(
            entries,
            HashMap::from([
                ("stream.width".to_string(), "720".to_string()),
                ("stream.height".to_string(), "480".to_string()),
                ("side_data.rotation".to_string(), "90".to_string()),
            ])
        );
    }

    #[test]
    fn un_mapa_por_flujo_ordenado_y_sin_repetidos() {
        let streams = parse_streams(
            "[PROGRAM]\n[STREAM]\nindex=2\nTAG:language=eng\n[/STREAM]\n[/PROGRAM]\n\
             [STREAM]\nindex=1\nDISPOSITION:default=1\nduration=N/A\n[/STREAM]\n\
             [STREAM]\nindex=2\nTAG:language=fra\n[/STREAM]\n",
        );
        let map = |pairs: &[(&str, &str)]| -> HashMap<String, String> {
            pairs
                .iter()
                .map(|&(key, value)| (key.to_string(), value.to_string()))
                .collect()
        };

        assert_eq!(
            streams,
            [
                map(&[("stream.index", "1"), ("stream.DISPOSITION:default", "1")]),
                map(&[("stream.index", "2"), ("stream.TAG:language", "eng")]),
            ]
        );
    }

    #[test]
    fn lee_el_ultimo_frame_completo() {
        let text = "frame=10\nfps=2\nframe=25\nprogress=continue\nframe=3";

        assert_eq!(parse_progress(text, "frame"), Some(25));
        assert_eq!(parse_progress("out_time_us=N/A\n", "out_time_us"), None);
        assert_eq!(parse_progress("frame=7", "frame"), None);
    }

    #[test]
    fn omite_los_valores_no_disponibles() {
        let entries = parse_sections("[STREAM]\nduration=N/A\nwidth=2\n[/STREAM]\n");

        assert!(!entries.contains_key("stream.duration"));
        assert!(entries.contains_key("stream.width"));
    }

    /// Crea un archivo ejecutable para `tool` dentro de `dir`.
    fn create_tool(dir: &Path, tool: Tool) -> PathBuf {
        fs::create_dir_all(dir).expect("crear directorio");
        let path = dir.join(tool.file_name());
        fs::write(&path, b"").expect("crear archivo");
        set_mode(&path, 0o755);
        path
    }

    #[cfg(unix)]
    fn set_mode(path: &Path, mode: u32) {
        use std::os::unix::fs::PermissionsExt;

        fs::set_permissions(path, fs::Permissions::from_mode(mode)).expect("cambiar permisos");
    }

    #[cfg(not(unix))]
    fn set_mode(_path: &Path, _mode: u32) {}

    #[test]
    fn bin_tiene_prioridad_sobre_path() {
        let tmp = tempfile::tempdir().expect("directorio temporal");
        let bin = tmp.path().join("bin");
        let system = tmp.path().join("system");
        let expected = create_tool(&bin, Tool::Ffmpeg);
        create_tool(&system, Tool::Ffmpeg);

        assert_eq!(find_tool(Tool::Ffmpeg, &[bin], &[system]), Some(expected));
    }

    #[test]
    fn recurre_al_path() {
        let tmp = tempfile::tempdir().expect("directorio temporal");
        let bin = tmp.path().join("bin");
        let system = tmp.path().join("system");
        let expected = create_tool(&system, Tool::Ffprobe);

        assert_eq!(find_tool(Tool::Ffprobe, &[bin], &[system]), Some(expected));
    }

    #[test]
    fn busca_en_la_subcarpeta_de_la_herramienta() {
        let tmp = tempfile::tempdir().expect("directorio temporal");
        let bin = tmp.path().join("bin");
        let expected = create_tool(&bin.join(Tool::Rife.name()), Tool::Rife);

        assert_eq!(find_tool(Tool::Rife, &[bin], &[]), Some(expected));
    }

    #[test]
    fn devuelve_none_si_no_existe() {
        let tmp = tempfile::tempdir().expect("directorio temporal");
        let dir = tmp.path().to_path_buf();
        let dirs = std::slice::from_ref(&dir);

        assert_eq!(find_tool(Tool::Ffmpeg, dirs, dirs), None);
    }

    #[test]
    fn ignora_un_directorio_con_el_nombre_del_binario() {
        let tmp = tempfile::tempdir().expect("directorio temporal");
        let bin = tmp.path().join("bin");
        let system = tmp.path().join("system");
        fs::create_dir_all(bin.join(Tool::Ffmpeg.file_name())).expect("crear directorio");
        let expected = create_tool(&system, Tool::Ffmpeg);

        assert_eq!(find_tool(Tool::Ffmpeg, &[bin], &[system]), Some(expected));
    }

    #[cfg(unix)]
    #[test]
    fn ignora_un_archivo_sin_permiso_de_ejecucion() {
        let tmp = tempfile::tempdir().expect("directorio temporal");
        let bin = tmp.path().join("bin");
        let path = create_tool(&bin, Tool::Ffmpeg);
        set_mode(&path, 0o644);

        assert_eq!(find_tool(Tool::Ffmpeg, &[bin], &[]), None);
    }

    #[test]
    fn el_error_nombra_todos_los_obligatorios_que_faltan() {
        let tmp = tempfile::tempdir().expect("directorio temporal");
        let bin = tmp.path().join("bin");

        let error = Toolbox::detect_in(std::slice::from_ref(&bin), &[])
            .expect_err("debe fallar sin binarios")
            .to_string();

        assert!(error.contains("ffmpeg, ffprobe"), "{error}");
        assert!(error.contains(&bin.display().to_string()), "{error}");
        assert!(error.contains("PATH"), "{error}");
        assert!(!error.contains(Tool::RealEsrgan.name()), "{error}");
        assert!(!error.contains(Tool::Rife.name()), "{error}");
    }

    #[test]
    fn los_opcionales_ausentes_no_causan_error() {
        let tmp = tempfile::tempdir().expect("directorio temporal");
        let bin = tmp.path().join("bin");
        let ffmpeg = create_tool(&bin, Tool::Ffmpeg);
        let ffprobe = create_tool(&bin, Tool::Ffprobe);

        let toolbox = Toolbox::detect_in(&[bin], &[]).expect("detección correcta");

        assert_eq!(
            toolbox,
            Toolbox {
                ffmpeg,
                ffprobe,
                realesrgan: None,
                rife: None,
            }
        );
    }
}
