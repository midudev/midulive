# Midulive for Windows 11 x64 · BETA

[Español](#español) · [Download the beta](https://github.com/midudev/midulive/releases/tag/windows-v0.7.0-beta.1) · [Report a problem](https://github.com/midudev/midulive/issues)

> **Early beta.** Test your own computer before a live show. GPU drivers, webcams, audio devices and sustained 1080p60 still need testing on physical Windows machines. The executable is unsigned. Windows may show a SmartScreen warning. Use the official GitHub release and compare the SHA-256 against its companion file.

The published beta.1 has no updater and predates the changes described here. To try them before the next beta, choose **windows-beta-package** from a successful [Windows test run](https://github.com/midudev/midulive/actions/workflows/windows.yml). Packages from other branches include `-test-` and the short commit ID in the name, with a link to the exact source in `SOURCE.txt`. They expire after seven days.

## First recording

1. Extract the ZIP and open **Midulive.exe**. Windows 11 N needs the Media Feature Pack. Allow desktop apps to use your camera and microphone under Windows **Settings → Privacy & security** if you plan to use them.
2. Select a display or a window. **Refresh** updates the list while preview is off. Choose an optional camera and its corner, or select **None** for the screen to use the camera full-screen. Check what is visible before starting a recording or stream.
3. Pick 720p or 1080p, 30 or 60 fps, and a bitrate. Start with **720p 30 fps** on slower machines. Enable the microphone or system audio in the mixer. Both start off and use the Windows default devices. System audio includes anything playing through the selected Windows playback device.
4. Click **Preview**, then **Start recording**. Check the audio meters. Stop recording, wait for the saved message, then open **Recordings** to play the MP4 in your Videos → Midulive folder. Check picture, voice, sync and skipped frames.
5. For streaming, enable up to three destinations, enter the server URL and stream key separately and confirm the hosts when starting. YouTube and Twitch are prefilled. The third slot accepts a custom RTMP or RTMPS endpoint. Prefer RTMPS for encrypted transport. Choose a bitrate supported by every destination. Recording and streaming can be started and stopped independently.

**Save keys** stores the URL and key together in Windows Credential Manager for the current user. Clear the key and click **Save keys** to delete it. Editing a server clears that slot's key. Never include a key or a private ingest URL in an issue.

The encoder uses Media Foundation H.264 and 48 kHz stereo AAC. **GPU** or **CPU** appears in the status line while an output is active. If the driver fails during an output, Midulive continues on the CPU and says so. If it happens again, select **Force CPU** and lower the resolution. The display and camera selectors lock during output. If the captured window closes or the camera is unplugged, the output goes on with the rest and only that selector unlocks, so that you can choose another source. The microphone and the system audio follow the Windows default devices. If one disconnects and there is no other, its mixer input turns off and the other sources keep running.

### Updates

From beta.2, Midulive looks for a new version when it opens and every six hours. A button appears at the top when there is one. It downloads the package from the GitHub releases of this project, checks its SHA-256 and asks before restarting. It never installs anything during a recording or a stream. If the app is in a folder that you cannot write to, the button opens the download page instead. Set `MIDULIVE_NO_UPDATE_CHECK=1` to turn the check off.

### Log

Errors and the reason for an unexpected close are saved in `%LOCALAPPDATA%\Midulive\midulive.log`. Attach it when you report a problem. It contains no stream keys.

### Performance test

From the extracted folder in PowerShell, run

```powershell
Start-Process .\Midulive.exe -ArgumentList '--selftest' -Wait
```

This renders two synthetic layers for ten seconds at a target of 1080p60. It writes an MP4 and a text report under Videos → Midulive → Diagnostics. It uses no camera, microphone, desktop capture or network. Check the adapter, the encoder, the number of frames encoded out of 600, skipped intervals and recording drops. The report explains why a software encoder was used. Add `--software` to the argument list to test the CPU encoder. Real capture and upload can change these results.

### Scope

This beta has one horizontal canvas, a screen or window, an optional camera, microphone and system mix, three RTMP/RTMPS slots with independent reconnects, and MP4 recording from the same encoder. The interface follows the system language in Spanish or English. It does not yet include a full scene editor, vertical output, chat, OAuth, web sources, background removal, Enhanced Broadcasting or adaptive bitrate. macOS releases and updates remain separate.

### Development

Install stable Rust for x64 MSVC, CMake, Visual Studio Build Tools with **Desktop development with C++** and a current Windows SDK. Work from the repository's `windows` directory so Cargo picks up the isolated workspace and static CRT settings.

```powershell
cd windows
cargo fmt --check
cargo run --locked --profile iterate
cargo test --locked --release -- --test-threads=1
cargo test --locked --release -- --ignored repeated_recordings_release_windows_handles --nocapture
cargo test --locked --release -- --ignored capture_window_resize_preview_and_record
cargo test --locked --release -- --ignored closing_the_captured_window_does_not_end_the_recording
cargo build --locked --release
./smoke.ps1
./check-update.ps1
./package.ps1
```

The capture tests require a desktop and open their own temporary window. `check-update.ps1` updates a copy of the executable to the published version by clicking its button. To see the button in a build of your own, set `MIDULIVE_UPDATE_FROM=0.0.1-beta.1`. The separate monitor test only runs on a disposable GitHub runner. The package is in `target/package`. Regenerate this build's notices using `windows/licenses.sh` with cargo-about after dependency changes.

Win32 owns the native controls and DXGI preview. Windows Graphics Capture feeds D3D11 textures. The camera reader accepts DXGI samples or falls back to RGB32 upload. A moving camera over a static screen updates just its rectangle. HLSL converts the output to BT.709 NV12 for the adapter-matched Media Foundation hardware encoder. CPU encoding overlaps capture with one frame in flight. It reads back both planes on a physical GPU and uses SIMD conversion on WARP. WASAPI microphone and loopback share a 48 kHz clock. The Windows and Linux workspaces share the FLV, RTMP, TLS, output and MP4 code.

### Compare two builds

Extract the original beta to a separate directory. Run these commands from `windows` after building the release executable.

```powershell
./benchmark.ps1 -Baseline C:\Midulive-beta1\Midulive.exe
cargo test --locked --release -- --ignored benchmark_camera_overlay --nocapture
```

The script alternates the order of five pairs of ten-second CPU encoder diagnostics. It writes `target/paired.json`. CPU milliseconds per frame sum the time used by all process threads, so compare them separately from elapsed time. Also compare encoded frames out of 600 and peak working set. The test build reports frame work and scheduling delay percentiles in microseconds, plus how many late frames were recovered. The overlay test isolates composition and NV12 conversion on WARP. Neither workload measures physical capture or upload quality.

## Español

La beta.1 publicada no se actualiza sola y es anterior a los cambios que se describen aquí. Para probarlos antes de la próxima beta, descarga **windows-beta-package** de una [ejecución correcta](https://github.com/midudev/midulive/actions/workflows/windows.yml). Los paquetes de otras ramas llevan `-test-` y el identificador del commit en el nombre, con el enlace al código en `SOURCE.txt`. Caducan a los siete días. El apartado *Compare two builds* explica cómo comparar dos ejecutables en el mismo equipo.

**Beta inicial para Windows 11 x64.** El ejecutable no está firmado y Windows puede mostrar un aviso de SmartScreen. Descarga el ZIP oficial de GitHub, comprueba el SHA-256 y extrae el contenido. Windows 11 N necesita el paquete de características multimedia. Prueba tu equipo antes del directo.

1. Abre **Midulive.exe**. Elige la pantalla o ventana y, si quieres, la cámara y su posición. Selecciona **Ninguna** en pantalla para usar solo la cámara. Usa **Actualizar** con la vista previa cerrada para volver a buscar fuentes.
2. Elige la resolución, los fps y el bitrate. El micrófono y el audio del sistema empiezan apagados. Ajusta el volumen de cada uno en el mezclador. Se usan los dispositivos predeterminados de Windows. Comprueba los permisos de cámara y micrófono en **Configuración → Privacidad y seguridad**.
3. Pulsa **Vista previa** e **Iniciar grabación**. Detén la grabación y espera al aviso de guardado. Abre **Grabaciones** para revisar imagen, sonido y sincronización. El MP4 queda en Vídeos → Midulive.
4. Para emitir, marca hasta tres destinos y escribe por separado el servidor y la clave. Confirma los servidores al pulsar **Iniciar emisión**. Usa RTMPS siempre que esté disponible. **Guardar claves** almacena el servidor y la clave en el Administrador de credenciales de Windows. Borra la clave y vuelve a guardar para eliminarla. No compartas claves al informar de un error.
5. Si hay saltos, prueba **720p a 30 fps**. Si falla el codificador de la GPU durante una emisión o una grabación, Midulive sigue con la CPU y te avisa. Si se repite, activa **Forzar CPU**. Para medir 1080p60, ejecuta el comando de PowerShell de la sección *Performance test*. El vídeo sintético y el informe quedan en Vídeos → Midulive → Diagnostics. El informe indica el adaptador, el codificador, el motivo si se usó la CPU y cuántos de los 600 fotogramas se codificaron. La prueba no incluye captura ni red.
6. Si se cierra la ventana capturada o se desconecta la cámara, la emisión y la grabación siguen con lo demás. Sólo se desbloquea ese selector, para que elijas otra fuente. El micrófono y el audio del sistema siguen al dispositivo predeterminado de Windows.

**Actualizaciones.** Desde la beta.2, Midulive busca versiones nuevas al abrirse y cada seis horas. Cuando hay una, aparece un botón arriba. Descarga el paquete de las releases de GitHub de este proyecto, comprueba su SHA-256 y pregunta antes de reiniciar. Nunca instala nada durante una emisión o una grabación. Si no puedes escribir en la carpeta de la app, el botón abre la página de descarga. Con `MIDULIVE_NO_UPDATE_CHECK=1` no busca nada.

**Registro.** Los errores y el motivo de un cierre inesperado quedan en `%LOCALAPPDATA%\Midulive\midulive.log`. Adjúntalo al informar de un problema. No contiene claves.

La beta tiene un lienzo horizontal. Quedan fuera el editor completo de escenas, el formato vertical, las fuentes web, el chat, el inicio de sesión con plataformas, la eliminación de fondo, Enhanced Broadcasting y el bitrate adaptativo.
