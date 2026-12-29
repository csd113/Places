//! Each visible player owns a display-only tool assembly at the final grip.
//! No part is an inventory item, pickup, physics body or shot receiver.

use crate::engine::{logging, render::Renderer, rules::pistol, tools::CROWBAR_MODEL};

// Three consecutive keys per avatar, below the console and representation
// ranges and above the magazine pickups. Slot zero is always the local body.
const TOOL_BASE: u64 = u64::MAX - 3000;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Assembly {
    Crowbar(u64),
    Pistol([u64; 3]),
}

impl Assembly {
    const fn keys(&self) -> &[u64] {
        match self {
            Self::Crowbar(key) => std::slice::from_ref(key),
            Self::Pistol(keys) => keys,
        }
    }
}

#[derive(Default)]
pub(in crate::game) struct WorldTool {
    attached: Option<Assembly>,
    visible: bool,
}

impl WorldTool {
    pub(in crate::game) fn sync(&mut self, renderer: &mut Renderer, id: &str, peer: Option<u8>) {
        let Some(pose) = renderer.player_tool_pose(id) else {
            self.hide(renderer);
            return;
        };
        let slot = peer.map_or(0, |index| u64::from(index).saturating_add(1));
        let frame = TOOL_BASE.saturating_sub(slot.saturating_mul(3));
        let grip = pose.grip.to_array();
        let rotation = pose.rotation.to_array();
        if let Some([slide, magazine]) = pose.pistol_parts() {
            let slide_key = frame.saturating_sub(1);
            let magazine_key = frame.saturating_sub(2);
            self.place(
                renderer,
                Assembly::Pistol([frame, slide_key, magazine_key]),
                [
                    (frame, pistol::MODEL, grip),
                    (slide_key, pistol::SLIDE_MODEL, slide),
                    (magazine_key, pistol::INSERT_MODEL, magazine),
                ],
                rotation,
            );
        } else {
            self.place(
                renderer,
                Assembly::Crowbar(frame),
                [(frame, CROWBAR_MODEL, grip)],
                rotation,
            );
        }
    }

    fn place<const N: usize>(
        &mut self,
        renderer: &mut Renderer,
        assembly: Assembly,
        parts: [(u64, &str, [f32; 3]); N],
        rotation: [f32; 4],
    ) {
        if self.attached != Some(assembly) {
            let retired: &[u64] = self.attached.as_ref().map_or(&[], Assembly::keys);
            self.visible = renderer.replace_player_tool(retired, parts, rotation);
            self.attached = self.visible.then_some(assembly);
            if !self.visible {
                logging::warn_once("player-world-tool", "Could not attach the player tool");
            }
        } else if parts
            .into_iter()
            .all(|(key, _, position)| renderer.publish_visible_model_pose(key, position, rotation))
        {
            self.visible = true;
        } else {
            self.clear(renderer);
        }
    }

    // Temporary interactions can borrow the hand without rebuilding geometry.
    pub(super) fn hide(&mut self, renderer: &mut Renderer) {
        if self.visible
            && let Some(assembly) = self.attached
        {
            for &key in assembly.keys() {
                let _hidden = renderer.set_runtime_model_visible(key, false);
            }
            self.visible = false;
        }
    }

    pub(in crate::game) fn clear(&mut self, renderer: &mut Renderer) {
        if let Some(assembly) = self.attached.take() {
            let _removed = renderer.despawn_runtime_models(assembly.keys());
        }
        self.visible = false;
    }
}
