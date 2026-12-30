//! Wayland client backend scaffold (`wl_shm`, `wl_seat`, `xkbcommon`, `xdg-shell`, `wlr-layer-shell`).
//!
//! Intentionally excludes `wm-ipc` and any Smithay compositor dependencies.

pub mod layer;
pub mod xdg;

use crate::HobBackend;
use crate::proto::{
    BackendError, Frame, InputEvent, KeyModifiers, SurfaceConfig, SurfaceRole, TextMetrics,
};
use crate::render::{FixedMetricsMeasurer, TextMeasurer};

pub use layer::LayerSurfaceAdapter;
pub use xdg::XdgSurfaceAdapter;

/// Buffer layout descriptor corresponding to a `wl_shm` `ARGB8888` pool allocation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShmPoolDesc {
    pub width: u32,
    pub height: u32,
    pub stride: u32,
    pub byte_len: usize,
}

impl ShmPoolDesc {
    pub fn argb8888(width: u32, height: u32) -> Option<Self> {
        let stride = width.checked_mul(4)?;
        let byte_len = (stride as usize).checked_mul(height as usize)?;
        Some(Self {
            width,
            height,
            stride,
            byte_len,
        })
    }
}

/// Normalized `wl_seat` + `xkbcommon` client input state.
#[derive(Debug, Clone, Default)]
pub struct SeatState {
    pub pointer_x: f32,
    pub pointer_y: f32,
    pub modifiers: KeyModifiers,
    pub pointer_focused: bool,
    pub keyboard_focused: bool,
    /// Placeholder slot for the compiled `xkbcommon` keymap string received from `wl_keyboard::keymap`.
    pub keymap_loaded: bool,
}

/// Shell protocol adapter selected from `SurfaceConfig::role`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WaylandSurfaceAdapter {
    Xdg(XdgSurfaceAdapter),
    Layer(LayerSurfaceAdapter),
}

/// Wayland client backend handle.
///
/// The current scaffold models surface role adapters, `wl_shm` geometry, and `wl_seat` state
/// without linking external Wayland or `xkbcommon` crates yet.
#[derive(Debug)]
pub struct WaylandBackend {
    config: SurfaceConfig,
    surface: WaylandSurfaceAdapter,
    seat: SeatState,
    measurer: FixedMetricsMeasurer,
    woken: bool,
}

impl WaylandBackend {
    pub fn new(config: SurfaceConfig) -> Result<Self, BackendError> {
        let surface = match config.role {
            SurfaceRole::XdgToplevel => {
                WaylandSurfaceAdapter::Xdg(XdgSurfaceAdapter::from_config(&config))
            }
            SurfaceRole::LayerShell => {
                WaylandSurfaceAdapter::Layer(LayerSurfaceAdapter::from_config(&config))
            }
        };
        Ok(Self {
            config,
            surface,
            seat: SeatState::default(),
            measurer: FixedMetricsMeasurer,
            woken: false,
        })
    }

    pub fn config(&self) -> &SurfaceConfig {
        &self.config
    }

    pub fn surface_adapter(&self) -> &WaylandSurfaceAdapter {
        &self.surface
    }

    pub fn seat(&self) -> &SeatState {
        &self.seat
    }

    pub fn shm_desc(&self) -> Option<ShmPoolDesc> {
        ShmPoolDesc::argb8888(self.config.width, self.config.height)
    }
}

impl HobBackend for WaylandBackend {
    fn poll_event(&mut self) -> Result<Option<InputEvent>, BackendError> {
        if self.woken {
            self.woken = false;
            return Ok(Some(InputEvent::Wake));
        }
        Err(BackendError::Unsupported(
            "live Wayland client loop is not wired yet; use BackendKind::Mock for headless runs"
                .to_string(),
        ))
    }

    fn submit_frame(&mut self, _frame: Frame) -> Result<(), BackendError> {
        Err(BackendError::Unsupported(
            "wl_shm frame submission is not wired yet; use BackendKind::Mock for headless runs"
                .to_string(),
        ))
    }

    fn measure_text(&self, text: &str, font_size: f32) -> TextMetrics {
        self.measurer.measure_text(text, font_size)
    }

    fn wake(&mut self) -> Result<(), BackendError> {
        self.woken = true;
        Ok(())
    }
}
