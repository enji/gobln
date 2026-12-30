//! Clip stack and `HitBox` registry with z-order and clip-aware hit testing.

use crate::proto::{HitBox, Rect};

/// Stack of intersecting clip rectangles active during layout, rendering, or hit registration.
#[derive(Debug, Clone, Default)]
pub struct ClipStack {
    stack: Vec<Rect>,
}

impl ClipStack {
    pub fn new() -> Self {
        Self { stack: Vec::new() }
    }

    pub fn clear(&mut self) {
        self.stack.clear();
    }

    /// Pushes `rect` intersected with the current top clip (if any).
    pub fn push(&mut self, rect: Rect) {
        let effective = match self.stack.last() {
            Some(parent) => parent.intersect(&rect),
            None => rect,
        };
        self.stack.push(effective);
    }

    pub fn pop(&mut self) -> Option<Rect> {
        self.stack.pop()
    }

    pub fn current(&self) -> Option<Rect> {
        self.stack.last().copied()
    }

    pub fn depth(&self) -> usize {
        self.stack.len()
    }

    pub fn contains(&self, x: f32, y: f32) -> bool {
        match self.stack.last() {
            Some(clip) => clip.contains(x, y),
            None => true,
        }
    }
}

/// Registry of interactive `HitBox` entries for the most recently submitted frame.
#[derive(Debug, Clone, Default)]
pub struct HitBoxRegistry {
    boxes: Vec<HitBox>,
}

impl HitBoxRegistry {
    pub fn new() -> Self {
        Self { boxes: Vec::new() }
    }

    pub fn clear(&mut self) {
        self.boxes.clear();
    }

    pub fn register(&mut self, hit_box: HitBox) {
        self.boxes.push(hit_box);
    }

    /// Replaces all registered hit boxes with `boxes`.
    pub fn replace_all(&mut self, boxes: impl IntoIterator<Item = HitBox>) {
        self.boxes.clear();
        self.boxes.extend(boxes);
    }

    pub fn len(&self) -> usize {
        self.boxes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.boxes.is_empty()
    }

    pub fn iter(&self) -> impl Iterator<Item = &HitBox> {
        self.boxes.iter()
    }

    pub fn get(&self, id: u64) -> Option<&HitBox> {
        self.boxes.iter().rev().find(|b| b.id == id)
    }

    /// Returns the topmost interactive `HitBox` containing `(x, y)`.
    ///
    /// Higher `z_index` wins; among equal `z_index`, the most recently registered box wins.
    /// Each box's own optional `clip` rect is enforced before checking `rect`.
    pub fn hit_test(&self, x: f32, y: f32) -> Option<&HitBox> {
        let mut best: Option<&HitBox> = None;
        for candidate in &self.boxes {
            if !candidate.interactive {
                continue;
            }
            if let Some(clip) = &candidate.clip
                && !clip.contains(x, y)
            {
                continue;
            }
            if !candidate.rect.contains(x, y) {
                continue;
            }
            match best {
                None => best = Some(candidate),
                Some(current) if candidate.z_index >= current.z_index => {
                    best = Some(candidate);
                }
                Some(_) => {}
            }
        }
        best
    }

    /// Convenience wrapper returning only the winning `HitBox::id`.
    pub fn hit_test_id(&self, x: f32, y: f32) -> Option<u64> {
        self.hit_test(x, y).map(|b| b.id)
    }
}
