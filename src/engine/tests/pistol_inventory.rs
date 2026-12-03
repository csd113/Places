//! The clockless trigger and reload insertion boundary can regress independently
//! of presentation. This fixture is ten input calls and uses no renderer or I/O.
use super::*;

#[test]
fn reload_commits_once_at_insertion_and_preserves_ammo_when_interrupted() {
    let mut state = MagazineState::default();
    for _ in 0..MAGAZINE {
        assert_eq!(
            state.pull_trigger(),
            Trigger::Fired,
            "Every distinct click fires at the same simulation time"
        );
    }
    assert_eq!(
        state.pull_trigger(),
        Trigger::Empty,
        "Only the following click dry fires"
    );
    assert!(state.begin_reload(), "Empty gun can reload with reserve");
    assert_eq!(
        state.pull_trigger(),
        Trigger::Ignored,
        "Reload owns the trigger"
    );
    assert!(
        !state.advance(0.35).inserted,
        "Ammo remains untouched before insertion"
    );
    state.cancel_reload();
    assert_eq!(
        state.readout().reserve,
        MAGAZINE,
        "Cancelled insertion spends no reserve"
    );
    assert_eq!(
        state.pull_trigger(),
        Trigger::Empty,
        "Slide returns to empty after interrupt"
    );
    assert!(state.begin_reload(), "Can retry");
    assert_eq!(
        state.advance(0.9),
        ReloadCues {
            inserted: true,
            slide_released: true
        },
        "A long tick crosses both events once"
    );
    assert_eq!(
        state.advance(0.9),
        ReloadCues::default(),
        "No duplicate marker event"
    );
    assert_eq!(
        (state.readout().loaded, state.readout().reserve),
        (MAGAZINE, 0),
        "Last finite reserve moved into the magazine"
    );

    let _tactical_round = state.pull_trigger();
    assert!(!state.begin_reload(), "Empty reserve cannot top up");
    state.set_mode(AmmoMode::Reserve);
    assert!(state.begin_reload(), "Infinite reserve still uses reload");
    assert_eq!(
        state.advance(0.9),
        ReloadCues {
            inserted: true,
            slide_released: false
        },
        "Tactical reload inserts without releasing a locked slide"
    );
    assert_eq!(
        state.readout().reserve,
        0,
        "Infinite reserve did not mutate finite reserve"
    );
    assert_eq!(
        state.pull_trigger(),
        Trigger::Fired,
        "Infinite reserve still drains the magazine"
    );
    state.set_mode(AmmoMode::Magazine);
    assert_eq!(
        state.pull_trigger(),
        Trigger::Fired,
        "Infinite loaded mode fires"
    );
    assert_eq!(
        state.readout().loaded,
        MAGAZINE,
        "Infinite loaded mode stays full"
    );
    state.set_mode(AmmoMode::Off);
    assert_eq!(
        state.readout().loaded,
        MAGAZINE.saturating_sub(1),
        "Turning off restores actual finite ammo"
    );
    assert!(state.add_magazine(), "A magazine adds reserve");
    assert_eq!(
        state.readout().reserve,
        MAGAZINE,
        "Pickup adds one magazine, with exact ammunition"
    );
}
