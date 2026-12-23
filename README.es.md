<img src="assets/icon/lynx.png" alt="" width="96" align="right">

# lince

**Presiona un atajo, escribe unas letras y abre cualquier app o archivo.**
Un launcher rápido y liviano para Windows, Mac y Linux, escrito en Rust.

[English](README.md)

![El launcher con los resultados de «win»](assets/screenshot.png)

- **Apps y archivos** mientras escribes.
- **Clic sin mouse** (`Ctrl+M`): pone una letra sobre cada botón y enlace de la
  ventana; la escribes y hace clic.
- **Liviano**: cerca de 10 MB de memoria después de usarlo, 30 MB en Apple Silicon.
- **Privado**: sin red y sin telemetría.

## Instalar

### Windows 10 y 11

Descarga **`lince-…-setup.exe`** desde la
[última versión](https://github.com/crizcar/lince/releases/latest) y ábrelo.

> Windows dirá «Windows protegió su PC», porque lince no está firmado (eso cuesta
> dinero). Elige **Más información → Ejecutar de todas formas**.

O pega esto en PowerShell:

```powershell
irm https://github.com/crizcar/lince/releases/latest/download/install.ps1 | iex
```

### macOS 13 o posterior (beta)

Pega esto en la app **Terminal**:

```sh
curl -fsSL https://github.com/crizcar/lince/releases/latest/download/install.sh | sh
```

También hay un `.dmg`, pero macOS lo bloquea la primera vez, porque lince no está
registrado en Apple. El archivo que trae adentro explica cómo autorizarlo.

### Linux (beta)

Pega esto en una terminal. No necesita `sudo`:

```sh
curl -fsSL https://github.com/crizcar/lince/releases/latest/download/install.sh | sh
```

O descarga el `.deb` o el `.rpm` desde la
[última versión](https://github.com/crizcar/lince/releases/latest).

Para quitarlo en Mac o Linux, termina la misma línea con `| sh -s -- --uninstall`.

**Beta** significa que Mac y Linux solo se probaron en las máquinas de GitHub, no
en equipos reales. Si algo falla, [cuéntanos](https://github.com/crizcar/lince/issues).

## Atajos

| Teclas              | Acción                                |
|---------------------|---------------------------------------|
| `Alt+Espacio`       | Mostrar / ocultar lince. En Linux: `Ctrl+Alt+Espacio` |
| `Enter`             | Abrir el resultado elegido            |
| `Ctrl+Enter`        | Abrir la carpeta que lo contiene      |
| `Ctrl+C`            | Copiar la ruta                        |
| `Ctrl+1`…`Ctrl+9`   | Abrir el resultado 1…9                |
| `Ctrl+M`            | Hacer clic sin mouse                  |
| `Esc`               | Cerrar                                |

En Mac, `Alt` es `Opción`, y dentro del launcher `Cmd` reemplaza a `Ctrl`.
`Alt+Espacio` y `Ctrl+M` se pueden cambiar: en Windows desde el ícono junto al
reloj, y en los demás en el archivo de configuración, que se abre desde el menú de
lince.

## Bueno saberlo

**Windows**
- lince pide permisos de administrador para leer de una vez la lista de archivos
  del disco. Lo que abres desde él corre **sin** esos permisos. Ver
  [SECURITY.md](SECURITY.md).
- Encuentra archivos en todos los discos NTFS. Con dos millones de archivos usa
  unos 11 MB después de usarlo; el primer escaneo necesita hasta 90 MB por unos
  segundos.

**macOS**
- Busca en tu carpeta personal, pero no dentro de `Biblioteca`, que es donde viven
  iCloud Drive, OneDrive y Google Drive.
- macOS puede pedirte acceso a tus carpetas. lince solo anota nombres de archivos;
  si dices que no, el resto funciona.
- `Ctrl+M` necesita el permiso de Accesibilidad. Al actualizar, macOS puede
  olvidarlo: quita lince de esa lista y agrégalo otra vez.
- En Chrome, `Ctrl+M` marca los botones del navegador, pero no los enlaces de la
  página. En Safari marca los dos.

**Linux**
- Busca en tu carpeta personal. Agrega otras en `~/.config/lince/config.toml`
  (`files.roots`).
- **`Ctrl+M` es experimental.** En X11 muestra letras sobre la ventana. Wayland no
  dice dónde están las ventanas, así que ahí eliges de una lista.
- Algunos escritorios (GNOME sin extensiones) no muestran el ícono de lince. Para
  cerrarlo, ejecuta `lince --quit`, o haz clic derecho en él en el menú de
  aplicaciones.
- Probado en GNOME 46 y 50, Sway, KDE Plasma 5.27 y X11. Todavía no en Plasma 6 ni
  en Hyprland.

## Compilar

Necesita el toolchain de Rust fijado en `rust-toolchain.toml`, que `rustup` instala
solo. En Windows, además, las MSVC build tools; en Mac, las herramientas de línea
de comandos de Xcode.

```sh
cargo build --release
```

`packaging/` arma los instaladores.

## Contribuir

Ver [CONTRIBUTING.md](CONTRIBUTING.md) (en inglés). Lo que más ayuda ahora son
reportes desde Macs y escritorios Linux reales.

## Licencia

Copyright (C) 2026 crizcar y quienes contribuyen a lince.

lince es software libre bajo la [GNU General Public License v3.0](LICENSE)
(`GPL-3.0-only`). Puedes usarlo para lo que quieras, cambiarlo y compartirlo.
Si distribuyes lince o algo hecho a partir de él, gratis o cobrando, debes
ofrecer su código fuente completo bajo esta misma licencia. Se entrega sin
garantía.

Las bibliotecas incluidas en lince conservan sus propias licencias, en
[THIRD-PARTY-LICENSES.txt](THIRD-PARTY-LICENSES.txt).

Al contribuir a lince aceptas que tu aporte quede bajo `GPL-3.0-only`.
