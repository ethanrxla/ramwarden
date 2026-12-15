//! The detector and the ladder driven end to end through the platform traits.
//!
//! The Linux tests in `ladder.rs` drive a synthetic cgroup tree; these drive
//! `ramwarden_platform::fake`, so the same safety properties are checked on
//! every OS — including Windows, where there is no `/proc` to synthesise.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ramwarden_core::actuator::Actuator;
use ramwarden_core::config;
use ramwarden_core::detector::Detector;
use ramwarden_core::ladder::{Ladder, Rung, World};
use ramwarden_core::signals::Verdict;
use ramwarden_platform::fake::{self, FakeGroup, Shared};
use ramwarden_platform::{MemoryStatus, Owner, Platform, Pressure};

const MB: u64 = 1024 * 1024;

/// An idle Brave (two processes, one group), an idle Discord, a game, and
/// the desktop shell — the target machine's shape.
fn world() -> Shared {
    let mut w = fake::World::default();
    let mut add = |pid, name: &str, mb: u64, group: Option<&str>| {
        let mut p = fake::process(pid, name, mb * MB);
        p.group = group.map(String::from);
        w.processes.push(p);
    };
    add(10, "brave", 900, Some("brave#10"));
    add(11, "brave", 600, Some("brave#10"));
    add(20, "Discord", 500, Some("Discord#20"));
    add(30, "FortniteClient-Win64-Shipping", 3000, Some("FortniteClient-Win64-Shipping#30"));
    add(40, "explorer", 300, Some("explorer#40"));

    for (name, pids, cur) in [
        ("brave#10", vec![10, 11], 1500),
        ("Discord#20", vec![20], 500),
        ("FortniteClient-Win64-Shipping#30", vec![30], 3000),
        ("explorer#40", vec![40], 300),
    ] {
        w.groups.push(FakeGroup {
            name: name.into(),
            pids,
            current: cur * MB,
            reclaimable: cur * MB,
            cap: None,
        });
    }
    w.groups_ready = true;
    w.memory = MemoryStatus {
        total: 32_000 * MB,
        available: 8_000 * MB,
        ..Default::default()
    };
    Arc::new(Mutex::new(w))
}

fn warm_detector(p: &Platform, shared: &Shared) -> Detector {
    let mut det = Detector::new(p.processes());
    let desktop = shared.lock().unwrap().desktop.clone();
    det.sample(&desktop).unwrap();
    det.sample(&desktop).unwrap();
    det
}

fn pressure(some: f64, full: f64) -> Pressure {
    Pressure {
        some_avg10: some,
        full_avg10: full,
        estimated: true,
        ..Default::default()
    }
}

fn step(l: &mut Ladder, p: &Platform, det: &Detector, some: f64, full: f64, wl: &[String]) -> ramwarden_core::ladder::Report {
    let mut w = World {
        det,
        groups: p.ready_groups(),
        psi: pressure(some, full),
        available_bytes: 8_000 * MB,
        watchlist: wl,
        goal: String::new(),
        tabs: None,
        judge: None,
    };
    l.step(&mut w)
}

#[test]
fn the_detector_differences_cpu_and_calls_quiet_apps_idle() {
    let shared = world();
    let p = fake::platform(shared.clone());
    let det = warm_detector(&p, &shared);
    assert!(det.is_warm());
    assert_eq!(det.get(10).unwrap().verdict, Verdict::Idle);
    assert_eq!(det.get(30).unwrap().verdict, Verdict::Protected, "a game is structural");
    assert_eq!(det.get(40).unwrap().verdict, Verdict::Protected, "the shell is structural");

    // Busy between samples: 2 CPU-seconds in one tick.
    let mut det = Detector::new(p.processes());
    det.sample(&Default::default()).unwrap();
    shared.lock().unwrap().processes.iter_mut().find(|x| x.pid == 20).unwrap().cpu_seconds += 2.0;
    det.sample(&Default::default()).unwrap();
    assert_eq!(det.get(20).unwrap().verdict, Verdict::InUse);
}

#[test]
fn system_owned_processes_are_protected_whatever_their_name() {
    let shared = world();
    {
        let mut w = shared.lock().unwrap();
        let mut svc = fake::process(50, "some-vendor-updater", 400 * MB);
        svc.owner = Owner::System;
        w.processes.push(svc);
    }
    let p = fake::platform(shared.clone());
    let det = warm_detector(&p, &shared);
    assert_eq!(det.get(50).unwrap().verdict, Verdict::Protected);
}

#[test]
fn reclaim_targets_idle_groups_and_never_a_protected_one() {
    let shared = world();
    let p = fake::platform(shared.clone());
    let det = warm_detector(&p, &shared);
    let mut l = Ladder::new(config::Ladder::default(), Actuator::for_platform(&p));

    let report = step(&mut l, &p, &det, 3.0, 0.0, &[]);
    assert_eq!(report.rung, Some(Rung::Reclaim));

    let w = shared.lock().unwrap();
    assert_eq!(fake::count(&w, "reclaim brave#10"), 1, "{:?}", w.log);
    assert_eq!(fake::count(&w, "reclaim Discord#20"), 1, "{:?}", w.log);
    assert_eq!(fake::count(&w, "reclaim Fortnite"), 0, "a game must never be reclaimed from");
    assert_eq!(fake::count(&w, "reclaim explorer"), 0, "the shell must never be reclaimed from");
    assert!(report.total_freed > 0);
}

#[test]
fn the_game_is_never_a_target_at_any_rung_even_when_watchlisted() {
    let shared = world();
    let p = fake::platform(shared.clone());
    let det = warm_detector(&p, &shared);
    let cfg = config::Ladder {
        kill_grace_seconds: 0,
        ..Default::default()
    };
    let mut l = Ladder::new(cfg, Actuator::for_platform(&p));
    let wl = vec!["FortniteClient-Win64-Shipping".to_string(), "Discord".to_string()];

    for (some, full) in [(2.0, 0.0), (6.0, 0.0), (11.0, 0.0), (16.0, 0.0), (1.0, 30.0)] {
        step(&mut l, &p, &det, some, full, &wl);
    }
    let w = shared.lock().unwrap();
    for entry in &w.log {
        assert!(!entry.contains(" 30") && !entry.contains("Fortnite"), "the game was touched: {entry}");
    }
    assert!(!w.exited.contains(&30) && !w.suspended.contains(&30));
}

#[test]
fn suspend_then_release_wakes_exactly_what_was_frozen() {
    let shared = world();
    let p = fake::platform(shared.clone());
    let det = warm_detector(&p, &shared);
    let mut l = Ladder::new(config::Ladder::default(), Actuator::for_platform(&p));
    let wl = vec!["Discord".to_string()];

    let report = step(&mut l, &p, &det, 16.0, 0.0, &wl);
    assert_eq!(report.rung, Some(Rung::Suspend));
    assert_eq!(shared.lock().unwrap().suspended, vec![20]);

    let report = step(&mut l, &p, &det, 0.0, 0.0, &wl);
    assert_eq!(report.rung, Some(Rung::Release));
    let w = shared.lock().unwrap();
    assert!(w.suspended.is_empty(), "release must resume what the ladder froze");
    assert!(w.groups.iter().all(|g| g.cap.is_none()), "and lift every cap");
}

#[test]
fn a_soft_cap_is_set_at_pageout_and_lifted_on_release() {
    let shared = world();
    let p = fake::platform(shared.clone());
    let det = warm_detector(&p, &shared);
    let mut l = Ladder::new(config::Ladder::default(), Actuator::for_platform(&p));

    step(&mut l, &p, &det, 6.0, 0.0, &[]);
    assert!(l.actuator_has_caps());
    assert!(shared.lock().unwrap().groups.iter().any(|g| g.cap.is_some()));

    step(&mut l, &p, &det, 0.0, 0.0, &[]);
    assert!(!l.actuator_has_caps());
    assert!(shared.lock().unwrap().groups.iter().all(|g| g.cap.is_none()));
}

#[test]
fn without_group_reclaim_the_rung_refuses_and_says_why() {
    let shared = world();
    shared.lock().unwrap().groups_ready = false;
    let p = fake::platform(shared.clone());
    let det = warm_detector(&p, &shared);
    let mut l = Ladder::new(config::Ladder::default(), Actuator::for_platform(&p));
    let report = step(&mut l, &p, &det, 3.0, 0.0, &[]);
    assert!(report.steps[0].2.notes[0].contains("group reclaim unavailable"));
}

#[test]
fn estimated_pressure_is_logged_as_an_estimate() {
    let shared = world();
    let p = fake::platform(shared.clone());
    let det = warm_detector(&p, &shared);
    let mut l = Ladder::new(config::Ladder::default(), Actuator::for_platform(&p))
        .with_history(ramwarden_core::history::History::in_memory().unwrap());
    step(&mut l, &p, &det, 3.0, 0.0, &[]);
    let rows = l.history().unwrap().recent_actions(10).unwrap();
    assert!(rows.iter().all(|r| r.trigger == "pressure-estimate"), "{rows:?}");
}

#[test]
fn a_rung_the_platform_cannot_run_is_logged_once_not_every_tick() {
    let shared = world();
    shared.lock().unwrap().groups_ready = false;
    let p = fake::platform(shared.clone());
    let det = warm_detector(&p, &shared);
    let mut l = Ladder::new(config::Ladder::default(), Actuator::for_platform(&p))
        .with_history(ramwarden_core::history::History::in_memory().unwrap());
    for _ in 0..3 {
        let report = step(&mut l, &p, &det, 3.0, 0.0, &[]);
        assert!(report.steps.iter().any(|(a, _, _)| *a == "reclaim"), "the report still says why");
    }
    let rows = l.history().unwrap().recent_actions(100).unwrap();
    let reclaims = rows.iter().filter(|r| r.action == "reclaim").count();
    assert_eq!(reclaims, 1, "{rows:?}");
}

// ── The 2026-12-06 page-out loop ────────────────────────────────────────────
//
// The ladder paged out and reclaimed Brave, ChatGPT, Kiro and VS Code every
// 1–4 seconds for hours, because commit charge (which trimming cannot lower)
// held the Windows estimate at the page-out rung. These drive it by the clock.

fn estimate(some: f64, trimmable: f64) -> Pressure {
    Pressure {
        some_avg10: some,
        trimmable_avg10: Some(trimmable),
        estimated: true,
        ..Default::default()
    }
}

fn step_at(l: &mut Ladder, p: &Platform, det: &Detector, psi: Pressure, now: Instant) -> ramwarden_core::ladder::Report {
    let mut w = World {
        det,
        groups: p.ready_groups(),
        psi,
        available_bytes: 8_000 * MB,
        watchlist: &[],
        goal: String::new(),
        tabs: None,
        judge: None,
    };
    l.step_at(&mut w, now)
}

fn trims(w: &fake::World) -> usize {
    fake::count(w, "reclaim ") + fake::count(w, "pageout ")
}

#[test]
fn commit_only_pressure_trims_nothing_however_long_it_lasts() {
    let shared = world();
    let p = fake::platform(shared.clone());
    let det = warm_detector(&p, &shared);
    let mut l = Ladder::new(config::Ladder::default(), Actuator::for_platform(&p));
    let t0 = Instant::now();
    for s in 0..600 {
        step_at(&mut l, &p, &det, estimate(5.6, 0.0), t0 + Duration::from_secs(s));
    }
    let w = shared.lock().unwrap();
    assert_eq!(trims(&w), 0, "{:?}", w.log);
}

/// The trimming rungs back off when acting does not bring pressure down.
///
/// One tick a second for ten simulated minutes, at pressure trimming cannot
/// move. Allowed: the first ten seconds (one avg10 time constant — the least
/// time in which an effect could show), then one retry after each of 30 s,
/// 60 s, 120 s and 240 s. That is 11 + 4 = 15 ticks that may trim, against 600
/// before the fix.
#[test]
fn trimming_that_does_not_lower_pressure_backs_off() {
    let shared = world();
    let p = fake::platform(shared.clone());
    let det = warm_detector(&p, &shared);
    let mut l = Ladder::new(config::Ladder::default(), Actuator::for_platform(&p));
    let t0 = Instant::now();
    let mut trimming_ticks = 0;
    for s in 0..600 {
        let r = step_at(&mut l, &p, &det, estimate(6.0, 6.0), t0 + Duration::from_secs(s));
        let backed_off = r
            .steps
            .iter()
            .any(|(a, _, o)| matches!(*a, "reclaim" | "pageout") && o.notes.iter().any(|n| n.contains("backing off")));
        if !backed_off {
            trimming_ticks += 1;
        }
    }
    assert!(trimming_ticks <= 15, "trimmed on {trimming_ticks} of 600 ticks");
    assert!(trimming_ticks >= 2, "it must still retry: {trimming_ticks}");
}

/// Pressure falling tick by tick (so no back-off), the same group is still
/// not reclaimed again inside the cooldown — unless pressure gets worse.
#[test]
fn the_same_target_is_not_trimmed_twice_inside_the_cooldown() {
    let shared = world();
    let p = fake::platform(shared.clone());
    let det = warm_detector(&p, &shared);
    let mut l = Ladder::new(config::Ladder::default(), Actuator::for_platform(&p));
    let t0 = Instant::now();
    for s in 0..20u64 {
        let some = 4.9 - s as f64 * 0.1;
        step_at(&mut l, &p, &det, estimate(some, some), t0 + Duration::from_secs(s));
    }
    {
        let w = shared.lock().unwrap();
        assert_eq!(fake::count(&w, "reclaim brave#10"), 1, "{:?}", w.log);
    }

    // Worse: the page-out rung. That may reach it again.
    step_at(&mut l, &p, &det, estimate(6.0, 6.0), t0 + Duration::from_secs(20));
    assert_eq!(fake::count(&shared.lock().unwrap(), "reclaim brave#10"), 2);
    let pageouts = fake::count(&shared.lock().unwrap(), "pageout 10");
    step_at(&mut l, &p, &det, estimate(6.0, 6.0), t0 + Duration::from_secs(21));
    assert_eq!(fake::count(&shared.lock().unwrap(), "pageout 10"), pageouts, "page-out has a cooldown too");

    // And once the cooldown has passed.
    step_at(&mut l, &p, &det, estimate(3.0, 3.0), t0 + Duration::from_secs(20 + 301));
    assert_eq!(fake::count(&shared.lock().unwrap(), "reclaim brave#10"), 3);
}

/// What the user is looking at is never trimmed: not the focused process,
/// not its renderers and helpers, not the group that holds them.
#[test]
fn the_foreground_app_is_never_reclaimed_or_paged_out() {
    let shared = world();
    {
        let mut w = shared.lock().unwrap();
        w.processes.iter_mut().find(|x| x.pid == 11).unwrap().ppid = 10;
        w.desktop.focused_pid = Some(10);
    }
    let p = fake::platform(shared.clone());
    let det = warm_detector(&p, &shared);
    let mut l = Ladder::new(config::Ladder::default(), Actuator::for_platform(&p));
    let report = step_at(&mut l, &p, &det, estimate(6.0, 6.0), Instant::now());
    assert_eq!(report.rung, Some(Rung::PageOut));

    let w = shared.lock().unwrap();
    assert_eq!(fake::count(&w, "reclaim brave"), 0, "{:?}", w.log);
    assert_eq!(fake::count(&w, "pageout 10"), 0, "{:?}", w.log);
    assert_eq!(fake::count(&w, "pageout 11"), 0, "a renderer of the focused app: {:?}", w.log);
    assert!(!w.log.iter().any(|e| e.contains("brave")), "{:?}", w.log);
    assert_eq!(fake::count(&w, "reclaim Discord#20"), 1, "the rung itself still ran: {:?}", w.log);
}

/// A back-off pause must not outlast rising pressure: once trimming has paused
/// at the reclaim rung, climbing to page-out — or to tabs and above, where the
/// ladder would otherwise skip straight to closing tabs and freezing apps —
/// lifts it. Cheap rungs always run before costly ones.
#[test]
fn rising_pressure_lifts_the_back_off() {
    let shared = world();
    let p = fake::platform(shared.clone());
    let det = warm_detector(&p, &shared);
    let mut l = Ladder::new(config::Ladder::default(), Actuator::for_platform(&p));
    let t0 = Instant::now();
    // Flat at the reclaim rung for a window: the back-off arms.
    for s in 0..=10 {
        step_at(&mut l, &p, &det, estimate(3.0, 3.0), t0 + Duration::from_secs(s));
    }
    let paused = step_at(&mut l, &p, &det, estimate(3.0, 3.0), t0 + Duration::from_secs(11));
    assert!(
        paused.steps.iter().any(|(_, _, o)| o.notes.iter().any(|n| n.contains("backing off"))),
        "the back-off should be armed: {:?}",
        paused.steps
    );

    // Worse: the page-out rung. Page-out must run now, not after the pause.
    let before = trims(&shared.lock().unwrap());
    let r = step_at(&mut l, &p, &det, estimate(6.0, 6.0), t0 + Duration::from_secs(12));
    assert!(!r.steps.iter().any(|(_, _, o)| o.notes.iter().any(|n| n.contains("backing off"))), "{:?}", r.steps);
    assert!(trims(&shared.lock().unwrap()) > before, "{:?}", shared.lock().unwrap().log);
}

/// The same holds where `some` is real PSI (Linux): the guards are shared
/// policy, so rising to the tab rung lifts a pause armed lower down.
#[test]
fn rising_to_the_tab_rung_lifts_the_back_off_on_real_psi() {
    let shared = world();
    let p = fake::platform(shared.clone());
    let det = warm_detector(&p, &shared);
    let mut l = Ladder::new(config::Ladder::default(), Actuator::for_platform(&p));
    let t0 = Instant::now();
    let psi = |some: f64| Pressure { some_avg10: some, ..Default::default() };
    for s in 0..=10 {
        step_at(&mut l, &p, &det, psi(6.0), t0 + Duration::from_secs(s));
    }
    let r = step_at(&mut l, &p, &det, psi(12.0), t0 + Duration::from_secs(11));
    assert!(!r.steps.iter().any(|(_, _, o)| o.notes.iter().any(|n| n.contains("backing off"))), "{:?}", r.steps);
    assert!(r.steps.iter().any(|(a, _, _)| *a == "soft_cap"), "page-out's soft cap runs before tabs: {:?}", r.steps);
}
