//! A question, review or sweep can outlive the tab ID it was given.
//! Resolve against the refreshed socket report and keep the original
//! selection for callers that own titles, decisions and reopen history.
use super::{AppState, CLOSE_TIMEOUT, DiscardResult};
use crate::browser::{self, Row, Target};
use crate::tabs::Tab;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::time::Instant;
use tokio::sync::oneshot;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CloseRefusal {
    Gone,
    Changed,
    Ambiguous,
    Active,
    Pinned,
    Audible,
    Loading,
    Protected,
    Recent,
    StatusNotAllowed,
    ExtensionTooOld,
    Disconnected,
    NoFreshReport,
    Unconfirmed,
}

#[derive(Serialize)]
pub struct RefusedClose {
    pub target: Target,
    pub reason: CloseRefusal,
}

impl DiscardResult {
    fn refuse_close(&mut self, target: &Target, reason: CloseRefusal) {
        tracing::info!(browser = %target.browser, tab_id = target.id, ?reason, "tabs: close refused");
        if reason == CloseRefusal::ExtensionTooOld {
            self.extension_update_required.push(target.clone());
        }
        self.refused.push(target.clone());
        self.close_refusals.push(RefusedClose {
            target: target.clone(),
            reason,
        });
    }
}

impl Target {
    /// 0.3.6 acknowledges a discard with the requested ID. The next report
    /// gives only the new IDs. Count every copy before applying safety guards.
    fn resolve_close<'a>(&self, tabs: &'a [Tab]) -> Result<&'a Tab, CloseRefusal> {
        if let Some(tab) = tabs.iter().find(|t| t.id == self.id) {
            return (tab.url == self.url)
                .then_some(tab)
                .ok_or(CloseRefusal::Changed);
        }
        let mut copies = tabs.iter().filter(|t| t.url == self.url);
        let tab = copies.next().ok_or(CloseRefusal::Gone)?;
        if copies.next().is_some() {
            return Err(CloseRefusal::Ambiguous);
        }
        Ok(tab)
    }
}

impl Row {
    fn check_close(&self, tab: &Tab, approved: bool, auto: &[Target]) -> Result<(), CloseRefusal> {
        use CloseRefusal::*;
        if !tab.safe_close_supported {
            return Err(ExtensionTooOld);
        }
        if tab.active == Some(true) {
            return Err(Active);
        }
        if tab.pinned == Some(true) {
            return Err(Pinned);
        }
        if tab.audible == Some(true) {
            return Err(Audible);
        }
        if tab.status.as_deref() == Some("loading") {
            return Err(Loading);
        }
        if !tab.settled() {
            return Err(StatusNotAllowed);
        }
        if !self.closeable || self.status == "protected" {
            return Err(Protected);
        }
        if self.status == "recent" {
            return Err(Recent);
        }
        if !matches!(
            self.status,
            "candidate" | "unloaded" | "retained" | "browser page"
        ) {
            return Err(StatusNotAllowed);
        }
        if !approved && (!self.auto_closeable || !auto.contains(&self.target)) {
            return Err(Protected);
        }
        Ok(())
    }
}

impl AppState {
    /// No polling or legacy fallback. Only a sent command can be unconfirmed.
    pub async fn close_safe(&self, requested: &[Target], approved: bool) -> DiscardResult {
        let requested_at = Instant::now();
        let connected = self.hub.lock().unwrap().reg.socket_count() > 0;
        if connected {
            self.request_all_tabs().await;
        }
        let cfg = self.tabs_config();
        let mut ranked_at = Instant::now();
        let mut rows = crate::tabreview::snapshot(self);
        let mut auto = browser::close_candidates(&rows, &cfg);
        let mut sent = HashSet::new();
        let mut result = DiscardResult::default();
        let mut seen = HashSet::new();
        for held in requested.iter().filter(|t| seen.insert(*t)) {
            // An earlier acknowledgement can take seconds. Re-rank if the
            // browser has reported again while we were waiting.
            if self
                .hub
                .lock()
                .unwrap()
                .reg
                .reported_since(&held.browser, ranked_at)
            {
                ranked_at = Instant::now();
                rows = crate::tabreview::snapshot(self);
                auto = browser::close_candidates(&rows, &cfg);
            }
            let request = uuid::Uuid::new_v4().to_string();
            let dispatch = || {
                use CloseRefusal::*;
                let mut hub = self.hub.lock().unwrap();
                if !hub.reg.is_socket(&held.browser) {
                    return Err(Disconnected);
                }
                if !hub.reg.reported_since(&held.browser, requested_at)
                    || !hub.reg.fresh(&held.browser)
                {
                    return Err(NoFreshReport);
                }
                let tab = held.resolve_close(hub.reg.tabs_for(&held.browser))?;
                let row = rows
                    .iter()
                    .find(|r| {
                        r.target.browser == held.browser
                            && r.target.id == tab.id
                            && r.target.url == tab.url
                    })
                    .ok_or(Changed)?;
                let target = &row.target;
                if target != held && hub.reg.surviving_copy(&held.browser, target.id) {
                    return Err(Gone);
                }
                if sent.contains(target) || (target != held && requested.contains(target)) {
                    return Err(Ambiguous);
                }
                row.check_close(tab, approved, &auto)?;
                if !approved && self.voice.holds(&self.cfg.voice, target, Instant::now()) {
                    return Err(Protected);
                }
                let message = serde_json::json!({
                    "action": "close_safe", "requestId": request, "tabs": [target], "approved": approved,
                    "minInactiveMinutes": if approved { 60 } else { browser::close_floor(row, &cfg) },
                    "expiresAt": ramwarden_core::history::unix_now()*1000+10000
                });
                let (tx, rx) = oneshot::channel();
                // The hub lock also guards delivery, so no acknowledgement
                // can race the waiter registration after a successful send.
                if !hub.send(&target.browser, &message) {
                    return Err(Disconnected);
                }
                hub.discard_waiters
                    .insert(request.clone(), (target.browser.clone(), tx));
                Ok((target.clone(), rx))
            };
            let (target, rx) = match dispatch() {
                Ok(pending) => pending,
                Err(reason) => {
                    result.refuse_close(held, reason);
                    continue;
                }
            };
            let id = target.id;
            sent.insert(target);
            self.note_tab(&held.url, "requested");
            let confirmed = matches!(tokio::time::timeout(CLOSE_TIMEOUT, rx).await, Ok(Ok(ids)) if ids.contains(&id));
            self.hub.lock().unwrap().discard_waiters.remove(&request);
            self.note_tab(&held.url, if confirmed { "confirmed" } else { "refused" });
            if confirmed {
                result.confirmed.push(held.clone());
            } else {
                result.refuse_close(held, CloseRefusal::Unconfirmed);
            }
        }
        result
    }
}
