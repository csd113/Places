//! Starter pistol inventory and presentation timing for single-player Places.

pub const CAPABILITY: &str = "starter-pistol-v1";
pub const MODEL: &str = "shared/tools/starter_pistol.glb";
pub const ARM_MODEL: &str = "shared/tools/starter_pistol_arm.glb";
pub const SLIDE_MODEL: &str = "shared/tools/starter_pistol_slide.glb";
pub const MAGAZINE_MODEL: &str = "shared/tools/starter_pistol_magazine.glb";
pub const INSERT_MODEL: &str = "shared/tools/starter_pistol_insert.glb";
pub const NPC_MODEL: &str = "shared/tools/starter_pistol_world.glb";
pub const NPC_MOTION: &str = "entities/mannequin/model/mannequin_pistol_motion.glb";
pub const CASING_MODEL: &str = "shared/tools/starter_pistol_casing.glb";
pub const MAGAZINE_PROP: &str = "core:starter_pistol_magazine";
pub const IMPACT_TEXTURE: &str = "shared/tools/starter_pistol_impact.webp";
pub const DAMAGE_HP: u16 = 2;
pub const MAGAZINE: u16 = 10;
pub const HORDE_RESERVE: u16 = 120;
pub const SHOT_RANGE: f32 = 40.0;
pub const MAX_PICKUPS: usize = 24;
pub const PLAYER_MODELS: [&str; 4] = [MODEL, ARM_MODEL, SLIDE_MODEL, INSERT_MODEL];
const INSERT_SECONDS: f32 = 0.46;
const RELOAD_SECONDS: f32 = 0.58;
pub(crate) const INSERT_PROGRESS: f32 = INSERT_SECONDS / RELOAD_SECONDS;
pub(crate) const CYCLE_SECONDS: f32 = 0.105;

#[must_use]
pub fn is_pickup(
    level: &crate::engine::level::LevelDef,
    prop: &crate::engine::level::PropDef,
) -> bool {
    level.tools.pistol && prop.model == MAGAZINE_PROP
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AmmoMode {
    #[default]
    Off,
    Reserve,
    Magazine,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Trigger {
    Ignored,
    Empty,
    Fired,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ReloadCues {
    pub inserted: bool,
    pub slide_released: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct AmmoReadout {
    pub loaded: u16,
    pub reserve: u16,
    pub mode: AmmoMode,
    pub reloading: bool,
}

#[derive(Clone, Copy)]
struct Reload {
    time: f32,
    began_empty: bool,
}

pub struct MagazineState {
    loaded: u16,
    reserve: u16,
    mode: AmmoMode,
    reload: Option<Reload>,
    since_shot: f32,
}

impl Default for MagazineState {
    fn default() -> Self {
        Self {
            loaded: MAGAZINE,
            reserve: MAGAZINE,
            mode: AmmoMode::Off,
            reload: None,
            since_shot: CYCLE_SECONDS,
        }
    }
}

impl MagazineState {
    #[must_use]
    pub const fn readout(&self) -> AmmoReadout {
        AmmoReadout {
            loaded: if matches!(self.mode, AmmoMode::Magazine) {
                MAGAZINE
            } else {
                self.loaded
            },
            reserve: self.reserve,
            mode: self.mode,
            reloading: self.reload.is_some(),
        }
    }

    pub fn set_mode(&mut self, mode: AmmoMode) {
        self.mode = mode;
        if mode == AmmoMode::Magazine {
            self.cancel_reload();
        }
    }

    pub const fn add_magazine(&mut self) -> bool {
        let after = self.reserve.saturating_add(MAGAZINE);
        let changed = after != self.reserve;
        self.reserve = after;
        changed
    }

    pub(crate) fn supply_reserve(&mut self, limit: u16) -> bool {
        if !matches!(self.mode, AmmoMode::Off) || self.reserve >= limit {
            return false;
        }
        self.reserve = self.reserve.saturating_add(MAGAZINE).min(limit);
        true
    }

    pub(crate) fn reconcile_horde_ammo(&mut self, authoritative: AmmoReadout) {
        if self.mode == AmmoMode::Off && self.reload.is_none() && !authoritative.reloading {
            self.loaded = authoritative.loaded;
            self.reserve = authoritative.reserve;
        }
    }

    pub fn pull_trigger(&mut self) -> Trigger {
        if self.reload.is_some() {
            return Trigger::Ignored;
        }
        if self.mode != AmmoMode::Magazine {
            if self.loaded == 0 {
                return Trigger::Empty;
            }
            self.loaded = self.loaded.saturating_sub(1);
        }
        self.since_shot = 0.0;
        Trigger::Fired
    }

    pub(crate) fn pull_horde_peer_trigger(&mut self) -> Trigger {
        if self.since_shot < CYCLE_SECONDS {
            return Trigger::Ignored;
        }
        self.pull_trigger()
    }

    pub const fn begin_reload(&mut self) -> bool {
        if self.loaded == MAGAZINE
            || matches!(self.mode, AmmoMode::Magazine)
            || (self.reserve == 0 && matches!(self.mode, AmmoMode::Off))
            || self.reload.is_some()
        {
            return false;
        }
        self.reload = Some(Reload {
            time: 0.0,
            began_empty: self.loaded == 0,
        });
        true
    }

    pub const fn cancel_reload(&mut self) {
        self.reload = None;
    }

    pub fn advance(&mut self, seconds: f32) -> ReloadCues {
        if !seconds.is_finite() || seconds <= 0.0 {
            return ReloadCues::default();
        }
        self.since_shot = (self.since_shot + seconds).min(CYCLE_SECONDS);
        let Some(reload) = self.reload.as_mut() else {
            return ReloadCues::default();
        };
        let next = reload.time + seconds.min(RELOAD_SECONDS);
        let inserted = reload.time < INSERT_SECONDS && next >= INSERT_SECONDS;
        if inserted {
            let space = MAGAZINE.saturating_sub(self.loaded);
            let added = if self.mode == AmmoMode::Reserve {
                space
            } else {
                let added = space.min(self.reserve);
                self.reserve = self.reserve.saturating_sub(added);
                added
            };
            self.loaded = self.loaded.saturating_add(added);
        }
        let finished = next >= RELOAD_SECONDS;
        let slide_released = inserted && reload.began_empty && self.loaded > 0;
        reload.time = next;
        if finished {
            self.reload = None;
        }
        ReloadCues {
            inserted,
            slide_released,
        }
    }

    #[must_use]
    pub const fn reload_progress(&self) -> Option<f32> {
        match self.reload {
            Some(reload) => Some(reload.time / RELOAD_SECONDS),
            None => None,
        }
    }

    #[must_use]
    pub const fn cycle_progress(&self) -> f32 {
        self.since_shot / CYCLE_SECONDS
    }
}
