//! Configuration, reading the same `ramwarden.toml` v1 reads.
//!
//! # Compatibility is the point
//!
//! The Rust daemon has to drop into a running v1 install without the user
//! editing anything, so every key v1 understood is still understood, with the
//! same defaults and the same search order. New v2 keys — the ladder rungs, the
//! Ollama endpoint — all have defaults, so an untouched v1 config file produces
//! a working v2 daemon.
//!
//! Secrets live in a separate `secrets.toml` because `ramwarden.toml` is tracked
//! by git. v1 learned the hard way that a packaged install reads its config from
//! `/etc`, which no user can write a key into, so the per-user file is checked
//! too and wins when both exist.

use std::path::{Path, PathBuf};

use serde::Deserialize;

/// Thresholds inherited from v1. Still honoured, but the ladder now triggers on
/// stall time rather than percent-used — see [`Ladder`] for why.
#[derive(Clone, Debug, Deserialize)]
#[serde(default)]
pub struct Thresholds {
    /// Percent-used at which v1 began looking for things to reclaim.
    pub ram_percent: f64,
    /// Percent-used at which v1 escalated to the model.
    pub critical_percent: f64,
    /// A browser tab inactive this long is a candidate for closing.
    pub inactivity_minutes: u32,
    /// Minimum gap between automatic triggers.
    pub debounce_minutes: u32,
}

impl Default for Thresholds {
    fn default() -> Self {
        Thresholds {
            ram_percent: 75.0,
            critical_percent: 85.0,
            inactivity_minutes: 60,
            debounce_minutes: 15,
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(default)]
pub struct Server {
    pub port: u16,
    pub host: String,
}

impl Default for Server {
    fn default() -> Self {
        // v1's dataclass defaulted to 0.0.0.0 but its loader defaulted to
        // localhost. The loader is what actually ran, and binding every
        // interface by accident is not a default worth inheriting.
        Server {
            port: 7823,
            host: "127.0.0.1".to_string(),
        }
    }
}

/// Pressure at which each rung of the remediation ladder engages.
///
/// These are PSI `some avg10` percentages — the share of the last ten seconds in
/// which at least one task stalled waiting for memory. Percent-of-RAM is not
/// used because it cannot distinguish a full-but-healthy machine from a
/// stalling one: on the machine this was written for, 23 GiB of 30 GiB "used"
/// included 4 GB that zram had already compressed away.
#[derive(Clone, Debug, Deserialize)]
#[serde(default)]
pub struct Ladder {
    /// Rung 0 — ask the kernel to reclaim cold pages from idle scopes.
    /// Invisible to applications.
    pub reclaim_at: f64,
    /// Rung 1 — page out cold regions and soft-cap the worst offender.
    pub pageout_at: f64,
    /// Rung 2 — close stale browser tabs.
    pub tabs_at: f64,
    /// Rung 3 — SIGSTOP idle watchlisted applications.
    pub suspend_at: f64,
    /// Rung 4 — terminate, then kill. Measured against PSI `full avg10`, which
    /// only rises when nothing is getting useful work done.
    pub kill_at_full: f64,
    /// Rung 4 also engages when available memory falls below this, in MB,
    /// regardless of stall time — by the time thrashing registers it is late.
    pub kill_below_available_mb: u64,
    /// Seconds a kill notification stays cancellable.
    ///
    /// The kill proceeds by default when it expires, so the ladder stays
    /// autonomous; this is a chance to intervene, not a confirmation prompt.
    /// Set to 0 to kill immediately with no window.
    pub kill_grace_seconds: u64,
    /// Pressure below which everything reversible is undone: suspended apps
    /// resumed, soft caps lifted. Hysteresis — deliberately well under
    /// `reclaim_at`, so the ladder cannot oscillate.
    pub release_below: f64,
}

impl Default for Ladder {
    fn default() -> Self {
        Ladder {
            reclaim_at: 2.0,
            pageout_at: 5.0,
            tabs_at: 10.0,
            suspend_at: 15.0,
            kill_at_full: 25.0,
            kill_below_available_mb: 500,
            kill_grace_seconds: 10,
            release_below: 1.0,
        }
    }
}

impl Ladder {
    /// The rungs must be ordered, or escalation skips steps and the ladder
    /// reaches for a signal when reclaim would have done.
    pub fn validate(&self) -> Result<(), String> {
        let steps = [
            ("release_below", self.release_below),
            ("reclaim_at", self.reclaim_at),
            ("pageout_at", self.pageout_at),
            ("tabs_at", self.tabs_at),
            ("suspend_at", self.suspend_at),
        ];
        for pair in steps.windows(2) {
            let (an, a) = pair[0];
            let (bn, b) = pair[1];
            if a >= b {
                return Err(format!(
                    "ladder out of order: {an} ({a}) must be below {bn} ({b})"
                ));
            }
        }
        Ok(())
    }
}

/// Conversational cloud use is separate from automated cloud analysis.
#[derive(Clone, Debug, Deserialize)]
#[serde(default)]
pub struct Assistant {
    pub cloud_enabled: bool,
    pub cloud_model: Option<String>,
    /// Explicit per-user private hub connection; disabled by default.
    pub memory_hub_enabled: bool,
    pub workspace: Option<PathBuf>,
    pub threat_workspace: Option<PathBuf>,
    /// Let the warden answer hardware questions about the user's other
    /// devices by running one fixed, read-only command on a Tailscale peer
    /// over SSH, with the user's own keys. On by default (user decision,
    /// 2026-11-16): only tailnet peers this computer already trusts in
    /// `known_hosts` are asked, keys only, never a prompt. Set false to stop
    /// the daemon logging in to other machines; listing the tailnet's
    /// devices needs no SSH and works either way.
    pub devices_ssh: bool,
}

impl Default for Assistant {
    fn default() -> Self {
        Assistant {
            cloud_enabled: false,
            cloud_model: None,
            memory_hub_enabled: false,
            workspace: None,
            threat_workspace: None,
            devices_ssh: true,
        }
    }
}

/// The local model endpoint. Replaces v1's `[api]` Anthropic key.
#[derive(Clone, Debug, Deserialize)]
#[serde(default)]
pub struct Ollama {
    pub host: String,
    /// Decides which applications and tabs to reclaim.
    pub model: String,
    /// Ranks tab relevance against the user's stated goal.
    ///
    /// **`mxbai-embed-large`, not `nomic-embed-text`.** Both are pulled on this
    /// machine and the choice was settled by measurement on a six-document set
    /// with a security-research goal:
    ///
    /// ```text
    /// nomic-embed-text    spread 0.100   ranked a basketball score above a CVE entry
    /// mxbai-embed-large   spread 0.394   CVE, Metasploit, Burp on top; recipe last
    /// ```
    ///
    /// nomic is unusable for this: its scores barely separate, so the ordering is
    /// noise. See `ramwarden_ai::rerank::MIN_SPREAD`, which refuses to act on a
    /// ranking that flat.
    pub embed_model: String,
    pub timeout_seconds: u64,
    /// Skip the local model when the GPU is already full of the user's own work.
    pub respect_vram: bool,
}

impl Default for Ollama {
    fn default() -> Self {
        Ollama {
            host: "http://127.0.0.1:11434".to_string(),
            model: "nemotron-3-nano:4b".to_string(),
            embed_model: "mxbai-embed-large".to_string(),
            timeout_seconds: 120,
            respect_vram: true,
        }
    }
}

/// The behaviour log, kept so the hand-tuned idle heuristic can eventually be
/// replaced by something learned from this machine.
///
/// # The defaults are a measured disk budget, not a guess
///
/// Logging every process every tick would be six and a half million rows a day,
/// so it is sampled. The first defaults chosen here (60 s, 50 MB) were still
/// wrong — measured on the target machine, 56 processes clear a 50 MB floor and a
/// row costs 195 bytes, which is **472 MB a month**. Measured cost at various
/// settings:
///
/// ```text
///   interval  floor   rows/day   disk/30d
///       60 s   50 MB     80,640     472 MB
///       60 s  100 MB     40,320     236 MB
///      300 s  100 MB      8,064      47 MB   <- the defaults
///      300 s  200 MB      4,838      28 MB
/// ```
///
/// A five-minute interval still gives six observations inside the default
/// half-hour horizon, which is enough to catch a return without filling a disk
/// to do it.
#[derive(Clone, Debug, Deserialize)]
#[serde(default)]
pub struct Logging {
    pub enabled: bool,
    /// Seconds between samples.
    pub interval_seconds: u64,
    /// Ignore processes smaller than this; they can never be reclaim candidates
    /// and are only noise in the training set.
    pub floor_mb: u64,
    /// Drop samples older than this.
    pub keep_days: i64,
    /// How far ahead to look when labelling "the user came back".
    pub horizon_seconds: i64,
}

impl Default for Logging {
    fn default() -> Self {
        Logging {
            enabled: true,
            interval_seconds: 300,
            floor_mb: 100,
            keep_days: 30,
            horizon_seconds: 1800,
        }
    }
}

/// The Tidy rung: free, reversible housekeeping for quiet background apps, at
/// any pressure. See [`crate::tidy`].
#[derive(Clone, Debug, Deserialize)]
#[serde(default)]
pub struct Tidy {
    pub enabled: bool,
    /// How long a process must stay quiet before it is tidied.
    pub after_minutes: f64,
    /// Lower memory priority and opt into EcoQoS (Windows).
    pub background_hints: bool,
    /// Trim the working set once per quiet period.
    pub trim: bool,
}

impl Default for Tidy {
    fn default() -> Self {
        Tidy {
            enabled: true,
            after_minutes: 10.0,
            background_hints: true,
            trim: true,
        }
    }
}

/// Rearranging windows through a tiling window manager. See
/// `docs/specs/desktop-arrange.md` and [`crate::arrange`].
#[derive(Clone, Debug, Deserialize)]
#[serde(default)]
pub struct Desktop {
    /// Off means every `/desktop` route answers "disabled" and nothing is
    /// detected. On does nothing for someone without a tiling window manager.
    pub enabled: bool,
    /// `auto`, or one of `aerospace`, `sway`, `i3`, `komorebi`.
    pub backend: String,
}

impl Default for Desktop {
    fn default() -> Self {
        Desktop { enabled: true, backend: "auto".into() }
    }
}

impl Desktop {
    /// The pinned backend, or `None` for auto-detection. An unknown name is
    /// auto rather than an error: a typo should not turn the feature off.
    pub fn pinned(&self) -> Option<ramwarden_platform::WmKind> {
        use ramwarden_platform::WmKind;
        match self.backend.trim().to_ascii_lowercase().as_str() {
            "aerospace" => Some(WmKind::AeroSpace),
            "sway" => Some(WmKind::Sway),
            "i3" => Some(WmKind::I3),
            "komorebi" => Some(WmKind::Komorebi),
            _ => None,
        }
    }
}

/// Tab housekeeping that runs at any pressure, not only on the ladder's tab rung.
///
/// The ladder unloads tabs only once memory is short, and a laptop with spare RAM
/// may never get there: the extension shows as connected and nothing is ever
/// released. The sweep unloads idle tabs on a timer, and closes the ones the
/// user is unlikely to return to (Jev's adjusted return chance, under the
/// browser-memory guards). Closed tabs are kept in the extension's "Released
/// tabs" list, where one click reopens them.
#[derive(Clone, Debug, Deserialize)]
#[serde(default)]
pub struct Tabs {
    /// Minutes between sweeps. 0 turns the sweep off.
    pub sweep_minutes: f64,
    /// `live` (default) closes eligible idle tabs automatically. Use `review` to
    /// require approval, `dry-run` to log what would close, or `off` to disable it.
    pub close: String,
    /// A tab must have been idle at least this long to be closed. Never below
    /// one hour (`Tabs::close_idle_minutes`), whatever the file says.
    pub close_after_hours: f64,
    /// Past the idle floor, close below this chance of the user returning
    /// (at most 0.95). Past twice the floor a tab is closed whatever the chance.
    pub close_below_return: f64,
    /// An older tab on the same site as a more recently used one is closed after
    /// this long idle, whatever its return chance: the newer tab already covers
    /// the site. 0 turns this off.
    pub close_duplicates_after_hours: f64,
    /// The most recently used tabs kept open per browser. Outside this floor,
    /// tabs still need every automatic-close safety check; a budget never
    /// authorizes a closure on its own. 0 disables this keep floor.
    pub keep_tabs: usize,
    /// Legacy field retained for config compatibility; never overrides the
    /// automatic-close idle floor and return-chance checks.
    pub budget_idle_minutes: f64,
    /// At most this many closes per sweep.
    pub max_close_per_sweep: usize,
    /// A tab is unused once the user has spent this many minutes browsing
    /// other tabs since they last used it (active idle, not wall clock), times
    /// its per-tab stretch. Time away from the browser does not count, so the
    /// tabs of the last session survive a night; tabs left behind earlier do
    /// not. At least 30.
    pub unused_after_minutes: f64,
    /// A tab untouched this long by the wall clock closes whatever its
    /// active idle: nothing has used it for a day. 0 turns this off.
    pub close_untouched_after_hours: f64,
    /// Learn the idle floor from how this user comes back to tabs
    /// (`tabpace`), within one hour and one day. `close_after_hours` is used
    /// until there is enough evidence, or always when this is false.
    pub learn_pace: bool,
}

impl Tabs {
    /// The least idle time, in minutes, before a tab may be closed unattended.
    ///
    /// Until 2026-11-18 this was pinned at 24 hours in two places (the sweep and
    /// the extension's safe-close command), after the 2026-11-02 closures of
    /// tabs in use. A whole day meant almost nothing ever qualified, so the
    /// warden stopped closing tabs the user had stopped using. What protects a
    /// tab in use is the other guards (recent tabs, work pages, forms, reopens,
    /// return chance), so the floor follows the setting again, down to an hour.
    pub fn close_idle_minutes(&self) -> i64 {
        (self.close_after_hours.max(1.0) * 60.0) as i64
    }

    /// Active-idle minutes before an ordinary tab counts as unused.
    pub fn unused_minutes(&self) -> f64 {
        self.unused_after_minutes.max(30.0)
    }

    /// Wall-clock minutes after which an untouched tab closes, if enabled.
    pub fn untouched_minutes(&self) -> Option<i64> {
        (self.close_untouched_after_hours > 0.0).then(|| (self.close_untouched_after_hours.max(4.0) * 60.0) as i64)
    }
}

impl Default for Tabs {
    fn default() -> Self {
        Tabs {
            sweep_minutes: 5.0,
            close: "live".into(),
            close_after_hours: 4.0,
            close_below_return: 0.3,
            close_duplicates_after_hours: 4.0,
            keep_tabs: 6,
            budget_idle_minutes: 60.0,
            max_close_per_sweep: 25,
            unused_after_minutes: 60.0,
            close_untouched_after_hours: 24.0,
            learn_pace: true,
        }
    }
}

/// The warden's voice: speech-bubble check-ins about tabs, light comments
/// and reports of what it did. See `docs/specs/warden-voice.md`.
///
/// Every limit here is a ceiling on how often the warden speaks; none of them
/// widens what may be closed. With the voice off, closing behaves exactly as
/// it did without it.
#[derive(Clone, Debug, Deserialize)]
#[serde(default)]
pub struct Voice {
    /// Off silences the warden entirely.
    pub enabled: bool,
    /// Ask "coming back to this tab?" before the sweep closes it.
    pub ask_about_tabs: bool,
    pub ask_about_focus: bool,
    /// Light comments about memory and tabs.
    pub quips: bool,
    /// Only tabs idle at least this long are asked about.
    pub ask_after_minutes: f64,
    /// At least this long between any two bubbles.
    pub min_gap_minutes: f64,
    /// At least this long between two check-ins.
    pub ask_every_minutes: f64,
    /// At least this long between two quips.
    pub quip_every_minutes: f64,
    /// At most this many bubbles a day (replies to a choice not counted).
    pub max_per_day: usize,
    /// At most this many jokes a day, within `max_per_day`. The user asked
    /// for a warden that is never annoying; the website allows 3 a visit.
    pub max_quips_per_day: usize,
    /// "Yes, keep it" holds a tab out of automatic closing this long.
    pub keep_hours: f64,
    /// "Ask me later" (or ignoring the question) waits this long to ask again.
    pub later_hours: f64,
}

impl Default for Voice {
    fn default() -> Self {
        Voice {
            enabled: true,
            ask_about_tabs: true,
            ask_about_focus: true,
            quips: true,
            ask_after_minutes: 60.0,
            min_gap_minutes: 30.0,
            ask_every_minutes: 45.0,
            quip_every_minutes: 120.0,
            max_per_day: 6,
            max_quips_per_day: 3,
            keep_hours: 24.0,
            later_hours: 6.0,
        }
    }
}

/// Disk space: when the warden warns, and how often. See
/// `docs/specs/storage.md`.
///
/// A volume is "low" or "critical" when its free space is under **both** the
/// gigabyte figure and the percent figure, so the smaller one decides. A fixed
/// 10% would nag a 4 TB disk with 400 GB free; a fixed 20 GB would never clear
/// on a 32 GB tablet.
#[derive(Clone, Debug, Deserialize)]
#[serde(default)]
pub struct Storage {
    /// Off stops the watcher and its alerts. Asking still works.
    pub enabled: bool,
    pub low_free_gb: f64,
    pub low_free_percent: f64,
    pub critical_free_gb: f64,
    pub critical_free_percent: f64,
    /// Hours before the same "low" warning may repeat.
    pub low_repeat_hours: f64,
    /// Hours before the same "critical" warning may repeat.
    pub critical_repeat_hours: f64,
    /// Seconds between free-space readings. One `statvfs` per volume.
    pub check_seconds: u64,
    /// Seconds one "what is using the space" scan may run before it reports
    /// what it has, marked partial.
    pub scan_seconds: u64,
    /// Temp files newer than this are left alone: something may be using them.
    pub temp_min_age_hours: f64,
    /// Include folder paths in what agents and models see. Off: they get
    /// names and sizes only, and paths stay on this computer.
    pub share_paths: bool,
}

impl Default for Storage {
    fn default() -> Self {
        Storage {
            enabled: true,
            low_free_gb: 20.0,
            low_free_percent: 10.0,
            critical_free_gb: 5.0,
            critical_free_percent: 3.0,
            low_repeat_hours: 24.0,
            critical_repeat_hours: 4.0,
            check_seconds: 60,
            scan_seconds: 8,
            temp_min_age_hours: 24.0,
            share_paths: false,
        }
    }
}

/// VRAM policy: unload idle local models when a game needs the card.
#[derive(Clone, Debug, Deserialize)]
#[serde(default)]
pub struct Gpu {
    pub unload_models_for_games: bool,
    /// Act only when the card is at least this full.
    pub vram_percent: f64,
}

impl Default for Gpu {
    fn default() -> Self {
        Gpu {
            unload_models_for_games: true,
            vram_percent: 85.0,
        }
    }
}

/// Graceful app quits, the one macOS lever that really frees an app's memory.
///
/// Freezing an app frees nothing; asking it to quit does. Three guards keep it
/// safe: only apps named in `allow` may ever be asked (activity never widens that
/// list), a hard floor in `appintel` refuses anything focused, playing audio,
/// working or structurally protected, and Jev must say yes. The quit is the app's
/// own "quit" request, never a signal, so an app with unsaved work shows its save
/// prompt and stays up.
#[derive(Clone, Debug, Deserialize)]
#[serde(default)]
pub struct Quit {
    /// `off`, `dry-run` (log what would be quit) or `live`.
    pub mode: String,
    /// Display names of apps that may be asked to quit.
    pub allow: Vec<String>,
    /// Act only while memory used is above this percent of RAM.
    pub target_used_percent: f64,
    /// An app must have been quiet at least this long.
    pub min_quiet_minutes: f64,
    /// Blended quit probability needed to act.
    pub threshold: f64,
    /// "Is this needed right now?" at or above this vetoes the quit.
    pub needed_veto: f64,
    /// At most this many quits per hour.
    pub max_per_hour: u32,
    /// An app burning CPU for this long while you are not using it is treated as
    /// runaway rather than "working", and goes to Jev instead of being refused.
    pub runaway_minutes: f64,
}

impl Default for Quit {
    fn default() -> Self {
        Quit {
            mode: "off".into(),
            allow: Vec::new(),
            target_used_percent: 65.0,
            min_quiet_minutes: 30.0,
            threshold: 0.7,
            needed_veto: 0.5,
            max_per_hour: 6,
            runaway_minutes: 10.0,
        }
    }
}

/// The decision tier: TypeSafe's Jev, which answers typed yes/no questions with
/// calibrated probabilities. It is sent a short description of each borderline
/// tab's *features* (site type, idle hours, visit count) and never a URL or a
/// title, so it is far less exposing than the NIM tier. Still opt-in.
#[derive(Clone, Debug, Deserialize)]
#[serde(default)]
pub struct Jev {
    pub enabled: bool,
    pub base_url: String,
    pub model: String,
    /// Read from `secrets.toml`, `.env` or `$JEV_API_KEY`. Never put it in
    /// `ramwarden.toml`, which is tracked by git.
    pub api_key: String,
    pub timeout_seconds: u64,
    /// How much Jev's answer counts against the closed-form estimate, 0-1, on the
    /// log-odds scale. 0 ignores Jev, 1 trusts it alone.
    pub weight: f64,
    /// Spend cap: Jev calls per hour. Tabs with the same features share an answer,
    /// so this is rarely reached.
    pub max_calls_per_hour: u32,
    /// Only tabs whose closed-form return chance is inside this band are asked
    /// about; clearly-stale and clearly-active tabs never leave the machine.
    pub band_low: f64,
    pub band_high: f64,
    pub max_candidates: usize,
    /// How long an answer is reused.
    pub cache_hours: u64,
    /// "Could this tab hold unsaved work?" at or above this vetoes unloading.
    pub unsaved_veto: f64,
    /// The ladder's judge: the chance the user is not coming back to an app
    /// that allows a suspend. See `ramwarden_ai::jev::judge`.
    pub suspend_threshold: f64,
    /// The same for a kill. Higher, because a kill loses unsaved work.
    pub kill_threshold: f64,
    /// How long the ladder waits for Jev mid-pressure. Jev answers in
    /// 70-500 ms; the 15 s `timeout_seconds` suits the unhurried tab tier, not
    /// a ladder tick.
    pub ladder_timeout_ms: u64,
}

impl Default for Jev {
    fn default() -> Self {
        Jev {
            enabled: false,
            base_url: "https://api.typesafe.ai".to_string(),
            model: "jev-latest".to_string(),
            api_key: String::new(),
            timeout_seconds: 15,
            weight: 0.4,
            max_calls_per_hour: 60,
            band_low: 0.15,
            band_high: 0.6,
            max_candidates: 20,
            cache_hours: 6,
            unsaved_veto: 0.6,
            suspend_threshold: 0.7,
            kill_threshold: 0.85,
            ladder_timeout_ms: 2_000,
        }
    }
}

/// The cloud tier: NVIDIA NIM at build.nvidia.com.
///
/// **Off by default, even with a key present.** The prompt carries the titles and
/// hosts of every open tab, which is a browsing history; having credentials on the
/// machine is not the same as consenting to send that off it. Set
/// `enabled = true` to opt in.
///
/// The model and mode were settled by measurement, not documentation:
/// `nemotron-3-super-120b-a12b` with `json_object` mode returns a valid object in
/// under a second, while `json_schema` mode truncates and
/// `nemotron-3.5-lightning` ignores both and answers with its reasoning.
#[derive(Clone, Debug, Deserialize)]
#[serde(default)]
pub struct Nvidia {
    pub enabled: bool,
    pub base_url: String,
    pub model: String,
    pub embed_model: String,
    /// Read from `secrets.toml` or `$NVIDIA_API_KEY`. Never put it in
    /// `ramwarden.toml`, which is tracked by git.
    pub api_key: String,
    pub timeout_seconds: u64,
    /// `"local"` or `"cloud"` — which tier to try first.
    pub prefer: String,
}

impl Default for Nvidia {
    fn default() -> Self {
        Nvidia {
            enabled: false,
            base_url: "https://integrate.api.nvidia.com".to_string(),
            model: "nvidia/nemotron-3-super-120b-a12b".to_string(),
            embed_model: "nvidia/nemotron-3-embed-1b".to_string(),
            api_key: String::new(),
            timeout_seconds: 90,
            prefer: "local".to_string(),
        }
    }
}

/// ThreatWarden (`[wardens.threat]`). Its first engine is Wazuh.
///
/// Hosted by default: RamWarden runs Wazuh, and this computer authenticates
/// with its device sign-in, so a user with a Wazuh pass needs no settings at
/// all. `mode = "self"` points it at a manager the user runs instead; only
/// then do the manager fields below matter. Passwords come from
/// `secrets.toml`, `.env` or `$WAZUH_API_PASSWORD` / `$WAZUH_INDEXER_PASSWORD`,
/// never this file. See `docs/specs/wardens.md` and `docs/threatwarden-self-hosting.md`.
#[derive(Clone, Debug, Deserialize)]
#[serde(default)]
pub struct Wazuh {
    /// On unless turned off. It still does nothing until a pass unlocks it.
    pub enabled: bool,
    /// `hosted` (RamWarden runs Wazuh) or `self` (your own manager).
    pub mode: String,
    /// The hosted API.
    pub cloud_url: String,
    /// The manager's server API, e.g. `https://wazuh.example.com:55000`.
    /// Empty: report only the local agent's health.
    pub manager_url: String,
    pub api_user: String,
    pub api_password: String,
    /// The indexer, e.g. `https://wazuh.example.com:9200`. Alerts live here.
    /// Empty: no alerts, agent health only.
    pub indexer_url: String,
    pub indexer_user: String,
    pub indexer_password: String,
    /// PEM root CA for a self-signed manager (Wazuh's default install). There
    /// is deliberately no option to skip certificate checks.
    pub ca_file: Option<PathBuf>,
    /// This machine's agent name as enrolled. Empty: the hostname.
    pub agent_name: String,
    /// Alerts below this Wazuh rule level are ignored.
    pub min_level: u8,
    /// Alerts at or above this level are an alert rather than a "worth a look".
    pub alert_level: u8,
    pub lookback_hours: u32,
    pub poll_seconds: u64,
    pub timeout_seconds: u64,
}

impl Default for Wazuh {
    fn default() -> Self {
        Wazuh {
            enabled: true,
            mode: "hosted".to_string(),
            cloud_url: "https://api.ramwarden.com".to_string(),
            manager_url: String::new(),
            api_user: "wazuh-wui".to_string(),
            api_password: String::new(),
            indexer_url: String::new(),
            indexer_user: "admin".to_string(),
            indexer_password: String::new(),
            ca_file: None,
            agent_name: String::new(),
            min_level: 7,
            alert_level: 12,
            lookback_hours: 24,
            poll_seconds: 120,
            timeout_seconds: 10,
        }
    }
}

/// `[wardens.*]`: one section per add-on warden, named by its id.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct Wardens {
    pub threat: Wazuh,
}

#[derive(Clone, Debug, Deserialize)]
pub struct WorkspaceRule {
    #[serde(rename = "match")]
    pub pattern: String,
    #[serde(default = "default_match_type")]
    pub match_type: String,
    pub workspace: u32,
}

fn default_match_type() -> String {
    "class".to_string()
}

#[derive(Clone, Debug)]
pub struct Config {
    pub thresholds: Thresholds,
    pub server: Server,
    pub ladder: Ladder,
    pub ollama: Ollama,
    pub nvidia: Nvidia,
    pub assistant: Assistant,
    pub jev: Jev,
    pub quit: Quit,
    pub logging: Logging,
    pub tidy: Tidy,
    pub desktop: Desktop,
    pub gpu: Gpu,
    pub wardens: Wardens,
    pub tabs: Tabs,
    pub voice: Voice,
    pub storage: Storage,
    /// Process names the user has opted into reclaiming. A ceiling, never
    /// widened by detection — see [`crate::detector::Detector::may_suspend`].
    pub watchlist: Vec<String>,
    pub workspace_rules: Vec<WorkspaceRule>,
    pub db_path: PathBuf,
    /// Where this was loaded from, for logging and for the UI's "edit config".
    pub source: Option<PathBuf>,
}

/// The TOML shape, kept separate from [`Config`] so the file format and the
/// in-memory form can diverge without breaking either.
#[derive(Default, Deserialize)]
#[serde(default)]
struct Raw {
    thresholds: Thresholds,
    server: Server,
    ladder: Ladder,
    ollama: Ollama,
    nvidia: Nvidia,
    assistant: Assistant,
    jev: Jev,
    quit: Quit,
    logging: Logging,
    tidy: Tidy,
    desktop: Desktop,
    gpu: Gpu,
    wardens: Wardens,
    tabs: Tabs,
    voice: Voice,
    storage: Storage,
    processes: RawProcesses,
    workspaces: RawWorkspaces,
    db_path: Option<String>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct RawProcesses {
    watchlist: Option<Vec<String>>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct RawWorkspaces {
    rules: Vec<WorkspaceRule>,
}

fn default_watchlist() -> Vec<String> {
    ["Discord", "BurpSuiteCommunity", "burpsuite", "cursor", "Cursor"]
        .iter()
        .map(|s| s.to_string())
        .collect()
}

fn default_db_path() -> PathBuf {
    data_dir().join("ramwarden").join("history.db")
}

pub fn home() -> PathBuf {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/"))
}

/// Per-user config directory: `%APPDATA%` on Windows, `~/.config` elsewhere.
/// Chosen by which variable exists rather than by `cfg`, so a Linux box is
/// unaffected by a Windows convention it never sets.
pub fn config_dir() -> PathBuf {
    std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| home().join(".config"))
}

/// The token device sign-in stores, which authenticates this computer to the
/// hosted API (`<config dir>/ramwarden/device-token`). `None`: signed out.
/// Never logged; wrap it in a `Secret` before holding it.
pub fn device_token() -> Option<String> {
    std::fs::read_to_string(config_dir().join("ramwarden").join("device-token"))
        .ok()
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty())
}

/// Per-user data directory: `%LOCALAPPDATA%` on Windows, `~/.local/share`
/// elsewhere.
pub fn data_dir() -> PathBuf {
    std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| home().join(".local").join("share"))
}

impl Default for Config {
    fn default() -> Self {
        Config {
            thresholds: Thresholds::default(),
            server: Server::default(),
            ladder: Ladder::default(),
            ollama: Ollama::default(),
            nvidia: Nvidia::default(),
            assistant: Assistant::default(),
            jev: Jev::default(),
            quit: Quit::default(),
            logging: Logging::default(),
            tidy: Tidy::default(),
            desktop: Desktop::default(),
            gpu: Gpu::default(),
            wardens: Wardens::default(),
            tabs: Tabs::default(),
            voice: Voice::default(),
            storage: Storage::default(),
            watchlist: default_watchlist(),
            workspace_rules: Vec::new(),
            db_path: default_db_path(),
            source: None,
        }
    }
}

/// Where to look for a config, in order. Mirrors v1 exactly.
pub fn search_paths() -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Some(p) = std::env::var_os("RAMWARDEN_CONFIG") {
        out.push(PathBuf::from(p));
    }
    if let Ok(cwd) = std::env::current_dir() {
        out.push(cwd.join("ramwarden.toml"));
    }
    out.push(config_dir().join("ramwarden").join("config.toml"));
    match std::env::var_os("ProgramData") {
        Some(pd) => out.push(PathBuf::from(pd).join("ramwarden").join("config.toml")),
        None => out.push(PathBuf::from("/etc/ramwarden/config.toml")),
    }
    out
}

/// Load from the first config found on the search path, or defaults if none.
pub fn load() -> Result<Config, String> {
    match search_paths().into_iter().find(|p| p.exists()) {
        Some(p) => load_from(&p),
        None => {
            tracing::info!("no config file found — using defaults");
            Ok(Config::default())
        }
    }
}

/// The first non-empty value among `keys` in dotenv text: `KEY=value`, an
/// optional `export `, optional quotes, `#` comments and blank lines ignored.
fn dotenv_value(text: &str, keys: &[&str]) -> Option<String> {
    for key in keys {
        for line in text.lines() {
            let line = line.trim().trim_start_matches("export ").trim_start();
            if line.starts_with('#') {
                continue;
            }
            if let Some((k, v)) = line.split_once('=')
                && k.trim() == *key
            {
                let v = v.trim().trim_matches(['"', '\'']);
                if !v.is_empty() {
                    return Some(v.to_string());
                }
            }
        }
    }
    None
}

/// `var` from the environment, else from the first `.env` that sets it. The
/// environment wins, as it does for every other key.
/// Read an integration secret without adding it to debug-printable configuration.
pub fn integration_secret(cfg: &Config, var: &str) -> Option<String> {
    let mut paths = vec![config_dir().join("ramwarden").join(".env")];
    if let Some(parent) = cfg.source.as_ref().and_then(|p|p.parent()) { paths.insert(0,parent.join(".env")); }
    secret_from_env(var,&paths)
}

fn secret_from_env(var: &str, env_files: &[PathBuf]) -> Option<String> {
    if let Ok(v) = std::env::var(var)
        && !v.trim().is_empty()
    {
        return Some(v.trim().to_string());
    }
    env_files
        .iter()
        .find_map(|f| std::fs::read_to_string(f).ok().and_then(|t| dotenv_value(&t, &[var])))
}

/// Load one specific file, merging any adjacent `secrets.toml`.
pub fn load_from(path: &Path) -> Result<Config, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut cfg = parse(&text).map_err(|e| format!("{}: {e}", path.display()))?;
    cfg.source = Some(path.to_path_buf());

    // Later paths win, matching v1: the per-user file overrides one shipped
    // beside a packaged config.
    let secret_paths = [
        path.parent().map(|d| d.join("secrets.toml")),
        Some(config_dir().join("ramwarden").join("secrets.toml")),
    ];
    for sp in secret_paths.into_iter().flatten() {
        if !sp.exists() {
            continue;
        }
        let stext = std::fs::read_to_string(&sp).map_err(|e| format!("{}: {e}", sp.display()))?;
        let secrets: Raw =
            toml::from_str(&stext).map_err(|e| format!("{}: {e}", sp.display()))?;
        // Only the fields a secrets file has any business setting.
        if secrets.ollama.host != Ollama::default().host {
            cfg.ollama.host = secrets.ollama.host;
        }
        if !secrets.nvidia.api_key.is_empty() {
            cfg.nvidia.api_key = secrets.nvidia.api_key;
        }
        if secrets.assistant.cloud_enabled { cfg.assistant.cloud_enabled = true; }
        if secrets.assistant.cloud_model.is_some() { cfg.assistant.cloud_model = secrets.assistant.cloud_model; }
        if secrets.nvidia.enabled {
            cfg.nvidia.enabled = true;
        }
        if !secrets.jev.api_key.is_empty() {
            cfg.jev.api_key = secrets.jev.api_key;
        }
        if secrets.jev.enabled {
            cfg.jev.enabled = true;
        }
        let w = &secrets.wardens.threat;
        if !w.api_password.is_empty() {
            cfg.wardens.threat.api_password = w.api_password.clone();
        }
        if !w.indexer_password.is_empty() {
            cfg.wardens.threat.indexer_password = w.indexer_password.clone();
        }
    }

    // The environment wins over both files, which is how a service unit or a
    // one-off run supplies a key without writing it to disk.
    if let Ok(k) = std::env::var("NVIDIA_API_KEY")
        && !k.trim().is_empty()
    {
        cfg.nvidia.api_key = k.trim().to_string();
    } else if let Ok(k) = std::env::var("NVIDIA_NIM_API_KEY")
        && !k.trim().is_empty()
    {
        cfg.nvidia.api_key = k.trim().to_string();
    }

    for var in ["JEV_API_KEY", "TYPESAFE_API_KEY"] {
        if let Ok(k) = std::env::var(var)
            && !k.trim().is_empty()
        {
            cfg.jev.api_key = k.trim().to_string();
            break;
        }
    }

    // A `.env` beside the config (or in the per-user config dir) can supply the
    // key too, under either name. A key does not enable the cloud tier: that
    // stays an explicit `[nvidia] enabled = true`, because it sends tab titles
    // and URLs off the machine.
    if cfg.nvidia.api_key.is_empty() {
        let env_files = [
            path.parent().map(|d| d.join(".env")),
            Some(config_dir().join("ramwarden").join(".env")),
        ];
        for f in env_files.into_iter().flatten() {
            if let Ok(text) = std::fs::read_to_string(&f)
                && let Some(k) = dotenv_value(&text, &["NVIDIA_API_KEY", "NVIDIA_NIM_API_KEY"])
            {
                cfg.nvidia.api_key = k;
                break;
            }
        }
    }

    if cfg.jev.api_key.is_empty() {
        let env_files = [
            path.parent().map(|d| d.join(".env")),
            Some(config_dir().join("ramwarden").join(".env")),
        ];
        for f in env_files.into_iter().flatten() {
            if let Ok(text) = std::fs::read_to_string(&f)
                && let Some(k) = dotenv_value(&text, &["JEV_API_KEY", "TYPESAFE_API_KEY"])
            {
                cfg.jev.api_key = k;
                break;
            }
        }
    }
    let env_files: Vec<PathBuf> = [
        path.parent().map(|d| d.join(".env")),
        Some(config_dir().join("ramwarden").join(".env")),
    ]
    .into_iter()
    .flatten()
    .collect();
    let wazuh = &mut cfg.wardens.threat;
    for (field, var) in [
        (&mut wazuh.api_password, "WAZUH_API_PASSWORD"),
        (&mut wazuh.indexer_password, "WAZUH_INDEXER_PASSWORD"),
    ] {
        if let Some(v) = secret_from_env(var, &env_files) {
            *field = v;
        }
    }

    if let Err(e) = cfg.ladder.validate() {
        return Err(format!("{}: {e}", path.display()));
    }
    Ok(cfg)
}

/// Parse config text. Unknown keys are ignored, so a v1 file with an `[api]`
/// section loads cleanly rather than failing on a key v2 no longer uses.
pub fn parse(text: &str) -> Result<Config, toml::de::Error> {
    let raw: Raw = toml::from_str(text)?;
    Ok(Config {
        thresholds: raw.thresholds,
        server: raw.server,
        ladder: raw.ladder,
        ollama: raw.ollama,
        nvidia: raw.nvidia,
        assistant: raw.assistant,
        jev: raw.jev,
        quit: raw.quit,
        logging: raw.logging,
        tidy: raw.tidy,
        desktop: raw.desktop,
        gpu: raw.gpu,
        wardens: raw.wardens,
        tabs: raw.tabs,
        voice: raw.voice,
        storage: raw.storage,
        watchlist: raw.processes.watchlist.unwrap_or_else(default_watchlist),
        workspace_rules: raw.workspaces.rules,
        db_path: raw.db_path.map(PathBuf::from).unwrap_or_else(default_db_path),
        source: None,
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn dotenv_accepts_either_key_name_and_ignores_noise() {
        let text = "# comment\nJEV_API_KEY=abc\nexport NVIDIA_NIM_API_KEY=\"nvapi-xyz\"\n";
        assert_eq!(dotenv_value(text, &["NVIDIA_API_KEY", "NVIDIA_NIM_API_KEY"]).as_deref(), Some("nvapi-xyz"));
        assert_eq!(dotenv_value("NVIDIA_API_KEY=\nOTHER=1", &["NVIDIA_API_KEY"]), None);
        assert_eq!(dotenv_value("# NVIDIA_API_KEY=nope", &["NVIDIA_API_KEY"]), None);
    }

    use super::*;

    #[test]
    fn other_devices_are_asked_unless_the_config_says_no() {
        assert!(Config::default().assistant.devices_ssh);
        let off: Raw = toml::from_str("[assistant]\ndevices_ssh = false\n").unwrap();
        assert!(!off.assistant.devices_ssh);
        let other_keys: Raw = toml::from_str("[assistant]\ncloud_enabled = true\n").unwrap();
        assert!(other_keys.assistant.devices_ssh, "an [assistant] table without the key keeps the default");
    }

    #[test]
    fn the_wazuh_warden_is_hosted_by_default_and_parses_its_section() {
        let d = Config::default().wardens.threat;
        assert!(d.enabled, "a pass is all a user should need");
        assert_eq!(d.mode, "hosted");
        assert_eq!(d.cloud_url, "https://api.ramwarden.com");
        let cfg = parse(
            r#"
[wardens.threat]
mode = "self"
manager_url = "https://wazuh.lan:55000"
indexer_url = "https://wazuh.lan:9200"
ca_file = "/etc/ramwarden/wazuh-root-ca.pem"
min_level = 5
"#,
        )
        .unwrap();
        let w = &cfg.wardens.threat;
        assert!(w.enabled);
        assert_eq!(w.mode, "self");
        assert_eq!(w.manager_url, "https://wazuh.lan:55000");
        assert_eq!(w.min_level, 5);
        assert_eq!(w.alert_level, 12, "unset keys keep their defaults");
        assert_eq!(w.api_user, "wazuh-wui");
        assert_eq!(w.ca_file.as_deref(), Some(Path::new("/etc/ramwarden/wazuh-root-ca.pem")));
    }

    #[test]
    fn wazuh_passwords_come_from_secrets_toml() {
        let dir = tempfile::tempdir().unwrap();
        let cfg_path = dir.path().join("ramwarden.toml");
        std::fs::write(&cfg_path, "[wardens.threat]\nenabled = true\n").unwrap();
        std::fs::write(
            dir.path().join("secrets.toml"),
            "[wardens.threat]\napi_password = \"api-pw\"\nindexer_password = \"idx-pw\"\n",
        )
        .unwrap();
        let cfg = load_from(&cfg_path).unwrap();
        // The environment would override these; only assert when it is not set.
        if std::env::var("WAZUH_API_PASSWORD").is_err() {
            assert_eq!(cfg.wardens.threat.api_password, "api-pw");
        }
        if std::env::var("WAZUH_INDEXER_PASSWORD").is_err() {
            assert_eq!(cfg.wardens.threat.indexer_password, "idx-pw");
        }
    }

    /// The config this machine actually runs, verbatim from `ramwarden.toml`.
    const SHIPPED: &str = r#"
[thresholds]
ram_percent = 65
critical_percent = 72
inactivity_minutes = 45
debounce_minutes = 120

[server]
host = "0.0.0.0"
port = 7823

[processes]
watchlist = [
  "Discord",
  "BurpSuiteCommunity",
  "burpsuite",
]

[[workspaces.rules]]
match = "cosmic-term"
match_type = "class"
workspace = 2

[[workspaces.rules]]
match = "brave-browser"
match_type = "class"
workspace = 0
"#;

    /// A v1 config carrying the Anthropic key section v2 no longer uses.
    const V1_WITH_API: &str = r#"
[thresholds]
ram_percent = 65

[api]
key = "sk-ant-should-be-ignored"

[server]
port = 7823
"#;

    #[test]
    fn tab_closing_defaults_to_live() {
        for text in ["", "[tabs]\nsweep_minutes = 10"] {
            assert_eq!(parse(text).unwrap().tabs.close, "live");
        }
    }

    #[test]
    fn tab_closing_is_live_in_the_shipped_configs() {
        for text in [
            include_str!("../../../ramwarden.toml"),
            include_str!("../../../packaging/macos/config.toml"),
            include_str!("../../../packaging/windows/config.toml"),
        ] {
            let c = parse(text).unwrap();
            assert_eq!(c.tabs.close, "live");
            assert_eq!(c.tabs.sweep_minutes, 5.0);
        }
    }

    #[test]
    fn tab_closing_respects_explicit_modes() {
        for mode in ["dry-run", "review", "off"] {
            let c = parse(&format!("[tabs]\nclose = \"{mode}\"")).unwrap();
            assert_eq!(c.tabs.close, mode);
        }
    }

    #[test]
    fn loads_the_config_this_machine_actually_runs() {
        let c = parse(SHIPPED).unwrap();
        assert_eq!(c.thresholds.ram_percent, 65.0);
        assert_eq!(c.thresholds.critical_percent, 72.0);
        assert_eq!(c.thresholds.inactivity_minutes, 45);
        assert_eq!(c.thresholds.debounce_minutes, 120);
        assert_eq!(c.server.host, "0.0.0.0");
        assert_eq!(c.server.port, 7823);
        assert_eq!(c.watchlist, vec!["Discord", "BurpSuiteCommunity", "burpsuite"]);
        assert_eq!(c.workspace_rules.len(), 2);
        assert_eq!(c.workspace_rules[0].pattern, "cosmic-term");
        assert_eq!(c.workspace_rules[0].workspace, 2);
    }

    /// A v1 file must not fail to load just because v2 dropped the Claude tier.
    #[test]
    fn a_v1_config_with_an_api_key_section_still_loads() {
        let c = parse(V1_WITH_API).unwrap();
        assert_eq!(c.thresholds.ram_percent, 65.0);
        assert_eq!(c.ollama.model, "nemotron-3-nano:4b", "falls back to the local model");
    }

    #[test]
    fn an_empty_config_yields_working_defaults() {
        let c = parse("").unwrap();
        assert_eq!(c.server.port, 7823);
        assert_eq!(c.server.host, "127.0.0.1", "not every interface, by default");
        assert!(c.ladder.validate().is_ok());
        assert!(!c.watchlist.is_empty());
    }

    #[test]
    fn partial_sections_keep_defaults_for_the_rest() {
        let c = parse("[thresholds]\nram_percent = 50\n").unwrap();
        assert_eq!(c.thresholds.ram_percent, 50.0);
        assert_eq!(
            c.thresholds.critical_percent,
            Thresholds::default().critical_percent
        );
    }

    #[test]
    fn the_default_ladder_is_correctly_ordered() {
        assert!(Ladder::default().validate().is_ok());
    }

    /// A ladder whose rungs cross would skip steps — reaching for SIGSTOP when
    /// a cgroup reclaim would have done the job invisibly.
    #[test]
    fn an_out_of_order_ladder_is_rejected_with_a_useful_message() {
        let c = parse("[ladder]\nreclaim_at = 20.0\npageout_at = 5.0\n").unwrap();
        let err = c.ladder.validate().unwrap_err();
        assert!(err.contains("reclaim_at"), "{err}");
        assert!(err.contains("pageout_at"), "{err}");
    }

    #[test]
    fn release_must_sit_below_the_first_rung_so_the_ladder_cannot_oscillate() {
        let c = parse("[ladder]\nrelease_below = 9.0\nreclaim_at = 2.0\n").unwrap();
        assert!(c.ladder.validate().is_err());
    }

    #[test]
    fn the_ladder_can_be_tuned_from_the_config_file() {
        // Lowering the first rung means lowering the release point with it, or
        // the hysteresis band collapses — which `validate` refuses.
        let c = parse(
            "[ladder]\nrelease_below = 0.5\nreclaim_at = 1.0\npageout_at = 3.0\ntabs_at = 7.0\n\
             suspend_at = 12.0\nkill_at_full = 30.0\nkill_grace_seconds = 0\n",
        )
        .unwrap();
        assert!(c.ladder.validate().is_ok());
        assert_eq!(c.ladder.kill_grace_seconds, 0, "0 means kill with no window");
        assert_eq!(c.ladder.tabs_at, 7.0);
    }

    /// Dropping the first rung without dropping the release point leaves no
    /// hysteresis, so the ladder would engage and release at the same pressure
    /// and flap. Rejected at load rather than discovered in production.
    #[test]
    fn lowering_the_first_rung_onto_the_release_point_is_rejected() {
        let c = parse("[ladder]\nreclaim_at = 1.0\n").unwrap();
        assert_eq!(c.ladder.release_below, 1.0, "the default");
        let err = c.ladder.validate().unwrap_err();
        assert!(err.contains("release_below"), "{err}");
    }

    /// The choice that measurement forced: nomic cannot do this job.
    /// The defaults must fit a real disk budget. Measured on the target machine:
    /// 56 processes clear a 50 MB floor, and a row costs 195 bytes. An earlier
    /// version of this test only checked `rows < 100_000_000`, which passed
    /// trivially while the real figure was 472 MB a month.
    #[test]
    fn the_behaviour_log_fits_a_measured_disk_budget() {
        const BYTES_PER_ROW: u64 = 195;
        /// Processes clearing a 50 MB floor, measured.
        const AT_50MB: f64 = 56.0;

        let l = Logging::default();
        assert!(l.enabled);
        assert!(l.keep_days > 0, "an unbounded log grows forever");

        // Processes scale roughly with the floor: half at 100 MB, a third at 200.
        let processes = match l.floor_mb {
            0..=50 => AT_50MB,
            51..=100 => AT_50MB * 0.5,
            _ => AT_50MB * 0.3,
        };
        let rows_per_day = processes * 86_400.0 / l.interval_seconds as f64;
        let bytes = rows_per_day * l.keep_days as f64 * BYTES_PER_ROW as f64;

        assert!(
            bytes < 100_000_000.0,
            "{:.0} MB over {} days is too much for a background log",
            bytes / 1e6,
            l.keep_days
        );
        // And the resolution must still be enough to catch a return.
        let observations = l.horizon_seconds / l.interval_seconds as i64;
        assert!(
            observations >= 5,
            "only {observations} samples inside the horizon — a return would be missed"
        );
    }

    #[test]
    fn the_behaviour_log_can_be_turned_off_entirely() {
        let c = parse("[logging]\nenabled = false\n").unwrap();
        assert!(!c.logging.enabled);
    }

    #[test]
    fn the_default_embedder_is_the_one_that_actually_discriminates() {
        let c = Config::default();
        assert_eq!(c.ollama.embed_model, "mxbai-embed-large");
        assert_ne!(
            c.ollama.embed_model, "nomic-embed-text",
            "nomic ranked a basketball score above a CVE entry"
        );
    }

    /// Having a key on the machine is not consent to send browsing data off it.
    #[test]
    fn the_cloud_tier_is_off_by_default() {
        let c = Config::default();
        assert!(!c.nvidia.enabled);
        assert!(c.nvidia.api_key.is_empty());
        assert_eq!(c.nvidia.prefer, "local");
    }

    /// `json_schema` mode truncates on this model and lightning ignores both
    /// modes; the default must be the combination that was measured to work.
    #[test]
    fn the_default_cloud_model_is_the_one_that_returns_valid_json() {
        assert_eq!(
            Config::default().nvidia.model,
            "nvidia/nemotron-3-super-120b-a12b"
        );
    }

    #[test]
    fn the_cloud_tier_can_be_enabled_from_the_config() {
        let c = parse("[nvidia]\nenabled = true\nprefer = \"cloud\"\n").unwrap();
        assert!(c.nvidia.enabled);
        assert_eq!(c.nvidia.prefer, "cloud");
    }

    /// The key must never live in the tracked config file.
    #[test]
    fn a_key_in_secrets_toml_is_merged_but_one_in_the_config_is_not_required() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("ramwarden.toml");
        std::fs::write(&p, SHIPPED).unwrap();
        std::fs::write(
            dir.path().join("secrets.toml"),
            "[nvidia]\napi_key = \"nvapi-fromsecretsfile000000000000000\"\nenabled = true\n",
        )
        .unwrap();
        let c = load_from(&p).unwrap();
        assert!(c.nvidia.api_key.starts_with("nvapi-"));
        assert!(c.nvidia.enabled, "secrets may turn the tier on");
    }

    #[test]
    fn the_ollama_endpoint_is_configurable() {
        let c = parse(
            "[ollama]\nhost = \"http://gpu.local:11434\"\nmodel = \"nemotron-3-nano:30b\"\n",
        )
        .unwrap();
        assert_eq!(c.ollama.host, "http://gpu.local:11434");
        assert_eq!(c.ollama.model, "nemotron-3-nano:30b");
        assert_eq!(
            c.ollama.embed_model, "mxbai-embed-large",
            "unspecified fields keep their default"
        );
    }

    #[test]
    fn a_workspace_rule_defaults_to_matching_on_class() {
        let c = parse("[[workspaces.rules]]\nmatch = \"x\"\nworkspace = 1\n").unwrap();
        assert_eq!(c.workspace_rules[0].match_type, "class");
    }

    #[test]
    fn malformed_toml_is_an_error_rather_than_silent_defaults() {
        assert!(parse("[thresholds\nram_percent = ").is_err());
        assert!(parse("[thresholds]\nram_percent = \"not a number\"").is_err());
    }

    #[test]
    fn an_explicit_db_path_is_honoured() {
        let c = parse("db_path = \"/tmp/rw.db\"\n").unwrap();
        assert_eq!(c.db_path, PathBuf::from("/tmp/rw.db"));
    }

    #[test]
    fn the_search_path_matches_v1s_order() {
        let paths = search_paths();
        let strs: Vec<String> = paths.iter().map(|p| p.display().to_string()).collect();
        // The env override, when set, must come first.
        assert!(
            strs.iter().any(|s| s.ends_with("ramwarden.toml")),
            "cwd config missing: {strs:?}"
        );
        assert!(paths.contains(&config_dir().join("ramwarden").join("config.toml")));
        #[cfg(target_os = "linux")]
        {
            assert!(strs.iter().any(|s| s.ends_with(".config/ramwarden/config.toml")));
            assert_eq!(strs.last().unwrap(), "/etc/ramwarden/config.toml");
        }
        #[cfg(windows)]
        {
            let appdata = std::env::var("APPDATA").unwrap();
            assert!(strs.iter().any(|s| s.starts_with(&appdata)), "{strs:?}");
            assert!(strs.last().unwrap().ends_with(r"ramwarden\config.toml"), "{strs:?}");
        }
    }

    /// On Windows `HOME` is usually unset; the database must still land in
    /// the user's profile rather than at the root of the drive.
    #[test]
    fn the_default_database_lives_in_the_users_data_directory() {
        let db = default_db_path();
        assert!(db.ends_with(std::path::Path::new("ramwarden").join("history.db")));
        assert!(db.starts_with(data_dir()), "{}", db.display());
        assert_ne!(data_dir(), PathBuf::from("/").join(".local").join("share"));
    }

    #[test]
    fn loading_a_real_file_records_where_it_came_from() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("ramwarden.toml");
        std::fs::write(&p, SHIPPED).unwrap();
        let c = load_from(&p).unwrap();
        assert_eq!(c.source.as_deref(), Some(p.as_path()));
        assert_eq!(c.watchlist.len(), 3);
    }

    #[test]
    fn an_adjacent_secrets_file_overrides_the_endpoint() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("ramwarden.toml");
        std::fs::write(&p, SHIPPED).unwrap();
        std::fs::write(
            dir.path().join("secrets.toml"),
            "[ollama]\nhost = \"http://secret-host:11434\"\n",
        )
        .unwrap();
        let c = load_from(&p).unwrap();
        assert_eq!(c.ollama.host, "http://secret-host:11434");
    }

    #[test]
    fn a_file_with_an_invalid_ladder_fails_to_load_rather_than_running_misconfigured() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("ramwarden.toml");
        std::fs::write(&p, "[ladder]\nreclaim_at = 50.0\npageout_at = 1.0\n").unwrap();
        assert!(load_from(&p).is_err());
    }

    #[test]
    fn jev_is_off_by_default_and_reads_its_section() {
        let c = Config::default();
        assert!(!c.jev.enabled && c.jev.api_key.is_empty());
        assert_eq!(c.jev.base_url, "https://api.typesafe.ai");
        assert!((c.jev.band_low, c.jev.band_high) == (0.15, 0.6));
        let c = parse("[jev]\nenabled = true\nweight = 0.25\nmax_calls_per_hour = 10\n").unwrap();
        assert!(c.jev.enabled && c.jev.weight == 0.25 && c.jev.max_calls_per_hour == 10);
        assert_eq!(c.jev.model, "jev-latest", "unset fields keep their defaults");
    }

    #[test]
    fn dotenv_finds_the_jev_key() {
        assert_eq!(dotenv_value("JEV_API_KEY=abc123\nNVIDIA_NIM_API_KEY=x", &["JEV_API_KEY", "TYPESAFE_API_KEY"]).as_deref(), Some("abc123"));
    }
}
