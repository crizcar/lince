<img src="assets/icon/lynx.png" alt="" width="96" align="right">

# lince

**Un launcher de apps y archivos para Windows, rápido y liviano, escrito en Rust.**

[English](README.md)

> Estado: desarrollo temprano (v0.1 en curso). Todavía no está listo para el día a día.

- **Encuentra apps** del menú Inicio y de la Microsoft Store mientras escribes.
- **Encuentra cualquier archivo o carpeta** de tus discos NTFS al instante.
  lince lee directo la tabla maestra de archivos de NTFS y sigue el registro
  de cambios: el índice queda completo en segundos y siempre al día.
- **Búsqueda en pantalla** (`Ctrl+M`): pone etiquetas sobre todo lo clicable
  de la ventana activa; escribes la etiqueta y hace clic, sin mouse.
- **Liviano**: interfaz Win32 nativa + Direct2D, sin motor web ni runtime.
  Medido con dos millones de archivos indexados: unos 4 MB de memoria privada
  al arrancar y 11 MB después de usarlo. El índice es un archivo de 28 MB que
  Windows carga mientras buscas y puede soltar cuando quiera. El primer
  escaneo del disco necesita más por un momento (88 MB en la misma prueba).
- **Privado**: sin red y sin telemetría.

## Atajos

| Teclas          | Acción                                    |
|-----------------|-------------------------------------------|
| `Alt+Espacio`   | Mostrar / ocultar el launcher             |
| `Enter`         | Abrir el resultado elegido                |
| `Ctrl+Enter`    | Abrir la carpeta que lo contiene          |
| `Ctrl+C`        | Copiar la ruta                            |
| `Ctrl+1`…`Ctrl+9` | Abrir el resultado 1…9                  |
| `Ctrl+M`        | Búsqueda en pantalla en la ventana activa |
| `Esc`           | Cerrar                                    |

Los dos atajos globales (`Alt+Espacio`, `Ctrl+M`) se cambian en
`%APPDATA%\lince\config.toml` (menú de la bandeja → «Abrir archivo de configuración»); las teclas
dentro del launcher son fijas.

## ¿Por qué pide permisos de administrador?

Leer la tabla maestra de archivos de NTFS los exige. Todo lo que abres desde
lince se abre **sin** permisos de administrador. Ver [SECURITY.md](SECURITY.md).

## Compilar

Requiere Windows 10/11, el toolchain de Rust fijado en `rust-toolchain.toml`
(`rustup` lo instala solo) y las MSVC build tools.

```sh
cargo build --release
target\release\lince.exe
```

## Contribuir

Ver [CONTRIBUTING.md](CONTRIBUTING.md) (en inglés). La forma más fácil de
partir es una fuente de búsqueda nueva: implementa `lince_core::Source` en un
crate nuevo `crates/source-*`.

## Licencia

Copyright (C) 2026 crizcar y quienes contribuyen a lince.

lince es software libre bajo la [GNU General Public License v3.0](LICENSE)
(`GPL-3.0-only`). Puedes usarlo para lo que quieras, cambiarlo y compartirlo.
Si distribuyes lince o algo hecho a partir de él, gratis o cobrando, debes
ofrecer su código fuente completo bajo esta misma licencia. Se entrega sin
garantía.

Las bibliotecas incluidas en `lince.exe` conservan sus propias licencias, en
[THIRD-PARTY-LICENSES.txt](THIRD-PARTY-LICENSES.txt).

Al contribuir a lince aceptas que tu aporte quede bajo `GPL-3.0-only`.
