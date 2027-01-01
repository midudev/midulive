# Midulive for Windows 11 x64 · BETA

[Español](#español) · [Download the beta](https://github.com/midudev/midulive/releases/tag/windows-v0.7.0-beta.1) · [Report a problem](https://github.com/midudev/midulive/issues)

> **Early beta.** Test your own computer before a live show. GPU drivers, webcams, audio devices and sustained 1080p60 still need testing on physical Windows machines. The executable is unsigned. Windows may show a SmartScreen warning. Use the official GitHub release and compare the SHA-256 against its companion file.

The downloadable beta.1 predates the performance changes on `perf-native`. The [Windows test runs](https://github.com/midudev/midulive/actions/workflows/windows.yml?query=branch%3Aperf-native) include temporary builds and paired results for that branch.

Choose **windows-beta-package** from a successful test run. The ZIP name includes `-test-` and the short commit ID. Its `SOURCE.txt` links to the exact source. The executable keeps the beta.1 product version. Test packages expire after seven days.

## First recording

1. Extract the ZIP and open **Midulive.exe**. Windows 11 N needs the Media Feature Pack. Allow desktop apps to use your camera and microphone under Windows **Settings → Privacy & security** if you plan to use them.
2. Select a display or a window. **Refresh** updates the list while preview is off. Choose an optional camera and its corner, or select **None** for the screen to use the camera full-screen. Check what is visible before starting a recording or stream.
3. Pick 720p or 1080p, 30 or 60 fps, and a bitrate. Start with **720p 30 fps** on slower machines. Enable the microphone or system audio in the mixer. Both start off and use the Windows default devices. System audio includes anything playing through the selected Windows playback device.
4. Click **Preview**, then **Start recording**. Check the audio meters. Stop recording, wait for the saved message, then open **Recordings** to play the MP4 in your Videos → Midulive folder. Check picture, voice, sync and skipped frames.
5. For streaming, enable up to three destinations, enter the server URL and stream key separately and confirm the hosts when starting. YouTube and Twitch are prefilled. The third slot accepts a custom RTMP or RTMPS endpoint. Prefer RTMPS for encrypted transport. Choose a bitrate supported by every destination. Recording and streaming can be started and stopped independently.

**Save keys** stores the URL and key together in Windows Credential Manager for the current user. Clear the key and click **Save keys** to delete it. Editing a server clears that slot's key. Never include a key or a private ingest URL in an issue.

The encoder uses Media Foundation H.264 and 48 kHz stereo AAC. **GPU** or **CPU** appears in the status line while an output is active. If the driver fails, close the preview, select **Force CPU**, lower the resolution and retry. The display and camera selectors lock during output. If an audio endpoint disconnects, the other sources keep running. Check the device and turn its mixer input back on.

### Performance test

From the extracted folder in PowerShell, run

```powershell
Start-Process .\Midulive.exe -ArgumentList '--selftest' -Wait
```

This renders two synthetic layers for ten seconds at a target of 1080p60. It writes an MP4 and a text report under Videos → Midulive → Diagnostics. It uses no camera, microphone, desktop capture or network. Check the adapter, the encoder, the number of frames encoded out of 600, skipped intervals and recording drops. The report explains why a software encoder was used. Add `--software` to the argument list to test the CPU encoder. Real capture and upload can change these results.

### Scope

This beta has one horizontal canvas, a screen or window, an optional camera, microphone and system mix, three RTMP/RTMPS slots with independent reconnects, and MP4 recording from the same encoder. The interface follows the system language in Spanish or English. It does not yet include a full scene editor, vertical output, chat, OAuth, web sources, background removal, Enhanced Broadcasting, adaptive bitrate or automatic updates. Download new Windows builds manually. macOS releases and updates remain separate.

### Development

Install stable Rust for x64 MSVC, CMake, Visual Studio Build Tools with **Desktop development with C++** and a current Windows SDK. Work from the repository's `windows` directory so Cargo picks up the isolated workspace and static CRT settings.

```powershell
cd windows
cargo fmt --check
cargo run --locked --profile iterate
cargo test --locked --release -- --test-threads=1
cargo test --locked --release -- --ignored repeated_recordings_release_windows_handles --nocapture
cargo test --locked --release -- --ignored capture_window_resize_preview_and_record
cargo build --locked --release
./smoke.ps1
./package.ps1
```

The capture test requires a desktop and opens its own temporary window. The separate monitor test only runs on a disposable GitHub runner. The package is in `target/package`. Regenerate this build's notices using `windows/licenses.sh` with cargo-about after dependency changes.

Win32 owns the native controls and DXGI preview. Windows Graphics Capture feeds D3D11 textures. The camera reader accepts DXGI samples or falls back to RGB32 upload. A moving camera over a static screen updates just its rectangle. HLSL converts the output to BT.709 NV12 for the adapter-matched Media Foundation hardware encoder. CPU encoding overlaps capture with one frame in flight. It reads back both planes on a physical GPU and uses SIMD conversion on WARP. WASAPI microphone and loopback share a 48 kHz clock. The Windows and Linux workspaces share the FLV, RTMP, TLS, output and MP4 code.

### Compare two builds

Extract the original beta to a separate directory. Run these commands from `windows` after building the release executable.

```powershell
./benchmark.ps1 -Baseline C:\Midulive-beta1\Midulive.exe
cargo test --locked --release -- --ignored benchmark_camera_overlay --nocapture
```

The script alternates the order of five pairs of ten-second CPU encoder diagnostics. It writes `target/paired.json`. CPU milliseconds per frame sum the time used by all process threads, so compare them separately from elapsed time. Also compare encoded frames out of 600 and peak working set. The test build reports frame work and scheduling delay percentiles in microseconds, plus how many late frames were recovered. The overlay test isolates composition and NV12 conversion on WARP. Neither workload measures physical capture or upload quality.

## Español

La beta.1 descargable es anterior a los cambios de rendimiento de `perf-native`. Para probarlos utiliza una compilación temporal de GitHub Actions o compila la rama. El apartado *Compare two builds* explica cómo comparar ambos ejecutables en el mismo equipo.

Descarga **windows-beta-package** de una ejecución correcta. El nombre del ZIP incluye `-test-` y el identificador del commit. Dentro encontrarás el enlace al código en `SOURCE.txt`. El ejecutable conserva la versión beta.1 y el paquete de prueba caduca a los siete días.

**Beta inicial para Windows 11 x64.** El ejecutable no está firmado y Windows puede mostrar un aviso de SmartScreen. Descarga el ZIP oficial de GitHub, comprueba el SHA-256 y extrae el contenido. Windows 11 N necesita el paquete de características multimedia. Prueba tu equipo antes del directo.

1. Abre **Midulive.exe**. Elige la pantalla o ventana y, si quieres, la cámara y su posición. Selecciona **Ninguna** en pantalla para usar solo la cámara. Usa **Actualizar** con la vista previa cerrada para volver a buscar fuentes.
2. Elige la resolución, los fps y el bitrate. El micrófono y el audio del sistema empiezan apagados. Ajusta el volumen de cada uno en el mezclador. Se usan los dispositivos predeterminados de Windows. Comprueba los permisos de cámara y micrófono en **Configuración → Privacidad y seguridad**.
3. Pulsa **Vista previa** e **Iniciar grabación**. Detén la grabación y espera al aviso de guardado. Abre **Grabaciones** para revisar imagen, sonido y sincronización. El MP4 queda en Vídeos → Midulive.
4. Para emitir, marca hasta tres destinos y escribe por separado el servidor y la clave. Confirma los servidores al pulsar **Iniciar emisión**. Usa RTMPS siempre que esté disponible. **Guardar claves** almacena el servidor y la clave en el Administrador de credenciales de Windows. Borra la clave y vuelve a guardar para eliminarla. No compartas claves al informar de un error.
5. Si hay saltos, prueba **720p a 30 fps**. Si falla el codificador de la GPU, cierra la vista previa y activa **Forzar CPU**. Para medir 1080p60, ejecuta el comando de PowerShell de la sección *Performance test*. El vídeo sintético y el informe quedan en Vídeos → Midulive → Diagnostics. El informe indica el adaptador, el codificador, el motivo si se usó la CPU y cuántos de los 600 fotogramas se codificaron. La prueba no incluye captura ni red.

La beta tiene un lienzo horizontal. Quedan fuera el editor completo de escenas, el formato vertical, las fuentes web, el chat, el inicio de sesión con plataformas, la eliminación de fondo, Enhanced Broadcasting, el bitrate adaptativo y las actualizaciones automáticas. Descarga las nuevas betas manualmente.
