//! Single runtime backend crate for the `hob` TEA UI library.
//!
//! Provides a unified surface/input/rendering backend interface targeting Wayland
//! (`xdg-shell` and `wlr-layer-shell`) plus a headless mock backend for unit testing.
//! Intentionally excludes `wm-ipc` and compositor dependencies.

pub mod abi;
pub mod layout;
pub mod mock;
pub mod proto;
pub mod render;
#[cfg(all(target_os = "linux", feature = "wayland"))]
pub mod wayland;

pub use layout::{ClipStack, HitBoxRegistry};
pub use mock::MockBackend;
pub use proto::{
    Anchor, BackendError, BackendKind, Color, DrawCmd, Frame, HitBox, InputEvent, KeyModifiers,
    Layer, LayerShellConfig, MouseButton, Rect, SurfaceConfig, SurfaceRole, TextMetrics,
};
pub use render::{FixedMetricsMeasurer, OffscreenBuffer, Renderer, SoftwareRenderer, TextMeasurer};
#[cfg(all(target_os = "linux", feature = "wayland"))]
pub use render::{
    CairoRenderer, PangoTextMeasurer, color_to_premultiplied_argb_u32, premultiply_argb,
};
#[cfg(all(target_os = "linux", feature = "wayland"))]
pub use wayland::{LayerSurfaceAdapter, SeatState, ShmPoolDesc, WaylandBackend, XdgSurfaceAdapter};

/// Common interface implemented by all `hob` runtime backends.
pub trait HobBackend: Send {
    fn poll_event(&mut self) -> Result<Option<InputEvent>, BackendError>;
    /// Polls for an event, waiting up to `timeout_ms` (`< 0` waits indefinitely, `0` is non-blocking).
    /// Headless backends return `Ok(None)` immediately when no event is queued.
    fn poll_event_timeout(&mut self, timeout_ms: i64) -> Result<Option<InputEvent>, BackendError> {
        let _ = timeout_ms;
        self.poll_event()
    }
    fn submit_frame(&mut self, frame: Frame) -> Result<(), BackendError>;
    fn measure_text(&self, text: &str, font_size: f32) -> TextMetrics;
    fn wake(&mut self) -> Result<(), BackendError>;
}

/// Constructs a backend instance matching `config.backend`.
pub fn create_backend(config: SurfaceConfig) -> Result<Box<dyn HobBackend>, BackendError> {
    match config.backend {
        BackendKind::Mock => Ok(Box::new(MockBackend::new(config))),
        #[cfg(all(target_os = "linux", feature = "wayland"))]
        BackendKind::Wayland => Ok(Box::new(wayland::WaylandBackend::new(config)?)),
        #[cfg(not(all(target_os = "linux", feature = "wayland")))]
        BackendKind::Wayland => Err(BackendError::Unsupported(
            "hob wayland backend requires Linux with the 'wayland' feature enabled".into(),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::abi::{
        HOB_ERR_NULL, HOB_EVENT_READY, HOB_OK, HobDrawCmd, HobHitBox, HobInputEvent, HobRect,
        HobSurfaceConfig, HobTextMetrics, hob_backend_create, hob_backend_destroy,
        hob_backend_measure_text, hob_backend_poll_event, hob_backend_submit_frame,
        hob_backend_wake,
    };

    #[test]
    fn hitbox_registry_respects_z_order_clip_and_interactivity() {
        let mut reg = HitBoxRegistry::new();
        reg.register(HitBox::new(1, Rect::new(0.0, 0.0, 100.0, 100.0)).with_z_index(1));
        reg.register(HitBox::new(2, Rect::new(10.0, 10.0, 60.0, 60.0)).with_z_index(5));
        reg.register(
            HitBox::new(3, Rect::new(20.0, 20.0, 40.0, 40.0))
                .with_z_index(10)
                .with_clip(Rect::new(20.0, 20.0, 10.0, 10.0)),
        );
        reg.register(
            HitBox::new(4, Rect::new(0.0, 0.0, 100.0, 100.0))
                .with_z_index(20)
                .with_interactive(false),
        );

        assert_eq!(reg.hit_test_id(25.0, 25.0), Some(3));
        assert_eq!(reg.hit_test_id(45.0, 45.0), Some(2));
        assert_eq!(reg.hit_test_id(5.0, 5.0), Some(1));
        assert_eq!(reg.hit_test_id(150.0, 150.0), None);
    }

    #[test]
    fn mock_backend_submits_frame_and_renders_with_clip_stack() {
        let mut backend = MockBackend::new(SurfaceConfig::mock(64, 64));
        let mut frame = Frame::new(64, 64);
        frame.commands.push(DrawCmd::Clear {
            color: Color::BLACK,
        });
        frame.commands.push(DrawCmd::PushClip {
            rect: Rect::new(10.0, 10.0, 20.0, 20.0),
        });
        frame.commands.push(DrawCmd::FillRect {
            rect: Rect::new(0.0, 0.0, 64.0, 64.0),
            color: Color::rgb(255, 0, 0),
        });
        frame.commands.push(DrawCmd::PopClip);
        frame
            .hit_boxes
            .push(HitBox::new(42, Rect::new(10.0, 10.0, 20.0, 20.0)));

        backend.submit_frame(frame).expect("submit_frame");
        assert_eq!(backend.submitted_frames().len(), 1);
        assert_eq!(backend.framebuffer().get_pixel(5, 5), Some(Color::BLACK));
        assert_eq!(
            backend.framebuffer().get_pixel(15, 15),
            Some(Color::rgb(255, 0, 0))
        );
        assert_eq!(backend.hit_boxes().hit_test_id(15.0, 15.0), Some(42));
        assert_eq!(backend.hit_boxes().hit_test_id(5.0, 5.0), None);
    }

    #[test]
    fn mock_backend_dispatches_normalized_events_and_wake() {
        let mut backend = MockBackend::new(SurfaceConfig::mock(100, 100));
        let mut frame = Frame::new(100, 100);
        frame
            .hit_boxes
            .push(HitBox::new(7, Rect::new(10.0, 10.0, 30.0, 30.0)));
        backend.submit_frame(frame).expect("submit_frame");

        backend.push_event(InputEvent::PointerMove {
            x: 20.0,
            y: 20.0,
            hit_id: None,
        });
        backend.push_event(InputEvent::PointerButton {
            x: 80.0,
            y: 80.0,
            button: MouseButton::Left,
            pressed: true,
            hit_id: Some(999),
            modifiers: KeyModifiers {
                shift: true,
                ..KeyModifiers::default()
            },
        });
        backend.wake().expect("wake");
        backend.push_event(InputEvent::CloseRequested);

        assert_eq!(
            backend.poll_event().unwrap(),
            Some(InputEvent::PointerMove {
                x: 20.0,
                y: 20.0,
                hit_id: Some(7),
            })
        );
        assert_eq!(
            backend.poll_event().unwrap(),
            Some(InputEvent::PointerButton {
                x: 80.0,
                y: 80.0,
                button: MouseButton::Left,
                pressed: true,
                hit_id: None,
                modifiers: KeyModifiers {
                    shift: true,
                    ..KeyModifiers::default()
                },
            })
        );
        assert_eq!(backend.poll_event().unwrap(), Some(InputEvent::Wake));
        assert_eq!(backend.wake_count(), 1);
        assert_eq!(
            backend.poll_event().unwrap(),
            Some(InputEvent::CloseRequested)
        );
        assert!(backend.is_closed());
        assert_eq!(backend.submit_frame(Frame::new(10, 10)), Err(BackendError::Closed));
    }

    #[test]
    fn c_abi_round_trip_on_mock_backend() {
        let cfg = HobSurfaceConfig {
            backend: 0,
            role: 0,
            width: 32,
            height: 32,
            scale_factor: 1.0,
            title: std::ptr::null(),
            app_id: std::ptr::null(),
            layer_namespace: std::ptr::null(),
            layer: 2,
            anchor_bits: 0,
            exclusive_zone: 0,
            keyboard_interactivity: 0,
        };
        unsafe {
            let handle = hob_backend_create(&cfg);
            assert!(!handle.is_null());

            let cmd = HobDrawCmd {
                kind: 0,
                rect: HobRect::default(),
                color_argb: Color::WHITE.to_argb_u32(),
                stroke_width: 0.0,
                font_size: 0.0,
                text_ptr: std::ptr::null(),
                text_len: 0,
            };
            let hb = HobHitBox {
                id: 9,
                rect: HobRect {
                    x: 0.0,
                    y: 0.0,
                    width: 32.0,
                    height: 32.0,
                },
                z_index: 1,
                has_clip: 0,
                clip: HobRect::default(),
                interactive: 1,
            };
            assert_eq!(
                hob_backend_submit_frame(handle, 32, 32, &cmd, 1, &hb, 1),
                HOB_OK
            );

            let mut metrics = HobTextMetrics::default();
            let text = "hob";
            assert_eq!(
                hob_backend_measure_text(handle, text.as_ptr(), text.len(), 16.0, &mut metrics),
                HOB_OK
            );
            assert!(metrics.width > 0.0 && metrics.height > 0.0);

            assert_eq!(hob_backend_wake(handle), HOB_OK);
            let mut ev = HobInputEvent::default();
            assert_eq!(hob_backend_poll_event(handle, &mut ev), HOB_EVENT_READY);
            assert_eq!(ev.kind, 9);
            assert_eq!(hob_backend_poll_event(handle, &mut ev), HOB_OK);
            assert_eq!(hob_backend_poll_event(std::ptr::null_mut(), &mut ev), HOB_ERR_NULL);

            hob_backend_destroy(handle);
        }
    }

    #[cfg(all(target_os = "linux", feature = "wayland"))]
    #[test]
    fn wayland_adapters_track_xdg_and_layer_shell_state() {
        let mut xdg = XdgSurfaceAdapter::from_config(&SurfaceConfig::xdg(400, 300, "demo"));
        xdg.on_configure(10, 640, 480);
        assert!(xdg.ack_configure(10));
        assert!(xdg.configured);
        assert_eq!((xdg.width, xdg.height), (640, 480));
        assert_eq!(ShmPoolDesc::argb8888(400, 300).unwrap().byte_len, 400 * 300 * 4);

        let layer_cfg = LayerShellConfig {
            namespace: "panel".to_string(),
            layer: Layer::Top,
            anchor: Anchor {
                top: true,
                left: true,
                right: true,
                bottom: false,
            },
            exclusive_zone: 32,
            keyboard_interactivity: false,
        };
        let mut layer = LayerSurfaceAdapter::from_config(&SurfaceConfig::layer(1280, 32, layer_cfg));
        layer.on_configure(20, 1920, 32);
        assert!(layer.ack_configure(20));
        assert!(layer.configured);
        assert_eq!((layer.width, layer.height), (1920, 32));
    }

    #[cfg(not(all(target_os = "linux", feature = "wayland")))]
    #[test]
    fn wayland_backend_returns_unsupported_without_feature() {
        let res = create_backend(SurfaceConfig::xdg(400, 300, "demo"));
        assert!(matches!(res, Err(BackendError::Unsupported(_))));
    }
}
