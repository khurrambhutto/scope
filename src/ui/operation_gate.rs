//! Process-wide exclusivity for package applies and self-updates.
//!
//! Each window keeps its own `OperationController` for preview identity; this
//! gate makes sure only one package apply or self-update runs across every
//! window of the process. `generation` advances when an apply finishes, so
//! other windows can refresh what the apply may have changed.

use gpui_kit::prelude::*;
use gpui_kit::{App, Global};

#[derive(Default)]
pub struct OperationGate {
    state: GateState,
}

impl Global for OperationGate {}

impl OperationGate {
    pub fn init(cx: &mut App) {
        cx.set_global(Self::default());
    }

    pub fn busy(cx: &App) -> bool {
        cx.try_global::<Self>()
            .is_some_and(|gate| gate.state.busy())
    }

    pub fn generation(cx: &App) -> u64 {
        cx.try_global::<Self>()
            .map_or(0, |gate| gate.state.generation)
    }

    pub fn begin_apply(cx: &mut App) -> bool {
        cx.update_global::<Self, _>(|gate, _| gate.state.begin_apply())
    }

    /// Releases the apply slot and returns the new generation.
    pub fn finish_apply(cx: &mut App) -> u64 {
        cx.update_global::<Self, _>(|gate, _| gate.state.finish_apply())
    }

    pub fn set_updater_busy(busy: bool, cx: &mut App) {
        cx.update_global::<Self, _>(|gate, _| gate.state.updater_busy = busy);
    }
}

#[derive(Default)]
struct GateState {
    applying: bool,
    updater_busy: bool,
    generation: u64,
}

impl GateState {
    fn busy(&self) -> bool {
        self.applying || self.updater_busy
    }

    fn begin_apply(&mut self) -> bool {
        if self.busy() {
            return false;
        }
        self.applying = true;
        true
    }

    fn finish_apply(&mut self) -> u64 {
        self.applying = false;
        self.generation += 1;
        self.generation
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_one_apply_runs_across_windows() {
        let mut gate = GateState::default();
        assert!(gate.begin_apply());
        assert!(!gate.begin_apply());
        assert_eq!(gate.finish_apply(), 1);
        assert!(gate.begin_apply());
    }

    #[test]
    fn self_update_blocks_package_applies() {
        let mut gate = GateState {
            updater_busy: true,
            ..Default::default()
        };
        assert!(gate.busy());
        assert!(!gate.begin_apply());
        gate.updater_busy = false;
        assert!(gate.begin_apply());
        assert!(gate.busy());
    }

    #[test]
    fn finishing_advances_the_generation() {
        let mut gate = GateState::default();
        gate.begin_apply();
        let first = gate.finish_apply();
        gate.begin_apply();
        assert!(gate.finish_apply() > first);
        assert!(!gate.busy());
    }
}
