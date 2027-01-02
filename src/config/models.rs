//! Perfil, cuentas vinculadas y operaciones sobre el modelo.

use super::*;
use crate::i18n::tr;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// Si el perfil o sus credenciales no se pudieron cargar, ni sus clones de
    /// autoguardado deben reemplazarlo aunque se recupere el acceso al disco.
    #[serde(skip)]
    pub read_only: bool,
    /// Los clones de una sesión que arrancó sin perfil sólo pueden reemplazar
    /// el archivo una vez que la propia sesión lo haya creado.
    #[serde(skip)]
    pub(crate) first_run: Option<u64>,
    pub video: VideoSettings,
    /// Lienzo vertical simultáneo (TikTok, Instagram, Shorts).
    pub vertical: VerticalSettings,
    pub transition: TransitionSettings,
    pub output: OutputSettings,
    pub audio: AudioSettings,
    pub destinations: Vec<Destination>,
    pub scenes: Vec<Scene>,
    pub active_scene: u64,
    pub ui: UiSettings,
    /// Cuenta de Twitch conectada con «Conectar con Twitch».
    pub twitch: Option<TwitchAccount>,
    /// Canal de YouTube conectado con «Conectar con YouTube».
    pub youtube: Option<YouTubeAccount>,
    /// Cliente OAuth de Google con el que se inicia sesión en YouTube.
    pub youtube_client: YouTubeClient,
    /// Botones extra del ratón asignados en Ajustes → Ratón. Funcionan aunque
    /// la app esté en segundo plano (con el permiso de Accesibilidad).
    pub mouse_buttons: Vec<MouseBinding>,
    /// Los avisos de macOS no salen en las capturas de pantalla ni en el audio
    /// del sistema (Ajustes → General). Activado por defecto.
    pub hide_notifications: bool,
    /// Buscar versiones nuevas al abrir la app y cada pocas horas (Ajustes →
    /// General). Activado por defecto; sólo se instalan al pedirlo.
    pub check_updates: bool,
    /// Última versión de Midulive que abrió este perfil. Al abrirlo una más
    /// nueva, enseña las novedades de las que hay en medio.
    #[serde(default = "version_before_whats_new")]
    pub last_version: String,
}

/// Un perfil guardado sin `last_version` viene de una versión que todavía no
/// lo anotaba: la 0.4.0 o una anterior.
fn version_before_whats_new() -> String {
    "0.4.0".into()
}

/// Un botón extra del ratón y lo que hace.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MouseBinding {
    /// `buttonNumber` de macOS: 2 es la rueda, 3 y 4 los laterales.
    pub button: i64,
    pub action: MouseAction,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MouseAction {
    NextScene,
    PreviousScene,
    /// La escena que estaba en pantalla antes de la actual: pulsando otra vez, se alterna.
    LastScene,
    /// Una escena concreta, por su id.
    Scene(u64),
    ToggleMic,
    ToggleSystemAudio,
    /// Inicia o pausa las cuentas atrás de la escena activa.
    ToggleCountdowns,
    ClearChatHighlight,
}

/// Cliente OAuth «App de escritorio» de Google Cloud, pegado en Ajustes → Emisión.
#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct YouTubeClient {
    #[serde(default)]
    pub id: String,
    #[serde(default, skip_serializing)]
    pub secret: String,
}

impl std::fmt::Debug for YouTubeClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("YouTubeClient").field("id", &self.id).finish_non_exhaustive()
    }
}

impl Drop for YouTubeClient {
    fn drop(&mut self) {
        zeroize::Zeroize::zeroize(&mut self.secret);
    }
}

/// Sesión de YouTube (OAuth de Google). Los tokens viven en el llavero.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct YouTubeAccount {
    #[serde(default)]
    pub handle: String,
    pub channel_id: String,
    pub title: String,
    #[serde(default, skip_serializing)]
    pub access_token: String,
    #[serde(default, skip_serializing)]
    pub refresh_token: String,
}

impl std::fmt::Debug for YouTubeAccount {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("YouTubeAccount")
            .field("handle", &self.handle)
            .field("channel_id", &self.channel_id)
            .field("title", &self.title)
            .finish_non_exhaustive()
    }
}

impl Drop for YouTubeAccount {
    fn drop(&mut self) {
        use zeroize::Zeroize;
        self.access_token.zeroize();
        self.refresh_token.zeroize();
    }
}

/// Copia en una cuenta los tokens OAuth renovados. `false` si ya eran esos:
/// no hace falta volver a guardar la configuración.
fn replace_tokens(access_token: &mut String, refresh_token: &mut String, access: String, refresh: String) -> bool {
    if *access_token == access && *refresh_token == refresh {
        return false;
    }
    *access_token = access;
    *refresh_token = refresh;
    true
}

impl YouTubeAccount {
    /// Guarda los tokens renovados; `false` si no cambiaron.
    pub fn store_tokens(&mut self, access: String, refresh: String) -> bool {
        replace_tokens(&mut self.access_token, &mut self.refresh_token, access, refresh)
    }

    /// Página de YouTube Studio donde se prepara el directo de este canal.
    pub fn live_page(&self) -> Option<String> {
        let id = self.channel_id.trim();
        let valid = !id.is_empty() && id.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'));
        valid.then(|| format!("https://studio.youtube.com/channel/{id}/livestreaming"))
    }
}

/// Sesión de Twitch (OAuth, flujo de código de dispositivo). Los tokens viven en el llavero.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct TwitchAccount {
    pub user_id: String,
    pub login: String,
    pub display_name: String,
    #[serde(default, skip_serializing)]
    pub access_token: String,
    #[serde(default, skip_serializing)]
    pub refresh_token: String,
}

impl std::fmt::Debug for TwitchAccount {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TwitchAccount")
            .field("user_id", &self.user_id)
            .field("login", &self.login)
            .field("display_name", &self.display_name)
            .finish_non_exhaustive()
    }
}

impl Drop for TwitchAccount {
    fn drop(&mut self) {
        use zeroize::Zeroize;
        self.access_token.zeroize();
        self.refresh_token.zeroize();
    }
}

impl TwitchAccount {
    /// Guarda los tokens renovados; `false` si no cambiaron.
    pub fn store_tokens(&mut self, access: String, refresh: String) -> bool {
        replace_tokens(&mut self.access_token, &mut self.refresh_token, access, refresh)
    }
}

/// Preferencias de la ventana que se recuerdan entre sesiones.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct UiSettings {
    /// Anchos (px) de las columnas del panel inferior, de izquierda a derecha.
    /// Vacío: los anchos por defecto.
    pub dock_columns: Vec<f32>,
    /// Altura (px) del panel inferior, sin la barra de estado. 0: la de por defecto.
    pub dock_height: f32,
    /// Panel lateral de Twitch (chat e información del stream) visible.
    pub twitch_panel: bool,
    /// Pasos del 10 % que se ha agrandado (o reducido) la letra del chat.
    pub chat_zoom: i32,
    /// Insignias de Twitch (suscriptor, moderador…) junto a cada mensaje del chat.
    pub twitch_badges: bool,
    /// Lienzos ocultos en el preview cuando hay lienzo vertical (siempre se ve alguno).
    pub hidden_canvases: Vec<Canvas>,
    /// Idioma de la interfaz.
    pub language: crate::i18n::Language,
}

impl Default for Config {
    fn default() -> Self {
        let scene = Scene::new(tr("Escena", "Scene"));
        let active_scene = scene.id;
        Self {
            read_only: false,
            first_run: None,
            video: VideoSettings::default(),
            vertical: VerticalSettings::default(),
            transition: TransitionSettings::default(),
            output: OutputSettings::default(),
            audio: AudioSettings::default(),
            destinations: Platform::ALL
                .iter()
                .filter(|p| **p != Platform::Custom)
                .map(|p| Destination::new(*p))
                .collect(),
            scenes: vec![scene],
            active_scene,
            ui: UiSettings::default(),
            twitch: None,
            youtube: None,
            youtube_client: YouTubeClient::default(),
            mouse_buttons: Vec::new(),
            hide_notifications: true,
            check_updates: true,
            // Un perfil nuevo no tiene novedades que contar.
            last_version: env!("CARGO_PKG_VERSION").into(),
        }
    }
}

impl Config {
    /// Vincula servidor y clave en una sola operación, también al revalidar
    /// una sesión antigua. Los destinos RTMP manuales siguen siendo independientes.
    pub fn set_twitch_key(&mut self, key: String, enable: bool) -> bool {
        let primary = self.primary_destination(Platform::Twitch).map(|d| d.id);
        let index = self.destinations.iter()
            .position(|d| d.platform == Platform::Twitch && Some(d.id) == primary)
            .unwrap_or_else(|| {
                self.destinations.push(Destination::new(Platform::Twitch));
                self.destinations.len() - 1
            });
        let dest = &mut self.destinations[index];
        let server = Platform::Twitch.default_server();
        let changed = dest.server != server || dest.key != key || (enable && !dest.enabled);
        dest.server = server.into();
        dest.key = key;
        dest.enabled |= enable;
        changed
    }

    pub fn active_scene(&self) -> &Scene {
        self.scenes.iter().find(|s| s.id == self.active_scene).unwrap_or(&self.scenes[0])
    }

    pub fn active_scene_mut(&mut self) -> &mut Scene {
        let id = self.active_scene;
        let idx = self.scenes.iter().position(|s| s.id == id).unwrap_or(0);
        &mut self.scenes[idx]
    }

    /// Tamaño de un lienzo.
    pub fn canvas_size(&self, canvas: Canvas) -> (u32, u32) {
        match canvas {
            Canvas::Main => (self.video.width, self.video.height),
            Canvas::Vertical => (self.vertical.width, self.vertical.height),
        }
    }

    /// Cambia el tamaño de un lienzo y adapta todas las escenas. Devuelve el
    /// cambio, para aplicarlo a lo que se guarde fuera de ellas.
    pub fn resize_canvas(&mut self, canvas: Canvas, (width, height): (u32, u32)) -> Option<CanvasResize> {
        let old = self.canvas_size(canvas);
        if old == (width, height) {
            return None;
        }
        let layouts = self.scenes.iter().flat_map(|scene| &scene.sources).map(|source| source.layout(canvas));
        let resize = CanvasResize::new(canvas, old, (width, height), layouts);
        for source in self.scenes.iter_mut().flat_map(|scene| &mut scene.sources) {
            resize.apply(source);
        }
        match canvas {
            Canvas::Main => (self.video.width, self.video.height) = (width, height),
            Canvas::Vertical => (self.vertical.width, self.vertical.height) = (width, height),
        }
        Some(resize)
    }

    /// Destino principal de una plataforma, al que se vincula su cuenta: el
    /// primero en horizontal o, si no hay, el primero.
    pub fn primary_destination(&self, platform: Platform) -> Option<&Destination> {
        let mut of_platform = self.destinations.iter().filter(|d| d.platform == platform);
        let first = of_platform.clone().next();
        of_platform.find(|d| d.canvas == Canvas::Main).or(first)
    }

    /// Añade, desactivada, una segunda señal de `platform` para el lienzo vertical.
    pub fn add_vertical_destination(&mut self, platform: Platform) -> Destination {
        let mut dest = Destination::new(platform);
        dest.name = format!("{} vertical", platform.label());
        dest.canvas = Canvas::Vertical;
        // Justo detrás de los de su plataforma, para que se vean juntos.
        let at = self.destinations.iter().rposition(|d| d.platform == platform).map_or(self.destinations.len(), |ix| ix + 1);
        self.destinations.insert(at, dest.clone());
        dest
    }

    /// Lienzo que recibe un destino: con el vertical desactivado, todos el principal.
    pub fn dest_canvas(&self, dest: &Destination) -> Canvas {
        if self.vertical.enabled { dest.canvas } else { Canvas::Main }
    }

    /// Bitrate de vídeo de un lienzo.
    pub fn canvas_bitrate(&self, canvas: Canvas) -> u32 {
        match canvas {
            Canvas::Main => self.output.video_bitrate_kbps,
            Canvas::Vertical => self.vertical.bitrate_kbps,
        }
    }

    /// Bitrate con el que se emite un lienzo: el suyo, sin pasar del máximo de
    /// ninguno de sus destinos activos (todos reciben el mismo vídeo y Kick, por
    /// ejemplo, puede cortar la emisión si lo supera).
    pub fn stream_bitrate(&self, canvas: Canvas) -> u32 {
        let destinations = self.destinations.iter()
            .filter(|d| d.enabled && d.is_configured() && !d.uses_enhanced(self) && self.dest_canvas(d) == canvas);
        Destination::bitrate_target(self.canvas_bitrate(canvas), None, destinations)
    }

    /// Con el lienzo vertical activo, da a cada fuente sin disposición vertical
    /// la del lienzo principal encajada en el vertical.
    pub fn ensure_vertical_layouts(&mut self) {
        if !self.vertical.enabled {
            return;
        }
        let (main, vertical) = (self.canvas_size(Canvas::Main), self.canvas_size(Canvas::Vertical));
        for source in self.scenes.iter_mut().flat_map(|s| s.sources.iter_mut()) {
            if source.vertical.is_none() {
                source.vertical = Some(source.layout(Canvas::Main).mapped(main, vertical));
            }
        }
    }

    /// Alguna escena tiene fuentes que sólo salen en Twitch.
    pub fn has_twitch_only_sources(&self) -> bool {
        self.scenes.iter().flat_map(|s| &s.sources).any(|s| s.kind.twitch_only())
    }

    /// Fuente nueva con su disposición por defecto en cada lienzo.
    pub fn new_source(&self, name: impl Into<String>, kind: SourceKind) -> Source {
        let mut source = Source::new(name, kind.clone(), self.canvas_size(Canvas::Main));
        if self.vertical.enabled {
            let vertical = Source::new("", kind, self.canvas_size(Canvas::Vertical));
            source.vertical = Some(vertical.layout(Canvas::Main));
        }
        source
    }
}
