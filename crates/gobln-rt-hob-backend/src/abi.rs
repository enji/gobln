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
