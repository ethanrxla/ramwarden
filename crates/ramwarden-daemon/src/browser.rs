//! Browser-scoped, model-independent memory policy.
use crate::{closetune, tabpolicy, tabrank, tabs::Tab};
use serde::{Deserialize, Serialize};

pub const BATCH_LIMIT: usize = 5;

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq, Hash)]
pub struct Target {
    pub browser: String,
    pub id: i64,
    pub url: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct Row {
    #[serde(flatten)]
    pub target: Target,
    pub title: String,
    pub inactive_minutes: i64,
    /// Minutes of browsing in other tabs since this one was last used
    /// ([`closetune::ActivityClock`]); wall-clock idle without activation history.
    pub active_idle_minutes: i64,
    pub eligible: bool,
    /// The user may close it by hand (manual close, the review checklist).
    pub closeable: bool,
    /// The live extension can acknowledge identity-scoped closes.
    pub safe_close_supported: bool,
    /// The sweep may close it unattended: [`can_auto_close_at`]. Stricter than
    /// `closeable`; a legacy extension's tabs are closeable but never this.
    pub auto_closeable: bool,
    /// A signed-in console, account or form page ([`tabpolicy::is_work_page`]).
    pub work: bool,
    pub status: &'static str,
    pub reason: String,
    /// Release order: higher goes first. `est_mb / (p_return + ε)`, see `tabrank`.
    pub priority: i64,
    /// Estimated chance the user returns to this tab (0-1).
    pub p_return: f64,
    /// Estimated RAM the tab holds while loaded. A prior by site type, not a measurement.
    pub est_mb: u32,
    /// Recency-weighted visit count from the extension's activation log.
    pub frecency: f64,
    /// On the same site as a tab the user is using right now.
    pub related: bool,
    /// Site class (`feed`, `app`, `reference`, `page`), for the feature description.
    pub class: &'static str,
    /// An older copy of a page that is open more recently elsewhere.
    pub duplicate: bool,
    /// The closed-form return chance, before any model adjustment.
    pub p_rules: f64,
    /// The model's own answer for this tab's features, when it has one.
    pub p_model: Option<f64>,
}

impl Row {
    /// Return chance on this user's time scale, the figure the close rule
    /// compares with `close_below_return` (see [`tabrank::at_pace`]).
    pub fn close_chance(&self, cfg: &ramwarden_core::config::Tabs) -> f64 {
        tabrank::at_pace(self.p_return, cfg.close_idle_minutes())
    }
}

pub fn rank(browser: &str, tabs: &[Tab], threshold: i64) -> Vec<Row> {
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as f64)
        .unwrap_or(0.0);
    rank_at(browser, tabs, threshold, now_ms)
}

/// How much longer a work page's return chance lasts than an ordinary page's.
const WORK_FACTOR: f64 = 4.0;

/// Tabs this recently used count as "what the user is doing right now".
const ACTIVE_WINDOW_MINUTES: i64 = 15;

/// [`rank`] at an explicit time, so the frecency math is testable.
pub fn rank_at(browser: &str, tabs: &[Tab], threshold: i64, now_ms: f64) -> Vec<Row> {
    let threshold = threshold.max(5);
    let clock = closetune::ActivityClock::from_tabs(tabs);
    // Sites of the tabs in use right now: a tab on one of them is probably part
    // of the same task. One pass to build, O(1) per tab to look up.
    let active_sites: std::collections::HashSet<String> = tabs
        .iter()
        .filter(|t| t.active == Some(true) || t.inactive_minutes <= ACTIVE_WINDOW_MINUTES)
        .filter_map(|t| tabrank::site_key(&t.url))
        .collect();
    let canonical = |t: &Tab| t.url.clone();
    let mut copies: std::collections::HashMap<String, (usize, (i64, i64))> =
        std::collections::HashMap::new();
    for t in tabs {
        let entry = copies
            .entry(canonical(t))
            .or_insert((0, (t.inactive_minutes, t.id)));
        entry.0 += 1;
        entry.1 = entry.1.min((t.inactive_minutes, t.id));
    }
    let mut rows: Vec<_> = tabs
        .iter()
        .map(|t| {
            let (count, newest) = copies[&canonical(t)];
            let duplicate = count > 1 && newest != (t.inactive_minutes, t.id);
            let keeper = count > 1 && !duplicate;
            let required = if duplicate || tabpolicy::is_stale_domain(&t.url) {
                threshold
            } else {
                threshold.saturating_mul(2)
            };
            let work = tabpolicy::is_work_page(&t.url);
            let (status, reason) = if t.active == Some(true) {
                ("protected", "active tab")
            } else if t.pinned == Some(true) {
                ("protected", "pinned tab")
            } else if t.audible == Some(true) {
                ("protected", "playing audio")
            } else if t.incognito {
                ("protected", "private tab")
            } else if tabpolicy::is_disposable_browser_page(&t.url) {
                ("browser page", "browser settings page; holds no work")
            } else if work && t.inactive_minutes < tabpolicy::PROTECTION_RELEASE_MINUTES {
                ("protected", "signed-in console, account or form page")
            } else if tabpolicy::is_protected_for(&t.url, t.inactive_minutes) {
                ("protected", "editor, internal page or protected URL")
            } else if t.discard_supported != Some(true)
                || t.active.is_none()
                || t.pinned.is_none()
                || t.audible.is_none()
                || t.discarded.is_none()
                || t.auto_discardable.is_none()
                || t.status.is_none()
            {
                (
                    "update needed",
                    "manual close available; update extension for safe unloading",
                )
            } else if t.auto_discardable != Some(true) {
                ("protected", "browser opted out of discarding")
            } else if !t.settled() {
                ("protected", "page is loading")
            } else if t.work_in_progress || t.protected_until_ms > now_ms {
                ("protected", "recent work or explicit keep/reopen feedback")
            } else if t.unloaded() {
                ("unloaded", "already unloaded")
            } else if keeper {
                ("retained", "most recently used duplicate copy")
            } else if t.inactive_minutes < required {
                ("recent", "used recently; retain for reuse")
            } else if duplicate {
                (
                    "candidate",
                    "older duplicate; retain most recently used copy",
                )
            } else {
                ("candidate", "idle background tab; reloads when selected")
            };
            let eligible = status == "candidate";
            let class = tabrank::classify(&t.url);
            let mb = if t.unloaded() { 0 } else { tabrank::est_mb(class) };
            let frec = tabrank::frecency(&t.activations, now_ms) + f64::from(t.negative_feedback.min(4));
            let related = tabrank::site_key(&t.url).is_some_and(|k| active_sites.contains(&k));
            // A work page keeps its return chance four times longer, so it is the
            // last thing unloaded once its protection lifts, and it is closed
            // unattended only after that unload (see `close_candidates`).
            let mult = tabrank::half_life_multiplier(frec, related) * if work { WORK_FACTOR } else { 1.0 };
            let p_rules = tabrank::p_return(t.inactive_minutes, class, duplicate, mult);
            let features = crate::tabintel::Features {
                class: tabrank::class_name(class),
                idle_minutes: t.inactive_minutes,
                frecency: frec,
                related,
                duplicate,
                work,
            };
            // Advisory model tier: a cached answer adjusts the estimate or vetoes the
            // unload. Absent (disabled, not asked yet, breaker open) means no change.
            let adj = if eligible || status == "unloaded" { crate::tabintel::adjust(p_rules, &features) } else { crate::tabintel::Adjusted::none(p_rules) };
            let (status, reason, eligible) = if adj.veto {
                ("protected", "model says this tab may hold unsaved work", false)
            } else {
                (status, reason, eligible)
            };
            let p = adj.p;
            let reason = if eligible {
                format!("{reason} (return chance {:.0}%, ~{mb} MB)", p * 100.0)
            } else {
                reason.to_string()
            };
            Row {
                target: Target {
                    browser: browser.into(),
                    id: t.id,
                    url: t.url.clone(),
                },
                title: t.title.clone(),
                inactive_minutes: t.inactive_minutes.max(0),
                active_idle_minutes: clock.idle_minutes(t, now_ms),
                eligible,
                closeable: can_close(t),
                safe_close_supported: t.safe_close_supported,
                auto_closeable: can_auto_close_at(t, now_ms),
                work,
                status,
                reason,
                priority: if eligible { tabrank::score(mb, p).round() as i64 } else { 0 },
                p_return: p,
                est_mb: mb,
                frecency: frec,
                related,
                class: features.class,
                duplicate,
                p_rules,
                p_model: adj.p_model,
            }
        })
        .collect();
    rows.sort_by(|a, b| {
        b.priority
            .cmp(&a.priority)
            .then(a.target.id.cmp(&b.target.id))
    });
    rows
}

/// How long a tab must sit untouched before the warden may *suggest* closing it.
/// An hour matches the floor of the unattended sweep's `can_auto_close_at`.
pub const OFFER_CLOSE_MIN_IDLE_MINUTES: i64 = 60;

impl Row {
    /// May the warden put this tab in front of the user as "close this?"
    ///
    /// The review card and Analyze Now used `closeable`, which only says a person
    /// *may* close the tab by hand. That let them offer a Namecheap tab and an
    /// Agensi submit form (work pages whose 4-hour protection had lifted), and
    /// "recent"/"retained" tabs used minutes earlier. A batch the user approves
    /// skips the extension's idle and work-page guards, so the offer itself must
    /// already be safe: no work page, nothing used in the last hour, and only
    /// tabs the rules already consider idle.
    pub fn offerable_for_close(&self) -> bool {
        if !self.closeable || self.work { return false; }
        match self.status {
            "browser page" => true,
            "candidate" | "unloaded" => self.inactive_minutes >= OFFER_CLOSE_MIN_IDLE_MINUTES,
            _ => false,
        }
    }
}

pub fn snapshot(reg: &crate::tabs::Registry, threshold: i64) -> Vec<Row> {
    let mut rows = Vec::new();
    let now = tokio::time::Instant::now();
    for browser in reg.socket_ids().into_iter().chain(reg.poll_ids()) {
        let mut ranked = rank(&browser, reg.tabs_for(&browser), threshold);
        if !reg.fresh(&browser) {
            for row in &mut ranked {
                row.eligible = false;
                row.closeable = false;
                row.auto_closeable = false;
                row.status = "stale";
                row.reason = "waiting for a fresh browser report".into();
                row.priority = 0;
            }
        } else {
            // All callers take at most five. Skip a recent attempt before
            // that cut, without changing the independent close policy.
            for row in &mut ranked {
                if row.eligible && reg.discard_delayed(&browser, row.target.id, now) {
                    row.eligible = false;
                    row.priority = 0;
                    row.reason = "waiting to retry a previous unload attempt".into();
                }
            }
        }
        rows.extend(ranked);
    }
    rows.sort_by(|a, b| {
        b.priority
            .cmp(&a.priority)
            .then(a.target.browser.cmp(&b.target.browser))
            .then(a.target.id.cmp(&b.target.id))
    });
    rows
}

/// Recheck the current report; never apply a decision to a navigated/reused ID.
pub fn select(reg: &crate::tabs::Registry, threshold: i64, requested: &[Target]) -> Vec<Target> {
    snapshot(reg, threshold)
        .into_iter()
        .filter(|r| r.eligible && requested.contains(&r.target))
        .take(BATCH_LIMIT)
        .map(|r| r.target)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    fn tab(id: i64, age: i64) -> Tab {
        serde_json::from_value(
            serde_json::json!({"id":id,"url":"https://example.org/article","inactiveMinutes":age,
            "active":false,"pinned":false,"audible":false,"discarded":false,"autoDiscardable":true,
            "status":"complete","discardSupported":true,"activityVersion":1,
            "lastActiveMs": ramwarden_core::history::unix_now() as f64 * 1000.0 - age as f64 * 60000.0}),
        )
        .unwrap()
    }
    #[test]
    fn ordinary_pages_require_twice_the_threshold_and_are_ranked() {
        let mut recent = tab(1, 89);
        recent.url.push_str("/other");
        let rows = rank("b", &[recent, tab(2, 120)], 45);
        assert!(!rows.iter().find(|r| r.target.id == 1).unwrap().eligible);
        assert!(rows.iter().find(|r| r.target.id == 2).unwrap().eligible);
    }
    #[test]
    fn safety_flags_and_unknown_metadata_block_unloading() {
        for field in ["active", "pinned", "audible", "discarded", "incognito"] {
            let mut v = serde_json::to_value(tab(1, 999)).unwrap();
            v[field] = true.into();
            assert!(
                !rank("b", &[serde_json::from_value(v).unwrap()], 45)[0].eligible,
                "{field}"
            );
        }
        for field in [
            "active",
            "pinned",
            "audible",
            "discarded",
            "autoDiscardable",
            "status",
            "discardSupported",
        ] {
            let mut v = serde_json::to_value(tab(1, 999)).unwrap();
            v.as_object_mut().unwrap().remove(field);
            assert!(
                !rank("b", &[serde_json::from_value(v).unwrap()], 45)[0].eligible,
                "missing {field}"
            );
        }
        // A document in use stays protected; its protection lifts only once it
        // has been left alone (tabpolicy::PROTECTION_RELEASE_MINUTES).
        let mut t = tab(1, 100);
        t.url = "https://docs.google.com/document/d/a/edit".into();
        assert!(!rank("b", &[t], 45)[0].eligible);
    }
    #[test]
    fn duplicate_lru_retains_newest_copy_and_never_merges_query_strings() {
        let mut a = tab(1, 50);
        a.url.push_str("?q=1#one");
        let mut b = tab(2, 60);
        b.url.push_str("?q=1#one");
        let mut c = tab(3, 60);
        c.url.push_str("?q=2");
        let rows = rank("b", &[a, b, c], 45);
        assert_eq!(
            rows.iter()
                .filter(|r| r.eligible)
                .map(|r| r.target.id)
                .collect::<Vec<_>>(),
            vec![2]
        );
        assert!(rows[0].reason.contains("duplicate"));
    }
    #[test]
    fn a_duplicate_group_always_retains_one_copy_even_when_all_are_old() {
        let rows = rank("b", &[tab(1, 900), tab(2, 1000)], 45);
        assert_eq!(rows.iter().filter(|r| r.eligible).count(), 1);
        assert!(!rows.iter().find(|r| r.target.id == 1).unwrap().eligible);
    }
    #[test]
    fn zero_threshold_still_has_a_cooling_period() {
        assert!(!rank("b", &[tab(1, 0)], 0)[0].eligible);
    }
}

#[cfg(test)]
mod selection_tests {
    use super::*;
    use crate::tabs::{Registry, Transport};
    #[test]
    fn selections_are_bounded_browser_scoped_and_navigation_safe() {
        let mut reg = Registry::new();
        let tabs: Vec<Tab>=(1..=8).map(|id| serde_json::from_value(serde_json::json!({"id":id,
            "url":format!("https://example.org/{id}"),"inactiveMinutes":999,"active":false,"pinned":false,
            "audible":false,"discarded":false,"autoDiscardable":true,"status":"complete","discardSupported":true,"activityVersion":1,
            "lastActiveMs": ramwarden_core::history::unix_now() as f64 * 1000.0 - 999.0 * 60000.0})).unwrap()).collect();
        reg.report("a", Transport::Socket, tabs.clone());
        reg.report("b", Transport::Socket, tabs);
        let targets: Vec<_> = snapshot(&reg, 45)
            .into_iter()
            .filter(|r| r.target.browser == "a")
            .map(|r| r.target)
            .collect();
        let selected = select(&reg, 45, &targets);
        assert_eq!(selected.len(), BATCH_LIMIT);
        assert!(selected.iter().all(|t| t.browser == "a"));
        let mut changed = targets[0].clone();
        changed.url.push_str("/navigated");
        assert!(select(&reg, 45, &[changed]).is_empty());
        reg.mark_discarded("a", &[1]);
        assert!(select(&reg, 45, &targets[..1]).is_empty());
        assert_eq!(
            snapshot(&reg, 45)
                .iter()
                .filter(|r| r.status == "unloaded")
                .count(),
            1
        );
    }
    #[test]
    fn domain_matching_does_not_trust_query_strings_and_private_networks_are_protected() {
        assert!(!tabpolicy::is_stale_domain(
            "https://example.org/?next=youtube.com"
        ));
        assert!(!tabpolicy::is_stale_domain("https://notyoutube.com/"));
        for url in [
            "http://172.16.1.1/",
            "http://[::1]/",
            "http://[fd00::1]/",
            "file:///tmp/x",
            "https://example.org/oauth/start",
        ] {
            assert!(tabpolicy::is_protected(url), "{url}");
        }
    }
}

/// Every automatic-close path uses the same floor. Budgets and duplicates
/// may influence ordering, never authorize a closure by themselves.
///
/// # Why the 2026-11-02 closures happened
///
/// The old sweep had a tab budget: any tab outside the six most recently used,
/// idle an hour, was closed, *including* tabs ranked "recent", and Jev was never
/// asked about those. A signed-in Oracle Cloud console, an Agensi submit form and
/// a twice-reopened Namecheap tab were all "ordinary pages" to the rules (no
/// protection matched their hosts), so an hour in another tab was enough. A
/// `chrome://extensions` tab survived because every non-web page was protected
/// forever. Now: the budget and same-site rules are gone, work pages go last
/// and only once unloaded, browser settings pages go first, and every pick
/// must clear its own bar of browsing done elsewhere.
/// Jev's own return estimate at or above this keeps a tab past its bar.
const JEV_KEEP: f64 = 0.8;

/// The wall-clock idle the extension re-checks before an unattended close:
/// the lowest active-idle bar this tab could have cleared in
/// [`close_candidates`] (its stretched floor, or an older duplicate's own
/// delay), never under an hour. Active idle is at most wall-clock idle, so
/// every tab the sweep picks also clears this, and the sweep and the close
/// agree on every target.
pub fn close_floor(row: &Row, cfg: &ramwarden_core::config::Tabs) -> i64 {
    let need = row.needed_minutes(cfg);
    let need = match duplicate_idle(cfg) {
        Some(d) if row.duplicate && matches!(row.status, "candidate" | "unloaded") => need.min(d),
        _ => need,
    };
    // A tab picked for being untouched a day cleared that bar, not its own:
    // with a bar set longer than the untouched limit, sending the bar made
    // the extension refuse every such close.
    let need = match cfg.untouched_minutes() {
        Some(u) if matches!(row.status, "candidate" | "unloaded") && row.inactive_minutes >= u => need.min(u),
        _ => need,
    };
    need.max(60)
}

fn duplicate_idle(cfg: &ramwarden_core::config::Tabs) -> Option<i64> {
    (cfg.close_duplicates_after_hours > 0.0).then(|| (cfg.close_duplicates_after_hours.max(1.0) * 60.0) as i64)
}

pub fn close_candidates(rows: &[Row], cfg: &ramwarden_core::config::Tabs) -> Vec<Target> {
    // A budget is a keep floor, never permission to close. Preserve the newest
    // N tabs in each browser even when an old tab passes the normal safety floor.
    let mut by_browser: std::collections::HashMap<&str, Vec<&Row>> = std::collections::HashMap::new();
    for row in rows { by_browser.entry(&row.target.browser).or_default().push(row); }
    let mut kept = std::collections::HashSet::new();
    for tabs in by_browser.values_mut() {
        tabs.sort_by_key(|r| (r.inactive_minutes, r.target.id));
        kept.extend(tabs.iter().take(cfg.keep_tabs).map(|r| r.target.clone()));
    }
    // Three ways past the floor (owner, 2026-11-19: "24 hours is too long",
    // the point is a tab strip you can navigate):
    // - unlikely to return: idle past the floor and, on this user's own time
    //   scale (`Row::close_chance`), below the return ceiling;
    // - left: idle twice the floor, whatever the estimate. The return model
    //   saturates around 0.6-0.8 for hours-old tabs, so on its own it kept
    //   every tab the user had walked away from;
    // - an older copy of a page open more recently, after its own delay.
    // Unused means the user browsed elsewhere for the tab's bar (`closetune`)
    // without coming back to it; a night away does not count, so the last
    // session's working set survives it. The return estimate no longer gates
    // this: it stayed at 0.6 to 0.8 for tabs left for hours, and the bar's
    // stretch already carries visits, related sites and the kind of page.
    // Jev can still keep a tab it is confident the user will want.
    let ceiling = cfg.close_below_return.clamp(0.0, 0.95);
    let dup_idle = duplicate_idle(cfg);
    let untouched = cfg.untouched_minutes();
    // A work page (console, account, form) goes last and only once it is
    // unloaded: nothing is left in it to lose, and it has then also waited the
    // longest bar any tab can have (`Row::needed_minutes`). Owner, 2026-11-20:
    // "many of these I have not used since yesterday": 10 of 46 tabs were
    // unloaded consoles that no rule would ever close.
    let mut picked: Vec<_> = rows.iter().filter(|r| !kept.contains(&r.target) && r.auto_closeable
        && (!r.work || r.status == "unloaded")
        && {
            let idle = r.active_idle_minutes;
            let need = r.needed_minutes(cfg);
            let jev_keeps = r.p_model.is_some_and(|p| p >= JEV_KEEP);
            r.status == "browser page" && idle >= need
                || matches!(r.status, "candidate" | "unloaded")
                    && ((idle >= need && (!jev_keeps || r.close_chance(cfg) < ceiling))
                        || untouched.is_some_and(|u| r.inactive_minutes >= u)
                        || (r.duplicate && dup_idle.is_some_and(|d| idle >= d)))
        }).collect();
    picked.sort_by(|a,b| close_priority(a,b));
    picked.into_iter().take(cfg.max_close_per_sweep).map(|r| r.target.clone()).collect()
}

pub(crate) fn close_priority(a: &Row, b: &Row) -> std::cmp::Ordering {
    // Prefer disposable browser pages, ordinary pages before work pages, exact
    // copies, then the lowest return chance.
    (b.status == "browser page").cmp(&(a.status == "browser page"))
        .then(a.work.cmp(&b.work))
        .then(b.duplicate.cmp(&a.duplicate))
        .then(a.p_return.total_cmp(&b.p_return))
        .then(b.inactive_minutes.cmp(&a.inactive_minutes))
        .then(a.target.browser.cmp(&b.target.browser))
        .then(a.target.id.cmp(&b.target.id))
}

pub fn can_auto_close_at(tab: &Tab, now_ms: f64) -> bool {
    can_close(tab) && tab.activity_version >= 1
        && tab.active == Some(false) && tab.pinned == Some(false)
        && tab.audible == Some(false) && tab.settled()
        && tab.auto_discardable == Some(true) && !tab.work_in_progress
        && tab.protected_until_ms <= now_ms
        && tab.last_active_ms.is_finite() && tab.last_active_ms > 0.0
        && tab.last_active_ms <= now_ms
        && now_ms - tab.last_active_ms >= 3_600_000.0
        && tab.inactive_minutes >= 60
        && (tabpolicy::is_disposable_browser_page(&tab.url) || !tabpolicy::is_protected(&tab.url)
            // An unloaded page holds no state, so a soft protection (a console,
            // an account page) lifts for it after the usual four hours. Hard
            // ones (dev servers, editors) never do.
            || (tab.unloaded() && !tabpolicy::is_protected_for(&tab.url, tab.inactive_minutes)))
}

pub fn can_close(tab: &Tab) -> bool {
    (tabpolicy::is_disposable_browser_page(&tab.url) || !tabpolicy::is_protected_for(&tab.url, tab.inactive_minutes))
        && !tab.incognito
        && tab.active != Some(true)
        && tab.pinned != Some(true)
        && tab.audible != Some(true)
        && tab.status.as_deref() != Some("loading")
}

#[cfg(test)]
mod manual_close_tests {
    use super::*;

    fn idle(id: i64, url: &str, minutes: i64, discarded: bool) -> Tab {
        serde_json::from_value(serde_json::json!({"id":id,"url":url,"inactiveMinutes":minutes,
            "active":false,"pinned":false,"audible":false,"discarded":discarded,"autoDiscardable":true,
            // Chrome reports a discarded tab as "unloaded", never "complete".
            "status":if discarded {"unloaded"} else {"complete"},"discardSupported":true,"activityVersion":1,
            "lastActiveMs": ramwarden_core::history::unix_now() as f64 * 1000.0 - minutes as f64 * 60000.0})).unwrap()
    }

    #[test]
    fn the_sweep_closes_long_idle_tabs_and_keeps_recent_or_pinned_ones() {
        let cfg = ramwarden_core::config::Tabs { keep_tabs: 0, ..Default::default() };
        let mut pinned = idle(4, "https://example.org/pinned", 10_000, false);
        pinned.pinned = Some(true);
        let tabs = vec![
            idle(1, "https://example.org/old", 10_000, false),
            idle(2, "https://example.org/unloaded-long-ago", 10_000, true),
            idle(3, "https://example.org/two-hours", 120, false),
            pinned,
            idle(5, "https://accounts.google.com/x", 10_000, false), // a login page left for a week
            idle(6, "https://accounts.google.com/y", 30, false),     // one in use stays
        ];
        let rows = rank("b", &tabs, 30);
        let mut ids: Vec<i64> = close_candidates(&rows, &cfg).iter().map(|t| t.id).collect();
        ids.sort();
        // Without activation history idle is wall clock: two hours clears the
        // one-hour bar. The login page left a week is a work page: never.
        assert_eq!(ids, vec![1, 2, 3]);
    }

    #[test]
    fn older_tabs_on_the_same_site_close_but_the_freshest_and_other_accounts_stay() {
        let cfg = ramwarden_core::config::Tabs::default();
        let tabs = vec![
            idle(1, "https://www.google.com/search?q=a", 300, false),
            idle(2, "https://www.google.com/search?q=b", 600, true),
            idle(3, "https://google.com/search?q=c", 90, false),
            idle(4, "https://mail.google.com/mail/u/0/#inbox", 300, false),
            idle(5, "https://mail.google.com/mail/u/1/#inbox", 300, false),
            idle(6, "https://example.org/one", 300, false),
        ];
        let rows = rank("b", &tabs, 30);
        let mut ids: Vec<i64> = close_candidates(&rows, &cfg).iter().map(|t| t.id).collect();
        ids.sort();
        assert!(ids.is_empty(), "same-site pages do not bypass the inactivity floor");
    }

    #[test]
    fn the_budget_keeps_the_most_recent_tabs_and_closes_the_rest_once_left_alone() {
        let cfg = ramwarden_core::config::Tabs { keep_tabs: 2, ..Default::default() };
        let mut pinned = idle(7, "https://example.org/pinned", 900, false);
        pinned.pinned = Some(true);
        let tabs = vec![
            idle(1, "https://a.example/one", 2, false),
            idle(2, "https://b.example/two", 20, false),
            idle(3, "https://c.example/three", 50, false),     // outside the budget, but not left alone long enough
            idle(4, "https://d.example/four", 300, false),
            idle(10, "https://mail.google.com/mail/u/0/", 300, false), // mail waits twice as long: 2 h
            idle(5, "https://console.tailscale.com/admin", 400, false), // a loaded console: it may hold a form
            idle(6, "https://console.tailscale.com/x", 100, false),     // still protected: used 100 min ago
            idle(11, "https://console.tailscale.com/acls", 400, true),  // unloaded and past the longest bar (4 h)
            idle(12, "https://console.tailscale.com/dns", 200, true),   // unloaded, but under 4 h
            pinned,
            idle(8, "http://10.0.0.1/", 900, false),            // the router: never
            idle(9, "https://vscode.dev/", 900, false),         // local-state editor: never
        ];
        let rows = rank("b", &tabs, 30);
        let mut ids: Vec<i64> = close_candidates(&rows, &cfg).iter().map(|t| t.id).collect();
        ids.sort();
        // 4 and the mail tab are unused on their own merits, and so is the
        // console that is already unloaded (11). The budget adds nothing: 3 is
        // too fresh, 5, 6 and 12 are work pages still loaded or left under
        // four hours, 7 is pinned, 8 and 9 are protected.
        assert_eq!(ids, vec![4, 10, 11], "tab budgets cannot override eligibility");
    }

    /// Active idle: two and a half hours closes a tab passed over during busy
    /// browsing, keeps one left while the computer slept (the last session's
    /// working set), and keeps a tab the user keeps returning to. A whole day
    /// untouched closes even the one left overnight.
    #[test]
    fn a_tab_passed_over_in_a_busy_session_closes_but_one_left_overnight_does_not() {
        let cfg = ramwarden_core::config::Tabs { keep_tabs: 0, close_duplicates_after_hours: 0.0, ..Default::default() };
        let now = ramwarden_core::history::unix_now() as f64 * 1000.0;
        let min = 60_000.0;
        let session = |left: f64, busy: bool, visits: usize| {
            let mut old = idle(1, "https://old.example/", left as i64, false);
            // Earlier visits to the old tab, an hour apart before it was left.
            old.activations = (1..=visits).map(|i| now - (left + 60.0 * i as f64) * min).chain([now - left * min]).collect();
            let mut work = idle(2, "https://work.example/", 2, false);
            work.activations = if busy {
                (0..=((left - 5.0) / 5.0) as usize).map(|i| now - (left - 5.0 - 5.0 * i as f64) * min).collect()
            } else {
                vec![now - (left - 1.0) * min]
            };
            let rows = rank_at("b", &[old, work], 30, now);
            let ids: Vec<i64> = close_candidates(&rows, &cfg).iter().map(|t| t.id).collect();
            ids
        };
        assert_eq!(session(150.0, true, 0), vec![1], "two and a half hours of browsing elsewhere");
        assert!(session(420.0, false, 0).is_empty(), "seven hours away from the computer");
        assert!(session(150.0, true, 4).is_empty(), "a tab visited often waits longer (3 h)");
        assert_eq!(session(1_500.0, false, 0), vec![1], "a day untouched closes whatever the clock says");
    }

    #[test]
    fn a_zero_budget_turns_the_budget_off() {
        let cfg = ramwarden_core::config::Tabs { keep_tabs: 0, close_duplicates_after_hours: 0.0, ..Default::default() };
        let tabs: Vec<Tab> = (1..=9).map(|i| idle(i, &format!("https://site{i}.example/"), 200, false)).collect();
        assert_eq!(close_candidates(&rank("b", &tabs, 30), &cfg).len(), 9, "no keep floor: every unused tab goes");
        let cfg = ramwarden_core::config::Tabs { keep_tabs: 6, ..cfg };
        assert_eq!(close_candidates(&rank("b", &tabs, 30), &cfg).len(), 3, "the six most recent stay");
    }

    #[test]
    fn every_pick_clears_the_floor_the_extension_is_sent() {
        // An eight-hour bar and a four-hour duplicate delay: a five-hour-old
        // copy is picked, so the close must carry its four hours, not eight,
        // or the extension refuses it and the sweep wastes the slot.
        let cfg = ramwarden_core::config::Tabs { keep_tabs: 0, unused_after_minutes: 480.0, close_duplicates_after_hours: 4.0, ..Default::default() };
        let tabs = vec![idle(1, "https://example.org/a", 300, false), idle(2, "https://example.org/a", 30, false)];
        let rows = rank("b", &tabs, 30);
        let picked = close_candidates(&rows, &cfg);
        assert_eq!(picked.iter().map(|t| t.id).collect::<Vec<_>>(), vec![1]);
        for t in &picked {
            let row = rows.iter().find(|r| &r.target == t).unwrap();
            assert_eq!(close_floor(row, &cfg), 240);
            assert!(row.inactive_minutes >= close_floor(row, &cfg));
        }
        let fresh = rows.iter().find(|r| r.target.id == 2).unwrap();
        assert_eq!(close_floor(fresh, &cfg), 480, "the copy kept is not a duplicate");
    }

    #[test]
    fn duplicate_closing_can_be_turned_off() {
        let cfg = ramwarden_core::config::Tabs { close_duplicates_after_hours: 0.0, ..Default::default() };
        let tabs = vec![idle(1, "https://example.org/a", 300, false), idle(2, "https://example.org/b", 90, false)];
        assert!(close_candidates(&rank("b", &tabs, 30), &cfg).is_empty());
    }

    #[test]
    fn the_unused_bar_follows_the_setting_and_never_drops_below_an_hour_of_wall_clock() {
        // Tabs left five hours or ninety minutes close on the default
        // settings; they used to wait a whole day.
        let unlikely = |tabs: &[Tab]| {
            let mut rows = rank("b", tabs, 30);
            for r in &mut rows { r.p_return = 0.1; }
            rows
        };
        let cfg = ramwarden_core::config::Tabs { keep_tabs: 0, ..Default::default() };
        let tabs = vec![idle(1, "https://example.org/left", 300, false), idle(2, "https://example.org/ninety", 90, false),
            idle(5, "https://example.org/half-hour", 30, false)];
        let mut ids: Vec<i64> = close_candidates(&unlikely(&tabs), &cfg).iter().map(|t| t.id).collect();
        ids.sort();
        assert_eq!(ids, vec![1, 2]);

        // The bar never goes under 30 minutes, and the extension's own guard
        // never closes a tab used within the hour.
        let eager = ramwarden_core::config::Tabs { keep_tabs: 0, unused_after_minutes: 10.0, ..Default::default() };
        assert_eq!(eager.unused_minutes(), 30.0);
        let tabs = vec![idle(3, "https://example.org/forty-minutes", 40, false), idle(4, "https://example.org/two-hours", 120, false)];
        let ids: Vec<i64> = close_candidates(&unlikely(&tabs), &eager).iter().map(|t| t.id).collect();
        assert_eq!(ids, vec![4]);
    }

    /// 2026-11-19: tabs left 6-12 hours scored 0.6-0.8 to return and few
    /// closed. Past its bar a tab goes whatever the rules' estimate; only Jev,
    /// when it is confident, keeps one, and not past a day untouched.
    #[test]
    fn a_tab_past_its_bar_closes_whatever_the_estimate_unless_jev_is_sure() {
        let cfg = ramwarden_core::config::Tabs { keep_tabs: 0, close_below_return: 0.0, ..Default::default() };
        let mut rows = rank("b", &[
            idle(1, "https://example.org/left-ten-hours", 600, true),
            idle(2, "https://example.org/left-five-hours", 300, true),
            idle(3, "https://ap.www.namecheap.com/domains/list/", 900, false),
            idle(4, "https://example.org/left-two-days", 2_880, true),
        ], 30);
        for r in &mut rows { r.p_return = 0.7; }
        let mut ids: Vec<i64> = close_candidates(&rows, &cfg).iter().map(|t| t.id).collect();
        ids.sort();
        assert_eq!(ids, vec![1, 2, 4], "the loaded work page stays: {ids:?}");
        for r in &mut rows { if r.target.id != 1 { r.p_model = Some(0.9); } }
        let mut ids: Vec<i64> = close_candidates(&rows, &cfg).iter().map(|t| t.id).collect();
        ids.sort();
        assert_eq!(ids, vec![1, 4], "Jev keeps the 5 h tab, not the one untouched two days: {ids:?}");
    }

    /// 2026-11-20: 10 of 46 tabs were consoles the warden had unloaded hours
    /// earlier and that no rule would ever close. An unloaded page has nothing
    /// in it to lose, so it goes once it clears the longest bar; ordinary
    /// pages go first, and a dev server or an editor never goes.
    #[test]
    fn an_unloaded_work_page_closes_last_and_a_loaded_one_never() {
        let cfg = ramwarden_core::config::Tabs { keep_tabs: 0, close_duplicates_after_hours: 0.0, ..Default::default() };
        let rows = rank("b", &[
            idle(1, "https://cloud.oracle.com/db/adb", 1_300, true),
            idle(2, "https://cloud.oracle.com/compute", 1_300, false),
            idle(3, "https://example.org/article", 300, false),
            idle(4, "https://cloud.digitalocean.com/droplets", 200, true),
            idle(5, "http://localhost:3000/", 1_900, true),
            idle(6, "https://vscode.dev/", 1_900, true),
        ], 30);
        let ids: Vec<i64> = close_candidates(&rows, &cfg).iter().map(|t| t.id).collect();
        assert_eq!(ids, vec![3, 1], "the article first, then the unloaded console: {ids:?}");
        let console = rows.iter().find(|r| r.target.id == 1).unwrap();
        assert_eq!(console.needed_minutes(&cfg), 240, "a work page waits the longest bar");
        assert_eq!(close_floor(console, &cfg), 240, "which is also when the extension lets it go");
    }

    #[test]
    fn a_tab_picked_as_untouched_is_sent_the_untouched_floor() {
        // An eight-hour bar and a four-hour untouched limit: the five-hour tab
        // is picked as untouched, so the extension must be told four hours.
        let cfg = ramwarden_core::config::Tabs { keep_tabs: 0, unused_after_minutes: 480.0, close_untouched_after_hours: 4.0,
            close_duplicates_after_hours: 0.0, ..Default::default() };
        let rows = rank("b", &[idle(1, "https://example.org/a", 300, false), idle(2, "https://example.org/b", 200, false)], 30);
        let picked = close_candidates(&rows, &cfg);
        assert_eq!(picked.iter().map(|t| t.id).collect::<Vec<_>>(), vec![1]);
        let row = rows.iter().find(|r| r.target.id == 1).unwrap();
        assert_eq!(close_floor(row, &cfg), 240);
        assert!(row.inactive_minutes >= close_floor(row, &cfg));
    }

    #[test]
    fn restored_unloaded_tabs_have_no_page_memory_but_keep_their_close_guards() {
        // 0.3.6 buildTabReport for a restored page Brave never loaded.
        let console: Tab = serde_json::from_value(serde_json::json!({
            "id": 1, "url": "https://cloud.oracle.com/db/adb", "title": "Console",
            "lastActiveMs": 1700000000000.25, "inactiveMinutes": 300,
            "incognito": false, "active": false, "pinned": false, "audible": false,
            "discarded": false, "autoDiscardable": true, "status": "unloaded",
            "discardSupported": true, "safeCloseSupported": true, "activations": [],
            "departures": [], "activityVersion": 1, "workInProgress": false,
            "protectedUntilMs": 0, "negativeFeedback": 0
        })).unwrap();
        let mut article = console.clone();
        article.id = 2;
        article.url = "https://example.org/article".into();
        let rows = rank_at("b", &[console, article], 30, 1700018000000.25);
        let cfg = ramwarden_core::config::Tabs { keep_tabs: 0, ..Default::default() };
        for r in &rows {
            assert_eq!((r.status, r.eligible, r.est_mb), ("unloaded", false, 0));
            assert!(r.closeable && r.auto_closeable);
            assert_eq!(r.offerable_for_close(), !r.work);
        }
        assert_eq!(close_floor(&rows[0], &cfg), 240);
        assert_eq!(close_candidates(&rows, &cfg), vec![rows[1].target.clone(), rows[0].target.clone()]);
        assert_eq!(rank("b", &[idle(3, "https://example.org", 300, true)], 30)[0].est_mb, 0);
    }

    #[test]
    fn an_unloaded_tab_can_still_be_closed_and_a_loading_one_cannot() {
        let cfg = ramwarden_core::config::Tabs { keep_tabs: 0, ..Default::default() };
        let unloaded = idle(1, "https://example.org/unloaded-days-ago", 3_000, true);
        assert_eq!(unloaded.status.as_deref(), Some("unloaded"));
        let mut loading = idle(2, "https://example.org/stuck-loading", 3_000, false);
        loading.status = Some("loading".into());
        let rows = rank("b", &[unloaded, loading], 30);
        let ids: Vec<i64> = close_candidates(&rows, &cfg).iter().map(|t| t.id).collect();
        assert_eq!(ids, vec![1]);
        assert_eq!(rows.iter().find(|r| r.target.id == 2).unwrap().reason, "page is loading");
    }

    #[test]
    fn the_sweep_respects_its_per_sweep_cap() {
        let cfg = ramwarden_core::config::Tabs { keep_tabs: 0, max_close_per_sweep: 2, ..Default::default() };
        let tabs: Vec<Tab> = (1..=6).map(|i| idle(i, &format!("https://example.org/{i}"), 10_000, false)).collect();
        assert_eq!(close_candidates(&rank("b", &tabs, 30), &cfg).len(), 2);
    }

    #[test]
    fn legacy_and_recent_tabs_can_be_selected_for_explicit_closing() {
        let mut tab: Tab = serde_json::from_value(
            serde_json::json!({"id":1,"url":"https://example.org/article","inactiveMinutes":0}),
        )
        .unwrap();
        assert!(can_close(&tab));
        tab.active = Some(true);
        assert!(!can_close(&tab));
        tab.active = None;
        tab.pinned = Some(true);
        assert!(!can_close(&tab));
        tab.pinned = None;
        tab.audible = Some(true);
        assert!(!can_close(&tab));
        tab.audible = None;
        tab.url = "https://docs.google.com/document/d/a/edit".into();
        assert!(!can_close(&tab));
    }

    fn tab_at(id: i64, url: &str, age: i64, activations: &[f64]) -> Tab {
        serde_json::from_value(serde_json::json!({"id":id,"url":url,"inactiveMinutes":age,
            "active":false,"pinned":false,"audible":false,"discarded":false,"autoDiscardable":true,
            "status":"complete","discardSupported":true,"activations":activations}))
        .unwrap()
    }

    const DAY_MS: f64 = 86_400_000.0;

    #[test]
    fn a_tab_you_visit_often_outranks_an_identical_one_you_do_not() {
        let now = 20.0 * DAY_MS;
        let daily: Vec<f64> = (0..6).map(|d| now - d as f64 * DAY_MS - 3_600_000.0).collect();
        // Same site type, same idleness; only the visit history differs.
        let rows = rank_at(
            "b",
            &[tab_at(1, "https://a.example.org/x", 600, &[]), tab_at(2, "https://b.example.org/y", 600, &daily)],
            45,
            now,
        );
        let release_order: Vec<i64> = rows.iter().filter(|r| r.eligible).map(|r| r.target.id).collect();
        assert_eq!(release_order, vec![1, 2], "the rarely-visited tab is released first");
        let freq = rows.iter().find(|r| r.target.id == 2).unwrap();
        assert!(freq.frecency > 3.0 && freq.p_return > rows.iter().find(|r| r.target.id == 1).unwrap().p_return);
    }

    #[test]
    fn a_tab_on_the_site_you_are_using_is_kept_longer() {
        let now = 20.0 * DAY_MS;
        let mut active = tab_at(9, "https://www.example.org/now", 0, &[]);
        active.active = Some(true);
        let rows = rank_at(
            "b",
            &[active, tab_at(1, "https://docs.example.org/guide", 600, &[]), tab_at(2, "https://other.net/z", 600, &[])],
            45,
            now,
        );
        let related = rows.iter().find(|r| r.target.id == 1).unwrap();
        let stranger = rows.iter().find(|r| r.target.id == 2).unwrap();
        assert!(related.related && !stranger.related);
        assert!(related.p_return > stranger.p_return);
        assert!(related.priority < stranger.priority, "the unrelated tab goes first");
    }
}

#[cfg(test)]
mod safety_regressions {
    use super::*;
    #[test]
    fn recently_reopened_missing_activity_and_dirty_work_are_never_auto_closed() {
        let now=2_000_000_000_000.0;
        let mut t=Tab {id:1,url:"https://example.org/some/article".into(),
            inactive_minutes:3000,last_active_ms:now-3000.0*60000.0,activity_version:1,
            active:Some(false),pinned:Some(false),audible:Some(false),auto_discardable:Some(true),
            status:Some("complete".into()),..Default::default()};
        assert!(can_auto_close_at(&t,now));
        t.protected_until_ms=now+86400000.0;assert!(!can_auto_close_at(&t,now));
        t.protected_until_ms=0.0;t.activity_version=0;assert!(!can_auto_close_at(&t,now));
        t.activity_version=1;t.work_in_progress=true;assert!(!can_auto_close_at(&t,now));
        t.work_in_progress=false;t.last_active_ms=now-60000.0;assert!(!can_auto_close_at(&t,now));
        t.last_active_ms=0.0;assert!(!can_auto_close_at(&t,now));
    }
    #[test]
    fn different_same_site_pages_are_not_duplicates() {
        let a=Tab{id:1,url:"https://namecheap.com/shoppingcart/".into(),..Default::default()};
        let b=Tab{id:2,url:"https://namecheap.com/domains/".into(),..Default::default()};
        assert!(rank_at("b",&[a,b],30,1.0).iter().all(|r|!r.duplicate));
    }

    fn idle(id: i64, url: &str, minutes: i64) -> Tab {
        serde_json::from_value(serde_json::json!({"id":id,"url":url,"inactiveMinutes":minutes,
            "active":false,"pinned":false,"audible":false,"discarded":false,"autoDiscardable":true,
            "status":"complete","discardSupported":true,"activityVersion":1,
            "lastActiveMs": ramwarden_core::history::unix_now() as f64 * 1000.0 - minutes as f64 * 60000.0})).unwrap()
    }

    /// The user's report: the sweep closed the tabs they were working in and kept
    /// `chrome://extensions`. The same strip, two days idle, must now close the
    /// browser page and the forgotten article first and never the work tabs.
    #[test]
    fn work_tabs_are_never_auto_closed_and_browser_pages_go_first() {
        let cfg = ramwarden_core::config::Tabs { keep_tabs: 0, ..Default::default() };
        let tabs = vec![
            idle(1, "https://cloud.oracle.com/db/adb/ocid1.autonomousdatabase?region=us-ashburn-1", 2880),
            idle(2, "https://agensi.io/creators/submit-a-skill", 2880),
            idle(3, "https://ap.www.namecheap.com/domains/list/", 2880),
            idle(4, "chrome://extensions/", 2880),
            idle(5, "https://example.org/some/article", 2880),
        ];
        let rows = rank("b", &tabs, 30);
        for id in [1, 2, 3] {
            let row = rows.iter().find(|r| r.target.id == id).unwrap();
            assert!(row.work, "tab {id} is a work page");
        }
        let ids: Vec<i64> = close_candidates(&rows, &cfg).iter().map(|t| t.id).collect();
        assert_eq!(ids.first(), Some(&4), "the browser page goes first: {ids:?}");
        assert!(!ids.iter().any(|id| [1, 2, 3].contains(id)), "work tabs stay: {ids:?}");
    }

    /// The 2026-11-14 report: Namecheap and the Agensi submit form were still
    /// being closed. Past the 4-hour protection they ranked as plain candidates,
    /// and the review card offered them. Recently used tabs were offered too.
    #[test]
    fn work_pages_and_recent_tabs_are_never_offered_for_closing() {
        let rows = rank("b", &[
            idle(1, "https://agensi.io/creators/submit-a-skill", 600),
            idle(2, "https://ap.www.namecheap.com/domains/list/", 600),
            idle(3, "https://example.org/read-me", 20),
            idle(4, "https://example.org/old-article", 600),
            idle(5, "chrome://settings/", 1),
        ], 30);
        let offered: Vec<i64> = rows.iter().filter(|r| r.offerable_for_close()).map(|r| r.target.id).collect();
        assert_eq!(offered.len(), 2, "{offered:?}");
        assert!(offered.contains(&4) && offered.contains(&5), "{offered:?}");
    }

    #[test]
    fn a_work_page_is_protected_from_unloading_while_recent_and_ranks_last_after() {
        let rows = rank("b", &[idle(1, "https://cloud.oracle.com/db", 90)], 30);
        assert_eq!(rows[0].status, "protected");
        let late = rank("b", &[
            idle(1, "https://cloud.oracle.com/db", 600),
            idle(2, "https://example.org/some/article", 600),
        ], 30);
        let work = late.iter().find(|r| r.target.id == 1).unwrap();
        let plain = late.iter().find(|r| r.target.id == 2).unwrap();
        assert!(work.p_return > plain.p_return, "work keeps its return chance longer");
        assert!(work.priority < plain.priority, "the plain page unloads first");
    }

    #[test]
    fn a_legacy_extension_tab_is_closeable_by_hand_but_never_unattended() {
        let t: Tab = serde_json::from_value(serde_json::json!({"id":7,"url":"https://example.org/article","inactiveMinutes":5000})).unwrap();
        let rows = rank("b", &[t], 30);
        assert!(rows[0].closeable);
        assert!(!rows[0].auto_closeable);
    }
}
