//! The extension's process: the node starts it as extension.toml's `[run]` says (`bin/spacesheep`) and talks to
//! it over stdin and stdout (the SDK handles that). Log with `h.log(…)`: stdout is the node's.
//!
//! Every second on the `talk` lane: the account's Talk switch is read every minute (`talk status`; a machine that
//! isn't signed in signs itself in with the vault's `spacesheep.key` first, signin.rs), the pages and
//! who published them every five while it's on (`list` and `versions`, pages.rs), and at once when a session with no page
//! yet finishes a deploy (the node's `agent.run`, EXT-206), and a look is due every minute
//! or as soon as either changes. A look, while the account's Talk is on: the node's `agents.sessions`, then a
//! listener for each agent whose session published a page, with a channel, and none for the rest. A listener is a
//! thread running `spacesheep talk listen --session <id>`, started again with a growing wait whenever it ends. Each
//! message goes out as a `board.post` in the page's own channel (the one its link was first posted in, as core says;
//! else the one it was published from; else the publisher's latest), for the agents it starts by calling or else the
//! publisher, in order, from a thread of their own. The
//! listeners' process groups are kept in the state folder, so a restart stops any left behind.

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read};
use std::path::PathBuf;
use std::process::Child;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use pointman_extension::convert;
use pointman_extension::protocol::{
    agent_run_request, AgentRunRequest, AgentsSessionsRequest, AgentsSessionsResponse, BoardPostRequest,
    BoardUpdateRequest, CoreCallRequest, HealthCheckRequest, HealthCheckResponse, HealthFixRequest, HealthFixResponse,
};
use pointman_extension::v1::health::{part::State, Action, Part};
use pointman_extension::v1::{ChannelRef, PostRef};
use pointman_extension::{Extension, Handle, Job};
use serde_json::{json, Value};
use spacesheep::cli::{self, Cli, Via};
use spacesheep::pages::{self, Deploys, Known, Seen};
use spacesheep::progress::{self, Progress};
use spacesheep::said::{self, Reader, Said};
use spacesheep::signin;
use spacesheep::table::{self, Tables};
use spacesheep::words::{self, clock, now};

/// How often a look is checked for.
const TICK: Duration = Duration::from_secs(1);
/// How often the node's agents are read.
const EVERY: Duration = Duration::from_secs(60);
/// How often the account's Talk switch is read (`talk status`): it's the one switch, so a minute after it's turned
/// on the listeners start. And how long it may take: npx's first run fetches the CLI.
const STATUS_EVERY: Duration = Duration::from_secs(60);
const STATUS_TIMEOUT: Duration = Duration::from_secs(90);
/// The pages of agents that have finished (despawned, or moved on to a new session) listened on, at most: the
/// pages changed most recently, each on its latest session only, so one page that many sessions pushed doesn't take
/// every place. Each listener is a process.
const GONE_PAGES: usize = 10;
/// How long a reply on a page may take.
const REPLY_TIMEOUT: Duration = Duration::from_secs(60);
/// How often the pages are read for who published them, and how long each read may take.
const PAGES_EVERY: Duration = Duration::from_secs(300);
const PAGES_TIMEOUT: Duration = Duration::from_secs(60);
/// A page's versions per call, the new API's most (ListVersions' `limit`), and the calls one page's versions may take:
/// 50 × 200 = 10,000 versions, so a cursor that never empties can't keep a read going.
const VERSIONS_LIMIT: &str = "--limit=200";
const VERSION_CALLS: usize = 50;
/// How often the CLI's help is read for whether `talk reply` takes `--to` (npx's spacesheep@latest moves on its own),
/// and npx is asked where its copy of spacesheep@latest is (bringing it up to date).
const HELP_EVERY: Duration = Duration::from_secs(3600);
/// A listener that ends is started again after this, doubling each time it ends again, to AGAIN_MAX; one that ran
/// HEALTHY or delivered a message starts the wait afresh.
const AGAIN_FIRST: Duration = Duration::from_secs(5);
const AGAIN_MAX: Duration = Duration::from_secs(300);
const HEALTHY: Duration = Duration::from_secs(120);
/// A machine that isn't signed in signs itself in with the vault's key (EXT-132): at once for a key it hasn't tried,
/// and with one Spacesheep refused, or that failed for want of a network, again after this.
const SIGN_IN_AGAIN: Duration = Duration::from_secs(1800);
/// A post is tried this many times, this far apart.
const POST_TRIES: u32 = 3;
const POST_AGAIN: Duration = Duration::from_secs(10);
/// Where a message's page had its link posted: core's posts that link it, oldest first, read as the extension's own
/// robot may (`permissions.read`, EXT-151), at most this many, within this long. The robot's handle is the
/// extension's id: its own relays link the page too, so they don't count. Core cuts to the limit before they're
/// dropped, so ask for core's most: a page whose first relays came before anyone posted its link still finds it.
const LINKED_POSTS: &str = "/v1/node/ext/posts";
const LINKED_LIMIT: u32 = 50;
const LINKED_TIMEOUT: Duration = Duration::from_secs(10);
const ROBOT: &str = "spacesheep";
/// One member, with who spawned and despawned it (EXT-214).
const MEMBERS: &str = "/v1/node/ext/members/";
/// A session id as Spacesheep's CLI takes one (lib/talk.js's SESSION_RE).
fn session_ok(s: &str) -> bool {
    (1..=128).contains(&s.len()) && s.chars().all(|c| c.is_ascii_alphanumeric() || "._:-".contains(c))
}

/// Tests only: every wait above, this many times shorter (POINTMAN_SPACESHEEP_FASTER).
fn scaled(d: Duration) -> Duration {
    static FASTER: OnceLock<f64> = OnceLock::new();
    let f = *FASTER.get_or_init(|| {
        std::env::var("POINTMAN_SPACESHEEP_FASTER")
            .ok()
            .and_then(|v| v.parse().ok())
            .filter(|f| *f >= 1.0)
            .unwrap_or(1.0)
    });
    d.div_f64(f)
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// An agent to listen for: its handle, its session, and the channel of its latest run (where messages go).
#[derive(Debug, Clone, PartialEq)]
struct Agent {
    handle: String,
    session: String,
    channel: i64,
    /// The page's agent has finished: its session runs nowhere, so only an agent the message calls can answer.
    gone: bool,
}

/// What's remembered of each session an agent here has had: its handle and latest channel, kept in the state folder
/// (agents.json, its channel under `thread`: an old thread's number is its channel's), so a page still has a name and
/// a channel after its agent has gone.
type Remembered = BTreeMap<String, (String, i64, u64)>;
// Page discovery runs asynchronously every five minutes. A session may finish before its deploy is seen.
const REMEMBER_GRACE: u64 = 30 * 60;
const REMEMBER_MAX: usize = 1000;

fn remembered_from(text: &str, at: u64) -> Remembered {
    let v: Value = serde_json::from_str(text).unwrap_or(Value::Null);
    let rows = v.as_object().into_iter().flatten().filter_map(|(s, a)| {
        Some((
            s.clone(),
            (a["handle"].as_str()?.to_string(), a["thread"].as_i64().unwrap_or(0), a["seen_at"].as_u64().unwrap_or(at)),
        ))
    });
    rows.collect()
}

fn remembered_json(r: &Remembered) -> String {
    let m: serde_json::Map<String, Value> =
        r.iter().map(|(s, (h, t, seen))| (s.clone(), json!({"handle": h, "thread": t, "seen_at": seen}))).collect();
    Value::Object(m).to_string()
}

/// Each session's channels as the looks saw them: from when (seconds since 1970), which channel, oldest first.
type History = BTreeMap<String, Vec<(i64, i64)>>;
/// The changes kept for each session, at most: the oldest go first.
const HISTORY_MAX: usize = 50;

fn history_from(text: &str) -> History {
    serde_json::from_str(text).unwrap_or_default()
}

/// Each agent here, its session's channel now, into its history when it has moved (or is new); and the history of a
/// session no longer remembered forgotten. Whether anything changed.
fn moved(history: &mut History, answer: &Value, remembered: &Remembered, at: i64) -> bool {
    let before = history.len();
    history.retain(|s, _| remembered.contains_key(s));
    let mut changed = history.len() != before;
    for a in answer["agents"].as_array().into_iter().flatten() {
        let (Some(session), Some(channel)) = (a["session_id"].as_str(), a["channel_id"].as_i64().filter(|t| *t > 0))
        else {
            continue;
        };
        if !remembered.contains_key(session) {
            continue;
        }
        let h = history.entry(session.to_string()).or_default();
        if h.last().map(|(_, t)| *t) != Some(channel) {
            h.push((at, channel));
            if h.len() > HISTORY_MAX {
                h.remove(0);
            }
            changed = true;
        }
    }
    changed
}

/// `agents.sessions`' answer as the JSON [`remember`] and [`wanted`] read: each agent's `handle`, `session_id` and
/// `channel_id` (the channel's number, 0 for none).
fn sessions(answer: &AgentsSessionsResponse) -> Value {
    let agents: Vec<Value> = answer
        .agents
        .iter()
        .map(|a| {
            let handle = a.agent.as_option().map(|h| h.name.clone()).unwrap_or_default();
            let channel = a.channel.as_option().and_then(|t| t.id.strip_prefix("ch_")?.parse::<i64>().ok());
            json!({"handle": handle, "harness": a.harness, "session_id": a.session_id, "channel_id": channel.unwrap_or(0)})
        })
        .collect();
    json!({"agents": agents})
}

/// Keep recently seen local sessions while the asynchronous page scan catches up. Only a session known to
/// this node can become a listener; an unpublished session expires after the grace period.
fn remember(r: &mut Remembered, answer: &Value, publishers: Option<&[String]>, at: u64) -> bool {
    let current: Vec<&str> =
        answer["agents"].as_array().into_iter().flatten().filter_map(|a| a["session_id"].as_str()).collect();
    let protected = |s: &str| current.contains(&s) || publishers.is_some_and(|p| p.iter().any(|p| p == s));
    let before = r.clone();
    if publishers.is_some() {
        r.retain(|s, (_, _, seen)| protected(s) || at.saturating_sub(*seen) <= REMEMBER_GRACE);
    }
    for a in answer["agents"].as_array().into_iter().flatten() {
        let handle = a["handle"].as_str().unwrap_or("").trim_start_matches('@');
        let (Some(session), Some(channel)) = (a["session_id"].as_str(), a["channel_id"].as_i64().filter(|t| *t > 0))
        else {
            continue;
        };
        if words::handle_ok(handle) && session_ok(session) {
            r.insert(session.to_string(), (handle.to_string(), channel, at));
        }
    }
    while r.len() > REMEMBER_MAX {
        let oldest =
            r.iter().filter(|(s, _)| !protected(s)).min_by_key(|(_, (_, _, seen))| *seen).map(|(s, _)| s.clone());
        let Some(oldest) = oldest else {
            break;
        };
        r.remove(&oldest);
    }
    *r != before
}

/// Listen on current publishing sessions and remembered earlier ones from this node, most recently changed
/// first (`latest`: each page's latest session), up to GONE_PAGES. A continuing owner uses its current channel; a
/// departed owner is marked gone.
/// Unknown and other-node sessions stay out. Also report publishers without a channel and current nonpublishers.
fn wanted(
    answer: &Value,
    publishers: &[String],
    latest: &[String],
    remembered: &Remembered,
) -> (Vec<Agent>, Vec<String>, usize) {
    let (mut agents, mut waiting, mut others) = (Vec::<Agent>::new(), Vec::new(), 0);
    let current: Vec<&str> =
        answer["agents"].as_array().into_iter().flatten().filter_map(|a| a["session_id"].as_str()).collect();
    for a in answer["agents"].as_array().into_iter().flatten() {
        let handle = a["handle"].as_str().unwrap_or("").trim_start_matches('@').to_string();
        let session = a["session_id"].as_str().unwrap_or("");
        if !publishers.iter().any(|p| p == session) {
            others += 1;
            continue;
        }
        let channel = a["channel_id"].as_i64().filter(|t| *t > 0);
        let why = match (words::handle_ok(&handle), channel) {
            (false, _) => Some(format!("{:?} isn't a handle", a["handle"])),
            _ if !session_ok(session) => Some(format!("@{handle}'s session id {session:?} isn't one Spacesheep takes")),
            (_, None) => Some(format!("@{handle} published a page but has no channel yet")),
            _ if agents.iter().any(|x| x.session == session) => Some(format!("@{handle} shares a session")),
            _ => None,
        };
        match (why, channel) {
            (None, Some(channel)) => agents.push(Agent { handle, session: session.to_string(), channel, gone: false }),
            (why, _) => waiting.push(why.unwrap_or_default()),
        }
    }
    let gone = latest
        .iter()
        .filter(|p| !current.contains(&p.as_str()))
        .filter_map(|p| Some((p, remembered.get(p)?)))
        .take(GONE_PAGES);
    for (session, (handle, channel, _)) in gone {
        // The publishing session may have ended while its agent continues in another session. Keep the
        // upstream session for replies, but deliver to that agent's current channel.
        let latest = answer["agents"].as_array().into_iter().flatten().find(|a| {
            a["handle"].as_str().map(|h| h.trim_start_matches('@')) == Some(handle.as_str())
                && a["session_id"].as_str().is_some_and(session_ok)
                && a["channel_id"].as_i64().is_some_and(|t| t > 0)
        });
        let latest_channel = latest.and_then(|a| a["channel_id"].as_i64());
        agents.push(Agent {
            handle: handle.clone(),
            session: session.clone(),
            channel: latest_channel.unwrap_or(*channel),
            gone: latest_channel.is_none(),
        });
    }
    (agents, waiting, others)
}

/// The account's Talk switch, from `spacesheep talk status`.
#[derive(Debug, Clone, Default, PartialEq)]
enum Account {
    #[default]
    Unknown,
    On,
    Off(String),
    SignedOut(String),
    Failed(String),
}

fn account(ran: &std::io::Result<cli::Ran>) -> Account {
    let ran = match ran {
        Ok(ran) => ran,
        Err(e) => return Account::Failed(e.to_string()),
    };
    let v: Value = serde_json::from_str(ran.stdout.trim()).unwrap_or(Value::Null);
    match ran.code {
        Some(3) => Account::SignedOut(ran.stderr.clone()),
        Some(0) if v["enabled"] == true => Account::On,
        Some(0) if v["pro"] == false => Account::Off("Talk needs a Pro or Team plan on spacesheep.dev".into()),
        Some(0) if v["enabled"] == false => {
            let url = v["settings_url"].as_str().filter(|u| u.starts_with("https://spacesheep.dev/"));
            Account::Off(format!(
                "Talk is off for the Spacesheep account, so a page's Session tab can't send: turn on 'Talk to your \
                 sessions' at {} (it's account-wide)",
                url.unwrap_or("https://spacesheep.dev/settings/talk")
            ))
        }
        code => Account::Failed(format!(
            "`spacesheep talk status` said {:?} (exit {})",
            if ran.stderr.is_empty() { ran.stdout.trim() } else { &ran.stderr },
            code.map(|c| c.to_string()).unwrap_or_else(|| "by a signal".into())
        )),
    }
}

/// The vault key last tried for signing in, and a key it minted that wasn't kept (EXT-132).
#[derive(Debug, Default)]
struct Tried {
    /// Its fingerprint, and when.
    last: Option<(u64, Instant)>,
    /// Saved at the next try instead of minting another.
    unsaved: Option<signin::Unsaved>,
}

/// A machine that isn't signed in, signed in with the vault's key (`/spacesheep add`): with a key it hasn't tried,
/// at once; with the one that failed, again after SIGN_IN_AGAIN. None when it isn't due, so health keeps what the
/// last try said. Only the key's fingerprint is kept, and the log names the vault item, never the key.
fn from_vault(h: &Handle, cli: &Cli, tried: &Mutex<Tried>) -> Option<Vault> {
    let value = match h.secret(signin::ITEM) {
        Ok(value) => value,
        Err(e) => return Some(Vault::Missing(format!("{e:#}"))),
    };
    // the vault's whole record, not the bare key: only the ss_ key in it ever reaches the CLI
    let Some(key) = signin::key_in(&value) else {
        return Some(Vault::Failed(format!("the vault's {} holds no key starting with `ss_`", signin::ITEM)));
    };
    let print = signin::fingerprint(key);
    let mut unsaved = {
        let mut t = lock(tried);
        if t.last.is_some_and(|(p, at)| p == print && at.elapsed() < scaled(SIGN_IN_AGAIN)) {
            return None;
        }
        t.last = Some((print, Instant::now()));
        t.unsaved.take()
    };
    if let Some(stray) = unsaved.take_if(|u| u.from != print) {
        h.log(format!(
            "the key minted for this machine at {}, \"{}\", was never kept, and the vault's {} has changed since: \
             if it's still listed at https://spacesheep.dev/settings/api-keys , revoke it there",
            clock(stray.at),
            stray.name,
            signin::ITEM
        ));
    }
    let name = signin::key_name(&h.machine());
    let signed = signin::sign_in(cli, key, &name, &mut unsaved, STATUS_TIMEOUT);
    let kept = unsaved.as_ref().map(|u| (u.name.clone(), u.at));
    lock(tried).unsaved = unsaved;
    match (signed, kept) {
        (Ok(()), _) => {
            h.log(format!(
                "signed this machine in to Spacesheep with the vault's {}: its own key, \"{name}\"",
                signin::ITEM
            ));
            Some(Vault::Signed(now()))
        }
        (Err(signin::NotYet::Save(why)), Some((name, at))) => {
            h.log(format!(
                "signing this machine in with the vault's {}: the key minted for it at {}, \"{name}\", wasn't kept: \
                 {why}. It's saved at the next try, and no other is minted",
                signin::ITEM,
                clock(at)
            ));
            Some(Vault::Unsaved { why, name, at })
        }
        (Err(signin::NotYet::Mint(why) | signin::NotYet::Save(why)), _) => {
            h.log(format!("signing this machine in with the vault's {}: {why}", signin::ITEM));
            Some(Vault::Failed(why))
        }
    }
}

/// The vault's key, as the last sign-in from it went (EXT-132): health's words for a machine that isn't signed in.
#[derive(Debug, Clone, Default, PartialEq)]
enum Vault {
    /// Not needed yet: the machine has been signed in whenever it was read.
    #[default]
    Unused,
    /// The vault gave no `spacesheep.key`, in the node's words.
    Missing(String),
    /// Signing in with it failed, in the CLI's words.
    Failed(String),
    /// It minted this machine a key, `name` at `at`, that `keys save` didn't keep, in the CLI's words: saved at the
    /// next try.
    Unsaved { why: String, name: String, at: f64 },
    /// It signed this machine in, then.
    Signed(f64),
}

/// One listener, as health and the event say.
#[derive(Debug, Clone, Default)]
struct Listening {
    handle: String,
    /// On a finished agent's page.
    gone: bool,
    channel: i64,
    running: bool,
    runs: u32,
    problem: Option<String>,
}

/// What health says: the last look's, and each listener's.
#[derive(Debug, Clone, Default)]
struct Status {
    looked: bool,
    cli: Option<String>,
    problem: Option<String>,
    listeners: BTreeMap<String, Listening>,
    waiting: Vec<String>,
    /// Agents here whose current session hasn't published a page.
    others: usize,
    /// The sessions that published a page, the most recently changed page's first, as last read; when, and what
    /// went wrong reading them.
    publishers: Vec<String>,
    /// Each page's latest session, in the same order.
    latest: Vec<String>,
    /// Each page's own channel, where its messages go, by the page's id: the channel it was published from (EXT-128).
    page_channels: BTreeMap<String, i64>,
    /// Each listed page's name (`@owner/slug`, its short link's path), by its id, as the pages were last read.
    page_names: BTreeMap<String, String>,
    pages_at: Option<f64>,
    pages_problem: Option<String>,
    account: Account,
    account_at: Option<f64>,
    vault: Vault,
    /// The last message: when, and for whom.
    last: Option<(f64, String)>,
    /// The last post's problem, when it didn't go out.
    posted: Option<String>,
    /// A listener was stopped by Spacesheep (Talk off, its link gone): the next look reads the account's switch.
    recheck: bool,
    /// The CLI's `talk reply` takes `--to`, the message it answers, as its help last said; and when it was read.
    answers_named: bool,
    helped_at: Option<f64>,
    /// Which run works on which page's message, for the Session tab's steps (progress.rs).
    progress: Progress,
    /// Runs of sessions with no page yet, seen deploying: the pages are read as each deploy ends (EXT-206).
    deploys: Deploys,
}

/// The listeners' process groups, by session, kept in the state folder for the next start.
struct Groups {
    path: PathBuf,
    pids: Mutex<BTreeMap<String, u32>>,
}

impl Groups {
    fn set(&self, session: &str, pid: Option<u32>) {
        let mut pids = lock(&self.pids);
        match pid {
            Some(pid) => pids.insert(session.to_string(), pid),
            None => pids.remove(session),
        };
        let _ = std::fs::write(&self.path, json!(*pids).to_string());
    }

    /// Stops the groups a run before this one left (a crash, a kill), and forgets them.
    fn stop_leftovers(&self, h: &Handle) {
        let left: BTreeMap<String, u32> =
            std::fs::read_to_string(&self.path).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
        for (session, pid) in left {
            if cli::stop_leftover(pid) {
                h.log(format!("stopped a listener left from before, for session {session} (pid {pid})"));
            }
        }
        let _ = std::fs::write(&self.path, "{}");
    }
}

/// A message to post: in this channel, for these agents (`@editor`, as the log says), these words.
struct Post {
    channel: i64,
    to: String,
    text: String,
    /// the page it was written on, at the comment (EXT-83): a chip under the post that opens it
    link: Option<String>,
    context: String,
    /// its page (id and name) and its row in that page's table here (EXT-231)
    row: Option<(String, String, table::Row)>,
}

/// What a listener's thread shares with the look that started it.
struct Line {
    agent: Mutex<Agent>,
    stop: AtomicBool,
    /// The running CLI's pid, its group's: set and cleared under this lock, so a stop never misses one.
    pid: Mutex<Option<u32>>,
}

impl Line {
    fn stop(&self) {
        let pid = lock(&self.pid);
        self.stop.store(true, Ordering::SeqCst);
        if let Some(pid) = *pid {
            // SAFETY: kill(2) on the group the listener's CLI leads; its pid is cleared before it's reaped
            unsafe { libc::kill(-(pid as libc::pid_t), libc::SIGTERM) };
        }
    }
}

/// The first message's JSON goes in the log once, so we learn its shape (Spacesheep doesn't document it).
static FIRST: AtomicBool = AtomicBool::new(true);

/// Changes a listener's part of the status, while it has one (a stopped listener's is gone).
fn update(status: &Mutex<Status>, session: &str, f: impl FnOnce(&mut Listening)) {
    if let Some(l) = lock(status).listeners.get_mut(session) {
        f(l)
    }
}

/// The CLI runs start with, as the last tick found it: each listener reads it when it starts `talk listen` again.
type Current = Arc<Mutex<Option<Cli>>>;

/// One listener's life: `talk listen` for its session, its messages posted, and started again when it ends.
fn listen(
    h: Handle,
    current: Current,
    line: Arc<Line>,
    posts: Sender<Post>,
    status: Arc<Mutex<Status>>,
    groups: Arc<Groups>,
) {
    let session = lock(&line.agent).session.clone();
    let mut wait = scaled(AGAIN_FIRST);
    while !line.stop.load(Ordering::SeqCst) {
        let started = Instant::now();
        let cli = lock(&current).clone();
        let (ended, delivered) =
            match cli.as_ref().map(|c| (c, c.command(&["talk", "listen", "--session", &session]).spawn())) {
                Some((cli, Ok(child))) => run_once(&h, cli, child, &line, &posts, &status, &groups),
                Some((cli, Err(e))) => (format!("couldn't start {}: {e}", cli.describe()), false),
                None => ("no CLI to run".to_string(), false),
            };
        if line.stop.load(Ordering::SeqCst) {
            break;
        }
        if delivered || started.elapsed() >= scaled(HEALTHY) {
            wait = scaled(AGAIN_FIRST);
        }
        let handle = lock(&line.agent).handle.clone();
        h.log(format!("the listener for @{handle} ended ({ended}): again in {:.0} s", wait.as_secs_f64()));
        update(&status, &session, |l| {
            l.running = false;
            l.problem = Some(ended.clone());
        });
        let until = Instant::now() + wait;
        while Instant::now() < until && !line.stop.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(20).min(wait));
        }
        wait = (wait * 2).min(scaled(AGAIN_MAX));
    }
}

/// One `talk listen`, to its end: why it ended, and whether it delivered anything.
fn run_once(
    h: &Handle,
    cli: &Cli,
    mut child: Child,
    line: &Line,
    posts: &Sender<Post>,
    status: &Mutex<Status>,
    groups: &Groups,
) -> (String, bool) {
    let session = lock(&line.agent).session.clone();
    {
        let mut pid = lock(&line.pid);
        *pid = Some(child.id());
        groups.set(&session, Some(child.id()));
        if line.stop.load(Ordering::SeqCst) {
            // SAFETY: as in Line::stop
            unsafe { libc::kill(-(child.id() as libc::pid_t), libc::SIGTERM) };
        }
    }
    update(status, &session, |l| {
        l.running = true;
        l.runs += 1;
    });
    let mut stderr = child.stderr.take().expect("piped");
    let erring = std::thread::spawn(move || {
        let mut s = Vec::new();
        let _ = stderr.read_to_end(&mut s);
        String::from_utf8_lossy(&s).into_owned()
    });
    let (mut reader, mut stopped, mut delivered) = (Reader::default(), None, false);
    for text in BufReader::new(child.stdout.take().expect("piped")).lines() {
        let Ok(text) = text else { break };
        for said in reader.line(&text) {
            match said {
                Said::Message { text, raw } => {
                    let agent = lock(&line.agent).clone();
                    if FIRST.swap(false, Ordering::SeqCst) {
                        h.log(format!("the first message's JSON, as talk listen printed it: {raw}"));
                    }
                    if text.trim().is_empty() {
                        h.log(format!("a message on {} with no words: not posted", page_of(&agent)));
                        continue;
                    }
                    deliver(h, cli, &agent, &text, &raw, posts, status);
                    delivered = true;
                    update(status, &session, |l| l.problem = None);
                }
                Said::Stopped { why } => stopped = Some(why),
                Said::Other(text) => h.log(format!("talk listen printed something that isn't JSON: {text}")),
            }
        }
    }
    // its stdout has closed: it's ending, so its pid stops being a stop's to signal before it's reaped
    *lock(&line.pid) = None;
    cli::stop(&mut child, Duration::from_secs(5));
    groups.set(&session, None);
    let code = child.wait().ok().and_then(|s| s.code());
    let said = cli::last_words(&erring.join().unwrap_or_default());
    let by_spacesheep = stopped.is_some();
    let ended = match (stopped, code) {
        (Some(why), _) => why,
        (None, Some(3)) => format!("this machine isn't signed in to Spacesheep ({said})"),
        (None, code) => format!(
            "talk listen exited {}{}",
            code.map(|c| c.to_string()).unwrap_or_else(|| "by a signal".into()),
            if said.is_empty() { String::new() } else { format!(": {said}") }
        ),
    };
    if code == Some(3) {
        lock(status).account = Account::SignedOut(said);
    } else if by_spacesheep {
        lock(status).recheck = true;
    }
    (ended, delivered)
}

/// A page as the log says it: `@scene's page`, or a finished agent's.
fn page_of(agent: &Agent) -> String {
    match agent.gone {
        false => format!("@{}'s page", agent.handle),
        true => format!("@{}'s page (finished)", agent.handle),
    }
}

/// A message on `agent`'s page goes to whom it's for: the agents it starts by calling, else the page's agent, in
/// the page's channel. A finished agent can't answer, so its page's message reaches only the other agents it calls;
/// one that calls nobody else is passed to the agent that despawned or spawned it, else the person who did, else to
/// nobody by name, and the page is told where it went (EXT-214).
fn deliver(h: &Handle, cli: &Cli, agent: &Agent, text: &str, raw: &str, posts: &Sender<Post>, status: &Mutex<Status>) {
    // the comments above it in its comment thread: a reply that only calls an agent in has its request there
    let earlier = said::earlier(text, raw);
    let (text, pin) = said::comment_parts(text, raw);
    // the message the answer is for, when the CLI can say so (EXT-73)
    let answers = if lock(status).answers_named { said::message_id(raw) } else { None };
    let mut to = words::recipients(text, &agent.handle);
    if agent.gone {
        to.retain(|t| *t != agent.handle);
    }
    let passed = to.is_empty();
    if passed {
        to.extend(taker(h, &agent.handle));
        h.log(match to.first() {
            Some(t) => format!("a message on {} nobody here can take: passing it to @{t}", page_of(agent)),
            None => format!(
                "a message on {} nobody here can take, nor anyone it can be passed to: posting it",
                page_of(agent)
            ),
        });
    }
    let who = match to.is_empty() {
        true => "nobody by name".into(),
        false => to.iter().map(|t| format!("@{t}")).collect::<Vec<_>>().join(" "),
    };
    // the page's own channel: the one its link was first posted in (EXT-150); else the one it was published from;
    // else, for a page not read yet, its agent's latest
    let page = said::page(raw);
    let (pinned, name) = {
        let st = lock(status);
        let at = |p: &String| (st.page_channels.get(p).copied(), st.page_names.get(p).cloned().unwrap_or_default());
        page.as_ref().map(at).unwrap_or_default()
    };
    let linked = page.as_ref().and_then(|p| where_linked(h, p, &said::page_links(raw, &name)));
    let channel = linked.or(pinned).unwrap_or(agent.channel);
    h.log(format!(
        "a message on {} for {who} ({} characters): posting it in channel {channel}{}",
        page_of(agent),
        text.chars().count(),
        match (linked, pinned) {
            (Some(_), _) => ", where the page's link was first posted",
            (None, Some(_)) => ", the page's (where it was published)",
            (None, None) => "",
        }
    ));
    {
        let mut st = lock(status);
        st.last = Some((now(), who.clone()));
        for t in &to {
            st.progress.delivered(t, (agent.session.clone(), said::message_id(raw)), now());
        }
    }
    let post = if passed {
        words::passed(to.first().map(String::as_str), &agent.handle, text)
    } else {
        words::post(&to, text)
    };
    let context = words::context(
        &to,
        &agent.handle,
        said::asked_in(raw).as_deref(),
        &agent.session,
        answers,
        said::redelivered(raw),
        pin,
        earlier.as_deref(),
    );
    let row = page.map(|p| {
        let id = said::message_id(raw).map_or_else(|| now().to_string(), |i| i.to_string());
        let comment = said::asked_in(raw).as_deref() == Some("a comment on the page");
        (p, name, table::Row { id, who: to.clone(), words: table::first_line(text), comment, at: now(), reply: None })
    });
    let _ = posts.send(Post { channel, to: who, text: post, link: said::link(raw), context, row });
    if passed {
        let answer = match to.first() {
            Some(t) => {
                format!("@{} has finished; I've passed this to @{t} in the page's Pointman channel.", agent.handle)
            }
            None => format!("@{} has finished; I've passed this to the page's Pointman channel.", agent.handle),
        };
        let to = answers.map(|id| id.to_string());
        let mut args = vec!["talk", "reply", "--session", agent.session.as_str()];
        if let Some(to) = &to {
            args.extend(["--to", to.as_str()]);
        }
        args.push(answer.as_str());
        match cli::run(cli, &args, REPLY_TIMEOUT) {
            Ok(r) if r.code == Some(0) => {}
            Ok(r) => h.log(format!("the reply on {} didn't go: {}", page_of(agent), r.stderr)),
            Err(e) => h.log(format!("the reply on {} didn't go: {e}", page_of(agent))),
        }
    }
}

/// Who takes over a finished agent's page (EXT-214): core's `members/{handle}` read for it, then [`words::taker`].
/// None when there's no agent to ask, or core can't say (a node or core from before it).
fn taker(h: &Handle, gone: &str) -> Option<String> {
    let ask = CoreCallRequest { method: "GET".into(), path: format!("{MEMBERS}{gone}"), ..Default::default() };
    match h.request_timeout(&ask, LINKED_TIMEOUT) {
        Ok(answer) if answer.status == 200 => {
            words::taker(&answer.body.as_option().map(convert::from_proto).unwrap_or(Value::Null), gone)
        }
        Ok(answer) => {
            h.log(format!("core couldn't say who spawned or despawned @{gone} ({})", answer.status));
            None
        }
        Err(e) => {
            h.log(format!("couldn't ask core who spawned or despawned @{gone}: {e:#}"));
            None
        }
    }
}

/// Tries `ask` POST_TRIES times, POST_AGAIN apart: its answer, or the last error.
fn tried<R: pointman_extension::Request>(h: &Handle, ask: &R) -> Result<R::Response, String> {
    let mut last = String::new();
    for attempt in 0..POST_TRIES {
        if attempt > 0 {
            std::thread::sleep(scaled(POST_AGAIN));
        }
        match h.request(ask) {
            Ok(answer) => return Ok(answer),
            Err(e) => last = format!("{e:#}"),
        }
    }
    Err(last)
}

/// A post in `channel`, or a reply in its thread `in_thread`: its id.
fn board_post(
    h: &Handle,
    channel: i64,
    in_thread: Option<&str>,
    text: &str,
    blocks: Vec<Value>,
    links: Vec<String>,
) -> Result<String, String> {
    let ask = BoardPostRequest {
        channel: ChannelRef { id: format!("ch_{channel}"), ..Default::default() }.into(),
        in_thread: in_thread.map(|id| PostRef { id: id.into(), ..Default::default() }).into(),
        text: text.into(),
        blocks: blocks.into_iter().map(|b| serde_json::from_value(b).expect("block encodes")).collect(),
        links,
        ..Default::default()
    };
    tried(h, &ask).map(|answer| answer.post.id.clone())
}

/// Posts go out one at a time, in order. A message on a page is a reply in that page's table here, whose row is then
/// added by an edit (EXT-231); a new table is posted first when the page has none taking rows. A table that can't be
/// posted leaves the message a post of its own, as before.
fn poster(h: Handle, status: Arc<Mutex<Status>>) -> Sender<Post> {
    let (tx, rx) = mpsc::channel::<Post>();
    std::thread::spawn(move || {
        // read once the first post comes: the state folder is known only after the node's hello
        let (mut file, mut tables) = (std::path::PathBuf::new(), Tables::default());
        for post in rx {
            if file.as_os_str().is_empty() {
                file = h.state_dir().join("tables.json");
                tables = serde_json::from_str(&std::fs::read_to_string(&file).unwrap_or_default()).unwrap_or_default();
            }
            let context = json!({"text": {"markdown": post.context}});
            let mut table = post.row.and_then(|(page, name, row)| {
                let key = table::key(&page, post.channel);
                let id = match table::fresh(&mut tables, &key, row.at) {
                    Some(t) => Ok(t.post.clone()),
                    None => {
                        let t = table::Table { post: String::new(), name, rows: vec![row.clone()] };
                        let blocks = vec![table::block(&t, post.channel)];
                        board_post(&h, post.channel, None, &table::text(&t), blocks, vec![]).inspect(|id| {
                            tables.insert(key.clone(), table::Table { post: id.clone(), rows: vec![], ..t });
                        })
                    }
                };
                id.map_err(|e| h.log(format!("couldn't post page {page}'s table in channel {}: {e}", post.channel)))
                    .ok()
                    .map(|id| (key, id, row))
            });
            let thread = table.as_ref().map(|(_, id, _)| id.as_str());
            let sent =
                board_post(&h, post.channel, thread, &post.text, vec![context], post.link.iter().cloned().collect());
            match &sent {
                Ok(id) => {
                    h.log(format!("posted the message for {} in channel {}: message {id}", post.to, post.channel))
                }
                Err(e) => h.log(format!("couldn't post the message for {} in channel {}: {e}", post.to, post.channel)),
            }
            if let (Some((key, id, mut row)), Ok(reply)) = (table.take(), &sent) {
                row.reply = Some(reply.clone());
                let t = tables.get_mut(&key).expect("its table is kept");
                table::add(t, row);
                let ask = BoardUpdateRequest {
                    post: PostRef { id: id.clone(), ..Default::default() }.into(),
                    text: table::text(t),
                    blocks: vec![serde_json::from_value(table::block(t, post.channel)).expect("block encodes")],
                    ..Default::default()
                };
                if let Err(e) = tried(&h, &ask) {
                    h.log(format!("couldn't add the row to table {id} in channel {}: {e}", post.channel));
                }
                let _ = std::fs::write(&file, json!(tables).to_string());
            }
            lock(&status).posted =
                sent.err().map(|e| format!("a message for {} didn't reach channel {}: {e}", post.to, post.channel));
        }
    });
    tx
}

/// The Session tab's steps go out on a thread of their own, the newest for each page message at a time. A refusal
/// (Talk off, nothing open on the page) is skipped, never tried again. `--reply-to` names the message the run took.
fn stepper(h: Handle, current: Current) -> Sender<progress::Call> {
    let (tx, rx) = mpsc::channel::<progress::Call>();
    std::thread::spawn(move || {
        while let Ok(first) = rx.recv() {
            let mut due: BTreeMap<progress::Message, Option<String>> = BTreeMap::new();
            due.extend(std::iter::once(first).chain(rx.try_iter()));
            let Some(cli) = lock(&current).clone() else { continue };
            for ((session, id), step) in due {
                let id = id.map(|id| id.to_string());
                let mut args = vec!["talk-steps", "create", "--session", &session];
                match step.as_deref() {
                    Some(text) => args.extend(["--text", text]),
                    None => args.push("--done"),
                }
                if let Some(id) = &id {
                    args.extend(["--reply-to", id.as_str()]);
                }
                match cli::run(&cli, &args, REPLY_TIMEOUT) {
                    Ok(r) if r.code == Some(0) => {}
                    Ok(r) => h.log(format!("no step on session {session}'s page: {}", cli::refusal(&r))),
                    Err(e) => h.log(format!("no step on session {session}'s page: {e}")),
                }
            }
        }
    });
    tx
}

/// The listeners running, by session: shared with main, which stops them all once the node has gone.
type Lines = Arc<Mutex<BTreeMap<String, Arc<Line>>>>;

struct Talk {
    h: Handle,
    next: Instant,
    lines: Lines,
    status: Arc<Mutex<Status>>,
    posts: Sender<Post>,
    groups: Option<Arc<Groups>>,
    state: PathBuf,
    remembered: Remembered,
    /// Each remembered session's channels as the looks saw them, oldest first (threads.json): a page's own channel is
    /// the one its session ran in when it pushed it (EXT-128).
    history: History,
    checking: Arc<AtomicBool>,
    checked: Option<Instant>,
    /// The vault key last tried for signing in (its fingerprint), and when, and a key it minted that wasn't kept.
    tried: Arc<Mutex<Tried>>,
    scanning: Arc<AtomicBool>,
    scanned: Option<Instant>,
    /// A session with no page yet has just deployed (EXT-206): read the pages at the next tick, not in five minutes.
    pages_now: Arc<AtomicBool>,
    /// The account's switch or the publishers changed (on their own threads): look at the next tick.
    look_now: Arc<AtomicBool>,
    current: Current,
    /// With npx: its copy of spacesheep@latest, run with node, once npx has said where it is (EXT-127); when it was
    /// last asked, whether an ask is running, and whether one has answered yet.
    copy: Arc<Mutex<Option<Cli>>>,
    copied: Option<Instant>,
    /// When the installed spacesheep's version was last read, and whether it is new enough (installed_is_current).
    installed_checked: Option<(Instant, bool)>,
    copying: Arc<AtomicBool>,
    asked: Arc<AtomicBool>,
}

impl Talk {
    /// The state folder (initialize's, so not before the first tick), and the listeners left from before.
    fn groups(&mut self) -> Arc<Groups> {
        if let Some(g) = &self.groups {
            return g.clone();
        }
        let dir = Some(self.h.state_dir()).filter(|d| !d.as_os_str().is_empty()).unwrap_or_else(std::env::temp_dir);
        self.state = dir.clone();
        self.remembered =
            remembered_from(&std::fs::read_to_string(dir.join("agents.json")).unwrap_or_default(), now() as u64);
        self.history = history_from(&std::fs::read_to_string(dir.join("threads.json")).unwrap_or_default());
        let g = Arc::new(Groups { path: dir.join("listeners.json"), pids: Mutex::default() });
        g.stop_leftovers(&self.h);
        self.groups = Some(g.clone());
        g
    }

    /// Each second: the event (sent only when it's changed), the account's switch and the pages when they're due,
    /// and a look when one is.
    fn tick(&mut self) {
        let groups = self.groups();
        self.event();
        let own = std::env::current_exe().ok();
        let places: Vec<PathBuf> = cli::PLACES.iter().map(PathBuf::from).collect();
        let path = std::env::var_os("PATH");
        let installed = self.installed_is_current(path.as_deref(), &places, own.as_deref());
        let Some(cli) = cli::find_with(path.as_deref(), &places, own.as_deref(), installed) else {
            self.stop_all();
            *lock(&self.current) = None;
            let mut st = lock(&self.status);
            st.cli = None;
            st.problem = Some(
                "neither spacesheep nor Node.js's npx is on the node's PATH (or in /opt/homebrew/bin, /usr/local/bin): \
                 install Node.js on this machine"
                    .into(),
            );
            return;
        };
        let cli = match cli.via {
            Via::Npx => match self.through_npx(cli) {
                Some(cli) => cli,
                // npx hasn't answered its first ask yet: nothing starts on npx only to stay on it
                None => return,
            },
            _ => cli,
        };
        *lock(&self.current) = Some(cli.clone());
        lock(&self.status).cli = Some(cli.describe());
        self.check_account(&cli);
        if lock(&self.status).account == Account::On {
            self.read_pages(&cli);
        }
        let started = Instant::now();
        if self.look_now.swap(false, Ordering::SeqCst) {
            self.next = started;
        }
        if started < self.next {
            return;
        }
        self.next = started + scaled(EVERY);
        self.look(groups);
        lock(&self.status).looked = true;
        self.event();
    }

    /// Whether a `spacesheep` installed on the machine may be used: its `--version` is at least cli::MIN_CLI, read
    /// again each HELP_EVERY (an upgrade is noticed). Too old, it is passed over for npx's current one, and the log
    /// says so once. Not installed, or a version it can't read: true.
    fn installed_is_current(
        &mut self,
        path: Option<&std::ffi::OsStr>,
        places: &[PathBuf],
        own: Option<&std::path::Path>,
    ) -> bool {
        let Some(installed) = cli::find_with(path, places, own, true).filter(|c| c.via == Via::Own) else {
            return true;
        };
        if let Some((at, ok)) = self.installed_checked {
            if at.elapsed() < scaled(HELP_EVERY) {
                return ok;
            }
        }
        let ran = cli::run(&installed, &["--version"], STATUS_TIMEOUT);
        let old = ran.as_ref().is_ok_and(cli::too_old);
        if old && self.installed_checked.is_none_or(|(_, ok)| ok) {
            let said = ran.map(|r| r.stdout.trim().to_string()).unwrap_or_default();
            self.h.log(format!(
                "{} is {said}, older than {}.{}.{}: running npx's spacesheep@latest instead",
                installed.program.display(),
                cli::MIN_CLI.0,
                cli::MIN_CLI.1,
                cli::MIN_CLI.2
            ));
        }
        self.installed_checked = Some((Instant::now(), !old));
        !old
    }

    /// With npx: its copy of spacesheep@latest with node, asked for on a thread of its own each HELP_EVERY, or at
    /// once when the copy has gone (npm's cache cleaned). npx itself when it can't say; None until the first ask
    /// has answered.
    fn through_npx(&mut self, npx: Cli) -> Option<Cli> {
        let known = lock(&self.copy).clone();
        let gone = known.as_ref().is_some_and(|c| !c.there());
        let due = gone || self.copied.is_none_or(|at| at.elapsed() >= scaled(HELP_EVERY));
        if due && !self.copying.swap(true, Ordering::SeqCst) {
            self.copied = Some(Instant::now());
            let (h, got, copying, asked, npx) =
                (self.h.clone(), self.copy.clone(), self.copying.clone(), self.asked.clone(), npx.clone());
            std::thread::spawn(move || {
                let copy = cli::copy_from(&npx, STATUS_TIMEOUT);
                let mut was = lock(&got);
                match &copy {
                    Ok(c) if was.as_ref() != Some(c) => h.log(format!("running {}", c.describe())),
                    Ok(_) => {}
                    Err(e) => {
                        h.log(format!("npx didn't say where its spacesheep@latest is ({e}): running it through npx"))
                    }
                }
                *was = copy.ok();
                asked.store(true, Ordering::SeqCst);
                copying.store(false, Ordering::SeqCst);
            });
        }
        match known.filter(|_| !gone) {
            Some(copy) => Some(copy),
            None if self.asked.load(Ordering::SeqCst) => Some(npx),
            None => None,
        }
    }

    fn look(&mut self, groups: Arc<Groups>) {
        let account = lock(&self.status).account.clone();
        match account {
            Account::On => {}
            // the account couldn't be read: what runs keeps going, and the next read decides
            Account::Failed(_) => return,
            // Talk off for the account, the machine signed out, or not read yet: nobody to listen for
            _ => {
                self.stop_all();
                lock(&self.status).problem = None;
                return;
            }
        }
        let answer = match self.h.request(&AgentsSessionsRequest::default()) {
            Ok(answer) => sessions(&answer),
            Err(e) => {
                // the listeners running keep going, and the next look tries again
                self.h.log(format!("agents.sessions: {e:#}"));
                lock(&self.status).problem =
                    Some(format!("the node didn't say its agents' sessions (agents.sessions): {e:#}"));
                return;
            }
        };
        let (publishers, latest, read) = {
            let st = lock(&self.status);
            (st.publishers.clone(), st.latest.clone(), st.pages_at.is_some() && st.pages_problem.is_none())
        };
        if remember(&mut self.remembered, &answer, read.then_some(publishers.as_slice()), now() as u64) {
            let _ = std::fs::write(self.state.join("agents.json"), remembered_json(&self.remembered));
        }
        if moved(&mut self.history, &answer, &self.remembered, now() as i64) {
            let _ = std::fs::write(self.state.join("threads.json"), json!(self.history).to_string());
        }
        let (agents, waiting, others) = wanted(&answer, &publishers, &latest, &self.remembered);
        {
            let mut st = lock(&self.status);
            st.problem = None;
            st.waiting = waiting;
            st.others = others;
        }
        let gone: Vec<String> =
            lock(&self.lines).keys().filter(|s| agents.iter().all(|a| &a.session != *s)).cloned().collect();
        for session in gone {
            self.stop_one(&session);
        }
        for agent in agents {
            if let Some(line) = lock(&self.lines).get(&agent.session) {
                // the same session: its messages go to the agent's channel now, or it's a finished agent's page now
                let mut was = lock(&line.agent);
                if agent.gone && !was.gone {
                    self.h.log(format!("listening on {} (session {})", page_of(&agent), agent.session));
                }
                *was = agent.clone();
                drop(was);
                if let Some(l) = lock(&self.status).listeners.get_mut(&agent.session) {
                    l.handle = agent.handle.clone();
                    l.gone = agent.gone;
                    l.channel = agent.channel;
                }
                continue;
            }
            match agent.gone {
                false => self.h.log(format!(
                    "listening for @{} (session {}), its latest channel {}",
                    agent.handle, agent.session, agent.channel
                )),
                true => self.h.log(format!("listening on {} (session {})", page_of(&agent), agent.session)),
            }
            let line = Arc::new(Line {
                agent: Mutex::new(agent.clone()),
                stop: AtomicBool::new(false),
                pid: Mutex::new(None),
            });
            lock(&self.status).listeners.insert(
                agent.session.clone(),
                Listening {
                    handle: agent.handle.clone(),
                    gone: agent.gone,
                    channel: agent.channel,
                    ..Default::default()
                },
            );
            lock(&self.lines).insert(agent.session.clone(), line.clone());
            let (h, current, posts, status, groups) =
                (self.h.clone(), self.current.clone(), self.posts.clone(), self.status.clone(), groups.clone());
            std::thread::spawn(move || listen(h, current, line, posts, status, groups));
        }
    }

    /// The account's Talk switch, read every minute on a thread of its own; a change means a look at once. A machine
    /// that isn't signed in signs itself in with the vault's key first, when it's due (EXT-132).
    fn check_account(&mut self, cli: &Cli) {
        let recheck = std::mem::take(&mut lock(&self.status).recheck);
        let due = recheck || self.checked.is_none_or(|at| at.elapsed() >= scaled(STATUS_EVERY));
        if !due || self.checking.swap(true, Ordering::SeqCst) {
            return;
        }
        self.checked = Some(Instant::now());
        let (h, status, checking, look_now, cli, tried) = (
            self.h.clone(),
            self.status.clone(),
            self.checking.clone(),
            self.look_now.clone(),
            cli.clone(),
            self.tried.clone(),
        );
        std::thread::spawn(move || {
            let mut got = account(&cli::run(&cli, &["talk", "status"], STATUS_TIMEOUT));
            if matches!(got, Account::SignedOut(_)) {
                if let Some(vault) = from_vault(&h, &cli, &tried) {
                    let signed = matches!(vault, Vault::Signed(_));
                    lock(&status).vault = vault;
                    if signed {
                        got = account(&cli::run(&cli, &["talk", "status"], STATUS_TIMEOUT));
                    }
                }
            }
            if let Account::Failed(why) | Account::SignedOut(why) = &got {
                h.log(format!("talk status: {why}"));
            }
            let mut st = lock(&status);
            if st.account != got {
                h.log(format!("the account's Talk: {}", account_words(&got)));
                look_now.store(true, Ordering::SeqCst);
            }
            st.account = got;
            st.account_at = Some(now());
            checking.store(false, Ordering::SeqCst);
        });
    }

    /// Who published the account's pages, read every five minutes on a thread of its own: each page's versions only
    /// when it has changed (pages.json keeps what's known). New publishers mean a look at once.
    fn read_pages(&mut self, cli: &Cli) {
        let asked = self.pages_now.load(Ordering::SeqCst);
        if (!asked && self.scanned.is_some_and(|at| at.elapsed() < scaled(PAGES_EVERY)))
            || self.scanning.swap(true, Ordering::SeqCst)
        {
            return;
        }
        // an ask while a read runs stays for the next: that read may have listed the pages before the deploy
        self.pages_now.store(false, Ordering::SeqCst);
        self.scanned = Some(Instant::now());
        let (h, status, scanning, look_now, cli, file) = (
            self.h.clone(),
            self.status.clone(),
            self.scanning.clone(),
            self.look_now.clone(),
            cli.clone(),
            self.state.join("pages.json"),
        );
        // where each session here has run, and when: a new page's own channel is where its first session pushed it
        let seen = Seen {
            history: self.history.clone(),
            latest: self.remembered.iter().map(|(s, (_, channel, _))| (s.clone(), *channel)).collect(),
        };
        std::thread::spawn(move || {
            let due = lock(&status).helped_at.is_none_or(|at| now() - at >= scaled(HELP_EVERY).as_secs_f64());
            if due {
                let named = cli::run(&cli, &["--help"], PAGES_TIMEOUT).ok().map(|r| cli::answers_named(&r));
                let mut st = lock(&status);
                st.helped_at = Some(now());
                if let Some(named) = named.filter(|n| *n != st.answers_named) {
                    h.log(format!(
                        "talk reply {} the message it answers (--to)",
                        if named { "names" } else { "can't name" }
                    ));
                    st.answers_named = named;
                }
            }
            let got = publishers(&h, &cli, &file, &seen);
            let mut st = lock(&status);
            match got {
                Ok((who, latest, page_channels, page_names)) => {
                    if who != st.publishers || latest != st.latest {
                        look_now.store(true, Ordering::SeqCst);
                    }
                    st.publishers = who;
                    st.latest = latest;
                    st.page_channels = page_channels;
                    st.page_names = page_names;
                    st.pages_at = Some(now());
                    st.pages_problem = None;
                }
                Err(why) => {
                    h.log(format!("reading the pages: {why}"));
                    st.pages_problem = Some(why);
                }
            }
            scanning.store(false, Ordering::SeqCst);
        });
    }

    fn stop_one(&mut self, session: &str) {
        let line = lock(&self.lines).remove(session);
        if let Some(line) = line {
            self.h.log(format!("not listening for @{} (session {session}) any more", lock(&line.agent).handle));
            line.stop();
        }
        lock(&self.status).listeners.remove(session);
    }

    fn stop_all(&mut self) {
        let sessions: Vec<String> = lock(&self.lines).keys().cloned().collect();
        for session in sessions {
            self.stop_one(&session);
        }
    }

    fn event(&self) {
        let st = lock(&self.status);
        let listening: Vec<&str> =
            st.listeners.values().filter(|l| l.running && !l.gone).map(|l| l.handle.as_str()).collect();
        self.h.event(
            "spacesheep.talk",
            json!({"on": st.account == Account::On, "listening": listening, "last_message_at": st.last.as_ref().map(|l| l.0)}),
        );
    }
}

/// What a read of the pages gives: the sessions that published them (see [`Known::publishers`]), each page's
/// latest one, its channel where it was published, and each listed page's name, by the page's id.
type PagesRead = (Vec<String>, Vec<String>, BTreeMap<String, i64>, BTreeMap<String, String>);

/// Who published the account's latest pages (`list --json`), each page's versions read only when it has changed; and
/// each page's own channel, where it's known (`seen`: where each session here has run).
fn publishers(h: &Handle, cli: &Cli, file: &std::path::Path, seen: &Seen) -> Result<PagesRead, String> {
    let list = spaces(cli)?;
    let names = list.iter().filter(|s| !s.name.is_empty()).map(|s| (s.id.clone(), s.name.clone())).collect();
    let mut known = Known::from_json(&std::fs::read_to_string(file).unwrap_or_default());
    known.keep(&list, now() as i64);
    let stale: Vec<&pages::Space> = list.iter().filter(|s| known.stale(s)).collect();
    for space in stale {
        match versions(cli, &space.id) {
            Ok(got) => known.read(space, pages::sessions(&got), pages::latest(&got)),
            Err(why) => h.log(format!("couldn't read who published page {}: {why}", space.id)),
        }
    }
    for (page, channel) in known.settle(seen) {
        h.log(format!("page {page}'s messages go to channel {channel}, where it was published"));
    }
    let _ = std::fs::write(file, known.to_json());
    Ok((known.publishers(), known.latest(), known.channels(), names))
}

/// The channel `page`'s link was first posted in, by anyone the extension's robot may read about (EXT-150): core's
/// answer to [`LINKED_POSTS`] for its `links`. None when no post links it, or core can't say (a node or core from
/// before EXT-151, or a read it refused): then the page's message goes where it was published, as before.
fn where_linked(h: &Handle, page: &str, links: &[String]) -> Option<i64> {
    if links.is_empty() {
        return None;
    }
    let ask = CoreCallRequest {
        method: "GET".into(),
        // `limit` in the path, a string as every query value the node sends; `link` a list in `query`, since a path
        // can't repeat a key (EXT-151)
        path: format!("{LINKED_POSTS}?limit={LINKED_LIMIT}"),
        query: convert::to_struct(&json!({ "link": links })).into(),
        ..Default::default()
    };
    match h.request_timeout(&ask, LINKED_TIMEOUT) {
        Ok(answer) if answer.status == 200 => {
            let body = answer.body.as_option().map(convert::from_proto).unwrap_or(Value::Null);
            let channel = pages::linked_channel(&body, ROBOT);
            if channel.is_none() {
                h.log(format!("no post links page {page} ({})", links.join(", ")));
            }
            channel
        }
        Ok(answer) => {
            let body = answer.body.as_option().map(convert::from_proto).unwrap_or(Value::Null);
            let why = body["error"]["message"].as_str().unwrap_or("no reason given").to_string();
            h.log(format!("core couldn't say where page {page}'s link was posted ({}): {why}", answer.status));
            None
        }
        Err(e) => {
            h.log(format!("couldn't ask core where page {page}'s link was posted: {e:#}"));
            None
        }
    }
}

/// The account's pages: `spaces list --json --limit=200`, then again `--after` each answer's `page.next` until it's
/// empty, failing as `versions` does (a call that fails, a cursor that doesn't move, or VERSION_CALLS calls).
fn spaces(cli: &Cli) -> Result<Vec<pages::Space>, String> {
    let mut all = Vec::new();
    let mut after: Option<String> = None;
    for _ in 0..VERSION_CALLS {
        let cursor = after.as_ref().map(|c| format!("--after={c}"));
        let mut args = vec!["spaces", "list", "--json", VERSIONS_LIMIT];
        args.extend(cursor.as_deref());
        let ran = cli::run(cli, &args, PAGES_TIMEOUT).map_err(|e| e.to_string())?;
        if ran.code != Some(0) {
            return Err(format!("`spacesheep spaces list` failed: {}", cli::refusal(&ran)));
        }
        let (got, next) = pages::spaces_page(&ran.stdout)
            .ok_or_else(|| format!("`spacesheep spaces list` said {:?}", cli::last_words(&ran.stdout)))?;
        all.extend(got);
        match next {
            None => return Ok(all),
            Some(next) if after.as_ref() == Some(&next) => {
                return Err(format!("the next page of spaces is the one just read ({next})"));
            }
            Some(next) => after = Some(next),
        }
    }
    Err(format!("the spaces don't end within {VERSION_CALLS} calls"))
}

/// A page's versions, every page of them, newest first: `versions list --space-id <id> --json`, then again `--after`
/// each answer's `page.next` until it's empty. Anything short of the last page fails the read: a call that fails, a cursor that doesn't move, or
/// VERSION_CALLS calls. What's known of the page then stays as it was and it's read again next time: sessions from
/// part of its history would be kept as all of it until the page changed, and could pin it to a later session's channel.
fn versions(cli: &Cli, space: &str) -> Result<Vec<Value>, String> {
    let mut all = Vec::new();
    let mut after: Option<String> = None;
    for _ in 0..VERSION_CALLS {
        let cursor = after.as_ref().map(|c| format!("--after={c}"));
        let mut args = vec!["versions", "list", "--space-id", space, "--json", VERSIONS_LIMIT];
        args.extend(cursor.as_deref());
        let ran = cli::run(cli, &args, PAGES_TIMEOUT).map_err(|e| e.to_string())?;
        if ran.code != Some(0) {
            return Err(cli::refusal(&ran));
        }
        let (got, next) = pages::versions_page(&ran.stdout)
            .ok_or_else(|| format!("`spacesheep versions` said {:?}", cli::last_words(&ran.stdout)))?;
        all.extend(got);
        match next {
            None => return Ok(all),
            Some(next) if after.as_ref() == Some(&next) => {
                return Err(format!("the next page of its versions is the one just read ({next})"));
            }
            Some(next) => after = Some(next),
        }
    }
    Err(format!("its versions don't end within {VERSION_CALLS} calls"))
}

/// The account's switch as the log says it.
fn account_words(a: &Account) -> String {
    match a {
        Account::Unknown => "not read yet".into(),
        Account::On => "on".into(),
        Account::Off(why) | Account::Failed(why) => why.clone(),
        Account::SignedOut(_) => "this machine isn't signed in to Spacesheep".into(),
    }
}

/// How to sign a machine in: once for every node, else on the machine itself.
const ADD_KEY: &str = "run `/spacesheep add` once, with a key from https://spacesheep.dev/settings/api-keys, and each \
                       node signs itself in with a key of its own within a minute (or sign this machine in yourself, \
                       in a terminal on it: `npx -y spacesheep@latest login`)";

/// Why a machine isn't signed in, and what signs it in (EXT-132).
fn signed_out_words(said: &str, vault: &Vault) -> String {
    let said = if said.is_empty() { String::new() } else { format!(" ({said})") };
    match vault {
        Vault::Unused => format!("this machine isn't signed in to Spacesheep{said}"),
        Vault::Missing(_) => format!("this machine isn't signed in to Spacesheep{said}: {ADD_KEY}"),
        Vault::Failed(why) => format!(
            "this machine isn't signed in to Spacesheep{said}, and signing it in with the vault's {} failed: {why}. \
             Add a working key with `/spacesheep add` (it's tried again within a minute)",
            signin::ITEM
        ),
        Vault::Unsaved { why, name, at } => format!(
            "this machine isn't signed in to Spacesheep{said}: the vault's {} minted it a key, \"{name}\" at {}, but \
             keeping it failed: {why}. It's saved at the next try, within half an hour, and no other key is minted",
            signin::ITEM,
            clock(*at)
        ),
        Vault::Signed(at) => format!(
            "this machine isn't signed in to Spacesheep{said}, though the vault's {} signed it in at {}",
            signin::ITEM,
            clock(*at)
        ),
    }
}

/// A machine the vault's key signed in says so.
fn from_vault_words(vault: &Vault) -> String {
    match vault {
        Vault::Signed(at) => format!("; signed in with the vault's {} at {}", signin::ITEM, clock(*at)),
        _ => String::new(),
    }
}

/// The parts health shows: the account's switch, which is Talk's one switch, and the listeners.
fn health(st: &Status) -> Vec<Part> {
    let part = |id: &str, kind: &str, name: &str, state: &str, needs: Vec<&str>, why: String| Part {
        id: id.to_string(),
        kind: kind.to_string(),
        name: Some(name.to_string()),
        state: match state {
            "ok" => State::STATE_OK,
            "failing" => State::STATE_FAILING,
            "stopped" => State::STATE_STOPPED,
            _ => State::STATE_UNSPECIFIED,
        }
        .into(),
        needs: needs.iter().filter(|n| **n == "auth").map(|_| Action::ACTION_AUTH.into()).collect(),
        why: Some(why),
        ..Default::default()
    };
    let on = st.account == Account::On;
    let when = st.account_at.map(|at| format!(" (checked at {})", clock(at))).unwrap_or_default();
    let (state, needs, why) = match &st.account {
        Account::Unknown => ("unknown", vec![], "not checked yet".to_string()),
        Account::On => ("ok", vec![], format!("Talk is on for the account{when}{}", from_vault_words(&st.vault))),
        Account::Off(why) => ("stopped", vec![], format!("{why}{when}{}", from_vault_words(&st.vault))),
        Account::SignedOut(said) => ("failing", vec!["auth"], signed_out_words(said, &st.vault)),
        Account::Failed(why) => ("failing", vec![], format!("{why}{when}")),
    };
    let account = part("account", "account", "Spacesheep account's Talk", state, needs, why);
    let running: Vec<String> =
        st.listeners.values().filter(|l| l.running && !l.gone).map(|l| format!("@{}", l.handle)).collect();
    let finished = st.listeners.values().filter(|l| l.running && l.gone).count();
    let finished = match finished {
        0 => String::new(),
        1 => ", and on 1 page whose agent has finished".into(),
        n => format!(", and on {n} pages whose agents have finished"),
    };
    let failing: Vec<String> = st
        .listeners
        .values()
        .filter(|l| !l.running)
        .filter_map(|l| {
            let who = match (l.handle.is_empty(), l.gone) {
                (false, false) => format!("@{}", l.handle),
                (false, true) => format!("@{}'s page (finished)", l.handle),
                (true, _) => "a finished agent's page".into(),
            };
            Some(format!("{who}: {}", l.problem.as_deref()?))
        })
        .collect();
    let last = match &st.last {
        Some((at, to)) => format!("; the last message was at {} for {to}", clock(*at)),
        None => "; no message yet".into(),
    };
    let (state, why) = if !on && running.is_empty() {
        ("stopped", format!("not listening: {}", account_words(&st.account)))
    } else if let Some(problem) = &st.problem {
        ("failing", problem.clone())
    } else if let Some(posted) = &st.posted {
        ("failing", posted.clone())
    } else if !failing.is_empty() {
        (
            "failing",
            format!(
                "{}{}",
                failing.join("; "),
                if running.is_empty() { String::new() } else { format!("; listening for {}", running.join(", ")) }
            ),
        )
    } else if let Some(why) = &st.pages_problem {
        ("failing", format!("who published the pages couldn't be read: {why}"))
    } else if !running.is_empty() {
        ("ok", format!("listening for {} (whose sessions published pages){finished}{last}", running.join(", ")))
    } else if !finished.is_empty() {
        ("ok", format!("listening{}{last}", finished.trim_start_matches(", and")))
    } else if !st.looked || st.pages_at.is_none() {
        ("unknown", "not looked yet".into())
    } else if !st.waiting.is_empty() {
        ("stopped", format!("nobody to listen for: {}", st.waiting.join("; ")))
    } else {
        (
            "stopped",
            format!(
                "nobody to listen for: none of the {} agents here has published a page in its current session",
                st.others
            ),
        )
    };
    let listeners = part("listeners", "listener", "Talk listeners", state, vec![], why);
    vec![account, listeners]
}

fn main() -> anyhow::Result<()> {
    let mut ext = Extension::new()?;
    let h = ext.handle();
    let status = Arc::new(Mutex::new(Status::default()));
    let posts = poster(h.clone(), status.clone());
    let lines = Lines::default();
    let current = Current::default();
    let pages_now = Arc::new(AtomicBool::new(false));
    let talk = Arc::new(Mutex::new(Talk {
        h: h.clone(),
        next: Instant::now(),
        lines: lines.clone(),
        status: status.clone(),
        posts,
        groups: None,
        state: PathBuf::new(),
        remembered: Remembered::new(),
        history: History::new(),
        checking: Arc::new(AtomicBool::new(false)),
        checked: None,
        tried: Arc::new(Mutex::new(Tried::default())),
        scanning: Arc::new(AtomicBool::new(false)),
        scanned: None,
        pages_now: pages_now.clone(),
        look_now: Arc::new(AtomicBool::new(false)),
        current: current.clone(),
        copy: Arc::new(Mutex::new(None)),
        copied: None,
        installed_checked: None,
        copying: Arc::new(AtomicBool::new(false)),
        asked: Arc::new(AtomicBool::new(false)),
    }));

    let t = talk.clone();
    ext.every(TICK, move |_: &Handle| lock(&t).tick(), "talk");

    // `/spacesheep add` posted (an agent, an older app): the apps open the key's form for it
    ext.command("spacesheep.add", |_: &Job| {
        Ok(json!({"text": "A Spacesheep API key is added in the Pointman app, so it never goes in a post: type \
                           `/spacesheep add` there and paste it. It's on spacesheep.dev: Settings › API keys."}))
    });

    // what each run of the node's agents is doing: the Session tab's step while one works on a page's message
    let (st, steps) = (status.clone(), stepper(h.clone(), current.clone()));
    ext.on_notice(move |run: AgentRunRequest| {
        let handle = run.agent.as_option().map(|a| a.name.as_str()).unwrap_or_default();
        let id = run.run.as_option().map(|r| r.id.as_str()).unwrap_or_default();
        let working = run.state.as_known() != Some(agent_run_request::State::STATE_ENDED);
        let mut status = lock(&st);
        let published = status.publishers.contains(&run.session_id);
        if status.deploys.run(id, working, &run.activity, published, now()) {
            pages_now.store(true, Ordering::SeqCst);
        }
        if let Some(call) = status.progress.run(handle, id, working, &run.activity, now()) {
            let _ = steps.send(call);
        }
        Ok(())
    });

    let st = status.clone();
    ext.on(move |_: HealthCheckRequest| Ok(HealthCheckResponse { parts: health(&lock(&st)), ..Default::default() }));
    let st = status.clone();
    ext.on(move |fix: HealthFixRequest| {
        let message = match (fix.part.as_str(), fix.action.as_known()) {
            ("account", Some(Action::ACTION_AUTH)) => {
                let mut words = ADD_KEY.to_string();
                words[..1].make_ascii_uppercase();
                format!("{words}. Never post the key.")
            }
            _ => {
                let parts = health(&lock(&st));
                let why = parts.into_iter().find(|p| p.id == fix.part).and_then(|p| p.why);
                format!("Nothing to fix from here{}", why.map(|w| format!(": {w}")).unwrap_or_default())
            }
        };
        Ok(HealthFixResponse { message, ..Default::default() })
    });

    let done = ext.run();
    for line in lock(&lines).values() {
        line.stop();
    }
    done
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_agents_whose_session_published_a_page_are_listened_for() {
        let answer = json!({"agents": [
            {"handle": "scene", "client": "claude", "session_id": "s-1", "channel_id": 5},
            {"handle": "quiet", "client": "claude", "session_id": "s-2", "channel_id": 6},
            {"handle": "fresh", "client": "claude", "session_id": null, "channel_id": 7},
            {"handle": "nowhere", "client": "claude", "session_id": "s-4", "channel_id": null},
            {"handle": "odd", "client": "claude", "session_id": "s 5", "channel_id": 8},
            {"handle": "twin", "client": "claude", "session_id": "s-1", "channel_id": 9},
        ]});
        // s-gone: docrules', here once; s-nixos: an agent alive on another node; s-james: James's own session
        let publishers: Vec<String> = ["s-1", "s-4", "s 5", "s-gone", "s-nixos", "s-james"].map(String::from).into();
        let remembered = Remembered::from([("s-gone".to_string(), ("docrules".to_string(), 41, 0))]);
        let (agents, waiting, others) = wanted(&answer, &publishers, &publishers, &remembered);
        assert_eq!(
            agents,
            [
                Agent { handle: "scene".into(), session: "s-1".into(), channel: 5, gone: false },
                Agent { handle: "docrules".into(), session: "s-gone".into(), channel: 41, gone: true },
            ],
            "not quiet: no page; s-gone: a finished agent's page, as remembered; not another node's or James's"
        );
        assert_eq!(
            waiting,
            [
                "@nowhere published a page but has no channel yet",
                "@odd's session id \"s 5\" isn't one Spacesheep takes",
                "@twin shares a session",
            ]
        );
        assert_eq!(others, 2, "quiet and fresh");
        assert!(wanted(&answer, &[], &[], &Remembered::new()).0.is_empty());
        let many: Vec<String> = (0..20).map(|i| format!("gone-{i}")).collect();
        let all: Remembered = many.iter().map(|s| (s.clone(), ("old".to_string(), 7, 0))).collect();
        let (agents, _, _) = wanted(&answer, &many, &many, &all);
        assert_eq!(agents.len(), GONE_PAGES, "finished agents' pages, the newest {GONE_PAGES} only");
        assert!(agents.iter().all(|a| a.gone) && agents[0].session == "gone-0");
        assert!(wanted(&answer, &many, &many, &Remembered::new()).0.is_empty(), "nobody here ever had them");
    }

    #[test]
    fn a_page_many_sessions_pushed_takes_one_place() {
        // a game republished from twelve sessions, newest change first, then a page published once before it
        let game: Vec<(String, String)> = (0..12).map(|i| (format!("game-{i}"), String::new())).collect();
        let known = Known(BTreeMap::from([
            ("game".to_string(), pages::Page::new("2027-01-01T01:59:14Z", game)),
            ("doc".to_string(), pages::Page::new("2027-01-01T01:30:00Z", vec![("doc-1".to_string(), String::new())])),
        ]));
        let all = known.publishers();
        let r: Remembered = all.iter().map(|s| (s.clone(), ("old".to_string(), 7, 0))).collect();
        let (agents, _, _) = wanted(&json!({"agents": []}), &all, &known.latest(), &r);
        let on: Vec<&str> = agents.iter().map(|a| a.session.as_str()).collect();
        assert_eq!(on, ["game-11", "doc-1"], "the session each page's messages go to, once a page");
    }

    #[test]
    fn each_agents_session_and_channel_is_remembered() {
        let mut r = Remembered::new();
        let answer = json!({"agents": [
            {"handle": "scene", "session_id": "s-1", "channel_id": 5},
            {"handle": "fresh", "session_id": "s-2", "channel_id": null},
            {"handle": "Bad Name", "session_id": "s-3", "channel_id": 6},
        ]});
        assert!(remember(&mut r, &answer, Some(&[]), 0));
        assert!(!remember(&mut r, &answer, Some(&[]), 0), "nothing new the second time");
        assert_eq!(r, Remembered::from([("s-1".to_string(), ("scene".to_string(), 5, 0))]));
        assert_eq!(remembered_from(&remembered_json(&r), 0), r);
        // scene moves on: its old session stays while it published a page, and goes once it's off the latest pages
        let moved = json!({"agents": [{"handle": "scene", "session_id": "s-9", "channel_id": 5}]});
        remember(&mut r, &moved, Some(&["s-1".to_string()]), 0);
        assert!(r.contains_key("s-1") && r.contains_key("s-9"));
        // before the pages are read (a start), nothing is forgotten
        remember(&mut r, &moved, None, 0);
        assert!(r.contains_key("s-1"), "kept until a page read says otherwise");
        assert!(remember(&mut r, &moved, Some(&[]), 3600));
        assert_eq!(r.keys().collect::<Vec<_>>(), ["s-9"]);
    }

    #[test]
    fn a_finished_publisher_survives_delayed_page_discovery_and_restart() {
        let original = json!({"agents":[{"handle":"builder","session_id":"publish-session","channel_id":41}]});
        let moved = json!({"agents":[{"handle":"builder","session_id":"next-session","channel_id":42}]});
        let mut r = Remembered::new();
        remember(&mut r, &original, Some(&[]), 1000);
        // The agent changes session before the asynchronous five-minute page scan sees its deploy.
        remember(&mut r, &moved, Some(&[]), 1060);
        let mut r = remembered_from(&remembered_json(&r), 1100);
        let publishers = vec!["publish-session".to_string()];
        remember(&mut r, &moved, Some(&publishers), 1300);
        let selected = wanted(&moved, &publishers, &publishers, &r).0;
        assert_eq!(
            selected,
            vec![Agent { handle: "builder".into(), session: "publish-session".into(), channel: 42, gone: false }]
        );
        let ended = wanted(&json!({"agents":[]}), &publishers, &publishers, &r).0;
        assert!(ended[0].gone && ended[0].channel == 41, "a departed owner remains a finished page");
        remember(&mut r, &moved, Some(&publishers), 10_000);
        assert!(r.contains_key("publish-session"), "a discovered publisher survives the grace period");
        remember(&mut r, &moved, Some(&[]), 10_001);
        assert!(!r.contains_key("publish-session"), "an unpublished expired session is eventually forgotten");
    }

    #[test]
    fn legacy_state_gets_a_grace_period_and_recent_unpublished_history_is_bounded() {
        let mut r = remembered_from(r#"{"old":{"handle":"builder","thread":41}}"#, 1000);
        remember(&mut r, &json!({"agents":[]}), Some(&[]), 1100);
        assert!(r.contains_key("old"));
        for id in 0..REMEMBER_MAX {
            r.insert(format!("s-{id}"), ("builder".into(), 41, 1100));
        }
        remember(&mut r, &json!({"agents":[]}), Some(&[]), 1100);
        assert_eq!(r.len(), REMEMBER_MAX);
        assert!(!r.contains_key("old"), "oldest unprotected record is evicted first");
    }

    #[test]
    fn the_accounts_switch_from_talk_status() {
        let ran = |code, stdout: &str, stderr: &str| {
            Ok(cli::Ran { code: Some(code), stdout: stdout.into(), stderr: stderr.into(), ..Default::default() })
        };
        assert_eq!(account(&ran(0, "{\n  \"pro\": true,\n  \"enabled\": true\n}", "")), Account::On);
        assert!(
            matches!(account(&ran(0, r#"{"pro": true, "enabled": false, "settings_url": "https://spacesheep.dev/settings/talk"}"#, "")), Account::Off(w) if w.contains("turn on 'Talk to your sessions' at https://spacesheep.dev/settings/talk"))
        );
        assert!(
            matches!(account(&ran(0, r#"{"pro": false, "enabled": false}"#, "")), Account::Off(w) if w.contains("Pro"))
        );
        assert!(matches!(account(&ran(3, "", "not signed in")), Account::SignedOut(_)));
        assert!(matches!(account(&ran(1, "", "fetch failed")), Account::Failed(w) if w.contains("fetch failed")));
    }
}
