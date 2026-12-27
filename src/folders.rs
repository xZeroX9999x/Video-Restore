//! Recorrido limitado de la carpeta del vídeo y sus subcarpetas, para buscar
//! los archivos sueltos que lo acompañan.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// Niveles de subcarpetas que se recorren.
pub const MAX_DEPTH: usize = 3;

/// Máximo de entradas de directorio que se leen en una búsqueda.
pub const MAX_ENTRIES: usize = 20_000;

/// Resultado de recorrer una carpeta.
#[derive(Debug, Default)]
pub struct Walk {
    /// Entradas que no son carpetas, por niveles y por ruta. Puede haber enlaces
    /// rotos o a carpetas: quien las use comprueba las que le interesen.
    pub files: Vec<PathBuf>,
    /// Había más entradas que el límite y no se revisó todo.
    pub truncated: bool,
    /// Primer error al leer la carpeta principal; los de las subcarpetas se
    /// ignoran.
    pub error: Option<io::Error>,
}

/// Recorre `dir` y hasta [`MAX_DEPTH`] niveles de subcarpetas, leyendo como mucho
/// `limit` entradas.
///
/// No entra en enlaces a carpetas ni en carpetas ocultas.
pub fn walk(dir: &Path, limit: usize) -> Walk {
    let mut walk = Walk::default();
    let mut level = vec![dir.to_path_buf()];
    let mut read = 0;

    for depth in 0..=MAX_DEPTH {
        let mut found = Vec::new();
        let mut next = Vec::new();
        'folders: for folder in &level {
            let entries = match fs::read_dir(folder) {
                Ok(entries) => entries,
                Err(error) => {
                    if depth == 0 {
                        walk.error = Some(error);
                    }
                    continue;
                }
            };
            for entry in entries {
                if read == limit {
                    walk.truncated = true;
                    break 'folders;
                }
                read += 1;
                // `file_type` no sigue los enlaces, así que no hay ciclos.
                let listed = entry.and_then(|entry| Ok((entry.file_type()?, entry)));
                let (kind, entry) = match listed {
                    Ok(listed) => listed,
                    Err(error) => {
                        if depth == 0 {
                            walk.error.get_or_insert(error);
                        }
                        continue;
                    }
                };
                if !kind.is_dir() {
                    found.push(entry.path());
                    continue;
                }
                let hidden = entry.file_name().as_encoded_bytes().starts_with(b".");
                if depth < MAX_DEPTH && !hidden {
                    next.push(entry.path());
                }
            }
        }
        found.sort();
        walk.files.append(&mut found);
        if walk.truncated {
            break;
        }
        next.sort();
        level = next;
    }
    walk
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Crea el archivo `dir/path` y sus carpetas.
    fn place(dir: &Path, path: &str) {
        let path = dir.join(path);
        fs::create_dir_all(path.parent().expect("carpeta")).expect("crear carpeta");
        fs::write(path, b"x").expect("escribir");
    }

    #[test]
    fn recorre_por_niveles_sin_ocultas() {
        let tmp = tempfile::tempdir().expect("directorio temporal");
        let dir = tmp.path();
        for path in [
            "b/uno",
            "z",
            "a/b/c/honda",
            "a/b/c/d/demasiado",
            ".oculta/no",
            "a/dos",
        ] {
            place(dir, path);
        }

        let found = walk(dir, MAX_ENTRIES);

        let expected = ["z", "a/dos", "b/uno", "a/b/c/honda"].map(|path| dir.join(path));
        assert_eq!(found.files, expected);
        assert!(!found.truncated, "la profundidad no cuenta");
        assert!(found.error.is_none());
    }

    #[test]
    fn solo_informa_del_error_de_la_carpeta_principal() {
        let tmp = tempfile::tempdir().expect("directorio temporal");

        let found = walk(&tmp.path().join("no-existe"), MAX_ENTRIES);

        assert!(found.files.is_empty());
        assert!(found.error.is_some());
    }

    #[test]
    fn se_detiene_en_el_limite_de_entradas() {
        let tmp = tempfile::tempdir().expect("directorio temporal");
        for path in ["a", "b", "c"] {
            place(tmp.path(), path);
        }

        let cut = walk(tmp.path(), 2);
        assert_eq!(cut.files.len(), 2);
        assert!(cut.truncated);
        assert!(!walk(tmp.path(), 3).truncated);
    }

    #[cfg(unix)]
    #[test]
    fn no_sigue_los_enlaces_a_carpetas() {
        let tmp = tempfile::tempdir().expect("directorio temporal");
        let dir = tmp.path();
        place(dir, "archivo");
        fs::create_dir(dir.join("sub")).expect("crear carpeta");
        std::os::unix::fs::symlink(dir, dir.join("sub/arriba")).expect("enlazar");

        let found = walk(dir, 3);

        // El enlace se lista, pero no se entra en él.
        assert_eq!(found.files, [dir.join("archivo"), dir.join("sub/arriba")]);
        assert!(!found.truncated);
    }
}
