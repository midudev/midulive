# Midulive for Linux · ALPHA

[Español](#español) · [Download the alpha](https://github.com/midudev/midulive/releases/tag/linux-v0.7.0-alpha.3) · [Report a problem](https://github.com/midudev/midulive/issues)

A native GTK 4 studio with a command-line mode. It uses GStreamer and the same Rust RTMP, FLV and MP4 code as the other platforms. The separate Cargo workspace leaves the Mac and Windows build graphs independent.

## Install

The [release](https://github.com/midudev/midulive/releases/tag/linux-v0.7.0-alpha.3) has packages for x86-64. They are unsigned: download `SHA256SUMS` too and run `sha256sum --ignore-missing -c SHA256SUMS` first. To try later changes, a successful [test run](https://github.com/midudev/midulive/actions/workflows/linux.yml?query=branch%3Amain) keeps its packages in **linux-x64-alpha-test** for seven days.

| Distribution | Install |
| --- | --- |
| Debian 12, Ubuntu 24.04 or later, and derivatives | `sudo apt install ./midulive_*_amd64.deb` |
| Fedora 43 or later | `sudo dnf install ./midulive-*.x86_64.rpm` |
| openSUSE Leap 16 or Tumbleweed | `sudo zypper install --allow-unsigned-rpm ./midulive-*.x86_64.rpm` |
| Arch, Omarchy and derivatives | `makepkg -si` with [this PKGBUILD](packaging/PKGBUILD) |
| Any other with Flatpak, such as Ubuntu 22.04 | `flatpak install --user ./midulive-*.flatpak` |
| Others with glibc 2.34, GTK 4.8 and GStreamer 1.22 or later | Extract the `.tar.gz`, install the GStreamer plugins and run `./midulive` |

- **Encoding.** NVIDIA (NVENC) and AMD or Intel (VA-API) are used when they work, and the CPU otherwise. Arch needs `gst-plugin-va` for VA-API. Fedora and openSUSE ship OpenH264 for the CPU. In Fedora, `gstreamer1-plugins-ugly` from RPM Fusion adds x264, with better quality at the same bitrate.
- **The Flatpak** gets GTK, GStreamer and x264 from the GNOME runtime. The first install downloads it from Flathub, and it takes about 2.5 GB if no other app uses it. It can reach your cameras, GPU and sound, the files that you pick and the Midulive folder under Videos, but not the rest of your files.
- **Screen capture** needs the portal of your desktop, such as `xdg-desktop-portal-gnome`, `-kde`, `-hyprland` or `-wlr`.
- **Remembering keys** needs a keyring, such as GNOME Keyring or KWallet.

### Updates

The studio looks for a new version when it opens and every six hours. A button appears at the top when there is one. It downloads the package from the GitHub releases of this project and checks its SHA-256. The `.deb` and `.rpm` are installed by the system, which asks for your password. A copy extracted from the `.tar.gz` is replaced in its folder. Then it asks before restarting. It never starts an update during a recording or a stream. On Arch, in the Flatpak, on image-based systems and in folders that you cannot write to, the button opens the download page. A newer `.flatpak` replaces the installed one with the same command. Set `MIDULIVE_NO_UPDATE_CHECK=1` to turn the check off. The command line never looks for updates.

## Use it

1. Add sources with **+**. Drag them on the canvas, resize them from a corner and right-click them to fit, center, reorder or hide them. Each scene keeps its own layout.
2. **Screen or window** asks through your desktop's portal, which may remember the permission. **X11 desktop** captures the whole X11 desktop and does not work on Wayland.
3. Pick the microphone and the output to capture in **Audio**. Both start off. **Enhance voice** adds a low cut and gentle compression. Use headphones to prevent feedback.
4. **Record** and **Go live** are independent: start and stop either at any time. Recordings go to the Midulive folder under Videos.
5. Add up to three destinations, which share one encode. The confirmation lists the servers before connecting. Keys stay in memory unless you choose to remember them in the system keyring. Prefer RTMPS.
6. The bitrate goes down while every destination is congested, and recovers afterwards. You can turn this off next to the quality.
7. **Twitch chat** shows the messages of any public channel. It is read only and needs no account.

**Limits.** One canvas at a time, landscape or vertical, at 720p or 1080p and 30 or 60 fps. GPUs, cameras, audio interfaces and each desktop's portal still need checks on real hardware. Start with 720p30 on slower computers. This version has no platform login, web sources, background removal or simultaneous vertical canvas.

## Command line

```sh
midulive --help
midulive --selftest --encoder cpu
midulive --record --source portal --mic --system-audio --seconds 30
midulive --record --source camera --camera-index 1 --height 720 --fps 30
```

The self-test records ten seconds of local synthetic video and audio in Midulive/Diagnostics. It expects all 600 frames at the default frame rate and zero recording drops. Capture continues until Ctrl+C unless you set `--seconds`. Allow time to close the MP4.

For streaming, supply `--destinations-stdin` and pipe one to three UTF-8 lines from a secret manager. Each line contains a server URL, a tab and a key. The CLI starts after EOF, without a confirmation dialog. Keep keys out of shell arguments, logs and issue reports. Unencrypted RTMP requires `--allow-rtmp` and exposes the key and content to the network.

## Development

Use current stable Rust, a C/C++ toolchain, CMake, pkg-config, GTK 4.8 or later and GStreamer 1.22 or later. From the repository root on Ubuntu run

```sh
sudo apt-get install build-essential cmake pkg-config libx11-dev libgtk-4-dev \
  libgstreamer1.0-dev libgstreamer-plugins-base1.0-dev xvfb xauth dbus-x11 \
  gstreamer1.0-plugins-base gstreamer1.0-plugins-good gstreamer1.0-plugins-bad \
  gstreamer1.0-plugins-ugly gstreamer1.0-pipewire gstreamer1.0-pulseaudio gstreamer1.0-x
cd linux
cargo build --locked --release
cargo test --locked --release -- --test-threads=1
GTK_A11Y=none GSK_RENDERER=cairo GDK_BACKEND=x11 dbus-run-session -- \
  xvfb-run -a cargo test --locked --release -- --ignored gtk_preview_stop_and_close_recording
cargo test --locked --release -- --ignored sustained_multistream_and_recording --nocapture
cargo test --locked --release -- --ignored compare_single_source_paths --nocapture
```

Run `target/release/midulive` to open the studio. `./package.sh` turns that binary into `.deb`, `.rpm`, `.tar.gz` and, with Flatpak installed, `.flatpak` packages. Build on Debian 12 if they have to work on other distributions: a binary needs system libraries at least as new as those it was built with. `./check-devices.sh` and `./check-keyring.sh` run the tests that need a microphone, a display or a keyring against disposable ones. `./check-flatpak.sh midulive.flatpak` installs it for your user and records inside its sandbox. `MIDULIVE_TEST_PACKAGE=package.deb cargo test -- --ignored installs_a_system_package` installs a package as an update does, only for disposable containers. Use `cargo build --locked --release --no-default-features` for the CLI without GTK. Wayland capture still needs a desktop session. The multistream test records 90 seconds of synthetic 1080p60 while publishing to three loopback receivers. The last test compares identical offline 1080p60 workloads after a warm-up and prints both elapsed time and process CPU time. Regenerate Rust dependency notices with `./licenses.sh` and cargo-about when the lockfile changes.

## Español

**Versión alfa para Linux.** La [release](https://github.com/midudev/midulive/releases/tag/linux-v0.7.0-alpha.3) trae los paquetes para x86-64. No están firmados: descarga también `SHA256SUMS` y comprueba antes `sha256sum --ignore-missing -c SHA256SUMS`. Para probar cambios posteriores, una [ejecución correcta](https://github.com/midudev/midulive/actions/workflows/linux.yml?query=branch%3Amain) guarda sus paquetes en **linux-x64-alpha-test** durante siete días.

- **Debian 12, Ubuntu 24.04 o posterior, y derivadas:** `sudo apt install ./midulive_*_amd64.deb`
- **Fedora 43 o posterior:** `sudo dnf install ./midulive-*.x86_64.rpm`. Trae OpenH264. Con `gstreamer1-plugins-ugly`, de RPM Fusion, se usa x264, que da más calidad con el mismo bitrate.
- **openSUSE Leap 16 o Tumbleweed:** `sudo zypper install --allow-unsigned-rpm ./midulive-*.x86_64.rpm`
- **Arch, Omarchy y derivadas:** `makepkg -si` con [este PKGBUILD](packaging/PKGBUILD). Para codificar con AMD o Intel, instala `gst-plugin-va`.
- **Cualquier otra con Flatpak, como Ubuntu 22.04:** `flatpak install --user ./midulive-*.flatpak`. La primera vez descarga de Flathub el runtime de GNOME, que trae GTK, GStreamer y x264 y ocupa unos 2,5 GB si no lo usa otra app. Accede a las cámaras, la GPU, el sonido, los archivos que elijas y la carpeta Midulive de Vídeos, pero no al resto de tus archivos.
- **Otras con glibc 2.34, GTK 4.8 y GStreamer 1.22 o posterior:** extrae el `.tar.gz`, instala los complementos de GStreamer y ejecuta `./midulive`.

Para capturar la pantalla hace falta el portal de tu escritorio (`xdg-desktop-portal-gnome`, `-kde`, `-hyprland` o `-wlr`). Para recordar las claves, un llavero como GNOME Keyring o KWallet.

**Actualizaciones.** El estudio busca versiones nuevas al abrirse y cada seis horas. Cuando hay una, aparece un botón arriba. Descarga el paquete de las releases de GitHub de este proyecto y comprueba su SHA-256. El `.deb` y el `.rpm` los instala el sistema, que te pide la contraseña. Si usas el `.tar.gz`, se reemplaza el programa en su carpeta. Después pregunta antes de reiniciar. Nunca empieza a actualizar durante una emisión o una grabación. En Arch, con Flatpak, en sistemas basados en imágenes y en carpetas donde no puedes escribir, el botón abre la página de descarga. Un `.flatpak` más nuevo reemplaza al instalado con el mismo comando. Con `MIDULIVE_NO_UPDATE_CHECK=1` no busca nada. La línea de comandos nunca busca actualizaciones.

1. Añade fuentes con **+**. Arrástralas en el lienzo, cambia su tamaño desde una esquina y usa el botón derecho para ajustarlas, centrarlas, ordenarlas u ocultarlas. Cada escena guarda su propia disposición.
2. **Pantalla o ventana** pide permiso con el portal de tu escritorio, que puede recordarlo. **Escritorio X11** captura todo el escritorio y no funciona en Wayland.
3. En **Audio** eliges el micrófono y la salida que se captura. Ambos empiezan apagados. Usa auriculares para evitar el eco.
4. **Grabar** y **Emitir** son independientes: empieza y termina cada uno cuando quieras.
5. Puedes emitir a un máximo de tres destinos. Antes de conectar se muestran los servidores. Las claves sólo se guardan si eliges recordarlas en el llavero.
6. Si la red no da para más en ningún destino, el bitrate baja y después se recupera.
7. **Chat de Twitch** muestra los mensajes de cualquier canal público, sin iniciar sesión y sólo para leer.

**Límites.** Un lienzo cada vez, horizontal o vertical, a 720p o 1080p y 30 o 60 fps. Falta comprobar GPU, cámaras, interfaces de audio y los portales de cada escritorio con equipos reales. No incluye inicio de sesión con plataformas, fuentes web, eliminación del fondo ni lienzo vertical simultáneo.
