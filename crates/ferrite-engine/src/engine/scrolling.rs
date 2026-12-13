//! The layout viewport, root scrolling and nested scroll containers
//! (CSSOM View).

use super::*;

impl Engine {
    /// The root scroll position (headless rendering composites the
    /// viewport at this origin).
    pub(crate) fn scroll_position(&self) -> Point {
        self.scroll
    }

    pub(super) fn apply_device(&mut self) {
        let zoom = self.zoom;
        let viewport = Size::new(
            (self.window_viewport.width / zoom).max(1.0),
            (self.window_viewport.height / zoom).max(1.0),
        );
        let device = Device {
            viewport,
            device_pixel_ratio: self.window_dpr * zoom,
            ..self.device.clone()
        };
        if device != self.device {
            self.device = device.clone();
            self.page.borrow_mut().set_device(device);
            self.sync_script_view();
            // Media query lists report the change at once: a page without
            // animation frame callbacks gets no "update the rendering".
            self.report_media_query_changes();
        }
    }

    pub(super) fn ui_scrolled(&mut self, p: Point) {
        let p = self.page.borrow().clamp_scroll(p);
        if self.last_emitted_scroll != Some(p) {
            // The user scrolled: stop restoring scroll positions.
            self.pending_scroll = None;
        }
        self.set_scroll(p);
    }

    pub(super) fn set_scroll(&mut self, p: Point) {
        self.scroll = p;
        self.sync_script_view();
        if let Some(e) = self.history.current_mut() {
            e.scroll = p;
        }
        if let Some(region) = self.frame.painted_region
            && !self.region_covers(region)
        {
            self.page.borrow_mut().invalidate_paint();
        }
    }

    /// Scroll the root from the engine side and tell the UI.
    pub(super) fn scroll_root_to(&mut self, p: Point) {
        let p = self.page.borrow().clamp_scroll(p);
        self.set_scroll(p);
        self.last_emitted_scroll = Some(p);
        self.send(EngineEvent::ScrolledTo(p));
    }

    /// The region to paint: the whole canvas for headless pages, else the
    /// viewport plus margins.
    pub(super) fn paint_region(&self) -> Rect {
        let content = self.page.borrow().content_size();
        let vp = self.device.viewport;
        let width = content.width.max(vp.width);
        if self.setup.headless {
            return Rect::new(0.0, 0.0, width, content.height.max(vp.height));
        }
        let y0 = (self.scroll.y - PAINT_VIEWPORTS_BEFORE * vp.height).max(0.0);
        let y1 = self.scroll.y + vp.height * (1.0 + PAINT_VIEWPORTS_AFTER);
        Rect::new(0.0, y0, width, (y1 - y0).max(vp.height))
    }

    /// Whether `region` still covers the viewport with a one-viewport
    /// margin (or the whole canvas).
    pub(super) fn region_covers(&self, region: Rect) -> bool {
        let vh = self.device.viewport.height;
        let content_h = self.page.borrow().content_size().height;
        let need_top = (self.scroll.y - vh).max(0.0);
        let need_bottom = (self.scroll.y + 2.0 * vh).min(content_h.max(vh));
        region.min_y() <= need_top && region.max_y() >= need_bottom
    }

    /// After each layout of a new document, scroll to the restored
    /// position (reload, history) or the URL's fragment. Repeated while
    /// subresources load (content may grow or move) until the user
    /// scrolls.
    pub(super) fn apply_pending_scroll(&mut self) {
        let layouts = self.page.borrow().layout_count();
        if layouts == self.layouts_seen {
            return;
        }
        self.layouts_seen = layouts;
        let Some(pending) = self.pending_scroll.clone() else {
            return;
        };
        match pending {
            PendingScroll::Restore(p) => {
                let clamped = self.page.borrow().clamp_scroll(p);
                if clamped != self.scroll || self.last_emitted_scroll.is_none() {
                    self.scroll_root_to(clamped);
                }
                // Keep restoring while content grows towards the target.
                if clamped == p || !self.page.borrow().is_loading() {
                    self.pending_scroll = None;
                }
            }
            PendingScroll::Fragment(f) => {
                let before = self.scroll;
                let emitted = self.last_emitted_scroll;
                self.scroll_to_fragment_quiet(&f, before, emitted);
                if !self.page.borrow().is_loading() {
                    self.pending_scroll = None;
                }
            }
        }
    }

    /// Like [`Engine::scroll_to_fragment`], without re-sending an
    /// unchanged position.
    pub(super) fn scroll_to_fragment_quiet(
        &mut self,
        fragment: &str,
        before: Point,
        emitted: Option<Point>,
    ) {
        let indicated = self.page.borrow().indicated_part(fragment);
        let target = match indicated {
            Indicated::Top => {
                self.page.borrow_mut().set_target(None);
                Some(Point::ZERO)
            }
            Indicated::Element(node) => {
                self.page.borrow_mut().set_target(Some(node));
                self.page.borrow().scroll_position_for(node, before)
            }
            Indicated::Nothing => None,
        };
        if let Some(p) = target {
            let p = self.page.borrow().clamp_scroll(p);
            if p != before || emitted.is_none() {
                self.scroll_root_to(p);
            }
        }
    }

    /// Scroll nested scroll containers under the pointer (innermost first,
    /// chaining outward while a container is at its limit), unless a
    /// `wheel` listener canceled the event. The root is scrolled by the UI
    /// without a round trip, so canceling cannot stop root scrolling.
    pub(super) fn wheel(&mut self, position: Point, delta: Point, modifiers: Modifiers) {
        let clean = |v: f32| {
            if v.is_finite() {
                v.clamp(-1.0e5, 1.0e5)
            } else {
                0.0
            }
        };
        let mut remaining = Point::new(clean(delta.x), clean(delta.y));
        if remaining == Point::ZERO {
            return;
        }
        if self.script.is_some() {
            let page_id = self.page.borrow().id;
            let element = self.hit_element_at(position);
            let pointer = self.dom_pointer(position, element, modifiers);
            let mut not_canceled = None;
            if let Some(rt) = self.script.as_mut() {
                not_canceled = crate::script::bindings::interaction::input::wheel(
                    &mut *rt.realm,
                    &rt.host,
                    &pointer,
                    remaining,
                );
            }
            self.apply_script_requests();
            if not_canceled == Some(false) || self.page.borrow().id != page_id {
                return;
            }
        }
        let containers = self.page.borrow_mut().scroll_containers().to_vec();
        if containers.is_empty() {
            return;
        }
        let offsets = self.page.borrow().scroll_offsets.clone();
        let shift_of = |ids: &[u64]| {
            ids.iter().fold(Point::ZERO, |acc, id| {
                let o = offsets.get(id).copied().unwrap_or(Point::ZERO);
                Point::new(acc.x + o.x, acc.y + o.y)
            })
        };
        let mut hits: Vec<&crate::page::ScrollContainer> = containers
            .iter()
            .filter(|c| {
                let s = shift_of(&c.ancestors);
                c.rect.translate(-s.x, -s.y).contains(position)
            })
            .collect();
        hits.sort_by_key(|c| std::cmp::Reverse(c.ancestors.len()));
        let mut changed = false;
        for c in hits {
            let current = self
                .page
                .borrow()
                .scroll_offsets
                .get(&c.id)
                .copied()
                .unwrap_or(Point::ZERO);
            let mut next = current;
            if c.scroll_x && remaining.x != 0.0 {
                next.x = (current.x + remaining.x).clamp(0.0, c.max.x);
                remaining.x -= next.x - current.x;
            }
            if c.scroll_y && remaining.y != 0.0 {
                next.y = (current.y + remaining.y).clamp(0.0, c.max.y);
                remaining.y -= next.y - current.y;
            }
            if next != current {
                self.page.borrow_mut().scroll_offsets.insert(c.id, next);
                changed = true;
            }
            if remaining.x.abs() < 0.01 && remaining.y.abs() < 0.01 {
                break;
            }
        }
        if changed {
            self.page.borrow_mut().invalidate_paint();
        }
    }
}
