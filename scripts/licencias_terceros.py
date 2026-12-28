#!/usr/bin/env python3
"""Reúne las licencias de las dependencias que se enlazan en el exe de Windows.

Uso: python3 scripts/licencias_terceros.py ARCHIVO_DE_SALIDA
"""

import hashlib
import json
import subprocess
import sys
from pathlib import Path

PREFIJOS = ("license", "licence", "copying", "notice", "unlicense")
TARGET = "x86_64-pc-windows-gnu"


def leer_metadata():
    manifiesto = Path(__file__).resolve().parent.parent / "Cargo.toml"
    salida = subprocess.run(
        [
            "cargo", "metadata", "--format-version", "1", "--locked",
            "--filter-platform", TARGET, "--manifest-path", str(manifiesto),
        ],
        check=True,
        stdout=subprocess.PIPE,
    ).stdout
    return json.loads(salida)


def dependencias_normales(metadata):
    """Paquetes alcanzables desde la raíz sin pasar por dependencias dev o build."""
    resolve = metadata["resolve"]
    raiz = resolve["root"]
    nodos = {nodo["id"]: nodo for nodo in resolve["nodes"]}
    vistos = {raiz}
    pendientes = [raiz]
    while pendientes:
        for dep in nodos[pendientes.pop()]["deps"]:
            normal = any(tipo["kind"] is None for tipo in dep["dep_kinds"])
            if normal and dep["pkg"] not in vistos:
                vistos.add(dep["pkg"])
                pendientes.append(dep["pkg"])
    vistos.discard(raiz)
    paquetes = [p for p in metadata["packages"] if p["id"] in vistos]
    return sorted(paquetes, key=lambda p: (p["name"], p["version"]))


def archivos_de_licencia(paquete):
    carpeta = Path(paquete["manifest_path"]).parent
    encontrados = {
        ruta for ruta in carpeta.iterdir()
        if ruta.is_file() and ruta.name.lower().startswith(PREFIJOS)
    }
    # En licenses/ y fonts/ los textos no siempre siguen esos nombres (OFL.txt).
    for nombre in ("licenses", "fonts"):
        subcarpeta = carpeta / nombre
        if subcarpeta.is_dir():
            encontrados.update(
                ruta for ruta in subcarpeta.rglob("*")
                if ruta.is_file()
                and (ruta.suffix.lower() in ("", ".txt", ".md")
                     or ruta.name.lower().startswith(PREFIJOS))
            )
    if paquete.get("license_file"):
        declarado = carpeta / paquete["license_file"]
        if declarado.is_file():
            encontrados.add(declarado)
    return carpeta, sorted(encontrados)


def main():
    if len(sys.argv) != 2:
        sys.exit("uso: licencias_terceros.py ARCHIVO_DE_SALIDA")

    paquetes = dependencias_normales(leer_metadata())
    sin_licencia = [
        f"{p['name']} {p['version']}" for p in paquetes
        if not (p.get("license") or p.get("license_file"))
    ]
    if sin_licencia:
        sys.exit("error: crates sin licencia declarada: " + ", ".join(sin_licencia))

    lineas = [
        "Licencias de las bibliotecas de terceros incluidas en Video-Restore",
        "",
        "El programa contiene también la biblioteca estándar de Rust (MIT o",
        "Apache-2.0, https://github.com/rust-lang/rust) y el código de arranque de",
        "MinGW-w64 (https://www.mingw-w64.org).",
        "",
    ]
    ya_incluidos = {}
    for paquete in paquetes:
        titulo = f"{paquete['name']} {paquete['version']}"
        licencia = paquete.get("license") or f"ver {paquete['license_file']}"
        lineas += [
            "=" * 72,
            titulo,
            f"Licencia: {licencia}",
            f"Repositorio: {paquete.get('repository') or 'no indicado'}",
            "",
        ]
        carpeta, archivos = archivos_de_licencia(paquete)
        if not archivos:
            lineas += ["(El paquete no incluye el texto de la licencia.)", ""]
        for ruta in archivos:
            nombre = ruta.relative_to(carpeta).as_posix() if ruta.is_relative_to(carpeta) else ruta.name
            texto = ruta.read_text(encoding="utf-8-sig", errors="replace")
            texto = "\n".join(linea.rstrip() for linea in texto.splitlines()).strip("\n")
            huella = hashlib.sha256(texto.encode("utf-8")).hexdigest()
            if huella in ya_incluidos:
                lineas += [f"--- {nombre}: mismo texto que {ya_incluidos[huella]}", ""]
            else:
                ya_incluidos[huella] = f"{titulo} ({nombre})"
                lineas += [f"--- {nombre}", "", texto, ""]

    # Con BOM para que el Bloc de notas reconozca UTF-8.
    Path(sys.argv[1]).write_text("\n".join(lineas) + "\n", encoding="utf-8-sig", newline="\n")
    print(f"Licencias de {len(paquetes)} crates en {sys.argv[1]}")


if __name__ == "__main__":
    main()
