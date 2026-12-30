//! `xdg-shell` toplevel surface adapter scaffold.

use crate::proto::SurfaceConfig;

/// Tracks `xdg_surface` / `xdg_toplevel` configuration state without linking WM protocols.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct XdgSurfaceAdapter {
    pub title: String,
    pub app_id: String,
    pub width: u32,
    pub height: u32,
    pub min_size: Option<(u32, u32)>,
    pub max_size: Option<(u32, u32)>,
    pub pending_configure_serial: Option<u32>,
    pub configured: bool,
}

impl XdgSurfaceAdapter {
    pub fn from_config(config: &SurfaceConfig) -> Self {
        Self {
            title: config.title.clone(),
            app_id: config.app_id.clone(),
            width: config.width,
            height: config.height,
            min_size: None,
            max_size: None,
            pending_configure_serial: None,
            configured: false,
        }
    }

    pub fn set_title(&mut self, title: impl Into<String>) {
        self.title = title.into();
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
