//! Headless mock backend for deterministic unit tests.

use std::collections::VecDeque;

use crate::HobBackend;
use crate::layout::HitBoxRegistry;
use crate::proto::{BackendError, Frame, InputEvent, SurfaceConfig, TextMetrics};
use crate::render::{OffscreenBuffer, Renderer, SoftwareRenderer, TextMeasurer};

/// In-memory headless backend implementing [`HobBackend`].
#[derive(Debug)]
pub struct MockBackend {
    config: SurfaceConfig,
    events: VecDeque<InputEvent>,
    frames: Vec<Frame>,
    hit_boxes: HitBoxRegistry,
    buffer: OffscreenBuffer,
    renderer: SoftwareRenderer,
    wake_count: u64,
    closed: bool,
}

impl MockBackend {
    pub fn new(config: SurfaceConfig) -> Self {
        let buffer = OffscreenBuffer::new(config.width, config.height);
        Self {
            config,
            events: VecDeque::new(),
            frames: Vec::new(),
            hit_boxes: HitBoxRegistry::new(),
            buffer,
            renderer: SoftwareRenderer::new(),
            wake_count: 0,
            closed: false,
        }
    }

    pub fn config(&self) -> &SurfaceConfig {
        &self.config
    }

    /// Enqueues a synthetic input event for the next [`HobBackend::poll_event`] call.
    pub fn push_event(&mut self, event: InputEvent) {
        self.events.push_back(event);
    }

    pub fn submitted_frames(&self) -> &[Frame] {
        &self.frames
    }

    pub fn last_frame(&self) -> Option<&Frame> {
        self.frames.last()
    }

    pub fn hit_boxes(&self) -> &HitBoxRegistry {
        &self.hit_boxes
    }

    pub fn framebuffer(&self) -> &OffscreenBuffer {
        &self.buffer
    }

    pub fn wake_count(&self) -> u64 {
        self.wake_count
    }

    pub fn is_closed(&self) -> bool {
        self.closed
    }

    fn normalize_event(&self, event: InputEvent) -> InputEvent {
        match event {
            InputEvent::PointerMove { x, y, .. } => InputEvent::PointerMove {
                x,
                y,
                hit_id: self.hit_boxes.hit_test_id(x, y),
            },
            InputEvent::PointerButton {
                x,
                y,
                button,
                pressed,
                modifiers,
                ..
            } => InputEvent::PointerButton {
                x,
                y,
                button,
                pressed,
                hit_id: self.hit_boxes.hit_test_id(x, y),
                modifiers,
            },
            InputEvent::PointerScroll { x, y, dx, dy, .. } => InputEvent::PointerScroll {
                x,
                y,
                dx,
                dy,
                hit_id: self.hit_boxes.hit_test_id(x, y),
            },
            other => other,
        }
    }
}

impl HobBackend for MockBackend {
    fn poll_event(&mut self) -> Result<Option<InputEvent>, BackendError> {
        let Some(raw) = self.events.pop_front() else {
            return Ok(None);
        };
        if matches!(raw, InputEvent::CloseRequested) {
            self.closed = true;
        }
        if let InputEvent::Resize {
            width,
            height,
            scale_factor,
        } = raw
        {
            self.config.width = width;
            self.config.height = height;
            self.config.scale_factor = scale_factor;
            self.buffer.resize(width, height);
        }
        Ok(Some(self.normalize_event(raw)))
    }

    fn submit_frame(&mut self, frame: Frame) -> Result<(), BackendError> {
        if self.closed {
            return Err(BackendError::Closed);
        }
        self.config.width = frame.width;
        self.config.height = frame.height;
        self.config.scale_factor = frame.scale_factor;
        self.hit_boxes.replace_all(frame.hit_boxes.iter().cloned());
        self.renderer.render_frame(&frame, &mut self.buffer);
        self.frames.push(frame);
        Ok(())
    }

    fn measure_text(&self, text: &str, font_size: f32) -> TextMetrics {
        self.renderer.measure_text(text, font_size)
    }

    fn wake(&mut self) -> Result<(), BackendError> {
        self.wake_count += 1;
        self.events.push_back(InputEvent::Wake);
        Ok(())
    }
}
