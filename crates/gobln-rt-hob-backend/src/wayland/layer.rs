//! `wlr-layer-shell` surface adapter scaffold.

use crate::proto::{Anchor, Layer, LayerShellConfig, SurfaceConfig};

/// Tracks `zwlr_layer_surface_v1` configuration state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LayerSurfaceAdapter {
    pub namespace: String,
    pub layer: Layer,
    pub anchor: Anchor,
    pub exclusive_zone: i32,
    pub keyboard_interactivity: bool,
    pub width: u32,
    pub height: u32,
    pub pending_configure_serial: Option<u32>,
    pub configured: bool,
}

impl LayerSurfaceAdapter {
    pub fn from_config(config: &SurfaceConfig) -> Self {
        let layer_cfg: LayerShellConfig = config.layer_shell.clone().unwrap_or_default();
        Self {
            namespace: layer_cfg.namespace,
            layer: layer_cfg.layer,
            anchor: layer_cfg.anchor,
            exclusive_zone: layer_cfg.exclusive_zone,
            keyboard_interactivity: layer_cfg.keyboard_interactivity,
            width: config.width,
            height: config.height,
            pending_configure_serial: None,
            configured: false,
        }
    }

    pub fn on_configure(&mut self, serial: u32, width: u32, height: u32) {
        self.pending_configure_serial = Some(serial);
        if width > 0 {
            self.width = width;
        }
        if height > 0 {
            self.height = height;
        }
    }

    pub fn ack_configure(&mut self, serial: u32) -> bool {
        if self.pending_configure_serial == Some(serial) {
            self.pending_configure_serial = None;
            self.configured = true;
            true
        } else {
            false
        }
    }
}
