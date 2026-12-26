use std::cell::Cell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui_kit::{
    canvas, point, px, AnyElement, DispatchPhase, HitboxBehavior, IntoElement, ListState, Pixels,
    ScrollDelta, ScrollWheelEvent, Styled as _, Window,
};

const EASE: f32 = 0.2;
const SETTLED: Pixels = px(0.5);
const IDLE: Duration = Duration::from_millis(200);
const LINE_HEIGHT: Pixels = px(40.);

#[derive(Clone)]
pub(super) struct SmoothScroll {
    list: ListState,
    target: Rc<Cell<Option<Pixels>>>,
    last_wheel: Rc<Cell<Option<Instant>>>,
}

impl SmoothScroll {
    pub(super) fn new(list: ListState) -> Self {
        Self {
            list,
            target: Rc::new(Cell::new(None)),
            last_wheel: Rc::new(Cell::new(None)),
        }
    }

    pub(super) fn layer(&self) -> AnyElement {
        let prepaint_state = self.clone();
        let paint_state = self.clone();
        canvas(
            move |bounds, window, _cx| {
                let hitbox = window.insert_hitbox(bounds, HitboxBehavior::Normal);
                prepaint_state.step(window);
                hitbox
            },
            move |_bounds, hitbox, window, _cx| {
                window.on_mouse_event(move |event: &ScrollWheelEvent, phase, window, cx| {
                    if phase == DispatchPhase::Capture && hitbox.should_handle_scroll(window) {
                        paint_state.wheel(event.delta, window);
                        cx.stop_propagation();
                    }
                });
            },
        )
        .absolute()
        .size_full()
        .into_any_element()
    }

    pub(super) fn is_scrolling(&self) -> bool {
        self.target.get().is_some() || self.last_wheel.get().is_some_and(|at| at.elapsed() < IDLE)
    }

    /// Drops a pending wheel movement so it cannot undo a keyboard scroll.
    pub(super) fn stop(&self) {
        self.target.set(None);
    }

    fn position(&self) -> Pixels {
        -self.list.scroll_px_offset_for_scrollbar().y
    }

    fn max_position(&self) -> Pixels {
        self.list.max_offset_for_scrollbar().y
    }

    fn wheel(&self, delta: ScrollDelta, window: &mut Window) {
        let dy = delta.pixel_delta(LINE_HEIGHT).y;
        let base = self.target.get().unwrap_or_else(|| self.position());
        let target = (base - dy).max(px(0.)).min(self.max_position());
        self.target.set(Some(target));
        self.last_wheel.set(Some(Instant::now()));
        window.refresh();
    }

    fn step(&self, window: &mut Window) {
        if let Some(target) = self.target.get() {
            if self.list.is_scrollbar_dragging() {
                self.target.set(None);
            } else {
                let current = self.position();
                let target = target.max(px(0.)).min(self.max_position());
                let remaining = target - current;
                if remaining.abs() <= SETTLED {
                    self.list.set_offset_from_scrollbar(point(px(0.), -target));
                    self.target.set(None);
                } else {
                    self.list
                        .set_offset_from_scrollbar(point(px(0.), -(current + remaining * EASE)));
                }
            }
        }
        if self.is_scrolling() {
            window.request_animation_frame();
        }
    }
}
