use crate::appearance::{Color, WorkspaceShadow, WorkspaceShadowPart, DEFAULT_BACKDROP_COLOR};
use crate::utils::{Flag, MergeWith};
use crate::FloatOrInt;

#[derive(knuffel::Decode, Debug, Clone, PartialEq, Eq)]
pub struct SpawnAtStartup {
    #[knuffel(arguments)]
    pub command: Vec<String>,
}

#[derive(knuffel::Decode, Debug, Clone, PartialEq, Eq)]
pub struct SpawnShAtStartup {
    #[knuffel(argument)]
    pub command: String,
}

#[derive(Debug, PartialEq)]
pub struct Cursor {
    pub xcursor_theme: String,
    pub xcursor_size: u8,
    pub hide_when_typing: bool,
    pub hide_after_inactive_ms: Option<u32>,
}

impl Default for Cursor {
    fn default() -> Self {
        Self {
            xcursor_theme: String::from("default"),
            xcursor_size: 24,
            hide_when_typing: false,
            hide_after_inactive_ms: None,
        }
    }
}

#[derive(knuffel::Decode, Debug, PartialEq)]
pub struct CursorPart {
    #[knuffel(child, unwrap(argument))]
    pub xcursor_theme: Option<String>,
    #[knuffel(child, unwrap(argument))]
    pub xcursor_size: Option<u8>,
    #[knuffel(child)]
    pub hide_when_typing: Option<Flag>,
    #[knuffel(child, unwrap(argument))]
    pub hide_after_inactive_ms: Option<u32>,
}

impl MergeWith<CursorPart> for Cursor {
    fn merge_with(&mut self, part: &CursorPart) {
        merge_clone!((self, part), xcursor_theme, xcursor_size);
        merge!((self, part), hide_when_typing);
        merge_clone_opt!((self, part), hide_after_inactive_ms);
    }
}

#[derive(knuffel::Decode, Debug, Clone, PartialEq)]
pub struct ScreenshotPath(#[knuffel(argument)] pub Option<String>);

impl Default for ScreenshotPath {
    fn default() -> Self {
        Self(Some(String::from(
            "~/Pictures/Screenshots/Screenshot from %Y-%m-%d %H-%M-%S.png",
        )))
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct HotkeyOverlay {
    pub skip_at_startup: bool,
    pub hide_not_bound: bool,
}

#[derive(knuffel::Decode, Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct HotkeyOverlayPart {
    #[knuffel(child)]
    pub skip_at_startup: Option<Flag>,
    #[knuffel(child)]
    pub hide_not_bound: Option<Flag>,
}

impl MergeWith<HotkeyOverlayPart> for HotkeyOverlay {
    fn merge_with(&mut self, part: &HotkeyOverlayPart) {
        merge!((self, part), skip_at_startup, hide_not_bound);
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct ConfigNotification {
    pub disable_failed: bool,
}

#[derive(knuffel::Decode, Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct ConfigNotificationPart {
    #[knuffel(child)]
    pub disable_failed: Option<Flag>,
}

impl MergeWith<ConfigNotificationPart> for ConfigNotification {
    fn merge_with(&mut self, part: &ConfigNotificationPart) {
        merge!((self, part), disable_failed);
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Clipboard {
    pub disable_primary: bool,
}

#[derive(knuffel::Decode, Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct ClipboardPart {
    #[knuffel(child)]
    pub disable_primary: Option<Flag>,
}

impl MergeWith<ClipboardPart> for Clipboard {
    fn merge_with(&mut self, part: &ClipboardPart) {
        merge!((self, part), disable_primary);
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Overview {
    pub zoom: f64,
    pub backdrop_color: Color,
    pub workspace_shadow: WorkspaceShadow,
}

impl Default for Overview {
    fn default() -> Self {
        Self {
            zoom: 0.5,
            backdrop_color: DEFAULT_BACKDROP_COLOR,
            workspace_shadow: WorkspaceShadow::default(),
        }
    }
}

#[derive(knuffel::Decode, Debug, Clone, Copy, PartialEq)]
pub struct OverviewPart {
    #[knuffel(child, unwrap(argument))]
    pub zoom: Option<FloatOrInt<0, 1>>,
    #[knuffel(child)]
    pub backdrop_color: Option<Color>,
    #[knuffel(child)]
    pub workspace_shadow: Option<WorkspaceShadowPart>,
}

impl MergeWith<OverviewPart> for Overview {
    fn merge_with(&mut self, part: &OverviewPart) {
        merge!((self, part), zoom, workspace_shadow);
        merge_clone!((self, part), backdrop_color);
    }
}

/// Keyboard-driven pointer control (built-in warpd-like normal mode).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct KeyboardPointer {
    /// Initial speed in logical pixels per second.
    pub speed: f64,
    pub max_speed: f64,
    pub acceleration: f64,
    /// Scroll speed in logical pixels per second.
    pub scroll_speed: f64,
}

impl Default for KeyboardPointer {
    fn default() -> Self {
        Self {
            speed: 350.,
            max_speed: 1200.,
            acceleration: 1400.,
            scroll_speed: 400.,
        }
    }
}

#[derive(knuffel::Decode, Debug, Clone, Copy, PartialEq)]
pub struct KeyboardPointerPart {
    #[knuffel(child, unwrap(argument))]
    pub speed: Option<FloatOrInt<1, 10000>>,
    #[knuffel(child, unwrap(argument))]
    pub max_speed: Option<FloatOrInt<1, 10000>>,
    #[knuffel(child, unwrap(argument))]
    pub acceleration: Option<FloatOrInt<0, 100000>>,
    #[knuffel(child, unwrap(argument))]
    pub scroll_speed: Option<FloatOrInt<1, 10000>>,
}

impl MergeWith<KeyboardPointerPart> for KeyboardPointer {
    fn merge_with(&mut self, part: &KeyboardPointerPart) {
        if let Some(v) = part.speed.filter(|v| v.0 > 0.) {
            self.speed = v.0;
        }
        if let Some(v) = part.max_speed.filter(|v| v.0 > 0.) {
            self.max_speed = v.0;
        }
        if let Some(v) = part.acceleration {
            self.acceleration = v.0;
        }
        if let Some(v) = part.scroll_speed.filter(|v| v.0 > 0.) {
            self.scroll_speed = v.0;
        }
        if self.max_speed < self.speed {
            self.max_speed = self.speed;
        }
    }
}

/// Full-screen viewport zoom (magnifier) settings.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ViewportZoom {
    /// Scale applied when toggling zoom on.
    pub default_scale: f64,
    pub min_scale: f64,
    pub max_scale: f64,
    /// Keyboard +/- step.
    pub step: f64,
    /// Scroll wheel step (with Mod held while zoom is active).
    pub wheel_step: f64,
    /// When true, lock the magnified frame in place and pan only at the screen edges
    /// (macOS Magnifier-style).
    pub edge_pan: bool,
    /// Width of the screen-edge pan zone in logical pixels.
    pub edge_margin: f64,
    /// Maximum edge-pan speed in screen logical pixels per second.
    pub edge_pan_speed: f64,
    /// Texture filter used when magnifying the viewport.
    pub zoom_filter: ZoomFilter,
}

impl Default for ViewportZoom {
    fn default() -> Self {
        Self {
            default_scale: 1.5,
            min_scale: 1.0,
            max_scale: 64.0,
            step: 0.1,
            wheel_step: 0.05,
            edge_pan: false,
            edge_margin: 96.0,
            edge_pan_speed: 900.0,
            zoom_filter: ZoomFilter::Linear,
        }
    }
}

#[derive(knuffel::DecodeScalar, Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum ZoomFilter {
    #[default]
    Linear,
    Nearest,
}

#[derive(knuffel::Decode, Debug, Clone, Copy, PartialEq)]
pub struct ViewportZoomPart {
    #[knuffel(child, unwrap(argument))]
    pub default_scale: Option<FloatOrInt<1, 64>>,
    #[knuffel(child, unwrap(argument))]
    pub min_scale: Option<FloatOrInt<1, 64>>,
    #[knuffel(child, unwrap(argument))]
    pub max_scale: Option<FloatOrInt<1, 64>>,
    #[knuffel(child, unwrap(argument))]
    pub step: Option<FloatOrInt<0, 1>>,
    #[knuffel(child, unwrap(argument))]
    pub wheel_step: Option<FloatOrInt<0, 1>>,
    #[knuffel(child)]
    pub edge_pan: Option<Flag>,
    #[knuffel(child, unwrap(argument))]
    pub edge_margin: Option<FloatOrInt<0, 4096>>,
    #[knuffel(child, unwrap(argument))]
    pub edge_pan_speed: Option<FloatOrInt<1, 10000>>,
    #[knuffel(child, unwrap(argument))]
    pub zoom_filter: Option<ZoomFilter>,
    /// Ignored (removed).
    #[knuffel(child, unwrap(argument))]
    pub dead_zone_width: Option<FloatOrInt<0, 4096>>,
    /// Ignored (removed).
    #[knuffel(child, unwrap(argument))]
    pub dead_zone_height: Option<FloatOrInt<0, 4096>>,
}

impl MergeWith<ViewportZoomPart> for ViewportZoom {
    fn merge_with(&mut self, part: &ViewportZoomPart) {
        // Ignore 0.0 from failed parses (knuffel emits an error and substitutes default).
        if let Some(v) = part.default_scale.filter(|v| v.0 > 0.) {
            self.default_scale = v.0;
        }
        if let Some(v) = part.min_scale.filter(|v| v.0 > 0.) {
            self.min_scale = v.0;
        }
        if let Some(v) = part.max_scale.filter(|v| v.0 > 0.) {
            self.max_scale = v.0;
        }
        if let Some(v) = part.step.filter(|v| v.0 > 0.) {
            self.step = v.0;
        }
        if let Some(v) = part.wheel_step.filter(|v| v.0 > 0.) {
            self.wheel_step = v.0;
        }
        merge!((self, part), edge_pan);
        if let Some(v) = part.edge_margin {
            self.edge_margin = v.0;
        }
        if let Some(v) = part.edge_pan_speed.filter(|v| v.0 > 0.) {
            self.edge_pan_speed = v.0;
        }
        if let Some(v) = part.zoom_filter {
            self.zoom_filter = v;
        }
        self.min_scale = self.min_scale.clamp(1.0, 64.0);
        self.max_scale = self.max_scale.clamp(self.min_scale, 64.0);
        self.default_scale = self.default_scale.clamp(self.min_scale, self.max_scale);
    }
}

/// Labels for clicking things from the keyboard.
#[derive(Debug, Clone, PartialEq)]
pub struct PointerHints {
    /// Characters used in labels, the most convenient ones first.
    pub symbols: String,
    /// Color of the outline around labels and arrows.
    pub border_color: Color,
    /// Color of labels and arrows.
    pub background_color: Color,
    pub text_color: Color,
}

impl Default for PointerHints {
    fn default() -> Self {
        Self {
            symbols: String::from("asdfghjklqwertyuiopzxcvbnm"),
            // Yellow with a dark outline stands out from both light and dark windows.
            border_color: Color::from_rgba8_unpremul(22, 18, 0, 255),
            background_color: Color::from_rgba8_unpremul(255, 212, 59, 255),
            text_color: Color::from_rgba8_unpremul(22, 18, 0, 255),
        }
    }
}

#[derive(knuffel::Decode, Debug, Clone, PartialEq)]
pub struct PointerHintsPart {
    #[knuffel(child, unwrap(argument))]
    pub symbols: Option<String>,
    #[knuffel(child)]
    pub border_color: Option<Color>,
    #[knuffel(child)]
    pub background_color: Option<Color>,
    #[knuffel(child)]
    pub text_color: Option<Color>,
}

impl MergeWith<PointerHintsPart> for PointerHints {
    fn merge_with(&mut self, part: &PointerHintsPart) {
        if let Some(symbols) = &part.symbols {
            // Labels are typed without modifiers, and every character must be unique.
            let mut unique = String::new();
            for c in symbols.chars().flat_map(char::to_lowercase) {
                if !c.is_whitespace() && !unique.contains(c) {
                    unique.push(c);
                }
            }
            if unique.chars().count() >= 2 {
                self.symbols = unique;
            } else {
                warn!("pointer-hints symbols must have at least 2 different characters");
            }
        }
        merge_clone!((self, part), border_color, background_color, text_color);
    }
}

#[derive(knuffel::Decode, Debug, Default, Clone, PartialEq, Eq)]
pub struct Environment(#[knuffel(children)] pub Vec<EnvironmentVariable>);

#[derive(knuffel::Decode, Debug, Clone, PartialEq, Eq)]
pub struct EnvironmentVariable {
    #[knuffel(node_name)]
    pub name: String,
    #[knuffel(argument)]
    pub value: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct XwaylandSatellite {
    pub off: bool,
    pub path: String,
}

impl Default for XwaylandSatellite {
    fn default() -> Self {
        Self {
            off: false,
            path: String::from("xwayland-satellite"),
        }
    }
}

#[derive(knuffel::Decode, Debug, Clone, PartialEq, Eq)]
pub struct XwaylandSatellitePart {
    #[knuffel(child)]
    pub off: bool,
    #[knuffel(child)]
    pub on: bool,
    #[knuffel(child, unwrap(argument))]
    pub path: Option<String>,
}

impl MergeWith<XwaylandSatellitePart> for XwaylandSatellite {
    fn merge_with(&mut self, part: &XwaylandSatellitePart) {
        self.off |= part.off;
        if part.on {
            self.off = false;
        }

        merge_clone!((self, part), path);
    }
}
