//! The printers Plugin: the printers CUPS knows and their jobs, as a question, a stream, commands and
//! occurrences.
//!
//! - **`printers.status` is a question and a stream of the same record**, with a sequence: whether CUPS
//!   runs, the default printer, every printer — its state, whether it takes jobs, its alerts — and the
//!   jobs waiting or printing. A client that subscribes and then asks holds the present, and drops what the
//!   stream brings at or below the sequence it was answered with.
//! - **Commands** cancel a job or every job of a printer, choose the default printer, stop and start a
//!   printer, and print a test page.
//! - **Occurrences** say what a person wants to know: `printers.attention` when a printer needs a hand —
//!   out of paper, jammed, out of toner, a door open, stopped —, `printers.supply.low` when toner or ink
//!   runs low, and `printers.job.done` when a job left the queue.
//! - **Whether each printer answers** where it is reached — its host and port, or the USB bus — is tried
//!   at every reading, as `reachable`; one that does not is a trouble, "off or unreachable". CUPS itself
//!   finds out only when it sends it a job.
//! - **CUPS is read every few seconds while a job is in the queue**, and every half minute otherwise.

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::de::DeserializeOwned;
use serde::Deserialize;
use serde_json::{json, Value};
use yoke_sdk::plugin::{Capability, Command, Declaration, Event, Object, Outcome, Question, Severity, Stream, Unit};

use crate::cups::{Cups, Reading, TEST_PAGE};

pub const PLUGIN: &str = "com.yoke.printers";
pub const SCHEMA: u32 = 1;

pub const STATUS: &str = "printers.status";
pub const QUERIES: [&str; 1] = [STATUS];
pub const CANCEL: &str = "printers.job.cancel";
pub const DEFAULT_SET: &str = "printers.default.set";
pub const ENABLE_SET: &str = "printers.enable.set";
pub const TEST: &str = "printers.test";
pub const COMMANDS: [&str; 4] = [CANCEL, DEFAULT_SET, ENABLE_SET, TEST];
pub const STREAMS: [&str; 1] = [STATUS];
pub const ATTENTION: &str = "printers.attention";
pub const SUPPLY_LOW: &str = "printers.supply.low";
pub const JOB_DONE: &str = "printers.job.done";
pub const OCCURRENCES: [&str; 3] = [ATTENTION, SUPPLY_LOW, JOB_DONE];

pub fn declaration() -> Declaration {
    let answer = |q: &&str| Capability { name: format!("query.{q}.answer"), governs: Object::Query(q.to_string()) };
    let accept = |c: &&str| Capability { name: format!("command.{c}.accept"), governs: Object::Command(c.to_string()) };
    let publish = |s: &&str| Capability { name: format!("stream.{s}.publish"), governs: Object::Stream(s.to_string()) };
    let report = |o: &&str| Capability { name: format!("event.{o}.report"), governs: Object::Occurrence(o.to_string()) };
    Declaration {
        id: PLUGIN.into(),
        queries: QUERIES.iter().map(|q| q.to_string()).collect(),
        commands: COMMANDS.iter().map(|c| c.to_string()).collect(),
        streams: vec![Stream { id: STATUS.into(), tolerates_loss: false, tolerates_reorder: false, max_frame: 0 }],
        occurrences: OCCURRENCES.iter().map(|o| o.to_string()).collect(),
        capabilities: QUERIES
            .iter()
            .map(answer)
            .chain(COMMANDS.iter().map(accept))
            .chain(STREAMS.iter().map(publish))
            .chain(OCCURRENCES.iter().map(report))
            .collect(),
        ..Default::default()
    }
}

fn input<T: DeserializeOwned>(what: &str, payload: &[u8]) -> Result<T, String> {
    let payload = if payload.iter().all(u8::is_ascii_whitespace) { b"{}".as_slice() } else { payload };
    serde_json::from_slice(payload).map_err(|e| format!("the payload is not what {what} takes: {e}"))
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis() as u64
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct NoInput {}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct CancelInput {
    /// One job, by its id (`Office-12`).
    pub id: Option<String>,
    /// Every job of a printer.
    pub printer: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct NameInput {
    pub name: String,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct EnableInput {
    pub name: String,
    pub on: bool,
}

/// A printer's or a job's name, as CUPS allows it: nothing a command line would read otherwise.
fn name_ok(s: &str) -> bool {
    !s.is_empty() && !s.starts_with('-') && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | '@'))
}

/// An alert, as a person reads it, and whether it needs a hand (40) or only says a supply runs low (30).
pub fn alert(a: &str) -> Option<(&'static str, u8)> {
    let a = a.trim_end_matches("-error").trim_end_matches("-warning").trim_end_matches("-report");
    Some(match a {
        "media-empty" | "media-needed" | "input-tray-missing" => ("out of paper", 40),
        "media-jam" => ("a paper jam", 40),
        "toner-empty" | "marker-supply-empty" => ("out of toner or ink", 40),
        "door-open" | "cover-open" | "interlock-open" => ("a door is open", 40),
        "output-area-full" => ("the output tray is full", 40),
        "toner-low" | "marker-supply-low" => ("toner or ink runs low", 30),
        _ => return None,
    })
}

pub trait Acts {
    fn answer(&self, q: &Question, payload: Vec<u8>) -> impl std::future::Future<Output = Result<(), yoke_sdk::base::Error>>;
    fn fail(&self, q: &Question, code: &str, message: &str) -> impl std::future::Future<Output = Result<(), yoke_sdk::base::Error>>;
    fn ack(&self, c: &Command, outcome: Outcome, line: &str) -> impl std::future::Future<Output = Result<(), yoke_sdk::base::Error>>;
    fn emit(&self, stream: &str, payload: Vec<u8>) -> impl std::future::Future<Output = Result<(), yoke_sdk::base::Error>>;
    fn report(&self, occurrence: &str, severity: u8, line: &str, detail: Value) -> impl std::future::Future<Output = Result<(), yoke_sdk::base::Error>>;
}

impl Acts for Unit {
    async fn answer(&self, q: &Question, payload: Vec<u8>) -> Result<(), yoke_sdk::base::Error> {
        Unit::answer(self, q, payload).await
    }
    async fn fail(&self, q: &Question, code: &str, message: &str) -> Result<(), yoke_sdk::base::Error> {
        Unit::fail(self, &q.id, code, message).await
    }
    async fn ack(&self, c: &Command, outcome: Outcome, line: &str) -> Result<(), yoke_sdk::base::Error> {
        Unit::ack(self, c, outcome, line).await
    }
    async fn emit(&self, stream: &str, payload: Vec<u8>) -> Result<(), yoke_sdk::base::Error> {
        Unit::emit(self, stream, payload).await
    }
    async fn report(&self, occurrence: &str, severity: u8, line: &str, detail: Value) -> Result<(), yoke_sdk::base::Error> {
        Unit::report(self, occurrence, Some(Severity::of(severity)), line, detail.to_string().into_bytes()).await
    }
}

struct State {
    sequence: u64,
    at: u64,
    reading: Option<Reading>,
    error: Option<String>,
}

pub struct Printers {
    cups: Arc<dyn Cups>,
    state: Mutex<State>,
    flows: AtomicBool,
    one: tokio::sync::Mutex<()>,
}

/// What a printer that does not answer where it is reached has, as a person reads it.
pub const UNREACHABLE: &str = "off or unreachable";

/// What a printer has to say, as (occurrence, severity, words, alert): stopped, and every alert a person
/// reads.
fn troubles(p: &crate::cups::Printer) -> BTreeSet<(&'static str, u8, String)> {
    let mut out: BTreeSet<(&'static str, u8, String)> =
        p.alerts.iter().filter_map(|a| alert(a)).map(|(words, sev)| (if sev >= 40 { ATTENTION } else { SUPPLY_LOW }, sev, words.to_string())).collect();
    if p.state == "stopped" {
        let why = if p.message.is_empty() { "stopped".to_string() } else { format!("stopped: {}", p.message) };
        out.insert((ATTENTION, 40, why));
    }
    if p.reachable == Some(false) {
        out.insert((ATTENTION, 40, UNREACHABLE.to_string()));
    }
    out
}

impl Printers {
    pub fn new(cups: Arc<dyn Cups>) -> Arc<Printers> {
        Arc::new(Printers {
            cups,
            state: Mutex::new(State { sequence: 0, at: now_ms(), reading: None, error: None }),
            flows: AtomicBool::new(false),
            one: tokio::sync::Mutex::new(()),
        })
    }

    fn record(s: &State) -> Value {
        let r = s.reading.clone().unwrap_or_default();
        json!({
            "schema": SCHEMA, "sequence": s.sequence, "at": s.at,
            "running": r.running, "default": r.default, "printers": r.printers.iter().map(|p| {
                let mut v = serde_json::to_value(p).unwrap_or(Value::Null);
                v["default"] = json!(r.default.as_deref() == Some(p.name.as_str()));
                v["troubles"] = json!(troubles(p).into_iter().map(|(_, sev, words)| json!({ "severity": sev, "text": words })).collect::<Vec<_>>());
                v
            }).collect::<Vec<_>>(),
            "jobs": r.jobs, "error": s.error,
        })
    }

    /// Whether a job is in the queue: CUPS is read more often then.
    pub fn busy(&self) -> bool {
        self.state.lock().unwrap().reading.as_ref().is_some_and(|r| !r.jobs.is_empty())
    }

    /// Reads CUPS again and says what changed. The first reading tells nothing.
    pub async fn refresh(&self, u: &impl Acts) -> Result<(), yoke_sdk::base::Error> {
        let _one = self.one.lock().await;
        let read = self.cups.read().await;
        let mut told: Vec<(&'static str, u8, String, Value)> = vec![];
        let record = {
            let mut s = self.state.lock().unwrap();
            let (next, error) = match read {
                Ok(r) => (Some(r), None),
                Err(e) => (s.reading.clone(), Some(e)),
            };
            if next == s.reading && error == s.error {
                return Ok(());
            }
            if let (Some(before), Some(now)) = (&s.reading, &next) {
                for p in &now.printers {
                    let was = before.printers.iter().find(|q| q.name == p.name).map(troubles).unwrap_or_default();
                    let name = if p.description.is_empty() { &p.name } else { &p.description };
                    for (o, sev, words) in troubles(p).difference(&was) {
                        told.push((o, *sev, format!("{name}: {words}"), json!({ "schema": SCHEMA, "printer": p.name, "text": words })));
                    }
                    let before_reach = before.printers.iter().find(|q| q.name == p.name).and_then(|q| q.reachable);
                    if before_reach == Some(false) && p.reachable == Some(true) {
                        told.push((ATTENTION, 10, format!("{name}: answers again"), json!({ "schema": SCHEMA, "printer": p.name, "text": "answers again" })));
                    }
                }
                for j in before.jobs.iter().filter(|j| !now.jobs.iter().any(|k| k.id == j.id)) {
                    told.push((
                        JOB_DONE,
                        10,
                        format!("the job {} on {} left the queue", j.id, j.printer),
                        json!({ "schema": SCHEMA, "id": j.id, "printer": j.printer }),
                    ));
                }
            }
            s.reading = next;
            s.error = error;
            s.sequence += 1;
            s.at = now_ms();
            Self::record(&s)
        };
        let mut first = Ok(());
        if self.flows.load(Ordering::Relaxed) {
            first = u.emit(STATUS, record.to_string().into_bytes()).await;
        }
        for (o, sev, line, detail) in told {
            first = first.and(u.report(o, sev, &line, detail).await);
        }
        first
    }

    pub async fn activated(&self, u: &impl Acts, stream: &str) -> Result<(), yoke_sdk::base::Error> {
        if stream != STATUS {
            return Ok(());
        }
        self.flows.store(true, Ordering::Relaxed);
        let record = Self::record(&self.state.lock().unwrap());
        u.emit(STATUS, record.to_string().into_bytes()).await
    }

    pub fn stopped(&self, stream: &str) {
        if stream == STATUS {
            self.flows.store(false, Ordering::Relaxed);
        }
    }

    pub async fn act(&self, u: &impl Acts, command: &str, payload: &[u8]) -> Result<String, (String, String)> {
        let invalid = |e: String| ("invalid".to_string(), e);
        let backend = |e: String| ("backend".to_string(), e);
        let line = match command {
            CANCEL => {
                let i: CancelInput = input(command, payload).map_err(invalid)?;
                match (i.id, i.printer) {
                    (Some(id), None) if name_ok(&id) => {
                        self.cups.run("cancel", &[id.clone()]).await.map_err(backend)?;
                        format!("the job {id} is cancelled")
                    }
                    (None, Some(p)) if name_ok(&p) => {
                        self.cups.run("cancel", &["-a".into(), p.clone()]).await.map_err(backend)?;
                        format!("every job of {p} is cancelled")
                    }
                    _ => return Err(invalid("cancel takes a job's id, or a printer for all its jobs".into())),
                }
            }
            DEFAULT_SET => {
                let i: NameInput = input(command, payload).map_err(invalid)?;
                if !name_ok(&i.name) {
                    return Err(invalid(format!("{} is not a printer's name", i.name)));
                }
                self.cups.run("lpoptions", &["-d".into(), i.name.clone()]).await.map_err(backend)?;
                format!("{} is the default printer", i.name)
            }
            ENABLE_SET => {
                let i: EnableInput = input(command, payload).map_err(invalid)?;
                if !name_ok(&i.name) {
                    return Err(invalid(format!("{} is not a printer's name", i.name)));
                }
                let program = if i.on { "cupsenable" } else { "cupsdisable" };
                self.cups.run(program, &[i.name.clone()]).await.map_err(backend)?;
                format!("{} is {}", i.name, if i.on { "started" } else { "stopped" })
            }
            TEST => {
                let i: NameInput = input(command, payload).map_err(invalid)?;
                if !name_ok(&i.name) {
                    return Err(invalid(format!("{} is not a printer's name", i.name)));
                }
                self.cups.run("lp", &["-d".into(), i.name.clone(), "-t".into(), "Test page".into(), TEST_PAGE.into()]).await.map_err(backend)?;
                format!("a test page goes to {}", i.name)
            }
            other => return Err(invalid(format!("{other} is not a command of {PLUGIN}"))),
        };
        let _ = self.refresh(u).await;
        Ok(line)
    }
}

pub async fn handle(u: &impl Acts, event: &Event, p: &Printers) -> Result<(), yoke_sdk::base::Error> {
    match event {
        Event::Question(q) if q.r#type == STATUS => match input::<NoInput>(STATUS, &q.payload) {
            Ok(_) => {
                if p.state.lock().unwrap().reading.is_none() {
                    let _ = p.refresh(u).await;
                }
                let record = Printers::record(&p.state.lock().unwrap());
                u.answer(q, record.to_string().into_bytes()).await
            }
            Err(e) => u.fail(q, "invalid", &e).await,
        },
        Event::Command(c) if COMMANDS.contains(&c.r#type.as_str()) => match p.act(u, &c.r#type, &c.payload).await {
            Ok(line) => u.ack(c, Outcome::Done, &line).await,
            Err((code, e)) => u.ack(c, Outcome::Failed, &format!("{code}: {e}")).await,
        },
        _ => Ok(()),
    }
}
