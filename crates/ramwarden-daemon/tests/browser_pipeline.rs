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
    let cfg = Config::default();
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
    serde_json::from_value(
        json!({"id":id,"url":format!("https://example.org/{id}"),"title":"article",
        "inactiveMinutes":999,"active":false,"pinned":false,"audible":false,"discarded":false,
        "autoDiscardable":true,"status":"complete","discardSupported":true}),
    )
    .unwrap()
}
async fn call(st: AppState, path: &str, method: &str, body: Value) -> Value {
    let response = ramwarden_daemon::routes::router(st)
        .oneshot(
            Request::builder()
                .method(method)
                .uri(path)
                .header("Content-Type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    serde_json::from_slice(&to_bytes(response.into_body(), 1_000_000).await.unwrap()).unwrap()
}
#[tokio::test]
async fn analysis_and_unload_flow_confirm_only_matching_browser_request_and_ids() {
    let st = state();
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    st.hub.lock().unwrap().attach("browser-a", tx);
    let other = st.clone();
    let browser = tokio::spawn(async move {
        while let Some(raw) = rx.recv().await {
            let msg: Value = serde_json::from_str(&raw).unwrap();
            let mut hub = other.hub.lock().unwrap();
            match msg["action"].as_str().unwrap() {
                "get_tabs" => hub.deliver_tabs("browser-a", vec![tab(1), tab(2)]),
                "discard" => {
                    let request = msg["requestId"].as_str().unwrap();
                    hub.deliver_discard("wrong-browser", request, vec![2]);
                    hub.deliver_discard("browser-a", request, vec![1, 9999]);
                }
                _ => panic!("unexpected browser command"),
            }
        }
    });
    let analysis = call(st.clone(), "/browser/analyze", "POST", json!({})).await;
    assert_eq!(analysis["tabs"].as_array().unwrap().len(), 2);
    assert_eq!(analysis["candidates"], 2);
    let targets = vec![
        Target {
            browser: "browser-a".into(),
            id: 1,
            url: tab(1).url,
        },
        Target {
            browser: "browser-a".into(),
            id: 2,
            url: tab(2).url,
        },
    ];
    let result = call(
        st.clone(),
        "/browser/discard",
        "POST",
        json!({"targets":targets}),
    )
    .await;
    assert_eq!(result["confirmed"].as_array().unwrap().len(), 1);
    assert_eq!(result["confirmed"][0]["id"], 1);
    assert_eq!(result["refused"][0]["id"], 2);
    let repeat = st.discard_tabs(&targets).await;
    assert!(repeat.confirmed.is_empty());
    assert_eq!(repeat.refused.len(), 2);
    browser.abort();
}
#[tokio::test]
async fn refused_unloads_yield_the_batch_until_an_hour_or_a_changed_report() {
    tokio::time::pause();
    let st = state();
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let mut tabs: Vec<_> = (1..=10).map(tab).collect();
    {
        let mut hub = st.hub.lock().unwrap();
        hub.attach("b", tx);
        hub.deliver_tabs("b", tabs.clone());
    }
    let batch = || {
        let hub = st.hub.lock().unwrap();
        ramwarden_daemon::browser::snapshot(&hub.reg, 30).into_iter()
            .filter(|r| r.eligible).take(5).map(|r| r.target).collect::<Vec<_>>()
    };
    let first = batch();
    let refuse = async {
        let msg: Value = serde_json::from_str(&rx.recv().await.unwrap()).unwrap();
        assert_eq!(msg["tabIds"], json!([1,2,3,4,5]));
        st.hub.lock().unwrap().deliver_discard("b", msg["requestId"].as_str().unwrap(), vec![]);
    };
    let (result, ()) = tokio::join!(st.discard_tabs(&first), refuse);
    assert_eq!(result.refused, first);
    let ids = || batch().iter().map(|t| t.id).collect::<Vec<_>>();
    // Synthetic time. Ticking idle minutes and a new title do not clear a refusal.
    tokio::time::advance(std::time::Duration::from_secs(3599)).await;
    for t in &mut tabs {
        t.inactive_minutes += 60;
        t.title.push('!');
    }
    st.hub.lock().unwrap().deliver_tabs("b", tabs.clone());
    assert_eq!(ids(), [6,7,8,9,10]);
    tabs[0].last_active_ms = 1234.5;
    tabs[1].url.push_str("#new");
    tabs[2].status = Some("loading".into());
    tabs[3].discarded = Some(true);
    st.hub.lock().unwrap().deliver_tabs("b", tabs.clone());
    assert_eq!(ids(), [1,2,6,7,8]);
    // A transient change clears the refusal even once the original value returns.
    tabs[2].status = Some("complete".into());
    tabs[3].discarded = Some(false);
    st.hub.lock().unwrap().deliver_tabs("b", tabs);
    assert_eq!(ids(), [1,2,3,4,6]);
    tokio::time::advance(std::time::Duration::from_secs(1)).await;
    assert_eq!(ids(), [1,2,3,4,5]);
}

#[tokio::test]
async fn an_old_reply_does_not_extend_a_new_attempt_after_navigation() {
    tokio::time::pause();
    let st = state();
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let mut page = tab(1);
    {
        let mut hub = st.hub.lock().unwrap();
        hub.attach("b", tx);
        hub.deliver_tabs("b", vec![page.clone()]);
    }
    let attempt = |url| {
        let state = st.clone();
        tokio::spawn(async move {
            state.discard_tabs(&[Target { browser: "b".into(), id: 1, url }]).await
        })
    };
    let first = attempt(page.url.clone());
    let msg: Value = serde_json::from_str(&rx.recv().await.unwrap()).unwrap();
    page.url.push_str("/elsewhere");
    st.hub.lock().unwrap().deliver_tabs("b", vec![page.clone()]);
    let next = attempt(page.url);
    let _next_command = rx.recv().await.unwrap();
    st.hub.lock().unwrap().deliver_discard("b", msg["requestId"].as_str().unwrap(), vec![]);
    first.await.unwrap();
    // The newer attempt timed out without a reply. Only its 90 s delay applies.
    tokio::time::advance(std::time::Duration::from_secs(91)).await;
    next.await.unwrap();
    let hub = st.hub.lock().unwrap();
    assert!(ramwarden_daemon::browser::snapshot(&hub.reg, 30)[0].eligible);
}

#[tokio::test]
async fn polling_delivery_is_queued_not_claimed_as_savings() {
    let st = state();
    st.hub
        .lock()
        .unwrap()
        .reg
        .report("ff", Transport::Poll, vec![tab(1)]);
    let targets = vec![Target {
        browser: "ff".into(),
        id: 1,
        url: tab(1).url,
    }];
    let result = st.discard_tabs(&targets).await;
    assert!(result.confirmed.is_empty());
    assert_eq!(result.queued, targets);
    let commands = st.hub.lock().unwrap().reg.take_queued("ff");
    assert_eq!(commands[0].action, "discard");
    assert_eq!(commands[0].tabs, targets);
    assert!(st.discard_tabs(&targets).await.queued.is_empty());
}
#[tokio::test]
async fn legacy_extension_is_visible_but_cannot_be_unloaded() {
    let st = state();
    st.hub.lock().unwrap().reg.report(
        "old",
        Transport::Poll,
        vec![
            serde_json::from_value(
                json!({"id":1,"url":"https://example.org","inactiveMinutes":999}),
            )
            .unwrap(),
        ],
    );
    let result = call(st, "/browser/tabs", "GET", json!({})).await;
    assert_eq!(result["candidates"], 0);
    assert_eq!(result["tabs"][0]["status"], "update needed");
}

#[tokio::test(start_paused = true)]
async fn a_silent_browser_times_out_without_claiming_reclamation() {
    let st = state();
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    st.hub.lock().unwrap().attach("silent", tx);
    st.hub.lock().unwrap().deliver_tabs("silent", vec![tab(1)]);
    let target = Target {
        browser: "silent".into(),
        id: 1,
        url: tab(1).url,
    };
    let result = st.discard_tabs(std::slice::from_ref(&target)).await;
    assert!(result.confirmed.is_empty());
    assert_eq!(result.refused, vec![target]);
}

#[tokio::test]
async fn manual_close_works_with_legacy_extension_and_refuses_navigation_or_ambiguous_ids() {
    let st = state();
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    st.hub.lock().unwrap().attach("legacy", tx);
    let other = st.clone();
    let worker = tokio::spawn(async move {
        while let Some(raw) = rx.recv().await {
            let msg: Value = serde_json::from_str(&raw).unwrap();
            let mut hub = other.hub.lock().unwrap();
            match msg["action"].as_str().unwrap() {
                "get_tabs" => hub.deliver_tabs(
                    "legacy",
                    vec![
                        serde_json::from_value(
                            json!({"id":7,"url":"https://example.org/article","inactiveMinutes":0}),
                        )
                        .unwrap(),
                    ],
                ),
                "close" => {
                    assert_eq!(msg["tabIds"], json!([7]));
                    hub.deliver_close("legacy", vec![7]);
                }
                _ => panic!("unexpected command"),
            }
        }
    });
    let analysis = call(st.clone(), "/browser/analyze", "POST", json!({})).await;
    assert_eq!(analysis["tabs"][0]["closeable"], true);
    assert_eq!(analysis["tabs"][0]["eligible"], false);
    let target = Target {
        browser: "legacy".into(),
        id: 7,
        url: "https://example.org/article".into(),
    };
    let mut wrong = target.clone();
    wrong.url.push_str("/changed");
    assert_eq!(st.close_selected_tabs(&[wrong]).await.refused.len(), 1);
    st.hub.lock().unwrap().reg.report(
        "collision",
        Transport::Poll,
        vec![Tab {
            id: 7,
            url: target.url.clone(),
            ..Default::default()
        }],
    );
    assert_eq!(
        st.close_selected_tabs(std::slice::from_ref(&target))
            .await
            .refused
            .len(),
        1
    );
    st.hub
        .lock()
        .unwrap()
        .reg
        .report("collision", Transport::Poll, vec![]);
    let result = call(
        st.clone(),
        "/browser/close",
        "POST",
        json!({"targets":[target]}),
    )
    .await;
    assert_eq!(result["confirmed"].as_array().unwrap().len(), 1);
    assert_eq!(result["confirmed"][0]["browser"], "legacy");
    assert!(st.hub.lock().unwrap().reg.tabs_for("legacy").is_empty());
    worker.abort();
}

/// Any web page can make the browser POST to the daemon; the guard must refuse
/// it before the handler runs, while extensions and local tools still work.
#[tokio::test]
async fn a_web_page_cannot_kill_anything_but_an_extension_can_talk() {
    let send = |origin: Option<&'static str>| async move {
        let mut req = Request::builder()
            .method("POST")
            .uri("/kill/brave?force=true")
            .header("Host", "127.0.0.1:7823");
        if let Some(o) = origin {
            req = req.header("Origin", o);
        }
        ramwarden_daemon::routes::router(state())
            .oneshot(req.body(Body::empty()).unwrap())
            .await
            .unwrap()
            .status()
    };
    assert_eq!(send(Some("https://evil.example")).await, 403);
    assert_eq!(send(Some("null")).await, 403);
    assert_ne!(send(Some("chrome-extension://abc")).await, 403);
    assert_ne!(send(None).await, 403);
}

#[tokio::test]
async fn a_hold_pauses_freezing_until_it_expires_or_is_released() {
    let st = state();
    assert!(!st.on_hold());
    let r = call(st.clone(), "/hold/120", "POST", json!({})).await;
    assert_eq!(r["hold_seconds"], 120);
    assert!(st.on_hold());
    // Capped at ten minutes, so a forgotten hold cannot disable the ladder for long.
    assert_eq!(call(st.clone(), "/hold/99999", "POST", json!({})).await["hold_seconds"], 600);
    call(st.clone(), "/hold", "DELETE", json!({})).await;
    assert!(!st.on_hold());
    st.set_hold(1);
    assert!(st.on_hold());
    std::thread::sleep(std::time::Duration::from_millis(1100));
    assert!(!st.on_hold(), "expires on its own");
}

/// The monitor closes tabs while it holds the ladder lock, and `/state` (which
/// the tray and window poll) waits for that lock on a runtime worker. With every
/// worker blocked, tokio's timers stop, so the close's own timeouts never fire.
/// Before 2026-10-20 that held the lock for good and the window sat at "Waiting
/// for the daemon". The close now runs in the background, so the monitor
/// returns at once and never waits on the runtime under the lock.
#[test]
fn a_tab_close_under_the_ladder_lock_survives_every_worker_blocking_on_it() {
    use ramwarden_core::ladder::TabCloser;
    use std::time::{Duration, Instant};

    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let mut st = state();
    // Past the startup window, so the wait for a browser is the short one.
    st.started = Instant::now() - Duration::from_secs(120);

    let ladder = Arc::clone(&st.ladder);
    let held = ladder.lock().unwrap();
    for _ in 0..2 {
        let st = st.clone();
        rt.spawn(async move { call(st, "/state", "GET", Value::Null).await });
    }
    std::thread::sleep(Duration::from_millis(300));

    let started = Instant::now();
    let outcome = ramwarden_daemon::monitor::Tabs::new(st.clone(), rt.handle().clone()).close_stale("");
    assert!(started.elapsed() < Duration::from_secs(1), "took {:?}", started.elapsed());
    assert!(outcome.did_nothing(), "the unload only reports once it has run: {:?}", outcome.notes);

    drop(held);
    rt.shutdown_timeout(Duration::from_secs(5));
}

#[tokio::test]
async fn tab_budget_settings_apply_live_persist_and_keep_existing_origin_guard() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    std::fs::write(&path, "# preserved\n[tabs]\nkeep_tabs = 6 # my budget\n").unwrap();
    let mut st = state();
    Arc::make_mut(&mut st.cfg).source = Some(path.clone());
    let app = ramwarden_daemon::routes::router(st.clone());
    let response = app.clone().oneshot(Request::builder().method("POST").uri("/settings/tabs")
        .header("content-type", "application/json").body(Body::from(r#"{"keep_tabs":3}"#)).unwrap()).await.unwrap();
    assert!(response.status().is_success());
    assert_eq!(st.tabs_config().keep_tabs, 3);
    assert_eq!(call(st.clone(), "/settings/tabs", "GET", Value::Null).await["keep_tabs"], 3);
    assert!(std::fs::read_to_string(&path).unwrap().contains("keep_tabs = 3 # my budget"));
    for body in [r#"{"keep_tabs":0}"#, r#"{"keep_tabs":101}"#, r#"{"keep_tabs":3,"other":true}"#] {
        let response = app.clone().oneshot(Request::builder().method("POST").uri("/settings/tabs")
            .header("content-type", "application/json").body(Body::from(body)).unwrap()).await.unwrap();
        assert!(response.status().is_client_error());
        assert_eq!(st.tabs_config().keep_tabs, 3);
    }
    let response = app.oneshot(Request::builder().method("POST").uri("/settings/tabs")
        .header("content-type", "application/json").header("origin", "https://untrusted.example")
        .body(Body::from(r#"{"keep_tabs":1}"#)).unwrap()).await.unwrap();
    assert_eq!(response.status(), axum::http::StatusCode::FORBIDDEN);
    assert_eq!(st.tabs_config().keep_tabs, 3);
}
