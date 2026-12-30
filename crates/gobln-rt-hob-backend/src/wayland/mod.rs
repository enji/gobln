//! Live Wayland client backend (`xdg-shell`, `wlr-layer-shell`, `wl_shm`, `wl_seat`, `xkbcommon`).
//!
//! Uses `smithay-client-toolkit` 0.20 + `calloop` 0.14 + `CairoRenderer` + `PangoTextMeasurer`.
//! Intentionally excludes `wm-ipc` and any Smithay compositor dependencies.

pub mod layer;
pub mod xdg;

use std::collections::VecDeque;
use std::time::Duration;

use smithay_client_toolkit::compositor::{CompositorHandler, CompositorState};
use smithay_client_toolkit::output::{OutputHandler, OutputState};
use smithay_client_toolkit::reexports::calloop::ping::{Ping, make_ping};
use smithay_client_toolkit::reexports::calloop::EventLoop;
use smithay_client_toolkit::reexports::calloop_wayland_source::WaylandSource;
use smithay_client_toolkit::reexports::client::globals::registry_queue_init;
use smithay_client_toolkit::reexports::client::protocol::{
    wl_keyboard, wl_output, wl_pointer, wl_seat, wl_shm, wl_surface,
};
use smithay_client_toolkit::reexports::client::{Connection, QueueHandle};
use smithay_client_toolkit::registry::{ProvidesRegistryState, RegistryState};
use smithay_client_toolkit::seat::keyboard::{
    KeyEvent, KeyboardHandler, Keysym, Modifiers, RawModifiers,
};
use smithay_client_toolkit::seat::pointer::{
    BTN_LEFT, BTN_MIDDLE, BTN_RIGHT, PointerEvent, PointerEventKind, PointerHandler,
};
use smithay_client_toolkit::seat::{Capability, SeatHandler, SeatState as SctkSeatState};
use smithay_client_toolkit::shell::WaylandSurface;
use smithay_client_toolkit::shell::wlr_layer::{
    Anchor as WlrAnchor, KeyboardInteractivity, Layer as WlrLayer, LayerShell, LayerShellHandler,
    LayerSurface, LayerSurfaceConfigure,
};
use smithay_client_toolkit::shell::xdg::XdgShell;
use smithay_client_toolkit::shell::xdg::window::{
    Window, WindowConfigure, WindowDecorations, WindowHandler,
};
use smithay_client_toolkit::shm::slot::SlotPool;
use smithay_client_toolkit::shm::{Shm, ShmHandler};
use smithay_client_toolkit::{
    delegate_compositor, delegate_keyboard, delegate_layer, delegate_output, delegate_pointer,
    delegate_registry, delegate_seat, delegate_shm, delegate_xdg_shell, delegate_xdg_window,
    registry_handlers,
};

use crate::HobBackend;
use crate::layout::HitBoxRegistry;
use crate::proto::{
    Anchor, BackendError, Frame, InputEvent, KeyModifiers, Layer, MouseButton, SurfaceConfig,
    SurfaceRole, TextMetrics,
};
use crate::render::{CairoRenderer, OffscreenBuffer, PangoTextMeasurer, Renderer, TextMeasurer};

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
    pub keymap_loaded: bool,
}

/// Shell protocol adapter metadata selected from `SurfaceConfig::role`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WaylandSurfaceAdapter {
    Xdg(XdgSurfaceAdapter),
    Layer(LayerSurfaceAdapter),
}

/// Converts a Linux evdev button code into a normalized [`MouseButton`].
pub fn evdev_button_to_mouse_button(code: u32) -> MouseButton {
    match code {
        BTN_LEFT => MouseButton::Left,
        BTN_RIGHT => MouseButton::Right,
        BTN_MIDDLE => MouseButton::Middle,
        other => MouseButton::Other(other),
    }
}

/// Converts SCTK/XKB keyboard modifiers into normalized [`KeyModifiers`].
pub fn sctk_modifiers_to_key_modifiers(mods: Modifiers) -> KeyModifiers {
    KeyModifiers {
        shift: mods.shift,
        ctrl: mods.ctrl,
        alt: mods.alt,
        logo: mods.logo,
    }
}

/// Converts `hob` [`Anchor`] flags into `zwlr_layer_surface_v1` anchor flags.
pub fn anchor_to_wlr(anchor: Anchor) -> WlrAnchor {
    let mut out = WlrAnchor::empty();
    if anchor.top {
        out |= WlrAnchor::TOP;
    }
    if anchor.bottom {
        out |= WlrAnchor::BOTTOM;
    }
    if anchor.left {
        out |= WlrAnchor::LEFT;
    }
    if anchor.right {
        out |= WlrAnchor::RIGHT;
    }
    out
}

/// Converts `hob` [`Layer`] into `zwlr_layer_shell_v1` [`WlrLayer`].
pub fn layer_to_wlr(layer: Layer) -> WlrLayer {
    match layer {
        Layer::Background => WlrLayer::Background,
        Layer::Bottom => WlrLayer::Bottom,
        Layer::Top => WlrLayer::Top,
        Layer::Overlay => WlrLayer::Overlay,
    }
}

/// Filters XKB UTF-8 text output, dropping empty or pure ASCII control strings.
pub fn filter_text_input(utf8: Option<&str>) -> Option<String> {
    let s = utf8?;
    if s.is_empty() || s.chars().all(|c| c.is_control()) {
        return None;
    }
    Some(s.to_string())
}

enum ActiveSurface {
    Xdg(Window),
    Layer(LayerSurface),
}

impl ActiveSurface {
    fn wl_surface(&self) -> &wl_surface::WlSurface {
        match self {
            Self::Xdg(w) => w.wl_surface(),
            Self::Layer(l) => l.wl_surface(),
        }
    }
}

struct WaylandState {
    registry_state: RegistryState,
    seat_state: SctkSeatState,
    output_state: OutputState,
    shm: Shm,
    pool: SlotPool,
    surface: ActiveSurface,
    keyboard: Option<wl_keyboard::WlKeyboard>,
    pointer: Option<wl_pointer::WlPointer>,
    events: VecDeque<InputEvent>,
    hit_boxes: HitBoxRegistry,
    seat: SeatState,
    width: u32,
    height: u32,
    scale_factor: f32,
    configured: bool,
    pending_frame: Option<Frame>,
    renderer: CairoRenderer,
    render_buf: OffscreenBuffer,
}

impl WaylandState {
    fn render_and_commit(&mut self, frame: &Frame) -> Result<(), BackendError> {
        let width = frame.width.max(1);
        let height = frame.height.max(1);
        let stride = (width * 4) as i32;
        let needed = (stride as usize)
            .checked_mul(height as usize)
            .ok_or_else(|| BackendError::InvalidArgument("frame dimensions overflow".into()))?;
        if self.pool.len() < needed {
            self.pool
                .resize(needed)
                .map_err(|e| BackendError::Io(format!("wl_shm pool resize failed: {e}")))?;
        }

        self.renderer.render_frame(frame, &mut self.render_buf);

        let (buffer, canvas) = self
            .pool
            .create_buffer(width as i32, height as i32, stride, wl_shm::Format::Argb8888)
            .map_err(|e| BackendError::Io(format!("wl_shm buffer allocation failed: {e}")))?;

        let pixels = self.render_buf.pixels();
        let copy_len = pixels.len().saturating_mul(4).min(canvas.len());
        let mut dst = 0usize;
        for &px in pixels {
            if dst + 4 > copy_len {
                break;
            }
            canvas[dst..dst + 4].copy_from_slice(&px.to_ne_bytes());
            dst += 4;
        }

        let wl_surface = self.surface.wl_surface();
        buffer
            .attach_to(wl_surface)
            .map_err(|e| BackendError::Io(format!("wl_buffer attach failed: {e}")))?;
        wl_surface.damage_buffer(0, 0, width as i32, height as i32);
        wl_surface.commit();
        Ok(())
    }

    fn flush_pending_frame(&mut self) {
        if let Some(frame) = self.pending_frame.take() {
            let _ = self.render_and_commit(&frame);
        }
    }
}

impl CompositorHandler for WaylandState {
    fn scale_factor_changed(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _surface: &wl_surface::WlSurface,
        new_factor: i32,
    ) {
        if new_factor > 0 {
            self.scale_factor = new_factor as f32;
            self.events.push_back(InputEvent::Resize {
                width: self.width,
                height: self.height,
                scale_factor: self.scale_factor,
            });
        }
    }

    fn transform_changed(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _surface: &wl_surface::WlSurface,
        _new_transform: wl_output::Transform,
    ) {
    }

    fn frame(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _surface: &wl_surface::WlSurface,
        _time: u32,
    ) {
    }

    fn surface_enter(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _surface: &wl_surface::WlSurface,
        _output: &wl_output::WlOutput,
    ) {
    }

    fn surface_leave(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _surface: &wl_surface::WlSurface,
        _output: &wl_output::WlOutput,
    ) {
    }
}

impl OutputHandler for WaylandState {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.output_state
    }

    fn new_output(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _output: wl_output::WlOutput,
    ) {
    }

    fn update_output(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _output: wl_output::WlOutput,
    ) {
    }

    fn output_destroyed(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _output: wl_output::WlOutput,
    ) {
    }
}

impl ShmHandler for WaylandState {
    fn shm_state(&mut self) -> &mut Shm {
        &mut self.shm
    }
}

impl SeatHandler for WaylandState {
    fn seat_state(&mut self) -> &mut SctkSeatState {
        &mut self.seat_state
    }

    fn new_seat(&mut self, _conn: &Connection, _qh: &QueueHandle<Self>, _seat: wl_seat::WlSeat) {}

    fn new_capability(
        &mut self,
        _conn: &Connection,
        qh: &QueueHandle<Self>,
        seat: wl_seat::WlSeat,
        capability: Capability,
    ) {
        if capability == Capability::Keyboard
            && self.keyboard.is_none()
            && let Ok(kb) = self.seat_state.get_keyboard(qh, &seat, None)
        {
            self.keyboard = Some(kb);
        }
        if capability == Capability::Pointer
            && self.pointer.is_none()
            && let Ok(ptr) = self.seat_state.get_pointer(qh, &seat)
        {
            self.pointer = Some(ptr);
        }
    }

    fn remove_capability(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _seat: wl_seat::WlSeat,
        capability: Capability,
    ) {
        if capability == Capability::Keyboard
            && let Some(kb) = self.keyboard.take()
        {
            kb.release();
        }
        if capability == Capability::Pointer
            && let Some(ptr) = self.pointer.take()
        {
            ptr.release();
        }
    }

    fn remove_seat(&mut self, _conn: &Connection, _qh: &QueueHandle<Self>, _seat: wl_seat::WlSeat) {}
}

impl KeyboardHandler for WaylandState {
    fn enter(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _keyboard: &wl_keyboard::WlKeyboard,
        _surface: &wl_surface::WlSurface,
        _serial: u32,
        _raw: &[u32],
        _keysyms: &[Keysym],
    ) {
        self.seat.keyboard_focused = true;
        self.events
            .push_back(InputEvent::FocusChanged { focused: true });
    }

    fn leave(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _keyboard: &wl_keyboard::WlKeyboard,
        _surface: &wl_surface::WlSurface,
        _serial: u32,
    ) {
        self.seat.keyboard_focused = false;
        self.events
            .push_back(InputEvent::FocusChanged { focused: false });
    }

    fn press_key(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _keyboard: &wl_keyboard::WlKeyboard,
        _serial: u32,
        event: KeyEvent,
    ) {
        self.events.push_back(InputEvent::KeyDown {
            keycode: event.raw_code,
            keysym: event.keysym.raw(),
            modifiers: self.seat.modifiers,
        });
        if let Some(text) = filter_text_input(event.utf8.as_deref()) {
            self.events.push_back(InputEvent::TextInput { text });
        }
    }

    fn repeat_key(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _keyboard: &wl_keyboard::WlKeyboard,
        _serial: u32,
        event: KeyEvent,
    ) {
        self.events.push_back(InputEvent::KeyDown {
            keycode: event.raw_code,
            keysym: event.keysym.raw(),
            modifiers: self.seat.modifiers,
        });
        if let Some(text) = filter_text_input(event.utf8.as_deref()) {
            self.events.push_back(InputEvent::TextInput { text });
        }
    }

    fn release_key(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _keyboard: &wl_keyboard::WlKeyboard,
        _serial: u32,
        event: KeyEvent,
    ) {
        self.events.push_back(InputEvent::KeyUp {
            keycode: event.raw_code,
            keysym: event.keysym.raw(),
            modifiers: self.seat.modifiers,
        });
    }

    fn update_modifiers(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _keyboard: &wl_keyboard::WlKeyboard,
        _serial: u32,
        modifiers: Modifiers,
        _raw_modifiers: RawModifiers,
        _layout: u32,
    ) {
        self.seat.modifiers = sctk_modifiers_to_key_modifiers(modifiers);
    }

    fn update_keymap(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _keyboard: &wl_keyboard::WlKeyboard,
        _keymap: smithay_client_toolkit::seat::keyboard::Keymap<'_>,
    ) {
        self.seat.keymap_loaded = true;
    }
}

impl PointerHandler for WaylandState {
    fn pointer_frame(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _pointer: &wl_pointer::WlPointer,
        events: &[PointerEvent],
    ) {
        for ev in events {
            let x = ev.position.0 as f32;
            let y = ev.position.1 as f32;
            self.seat.pointer_x = x;
            self.seat.pointer_y = y;
            let hit_id = self.hit_boxes.hit_test_id(x, y);
            match ev.kind {
                PointerEventKind::Enter { .. } => {
                    self.seat.pointer_focused = true;
                    self.events.push_back(InputEvent::PointerMove {
                        x,
                        y,
                        hit_id,
                    });
                }
                PointerEventKind::Leave { .. } => {
                    self.seat.pointer_focused = false;
                }
                PointerEventKind::Motion { .. } => {
                    self.events.push_back(InputEvent::PointerMove {
                        x,
                        y,
                        hit_id,
                    });
                }
                PointerEventKind::Press { button, .. } => {
                    self.events.push_back(InputEvent::PointerButton {
                        x,
                        y,
                        button: evdev_button_to_mouse_button(button),
                        pressed: true,
                        hit_id,
                        modifiers: self.seat.modifiers,
                    });
                }
                PointerEventKind::Release { button, .. } => {
                    self.events.push_back(InputEvent::PointerButton {
                        x,
                        y,
                        button: evdev_button_to_mouse_button(button),
                        pressed: false,
                        hit_id,
                        modifiers: self.seat.modifiers,
                    });
                }
                PointerEventKind::Axis {
                    horizontal,
                    vertical,
                    ..
                } => {
                    let dx = if horizontal.value120 != 0 {
                        horizontal.value120 as f32 / 120.0
                    } else {
                        horizontal.absolute as f32
                    };
                    let dy = if vertical.value120 != 0 {
                        vertical.value120 as f32 / 120.0
                    } else {
                        vertical.absolute as f32
                    };
                    self.events.push_back(InputEvent::PointerScroll {
                        x,
                        y,
                        dx,
                        dy,
                        hit_id,
                    });
                }
            }
        }
    }
}

impl WindowHandler for WaylandState {
    fn request_close(&mut self, _conn: &Connection, _qh: &QueueHandle<Self>, _window: &Window) {
        self.events.push_back(InputEvent::CloseRequested);
    }

    fn configure(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _window: &Window,
        configure: WindowConfigure,
        _serial: u32,
    ) {
        if let Some(w) = configure.new_size.0 {
            self.width = w.get();
        }
        if let Some(h) = configure.new_size.1 {
            self.height = h.get();
        }
        self.configured = true;
        self.events.push_back(InputEvent::Resize {
            width: self.width,
            height: self.height,
            scale_factor: self.scale_factor,
        });
        self.flush_pending_frame();
    }
}

impl LayerShellHandler for WaylandState {
    fn closed(&mut self, _conn: &Connection, _qh: &QueueHandle<Self>, _layer: &LayerSurface) {
        self.events.push_back(InputEvent::CloseRequested);
    }

    fn configure(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _layer: &LayerSurface,
        configure: LayerSurfaceConfigure,
        _serial: u32,
    ) {
        if configure.new_size.0 > 0 {
            self.width = configure.new_size.0;
        }
        if configure.new_size.1 > 0 {
            self.height = configure.new_size.1;
        }
        self.configured = true;
        self.events.push_back(InputEvent::Resize {
            width: self.width,
            height: self.height,
            scale_factor: self.scale_factor,
        });
        self.flush_pending_frame();
    }
}

impl ProvidesRegistryState for WaylandState {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry_state
    }

    registry_handlers![OutputState, SctkSeatState];
}

delegate_compositor!(WaylandState);
delegate_output!(WaylandState);
delegate_shm!(WaylandState);
delegate_seat!(WaylandState);
delegate_keyboard!(WaylandState);
delegate_pointer!(WaylandState);
delegate_xdg_shell!(WaylandState);
delegate_xdg_window!(WaylandState);
delegate_layer!(WaylandState);
delegate_registry!(WaylandState);

/// Wrapper confining `calloop::EventLoop`'s internal `Rc` strictly inside `WaylandBackend`.
///
/// # Safety
/// No `LoopHandle` or internal `Rc` is ever cloned or exposed outside `WaylandBackend`, and
/// `GobHob` accesses the backend exclusively through a `std::sync::Mutex`.
struct SendEventLoop(EventLoop<'static, WaylandState>);

unsafe impl Send for SendEventLoop {}

/// Live Wayland client backend handle (`xdg-shell` and `wlr-layer-shell`).
pub struct WaylandBackend {
    config: SurfaceConfig,
    surface_adapter: WaylandSurfaceAdapter,
    conn: Connection,
    event_loop: SendEventLoop,
    state: WaylandState,
    ping: Ping,
    measurer: PangoTextMeasurer,
}

impl std::fmt::Debug for WaylandBackend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WaylandBackend")
            .field("config", &self.config)
            .field("configured", &self.state.configured)
            .finish()
    }
}

impl WaylandBackend {
    pub fn new(config: SurfaceConfig) -> Result<Self, BackendError> {
        let conn = Connection::connect_to_env()
            .map_err(|e| BackendError::Io(format!("failed to connect to Wayland display: {e}")))?;
        let (globals, event_queue) = registry_queue_init::<WaylandState>(&conn)
            .map_err(|e| BackendError::Io(format!("failed to initialize Wayland registry: {e}")))?;
        let qh = event_queue.handle();

        let compositor = CompositorState::bind(&globals, &qh)
            .map_err(|e| BackendError::Unsupported(format!("wl_compositor unavailable: {e}")))?;
        let shm = Shm::bind(&globals, &qh)
            .map_err(|e| BackendError::Unsupported(format!("wl_shm unavailable: {e}")))?;
        let wl_surface = compositor.create_surface(&qh);

        let width = config.width.max(1);
        let height = config.height.max(1);
        let (surface, surface_adapter) = match config.role {
            SurfaceRole::XdgToplevel => {
                let xdg_shell = XdgShell::bind(&globals, &qh).map_err(|e| {
                    BackendError::Unsupported(format!("compositor does not support xdg-shell: {e}"))
                })?;
                let window =
                    xdg_shell.create_window(wl_surface, WindowDecorations::RequestServer, &qh);
                window.set_title(&config.title);
                window.set_app_id(&config.app_id);
                window.commit();
                (
                    ActiveSurface::Xdg(window),
                    WaylandSurfaceAdapter::Xdg(XdgSurfaceAdapter::from_config(&config)),
                )
            }
            SurfaceRole::LayerShell => {
                let layer_shell = LayerShell::bind(&globals, &qh).map_err(|_| {
                    BackendError::Unsupported(
                        "compositor does not support zwlr_layer_shell_v1".into(),
                    )
                })?;
                let layer_cfg = config.layer_shell.clone().unwrap_or_default();
                let layer = layer_shell.create_layer_surface(
                    &qh,
                    wl_surface,
                    layer_to_wlr(layer_cfg.layer),
                    Some(layer_cfg.namespace.clone()),
                    None,
                );
                layer.set_anchor(anchor_to_wlr(layer_cfg.anchor));
                layer.set_exclusive_zone(layer_cfg.exclusive_zone);
                layer.set_keyboard_interactivity(if layer_cfg.keyboard_interactivity {
                    KeyboardInteractivity::OnDemand
                } else {
                    KeyboardInteractivity::None
                });
                layer.set_size(width, height);
                layer.commit();
                (
                    ActiveSurface::Layer(layer),
                    WaylandSurfaceAdapter::Layer(LayerSurfaceAdapter::from_config(&config)),
                )
            }
        };

        let initial_bytes = (width as usize)
            .checked_mul(height as usize)
            .and_then(|n| n.checked_mul(4))
            .ok_or_else(|| BackendError::InvalidArgument("surface dimensions overflow".into()))?;
        let pool = SlotPool::new(initial_bytes, &shm)
            .map_err(|e| BackendError::Io(format!("failed to create wl_shm SlotPool: {e}")))?;

        let state = WaylandState {
            registry_state: RegistryState::new(&globals),
            seat_state: SctkSeatState::new(&globals, &qh),
            output_state: OutputState::new(&globals, &qh),
            shm,
            pool,
            surface,
            keyboard: None,
            pointer: None,
            events: VecDeque::new(),
            hit_boxes: HitBoxRegistry::new(),
            seat: SeatState::default(),
            width,
            height,
            scale_factor: if config.scale_factor > 0.0 {
                config.scale_factor
            } else {
                1.0
            },
            configured: false,
            pending_frame: None,
            renderer: CairoRenderer::new(),
            render_buf: OffscreenBuffer::new(width, height),
        };

        let event_loop: EventLoop<'static, WaylandState> = EventLoop::try_new()
            .map_err(|e| BackendError::Io(format!("failed to create calloop EventLoop: {e}")))?;
        let handle = event_loop.handle();
        WaylandSource::new(conn.clone(), event_queue)
            .insert(handle.clone())
            .map_err(|e| BackendError::Io(format!("failed to insert WaylandSource: {e}")))?;

        let (ping, ping_source) = make_ping()
            .map_err(|e| BackendError::Io(format!("failed to create calloop ping: {e}")))?;
        handle
            .insert_source(ping_source, |_, _, state: &mut WaylandState| {
                state.events.push_back(InputEvent::Wake);
            })
            .map_err(|e| BackendError::Io(format!("failed to insert wake ping source: {e}")))?;

        Ok(Self {
            config,
            surface_adapter,
            conn,
            event_loop: SendEventLoop(event_loop),
            state,
            ping,
            measurer: PangoTextMeasurer::new(),
        })
    }

    pub fn config(&self) -> &SurfaceConfig {
        &self.config
    }

    pub fn surface_adapter(&self) -> &WaylandSurfaceAdapter {
        &self.surface_adapter
    }

    pub fn seat(&self) -> &SeatState {
        &self.state.seat
    }

    pub fn shm_desc(&self) -> Option<ShmPoolDesc> {
        ShmPoolDesc::argb8888(self.state.width, self.state.height)
    }
}

impl HobBackend for WaylandBackend {
    fn poll_event(&mut self) -> Result<Option<InputEvent>, BackendError> {
        self.poll_event_timeout(0)
    }

    fn poll_event_timeout(&mut self, timeout_ms: i64) -> Result<Option<InputEvent>, BackendError> {
        if let Some(ev) = self.state.events.pop_front() {
            return Ok(Some(ev));
        }
        let _ = self.conn.flush();
        let timeout = if timeout_ms < 0 {
            None
        } else if timeout_ms == 0 {
            Some(Duration::ZERO)
        } else {
            Some(Duration::from_millis(timeout_ms as u64))
        };
        self.event_loop
            .0
            .dispatch(timeout, &mut self.state)
            .map_err(|e| BackendError::Io(format!("calloop dispatch failed: {e}")))?;
        Ok(self.state.events.pop_front())
    }

    fn submit_frame(&mut self, frame: Frame) -> Result<(), BackendError> {
        self.config.width = frame.width;
        self.config.height = frame.height;
        self.config.scale_factor = frame.scale_factor;
        self.state
            .hit_boxes
            .replace_all(frame.hit_boxes.iter().cloned());
        if !self.state.configured {
            self.state.pending_frame = Some(frame);
            return Ok(());
        }
        self.state.render_and_commit(&frame)
    }

    fn measure_text(&self, text: &str, font_size: f32) -> TextMetrics {
        self.measurer.measure_text(text, font_size)
    }

    fn wake(&mut self) -> Result<(), BackendError> {
        self.ping.ping();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn evdev_button_and_modifier_mapping() {
        assert_eq!(evdev_button_to_mouse_button(0x110), MouseButton::Left);
        assert_eq!(evdev_button_to_mouse_button(0x111), MouseButton::Right);
        assert_eq!(evdev_button_to_mouse_button(0x112), MouseButton::Middle);
        assert_eq!(evdev_button_to_mouse_button(0x113), MouseButton::Other(0x113));

        let mods = Modifiers {
            ctrl: true,
            alt: false,
            shift: true,
            caps_lock: false,
            logo: true,
            num_lock: false,
        };
        assert_eq!(
            sctk_modifiers_to_key_modifiers(mods),
            KeyModifiers {
                shift: true,
                ctrl: true,
                alt: false,
                logo: true,
            }
        );
    }

    #[test]
    fn anchor_layer_and_text_input_helpers() {
        let a = anchor_to_wlr(Anchor {
            top: true,
            left: true,
            right: false,
            bottom: true,
        });
        assert!(a.contains(WlrAnchor::TOP));
        assert!(a.contains(WlrAnchor::LEFT));
        assert!(a.contains(WlrAnchor::BOTTOM));
        assert!(!a.contains(WlrAnchor::RIGHT));

        assert_eq!(layer_to_wlr(Layer::Background), WlrLayer::Background);
        assert_eq!(layer_to_wlr(Layer::Overlay), WlrLayer::Overlay);

        assert_eq!(filter_text_input(None), None);
        assert_eq!(filter_text_input(Some("")), None);
        assert_eq!(filter_text_input(Some("\n")), None);
        assert_eq!(filter_text_input(Some("\u{0003}")), None);
        assert_eq!(filter_text_input(Some("a")), Some("a".to_string()));
        assert_eq!(filter_text_input(Some("日本語")), Some("日本語".to_string()));
    }
}
