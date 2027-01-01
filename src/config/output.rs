//! Plataformas, destinos y ajustes de vídeo, audio y grabación.

use super::{Config, new_id};
use crate::i18n::tr;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Hash)]
pub enum Platform {
    YouTube,
    Twitch,
    Kick,
    Instagram,
    TikTok,
    X,
    Facebook,
    LinkedIn,
    Custom,
}

impl Platform {
    pub const ALL: [Platform; 9] = [
        Platform::YouTube,
        Platform::Twitch,
        Platform::Kick,
        Platform::Instagram,
        Platform::TikTok,
        Platform::X,
        Platform::Facebook,
        Platform::LinkedIn,
        Platform::Custom,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Platform::YouTube => "YouTube",
            Platform::Twitch => "Twitch",
            Platform::Kick => "Kick",
            Platform::Instagram => "Instagram",
            Platform::TikTok => "TikTok",
            Platform::X => "X",
            Platform::Facebook => "Facebook",
            Platform::LinkedIn => "LinkedIn",
            Platform::Custom => tr("RTMP personalizado", "Custom RTMP"),
        }
    }

    /// Servidor de ingesta por defecto. Vacío = el usuario debe pegarlo.
    pub fn default_server(self) -> &'static str {
        match self {
            Platform::YouTube => "rtmps://a.rtmps.youtube.com:443/live2",
            Platform::Twitch => "rtmps://live.twitch.tv:443/app",
            Platform::Kick => "rtmps://fa723fc1b171.global-contribute.live-video.net:443/app",
            Platform::Instagram => "rtmps://live-upload.instagram.com:443/rtmp",
            Platform::TikTok => "",
            Platform::X => "rtmps://va.pscp.tv:443/x",
            // Sólo acepta RTMPS: por RTMP sin cifrar rechaza la conexión.
            Platform::Facebook => "rtmps://live-api-s.facebook.com:443/rtmp",
            // Cada evento tiene su propio servidor.
            Platform::LinkedIn => "",
            Platform::Custom => "",
        }
    }

    pub fn hint(self) -> &'static str {
        match self {
            Platform::YouTube => tr(
                "YouTube Studio → Emitir en directo → Clave de emisión",
                "YouTube Studio → Go live → Stream key",
            ),
            Platform::Twitch => tr(
                "Panel de control del creador → Configuración → Emisión",
                "Creator Dashboard → Settings → Stream",
            ),
            Platform::Kick => "Dashboard → Settings → Stream URL & Key",
            Platform::Instagram => tr(
                "Instagram web → Crear → Vídeo en directo → Clave de stream",
                "Instagram web → Create → Live video → Stream key",
            ),
            Platform::TikTok => tr(
                "TikTok LIVE Studio / LIVE Producer → URL del servidor y clave (requiere acceso RTMP)",
                "TikTok LIVE Studio / LIVE Producer → Server URL and key (requires RTMP access)",
            ),
            Platform::X => tr(
                "Media Studio → Producer → Sources → RTMP (requiere Premium)",
                "Media Studio → Producer → Sources → RTMP (requires Premium)",
            ),
            Platform::Facebook => tr(
                "Live Producer → Software de streaming → Clave de transmisión",
                "Live Producer → Streaming software → Stream key",
            ),
            Platform::LinkedIn => tr(
                "LinkedIn → Eventos → tu evento → Media Studio → URL de ingesta y clave (cambian con cada evento)",
                "LinkedIn → Events → your event → Media Studio → Ingest URL and stream key (they change with each event)",
            ),
            Platform::Custom => tr("Cualquier servidor RTMP o RTMPS", "Any RTMP or RTMPS server"),
        }
    }

    /// Página web donde se prepara el directo.
    pub fn live_page(self) -> Option<&'static str> {
        match self {
            // Con sesión iniciada se usa `YouTubeAccount::live_page`.
            Platform::YouTube => Some("https://studio.youtube.com/"),
            // Con sesión iniciada se usa `User::edit_stream_info_url`.
            Platform::Twitch => Some("https://dashboard.twitch.tv/stream-manager"),
            Platform::Kick => Some("https://dashboard.kick.com/stream"),
            // Sin enlace directo a Live Producer: Crear → Vídeo en directo.
            Platform::Instagram => Some("https://www.instagram.com/"),
            Platform::TikTok => Some("https://livecenter.tiktok.com/producer"),
            Platform::X => Some("https://x.com/i/live-studio"),
            Platform::Facebook => Some("https://www.facebook.com/live/producer"),
            Platform::LinkedIn => Some("https://www.linkedin.com/events-admin/?ownerType=member"),
            Platform::Custom => None,
        }
    }

    /// Bitrate de vídeo máximo recomendado (kbps).
    pub fn max_bitrate_kbps(self) -> u32 {
        match self {
            Platform::YouTube => 51_000,
            Platform::Twitch => 8_500,
            Platform::Kick => 8_000,
            Platform::Instagram => 6_000,
            Platform::TikTok => 6_000,
            Platform::X => 12_000,
            // Lo que recomienda Facebook para 1080p a 60 fps.
            Platform::Facebook => 9_000,
            Platform::LinkedIn => 6_000,
            Platform::Custom => u32::MAX,
        }
    }

    /// Frecuencia del audio (Hz) que espera la plataforma. Instagram documenta
    /// 44,1 kHz; a 48 kHz la voz puede sonar más grave y lenta.
    pub fn audio_rate(self) -> u32 {
        match self {
            Platform::Instagram => 44_100,
            _ => 48_000,
        }
    }

    pub fn supports_hevc(self) -> bool {
        matches!(self, Platform::YouTube | Platform::Custom)
    }

    /// Formato que admite la plataforma, si este vídeo se sale de él (`None`:
    /// lo acepta). LinkedIn puede rechazar la señal que no lo cumple.
    pub fn video_limits_exceeded(self, (width, height): (u32, u32), fps: u32) -> Option<&'static str> {
        let fits = match self {
            Platform::LinkedIn => width * 9 == height * 16 && height <= 1080 && fps <= 30,
            _ => true,
        };
        (!fits).then(|| tr("16:9, hasta 1080p y 30 fps", "16:9, up to 1080p and 30 fps"))
    }

    /// Plataformas pensadas para vídeo vertical.
    pub fn is_vertical(self) -> bool {
        matches!(self, Platform::Instagram | Platform::TikTok)
    }
}

/// Lienzo de salida: el principal (horizontal) o el vertical opcional, que se
/// compone y codifica aparte con sus propias posiciones de fuentes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Canvas {
    #[default]
    Main,
    Vertical,
}

impl Canvas {
    pub const ALL: [Canvas; 2] = [Canvas::Main, Canvas::Vertical];

    pub fn label(self) -> &'static str {
        match self {
            Canvas::Main => "Horizontal",
            Canvas::Vertical => "Vertical",
        }
    }
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct Destination {
    pub id: u64,
    pub platform: Platform,
    pub name: String,
    pub enabled: bool,
    pub server: String,
    #[serde(default, skip_serializing)]
    pub key: String,
    /// Lienzo que recibe (sólo cuenta con el lienzo vertical activado).
    #[serde(default)]
    pub canvas: Canvas,
    /// Twitch Enhanced Broadcasting: Midulive codifica las calidades que pide
    /// Twitch y las envía juntas por una sola conexión.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub enhanced: bool,
    /// Con Enhanced Broadcasting, envía también el lienzo vertical (Dual Format).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub enhanced_vertical: bool,
    /// Twitch: modo prueba (`bandwidthtest`). Twitch recibe la emisión pero no
    /// la publica ni avisa a los seguidores.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub bandwidth_test: bool,
}

#[cfg(not(any(windows, target_os = "linux")))]
impl std::fmt::Debug for Destination {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Destination")
            .field("id", &self.id)
            .field("platform", &self.platform)
            .field("name", &self.name)
            .field("enabled", &self.enabled)
            .field("canvas", &self.canvas)
            .field("enhanced", &self.enhanced)
            .field("enhanced_vertical", &self.enhanced_vertical)
            .field("bandwidth_test", &self.bandwidth_test)
            .finish_non_exhaustive()
    }
}

#[cfg(not(any(windows, target_os = "linux")))]
impl Drop for Destination {
    fn drop(&mut self) {
        use zeroize::Zeroize;
        self.key.zeroize();
        self.server.zeroize();
    }
}

impl Destination {
    pub fn new(platform: Platform) -> Self {
        Self {
            id: new_id(),
            platform,
            name: platform.label().to_string(),
            enabled: false,
            server: platform.default_server().to_string(),
            key: String::new(),
            canvas: if platform.is_vertical() { Canvas::Vertical } else { Canvas::Main },
            enhanced: false,
            enhanced_vertical: false,
            bandwidth_test: false,
        }
    }

    /// El mismo techo para la previsión de Ajustes, el arranque y los cambios
    /// de destinos en caliente. El regulador puede emitir por debajo de él.
    pub fn bitrate_target<'a>(
        configured: u32,
        active_limit: Option<u32>,
        incoming: impl IntoIterator<Item = &'a Self>,
    ) -> u32 {
        incoming.into_iter().map(|d| d.platform.max_bitrate_kbps()).chain(active_limit).fold(configured, u32::min)
    }

    /// Emisión de prueba de Twitch: no sale en directo.
    pub fn test_mode(&self) -> bool {
        self.platform == Platform::Twitch && self.bandwidth_test
    }

    /// El destino tal como se conecta: en modo prueba, la clave lleva
    /// `bandwidthtest=true` (también con Enhanced Broadcasting).
    pub fn for_stream(&self) -> Destination {
        let mut dest = self.clone();
        if self.test_mode() {
            // Una clave pegada con bandwidthtest=false no puede convertir
            // una prueba en una emisión pública.
            let key = self.key.trim();
            let (base, query) = key.split_once('?').unwrap_or((key, ""));
            let mut params: Vec<_> = query.split('&')
                .filter(|p| !p.is_empty() && p.split('=').next() != Some("bandwidthtest"))
                .collect();
            params.push("bandwidthtest=true");
            dest.key = format!("{base}?{}", params.join("&"));
        }
        dest
    }

    /// Usa Enhanced Broadcasting (sólo Twitch, en el lienzo principal).
    pub fn uses_enhanced(&self, config: &Config) -> bool {
        self.platform == Platform::Twitch && self.enhanced && config.dest_canvas(self) == Canvas::Main
    }

    pub fn is_configured(&self) -> bool {
        !self.server.trim().is_empty() && !self.key.trim().is_empty()
    }

    /// Puesto a propósito en el lienzo vertical sin que su plataforma lo sea
    /// (una segunda señal de YouTube, por ejemplo): sólo tiene sentido con el
    /// lienzo vertical activo, que se enciende y apaga con él.
    pub fn needs_vertical(&self) -> bool {
        self.canvas == Canvas::Vertical && !self.platform.is_vertical()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum EncoderKind {
    /// H.264 por hardware (VideoToolbox, Apple Silicon / Intel QSV).
    H264Hardware,
    /// H.264 por software (VideoToolbox, sin aceleración).
    H264Software,
    /// HEVC por hardware (Enhanced RTMP; sólo algunas plataformas).
    HevcHardware,
}

impl EncoderKind {
    pub const ALL: [EncoderKind; 3] =
        [EncoderKind::H264Hardware, EncoderKind::H264Software, EncoderKind::HevcHardware];

    pub fn label(self) -> &'static str {
        match self {
            EncoderKind::H264Hardware => "Apple VT H.264 (hardware)",
            EncoderKind::H264Software => "Apple VT H.264 (software)",
            EncoderKind::HevcHardware => "Apple VT HEVC (hardware, Enhanced RTMP)",
        }
    }

    pub fn is_hevc(self) -> bool {
        matches!(self, EncoderKind::HevcHardware)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum H264Profile {
    Baseline,
    Main,
    High,
}

impl H264Profile {
    pub const ALL: [H264Profile; 3] = [H264Profile::Baseline, H264Profile::Main, H264Profile::High];
    pub fn label(self) -> &'static str {
        match self {
            H264Profile::Baseline => "Baseline",
            H264Profile::Main => "Main",
            H264Profile::High => "High",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum RateControl {
    /// Bitrate constante (recomendado para streaming).
    Cbr,
    /// Bitrate medio con picos limitados.
    Abr,
}

impl RateControl {
    pub const ALL: [RateControl; 2] = [RateControl::Cbr, RateControl::Abr];
    pub fn label(self) -> &'static str {
        match self {
            RateControl::Cbr => tr("CBR (constante)", "CBR (constant)"),
            RateControl::Abr => tr("ABR (medio)", "ABR (average)"),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum RecordQuality {
    /// Reutiliza el vídeo ya codificado para el directo (sin segundo codificador).
    SameAsStream,
    /// Alta calidad en un codificador por hardware propio (recomendado).
    #[default]
    High,
    /// Calidad muy alta (archivos más grandes, máxima nitidez para texto y edición).
    Indistinguishable,
}

impl RecordQuality {
    pub const ALL: [RecordQuality; 3] =
        [RecordQuality::High, RecordQuality::Indistinguishable, RecordQuality::SameAsStream];

    pub fn label(self) -> &'static str {
        match self {
            RecordQuality::SameAsStream => tr("Igual que la emisión", "Same as stream"),
            RecordQuality::High => tr("Alta calidad (recomendado)", "High quality (recommended)"),
            RecordQuality::Indistinguishable => tr("Calidad muy alta (archivos grandes)", "Very high quality (large files)"),
        }
    }

    /// Calidad constante de VideoToolbox (`kVTCompressionPropertyKey_Quality`, 0..1)
    /// para grabación local: mantiene QP bajo desde el primer fotograma clave.
    /// `None` cuando reutiliza el codificador de emisión.
    pub fn vt_quality(self) -> Option<f32> {
        match self {
            RecordQuality::SameAsStream => None,
            RecordQuality::High => Some(0.84),
            RecordQuality::Indistinguishable => Some(0.92),
        }
    }

    /// Bitrate objetivo de respaldo (y para metadatos FLV/MP4) escalado según resolución y fps.
    /// `None` cuando reutiliza el codificador de emisión.
    pub fn bitrate_kbps(self, width: u32, height: u32, fps: u32) -> Option<u32> {
        let base = match self {
            RecordQuality::SameAsStream => return None,
            RecordQuality::High => 18_000.0,
            RecordQuality::Indistinguishable => 35_000.0,
        };
        let pixels = (f64::from(width.max(1)) * f64::from(height.max(1))) / (1920.0 * 1080.0);
        let rate = (f64::from(fps.max(1)) / 30.0).powf(0.7);
        let kbps = (base * pixels * rate / 500.0).round() as u32 * 500;
        Some(kbps.clamp(4_000, 120_000))
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum RecordCodec {
    /// HEVC (H.265) por hardware: mejor definición en texto y archivos más pequeños.
    #[default]
    Hevc,
    /// H.264 por hardware: máxima compatibilidad en cualquier reproductor o app.
    H264,
}

impl RecordCodec {
    pub const ALL: [RecordCodec; 2] = [RecordCodec::Hevc, RecordCodec::H264];

    pub fn label(self) -> &'static str {
        match self {
            RecordCodec::Hevc => tr("HEVC (H.265, recomendado)", "HEVC (H.265, recommended)"),
            RecordCodec::H264 => tr("H.264 (máxima compatibilidad)", "H.264 (maximum compatibility)"),
        }
    }

    pub fn encoder_kind(self) -> EncoderKind {
        match self {
            RecordCodec::Hevc => EncoderKind::HevcHardware,
            RecordCodec::H264 => EncoderKind::H264Hardware,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct VideoSettings {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    /// Limita sólo el preview a 30 fps, también en directo.
    pub eco_preview: bool,
}

impl Default for VideoSettings {
    fn default() -> Self {
        Self { width: 1920, height: 1080, fps: 30, eco_preview: true }
    }
}

/// Resoluciones del lienzo con su nombre en español y en inglés. `iter()` da
/// `(ancho, alto, nombre)` con el nombre en el idioma actual.
#[derive(Clone, Copy)]
pub struct Resolutions(&'static [(u32, u32, &'static str, &'static str)]);

impl Resolutions {
    pub fn iter(self) -> impl Iterator<Item = (&'static u32, &'static u32, &'static str)> {
        self.0.iter().map(|(w, h, es, en)| (w, h, tr(es, en)))
    }
}

pub const RESOLUTIONS: Resolutions = Resolutions(&[
    (1280, 720, "1280×720 (720p)", "1280×720 (720p)"),
    (1920, 1080, "1920×1080 (1080p)", "1920×1080 (1080p)"),
    (2560, 1440, "2560×1440 (1440p)", "2560×1440 (1440p)"),
    (3840, 2160, "3840×2160 (4K)", "3840×2160 (4K)"),
    (720, 1280, "720×1280 (vertical 720p)", "720×1280 (vertical 720p)"),
    (1080, 1920, "1080×1920 (vertical 1080p)", "1080×1920 (vertical 1080p)"),
    (1080, 1080, "1080×1080 (cuadrado)", "1080×1080 (square)"),
]);

pub const FRAME_RATES: [u32; 5] = [24, 25, 30, 50, 60];

/// Segundo lienzo, vertical, que se emite a la vez que el principal.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct VerticalSettings {
    pub enabled: bool,
    pub width: u32,
    pub height: u32,
    pub bitrate_kbps: u32,
}

impl Default for VerticalSettings {
    fn default() -> Self {
        Self { enabled: false, width: 1080, height: 1920, bitrate_kbps: 6000 }
    }
}

pub const VERTICAL_RESOLUTIONS: [(u32, u32, &str); 3] = [
    (720, 1280, "720×1280 (720p)"),
    (1080, 1920, "1080×1920 (1080p)"),
    (1080, 1350, "1080×1350 (4:5)"),
];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum TransitionKind {
    /// Cambio instantáneo.
    Cut,
    /// Fundido cruzado entre las dos escenas.
    #[default]
    Fade,
    /// La escena saliente se funde a negro y la entrante aparece desde negro.
    FadeToBlack,
}

impl TransitionKind {
    pub const ALL: [TransitionKind; 3] = [TransitionKind::Cut, TransitionKind::Fade, TransitionKind::FadeToBlack];

    pub fn label(self) -> &'static str {
        match self {
            TransitionKind::Cut => tr("Corte", "Cut"),
            TransitionKind::Fade => tr("Fundido", "Fade"),
            TransitionKind::FadeToBlack => tr("Fundido a negro", "Fade to black"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TransitionSettings {
    pub kind: TransitionKind,
    pub duration_ms: u32,
}

impl Default for TransitionSettings {
    fn default() -> Self {
        Self { kind: TransitionKind::Fade, duration_ms: 300 }
    }
}

pub const TRANSITION_DURATIONS: [u32; 6] = [150, 300, 500, 750, 1000, 1500];

impl TransitionSettings {
    /// Duración efectiva (cero para el corte).
    pub fn duration(&self) -> std::time::Duration {
        match self.kind {
            TransitionKind::Cut => std::time::Duration::ZERO,
            _ => std::time::Duration::from_millis(self.duration_ms.clamp(50, 5000) as u64),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct OutputSettings {
    pub encoder: EncoderKind,
    pub rate_control: RateControl,
    pub profile: H264Profile,
    pub video_bitrate_kbps: u32,
    pub keyframe_interval_sec: u32,
    pub audio_bitrate_kbps: u32,
    pub record_dir: String,
    pub record_quality: RecordQuality,
    pub record_codec: RecordCodec,
    /// Reintentar la conexión automáticamente si un destino se cae.
    pub auto_reconnect: bool,
    /// Reintentos de la conexión de Twitch Enhanced antes de pedir a Twitch
    /// otra configuración. Los demás destinos reintentan mientras dure el directo.
    pub max_reconnect_attempts: u32,
    /// Baja el bitrate de vídeo mientras algún destino está saturado y lo
    /// recupera poco a poco cuando la red se normaliza.
    pub dynamic_bitrate: bool,
}

impl Default for OutputSettings {
    fn default() -> Self {
        let record_dir = dirs::video_dir()
            .or_else(dirs::home_dir)
            .unwrap_or_else(|| PathBuf::from("/tmp"))
            .to_string_lossy()
            .to_string();
        Self {
            encoder: EncoderKind::H264Hardware,
            rate_control: RateControl::Cbr,
            profile: H264Profile::High,
            video_bitrate_kbps: 6000,
            keyframe_interval_sec: 2,
            audio_bitrate_kbps: 160,
            record_dir,
            record_quality: RecordQuality::High,
            record_codec: RecordCodec::Hevc,
            auto_reconnect: true,
            // ≈10 minutos de reintentos (ver `output::retry_delay`).
            max_reconnect_attempts: 60,
            dynamic_bitrate: true,
        }
    }
}

pub const AUDIO_BITRATES: [u32; 5] = [96, 128, 160, 192, 256];

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AudioSettings {
    pub mic_enabled: bool,
    /// uniqueID del dispositivo; None = micrófono por defecto del sistema.
    pub mic_device: Option<String>,
    pub mic_volume: f32,
    pub mic_muted: bool,
    /// Filtro de graves y compresor en el micrófono (evitan los golpes de aire
    /// y que la voz sature al acercarse o subir el tono).
    pub voice_processing: bool,
    pub system_enabled: bool,
    pub system_volume: f32,
    pub system_muted: bool,
}

impl Default for AudioSettings {
    fn default() -> Self {
        Self {
            mic_enabled: true,
            mic_device: None,
            mic_volume: 1.0,
            mic_muted: false,
            voice_processing: true,
            // Desactivado de serie: requiere el permiso de grabación de pantalla y
            // es mejor pedirlo cuando el usuario lo activa, no al primer arranque.
            system_enabled: false,
            system_volume: 1.0,
            system_muted: false,
        }
    }
}
