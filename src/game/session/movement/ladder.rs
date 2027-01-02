//! Ladder attachment, climbing and dismounts.

use super::HorizontalMode;

use super::super::{
    CONTACT_EPS, Game, LADDER_CLIMB_SPEED, LADDER_INTENT_THRESHOLD, LADDER_SIDE_SPEED_FACTOR,
    Ladder, PLAYER_STEP_HEIGHT, STEP_EPS, Settings, Vec3, locomotion,
};

/// The component of `move_dir` along a ladder's facing, with zero for no
/// input so a released key never counts as intent.
fn normalized_climb_intent(move_dir: Vec3, ladder: &Ladder) -> f32 {
    if move_dir.length_squared() <= 0.0 {
        return 0.0;
    }
    let normalized = move_dir.normalize();
    ladder.climb_intent(normalized.x, normalized.z)
}

impl Game {
    /// Attaches to and climbs a ladder, or reports that the frame was not a
    /// climbing frame.
    ///
    /// Attachment needs all of: the player's disc over the ladder footprint,
    /// the body vertically over its authored reach, the player on the approach
    /// side (behind the facing direction) and movement input pointing along
    /// the climb direction. There is no climb key: walking into the face with
    /// movement intent is the input. While attached, holding the toward input
    /// climbs up, releasing holds position, backing away detaches, Jump
    /// detaches with a launch, and an overhead stops the rise. Horizontal
    /// movement stays collision-checked, so the deck is reached by rising to
    /// the ladder top and stepping onto the real floor.
    pub(super) fn update_ladder(
        &mut self,
        move_dir: Vec3,
        jump_pressed: bool,
        delta: f32,
        settings: &Settings,
    ) -> bool {
        let (x, z) = (self.player_position.x, self.player_position.z);
        let height = self.body_height();
        if let Some(index) = self.climbing {
            let Some(ladder) = self.ladders.get(index).copied() else {
                self.climbing = None;
                return false;
            };
            if jump_pressed {
                // Detaching from a ladder also clears any stale water-climb state.
                self.climbing = None;
                self.grounded = false;
                self.swimming = false;
                self.water_exit = None;
                self.vertical_velocity = locomotion::LADDER_DETACH_SPEED;
                self.vertical_accumulator = 0.0;
                return false;
            }
            if !ladder.overlaps_disc(x, z, self.body_half())
                || !ladder.overlaps_body_y(self.player_position.y, height)
            {
                self.climbing = None;
                return false;
            }
            let along = normalized_climb_intent(move_dir, &ladder);
            if along < -LADDER_INTENT_THRESHOLD {
                // Backing away releases the ladder instead of climbing down.
                self.climbing = None;
                return false;
            }
            self.climb_step(ladder, move_dir, along, delta, settings);
            return true;
        }

        if move_dir.length_squared() <= 0.0 {
            return false;
        }
        let Some(index) = self.ladders.overlapping(x, z, self.body_half()) else {
            return false;
        };
        let Some(ladder) = self.ladders.get(index).copied() else {
            return false;
        };
        if !ladder.approach_side(x, z) || !ladder.overlaps_body_y(self.player_position.y, height) {
            return false;
        }
        let along = normalized_climb_intent(move_dir, &ladder);
        if along <= LADDER_INTENT_THRESHOLD {
            return false;
        }
        self.climbing = Some(index);
        self.grounded = false;
        self.swimming = false;
        self.water_exit = None;
        self.vertical_velocity = 0.0;
        self.vertical_accumulator = 0.0;
        self.climb_step(ladder, move_dir, along, delta, settings);
        true
    }

    /// One attached climbing step: collision-checked horizontal movement plus
    /// the vertical climb, head clamp and safe top landing.
    fn climb_step(
        &mut self,
        ladder: Ladder,
        move_dir: Vec3,
        along: f32,
        delta: f32,
        settings: &Settings,
    ) {
        if move_dir.length_squared() > 0.0 {
            self.move_horizontal(
                move_dir,
                self.walk_speed(settings) * LADDER_SIDE_SPEED_FACTOR,
                delta,
                HorizontalMode::Airborne,
            );
        }
        let height = self.body_height();
        let feet = self.feet_y;
        let mut target = if along > LADDER_INTENT_THRESHOLD {
            LADDER_CLIMB_SPEED.mul_add(delta, feet).min(ladder.top_y)
        } else {
            feet
        };
        if let Some(limit) = self.head_limit(feet) {
            // An obstruction stops the rise: the player stays attached at the
            // height they reached instead of clipping through the frame.
            target = target.min(limit - height - CONTACT_EPS);
        }
        // An obstruction or a clamp never pushes the climber down: holding the
        // current height is the worst case.
        let clamped_target = target.min(ladder.top_y).max(feet);
        self.set_feet_y(clamped_target);
        self.vertical_velocity = 0.0;
        self.vertical_accumulator = 0.0;

        // Safe top landing: once the feet reach the authored top, a real
        // walkable surface within a step of them takes over. This is a normal
        // grounded transition (the deck under the player), never a snap
        // through the rim: the feet are already at the top.
        if clamped_target >= ladder.top_y - STEP_EPS
            && let Some(support) = self
                .floor
                .walk_height_at(self.player_position.x, self.player_position.z)
            && (support - clamped_target).abs() <= PLAYER_STEP_HEIGHT + STEP_EPS
            && self.head_clear_for(support, height)
        {
            self.player_floor_y = support;
            self.set_feet_y(support);
            self.grounded = true;
            self.swimming = false;
            self.water_exit = None;
            self.climbing = None;
        }
    }
}
