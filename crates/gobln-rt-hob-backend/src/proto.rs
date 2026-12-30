//! Core protocol and data types shared between the `hob` TEA UI library and
//! `gobln-rt-hob-backend` adapters.

use std::fmt;

/// Straight-alpha sRGB color (`0..=255` per channel).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Color {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl Color {
    pub const TRANSPARENT: Self = Self::rgba(0, 0, 0, 0);
    pub const BLACK: Self = Self::rgba(0, 0, 0, 255);
    pub const WHITE: Self = Self::rgba(255, 255, 255, 255);

    pub const fn rgba(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self { r, g, b, a }
    }

    pub const fn rgb(r: u8, g: u8, b: u8) -> Self {
        Self::rgba(r, g, b, 255)
    }

    pub const fn to_argb_u32(self) -> u32 {
        ((self.a as u32) << 24)
            | ((self.r as u32) << 16)
            | ((self.g as u32) << 8)
            | (self.b as u32)
    }

    pub const fn from_argb_u32(argb: u32) -> Self {
        Self {
            a: ((argb >> 24) & 0xff) as u8,
            r: ((argb >> 16) & 0xff) as u8,
            g: ((argb >> 8) & 0xff) as u8,
            b: (argb & 0xff) as u8,
        }
    }
}

/// Axis-aligned logical rectangle in surface coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl Rect {
    pub const fn new(x: f32, y: f32, width: f32, height: f32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.width <= 0.0 || self.height <= 0.0
    }

    pub fn right(&self) -> f32 {
        self.x + self.width.max(0.0)
    }

    pub fn bottom(&self) -> f32 {
        self.y + self.height.max(0.0)
    }

    pub fn contains(&self, px: f32, py: f32) -> bool {
        !self.is_empty()
            && px >= self.x
            && py >= self.y
            && px < self.right()
            && py < self.bottom()
    }

    pub fn intersect(&self, other: &Self) -> Self {
        let x0 = self.x.max(other.x);
        let y0 = self.y.max(other.y);
        let x1 = self.right().min(other.right());
        let y1 = self.bottom().min(other.bottom());
        if x1 <= x0 || y1 <= y0 {
            Self::new(x0, y0, 0.0, 0.0)
        } else {
            Self::new(x0, y0, x1 - x0, y1 - y0)
        }
    }
}

/// Normalized drawing commands emitted by a `hob` frame.
#[derive(Debug, Clone, PartialEq)]
pub enum DrawCmd {
    Clear {
        color: Color,
    },
    FillRect {
        rect: Rect,
        color: Color,
    },
    StrokeRect {
        rect: Rect,
        color: Color,
        stroke_width: f32,
    },
    Text {
        x: f32,
        y: f32,
        font_size: f32,
        color: Color,
        text: String,
    },
    PushClip {
        rect: Rect,
    },
    PopClip,
}

/// Interactive region registered alongside a frame for pointer hit testing.
#[derive(Debug, Clone, PartialEq)]
pub struct HitBox {
    pub id: u64,
    pub rect: Rect,
    /// Higher values win when boxes overlap; ties break in favor of later registration.
    pub z_index: i32,
    /// Optional clip rectangle applied at hit-test time (in addition to active clip stack).
    pub clip: Option<Rect>,
    pub interactive: bool,
}

impl HitBox {
    pub const fn new(id: u64, rect: Rect) -> Self {
        Self {
            id,
            rect,
            z_index: 0,
            clip: None,
            interactive: true,
        }
    }

    pub const fn with_z_index(mut self, z_index: i32) -> Self {
        self.z_index = z_index;
        self
    }

    pub const fn with_clip(mut self, clip: Rect) -> Self {
        self.clip = Some(clip);
        self
    }

    pub const fn with_interactive(mut self, interactive: bool) -> Self {
        self.interactive = interactive;
        self
    }
}

/// Measured dimensions of a single-line text run.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct TextMetrics {
    pub width: f32,
    pub height: f32,
    pub ascent: f32,
    pub descent: f32,
}

/// Complete scene submitted by the UI runtime for presentation.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Frame {
    pub width: u32,
    pub height: u32,
    pub scale_factor: f32,
    pub commands: Vec<DrawCmd>,
    pub hit_boxes: Vec<HitBox>,
}

impl Frame {
    pub fn new(width: u32, height: u32) -> Self {
        Self {
            width,
            height,
            scale_factor: 1.0,
            commands: Vec::new(),
            hit_boxes: Vec::new(),
        }
    }
}

/// Pointer button identifiers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MouseButton {
    Left,
    Right,
    Middle,
    Other(u32),
}

/// Active keyboard modifiers reported with input events.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct KeyModifiers {
    pub shift: bool,
    pub ctrl: bool,
    pub alt: bool,
    pub logo: bool,
}

impl KeyModifiers {
    pub const fn to_bits(self) -> u32 {
        (if self.shift { 1 } else { 0 })
            | (if self.ctrl { 2 } else { 0 })
            | (if self.alt { 4 } else { 0 })
            | (if self.logo { 8 } else { 0 })
    }

    pub const fn from_bits(bits: u32) -> Self {
        Self {
            shift: (bits & 1) != 0,
            ctrl: (bits & 2) != 0,
            alt: (bits & 4) != 0,
            logo: (bits & 8) != 0,
        }
    }
}

/// Normalized input and lifecycle events delivered from a backend to `hob`.
#[derive(Debug, Clone, PartialEq)]
pub enum InputEvent {
    CloseRequested,
    Resize {
        width: u32,
        height: u32,
        scale_factor: f32,
    },
    PointerMove {
        x: f32,
        y: f32,
        hit_id: Option<u64>,
    },
    PointerButton {
        x: f32,
        y: f32,
        button: MouseButton,
        pressed: bool,
        hit_id: Option<u64>,
        modifiers: KeyModifiers,
    },
    PointerScroll {
        x: f32,
        y: f32,
        dx: f32,
        dy: f32,
        hit_id: Option<u64>,
    },
    KeyDown {
        keycode: u32,
        keysym: u32,
        modifiers: KeyModifiers,
    },
    KeyUp {
        keycode: u32,
        keysym: u32,
        modifiers: KeyModifiers,
    },
    TextInput {
        text: String,
    },
    FocusChanged {
        focused: bool,
    },
    Wake,
}

/// Target surface role for a backend window/surface.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SurfaceRole {
    #[default]
    XdgToplevel,
    LayerShell,
}

/// Layer ordering for `wlr-layer-shell` surfaces.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Layer {
    Background,
    Bottom,
    #[default]
    Top,
    Overlay,
}

/// Screen edge anchors for `wlr-layer-shell` surfaces.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Anchor {
    pub top: bool,
    pub bottom: bool,
    pub left: bool,
    pub right: bool,
}

impl Anchor {
    pub const fn to_bits(self) -> u32 {
        (if self.top { 1 } else { 0 })
            | (if self.bottom { 2 } else { 0 })
            | (if self.left { 4 } else { 0 })
            | (if self.right { 8 } else { 0 })
    }

    pub const fn from_bits(bits: u32) -> Self {
        Self {
            top: (bits & 1) != 0,
            bottom: (bits & 2) != 0,
            left: (bits & 4) != 0,
            right: (bits & 8) != 0,
        }
    }
}

/// Additional configuration for `wlr-layer-shell` surfaces.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LayerShellConfig {
    pub namespace: String,
    pub layer: Layer,
    pub anchor: Anchor,
    pub exclusive_zone: i32,
    pub keyboard_interactivity: bool,
}

impl Default for LayerShellConfig {
    fn default() -> Self {
        Self {
            namespace: "hob".to_string(),
            layer: Layer::Top,
            anchor: Anchor::default(),
            exclusive_zone: 0,
            keyboard_interactivity: false,
        }
    }
}

/// Selects which runtime backend implementation to instantiate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BackendKind {
    #[default]
    Mock,
    Wayland,
}

/// Initial configuration passed when creating a backend instance.
#[derive(Debug, Clone, PartialEq)]
pub struct SurfaceConfig {
    pub backend: BackendKind,
    pub role: SurfaceRole,
    pub width: u32,
    pub height: u32,
    pub scale_factor: f32,
    pub title: String,
    pub app_id: String,
    pub layer_shell: Option<LayerShellConfig>,
}

impl Default for SurfaceConfig {
    fn default() -> Self {
        Self {
            backend: BackendKind::Mock,
            role: SurfaceRole::XdgToplevel,
            width: 800,
            height: 600,
            scale_factor: 1.0,
            title: "hob".to_string(),
            app_id: "org.gobln.hob".to_string(),
            layer_shell: None,
        }
    }
}

impl SurfaceConfig {
    pub fn mock(width: u32, height: u32) -> Self {
        Self {
            backend: BackendKind::Mock,
            width,
            height,
            ..Self::default()
        }
    }

    pub fn xdg(width: u32, height: u32, title: impl Into<String>) -> Self {
        Self {
            backend: BackendKind::Wayland,
            role: SurfaceRole::XdgToplevel,
            width,
            height,
            title: title.into(),
            ..Self::default()
        }
    }

    pub fn layer(width: u32, height: u32, cfg: LayerShellConfig) -> Self {
        Self {
            backend: BackendKind::Wayland,
            role: SurfaceRole::LayerShell,
            width,
            height,
            layer_shell: Some(cfg),
            ..Self::default()
        }
    }
}

/// Error returned by backend operations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BackendError {
    InvalidArgument(String),
    Closed,
    Unsupported(String),
    Io(String),
}

impl fmt::Display for BackendError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidArgument(msg) => write!(f, "invalid argument: {msg}"),
            Self::Closed => write!(f, "backend is closed"),
            Self::Unsupported(msg) => write!(f, "unsupported: {msg}"),
            Self::Io(msg) => write!(f, "io error: {msg}"),
        }
    }
}

impl std::error::Error for BackendError {}
