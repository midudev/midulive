//! Reloj, formato y comportamiento de las cuentas atrás.

use crate::i18n::tr;
use serde::{Deserialize, Serialize};

/// Milisegundos desde la época UNIX (reloj de pared: sobrevive a reinicios de la app).
pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Tipografía de la cuenta atrás. Todas usan cifras de ancho fijo para que el
/// número no «baile» al cambiar cada segundo.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum CountdownFont {
    #[default]
    System,
    Rounded,
    Serif,
    Mono,
}

impl CountdownFont {
    pub const ALL: [CountdownFont; 4] =
        [CountdownFont::System, CountdownFont::Rounded, CountdownFont::Serif, CountdownFont::Mono];
    pub fn label(self) -> &'static str {
        match self {
            CountdownFont::System => tr("Sistema", "System"),
            CountdownFont::Rounded => tr("Redondeada", "Rounded"),
            CountdownFont::Serif => "Serif",
            CountdownFont::Mono => tr("Monoespaciada", "Monospaced"),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum CountdownWeight {
    Regular,
    Semibold,
    #[default]
    Bold,
    Black,
}

impl CountdownWeight {
    pub const ALL: [CountdownWeight; 4] =
        [CountdownWeight::Regular, CountdownWeight::Semibold, CountdownWeight::Bold, CountdownWeight::Black];
    pub fn label(self) -> &'static str {
        match self {
            CountdownWeight::Regular => tr("Normal", "Regular"),
            CountdownWeight::Semibold => tr("Seminegrita", "Semibold"),
            CountdownWeight::Bold => tr("Negrita", "Bold"),
            CountdownWeight::Black => tr("Extra negrita", "Black"),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum CountdownFormat {
    /// H:MM:SS si queda al menos una hora; si no, MM:SS.
    #[default]
    Auto,
    HoursMinutesSeconds,
    MinutesSeconds,
    Seconds,
}

impl CountdownFormat {
    pub const ALL: [CountdownFormat; 4] = [
        CountdownFormat::Auto,
        CountdownFormat::HoursMinutesSeconds,
        CountdownFormat::MinutesSeconds,
        CountdownFormat::Seconds,
    ];
    pub fn label(self) -> &'static str {
        match self {
            CountdownFormat::Auto => tr("Automático", "Automatic"),
            CountdownFormat::HoursMinutesSeconds => "HH:MM:SS",
            CountdownFormat::MinutesSeconds => "MM:SS",
            CountdownFormat::Seconds => tr("Segundos", "Seconds"),
        }
    }

    pub fn format(self, secs: u64) -> String {
        let (h, m, s) = (secs / 3600, (secs / 60) % 60, secs % 60);
        match self {
            CountdownFormat::Auto if h > 0 => format!("{h}:{m:02}:{s:02}"),
            CountdownFormat::Auto => format!("{m:02}:{s:02}"),
            CountdownFormat::HoursMinutesSeconds => format!("{h:02}:{m:02}:{s:02}"),
            CountdownFormat::MinutesSeconds => format!("{:02}:{s:02}", secs / 60),
            CountdownFormat::Seconds => secs.to_string(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CountdownStyle {
    /// Tamaño de letra en píxeles de lienzo.
    pub size: f32,
    pub rgb: u32,
    pub font: CountdownFont,
    pub weight: CountdownWeight,
    pub format: CountdownFormat,
    /// Texto delante del tiempo, p. ej. «Empezamos en ».
    pub prefix: String,
    /// Texto al llegar a cero; vacío = se queda el tiempo a cero.
    pub end_text: String,
    /// Caja redondeada detrás del texto.
    pub background: bool,
    pub bg_rgb: u32,
    pub bg_opacity: f32,
    pub bg_radius: f32,
    pub bg_padding: f32,
}

impl Default for CountdownStyle {
    fn default() -> Self {
        Self {
            size: 120.0,
            rgb: 0xFFFFFF,
            font: CountdownFont::default(),
            weight: CountdownWeight::default(),
            format: CountdownFormat::default(),
            prefix: String::new(),
            end_text: String::new(),
            background: true,
            bg_rgb: 0x000000,
            bg_opacity: 0.6,
            bg_radius: 28.0,
            bg_padding: 36.0,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum CountdownState {
    /// Parada: muestra la duración completa.
    #[default]
    Stopped,
    /// En marcha: llega a cero en este instante (ms UNIX).
    Running { ends_at_ms: u64 },
    Paused { remaining_ms: u64 },
}

/// Mayor duración admitida: 99:59:59.
pub const COUNTDOWN_MAX_SECS: u64 = 99 * 3600 + 59 * 60 + 59;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Countdown {
    pub duration_secs: u64,
    pub state: CountdownState,
    pub style: CountdownStyle,
    /// Se pone en marcha al pasar a verse (mostrarla o cambiar a su escena).
    pub auto_start: bool,
    /// Vuelve a la duración completa al pasar a verse.
    pub auto_reset: bool,
}

impl Default for Countdown {
    fn default() -> Self {
        Self {
            duration_secs: 5 * 60,
            state: CountdownState::Stopped,
            style: CountdownStyle::default(),
            auto_start: true,
            auto_reset: true,
        }
    }
}

impl Countdown {
    pub fn remaining_ms(&self, now: u64) -> u64 {
        match self.state {
            CountdownState::Stopped => self.duration_secs.saturating_mul(1000),
            CountdownState::Running { ends_at_ms } => ends_at_ms.saturating_sub(now),
            CountdownState::Paused { remaining_ms } => remaining_ms,
        }
    }

    /// Segundos a mostrar: se redondea hacia arriba, así el cero sólo aparece al terminar.
    pub fn remaining_secs(&self, now: u64) -> u64 {
        self.remaining_ms(now).div_ceil(1000)
    }

    pub fn is_running(&self, now: u64) -> bool {
        matches!(self.state, CountdownState::Running { .. }) && self.remaining_ms(now) > 0
    }

    pub fn is_finished(&self, now: u64) -> bool {
        !matches!(self.state, CountdownState::Stopped) && self.remaining_ms(now) == 0
    }

    /// Arranca o reanuda. Si ya había terminado, vuelve a empezar desde la duración completa.
    pub fn start(&mut self, now: u64) {
        let remaining = match self.state {
            CountdownState::Running { .. } if self.is_running(now) => return,
            CountdownState::Paused { remaining_ms } if remaining_ms > 0 => remaining_ms,
            _ => self.duration_secs.saturating_mul(1000),
        };
        self.state = CountdownState::Running { ends_at_ms: now.saturating_add(remaining) };
    }

    pub fn pause(&mut self, now: u64) {
        if self.is_running(now) {
            self.state = CountdownState::Paused { remaining_ms: self.remaining_ms(now) };
        }
    }

    pub fn toggle(&mut self, now: u64) {
        if self.is_running(now) { self.pause(now) } else { self.start(now) }
    }

    pub fn reset(&mut self) {
        self.state = CountdownState::Stopped;
    }

    /// Lo que hace al pasar a verse, según `auto_reset` y `auto_start`.
    pub fn on_shown(&mut self, now: u64) {
        if self.auto_reset {
            self.reset();
        }
        if self.auto_start {
            self.start(now);
        }
    }

    /// Sólo el tiempo, sin prefijo ni texto final.
    pub fn clock_text(&self, now: u64) -> String {
        self.style.format.format(self.remaining_secs(now))
    }

    /// El prefijo (si lo hay) y el tiempo, separados por un espacio.
    fn with_prefix(&self, clock: String) -> String {
        match self.style.prefix.trim_end() {
            "" => clock,
            prefix => format!("{prefix} {clock}"),
        }
    }

    /// Lo que se ve en pantalla en el instante `now`.
    #[cfg(test)]
    pub fn display_text(&self, now: u64) -> String {
        self.text_for(self.remaining_secs(now), self.is_finished(now))
    }

    /// Lo que se ve cuando quedan `secs` segundos.
    pub fn text_for(&self, secs: u64, finished: bool) -> String {
        if finished && !self.style.end_text.trim().is_empty() {
            return self.style.end_text.clone();
        }
        self.with_prefix(self.style.format.format(secs))
    }

    /// Textos que determinan el tamaño de la caja: la duración completa y el texto final.
    pub fn layout_texts(&self) -> Vec<String> {
        let mut texts = vec![self.with_prefix(self.style.format.format(self.duration_secs))];
        if !self.style.end_text.trim().is_empty() {
            texts.push(self.style.end_text.clone());
        }
        texts
    }
}
