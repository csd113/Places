//! A held prop must survive clicking a lift button, while ordinary clicks still
//! throw and focus guards still discard input. Pure edge ownership, no game I/O.
use super::{CarryInput, MouseContext};
use crate::game::pistol::ToolInput;

// Protects the new tool/carry ownership boundary: a held or empty click cannot
// also throw, activate a lift or repeat while held. Pure edges cost microseconds.
#[test]
fn tool_claims_one_mouse_edge_before_carry_or_world_actions() {
    for held in [None, Some(9_u64)] {
        let mut input = CarryInput::default();
        let context = MouseContext {
            gameplay: true,
            captured: true,
            held,
        };
        input.mouse_button(true, context);
        assert_eq!(
            input.take_tool_action(true),
            Some(ToolInput::Click { held })
        );
        assert_eq!(input.take_tool_action(true), None);
        assert!(!input.take_world_click(true));
        assert!(!input.take_elevator_click(true));
        assert_eq!(input.take_throw(true), None);
        input.mouse_button(true, context);
        assert_eq!(
            input.take_tool_action(true),
            None,
            "held button never repeats"
        );
        input.mouse_button(false, context);
        input.focus_changed(false);
        input.mouse_button(true, context);
        assert_eq!(
            input.take_tool_action(true),
            None,
            "focus-recapture click cannot attack"
        );
    }
}

// A single SDL batch can contain fire, reload and selection. Reordering
// reload before the first click would silently drop an eligible shot.
#[test]
fn pistol_keeps_distinct_clicks_and_key_order_between_frames() {
    let mut input = CarryInput::default();
    let context = MouseContext {
        gameplay: true,
        captured: true,
        held: None,
    };
    input.mouse_button(true, context);
    input.mouse_button(true, context);
    input.mouse_button(false, context);
    input.push_tool_key(ToolInput::Reload);
    input.mouse_button(true, context);
    input.mouse_button(false, context);
    input.push_tool_key(ToolInput::ToggleCrowbar);
    input.mouse_button(true, context);
    assert_eq!(
        std::iter::from_fn(|| input.take_tool_action(true)).collect::<Vec<_>>(),
        [
            ToolInput::Click { held: None },
            ToolInput::Reload,
            ToolInput::Click { held: None },
            ToolInput::ToggleCrowbar,
            ToolInput::Click { held: None },
        ],
        "Each complete press stays on the original side of reload and selection"
    );
    assert_eq!(
        input.take_tool_action(true),
        None,
        "The batch is consumed once"
    );
}

#[test]
fn held_button_click_is_consumed_once_without_throwing() {
    let mut input = CarryInput::default();
    let context = MouseContext {
        gameplay: true,
        captured: true,
        held: Some(9),
    };
    input.mouse_button(true, context);
    assert_eq!(
        input.take_tool_action(true),
        Some(ToolInput::Click { held: Some(9) })
    );
    input.record_world_click(Some(9));
    assert!(input.take_elevator_click(true));
    assert!(!input.take_elevator_click(true));
    assert_eq!(input.take_throw(true), None);
    input.mouse_button(false, context);
    input.mouse_button(true, context);
    assert_eq!(
        input.take_tool_action(true),
        Some(ToolInput::Click { held: Some(9) })
    );
    input.record_world_click(Some(9));
    assert!(!input.take_elevator_click(false));
    assert_eq!(input.take_throw(true), Some(9));
    input.focus_changed(false);
    input.mouse_button(true, context);
    assert!(!input.take_elevator_click(true));
    assert_eq!(input.take_throw(true), None);
}

// Mixed batches must preserve the ordinary mouse press on either side of a
// pistol press. One edge is consumed by the tool and the other by the world.
#[test]
fn pistol_cannot_clear_a_separate_ordinary_click() -> Result<(), &'static str> {
    for pistol_first in [false, true] {
        let mut input = CarryInput::default();
        let context = MouseContext {
            gameplay: true,
            captured: true,
            held: None,
        };
        input.mouse_button(true, context);
        input.mouse_button(false, context);
        input.push_tool_key(ToolInput::TogglePistol);
        input.mouse_button(true, context);
        let mut pistol_selected = pistol_first;
        while let Some(action) = input.take_tool_action(true) {
            match action {
                ToolInput::TogglePistol => pistol_selected = !pistol_selected,
                ToolInput::Click { held } if !pistol_selected => input.record_world_click(held),
                ToolInput::Click { held: _ } => (),
                ToolInput::Reload | ToolInput::ToggleCrowbar => {
                    return Err("only selection and click are queued");
                }
            }
        }
        assert!(input.take_world_click(true));
        assert!(!input.take_world_click(true));
    }
    Ok(())
}
