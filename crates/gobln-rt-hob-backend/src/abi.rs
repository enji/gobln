//! Thin C ABI wrapping [`HobBackend`] for `cdylib` / `staticlib` consumers.
//!
//! All entry points return:
//! - `hob_backend_create`: non-null opaque handle on success, null on error.
//! - `hob_backend_poll_event`: `1` when an event was written, `0` when idle, negative on error.
//! - `hob_backend_submit_frame` / `hob_backend_measure_text` / `hob_backend_wake`: `0` on success,
//!   negative on error.

use std::ffi::CStr;
use std::os::raw::c_char;
use std::slice;
use std::sync::Mutex;

use crate::proto::{
    BackendKind, Color, DrawCmd, Frame, HitBox, InputEvent, KeyModifiers, Layer, LayerShellConfig,
    MouseButton, Rect, SurfaceConfig, SurfaceRole,
};
use crate::{HobBackend, create_backend};

pub const HOB_OK: i32 = 0;
pub const HOB_EVENT_READY: i32 = 1;
pub const HOB_ERR_NULL: i32 = -1;
pub const HOB_ERR_INVALID_ARG: i32 = -2;
pub const HOB_ERR_CLOSED: i32 = -3;
pub const HOB_ERR_UNSUPPORTED: i32 = -4;
pub const HOB_ERR_INTERNAL: i32 = -5;

/// Opaque backend handle owned by the C ABI caller.
pub struct HobBackendHandle {
    inner: Mutex<Box<dyn HobBackend>>,
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct HobSurfaceConfig {
    /// `0` = Mock, `1` = Wayland.
    pub backend: u32,
    /// `0` = XdgToplevel, `1` = LayerShell.
    pub role: u32,
    pub width: u32,
    pub height: u32,
    pub scale_factor: f32,
    pub title: *const c_char,
    pub app_id: *const c_char,
    pub layer_namespace: *const c_char,
    /// `0` = Background, `1` = Bottom, `2` = Top, `3` = Overlay.
    pub layer: u32,
    /// Bitmask: bit0=top, bit1=bottom, bit2=left, bit3=right.
    pub anchor_bits: u32,
    pub exclusive_zone: i32,
    pub keyboard_interactivity: u32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct HobRect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct HobDrawCmd {
    /// `0` = Clear, `1` = FillRect, `2` = StrokeRect, `3` = Text, `4` = PushClip, `5` = PopClip.
    pub kind: u32,
    pub rect: HobRect,
    pub color_argb: u32,
    pub stroke_width: f32,
    pub font_size: f32,
    pub text_ptr: *const u8,
    pub text_len: usize,
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct HobHitBox {
    pub id: u64,
    pub rect: HobRect,
    pub z_index: i32,
    pub has_clip: u32,
    pub clip: HobRect,
    pub interactive: u32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct HobTextMetrics {
    pub width: f32,
    pub height: f32,
    pub ascent: f32,
    pub descent: f32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct HobInputEvent {
    /// `0`=CloseRequested, `1`=Resize, `2`=PointerMove, `3`=PointerButton,
    /// `4`=PointerScroll, `5`=KeyDown, `6`=KeyUp, `7`=TextInput, `8`=FocusChanged, `9`=Wake.
    pub kind: u32,
    pub width: u32,
    pub height: u32,
    pub scale_factor: f32,
    pub x: f32,
    pub y: f32,
    pub dx: f32,
    pub dy: f32,
    pub has_hit_id: u32,
    pub hit_id: u64,
    pub button: u32,
    pub pressed: u32,
    pub keycode: u32,
    pub keysym: u32,
    pub modifiers: u32,
    pub focused: u32,
}

fn c_str_to_string(ptr: *const c_char, default: &str) -> String {
    if ptr.is_null() {
        return default.to_string();
    }
    unsafe { CStr::from_ptr(ptr) }
        .to_string_lossy()
        .into_owned()
}

fn map_error(err: crate::proto::BackendError) -> i32 {
    match err {
        crate::proto::BackendError::InvalidArgument(_) => HOB_ERR_INVALID_ARG,
        crate::proto::BackendError::Closed => HOB_ERR_CLOSED,
        crate::proto::BackendError::Unsupported(_) => HOB_ERR_UNSUPPORTED,
        crate::proto::BackendError::Io(_) => HOB_ERR_INTERNAL,
    }
}

fn from_hob_rect(r: HobRect) -> Rect {
    Rect::new(r.x, r.y, r.width, r.height)
}

fn convert_event(ev: InputEvent) -> HobInputEvent {
    let mut out = HobInputEvent::default();
    match ev {
        InputEvent::CloseRequested => out.kind = 0,
        InputEvent::Resize {
            width,
            height,
            scale_factor,
        } => {
            out.kind = 1;
            out.width = width;
            out.height = height;
            out.scale_factor = scale_factor;
        }
        InputEvent::PointerMove { x, y, hit_id } => {
            out.kind = 2;
            out.x = x;
            out.y = y;
            if let Some(id) = hit_id {
                out.has_hit_id = 1;
                out.hit_id = id;
            }
        }
        InputEvent::PointerButton {
            x,
            y,
            button,
            pressed,
            hit_id,
            modifiers,
        } => {
            out.kind = 3;
            out.x = x;
            out.y = y;
            out.button = match button {
                MouseButton::Left => 0,
                MouseButton::Right => 1,
                MouseButton::Middle => 2,
                MouseButton::Other(code) => code,
            };
            out.pressed = if pressed { 1 } else { 0 };
            if let Some(id) = hit_id {
                out.has_hit_id = 1;
                out.hit_id = id;
            }
            out.modifiers = modifiers.to_bits();
        }
        InputEvent::PointerScroll {
            x,
            y,
            dx,
            dy,
            hit_id,
        } => {
            out.kind = 4;
            out.x = x;
            out.y = y;
            out.dx = dx;
            out.dy = dy;
            if let Some(id) = hit_id {
                out.has_hit_id = 1;
                out.hit_id = id;
            }
        }
        InputEvent::KeyDown {
            keycode,
            keysym,
            modifiers,
        } => {
            out.kind = 5;
            out.keycode = keycode;
            out.keysym = keysym;
            out.modifiers = modifiers.to_bits();
        }
        InputEvent::KeyUp {
            keycode,
            keysym,
            modifiers,
        } => {
            out.kind = 6;
            out.keycode = keycode;
            out.keysym = keysym;
            out.modifiers = modifiers.to_bits();
        }
        InputEvent::TextInput { .. } => {
            out.kind = 7;
        }
        InputEvent::FocusChanged { focused } => {
            out.kind = 8;
            out.focused = if focused { 1 } else { 0 };
        }
        InputEvent::Wake => out.kind = 9,
    }
    out
}

/// Allocates a backend instance from a [`HobSurfaceConfig`].
///
/// # Safety
/// `config` must be null or point to a valid [`HobSurfaceConfig`] for the duration of the call.
/// Any non-null string pointers in `config` must be NUL-terminated.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hob_backend_create(config: *const HobSurfaceConfig) -> *mut HobBackendHandle {
    let surface_cfg = if config.is_null() {
        SurfaceConfig::default()
    } else {
        let raw = unsafe { &*config };
        let backend = match raw.backend {
            0 => BackendKind::Mock,
            1 => BackendKind::Wayland,
            _ => return std::ptr::null_mut(),
        };
        let role = match raw.role {
            0 => SurfaceRole::XdgToplevel,
            1 => SurfaceRole::LayerShell,
            _ => return std::ptr::null_mut(),
        };
        let layer = match raw.layer {
            0 => Layer::Background,
            1 => Layer::Bottom,
            2 => Layer::Top,
            3 => Layer::Overlay,
            _ => return std::ptr::null_mut(),
        };
        let layer_shell = if role == SurfaceRole::LayerShell {
            Some(LayerShellConfig {
                namespace: c_str_to_string(raw.layer_namespace, "hob"),
                layer,
                anchor: crate::proto::Anchor::from_bits(raw.anchor_bits),
                exclusive_zone: raw.exclusive_zone,
                keyboard_interactivity: raw.keyboard_interactivity != 0,
            })
        } else {
            None
        };
        SurfaceConfig {
            backend,
            role,
            width: raw.width,
            height: raw.height,
            scale_factor: if raw.scale_factor > 0.0 {
                raw.scale_factor
            } else {
                1.0
            },
            title: c_str_to_string(raw.title, "hob"),
            app_id: c_str_to_string(raw.app_id, "org.gobln.hob"),
            layer_shell,
        }
    };

    let Ok(backend) = create_backend(surface_cfg) else {
        return std::ptr::null_mut();
    };
    Box::into_raw(Box::new(HobBackendHandle {
        inner: Mutex::new(backend),
    }))
}

/// Releases a handle previously returned by [`hob_backend_create`].
///
/// # Safety
/// `handle` must be null or a unique pointer previously returned by [`hob_backend_create`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hob_backend_destroy(handle: *mut HobBackendHandle) {
    if !handle.is_null() {
        unsafe {
            drop(Box::from_raw(handle));
        }
    }
}

/// Polls the next normalized event from `handle`.
///
/// Returns `1` if an event was written to `out_event`, `0` if none is queued, or a negative error code.
///
/// # Safety
/// `handle` and `out_event` must be valid non-null pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hob_backend_poll_event(
    handle: *mut HobBackendHandle,
    out_event: *mut HobInputEvent,
) -> i32 {
    if handle.is_null() || out_event.is_null() {
        return HOB_ERR_NULL;
    }
    let handle = unsafe { &*handle };
    let Ok(mut backend) = handle.inner.lock() else {
        return HOB_ERR_INTERNAL;
    };
    match backend.poll_event() {
        Ok(Some(ev)) => {
            unsafe {
                *out_event = convert_event(ev);
            }
            HOB_EVENT_READY
        }
        Ok(None) => HOB_OK,
        Err(err) => map_error(err),
    }
}

/// Submits a frame composed of raw draw commands and hit boxes.
///
/// # Safety
/// `handle` must be valid. When `cmd_count > 0`, `cmds` must point to `cmd_count` valid entries.
/// When `hit_box_count > 0`, `hit_boxes` must point to `hit_box_count` valid entries.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hob_backend_submit_frame(
    handle: *mut HobBackendHandle,
    width: u32,
    height: u32,
    cmds: *const HobDrawCmd,
    cmd_count: usize,
    hit_boxes: *const HobHitBox,
    hit_box_count: usize,
) -> i32 {
    if handle.is_null() {
        return HOB_ERR_NULL;
    }
    if (cmd_count > 0 && cmds.is_null()) || (hit_box_count > 0 && hit_boxes.is_null()) {
        return HOB_ERR_NULL;
    }

    let mut frame = Frame::new(width, height);
    if cmd_count > 0 {
        let raw_cmds = unsafe { slice::from_raw_parts(cmds, cmd_count) };
        frame.commands.reserve(raw_cmds.len());
        for raw in raw_cmds {
            let color = Color::from_argb_u32(raw.color_argb);
            let rect = from_hob_rect(raw.rect);
            let cmd = match raw.kind {
                0 => DrawCmd::Clear { color },
                1 => DrawCmd::FillRect { rect, color },
                2 => DrawCmd::StrokeRect {
                    rect,
                    color,
                    stroke_width: raw.stroke_width,
                },
                3 => {
                    if raw.text_len > 0 && raw.text_ptr.is_null() {
                        return HOB_ERR_NULL;
                    }
                    let text = if raw.text_len == 0 {
                        String::new()
                    } else {
                        let bytes = unsafe { slice::from_raw_parts(raw.text_ptr, raw.text_len) };
                        let Ok(s) = std::str::from_utf8(bytes) else {
                            return HOB_ERR_INVALID_ARG;
                        };
                        s.to_string()
                    };
                    DrawCmd::Text {
                        x: rect.x,
                        y: rect.y,
                        font_size: raw.font_size,
                        color,
                        text,
                    }
                }
                4 => DrawCmd::PushClip { rect },
                5 => DrawCmd::PopClip,
                _ => return HOB_ERR_INVALID_ARG,
            };
            frame.commands.push(cmd);
        }
    }

    if hit_box_count > 0 {
        let raw_boxes = unsafe { slice::from_raw_parts(hit_boxes, hit_box_count) };
        frame.hit_boxes.reserve(raw_boxes.len());
        for raw in raw_boxes {
            let mut hb = HitBox::new(raw.id, from_hob_rect(raw.rect))
                .with_z_index(raw.z_index)
                .with_interactive(raw.interactive != 0);
            if raw.has_clip != 0 {
                hb = hb.with_clip(from_hob_rect(raw.clip));
            }
            frame.hit_boxes.push(hb);
        }
    }

    let handle = unsafe { &*handle };
    let Ok(mut backend) = handle.inner.lock() else {
        return HOB_ERR_INTERNAL;
    };
    match backend.submit_frame(frame) {
        Ok(()) => HOB_OK,
        Err(err) => map_error(err),
    }
}

/// Measures a UTF-8 single-line text span using the backend's text measurer.
///
/// # Safety
/// `handle` and `out_metrics` must be valid non-null pointers. When `text_len > 0`, `text_ptr`
/// must point to `text_len` readable UTF-8 bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hob_backend_measure_text(
    handle: *mut HobBackendHandle,
    text_ptr: *const u8,
    text_len: usize,
    font_size: f32,
    out_metrics: *mut HobTextMetrics,
) -> i32 {
    if handle.is_null() || out_metrics.is_null() || (text_len > 0 && text_ptr.is_null()) {
        return HOB_ERR_NULL;
    }
    let text = if text_len == 0 {
        ""
    } else {
        let bytes = unsafe { slice::from_raw_parts(text_ptr, text_len) };
        let Ok(s) = std::str::from_utf8(bytes) else {
            return HOB_ERR_INVALID_ARG;
        };
        s
    };

    let handle = unsafe { &*handle };
    let Ok(backend) = handle.inner.lock() else {
        return HOB_ERR_INTERNAL;
    };
    let m = backend.measure_text(text, font_size);
    unsafe {
        *out_metrics = HobTextMetrics {
            width: m.width,
            height: m.height,
            ascent: m.ascent,
            descent: m.descent,
        };
    }
    HOB_OK
}

/// Wakes a waiting event loop associated with `handle`.
///
/// # Safety
/// `handle` must be a valid non-null pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hob_backend_wake(handle: *mut HobBackendHandle) -> i32 {
    if handle.is_null() {
        return HOB_ERR_NULL;
    }
    let handle = unsafe { &*handle };
    let Ok(mut backend) = handle.inner.lock() else {
        return HOB_ERR_INTERNAL;
    };
    match backend.wake() {
        Ok(()) => HOB_OK,
        Err(err) => map_error(err),
    }
}

/// Helper used by tests and Rust callers that need to verify modifier bit conversions match C ABI.
#[allow(dead_code)]
pub(crate) fn decode_modifiers(bits: u32) -> KeyModifiers {
    KeyModifiers::from_bits(bits)
}

// ===== Little-endian binary codec & Gobln RC-managed `gob_hob_*` shims =====

struct BinReader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> BinReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    fn take(&mut self, n: usize) -> Result<&'a [u8], String> {
        let end = self
            .pos
            .checked_add(n)
            .ok_or_else(|| "binary decode overflow".to_string())?;
        if end > self.data.len() {
            return Err("unexpected end of hob binary payload".to_string());
        }
        let s = &self.data[self.pos..end];
        self.pos = end;
        Ok(s)
    }

    fn read_u8(&mut self) -> Result<u8, String> {
        Ok(self.take(1)?[0])
    }

    fn read_bool(&mut self) -> Result<bool, String> {
        match self.read_u8()? {
            0 => Ok(false),
            1 => Ok(true),
            b => Err(format!("invalid bool byte `{b}`")),
        }
    }

    fn read_u32(&mut self) -> Result<u32, String> {
        let b = self.take(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn read_i32(&mut self) -> Result<i32, String> {
        let b = self.take(4)?;
        Ok(i32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn read_u64(&mut self) -> Result<u64, String> {
        let b = self.take(8)?;
        Ok(u64::from_le_bytes([
            b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
        ]))
    }

    fn read_f32(&mut self) -> Result<f32, String> {
        Ok(f32::from_bits(self.read_u32()?))
    }

    fn read_string(&mut self) -> Result<String, String> {
        let len = self.read_u32()? as usize;
        let bytes = self.take(len)?;
        std::str::from_utf8(bytes)
            .map(str::to_string)
            .map_err(|_| "invalid UTF-8 string in hob binary payload".to_string())
    }

    fn read_color(&mut self) -> Result<Color, String> {
        Ok(Color::rgba(
            self.read_u8()?,
            self.read_u8()?,
            self.read_u8()?,
            self.read_u8()?,
        ))
    }

    fn read_rect(&mut self) -> Result<Rect, String> {
        Ok(Rect::new(
            self.read_f32()?,
            self.read_f32()?,
            self.read_f32()?,
            self.read_f32()?,
        ))
    }

    fn ensure_eof(&self) -> Result<(), String> {
        if self.pos != self.data.len() {
            return Err(format!(
                "trailing bytes in hob binary payload: {} unread",
                self.data.len() - self.pos
            ));
        }
        Ok(())
    }
}

fn push_string(out: &mut Vec<u8>, s: &str) {
    out.extend_from_slice(&(s.len() as u32).to_le_bytes());
    out.extend_from_slice(s.as_bytes());
}

#[cfg(test)]
fn push_rect(out: &mut Vec<u8>, r: Rect) {
    out.extend_from_slice(&r.x.to_bits().to_le_bytes());
    out.extend_from_slice(&r.y.to_bits().to_le_bytes());
    out.extend_from_slice(&r.width.to_bits().to_le_bytes());
    out.extend_from_slice(&r.height.to_bits().to_le_bytes());
}

/// Decodes a `SurfaceConfig` from the little-endian `hob` wire format.
pub fn decode_surface_config_bytes(bytes: &[u8]) -> Result<SurfaceConfig, String> {
    let mut r = BinReader::new(bytes);
    let backend = match r.read_u8()? {
        0 => BackendKind::Mock,
        1 => BackendKind::Wayland,
        tag => return Err(format!("invalid BackendKind tag `{tag}`")),
    };
    let role = match r.read_u8()? {
        0 => SurfaceRole::XdgToplevel,
        1 => SurfaceRole::LayerShell,
        tag => return Err(format!("invalid SurfaceRole tag `{tag}`")),
    };
    let width = r.read_u32()?;
    let height = r.read_u32()?;
    let scale_factor = r.read_f32()?;
    let title = r.read_string()?;
    let app_id = r.read_string()?;
    let layer_shell = if r.read_bool()? {
        let namespace = r.read_string()?;
        let layer = match r.read_u8()? {
            0 => Layer::Background,
            1 => Layer::Bottom,
            2 => Layer::Top,
            3 => Layer::Overlay,
            tag => return Err(format!("invalid Layer tag `{tag}`")),
        };
        let anchor_bits = r.read_u8()? as u32;
        let exclusive_zone = r.read_i32()?;
        let keyboard_interactivity = r.read_bool()?;
        Some(LayerShellConfig {
            namespace,
            layer,
            anchor: crate::proto::Anchor::from_bits(anchor_bits),
            exclusive_zone,
            keyboard_interactivity,
        })
    } else {
        None
    };
    r.ensure_eof()?;
    Ok(SurfaceConfig {
        backend,
        role,
        width,
        height,
        scale_factor: if scale_factor > 0.0 {
            scale_factor
        } else {
            1.0
        },
        title,
        app_id,
        layer_shell,
    })
}

/// Decodes a `Frame` (`DrawCmd` list + `HitBox` list) from the little-endian `hob` wire format.
pub fn decode_frame_bytes(bytes: &[u8]) -> Result<Frame, String> {
    let mut r = BinReader::new(bytes);
    let width = r.read_u32()?;
    let height = r.read_u32()?;
    let scale_factor = r.read_f32()?;
    let cmd_count = r.read_u32()? as usize;
    let mut commands = Vec::with_capacity(cmd_count);
    for _ in 0..cmd_count {
        let cmd = match r.read_u8()? {
            0 => DrawCmd::Clear {
                color: r.read_color()?,
            },
            1 => DrawCmd::FillRect {
                rect: r.read_rect()?,
                color: r.read_color()?,
            },
            2 => DrawCmd::StrokeRect {
                rect: r.read_rect()?,
                color: r.read_color()?,
                stroke_width: r.read_f32()?,
            },
            3 => DrawCmd::Text {
                x: r.read_f32()?,
                y: r.read_f32()?,
                font_size: r.read_f32()?,
                color: r.read_color()?,
                text: r.read_string()?,
            },
            4 => DrawCmd::PushClip {
                rect: r.read_rect()?,
            },
            5 => DrawCmd::PopClip,
            tag => return Err(format!("invalid DrawCmd tag `{tag}`")),
        };
        commands.push(cmd);
    }
    let hb_count = r.read_u32()? as usize;
    let mut hit_boxes = Vec::with_capacity(hb_count);
    for _ in 0..hb_count {
        let id = r.read_u64()?;
        let rect = r.read_rect()?;
        let z_index = r.read_i32()?;
        let clip = if r.read_bool()? {
            Some(r.read_rect()?)
        } else {
            None
        };
        let interactive = r.read_bool()?;
        hit_boxes.push(HitBox {
            id,
            rect,
            z_index,
            clip,
            interactive,
        });
    }
    r.ensure_eof()?;
    Ok(Frame {
        width,
        height,
        scale_factor,
        commands,
        hit_boxes,
    })
}

/// Encodes an [`InputEvent`] into the little-endian `hob` wire format (preserving `TextInput`).
pub fn encode_input_event_bytes(ev: &InputEvent) -> Vec<u8> {
    let mut out = Vec::new();
    let push_opt_hit = |buf: &mut Vec<u8>, hit_id: Option<u64>| match hit_id {
        Some(id) => {
            buf.push(1);
            buf.extend_from_slice(&id.to_le_bytes());
        }
        None => buf.push(0),
    };
    match ev {
        InputEvent::CloseRequested => out.push(0),
        InputEvent::Resize {
            width,
            height,
            scale_factor,
        } => {
            out.push(1);
            out.extend_from_slice(&width.to_le_bytes());
            out.extend_from_slice(&height.to_le_bytes());
            out.extend_from_slice(&scale_factor.to_bits().to_le_bytes());
        }
        InputEvent::PointerMove { x, y, hit_id } => {
            out.push(2);
            out.extend_from_slice(&x.to_bits().to_le_bytes());
            out.extend_from_slice(&y.to_bits().to_le_bytes());
            push_opt_hit(&mut out, *hit_id);
        }
        InputEvent::PointerButton {
            x,
            y,
            button,
            pressed,
            hit_id,
            modifiers,
        } => {
            out.push(3);
            out.extend_from_slice(&x.to_bits().to_le_bytes());
            out.extend_from_slice(&y.to_bits().to_le_bytes());
            match button {
                MouseButton::Left => out.push(0),
                MouseButton::Right => out.push(1),
                MouseButton::Middle => out.push(2),
                MouseButton::Other(code) => {
                    out.push(3);
                    out.extend_from_slice(&code.to_le_bytes());
                }
            }
            out.push(u8::from(*pressed));
            push_opt_hit(&mut out, *hit_id);
            out.push(modifiers.to_bits() as u8);
        }
        InputEvent::PointerScroll {
            x,
            y,
            dx,
            dy,
            hit_id,
        } => {
            out.push(4);
            out.extend_from_slice(&x.to_bits().to_le_bytes());
            out.extend_from_slice(&y.to_bits().to_le_bytes());
            out.extend_from_slice(&dx.to_bits().to_le_bytes());
            out.extend_from_slice(&dy.to_bits().to_le_bytes());
            push_opt_hit(&mut out, *hit_id);
        }
        InputEvent::KeyDown {
            keycode,
            keysym,
            modifiers,
        } => {
            out.push(5);
            out.extend_from_slice(&keycode.to_le_bytes());
            out.extend_from_slice(&keysym.to_le_bytes());
            out.push(modifiers.to_bits() as u8);
        }
        InputEvent::KeyUp {
            keycode,
            keysym,
            modifiers,
        } => {
            out.push(6);
            out.extend_from_slice(&keycode.to_le_bytes());
            out.extend_from_slice(&keysym.to_le_bytes());
            out.push(modifiers.to_bits() as u8);
        }
        InputEvent::TextInput { text } => {
            out.push(7);
            push_string(&mut out, text);
        }
        InputEvent::FocusChanged { focused } => {
            out.push(8);
            out.push(u8::from(*focused));
        }
        InputEvent::Wake => out.push(9),
    }
    out
}

/// Encodes [`crate::proto::TextMetrics`] as 4 little-endian `f32` values (16 bytes).
pub fn encode_text_metrics_bytes(m: crate::proto::TextMetrics) -> Vec<u8> {
    let mut out = Vec::with_capacity(16);
    out.extend_from_slice(&m.width.to_bits().to_le_bytes());
    out.extend_from_slice(&m.height.to_bits().to_le_bytes());
    out.extend_from_slice(&m.ascent.to_bits().to_le_bytes());
    out.extend_from_slice(&m.descent.to_bits().to_le_bytes());
    out
}

#[cfg(test)]
pub fn encode_surface_config_bytes(cfg: &SurfaceConfig) -> Vec<u8> {
    let mut out = Vec::new();
    out.push(match cfg.backend {
        BackendKind::Mock => 0,
        BackendKind::Wayland => 1,
    });
    out.push(match cfg.role {
        SurfaceRole::XdgToplevel => 0,
        SurfaceRole::LayerShell => 1,
    });
    out.extend_from_slice(&cfg.width.to_le_bytes());
    out.extend_from_slice(&cfg.height.to_le_bytes());
    out.extend_from_slice(&cfg.scale_factor.to_bits().to_le_bytes());
    push_string(&mut out, &cfg.title);
    push_string(&mut out, &cfg.app_id);
    match &cfg.layer_shell {
        Some(ls) => {
            out.push(1);
            push_string(&mut out, &ls.namespace);
            out.push(match ls.layer {
                Layer::Background => 0,
                Layer::Bottom => 1,
                Layer::Top => 2,
                Layer::Overlay => 3,
            });
            out.push(ls.anchor.to_bits() as u8);
            out.extend_from_slice(&ls.exclusive_zone.to_le_bytes());
            out.push(u8::from(ls.keyboard_interactivity));
        }
        None => out.push(0),
    }
    out
}

#[cfg(test)]
pub fn encode_frame_bytes(frame: &Frame) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&frame.width.to_le_bytes());
    out.extend_from_slice(&frame.height.to_le_bytes());
    out.extend_from_slice(&frame.scale_factor.to_bits().to_le_bytes());
    out.extend_from_slice(&(frame.commands.len() as u32).to_le_bytes());
    for cmd in &frame.commands {
        match cmd {
            DrawCmd::Clear { color } => {
                out.push(0);
                out.extend_from_slice(&[color.r, color.g, color.b, color.a]);
            }
            DrawCmd::FillRect { rect, color } => {
                out.push(1);
                push_rect(&mut out, *rect);
                out.extend_from_slice(&[color.r, color.g, color.b, color.a]);
            }
            DrawCmd::StrokeRect {
                rect,
                color,
                stroke_width,
            } => {
                out.push(2);
                push_rect(&mut out, *rect);
                out.extend_from_slice(&[color.r, color.g, color.b, color.a]);
                out.extend_from_slice(&stroke_width.to_bits().to_le_bytes());
            }
            DrawCmd::Text {
                x,
                y,
                font_size,
                color,
                text,
            } => {
                out.push(3);
                out.extend_from_slice(&x.to_bits().to_le_bytes());
                out.extend_from_slice(&y.to_bits().to_le_bytes());
                out.extend_from_slice(&font_size.to_bits().to_le_bytes());
                out.extend_from_slice(&[color.r, color.g, color.b, color.a]);
                push_string(&mut out, text);
            }
            DrawCmd::PushClip { rect } => {
                out.push(4);
                push_rect(&mut out, *rect);
            }
            DrawCmd::PopClip => out.push(5),
        }
    }
    out.extend_from_slice(&(frame.hit_boxes.len() as u32).to_le_bytes());
    for hb in &frame.hit_boxes {
        out.extend_from_slice(&hb.id.to_le_bytes());
        push_rect(&mut out, hb.rect);
        out.extend_from_slice(&hb.z_index.to_le_bytes());
        match hb.clip {
            Some(c) => {
                out.push(1);
                push_rect(&mut out, c);
            }
            None => out.push(0),
        }
        out.push(u8::from(hb.interactive));
    }
    out
}

/// RC-managed `hob` backend handle matching `RcKind::ManagedPtr = 6`:
/// `[rc: i64 (+0), _pad: i64 (+8), payload: *mut HobBackendHandle (+16), drop_fn (+24)]`.
#[repr(C)]
struct GobHob {
    rc: i64,
    _pad: i64,
    payload: *mut HobBackendHandle,
    drop_fn: extern "C" fn(*mut u8),
}

extern "C" fn gob_hob_drop_payload(raw: *mut u8) {
    if !raw.is_null() {
        unsafe {
            drop(Box::from_raw(raw as *mut HobBackendHandle));
        }
    }
}

#[cfg(not(test))]
unsafe extern "C" {
    fn gob_alloc(size: usize) -> *mut u8;
    fn gob_str_from_utf8_raw(ptr: *const u8, len: usize) -> *mut u8;
    fn gob_str_raw_data(s: *const u8, out_len: *mut usize) -> *const u8;
    fn gob_vec_new(elem_size: i64, cap: i64) -> *mut u8;
    fn gob_vec_len(v: *const u8) -> i64;
    fn gob_vec_data_ptr(v: *const u8) -> *mut u8;
    fn gob_vec_push_bytes(v: *mut u8, src: *const u8) -> *mut u8;
    fn gob_contract_trap(msg_ptr: *const u8, msg_len: i64) -> !;
}

#[cfg(test)]
pub(crate) mod gob_ffi_stubs {
    #[repr(C)]
    pub struct TestStr(pub String);
    #[repr(C)]
    pub struct TestBytes(pub Vec<u8>);

    pub unsafe fn gob_alloc(size: usize) -> *mut u8 {
        let layout = std::alloc::Layout::from_size_align(size.max(16), 16).unwrap();
        unsafe { std::alloc::alloc_zeroed(layout) }
    }

    pub unsafe fn gob_str_from_utf8_raw(ptr: *const u8, len: usize) -> *mut u8 {
        let bytes = if ptr.is_null() || len == 0 {
            &[]
        } else {
            unsafe { slice::from_raw_parts(ptr, len) }
        };
        Box::into_raw(Box::new(TestStr(String::from_utf8_lossy(bytes).into_owned()))) as *mut u8
    }

    pub unsafe fn gob_str_raw_data(s: *const u8, out_len: *mut usize) -> *const u8 {
        if s.is_null() {
            unsafe { *out_len = 0 };
            return std::ptr::null();
        }
        let ts = unsafe { &*(s as *const TestStr) };
        unsafe { *out_len = ts.0.len() };
        ts.0.as_ptr()
    }

    pub unsafe fn gob_vec_new(_elem_size: i64, cap: i64) -> *mut u8 {
        Box::into_raw(Box::new(TestBytes(Vec::with_capacity(cap.max(0) as usize)))) as *mut u8
    }

    pub unsafe fn gob_vec_len(v: *const u8) -> i64 {
        if v.is_null() {
            0
        } else {
            unsafe { (*(v as *const TestBytes)).0.len() as i64 }
        }
    }

    pub unsafe fn gob_vec_data_ptr(v: *const u8) -> *mut u8 {
        if v.is_null() {
            std::ptr::null_mut()
        } else {
            unsafe { (*(v as *mut TestBytes)).0.as_mut_ptr() }
        }
    }

    pub unsafe fn gob_vec_push_bytes(v: *mut u8, src: *const u8) -> *mut u8 {
        let b = unsafe { *src };
        unsafe { (*(v as *mut TestBytes)).0.push(b) };
        v
    }

    pub unsafe fn gob_contract_trap(msg_ptr: *const u8, msg_len: i64) -> ! {
        let bytes = unsafe { slice::from_raw_parts(msg_ptr, msg_len.max(0) as usize) };
        panic!("{}", std::str::from_utf8(bytes).unwrap_or("trap"));
    }

    use std::slice;
}

#[cfg(test)]
use gob_ffi_stubs::{
    gob_alloc, gob_contract_trap, gob_str_from_utf8_raw, gob_str_raw_data, gob_vec_data_ptr,
    gob_vec_len, gob_vec_new, gob_vec_push_bytes,
};

#[inline]
fn hob_write_err(out_err: *mut *mut u8, msg: &str) {
    if !out_err.is_null() {
        unsafe {
            *out_err = gob_str_from_utf8_raw(msg.as_ptr(), msg.len());
        }
    }
}

#[inline]
unsafe fn hob_read_str<'a>(s: *const u8) -> Result<&'a str, String> {
    if s.is_null() {
        return Ok("");
    }
    let mut len: usize = 0;
    let ptr = unsafe { gob_str_raw_data(s, &mut len) };
    if ptr.is_null() || len == 0 {
        return Ok("");
    }
    let bytes = unsafe { slice::from_raw_parts(ptr, len) };
    std::str::from_utf8(bytes).map_err(|_| "invalid UTF-8 string passed to hob runtime".to_string())
}

#[inline]
unsafe fn hob_read_bytes<'a>(v: *const u8) -> &'a [u8] {
    if v.is_null() {
        return &[];
    }
    let len = unsafe { gob_vec_len(v) };
    if len <= 0 {
        return &[];
    }
    let ptr = unsafe { gob_vec_data_ptr(v) };
    if ptr.is_null() {
        return &[];
    }
    unsafe { slice::from_raw_parts(ptr, len as usize) }
}

fn hob_make_bytes(bytes: &[u8]) -> *mut u8 {
    let mut out = unsafe { gob_vec_new(1, bytes.len() as i64) };
    if out.is_null() {
        let msg = "gobln runtime trap: hob byte vector allocation failed\n";
        unsafe { gob_contract_trap(msg.as_ptr(), msg.len() as i64) };
    }
    for b in bytes {
        out = unsafe { gob_vec_push_bytes(out, b as *const u8) };
    }
    out
}

#[inline]
unsafe fn borrow_hob<'a>(ptr: *const u8, out_err: *mut *mut u8) -> Option<&'a HobBackendHandle> {
    if ptr.is_null() {
        hob_write_err(out_err, "null hob handle");
        return None;
    }
    let hdr = ptr as *const GobHob;
    let payload = unsafe { (*hdr).payload };
    if payload.is_null() {
        hob_write_err(out_err, "hob handle is already destroyed");
        return None;
    }
    Some(unsafe { &*payload })
}

/// Creates an RC-managed `HobHandle` from encoded `SurfaceConfig` bytes.
/// Returns non-null on success, or null with `*out_err` set on failure.
#[unsafe(no_mangle)]
pub extern "C" fn gob_hob_create(cfg_bytes: *const u8, out_err: *mut *mut u8) -> *mut u8 {
    let bytes = unsafe { hob_read_bytes(cfg_bytes) };
    let cfg = match decode_surface_config_bytes(bytes) {
        Ok(c) => c,
        Err(e) => {
            hob_write_err(out_err, &e);
            return std::ptr::null_mut();
        }
    };
    let backend = match create_backend(cfg) {
        Ok(b) => b,
        Err(e) => {
            hob_write_err(out_err, &e.to_string());
            return std::ptr::null_mut();
        }
    };
    let hdr = unsafe { gob_alloc(std::mem::size_of::<GobHob>()) as *mut GobHob };
    let payload = Box::into_raw(Box::new(HobBackendHandle {
        inner: Mutex::new(backend),
    }));
    unsafe {
        (*hdr).rc = 1;
        (*hdr)._pad = 0;
        (*hdr).payload = payload;
        (*hdr).drop_fn = gob_hob_drop_payload;
    }
    hdr as *mut u8
}

/// Destroys a `HobHandle` early (idempotent; safe if RC drop runs afterwards).
#[unsafe(no_mangle)]
pub extern "C" fn gob_hob_destroy(h: *mut u8) {
    if h.is_null() {
        return;
    }
    unsafe {
        let hdr = h as *mut GobHob;
        let payload = (*hdr).payload;
        if !payload.is_null() {
            (*hdr).payload = std::ptr::null_mut();
            gob_hob_drop_payload(payload as *mut u8);
        }
    }
}

/// Polls the next event (waiting up to `timeout_ms`) and returns an encoded `Vec[u8]`.
/// Returns an empty `Vec[u8]` when idle/timed out, or null with `*out_err` set on failure.
#[unsafe(no_mangle)]
pub extern "C" fn gob_hob_poll_event(
    h: *mut u8,
    timeout_ms: i64,
    out_err: *mut *mut u8,
) -> *mut u8 {
    let Some(handle) = (unsafe { borrow_hob(h, out_err) }) else {
        return std::ptr::null_mut();
    };
    let Ok(mut backend) = handle.inner.lock() else {
        hob_write_err(out_err, "hob backend mutex poisoned");
        return std::ptr::null_mut();
    };
    match backend.poll_event_timeout(timeout_ms) {
        Ok(Some(ev)) => hob_make_bytes(&encode_input_event_bytes(&ev)),
        Ok(None) => hob_make_bytes(&[]),
        Err(e) => {
            hob_write_err(out_err, &e.to_string());
            std::ptr::null_mut()
        }
    }
}

/// Submits an encoded `Frame` byte buffer. Returns `0` on success, `-1` with `*out_err` on error.
#[unsafe(no_mangle)]
pub extern "C" fn gob_hob_submit_frame(
    h: *mut u8,
    frame_bytes: *const u8,
    out_err: *mut *mut u8,
) -> i64 {
    let Some(handle) = (unsafe { borrow_hob(h, out_err) }) else {
        return -1;
    };
    let frame = match decode_frame_bytes(unsafe { hob_read_bytes(frame_bytes) }) {
        Ok(f) => f,
        Err(e) => {
            hob_write_err(out_err, &e);
            return -1;
        }
    };
    let Ok(mut backend) = handle.inner.lock() else {
        hob_write_err(out_err, "hob backend mutex poisoned");
        return -1;
    };
    match backend.submit_frame(frame) {
        Ok(()) => 0,
        Err(e) => {
            hob_write_err(out_err, &e.to_string());
            -1
        }
    }
}

/// Measures single-line UTF-8 text and returns 16-byte encoded `TextMetrics`.
/// Returns null with `*out_err` set on failure.
#[unsafe(no_mangle)]
pub extern "C" fn gob_hob_measure_text(
    h: *mut u8,
    text: *const u8,
    font_size: f64,
    out_err: *mut *mut u8,
) -> *mut u8 {
    let Some(handle) = (unsafe { borrow_hob(h, out_err) }) else {
        return std::ptr::null_mut();
    };
    let text_str = match unsafe { hob_read_str(text) } {
        Ok(s) => s,
        Err(e) => {
            hob_write_err(out_err, &e);
            return std::ptr::null_mut();
        }
    };
    let Ok(backend) = handle.inner.lock() else {
        hob_write_err(out_err, "hob backend mutex poisoned");
        return std::ptr::null_mut();
    };
    let m = backend.measure_text(text_str, font_size as f32);
    hob_make_bytes(&encode_text_metrics_bytes(m))
}

/// Wakes a waiting event loop. Returns `0` on success, `-1` with `*out_err` on error.
#[unsafe(no_mangle)]
pub extern "C" fn gob_hob_wake(h: *mut u8, out_err: *mut *mut u8) -> i64 {
    let Some(handle) = (unsafe { borrow_hob(h, out_err) }) else {
        return -1;
    };
    let Ok(mut backend) = handle.inner.lock() else {
        hob_write_err(out_err, "hob backend mutex poisoned");
        return -1;
    };
    match backend.wake() {
        Ok(()) => 0,
        Err(e) => {
            hob_write_err(out_err, &e.to_string());
            -1
        }
    }
}

#[cfg(test)]
mod hob_shim_tests {
    use super::*;
    use crate::abi::gob_ffi_stubs::{TestBytes, TestStr};

    #[test]
    fn binary_codecs_round_trip_surface_frame_and_text_input() {
        let cfg = SurfaceConfig::layer(
            1280,
            32,
            LayerShellConfig {
                namespace: "panel".to_string(),
                layer: Layer::Overlay,
                anchor: crate::proto::Anchor {
                    top: true,
                    bottom: false,
                    left: true,
                    right: true,
                },
                exclusive_zone: 32,
                keyboard_interactivity: true,
            },
        );
        let cfg_bytes = encode_surface_config_bytes(&cfg);
        assert_eq!(decode_surface_config_bytes(&cfg_bytes).unwrap(), cfg);

        let mut frame = Frame::new(320, 180);
        frame.scale_factor = 2.0;
        frame.commands = vec![
            DrawCmd::Clear {
                color: Color::BLACK,
            },
            DrawCmd::FillRect {
                rect: Rect::new(1.0, 2.0, 30.0, 40.0),
                color: Color::rgb(10, 20, 30),
            },
            DrawCmd::StrokeRect {
                rect: Rect::new(4.0, 5.0, 10.0, 12.0),
                color: Color::WHITE,
                stroke_width: 1.5,
            },
            DrawCmd::Text {
                x: 8.0,
                y: 16.0,
                font_size: 14.0,
                color: Color::rgb(255, 0, 0),
                text: "こんにちは hob".to_string(),
            },
            DrawCmd::PushClip {
                rect: Rect::new(0.0, 0.0, 50.0, 50.0),
            },
            DrawCmd::PopClip,
        ];
        frame.hit_boxes = vec![
            HitBox::new(7, Rect::new(1.0, 2.0, 30.0, 40.0))
                .with_z_index(3)
                .with_clip(Rect::new(0.0, 0.0, 20.0, 20.0)),
        ];
        let frame_bytes = encode_frame_bytes(&frame);
        assert_eq!(decode_frame_bytes(&frame_bytes).unwrap(), frame);

        let ev = InputEvent::TextInput {
            text: "héllo 世界".to_string(),
        };
        let ev_bytes = encode_input_event_bytes(&ev);
        assert_eq!(ev_bytes[0], 7);
        let mut r = BinReader::new(&ev_bytes[1..]);
        assert_eq!(r.read_string().unwrap(), "héllo 世界");
        r.ensure_eof().unwrap();
    }

    #[test]
    fn gob_hob_shims_poll_idle_wake_submit_measure_and_destroy() {
        let cfg = SurfaceConfig::mock(64, 64);
        let cfg_vec = Box::into_raw(Box::new(TestBytes(encode_surface_config_bytes(&cfg)))) as *mut u8;
        let mut err: *mut u8 = std::ptr::null_mut();

        let h = gob_hob_create(cfg_vec, &mut err);
        assert!(!h.is_null());
        assert!(err.is_null());

        let idle = gob_hob_poll_event(h, 50, &mut err);
        assert!(!idle.is_null());
        assert!(unsafe { (*(idle as *const TestBytes)).0.is_empty() });

        let mut frame = Frame::new(64, 64);
        frame.commands.push(DrawCmd::Clear {
            color: Color::WHITE,
        });
        let f_vec = Box::into_raw(Box::new(TestBytes(encode_frame_bytes(&frame)))) as *mut u8;
        assert_eq!(gob_hob_submit_frame(h, f_vec, &mut err), 0);

        let text = Box::into_raw(Box::new(TestStr("hob".to_string()))) as *mut u8;
        let metrics_vec = gob_hob_measure_text(h, text, 16.0, &mut err);
        assert!(!metrics_vec.is_null());
        let mb = unsafe { &(*(metrics_vec as *const TestBytes)).0 };
        assert_eq!(mb.len(), 16);
        let w = f32::from_bits(u32::from_le_bytes([mb[0], mb[1], mb[2], mb[3]]));
        assert!(w > 0.0);

        assert_eq!(gob_hob_wake(h, &mut err), 0);
        let woken = gob_hob_poll_event(h, 50, &mut err);
        assert_eq!(unsafe { &(*(woken as *const TestBytes)).0 }, &[9u8]);

        gob_hob_destroy(h);
        gob_hob_destroy(h);
        assert_eq!(gob_hob_wake(h, &mut err), -1);
        assert!(!err.is_null());

        unsafe {
            drop(Box::from_raw(cfg_vec as *mut TestBytes));
            drop(Box::from_raw(idle as *mut TestBytes));
            drop(Box::from_raw(f_vec as *mut TestBytes));
            drop(Box::from_raw(text as *mut TestStr));
            drop(Box::from_raw(metrics_vec as *mut TestBytes));
            drop(Box::from_raw(woken as *mut TestBytes));
            drop(Box::from_raw(err as *mut TestStr));
            let layout = std::alloc::Layout::from_size_align(
                std::mem::size_of::<GobHob>().max(16),
                16,
            )
            .unwrap();
            std::alloc::dealloc(h, layout);
        }
    }
}
