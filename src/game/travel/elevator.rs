//! A lift transition retains the rider in cabin space until private admission.
use crate::engine::{elevator::LevelDeparture, entities::LevelTransition};
use crate::game::{Game, Stance, TWO_PI};
use glam::{Vec2, Vec3};

pub(in crate::game) struct Arrival {
    pub(in crate::game) id: String,
    pub(in crate::game) frame: crate::engine::elevator::CabinFrame,
    local_feet: Vec3,
    relative_yaw: f32,
    pitch: f32,
    stance: Stance,
    eye_offset: f32,
    duck_fraction: f32,
    grounded: bool,
    vertical_velocity: f32,
}

impl Game {
    pub(in crate::game) fn transition_elevator_arrival(
        &self,
        transition: &LevelTransition,
    ) -> Result<Option<Arrival>, String> {
        match transition {
            LevelTransition::Script(_) | LevelTransition::Linked(_) => Ok(None),
            LevelTransition::Elevator(departure) => {
                self.elevator_departure_pose(departure).map(Some)
            }
        }
    }

    pub(in crate::game) fn elevator_departure_pose(
        &self,
        departure: &LevelDeparture,
    ) -> Result<Arrival, String> {
        let source = self
            .entities()
            .elevators()
            .iter()
            .find(|e| e.def.id == departure.source)
            .ok_or("Departure elevator is missing")?;
        let feet = Vec3::new(
            self.player_position.x,
            self.feet_y(),
            self.player_position.z,
        );
        if !self.player_motion_is_finite()
            || !source.contains(feet, 0.25)
            || self.player_shape.is_some()
            || self.form_model().is_some()
            || self.noclip_enabled()
        {
            return Err("Elevator departure needs a safe normal player inside the cabin".into());
        }
        let mut local_feet = source.def.local(feet);
        local_feet.y -= source.y;
        Ok(Arrival {
            id: departure.arrival.clone(),
            frame: crate::engine::elevator::CabinFrame::from_elevator(source),
            local_feet,
            // ElevatorDef::point rotates local -Z towards world -X, whereas
            // player yaw grows towards +X. These angles have opposite signs.
            relative_yaw: self.player_yaw + source.def.rotation_degrees.to_radians(),
            pitch: self.player_pitch,
            stance: self.stance,
            eye_offset: self.eye_offset_current,
            duck_fraction: self.duck_fraction,
            grounded: self.grounded,
            vertical_velocity: self.vertical_velocity,
        })
    }

    /// Only called on the private candidate. An obstructed exact destination
    /// rejects the load and reopens the resident source; it never recentres.
    pub(in crate::game) fn arrive_elevator_from(
        &mut self,
        arrival: &Arrival,
    ) -> Result<(), String> {
        let _default_pose = self.entities_mut().arrive_elevator(&arrival.id)?;
        let target = self
            .entities()
            .elevators()
            .iter()
            .find(|e| e.def.id == arrival.id)
            .ok_or("Arrival elevator is missing")?;
        let feet = target.def.point(
            arrival.local_feet.x,
            target.y + arrival.local_feet.y,
            arrival.local_feet.z,
        );
        let yaw =
            (arrival.relative_yaw - target.def.rotation_degrees.to_radians()).rem_euclid(TWO_PI);
        if !target.contains(feet, 0.25)
            || !self.body_fits_for(
                feet,
                arrival.stance.height(),
                crate::engine::collision::PLAYER_RADIUS,
            )
        {
            return Err(
                "Arrival cabin is obstructed at the rider's position; departure retained".into(),
            );
        }
        self.stance = arrival.stance;
        self.eye_offset_current = arrival.eye_offset;
        self.duck_fraction = arrival.duck_fraction;
        self.player_position.x = feet.x;
        self.player_position.z = feet.z;
        self.set_feet_y(feet.y);
        self.player_yaw = yaw;
        self.player_pitch = arrival.pitch;
        self.horizontal_velocity = Vec2::ZERO;
        self.last_command_velocity = Vec3::ZERO;
        self.vertical_velocity = arrival.vertical_velocity;
        self.grounded = arrival.grounded;
        self.player_floor_y = feet.y - arrival.local_feet.y;
        self.reseed_trigger_inside();
        Ok(())
    }
}
