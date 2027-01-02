//! State transitions, shelter search and navigation destinations.

use super::agent::ShelterSearch;
use super::{
    AiAgent, AiBehavior, AiOutcome, AiState, AiTickContext, FLEE_CANDIDATES, FLEE_PATH_ATTEMPTS,
    PATH_RETRY_S, POST_RETURN_M, REPLAN_INTERVAL_S, RUNTIME_PATH_EXPANSIONS, WANDER_CANDIDATES,
    movement, path_attempt_due, reserve_path_query, search, set_state,
};
use crate::engine::entities::sequences::AfterMove;
use crate::engine::nav::{Path, PathQuery};
use glam::Vec3;

/// Chooses the agent's next state from its perception and behavior.
pub(super) fn decide(agent: &mut AiAgent, ctx: &AiTickContext<'_>, out: &mut AiOutcome) {
    if let AiState::Catch { target } = agent.state {
        let target_gone = ctx.target(target).is_none() && !ctx.scripted.contains(&agent.handle);
        if target_gone {
            let cooldown = agent.catch_cooldown.max(1.0);
            set_state(agent, AiState::Idle, out);
            agent.catch_cooldown = cooldown;
        }
        return;
    }
    if matches!(agent.state, AiState::Return { destination }
        if returning_to_post(agent) && at_post(agent, destination))
    {
        agent.after_script_move = None;
        set_state(agent, AiState::Idle, out);
        agent.wait_remaining = agent.def.idle_seconds;
    }
    match agent.def.behavior {
        AiBehavior::Predator => decide_predator(agent, ctx, out),
        AiBehavior::Prey => decide_prey(agent, ctx, out),
        AiBehavior::Follower => decide_follower(agent, ctx, out),
        AiBehavior::Wanderer => decide_wanderer(agent, ctx, out),
        AiBehavior::Skittish => decide_skittish(agent, ctx, out),
        AiBehavior::Idler => decide_idler(agent, ctx, out),
    }
    decide_script_release(agent, out);
}

pub(super) fn returning_to_post(agent: &AiAgent) -> bool {
    matches!(agent.state, AiState::Return { destination }
        if destination == agent.home || agent.carried_idle_post == Some(destination))
        && agent.shelter_return.is_none()
}

pub(super) fn at_home(agent: &AiAgent) -> bool {
    at_post(agent, agent.home)
}

fn at_post(agent: &AiAgent, post: Vec3) -> bool {
    agent.position.distance(post) <= movement::arrival_radius(agent.profile.radius) + 0.01
}

fn start_post_return(agent: &mut AiAgent, destination: Vec3, out: &mut AiOutcome) {
    set_state(agent, AiState::Return { destination }, out);
    agent.path.clear();
    agent.path_goal = None;
    agent.path_done_goal = None;
}

fn decide_script_release(agent: &mut AiAgent, out: &mut AiOutcome) {
    match agent.after_script_move {
        Some(AfterMove::ReturnHome) => {
            if !matches!(agent.state, AiState::Idle) && !agent.ordinary_wandering() {
                return;
            }
            if at_home(agent) {
                agent.after_script_move = None;
            } else {
                start_post_return(agent, agent.home, out);
            }
        }
        Some(AfterMove::Stay) => {
            let returning = returning_to_post(agent);
            if !returning
                && agent.in_wander_radius(agent.position)
                && agent.position.distance(agent.home) <= POST_RETURN_M
            {
                agent.after_script_move = None;
            } else if returning || agent.ordinary_wandering() {
                set_state(agent, AiState::Idle, out);
                agent.wait_remaining = agent.def.idle_seconds;
            }
        }
        None => {}
    }
}

/// Predator: sight means pursue, a heard stimulus means investigate.
fn decide_predator(agent: &mut AiAgent, ctx: &AiTickContext<'_>, out: &mut AiOutcome) {
    if let Some(contact) = agent.contact.clone()
        && agent.def.reacts_to_role(Some(&contact.role))
    {
        let target_ok = ctx
            .target(contact.handle)
            .is_some_and(|target| !target.caught);
        if !contact.heard_only
            && target_ok
            && contact.position.distance(agent.position) <= agent.def.pursue_distance
        {
            search::observe_visual(agent, contact.position);
            agent.interest = None;
            if !matches!(agent.state, AiState::Pursue { target } if target == contact.handle) {
                set_state(
                    agent,
                    AiState::Pursue {
                        target: contact.handle,
                    },
                    out,
                );
                agent.path.clear();
                agent.path_goal = None;
            }
            return;
        }
    }
    search::decide(agent, ctx, out);
}

/// True when an investigate goal has been reached or abandoned.
fn investigation_done(agent: &AiAgent) -> bool {
    let AiState::Investigate { point } = agent.state else {
        return false;
    };
    agent.position.distance(point) < 1.0
        || (agent.path.waypoints.is_empty() && agent.path_age > 1.5)
}

/// Prey: any reacting contact within the flee distance starts a retreat.
#[expect(
    clippy::too_many_lines,
    reason = "Decide and record the prey state and associated path changes together."
)]
fn decide_prey(agent: &mut AiAgent, ctx: &AiTickContext<'_>, out: &mut AiOutcome) {
    let threat = agent.contact.clone().and_then(|contact| {
        let close = contact.position.distance(agent.position)
            <= agent.def.flee_distance.max(contact.radius + 1.0);
        let reacts = agent.def.reacts_to_role(Some(&contact.role));
        (reacts && close).then_some((contact.handle, contact.position))
    });
    let Some((threat_handle, threat_position)) = threat else {
        if matches!(
            agent.state,
            AiState::Flee {
                threat: _,
                destination: _
            }
        ) && (agent.path.waypoints.is_empty()
            || agent
                .path
                .reached()
                .is_none_or(|reached| reached.distance(agent.position) < 0.35))
        {
            set_state(agent, AiState::Idle, out);
        } else if matches!(agent.state, AiState::Investigate { point: _ }) {
            if investigation_done(agent) {
                set_state(agent, AiState::Idle, out);
                agent.interest = None;
            }
        } else if let Some(point) = agent.interest.take() {
            set_state(agent, AiState::Investigate { point }, out);
            agent.path.clear();
            agent.path_goal = None;
            agent.path_age = 0.0;
            agent.path_failed_at = None;
            agent.path_done_goal = None;
        }
        return;
    };
    if matches!(agent.state, AiState::Flee { threat: Some(previous), destination: _ } if previous == threat_handle)
        && agent.path_door_version == ctx.door_version
        && agent
            .path_failed_at
            .is_some_and(|failed| agent.clock - failed < PATH_RETRY_S)
    {
        return;
    }
    let stale = match agent.state {
        AiState::Flee {
            destination,
            threat: previous,
        } => {
            let threat_changed = previous != Some(threat_handle);
            let destination_lost = agent.path_goal != Some(destination);
            let done = agent.path.waypoints.is_empty()
                || (agent.path.complete
                    && agent
                        .path
                        .reached()
                        .is_none_or(|reached| reached.distance(agent.position) < 0.35));
            let threatened =
                threat_position.distance(agent.position) < agent.def.catch_radius * 3.0;
            threat_changed
                || destination_lost
                || done
                || (threatened && agent.path_age >= REPLAN_INTERVAL_S)
        }
        AiState::Idle
        | AiState::Wander { destination: _ }
        | AiState::Hide { destination: _ }
        | AiState::Hidden
        | AiState::Return { destination: _ }
        | AiState::Follow { target: _ }
        | AiState::Investigate { point: _ }
        | AiState::Pursue { target: _ }
        | AiState::Catch { target: _ }
        | AiState::Scripted
        | AiState::Caught => true,
    };
    if !stale {
        return;
    }
    if let Some(destination) = choose_flee_destination(agent, threat_position, ctx, out) {
        // The chooser already built and validated the route; only the state
        // needs the destination so a later tick can tell it apart.
        set_state(
            agent,
            AiState::Flee {
                threat: Some(threat_handle),
                destination,
            },
            out,
        );
    } else {
        // No reachable escape: stop and face the threat without oscillating;
        // a later replan retries when the world changes.
        set_state(
            agent,
            AiState::Flee {
                threat: Some(threat_handle),
                destination: agent.position,
            },
            out,
        );
        agent.path.clear();
        agent.path_goal = Some(agent.position);
        agent.path_done_goal = Some(agent.position);
        agent.path_failed_at = Some(agent.clock);
        agent.path_door_version = ctx.door_version;
        agent.interest = None;
    }
}

/// Sheltered prey roams until threatened, hides only after arriving, and
/// returns along a verified route after a bounded hold.
fn decide_skittish(agent: &mut AiAgent, ctx: &AiTickContext<'_>, out: &mut AiOutcome) {
    match agent.state {
        AiState::Hidden => {
            agent.hidden_remaining = (agent.hidden_remaining - ctx.delta).max(0.0);
            if agent.hidden_remaining <= 0.0 {
                let destination = agent.shelter_return.unwrap_or(agent.home);
                set_state(agent, AiState::Return { destination }, out);
                agent.path.clear();
                agent.path_goal = None;
                agent.path_done_goal = None;
                agent.shelter_cooldown = agent.def.idle_seconds.max(1.0);
            }
            return;
        }
        AiState::Hide { destination } => {
            if route_completed_at(agent, destination) {
                set_state(agent, AiState::Hidden, out);
                agent.speed_mps = 0.0;
                agent.hidden_remaining = agent.def.hide_seconds;
            } else if agent
                .path_failed_at
                .is_some_and(|failed| agent.clock - failed >= PATH_RETRY_S)
            {
                // A newly blocked shelter is abandoned visibly. A failed or
                // partial path can never make the entity disappear.
                set_state(agent, AiState::Idle, out);
                agent.shelter_cooldown = agent.def.idle_seconds.max(1.0);
            }
            return;
        }
        AiState::Return { destination } if !returning_to_post(agent) => {
            if route_completed_at(agent, destination) {
                set_state(agent, AiState::Idle, out);
                agent.shelter_return = None;
                agent.wait_remaining = agent.def.idle_seconds;
                agent.shelter_cooldown = agent.def.idle_seconds.max(1.0);
            }
            // A closed door may temporarily block emergence. Stay visible
            // and retain the return goal; advance retries on its bounded
            // path cadence rather than teleporting or losing the destination.
            return;
        }
        AiState::Idle
        | AiState::Wander { destination: _ }
        | AiState::Return { destination: _ }
        | AiState::Follow { target: _ }
        | AiState::Flee {
            threat: _,
            destination: _,
        }
        | AiState::Investigate { point: _ }
        | AiState::Pursue { target: _ }
        | AiState::Catch { target: _ }
        | AiState::Scripted
        | AiState::Caught => {}
    }
    let threatened = agent.shelter_cooldown <= 0.0
        && agent.contact.as_ref().is_some_and(|contact| {
            agent.def.reacts_to_role(Some(&contact.role))
                && contact.position.distance(agent.position) <= agent.def.flee_distance
        });
    if threatened {
        let return_position = agent.position;
        if let Some(destination) = choose_shelter(agent, ctx, out) {
            agent.shelter_return = Some(return_position);
            set_state(agent, AiState::Hide { destination }, out);
            return;
        }
        if agent.shelter_search.is_some() {
            // Keep all candidate routes comparable across budgeted passes.
            set_state(agent, AiState::Idle, out);
            agent.path.clear();
            agent.path_goal = None;
            agent.speed_mps = 0.0;
            return;
        }
        agent.shelter_cooldown = PATH_RETRY_S;
    } else {
        agent.shelter_search = None;
    }
    decide_wanderer(agent, ctx, out);
}

fn route_completed_at(agent: &AiAgent, destination: Vec3) -> bool {
    agent
        .path_done_goal
        .is_some_and(|goal| goal.distance(destination) < 0.05)
        && agent.position.distance(destination)
            < movement::arrival_radius(agent.profile.radius) + 0.01
}

/// Evaluates at most sixteen authored shelters. Only complete routes count;
/// the shortest reachable walking distance wins, with authored order on ties.
fn choose_shelter(
    agent: &mut AiAgent,
    ctx: &AiTickContext<'_>,
    out: &mut AiOutcome,
) -> Option<Vec3> {
    if !path_attempt_due(agent) {
        return None;
    }
    let nav = ctx.nav?;
    let class = agent.class?;
    let bounds = agent.bounds();
    let mut trial = Path::new();
    let mut search = agent
        .shelter_search
        .take()
        .filter(|search| search.origin == agent.position)
        .filter(|search| search.door_version == ctx.door_version)
        .unwrap_or(ShelterSearch {
            origin: agent.position,
            door_version: ctx.door_version,
            cursor: 0,
            best: None,
        });
    while search.cursor < agent.def.hide_anchors.len() {
        let Some(anchor) = agent.def.hide_anchors.get(search.cursor).copied() else {
            continue;
        };
        let authored = Vec3::from_array(anchor);
        let Some(point) = nav.nearest(
            class,
            authored,
            nav.grid().cell_m.max(0.25),
            0.05,
            ctx,
            agent.profile.can_open_doors,
        ) else {
            search.cursor = search.cursor.saturating_add(1);
            continue;
        };
        if bounds.is_some_and(|volume| !volume.contains(point.position)) {
            search.cursor = search.cursor.saturating_add(1);
            continue;
        }
        let query = PathQuery {
            class,
            start: agent.position,
            goal: point.position,
            can_open_doors: agent.profile.can_open_doors,
            max_expansions: RUNTIME_PATH_EXPANSIONS,
            doors: ctx,
        };
        if !reserve_path_query(agent, out) {
            agent.shelter_search = Some(search);
            return None;
        }
        search.cursor = search.cursor.saturating_add(1);
        let result = nav.path_into_bounded(&query, &mut agent.scratch, &mut trial, bounds);
        if result.is_err() || !trial.complete {
            continue;
        }
        let distance = trial
            .waypoints
            .windows(2)
            .filter_map(|pair| pair.first().zip(pair.get(1)).map(|(a, b)| a.distance(*b)))
            .sum::<f32>();
        if search
            .best
            .as_ref()
            .is_none_or(|(length, _, _)| distance < *length)
        {
            let selected = std::mem::take(&mut trial);
            if let Some((_, _, previous)) =
                search.best.replace((distance, point.position, selected))
            {
                trial = previous;
            }
        }
    }
    let (_, destination, path) = search.best?;
    agent.path = path;
    agent.path_age = 0.0;
    agent.path_door_version = ctx.door_version;
    agent.path_goal = Some(destination);
    agent.path_done_goal = None;
    agent.path_failed_at = None;
    agent.current_waypoint = 0;
    Some(destination)
}

/// Follower: keeps a target tag within a comfortable distance.
fn decide_follower(agent: &mut AiAgent, _ctx: &AiTickContext<'_>, out: &mut AiOutcome) {
    let contact = agent
        .contact
        .clone()
        .filter(|contact| !contact.heard_only && agent.def.reacts_to_role(Some(&contact.role)));
    let Some(active_contact) = contact else {
        if matches!(agent.state, AiState::Follow { target: _ }) {
            set_state(agent, AiState::Idle, out);
        }
        return;
    };
    let desired = (active_contact.radius + 1.2).max(1.0);
    let distance = active_contact.position.distance(agent.position);
    if distance > desired * 1.6
        && !matches!(agent.state, AiState::Follow { target } if target == active_contact.handle)
    {
        set_state(
            agent,
            AiState::Follow {
                target: active_contact.handle,
            },
            out,
        );
        agent.path.clear();
        agent.path_goal = None;
    }
}

/// Wanderer: picks navigable destinations around its post.
fn decide_wanderer(agent: &mut AiAgent, ctx: &AiTickContext<'_>, out: &mut AiOutcome) {
    if let AiState::Wander { destination } = agent.state {
        // An obstructed door invalidates the planned goal. Keep the destination
        // until the planner has actually tried it again under the query budget.
        let awaiting_plan = agent.path_goal != Some(destination)
            && agent.in_wander_radius(agent.position)
            && agent.in_wander_radius(destination);
        let done = agent.path.waypoints.is_empty()
            || (agent.path.complete
                && agent
                    .path
                    .reached()
                    .is_none_or(|reached| reached.distance(agent.position) < 0.45));
        if !awaiting_plan
            && done
            && agent.path_age >= agent.def.idle_seconds
            && agent.opening_door.is_none()
        {
            set_state(agent, AiState::Idle, out);
            agent.wait_remaining = agent.def.idle_seconds;
        } else if agent.path_goal != Some(destination) {
            agent.path.clear();
            agent.path_goal = None;
        }
        return;
    }
    decide_idler(agent, ctx, out);
}

/// Idler: after a wait, walks back to its post, then wanders (a wanderer) or
/// stands (an idler).
///
/// Returning to the authored post makes an idle encounter repeatable.
/// Predators with observed lost-target memory use their separate search policy.
pub(super) fn decide_idler(agent: &mut AiAgent, ctx: &AiTickContext<'_>, out: &mut AiOutcome) {
    match agent.state {
        AiState::Wander { destination: _ } => {
            let done = agent.path.waypoints.is_empty()
                || (agent.path.complete
                    && agent
                        .path
                        .reached()
                        .is_none_or(|reached| reached.distance(agent.position) < 0.45));
            if done && agent.path_age >= agent.def.idle_seconds {
                set_state(agent, AiState::Idle, out);
                agent.wait_remaining = agent.def.idle_seconds;
            }
            return;
        }
        AiState::Idle => {}
        AiState::Follow { target: _ }
        | AiState::Hide { destination: _ }
        | AiState::Hidden
        | AiState::Return { destination: _ }
        | AiState::Flee {
            threat: _,
            destination: _,
        }
        | AiState::Investigate { point: _ }
        | AiState::Pursue { target: _ }
        | AiState::Catch { target: _ }
        | AiState::Scripted
        | AiState::Caught => return,
    }
    if agent.after_script_move == Some(AfterMove::ReturnHome) {
        return;
    }
    agent.wait_remaining = (agent.wait_remaining - ctx.delta).max(0.0);
    if agent.wait_remaining > 0.0 {
        return;
    }
    let post = agent.carried_idle_post.unwrap_or(agent.home);
    if agent.after_script_move != Some(AfterMove::Stay)
        && agent.position.distance(post) > POST_RETURN_M
    {
        start_post_return(agent, post, out);
        return;
    }
    if matches!(
        agent.def.behavior,
        AiBehavior::Wanderer | AiBehavior::Skittish
    ) && let Some(destination) = choose_wander_destination(agent, ctx, out)
    {
        set_state(agent, AiState::Wander { destination }, out);
        return;
    }
    agent.wait_remaining = agent.def.idle_seconds.max(0.5);
}

/// Picks a flee destination from navigable candidates around the threat.
#[expect(
    clippy::too_many_lines,
    reason = "Rank and try candidate routes in the same query-budgeted search."
)]
#[expect(
    clippy::suboptimal_flops,
    reason = "Preserve the rounded candidate coordinates and score ordering for the flee search."
)]
fn choose_flee_destination(
    agent: &mut AiAgent,
    threat: Vec3,
    ctx: &AiTickContext<'_>,
    out: &mut AiOutcome,
) -> Option<Vec3> {
    if !path_attempt_due(agent) {
        return None;
    }
    let nav = ctx.nav?;
    let class = agent.class?;
    let away = {
        let dx = agent.position.x - threat.x;
        let dz = agent.position.z - threat.z;
        let length = dx.hypot(dz);
        if length <= 1.0e-3 {
            (1.0, 0.0)
        } else {
            (dx / length, dz / length)
        }
    };
    let base_angle = away.1.atan2(away.0);
    let mut candidates: Vec<(f32, Vec3)> = Vec::new();
    let candidate_count = u8::try_from(FLEE_CANDIDATES).ok()?;
    for index in 0..candidate_count {
        // The first candidate is straight away from the threat; the rest
        // sweep the full circle so a cornered agent always has choices.
        let turn = (f32::from(index) / f32::from(candidate_count)) * std::f32::consts::TAU;
        let (sin, cos) = (base_angle + turn).sin_cos();
        for distance in [
            agent.def.flee_distance * 0.6,
            agent.def.flee_distance,
            agent.def.flee_distance * 1.5,
        ] {
            let candidate = Vec3::new(
                agent.position.x + cos * distance,
                agent.position.y,
                agent.position.z + sin * distance,
            );
            let Some(point) = nav.nearest(
                class,
                candidate,
                nav.grid().cell_m.max(1.2),
                1.5,
                ctx,
                agent.profile.can_open_doors,
            ) else {
                continue;
            };
            if point.position.distance(agent.position)
                <= movement::arrival_radius(agent.profile.radius)
            {
                continue;
            }
            let Some(region) = nav.grid().region_of(class, point.cell) else {
                continue;
            };
            let separation = threat.distance(point.position);
            let region_cells =
                f32::from(u16::try_from(nav.region_cells(class, region).min(4000)).unwrap_or(4000));
            // Never pick a destination that starts by running at the threat:
            // the farther side of a big region is useless if reaching it means
            // passing through the predator.
            #[expect(
                clippy::arithmetic_side_effects,
                reason = "glam vector addition, subtraction and scaling intentionally use ordinary f32 arithmetic; no integer sizing or indexing is performed here."
            )]
            let (to_candidate, to_threat) =
                (point.position - agent.position, threat - agent.position);
            let approach =
                if to_candidate.length_squared() > 1.0e-6 && to_threat.length_squared() > 1.0e-6 {
                    to_candidate.normalize().dot(to_threat.normalize())
                } else {
                    0.0
                };
            // Prefer separation, then a large region (fewer blind ends), then
            // open space (a corner has fewer walkable neighbours), then
            // proximity to the current position so the run stays readable.
            let openness = f32::from(nav.open_neighbours(class, point.cell));
            let score = separation + (region_cells.min(4000.0) / 4000.0) * 0.8 + openness * 0.12
                - point.position.distance(agent.position) * 0.05
                - approach.max(0.0) * 3.0;
            candidates.push((score, point.position));
        }
    }
    if candidates.is_empty() {
        return None;
    }
    // Highest score first; ties break on position so the choice is
    // deterministic. A candidate whose real path is unreachable falls through
    // to the next one instead of leaving the agent frozen.
    candidates.sort_by(|a, b| {
        b.0.partial_cmp(&a.0)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.1.x.total_cmp(&b.1.x))
            .then_with(|| a.1.z.total_cmp(&b.1.z))
    });
    for (_, destination) in candidates.into_iter().take(FLEE_PATH_ATTEMPTS) {
        let query = PathQuery {
            class,
            start: agent.position,
            goal: destination,
            can_open_doors: agent.profile.can_open_doors,
            max_expansions: RUNTIME_PATH_EXPANSIONS,
            doors: ctx,
        };
        if !reserve_path_query(agent, out) {
            break;
        }
        let mut path = std::mem::take(&mut agent.path);
        let bounds = agent.bounds();
        let result = nav.path_into_bounded(&query, &mut agent.scratch, &mut path, bounds);
        agent.path = path;
        if result.is_ok() {
            agent.path_age = 0.0;
            agent.path_failed_at = None;
            agent.path_done_goal = None;
            agent.path_door_version = ctx.door_version;
            agent.path_goal = Some(destination);
            agent.current_waypoint = 0;
            return Some(destination);
        }
    }
    None
}

/// Picks a navigable wander destination near the agent.
///
/// Several directions around the post are tried before giving up, so a large
/// wander radius next to a wall does not make the agent stand still forever.
#[expect(
    clippy::cast_precision_loss,
    clippy::as_conversions,
    reason = "The eight candidate indices convert exactly; the u32 perception phase intentionally becomes a rounded finite f32 angular offset without changing its stored counter."
)]
#[expect(
    clippy::suboptimal_flops,
    reason = "Preserve the rounded waypoint coordinates sampled on each deterministic turn."
)]
fn choose_wander_destination(
    agent: &mut AiAgent,
    ctx: &AiTickContext<'_>,
    out: &mut AiOutcome,
) -> Option<Vec3> {
    if !path_attempt_due(agent) || !agent.in_wander_radius(agent.position) {
        return None;
    }
    let nav = ctx.nav?;
    let class = agent.class?;
    let base = agent.clock.mul_add(0.7, agent.perception_phase as f32);
    let bounds = agent.bounds();
    for index in 0..WANDER_CANDIDATES {
        let angle = base + index as f32 * std::f32::consts::TAU / WANDER_CANDIDATES as f32;
        let (sin, cos) = angle.sin_cos();
        let distance = agent.def.wander_radius * (0.55 + 0.35 * sin.abs());
        let candidate = bounds.map_or_else(
            || {
                Vec3::new(
                    agent.home.x + cos * distance,
                    agent.position.y,
                    agent.home.z + sin * distance,
                )
            },
            |volume| {
                let radius = agent.def.wander_radius;
                let x0 = volume.min.x.max(agent.home.x - radius);
                let x1 = volume.max.x.min(agent.home.x + radius);
                let z0 = volume.min.z.max(agent.home.z - radius);
                let z1 = volume.max.z.min(agent.home.z + radius);
                Vec3::new(
                    (x1 - x0).mul_add(0.5 + 0.45 * cos, x0),
                    agent.home.y,
                    (z1 - z0).mul_add(0.5 + 0.45 * sin, z0),
                )
            },
        );
        if !agent.in_wander_radius(candidate) {
            continue;
        }
        let Some(point) = nav.nearest(
            class,
            candidate,
            2.5,
            1.5,
            ctx,
            agent.profile.can_open_doors,
        ) else {
            continue;
        };
        if bounds.is_none_or(|volume| volume.contains(point.position))
            && agent.in_wander_radius(point.position)
            && (point.position.x - agent.position.x).hypot(point.position.z - agent.position.z)
                > movement::arrival_radius(agent.profile.radius)
        {
            let query = PathQuery {
                class,
                start: agent.position,
                goal: point.position,
                can_open_doors: agent.profile.can_open_doors,
                max_expansions: RUNTIME_PATH_EXPANSIONS,
                doors: ctx,
            };
            if !reserve_path_query(agent, out) {
                break;
            }
            let result = nav.path_into_bounded(&query, &mut agent.scratch, &mut agent.path, bounds);
            if result.is_ok() && agent.path.complete && wander_route_in_bounds(agent, &agent.path) {
                agent.path_goal = Some(point.position);
                agent.path_door_version = ctx.door_version;
                agent.path_age = 0.0;
                agent.path_failed_at = None;
                agent.path_done_goal = None;
                agent.current_waypoint = 0;
                skip_wander_projection(agent);
                return Some(point.position);
            }
        }
    }
    agent.path.clear();
    None
}

pub(super) fn wander_route_in_bounds(agent: &AiAgent, path: &Path) -> bool {
    // The first waypoint may be an artificial projection of the actual feet.
    path.reached()
        .is_some_and(|point| agent.in_wander_radius(point))
        && path
            .waypoints
            .iter()
            .skip(1)
            .all(|point| agent.in_wander_radius(*point))
}

pub(super) fn skip_wander_projection(agent: &mut AiAgent) {
    if agent.current_waypoint == 0
        && agent.path.waypoints.len() > 1
        && agent
            .path
            .waypoints
            .first()
            .is_some_and(|point| !agent.in_wander_radius(*point))
    {
        agent.current_waypoint = 1;
    }
}
