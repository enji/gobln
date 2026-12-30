//! Smithay compositor state integrating `Config` and `LayoutState`.

use std::collections::HashMap;
use std::process::Command;
use std::sync::Arc;

use smithay::backend::input::{
    AbsolutePositionEvent, Axis, ButtonState, Event, InputBackend, InputEvent, KeyState,
    KeyboardKeyEvent, PointerAxisEvent, PointerButtonEvent,
};
use smithay::desktop::{LayerSurface, Window, layer_map_for_output};
use smithay::input::keyboard::{FilterResult, KeysymHandle, ModifiersState, XkbConfig};
use smithay::input::pointer::{AxisFrame, ButtonEvent, MotionEvent};
use smithay::input::{Seat, SeatHandler, SeatState};
use smithay::output::{Output, PhysicalProperties, Subpixel};
use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel;
use smithay::reexports::wayland_server::protocol::wl_buffer;
use smithay::reexports::wayland_server::protocol::wl_output::WlOutput;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::{Client, DisplayHandle, Resource};
use smithay::utils::{Logical, Point, Rectangle, SERIAL_COUNTER, Size};
use smithay::wayland::buffer::BufferHandler;
use smithay::wayland::compositor::{
    CompositorClientState, CompositorHandler, CompositorState, get_parent, is_sync_subsurface,
};
use smithay::wayland::output::{OutputHandler, OutputManagerState};
use smithay::wayland::shell::wlr_layer::{
    Layer as WlrLayer, LayerSurface as WlrLayerSurface,
    WlrLayerShellHandler, WlrLayerShellState,
};
use smithay::wayland::shell::xdg::{
    PopupSurface, PositionerState, ToplevelSurface, XdgShellHandler, XdgShellState,
    XdgToplevelSurfaceData,
};
use smithay::wayland::shm::{ShmHandler, ShmState};
use smithay::wayland::compositor::with_states;
use smithay::{
    delegate_compositor, delegate_layer_shell, delegate_output, delegate_seat, delegate_shm,
    delegate_xdg_shell,
};
use tracing::{error, info, warn};

use crate::config::{
    CompiledKeybinds, Config, ModState, WmAction, default_config_path, load_config_from_path,
};
use crate::layout::{GeomRect, LayoutState};

/// Per-client Wayland state required by Smithay's compositor protocol.
#[derive(Default)]
pub struct ClientState {
    pub compositor_state: CompositorClientState,
}

impl smithay::reexports::wayland_server::backend::ClientData for ClientState {
    fn initialized(&self, _client_id: smithay::reexports::wayland_server::backend::ClientId) {}
    fn disconnected(
        &self,
        _client_id: smithay::reexports::wayland_server::backend::ClientId,
        _reason: smithay::reexports::wayland_server::backend::DisconnectReason,
    ) {
    }
}

/// Tracked top-level window entry linked to a `LayoutState` id.
pub struct WindowEntry {
    pub window: Window,
    pub rect: GeomRect,
    #[allow(dead_code)]
    pub is_floating: bool,
    pub has_committed_buffer: bool,
    pub last_configured_size: Option<(i32, i32)>,
}

/// Primary compositor state for `hob-wm`.
pub struct HobWmState {
    pub display_handle: DisplayHandle,
    pub start_time: std::time::Instant,
    pub running: bool,
    pub config: Config,
    pub config_path: Option<std::path::PathBuf>,
    pub keybinds: CompiledKeybinds,
    pub layout: LayoutState<u64>,
    pub next_win_id: u64,
    pub windows: HashMap<u64, WindowEntry>,
    pub surface_to_id: HashMap<smithay::reexports::wayland_server::backend::ObjectId, u64>,
    pub output: Output,
    pub output_size: Size<i32, Logical>,
    pub pointer_location: Point<f64, Logical>,
    pub last_workarea: GeomRect,
    pub last_focused_surface: Option<smithay::reexports::wayland_server::backend::ObjectId>,

    pub compositor_state: CompositorState,
    pub shm_state: ShmState,
    pub xdg_shell_state: XdgShellState,
    pub layer_shell_state: WlrLayerShellState,
    pub seat_state: SeatState<Self>,
    #[allow(dead_code)]
    pub output_manager_state: OutputManagerState,
    pub seat: Seat<Self>,
}

impl HobWmState {
    pub fn new(display_handle: DisplayHandle, initial_size: Size<i32, Logical>) -> Self {
        let config_path = default_config_path();
        let config = match load_config_from_path(config_path.as_ref()) {
            Ok(c) => c,
            Err(e) => {
                warn!("failed to load config ({e}); using compiled-in defaults");
                Config::default()
            }
        };
        let keybinds = CompiledKeybinds::compile(&config).expect("default keybinds must compile");
        let layout = LayoutState::new(
            config.layout.default_split_ratio,
            config.layout.new_window_order.clone(),
        );

        let compositor_state = CompositorState::new::<Self>(&display_handle);
        let shm_state = ShmState::new::<Self>(&display_handle, vec![]);
        let xdg_shell_state = XdgShellState::new::<Self>(&display_handle);
        let layer_shell_state = WlrLayerShellState::new::<Self>(&display_handle);
        let mut seat_state = SeatState::new();
        let output_manager_state = OutputManagerState::new_with_xdg_output::<Self>(&display_handle);

        let mut seat = seat_state.new_wl_seat(&display_handle, "hob-seat");
        seat.add_keyboard(XkbConfig::default(), 200, 25)
            .expect("failed to initialize xkb keyboard");
        seat.add_pointer();

        let output = Output::new(
            "HOB-1".to_string(),
            PhysicalProperties {
                size: (0, 0).into(),
                subpixel: Subpixel::Unknown,
                make: "hob-wm".to_string(),
                model: "winit".to_string(),
            },
        );
        let mode = smithay::output::Mode {
            size: (initial_size.w, initial_size.h).into(),
            refresh: 60_000,
        };
        output.change_current_state(Some(mode), None, None, Some((0, 0).into()));
        output.set_preferred(mode);
        let _global = output.create_global::<Self>(&display_handle);

        Self {
            display_handle,
            start_time: std::time::Instant::now(),
            running: true,
            config,
            config_path,
            keybinds,
            layout,
            next_win_id: 1,
            windows: HashMap::new(),
            surface_to_id: HashMap::new(),
            output,
            output_size: initial_size,
            pointer_location: (initial_size.w as f64 / 2.0, initial_size.h as f64 / 2.0).into(),
            last_workarea: GeomRect::new(0, 0, initial_size.w, initial_size.h),
            last_focused_surface: None,
            compositor_state,
            shm_state,
            xdg_shell_state,
            layer_shell_state,
            seat_state,
            output_manager_state,
            seat,
        }
    }

    pub fn resize_output(&mut self, new_size: Size<i32, Logical>) {
        if new_size.w <= 0 || new_size.h <= 0 || new_size == self.output_size {
            return;
        }
        self.output_size = new_size;
        let mode = smithay::output::Mode {
            size: (new_size.w, new_size.h).into(),
            refresh: 60_000,
        };
        self.output
            .change_current_state(Some(mode), None, None, Some((0, 0).into()));
        self.output.set_preferred(mode);
        {
            let mut map = layer_map_for_output(&self.output);
            map.arrange();
        }
        self.apply_layout();
    }

    /// Computes usable workarea inside `output_size` minus `Top` layer `exclusive_zone`s.
    pub fn workarea(&self) -> GeomRect {
        let map = layer_map_for_output(&self.output);
        let zone = map.non_exclusive_zone();
        if zone.size.w > 0 && zone.size.h > 0 {
            GeomRect::new(zone.loc.x, zone.loc.y, zone.size.w, zone.size.h)
        } else {
            GeomRect::new(0, 0, self.output_size.w, self.output_size.h)
        }
    }

    /// Applies layout geometries and sends `xdg_toplevel::configure` to visible tiled windows.
    pub fn apply_layout(&mut self) {
        let work = self.workarea();
        self.last_workarea = work;
        let geoms = self.layout.compute_geometries(work);
        for (id, rect) in geoms {
            if let Some(entry) = self.windows.get_mut(&id) {
                let target_size = (rect.width.max(1), rect.height.max(1));
                entry.rect = rect;
                if let Some(toplevel) = entry.window.toplevel() {
                    let is_fs = matches!(self.layout.mode, crate::layout::Mode::Fullscreen(fw) if fw == id);
                    let is_focused = self.layout.focused == Some(id);
                    let needs_configure = entry.last_configured_size != Some(target_size)
                        || toplevel.with_pending_state(|state| {
                            let prev_fs = state.states.contains(xdg_toplevel::State::Fullscreen);
                            let prev_act = state.states.contains(xdg_toplevel::State::Activated);
                            state.size = Some(target_size.into());
                            if is_fs {
                                state.states.set(xdg_toplevel::State::Fullscreen);
                            } else {
                                state.states.unset(xdg_toplevel::State::Fullscreen);
                            }
                            if is_focused {
                                state.states.set(xdg_toplevel::State::Activated);
                            } else {
                                state.states.unset(xdg_toplevel::State::Activated);
                            }
                            prev_fs != is_fs || prev_act != is_focused
                        });
                    let initial_sent = with_states(toplevel.wl_surface(), |states| {
                        states
                            .data_map
                            .get::<XdgToplevelSurfaceData>()
                            .and_then(|d| d.lock().ok().map(|inner| inner.initial_configure_sent))
                            .unwrap_or(false)
                    });
                    if needs_configure || !initial_sent {
                        entry.last_configured_size = Some(target_size);
                        toplevel.send_configure();
                    }
                }
            }
        }
        self.sync_focus();
    }

    pub fn sync_focus(&mut self) {
        let target_surface = self
            .layout
            .focused
            .and_then(|id| self.windows.get(&id))
            .and_then(|entry| entry.window.toplevel().map(|t| t.wl_surface().clone()));
        let target_id = target_surface.as_ref().map(|s| s.id());
        let serial = SERIAL_COUNTER.next_serial();
        if let Some(kb) = self.seat.get_keyboard() {
            if self.last_focused_surface != target_id {
                info!(
                    "keyboard.set_focus -> win={:?} surface={:?}",
                    self.layout.focused, target_id
                );
                self.last_focused_surface = target_id;
            }
            kb.set_focus(self, target_surface, serial);
        }
    }

    pub fn should_float(&self, app_id: &str) -> bool {
        self.config
            .rules
            .float
            .iter()
            .any(|rule| rule.app_id == app_id)
    }

    pub fn window_under(&self, pos: Point<f64, Logical>) -> Option<(u64, Point<f64, Logical>)> {
        let order = self.layout.compute_render_order(&self.config.layout.z_order);
        for id in order.into_iter().rev() {
            if let Some(entry) = self.windows.get(&id) {
                let r = Rectangle::new(
                    (entry.rect.x as f64, entry.rect.y as f64).into(),
                    (entry.rect.width as f64, entry.rect.height as f64).into(),
                );
                if r.contains(pos) {
                    return Some((id, (entry.rect.x as f64, entry.rect.y as f64).into()));
                }
            }
        }
        None
    }

    pub fn process_input_event<I: InputBackend>(&mut self, event: InputEvent<I>) {
        match event {
            InputEvent::Keyboard { event } => {
                let serial = SERIAL_COUNTER.next_serial();
                let time = Event::time_msec(&event);
                let Some(kb) = self.seat.get_keyboard() else {
                    return;
                };
                let keycode = event.key_code();
                let state = event.state();
                let action = kb.input::<WmAction, _>(
                    self,
                    keycode,
                    state,
                    serial,
                    time,
                    |wm, mods: &ModifiersState, handle: KeysymHandle<'_>| {
                        if state != KeyState::Pressed {
                            return FilterResult::Forward;
                        }
                        let m = ModState {
                            super_key: mods.logo,
                            alt: mods.alt,
                            shift: mods.shift,
                            ctrl: mods.ctrl,
                        };
                        let sym = handle.modified_sym().raw();
                        match wm.keybinds.match_action(m, sym) {
                            Some(act) => FilterResult::Intercept(act),
                            None => FilterResult::Forward,
                        }
                    },
                );
                if let Some(act) = action {
                    self.handle_action(act);
                }
            }
            InputEvent::PointerMotionAbsolute { event } => {
                let pos = event.position_transformed(self.output_size);
                self.pointer_location = pos;
                let serial = SERIAL_COUNTER.next_serial();
                let time = Event::time_msec(&event);
                let focus = self.window_under(pos).and_then(|(id, loc)| {
                    self.windows
                        .get(&id)
                        .and_then(|e| e.window.toplevel().map(|t| (t.wl_surface().clone(), loc)))
                });
                if let Some(ptr) = self.seat.get_pointer() {
                    ptr.motion(
                        self,
                        focus,
                        &MotionEvent {
                            location: pos,
                            serial,
                            time,
                        },
                    );
                    ptr.frame(self);
                }
            }
            InputEvent::PointerButton { event } => {
                let serial = SERIAL_COUNTER.next_serial();
                let time = Event::time_msec(&event);
                let button = event.button_code();
                let button_state = event.state();
                if button_state == ButtonState::Pressed
                    && let Some((id, _)) = self.window_under(self.pointer_location)
                {
                    self.layout.focus_window(id);
                    self.apply_layout();
                }
                if let Some(ptr) = self.seat.get_pointer() {
                    ptr.button(
                        self,
                        &ButtonEvent {
                            button,
                            state: button_state,
                            serial,
                            time,
                        },
                    );
                    ptr.frame(self);
                }
            }
            InputEvent::PointerAxis { event } => {
                let time = Event::time_msec(&event);
                let mut frame = AxisFrame::new(time).source(event.source());
                if let Some(v) = event.amount(Axis::Horizontal) {
                    frame = frame.value(Axis::Horizontal, v);
                }
                if let Some(v) = event.amount(Axis::Vertical) {
                    frame = frame.value(Axis::Vertical, v);
                }
                if let Some(ptr) = self.seat.get_pointer() {
                    ptr.axis(self, frame);
                    ptr.frame(self);
                }
            }
            _ => {}
        }
    }

    pub fn handle_action(&mut self, action: WmAction) {
        match action {
            WmAction::ToggleFullscreen => {
                self.layout.toggle_fullscreen();
                self.apply_layout();
            }
            WmAction::FocusToggleLr => {
                self.layout.focus_toggle_lr();
                self.apply_layout();
            }
            WmAction::FocusNextTab => {
                self.layout.focus_next_tab();
                self.apply_layout();
            }
            WmAction::FocusPrevTab => {
                self.layout.focus_prev_tab();
                self.apply_layout();
            }
            WmAction::SwapTabNext => {
                self.layout.swap_tab_next();
                self.apply_layout();
            }
            WmAction::SwapTabPrev => {
                self.layout.swap_tab_prev();
                self.apply_layout();
            }
            WmAction::MoveToOtherPanel => {
                self.layout.move_to_other_panel();
                self.apply_layout();
            }
            WmAction::CloseWindow => {
                if let Some(id) = self.layout.focused {
                    let mut to_close = vec![id];
                    if let Some(kids) = self.layout.children.get(&id) {
                        to_close.extend(kids.iter().copied());
                    }
                    for cid in to_close {
                        if let Some(entry) = self.windows.get(&cid)
                            && let Some(tl) = entry.window.toplevel()
                        {
                            tl.send_close();
                        }
                    }
                }
            }
            WmAction::SplitShrink => {
                self.layout.adjust_split(-0.05);
                self.apply_layout();
            }
            WmAction::SplitGrow => {
                self.layout.adjust_split(0.05);
                self.apply_layout();
            }
            WmAction::SpawnTerminal => {
                let cmd = self.config.commands.terminal.clone();
                spawn_detached(&cmd);
            }
            WmAction::SpawnLauncher => {
                let cmd = self.config.commands.launcher.clone();
                spawn_detached(&cmd);
            }
            WmAction::ReloadConfig => match load_config_from_path(self.config_path.as_ref()) {
                Ok(new_cfg) => match CompiledKeybinds::compile(&new_cfg) {
                    Ok(new_kb) => {
                        self.config = new_cfg;
                        self.keybinds = new_kb;
                        self.layout.new_window_order = self.config.layout.new_window_order.clone();
                        info!("reloaded config.toml");
                    }
                    Err(e) => error!("config reload rejected (invalid keybinds): {e}"),
                },
                Err(e) => error!("config reload failed (keeping previous config): {e}"),
            },
            WmAction::QuitWm => {
                info!("quit_wm triggered");
                self.running = false;
            }
        }
    }

    pub fn layer_surfaces_above(&self) -> Vec<(LayerSurface, Point<i32, Logical>)> {
        let map = layer_map_for_output(&self.output);
        let mut out = Vec::new();
        for layer in [WlrLayer::Overlay, WlrLayer::Top] {
            for ls in map.layers_on(layer) {
                if let Some(geom) = map.layer_geometry(ls) {
                    out.push((ls.clone(), geom.loc));
                }
            }
        }
        out
    }

    pub fn layer_surfaces_below(&self) -> Vec<(LayerSurface, Point<i32, Logical>)> {
        let map = layer_map_for_output(&self.output);
        let mut out = Vec::new();
        for layer in [WlrLayer::Bottom, WlrLayer::Background] {
            for ls in map.layers_on(layer) {
                if let Some(geom) = map.layer_geometry(ls) {
                    out.push((ls.clone(), geom.loc));
                }
            }
        }
        out
    }
}

fn spawn_detached(cmd: &str) {
    let trimmed = cmd.trim();
    if trimmed.is_empty() {
        return;
    }
    let mut parts = trimmed.split_whitespace();
    let Some(program) = parts.next() else {
        return;
    };
    if let Err(e) = Command::new(program).args(parts).spawn() {
        error!("failed to spawn `{trimmed}`: {e}");
    }
}

impl CompositorHandler for HobWmState {
    fn compositor_state(&mut self) -> &mut CompositorState {
        &mut self.compositor_state
    }

    fn client_compositor_state<'a>(&self, client: &'a Client) -> &'a CompositorClientState {
        &client
            .get_data::<ClientState>()
            .expect("client data missing")
            .compositor_state
    }

    fn commit(&mut self, surface: &WlSurface) {
        smithay::backend::renderer::utils::on_commit_buffer_handler::<Self>(surface);
        let mut needs_focus_refresh = false;
        let mut needs_configure_id: Option<u64> = None;

        if !is_sync_subsurface(surface) {
            let mut root = surface.clone();
            while let Some(parent) = get_parent(&root) {
                root = parent;
            }
            if let Some(&id) = self.surface_to_id.get(&root.id())
                && let Some(entry) = self.windows.get_mut(&id)
            {
                entry.window.on_commit();
                if let Some(tl) = entry.window.toplevel() {
                    let (initial_sent, has_buffer) = with_states(tl.wl_surface(), |states| {
                        let sent = states
                            .data_map
                            .get::<XdgToplevelSurfaceData>()
                            .and_then(|d| d.lock().ok().map(|inner| inner.initial_configure_sent))
                            .unwrap_or(false);
                        let has_buf = states
                            .data_map
                            .get::<smithay::backend::renderer::utils::RendererSurfaceStateUserData>()
                            .and_then(|u| u.lock().ok().map(|s| s.buffer().is_some()))
                            .unwrap_or(false);
                        (sent, has_buf)
                    });
                    if !initial_sent {
                        needs_configure_id = Some(id);
                    }
                    if has_buffer && !entry.has_committed_buffer {
                        entry.has_committed_buffer = true;
                        info!("first buffer commit for win={id} surface={:?}", root.id());
                        if self.layout.focused == Some(id) {
                            needs_focus_refresh = true;
                        }
                    }
                }
            }
        }

        if let Some(id) = needs_configure_id
            && let Some(entry) = self.windows.get(&id)
            && let Some(tl) = entry.window.toplevel()
        {
            tl.send_configure();
        }
        if needs_focus_refresh {
            self.last_focused_surface = None;
            self.sync_focus();
        }

        let work_before = self.last_workarea;
        {
            let mut map = layer_map_for_output(&self.output);
            map.arrange();
        }
        if self.workarea() != work_before {
            self.apply_layout();
        }
    }
}

impl BufferHandler for HobWmState {
    fn buffer_destroyed(&mut self, _buffer: &wl_buffer::WlBuffer) {}
}

impl ShmHandler for HobWmState {
    fn shm_state(&self) -> &ShmState {
        &self.shm_state
    }
}

impl XdgShellHandler for HobWmState {
    fn xdg_shell_state(&mut self) -> &mut XdgShellState {
        &mut self.xdg_shell_state
    }

    fn new_toplevel(&mut self, surface: ToplevelSurface) {
        let wl = surface.wl_surface().clone();
        let app_id = with_states(&wl, |states| {
            states
                .data_map
                .get::<XdgToplevelSurfaceData>()
                .and_then(|d| d.lock().ok().and_then(|inner| inner.app_id.clone()))
                .unwrap_or_default()
        });
        let id = self.next_win_id;
        self.next_win_id += 1;
        let is_floating = self.should_float(&app_id);
        let [fw, fh] = self.config.layout.floating_default_size;
        let initial_rect = if is_floating {
            GeomRect::new(40, 40, fw as i32, fh as i32)
        } else {
            self.workarea()
        };
        let window = Window::new_wayland_window(surface);
        self.surface_to_id.insert(wl.id(), id);
        self.windows.insert(
            id,
            WindowEntry {
                window,
                rect: initial_rect,
                is_floating,
                has_committed_buffer: false,
                last_configured_size: None,
            },
        );
        info!(
            "new_toplevel id={id} app_id={app_id:?} floating={is_floating} surface={:?}",
            wl.id()
        );
        if is_floating {
            self.layout.add_floating(id);
        } else {
            self.layout.add_window(id);
        }
        self.apply_layout();
    }

    fn toplevel_destroyed(&mut self, surface: ToplevelSurface) {
        let wl_id = surface.wl_surface().id();
        if let Some(id) = self.surface_to_id.remove(&wl_id) {
            let removed = self.layout.remove_window(id);
            for rid in removed {
                if let Some(entry) = self.windows.remove(&rid)
                    && let Some(tl) = entry.window.toplevel()
                {
                    let child_wl = tl.wl_surface().id();
                    self.surface_to_id.remove(&child_wl);
                    if rid != id {
                        tl.send_close();
                    }
                }
            }
            self.apply_layout();
        }
    }

    fn new_popup(&mut self, _surface: PopupSurface, _positioner: PositionerState) {}
    fn reposition_request(
        &mut self,
        _surface: PopupSurface,
        _positioner: PositionerState,
        _token: u32,
    ) {
    }
    fn move_request(
        &mut self,
        _surface: ToplevelSurface,
        _seat: smithay::reexports::wayland_server::protocol::wl_seat::WlSeat,
        _serial: smithay::utils::Serial,
    ) {
    }
    fn resize_request(
        &mut self,
        _surface: ToplevelSurface,
        _seat: smithay::reexports::wayland_server::protocol::wl_seat::WlSeat,
        _serial: smithay::utils::Serial,
        _edges: xdg_toplevel::ResizeEdge,
    ) {
    }
    fn grab(
        &mut self,
        _surface: PopupSurface,
        _seat: smithay::reexports::wayland_server::protocol::wl_seat::WlSeat,
        _serial: smithay::utils::Serial,
    ) {
    }
    fn fullscreen_request(
        &mut self,
        surface: ToplevelSurface,
        _output: Option<WlOutput>,
    ) {
        if let Some(&id) = self.surface_to_id.get(&surface.wl_surface().id()) {
            self.layout.mode = crate::layout::Mode::Fullscreen(id);
            self.layout.focused = Some(id);
            self.apply_layout();
        }
    }
    fn unfullscreen_request(&mut self, surface: ToplevelSurface) {
        if let Some(&id) = self.surface_to_id.get(&surface.wl_surface().id())
            && self.layout.mode == crate::layout::Mode::Fullscreen(id)
        {
            self.layout.mode = crate::layout::Mode::TwoPanel;
            self.layout.focused = Some(id);
            self.apply_layout();
        }
    }
}

impl WlrLayerShellHandler for HobWmState {
    fn shell_state(&mut self) -> &mut WlrLayerShellState {
        &mut self.layer_shell_state
    }

    fn new_layer_surface(
        &mut self,
        surface: WlrLayerSurface,
        _output: Option<WlOutput>,
        layer: WlrLayer,
        namespace: String,
    ) {
        let mut map = layer_map_for_output(&self.output);
        let ls = LayerSurface::new(surface, namespace);
        let _ = map.map_layer(&ls);
        map.arrange();
        let default_h = if layer == WlrLayer::Top {
            32
        } else {
            self.output_size.h
        };
        let geom = map.layer_geometry(&ls);
        let w = geom
            .map(|g| g.size.w)
            .filter(|&w| w > 0)
            .unwrap_or(self.output_size.w);
        let h = geom
            .map(|g| g.size.h)
            .filter(|&h| h > 0)
            .unwrap_or(default_h);
        ls.layer_surface().with_pending_state(|s| {
            s.size = Some((w, h).into());
        });
        ls.layer_surface().send_configure();
        drop(map);
        self.apply_layout();
    }

    fn layer_destroyed(&mut self, surface: WlrLayerSurface) {
        let mut map = layer_map_for_output(&self.output);
        let target = map
            .layers()
            .find(|l| l.layer_surface() == &surface)
            .cloned();
        if let Some(ls) = target {
            map.unmap_layer(&ls);
            map.arrange();
        }
        drop(map);
        self.apply_layout();
    }
}

impl SeatHandler for HobWmState {
    type KeyboardFocus = WlSurface;
    type PointerFocus = WlSurface;
    type TouchFocus = WlSurface;

    fn seat_state(&mut self) -> &mut SeatState<Self> {
        &mut self.seat_state
    }

    fn focus_changed(&mut self, _seat: &Seat<Self>, _focused: Option<&WlSurface>) {}
    fn cursor_image(
        &mut self,
        _seat: &Seat<Self>,
        _image: smithay::input::pointer::CursorImageStatus,
    ) {
    }
}

impl OutputHandler for HobWmState {}

delegate_compositor!(HobWmState);
delegate_shm!(HobWmState);
delegate_xdg_shell!(HobWmState);
delegate_layer_shell!(HobWmState);
delegate_seat!(HobWmState);
delegate_output!(HobWmState);

// Silence unused import if Arc isn't directly referenced elsewhere.
#[allow(dead_code)]
fn _arc_check(_: Option<Arc<()>>) {}
