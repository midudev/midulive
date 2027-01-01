# Midulive for Linux · ALPHA

[Español](#español) · [Test builds](https://github.com/midudev/midulive/actions/workflows/linux.yml?query=branch%3Aperf-native)

This experimental version has a GTK 4 studio and a command-line mode. It uses GStreamer and the same Rust RTMP, FLV and MP4 code as Windows. The separate Cargo workspace leaves the Mac and Windows build graphs independent.

## Try it on Ubuntu 24.04 x64

Use the **linux-x64-alpha-test** artifact of a successful run on `perf-native`. GitHub retains it for seven days. The archive is unsigned. After extracting the artifact, run `sha256sum -c *.tar.gz.sha256`, extract its tarball and run `./midulive` as your normal desktop user. The archive includes the source commit in `SOURCE.txt`.

Install the system libraries from your distribution. The following packages cover the GTK interface and the CPU encoder on Ubuntu.

```sh
sudo apt-get install libgtk-4-1 libx11-6 \
  gstreamer1.0-plugins-base gstreamer1.0-plugins-good \
  gstreamer1.0-plugins-bad gstreamer1.0-plugins-ugly \
  gstreamer1.0-pipewire gstreamer1.0-pulseaudio gstreamer1.0-x
```

1. Start with **Test pattern** and **Video preview**. Stop the preview, leave **Save MP4 recording** enabled and click **Record MP4**. Click **Stop** and wait for the file to finish. **Recordings** opens the Midulive folder under Videos, or under your home folder if Videos is unavailable.
2. **Screen or window** uses PipeWire and your desktop's screen-sharing portal. The portal determines which surfaces are available and asks for permission each session. Install the portal backend for your desktop if the picker fails. **X11 desktop** explicitly captures the entire X11 desktop. Use the portal on Wayland.
3. **Camera** needs a V4L2 device offering raw video. GTK uses `/dev/video0`. Use `--camera-index N` to select another device in the CLI. A screen can also include a camera in the bottom right.
4. Microphone and system audio start off. They use the default input and playback monitor through PulseAudio or the PipeWire PulseAudio service. Check the first seconds of audio, especially on sleeping or virtual outputs. Use headphones to prevent feedback.
5. Prefer RTMPS. Enter the server and key separately for each destination, check the hosts in the confirmation, and check the number of connected destinations. Changing the server clears its key. Keys stay in memory for the session. A recording and up to three destinations share one H.264 and AAC encode.

**Limits.** One landscape canvas at 720p or 1080p and 30 or 60 fps. Hardware mode probes NVIDIA and VA encoders before falling back to x264 in auto mode. Drivers and actual hardware still need verification. Try 720p30 with CPU encoding first on slower computers. This build has no platform login, chat, web sources, background removal, scene editor, adaptive bitrate or automatic updates.

## Command line

```sh
./midulive --help
./midulive --selftest --encoder cpu
./midulive --record --source portal --mic --system-audio --seconds 30
./midulive --record --source camera --camera-index 1 --height 720 --fps 30
```

The self-test records ten seconds of local synthetic video and audio in Midulive/Diagnostics. It expects all 600 frames at the default frame rate and zero recording drops. Capture continues until Ctrl+C unless you set `--seconds`. Allow time to close the MP4.

For streaming, supply `--destinations-stdin` and pipe one to three UTF-8 lines from a secret manager. Each line contains a server URL, a tab and a key. The CLI starts after EOF, without a confirmation dialog. Keep keys out of shell arguments, logs and issue reports. Unencrypted RTMP requires `--allow-rtmp` and exposes the key and content to the network.

## Development

Use current stable Rust, a C/C++ toolchain, CMake, pkg-config, GTK 4.8 or later and GStreamer 1.22 or later. From the repository root on Ubuntu, install the runtime packages above and run

```sh
sudo apt-get install build-essential cmake pkg-config libx11-dev libgtk-4-dev \
  libgstreamer1.0-dev libgstreamer-plugins-base1.0-dev xvfb xauth dbus-x11
cd linux
cargo build --locked --release
cargo test --locked --release -- --test-threads=1
GTK_A11Y=none GSK_RENDERER=cairo GDK_BACKEND=x11 dbus-run-session -- \
  xvfb-run -a cargo test --locked --release -- --ignored gtk_preview_stop_and_close_recording
cargo test --locked --release -- --ignored sustained_multistream_and_recording --nocapture
cargo test --locked --release -- --ignored compare_single_source_paths --nocapture
```

Run `target/release/midulive` to open the studio. Use `cargo build --locked --release --no-default-features` for the CLI without GTK. Wayland capture still needs a desktop session. The multistream test records 90 seconds of synthetic 1080p60 while publishing to three loopback receivers. The last test compares identical offline 1080p60 workloads after a warm-up and prints both elapsed time and process CPU time. Regenerate Rust dependency notices with `./licenses.sh` and cargo-about when the lockfile changes.

## Español

**Versión alfa de pruebas para Linux.** Descarga el artefacto **linux-x64-alpha-test** de una ejecución correcta en la rama `perf-native`. El paquete para Ubuntu 24.04 x64 caduca a los siete días. Instala las bibliotecas de la primera sección, comprueba la suma SHA-256, descomprime el archivo y abre `./midulive` con tu usuario habitual.

1. Elige **Señal de prueba** y pulsa **Vista previa**. Detén la vista previa y pulsa **Grabar MP4**. Al terminar, espera a que se guarde el archivo y comprueba la imagen y el sonido en **Grabaciones**. Puedes ejecutar `./midulive --selftest --encoder cpu` para diagnosticar el equipo sin acceder a dispositivos ni emitir.
2. En Wayland, **Pantalla o ventana** abre el selector del portal de tu escritorio. El permiso dura una sesión. **Escritorio X11** captura todo el escritorio X11. La cámara requiere vídeo sin comprimir por V4L2. La interfaz usa `/dev/video0`.
3. Activa expresamente **Micrófono** y **Sonido del sistema** si los necesitas. Se usan el micrófono predeterminado y el monitor de la salida de audio. Revisa los primeros segundos de la grabación. Algunas salidas virtuales tardan en empezar a entregar muestras.
4. Para emitir a un máximo de tres destinos, introduce cada servidor y clave por separado, utiliza RTMPS y confirma los servidores. Las claves se usan solo en esa sesión. La emisión y la grabación comparten codificador. Prueba 720p30 si el equipo pierde fotogramas.

La interfaz es experimental. Aún falta validar las GPU, cámaras y dispositivos de audio físicos. El editor de escenas, el formato vertical, el chat, las fuentes web, el inicio de sesión con plataformas y las actualizaciones automáticas quedan fuera de esta alfa.
