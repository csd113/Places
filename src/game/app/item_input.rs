//! A held-item mouse edge survives only eligible captured gameplay. Observing
//! mouse releases before menu/console consumption prevents clicks from leaking.
use crate::game::pistol::ToolInput;
use std::collections::VecDeque;

#[derive(Default)]
pub struct CarryInput {
    left_down: bool,
    focus_guard: bool,
    pending: Option<u64>,
    world_click: bool,
    tool_actions: VecDeque<ToolInput>,
}

#[derive(Clone, Copy)]
pub struct MouseContext {
    pub gameplay: bool,
    pub captured: bool,
    pub held: Option<u64>,
}

impl CarryInput {
    pub(super) fn push_tool_key(&mut self, action: ToolInput) {
        self.tool_actions.push_back(action);
    }

    pub(super) fn take_tool_action(&mut self, eligible: bool) -> Option<ToolInput> {
        if eligible {
            self.tool_actions.pop_front()
        } else {
            self.tool_actions.clear();
            None
        }
    }

    /// Only an unclaimed mouse edge can throw or press a world button.
    pub(super) const fn record_world_click(&mut self, held: Option<u64>) {
        self.world_click = held.is_none();
        self.pending = held;
    }
    pub fn invalidate(&mut self) {
        self.pending = None;
        self.world_click = false;
        self.tool_actions.clear();
        self.focus_guard = true;
    }
    pub fn mouse_button(&mut self, pressed: bool, context: MouseContext) {
        if !pressed {
            self.left_down = false;
            return;
        }
        if self.left_down {
            return;
        }
        self.left_down = true;
        if context.gameplay && context.captured && !self.focus_guard {
            self.tool_actions
                .push_back(ToolInput::Click { held: context.held });
        }
    }

    pub fn focus_changed(&mut self, left_down: bool) {
        self.left_down = left_down;
        self.focus_guard = true;
        self.pending = None;
        self.world_click = false;
        self.tool_actions.clear();
    }

    pub const fn take_world_click(&mut self, gameplay: bool) -> bool {
        let pressed = self.world_click;
        self.world_click = false;
        gameplay && pressed
    }
    pub fn take_throw(&mut self, gameplay: bool) -> Option<u64> {
        self.focus_guard = false;
        self.tool_actions.clear();
        let pending = self.pending.take();
        gameplay.then_some(pending).flatten()
    }
    pub const fn take_elevator_click(&mut self, eligible: bool) -> bool {
        eligible && self.pending.take().is_some()
    }
}

#[cfg(test)]
#[path = "../tests/elevator_input.rs"]
mod tests;
