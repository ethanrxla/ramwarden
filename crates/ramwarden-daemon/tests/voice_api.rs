use axum::{
    body::{Body, to_bytes},
    http::Request,
};
use ramwarden_core::{
    actuator::Actuator, config::Config, detector::Detector, history::History, ladder::Ladder,
};
use ramwarden_daemon::{
    browser::Target,
    hub::{AppState, Hub},
    tabs::{Tab, Transport},
};
use ramwarden_platform::fake;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex, RwLock};
use tower::ServiceExt;

fn state() -> AppState {
    let mut cfg = Config::default();
    cfg.voice.ask_about_focus = false;
    let platform = Arc::new(fake::platform(Default::default()));
    AppState {
        cfg: Arc::new(cfg.clone()),
        det: Arc::new(RwLock::new(Detector::new(platform.processes()))),
        ladder: Arc::new(Mutex::new(Ladder::new(
            cfg.ladder.clone(),
            Actuator::for_platform(&platform),
        ))),
        platform,
        hub: Arc::new(Mutex::new(Hub::new())),
        history: Arc::new(Mutex::new(
            History::open(std::path::Path::new(":memory:")).unwrap(),
        )),
        ai: Arc::new(ramwarden_daemon::ai::provider(&cfg)),
        models: Arc::new(Default::default()),
        predictor: Arc::new(ramwarden_daemon::predict::LivePredictor::new(
            std::env::temp_dir().join("ramwarden-test-no-predictor.safetensors"),
        )),
        started: std::time::Instant::now(),
        hold_until: Default::default(),
        desktop: Arc::new(ramwarden_daemon::desktop::DesktopCtl::disabled()),
        voice: Default::default(),
        storage: Default::default(),
    }
}
fn tab(id: i64) -> Tab {
    serde_json::from_value(json!({"id":id,"url":format!("https://example.org/{id}"),"title":"An old article",
        "inactiveMinutes":3000,"active":false,"pinned":false,"audible":false,"discarded":false,
        "autoDiscardable":true,"status":"complete","discardSupported":true,"safeCloseSupported":true}))
    .unwrap()
}

async fn send(st: AppState, path: &str, method: &str, body: Value) -> (u16, Value) {
    let response = ramwarden_daemon::routes::router(st)
        .oneshot(Request::builder().method(method).uri(path)
            .header("Content-Type", "application/json")
            .body(Body::from(body.to_string())).unwrap())
        .await
        .unwrap();
    let status = response.status().as_u16();
    (status, serde_json::from_slice(&to_bytes(response.into_body(), 1_000_000).await.unwrap()).unwrap_or(Value::Null))
}

/// A socket browser that reports one old tab and confirms closes when `confirm`.
fn browser(st: &AppState, confirm: bool) -> tokio::task::JoinHandle<Vec<Value>> {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    st.hub.lock().unwrap().attach("brave", tx);
    st.hub.lock().unwrap().reg.report("brave", Transport::Socket, vec![tab(1)]);
    let other = st.clone();
    tokio::spawn(async move {
        let mut seen = Vec::new();
        while let Some(raw) = rx.recv().await {
            let msg: Value = serde_json::from_str(&raw).unwrap();
            if msg["action"] == "get_tabs" {
                other.hub.lock().unwrap().deliver_tabs("brave", vec![tab(1)]);
            }
            if msg["action"] == "close_safe" && confirm {
                other.hub.lock().unwrap().deliver_discard("brave", msg["requestId"].as_str().unwrap(), vec![1]);
            }
            let stop = msg["action"] == "close_safe";
            seen.push(msg);
            if stop { break; }
        }
        seen
    })
}

#[tokio::test]
async fn the_warden_asks_about_a_tab_and_closes_it_when_told_to() {
    let st = state();
    let worker = browser(&st, true);
    let (status, b) = send(st.clone(), "/warden/bubble", "GET", Value::Null).await;
    assert_eq!(status, 200);
    let bubble = &b["bubble"];
    assert_eq!(bubble["kind"], "check_in", "{b}");
    assert_eq!(bubble["tab"]["id"], 1);
    assert!(bubble["text"].as_str().unwrap().contains("An old article"));
    assert_eq!(b["muted"], false);

    // Every client polls the same bubble.
    let (_, again) = send(st.clone(), "/warden/bubble", "GET", Value::Null).await;
    assert_eq!(again["bubble"]["id"], bubble["id"]);

    let (status, r) = send(st.clone(), "/warden/answer", "POST", json!({"id": bubble["id"], "choice": "close"})).await;
    assert_eq!(status, 200, "{r}");
    assert_eq!(r["closed"], true);
    assert!(worker.await.unwrap().iter().any(|m| m["action"] == "close_safe" && m["tabs"][0]["id"] == 1));
    // It goes in the reopen list like any other close.
    let (_, history) = send(st.clone(), "/history", "GET", Value::Null).await;
    assert_eq!(history["closed_tabs"][0]["url"], "https://example.org/1", "{history}");

    // Answering twice is refused, not repeated.
    let (status, _) = send(st.clone(), "/warden/answer", "POST", json!({"id": bubble["id"], "choice": "close"})).await;
    assert_eq!(status, 409);
}

#[tokio::test]
async fn a_check_in_closes_the_unique_replacement_and_records_the_original_choice() {
    let replacement = Tab { id: 42, status: Some("unloaded".into()), discarded: Some(true), ..tab(1) };
    let (response, sent) = answer_after_report(Some(vec![replacement]), true).await;
    assert_eq!(response["closed"], true, "{response}");
    assert_eq!(sent.unwrap()["tabs"][0]["id"], 42);
}

// The question sees tab 1. Only the answer asks the socket for a new report.
async fn answer_after_report(report: Option<Vec<Tab>>, confirm: bool) -> (Value, Option<Value>) {
    let st = state();
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    {
        let mut hub = st.hub.lock().unwrap();
        hub.attach("brave", tx);
        hub.deliver_tabs("brave", vec![tab(1)]);
    }
    let (_, b) = send(st.clone(), "/warden/bubble", "GET", Value::Null).await;
    assert_eq!(b["bubble"]["tab"]["browser"], "brave", "{b}");
    // A matching URL in another browser never participates in resolution.
    st.hub.lock().unwrap().reg.report("other", Transport::Poll, vec![tab(1)]);
    let other = st.clone();
    let worker = tokio::spawn(async move {
        let msg: Value = serde_json::from_str(&rx.recv().await.unwrap()).unwrap();
        assert_eq!(msg["action"], "get_tabs");
        if let Some(tabs) = report {
            other.hub.lock().unwrap().deliver_tabs("brave", tabs);
        }
        let raw = rx.recv().await?;
        let sent: Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(sent["action"], "close_safe");
        let ids = if confirm { vec![sent["tabs"][0]["id"].as_i64().unwrap()] } else { vec![] };
        other.hub.lock().unwrap().deliver_discard("brave", sent["requestId"].as_str().unwrap(), ids);
        Some(sent)
    });
    let (status, response) = send(st.clone(), "/warden/answer", "POST",
        json!({"id": b["bubble"]["id"], "choice": "close"})).await;
    assert_eq!(status, 200);
    st.hub.lock().unwrap().detach("brave");
    (response, worker.await.unwrap())
}

#[tokio::test]
async fn ambiguous_replacements_count_even_protected_copies() {
    let copies = vec![Tab { id: 2, active: Some(true), ..tab(1) }, Tab { id: 3, ..tab(1) }];
    let (response, sent) = answer_after_report(Some(copies), true).await;
    assert!(sent.is_none());
    assert!(response["reply"].as_str().unwrap().contains("more than one"), "{response}");
}

#[tokio::test(start_paused = true)]
async fn a_known_surviving_copy_is_never_the_replacement_even_on_a_repeated_choice() {
    for repeat in [true, false] {
        let st = state();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let original = tab(1);
        let survivor = Tab { id: 2, ..original.clone() };
        let target = Target { browser: "brave".into(), id: 1, url: original.url.clone() };
        {
            let mut hub = st.hub.lock().unwrap();
            hub.attach("brave", tx);
            hub.deliver_tabs("brave", vec![original.clone(), survivor.clone()]);
            if !repeat { hub.deliver_tabs("brave", vec![survivor.clone()]); }
        }
        let other = st.clone();
        let worker = tokio::spawn(async move {
            let mut ids = vec![];
            while let Some(raw) = rx.recv().await {
                let msg: Value = serde_json::from_str(&raw).unwrap();
                let mut hub = other.hub.lock().unwrap();
                if msg["action"] == "get_tabs" {
                    let mut tabs = vec![survivor.clone()];
                    if repeat { tabs.push(original.clone()); }
                    hub.deliver_tabs("brave", tabs);
                } else {
                    let id = msg["tabs"][0]["id"].as_i64().unwrap();
                    ids.push(id);
                    hub.deliver_discard("brave", msg["requestId"].as_str().unwrap(), vec![id]);
                    hub.deliver_tabs("brave", vec![survivor.clone()]);
                }
            }
            ids
        });
        let requested = if repeat { vec![target.clone(), target] } else { vec![target] };
        st.close_safe(&requested, true).await;
        st.hub.lock().unwrap().detach("brave");
        let expected = if repeat { vec![1] } else { vec![] };
        assert_eq!(worker.await.unwrap(), expected, "repeat={repeat}");
    }
}

#[tokio::test(start_paused = true)]
async fn preflight_refusals_explain_why_no_command_was_sent() {
    let cases = [
        (Some(vec![tab(2), Tab { id: 3, url: format!("{}#other", tab(1).url), ..tab(1) }]), "gone"),
        (Some(vec![Tab { url: tab(2).url, ..tab(1) }, Tab { id: 3, ..tab(1) }]), "changed"),
        (Some(vec![Tab { active: Some(true), ..tab(1) }]), "active"),
        (Some(vec![Tab { pinned: Some(true), ..tab(1) }]), "pinned"),
        (Some(vec![Tab { audible: Some(true), ..tab(1) }]), "audio"),
        (Some(vec![Tab { work_in_progress: true, ..tab(1) }]), "protected"),
        (Some(vec![Tab { status: Some("loading".into()), ..tab(1) }]), "loading"),
        (Some(vec![Tab { status: Some("pending".into()), ..tab(1) }]), "current state"),
        (Some(vec![Tab { inactive_minutes: 1, ..tab(1) }]), "recent"),
        (Some(vec![Tab { safe_close_supported: false, ..tab(1) }]), "extension"),
        (None, "fresh"),
    ];
    let mut errors = Vec::new();
    for (report, why) in cases {
        let (response, sent) = answer_after_report(report, true).await;
        assert!(sent.is_none(), "{why}");
        let reply = response["reply"].as_str().unwrap();
        if !reply.contains(why) || reply.contains("didn't confirm") {
            errors.push(format!("expected {why}, got {reply}"));
        }
    }
    assert!(errors.is_empty(), "{}", errors.join("\n"));
    let (response, sent) = answer_after_report(Some(vec![tab(1)]), false).await;
    assert!(sent.is_some());
    assert!(response["reply"].as_str().unwrap().contains("didn't confirm"));
}

#[tokio::test(start_paused = true)]
async fn a_disconnected_socket_cannot_be_reported_as_an_unconfirmed_close() {
    let st = state();
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    st.hub.lock().unwrap().attach("brave", tx);
    st.hub.lock().unwrap().deliver_tabs("brave", vec![tab(1)]);
    let (_, b) = send(st.clone(), "/warden/bubble", "GET", Value::Null).await;
    let other = st.clone();
    let worker = tokio::spawn(async move {
        rx.recv().await.unwrap();
        drop(rx);
        other.hub.lock().unwrap().deliver_tabs("brave", vec![tab(1)]);
    });
    let (_, response) = send(st, "/warden/answer", "POST",
        json!({"id": b["bubble"]["id"], "choice": "close"})).await;
    worker.await.unwrap();
    assert!(response["reply"].as_str().unwrap().contains("connected"), "{response}");
}

#[tokio::test]
async fn an_unconfirmed_close_is_not_reported_as_done() {
    let st = state();
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    st.hub.lock().unwrap().attach("brave", tx);
    st.hub.lock().unwrap().reg.report("brave", Transport::Socket, vec![tab(1)]);
    let (_, b) = send(st.clone(), "/warden/bubble", "GET", Value::Null).await;
    // The browser navigates the tab away before the user answers.
    let mut moved = tab(1);
    moved.url = "https://example.org/elsewhere".into();
    st.hub.lock().unwrap().reg.report("brave", Transport::Socket, vec![moved]);
    let (status, r) = send(st.clone(), "/warden/answer", "POST", json!({"id": b["bubble"]["id"], "choice": "close"})).await;
    assert_eq!(status, 200);
    assert_eq!(r["ok"], false);
    assert_eq!(r["closed"], false);
    assert!(r["reply"].as_str().unwrap().contains("couldn't"), "{r}");
}

#[tokio::test]
async fn keep_holds_the_tab_and_mute_silences_every_client() {
    let st = state();
    let _worker = browser(&st, true);
    let (_, b) = send(st.clone(), "/warden/bubble", "GET", Value::Null).await;
    let target = Target { browser: "brave".into(), id: 1, url: "https://example.org/1".into() };
    let (_, r) = send(st.clone(), "/warden/answer", "POST", json!({"id": b["bubble"]["id"], "choice": "keep"})).await;
    assert_eq!(r["ok"], true);
    assert!(st.voice.holds(&st.cfg.voice, &target, std::time::Instant::now()));
    // The reply is shown everywhere for a moment.
    let (_, reply) = send(st.clone(), "/warden/bubble", "GET", Value::Null).await;
    assert_eq!(reply["bubble"]["kind"], "reply");

    let (_, m) = send(st.clone(), "/warden/mute", "POST", json!({"muted": true, "hours": 1})).await;
    assert_eq!(m["muted"], true);
    assert!(m["muted_until"].as_u64().is_some());
    let (_, quiet) = send(st.clone(), "/warden/bubble", "GET", Value::Null).await;
    assert!(quiet["bubble"].is_null());
    assert_eq!(quiet["muted"], true);

    let (status, _) = send(st.clone(), "/warden/answer", "POST", json!({"id": "x", "choice": "maybe"})).await;
    assert_eq!(status, 422, "unknown choices are rejected");
}

#[tokio::test]
async fn a_focus_session_protects_matching_tabs_and_can_be_cleared() {
    let st = state();
    let worker = browser(&st, true);
    let (status, response) = send(st.clone(), "/warden/focus", "POST", json!({"goal":"old article"})).await;
    assert_eq!(status, 200);
    assert_eq!(response["proposal"]["tabs"].as_array().unwrap().len(), 1);
    assert_eq!(st.voice.focus.goal(ramwarden_daemon::voice::unix_now()), "", "suggestions alone must not change preferences");
    let tab = json!({"browser":"brave","id":1,"url":"https://example.org/1"});
    let (status, _) = send(st.clone(), "/warden/focus/feedback", "POST", json!({"token":response["proposal"]["token"],"selected":[{"browser":"brave","id":999,"url":"https://other.example"}]})).await;
    assert_eq!(status, 400, "unknown identities cannot be added to the checklist");
    let (status, _) = send(st.clone(), "/warden/focus/feedback", "POST", json!({"token":response["proposal"]["token"],"selected":[tab]})).await;
    assert_eq!(status, 200);
    let (status, _) = send(st.clone(), "/warden/focus/feedback", "POST", json!({"token":response["proposal"]["token"],"selected":[]})).await;
    assert_eq!(status, 409, "feedback is applied once");
    let rows = ramwarden_daemon::tabreview::snapshot(&st);
    assert!(!rows[0].auto_closeable && !rows[0].eligible);
    assert!(rows[0].reason.contains("focus"));
    let (_, current) = send(st.clone(), "/warden/focus", "GET", Value::Null).await;
    assert_eq!(current["goal"], "old article");
    let (status, _) = send(st.clone(), "/warden/focus", "POST", json!({"goal":"x".repeat(501)})).await;
    assert_eq!(status, 422);
    let (status, _) = send(st.clone(), "/warden/focus", "POST", json!({"goal":""})).await;
    assert_eq!(status, 200);
    assert_eq!(st.voice.focus.goal(ramwarden_daemon::voice::unix_now()), "");
    // Explicitly marking a tab relevant also persists positive tab feedback.
    assert_eq!(ramwarden_daemon::tabreview::snapshot(&st)[0].status,"protected");
    worker.abort();
}

#[tokio::test]
async fn speech_rejects_invalid_or_muted_requests_before_calling_a_provider() {
    let st = state();
    let (status, _) = send(st.clone(), "/warden/speech", "POST", json!({"warden":"unknown","text":"hello"})).await;
    assert_eq!(status, 422);
    let (status, _) = send(st.clone(), "/warden/speech", "POST", json!({"warden":"ram","text":"x".repeat(801)})).await;
    assert_eq!(status, 422);
    st.voice.set_mute(true,None,ramwarden_daemon::voice::unix_now());
    let (status, _) = send(st, "/warden/speech", "POST", json!({"warden":"ram","text":"hello"})).await;
    assert_eq!(status, 403);
}
