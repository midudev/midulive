use crate::{
    capture::{self, Target},
    config::{Destination, Platform},
    controls::*,
    credentials,
    i18n::tr,
    mf::Format,
    studio::{Command, Event, Scene, Status, Studio},
};
use anyhow::{Context, Result, ensure};
use std::path::PathBuf;
use windows::{
    Win32::UI::WindowsAndMessaging::*,
    core::{HSTRING, PCWSTR, w},
};

const ABOUT: i32 = 20;
const REFRESH: i32 = 21;
const SAVE: i32 = 22;
const FILES: i32 = 23;
const SCREEN: i32 = 31;
const CAMERA: i32 = 32;
const CORNER: i32 = 33;
const CURSOR: i32 = 34;
const MIC: i32 = 35;
const SYSTEM: i32 = 36;
const FORMAT: i32 = 37;
const BITRATE: i32 = 38;
const CPU: i32 = 39;
const SUMMARY: i32 = 40;
const SERVER: i32 = 50;
const KEY: i32 = 60;
const ENABLED: i32 = 70;
const STATE: i32 = 80;
const URL_LABEL: i32 = 211;
const KEY_LABEL: i32 = 214;

const GAIN: [u32; 6] = [0, 25, 50, 75, 100, 125];
const RATE: [u32; 5] = [2500, 4000, 6000, 8000, 12000];
const PROFILES: [(u32, u32, u32); 4] = [
    (1920, 1080, 60),
    (1920, 1080, 30),
    (1280, 720, 60),
    (1280, 720, 30),
];
const SLOTS: [Platform; 3] = [Platform::YouTube, Platform::Twitch, Platform::Custom];

struct App {
    // Drop the worker before destroying its HWND.
    studio: Option<Studio>,
    win: Window,
    targets: Vec<(String, Target)>,
    cameras: Vec<(String, String)>,
    status: Status,
    folder: PathBuf,
    closing: bool,
    pending: bool,
    saved: [zeroize::Zeroizing<String>; 3],
    stored_keys: [bool; 3],
}

impl Drop for App {
    fn drop(&mut self) {
        for i in 0..3 {
            set_key(self.win.get(KEY + i), "");
            set_key(self.win.get(SERVER + i), "");
        }
    }
}
impl App {
    fn new() -> Result<Self> {
        let win = Window::new()?;
        win.label(200, "Midulive", 2)?;
        win.label(BADGE, "WINDOWS   BETA", 1)?;
        win.label(SUMMARY, "", 0)?;
        win.button(
            EMPTY,
            tr("Haz clic para iniciar la vista previa", "Click to start preview"),
        )?;
        win.label(STATUS, "", 0)?;
        win.label(201, tr("FUENTES", "SOURCES"), 1)?;
        win.label(202, tr("MEZCLADOR", "AUDIO MIXER"), 1)?;
        win.label(203, tr("DESTINOS", "DESTINATIONS"), 1)?;
        win.label(204, tr("SALIDA", "OUTPUT"), 1)?;
        win.label(205, tr("Pantalla o ventana", "Screen or window"), 0)?;
        win.label(206, tr("Cámara", "Camera"), 0)?;
        win.label(207, tr("Posición", "Position"), 0)?;
        win.label(208, tr("Micrófono", "Microphone"), 0)?;
        win.label(209, tr("Sistema", "System audio"), 0)?;
        win.button(REFRESH, tr("Actualizar", "Refresh"))?;
        win.button(SAVE, tr("Guardar claves", "Save keys"))?;
        win.button(ABOUT, tr("Acerca de", "About"))?;
        win.button(FILES, tr("Grabaciones", "Recordings"))?;
        for id in [LIVE, REC, PREVIEW, MIC_METER, SYSTEM_METER] {
            win.button(id, "")?;
        }
        win.combo(SCREEN, &[], 0)?;
        win.combo(CAMERA, &[], 0)?;
        win.combo(
            CORNER,
            if crate::i18n::is_english() {
                &["Bottom right", "Bottom left", "Top right", "Top left"]
            } else {
                &[
                    "Abajo derecha",
                    "Abajo izquierda",
                    "Arriba derecha",
                    "Arriba izquierda",
                ]
            },
            0,
        )?;
        win.toggle(CURSOR, tr("Cursor", "Cursor"), true)?;
        for id in [MIC, SYSTEM] {
            win.combo(
                id,
                &[tr("Apagado", "Off"), "25%", "50%", "75%", "100%", "125%"],
                0,
            )?;
        }
        win.combo(
            FORMAT,
            &["1080p 60 fps", "1080p 30 fps", "720p 60 fps", "720p 30 fps"],
            0,
        )?;
        win.combo(
            BITRATE,
            &["2500 kbps", "4000 kbps", "6000 kbps", "8000 kbps", "12000 kbps"],
            2,
        )?;
        win.toggle(CPU, tr("Forzar CPU", "Force CPU"), false)?;
        win.label(210, "H.264   ·   AAC 160 kbps   ·   MP4", 0)?;
        let mut saved = std::array::from_fn(|_| zeroize::Zeroizing::new(String::new()));
        let mut stored_keys = [false; 3];
        for i in 0..3 {
            let id = i as i32;
            // Leave room for the connection status on compact desktops.
            let name = match SLOTS[i] {
                Platform::Custom => tr("RTMP propio", "Custom RTMP"),
                platform => platform.label(),
            };
            win.toggle(ENABLED + id, name, false)?;
            win.label(STATE + id, "", 1)?;
            // Some Windows themes do not draw cue banners on password fields.
            win.label(URL_LABEL + id, "URL", 0)?;
            win.input(
                SERVER + id,
                tr("Servidor RTMP o RTMPS", "RTMP or RTMPS server"),
                false,
            )?;
            win.label(KEY_LABEL + id, tr("Clave", "Key"), 0)?;
            win.input(KEY + id, tr("Clave de emisión", "Stream key"), true)?;
            let stored = if cfg!(test) {
                Ok(None)
            } else {
                credentials::read(i)
            };
            if let Err(e) = &stored {
                set(win.get(STATUS), &format!("Credential Manager · {e}"));
            }
            let (server, key) = stored.ok().flatten().unwrap_or_else(|| {
                (
                    zeroize::Zeroizing::new(SLOTS[i].default_server().into()),
                    zeroize::Zeroizing::new(String::new()),
                )
            });
            set_key(win.get(SERVER + id), &server);
            stored_keys[i] = !key.is_empty();
            set_key(win.get(KEY + id), &key);
            saved[i] = server;
        }
        let folder = dirs::video_dir()
            .or_else(dirs::home_dir)
            .context("Videos folder")?
            .join("Midulive");
        let mut app = Self {
            studio: None,
            win,
            targets: Vec::new(),
            cameras: Vec::new(),
            status: Status::default(),
            folder,
            closing: false,
            pending: false,
            saved,
            stored_keys,
        };
        app.refresh();
        app.layout();
        app.update();
        Ok(app)
    }
    fn layout(&self) {
        let w = &self.win;
        let (width, height) = w.size();
        if width < 100 || height < 100 {
            return;
        }
        let side = if width < 1000 { 290 } else { 320 };
        let x = width - side - 20;
        let left = x - 44;
        let bottom = height - 199;
        w.place(200, 20, 9, 94, 29);
        w.place(BADGE, 116, 10, 130, 27);
        w.place(ABOUT, x + side - 100, 10, 100, 28);
        w.place(FILES, x + side - 231, 10, 122, 28);
        let vw = left.min((bottom - 58) * 16 / 9).max(16);
        let vh = vw * 9 / 16;
        for id in [0, EMPTY] {
            w.place(id, 20 + (left - vw) / 2, 45 + (bottom - 58 - vh) / 2, vw, vh);
        }
        let mid = 20 + left * 59 / 100;
        let source_w = mid - 43;
        w.place(201, 20, bottom, 110, 26);
        w.place(REFRESH, 20 + source_w - 105, bottom, 105, 26);
        w.place(205, 20, bottom + 34, 137, 28);
        w.place(SCREEN, 157, bottom + 34, source_w - 137, 300);
        w.place(206, 20, bottom + 70, 137, 28);
        w.place(CAMERA, 157, bottom + 70, source_w - 137, 210);
        w.place(207, 20, bottom + 106, 85, 28);
        w.place(CORNER, 105, bottom + 106, source_w - 175, 170);
        w.place(CURSOR, 20 + source_w - 80, bottom + 106, 80, 28);
        w.place(202, mid, bottom, 140, 26);
        let mixer_width = x - mid - 24;
        for i in 0..2 {
            let y = bottom + 34 + i * 55;
            w.place(208 + i, mid, y, mixer_width - 104, 28);
            w.place(MIC + i, mid + mixer_width - 101, y, 101, 220);
            w.place(MIC_METER + i, mid, y + 34, mixer_width, 5);
        }
        w.place(203, x, 51, 140, 28);
        w.place(SAVE, x + side - 135, 51, 135, 28);
        let step = ((height - 296) / 3).clamp(86, 121);
        for i in 0..3 {
            let y = 86 + i * step;
            w.place(ENABLED + i, x, y, 145, 24);
            w.place(STATE + i, x + 146, y, side - 146, 24);
            w.place(URL_LABEL + i, x, y + 28, 44, 23);
            w.place(KEY_LABEL + i, x, y + 56, 44, 23);
            w.place(SERVER + i, x + 47, y + 28, side - 47, 23);
            w.place(KEY + i, x + 47, y + 56, side - 47, 23);
        }
        let y = 86 + 3 * step;
        w.place(204, x, y, 100, 25);
        w.place(CPU, x + side - 115, y, 115, 25);
        w.place(FORMAT, x, y + 29, side / 2 - 5, 165);
        w.place(BITRATE, x + side / 2 + 5, y + 29, side / 2 - 5, 190);
        w.place(210, x, y + 60, side, 24);
        w.place(PREVIEW, x, height - 117, side, 33);
        w.place(REC, x, height - 78, side, 33);
        w.place(LIVE, x, height - 39, side, 33);
        w.place(SUMMARY, 20, height - 58, left, 24);
        w.place(STATUS, 20, height - 32, left, 25);
    }
    fn refresh(&mut self) {
        self.targets = capture::targets();
        self.cameras = match capture::cameras() {
            Ok(c) => c,
            Err(e) => {
                set(self.win.get(STATUS), &format!("Camera · {e}"));
                Vec::new()
            }
        };
        let screen = self.win.get(SCREEN);
        let cam = self.win.get(CAMERA);
        for h in [screen, cam] {
            msg(h, CB_RESETCONTENT, 0, 0);
            add(h, tr("Ninguna", "None"));
        }
        for (name, _) in &self.targets {
            add(screen, name);
        }
        for (name, _) in &self.cameras {
            add(cam, name);
        }
        select(
            screen,
            usize::from(matches!(self.targets.first(), Some((_, Target::Display(_))))),
        );
        select(cam, 0);
    }
    fn scene(&self) -> Scene {
        let w = &self.win;
        Scene {
            screen: index(w.get(SCREEN)).checked_sub(1).map(|i| self.targets[i].1),
            camera: index(w.get(CAMERA))
                .checked_sub(1)
                .map(|i| self.cameras[i].1.clone()),
            corner: index(w.get(CORNER)),
            cursor: checked(w.get(CURSOR)),
            volumes: [GAIN[index(w.get(MIC))], GAIN[index(w.get(SYSTEM))]],
        }
    }
    fn format(&self) -> Format {
        let (width, height, fps) = PROFILES[index(self.win.get(FORMAT))];
        Format {
            width,
            height,
            fps,
            kbps: RATE[index(self.win.get(BITRATE))],
        }
    }
    fn update(&self) {
        let w = &self.win;
        let preview = self.studio.is_some();
        let s = &self.status;
        let idle = !self.pending && !self.closing;
        let recording = s.rec;
        let live = s.live;
        for id in [REFRESH, FORMAT, BITRATE, CPU] {
            enable(w.get(id), !preview);
        }
        for id in [SCREEN, CAMERA, CURSOR] {
            enable(w.get(id), !live && !recording && idle);
        }
        for i in 0..3 {
            let h = w.get(STATE + i);
            set(h, &s.destinations[i as usize]);
            for id in [ENABLED, SERVER, KEY] {
                enable(w.get(id + i), !live && idle);
            }
        }
        enable(w.get(SAVE), !live && idle);
        enable(w.get(PREVIEW), !recording && !live && idle);
        enable(w.get(REC), idle && (s.ready || recording));
        enable(w.get(LIVE), idle && (s.ready || live));
        for (id, on, off_label, on_label) in [
            (
                PREVIEW,
                preview,
                tr("Vista previa", "Preview"),
                tr("Cerrar vista previa", "Stop preview"),
            ),
            (
                REC,
                recording,
                tr("Iniciar grabación", "Start recording"),
                tr("Detener grabación", "Stop recording"),
            ),
            (
                LIVE,
                live,
                tr("Iniciar emisión", "Start streaming"),
                tr("Detener emisión", "Stop streaming"),
            ),
        ] {
            set(w.get(id), if on { on_label } else { off_label });
            active(w.get(id), on);
        }
        visible(w.get(EMPTY), !preview);
        visible(w.surface, preview);
        meter(w.get(MIC_METER), s.levels[0]);
        meter(w.get(SYSTEM_METER), s.levels[1]);
        let f = self.format();
        let info = if !s.summary.is_empty() {
            s.summary.clone()
        } else {
            format!(
                "{} × {}   ·   {} fps   ·   {} kbps   ·   {}",
                f.width,
                f.height,
                f.fps,
                f.kbps,
                if preview {
                    tr("Vista previa", "Preview")
                } else {
                    tr("Sin emitir", "Offline")
                }
            )
        };
        set(w.get(SUMMARY), &info);
    }
    fn confirm(&self, question: &str) -> bool {
        unsafe {
            MessageBoxW(
                Some(self.win.hwnd),
                &HSTRING::from(question),
                w!("Midulive · Windows BETA"),
                MB_YESNO | MB_ICONQUESTION | MB_DEFBUTTON2,
            ) == IDYES
        }
    }
    fn destination(&self, i: usize) -> Result<Destination> {
        let id = i as i32;
        let server = zeroize::Zeroizing::new(text(self.win.get(SERVER + id)));
        ensure!(
            self.saved[i] == server,
            "{}",
            tr("Revisa el servidor y la clave", "Check server and key")
        );
        let server = server.trim().to_owned();
        let key = zeroize::Zeroizing::new(text(self.win.get(KEY + id)));
        let mut dest = Destination::new(if server == SLOTS[i].default_server() {
            SLOTS[i]
        } else {
            Platform::Custom
        });
        dest.id = i as u64 + 1;
        dest.key = key.trim().to_owned();
        dest.server = server;
        dest.name = SLOTS[i].label().into();
        ensure!(
            dest.is_configured(),
            "{} · {}",
            dest.name,
            tr("Falta el servidor o la clave", "Missing server or key")
        );
        crate::endpoint::validate(&dest.server, &dest.key)?;
        Ok(dest)
    }
    fn action(&mut self, id: i32, notification: u32) -> Result<()> {
        let w = &self.win;
        if (SERVER..SERVER + 3).contains(&id) && notification == EN_CHANGE {
            let slot = (id - SERVER) as usize;
            let server = zeroize::Zeroizing::new(text(w.get(id)));
            if self.saved[slot] != server {
                set_key(w.get(KEY + slot as i32), "");
                self.saved[slot] = server;
            }
            return Ok(());
        }
        if self.closing {
            return Ok(());
        }
        match id {
            ABOUT if notification == 0 => {
                let message = format!(
                    "Midulive {}  ·  Windows x64 BETA\n\nBased on Midulive by midudev (https://github.com/midudev/midulive)\n\nGPL-3.0-only  ·  LICENSE + NOTICE.md\n\n{}",
                    env!("CARGO_PKG_VERSION"),
                    tr(
                        "Haz una grabación de prueba antes del directo.",
                        "Record a test before going live."
                    )
                );
                unsafe {
                    MessageBoxW(
                        Some(w.hwnd),
                        &HSTRING::from(message),
                        w!("Midulive · Windows BETA"),
                        MB_OK,
                    );
                }
            }
            REFRESH if notification == 0 && self.studio.is_none() => self.refresh(),
            FILES if notification == 0 => {
                std::fs::create_dir_all(&self.folder)?;
                let folder = HSTRING::from(self.folder.as_os_str());
                let mut info = windows::Win32::UI::Shell::SHELLEXECUTEINFOW {
                    cbSize: std::mem::size_of::<windows::Win32::UI::Shell::SHELLEXECUTEINFOW>() as u32,
                    fMask: windows::Win32::UI::Shell::SEE_MASK_CLASSNAME,
                    hwnd: w.hwnd,
                    lpVerb: w!("open"),
                    lpFile: PCWSTR(folder.as_ptr()),
                    lpClass: w!("Folder"),
                    nShow: SW_SHOWNORMAL.0,
                    ..Default::default()
                };
                unsafe { windows::Win32::UI::Shell::ShellExecuteExW(&mut info) }.map_err(|_| {
                    anyhow::anyhow!(tr("No se pudo abrir la carpeta", "Could not open folder"))
                })?;
            }
            SAVE if notification == 0 => {
                for i in 0..3 {
                    if !zeroize::Zeroizing::new(text(w.get(KEY + i))).trim().is_empty() {
                        self.destination(i as usize)?;
                    }
                }
                for i in 0..3 {
                    let key = zeroize::Zeroizing::new(text(w.get(KEY + i)));
                    if key.trim().is_empty() && !self.stored_keys[i as usize] {
                        continue;
                    }
                    credentials::save(i as usize, self.saved[i as usize].trim(), key.trim())?;
                    self.stored_keys[i as usize] = !key.trim().is_empty();
                }
                set(
                    w.get(STATUS),
                    tr(
                        "Destinos guardados en el Administrador de credenciales",
                        "Destinations saved in Credential Manager",
                    ),
                );
            }
            EMPTY if self.studio.is_some() => return Ok(()),
            PREVIEW | EMPTY if notification == 0 && !self.pending => {
                if let Some(worker) = &self.studio {
                    if !self.status.rec && !self.status.live {
                        self.pending = true;
                        worker.send(Command::Stop);
                    }
                } else {
                    let scene = self.scene();
                    ensure!(
                        scene.screen.is_some() || scene.camera.is_some(),
                        "{}",
                        tr("Elige una pantalla o cámara", "Choose a screen or camera")
                    );
                    set(w.get(STATUS), tr("Iniciando captura…", "Starting capture…"));
                    ensure!(unsafe { SetTimer(Some(w.hwnd), 1, 100, None) } != 0, "UI timer");
                    self.studio = Some(Studio::start(
                        w.surface,
                        self.format(),
                        scene,
                        checked(w.get(CPU)),
                    )?);
                }
            }
            LIVE | REC if notification == 0 && !self.pending => {
                let cmd = if id == REC {
                    if self.status.rec {
                        Command::StopRecord
                    } else {
                        Command::Record(self.folder.to_string_lossy().into_owned())
                    }
                } else if self.status.live {
                    Command::StopStream
                } else {
                    let mut destinations = Vec::new();
                    for i in 0..3 {
                        if checked(w.get(ENABLED + i)) {
                            destinations.push(self.destination(i as usize)?);
                        }
                    }
                    ensure!(
                        !destinations.is_empty(),
                        "{}",
                        tr("Activa al menos un destino", "Enable at least one destination")
                    );
                    let names = destinations
                        .iter()
                        .map(|d| {
                            let url = crate::endpoint::validate(&d.server, &d.key)?;
                            let protocol = if url.tls {
                                "RTMPS"
                            } else {
                                tr("RTMP sin cifrar", "Unencrypted RTMP")
                            };
                            Ok(format!("{}  ·  {}:{}  ·  {protocol}", d.name, url.host, url.port))
                        })
                        .collect::<Result<Vec<_>>>()?
                        .join("\n");
                    if !self.confirm(&format!(
                        "{}\n\n{names}",
                        tr("¿Empezar el directo ahora?", "Start streaming now?")
                    )) {
                        return Ok(());
                    }
                    Command::Stream(destinations)
                };
                if let Some(s) = &self.studio {
                    self.pending = true;
                    set(w.get(STATUS), tr("Procesando…", "Working…"));
                    s.send(cmd);
                }
            }
            SCREEN | CAMERA | CORNER | MIC | SYSTEM if notification == CBN_SELCHANGE => {
                if let Some(s) = &self.studio {
                    s.send(Command::Scene(self.scene()));
                }
            }
            CURSOR if notification == 0 => {
                if let Some(s) = &self.studio {
                    s.send(Command::Scene(self.scene()));
                }
            }
            FORMAT | BITRATE if notification == CBN_SELCHANGE => {}
            _ => return Ok(()),
        }
        self.update();
        Ok(())
    }

    fn poll(&mut self) -> bool {
        if self.studio.is_none() {
            return false;
        }
        let w = &self.win;
        let mut changed = false;
        while let Some(worker) = &self.studio {
            match worker.rx.try_recv() {
                Ok(Event::Status(s)) => {
                    if s.acknowledged {
                        self.pending = false;
                    }
                    let message = text(w.get(STATUS));
                    if (s.ready && message == tr("Iniciando captura…", "Starting capture…"))
                        || (s.acknowledged && message == tr("Procesando…", "Working…"))
                    {
                        set(w.get(STATUS), "");
                    }
                    self.status = s;
                    changed = true;
                }
                Ok(Event::Notice(e)) => {
                    changed = true;
                    set(w.get(STATUS), &e);
                    unsafe {
                        MessageBoxW(
                            Some(w.hwnd),
                            &HSTRING::from(e),
                            w!("Midulive · Windows BETA"),
                            MB_ICONWARNING | MB_OK,
                        );
                    }
                }
                Ok(Event::AudioLost(i, reason)) => {
                    select(w.get(MIC + i as i32), 0);
                    let source = if i == 0 {
                        tr("Micrófono", "Microphone")
                    } else {
                        tr("Audio del sistema", "System audio")
                    };
                    let notice = trf!(
                        "{source} desactivado. Comprueba el dispositivo y vuelve a activarlo.",
                        "{source} disabled. Check the device and turn it on again."
                    );
                    set(w.get(STATUS), &notice);
                    unsafe {
                        MessageBoxW(
                            Some(w.hwnd),
                            &HSTRING::from(format!("{notice}\n\nWASAPI · {reason}")),
                            w!("Midulive · Windows BETA"),
                            MB_ICONWARNING | MB_OK,
                        );
                    }
                }
                Ok(Event::Saved(path)) => {
                    let name = path.file_name().unwrap_or_default().to_string_lossy();
                    set(
                        w.get(STATUS),
                        &trf!(
                            "Guardado en Vídeos\\Midulive · {name}",
                            "Saved to Videos\\Midulive · {name}"
                        ),
                    );
                }
                Ok(Event::End) | Err(crossbeam_channel::TryRecvError::Disconnected) => {
                    self.studio = None;
                    unsafe {
                        let _ = KillTimer(Some(w.hwnd), 1);
                    }
                    self.status = Status::default();
                    self.pending = false;
                    if text(w.get(STATUS)) == tr("Iniciando captura…", "Starting capture…") {
                        set(w.get(STATUS), "");
                    }
                    changed = true;
                    if self.closing {
                        return true;
                    }
                    break;
                }
                Err(crossbeam_channel::TryRecvError::Empty) => break,
            }
        }
        if changed {
            self.update();
        }
        false
    }
}
pub fn run() -> Result<()> {
    let mut app = App::new()?;
    let hwnd = app.win.hwnd;
    unsafe {
        let _ = ShowWindow(hwnd, SW_SHOW);
        let mut message = MSG::default();
        loop {
            let result = GetMessageW(&mut message, None, 0, 0).0;
            ensure!(result != -1, "GetMessage");
            if result == 0 {
                break;
            }
            if message.hwnd == hwnd {
                match message.message {
                    EXIT => {
                        if app.closing {
                            continue;
                        }
                        if (app.status.live || app.status.rec || app.pending)
                            && !app.confirm(tr(
                                "¿Detener las salidas y cerrar Midulive?",
                                "Stop all outputs and close Midulive?",
                            ))
                        {
                            continue;
                        }
                        if let Some(s) = &app.studio {
                            app.closing = true;
                            s.send(Command::Stop);
                            set(app.win.get(STATUS), tr("Cerrando salidas…", "Closing outputs…"));
                            app.update();
                            continue;
                        }
                        break;
                    }
                    ACTION => {
                        let code = message.wParam.0;
                        if let Err(err) = app.action((code & 65535) as i32, (code >> 16) as u32) {
                            MessageBoxW(
                                Some(hwnd),
                                &HSTRING::from(format!("{err:#}")),
                                w!("Midulive · Windows BETA"),
                                MB_ICONWARNING | MB_OK,
                            );
                        }
                        continue;
                    }
                    RESIZE => {
                        app.layout();
                        continue;
                    }
                    WM_TIMER => {
                        if app.poll() {
                            break;
                        }
                        continue;
                    }
                    _ => {}
                }
            }
            if !IsDialogMessageW(hwnd, &message).as_bool() {
                let _ = TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        }
    }
    Ok(())
}

/// Render the empty studio into a memory DC. This test never loads credentials,
/// starts capture, reads desktop pixels or changes the release app's privacy mode.
#[test]
#[ignore = "Desktop layout check, run separately from media tests"]
fn studio_layout() -> Result<()> {
    use windows::Win32::{Foundation::RECT, Graphics::Gdi::*};
    let _com = crate::mf::Apartment::new()?;
    let _media = crate::mf::Media::start()?;
    let app = App::new()?;
    let window = app.win.hwnd;
    unsafe {
        SetWindowDisplayAffinity(window, WDA_NONE)?;
        let _ = ShowWindow(window, SW_SHOW);
        let _ = UpdateWindow(window);
        let mut r = RECT::default();
        GetWindowRect(window, &mut r)?;
        let (w, h) = (r.right - r.left, r.bottom - r.top);
        let screen = GetDC(Some(window));
        let mem = CreateCompatibleDC(Some(screen));
        let bitmap = CreateCompatibleBitmap(screen, w, h);
        let previous = SelectObject(mem, bitmap.into());
        msg(
            window,
            WM_PRINT,
            mem.0 as usize,
            (PRF_CLIENT | PRF_CHILDREN | PRF_ERASEBKGND | PRF_NONCLIENT) as isize,
        );
        SelectObject(mem, previous);
        let mut info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: 40,
                biWidth: w,
                biHeight: h,
                biPlanes: 1,
                biBitCount: 32,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut data = vec![0u8; 54 + (w * h * 4) as usize];
        let lines = GetDIBits(
            mem,
            bitmap,
            0,
            h as u32,
            Some(data[54..].as_mut_ptr().cast()),
            &mut info,
            DIB_RGB_COLORS,
        );
        let _ = DeleteObject(bitmap.into());
        let _ = DeleteDC(mem);
        ReleaseDC(Some(window), screen);
        assert_eq!(lines, h);
        let length = data.len() as u32;
        data[..2].copy_from_slice(b"BM");
        data[2..6].copy_from_slice(&length.to_le_bytes());
        data[10] = 54;
        data[14] = 40;
        data[18..22].copy_from_slice(&w.to_le_bytes());
        data[22..26].copy_from_slice(&h.to_le_bytes());
        data[26] = 1;
        data[28] = 32;
        assert!(data[54..].as_chunks::<4>().0.iter().any(|pixel| pixel[1] > 150));
        std::fs::create_dir_all("target")?;
        std::fs::write("target/studio.bmp", data)?;
    }
    Ok(())
}
