//! Detección y ejecución de los binarios externos que usa la restauración.
//!
//! Cada herramienta se busca, en este orden, en la carpeta `bin/` situada junto
//! al ejecutable, en `./bin` del directorio actual y en el `PATH`.

use std::collections::HashMap;
use std::env;
use std::fs;
use std::path::{self, Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::Context;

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
    let output = command(ffprobe)
        .args(["-v", "error", "-select_streams", stream])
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

    Ok(parse_sections(&String::from_utf8_lossy(&output.stdout)))
}

/// Extrae las claves de las secciones `[STREAM]` y `[FORMAT]` de `ffprobe`.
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
            ])
        );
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
