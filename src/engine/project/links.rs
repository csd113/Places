//! Project-wide checks use only the names needed after releasing a parsed member.
use std::collections::{BTreeMap, BTreeSet};

use crate::engine::entities::logic::{Destination, LogicKind, linked_exits};
use crate::engine::level::LevelDef;

pub struct ArrivalTargets {
    markers: BTreeSet<String>,
    nodes: BTreeMap<String, LogicKind>,
}

impl From<&LevelDef> for ArrivalTargets {
    fn from(level: &LevelDef) -> Self {
        Self {
            markers: level
                .arrivals
                .iter()
                .map(|point| point.id.clone())
                .collect(),
            nodes: level
                .logic_nodes
                .iter()
                .map(|node| (node.id.clone(), node.kind))
                .collect(),
        }
    }
}

impl ArrivalTargets {
    pub fn validate(&self, source: &str, exit: &Destination) -> Result<(), String> {
        let Destination::Marker { id, marker, flags } = exit else {
            return Ok(());
        };
        if !self.markers.contains(marker) {
            return Err(format!(
                "Exit from '{source}' to '{id}': missing arrival marker '{marker}'"
            ));
        }
        for flag in flags {
            if self.nodes.get(flag) != Some(&LogicKind::Latch) {
                return Err(format!(
                    "Exit from '{source}' to '{id}': carried flag '{flag}' must name a destination latch"
                ));
            }
        }
        Ok(())
    }
}

#[derive(Default)]
pub struct ProjectLinks<'a> {
    targets: BTreeMap<&'a str, ArrivalTargets>,
    exits: Vec<(&'a str, Destination)>,
}

impl<'a> ProjectLinks<'a> {
    pub fn record(&mut self, id: &'a str, level: &LevelDef) {
        drop(self.targets.insert(id, ArrivalTargets::from(level)));
        if !level.transitions.is_empty() {
            self.exits
                .extend(linked_exits(level).map(|exit| (id, exit.clone())));
        }
    }

    pub fn validate(&self, check: &impl Fn() -> Result<(), String>) -> Result<(), String> {
        for (source, exit) in &self.exits {
            check()?;
            self.targets
                .get(exit.id())
                .ok_or_else(|| format!("Exit from '{source}' to unknown member '{}'", exit.id()))?
                .validate(source, exit)?;
        }
        Ok(())
    }
}
