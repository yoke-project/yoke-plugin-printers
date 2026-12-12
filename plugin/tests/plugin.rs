//! The Plugin against a CUPS of its own, and a recorder for the Core.

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use printers::cups::{Cups, Job, Printer, Reading};
use printers::plugin::*;
use serde_json::{json, Value};
use yoke_sdk::plugin::{Command, Event, Outcome, Question};

#[derive(Default)]
struct Core {
    said: Mutex<Vec<String>>,
}

impl Core {
    fn take(&self) -> Vec<String> {
        std::mem::take(&mut *self.said.lock().unwrap())
    }
}

impl Acts for Core {
    async fn answer(&self, _q: &Question, payload: Vec<u8>) -> Result<(), yoke_sdk::base::Error> {
        self.said.lock().unwrap().push(format!("answer {}", String::from_utf8_lossy(&payload)));
        Ok(())
    }
    async fn fail(&self, _q: &Question, code: &str, message: &str) -> Result<(), yoke_sdk::base::Error> {
        self.said.lock().unwrap().push(format!("fail {code}: {message}"));
        Ok(())
    }
    async fn ack(&self, _c: &Command, outcome: Outcome, line: &str) -> Result<(), yoke_sdk::base::Error> {
        self.said.lock().unwrap().push(format!("ack {outcome:?} {line}"));
        Ok(())
    }
    async fn emit(&self, stream: &str, payload: Vec<u8>) -> Result<(), yoke_sdk::base::Error> {
        self.said.lock().unwrap().push(format!("emit {stream} {}", String::from_utf8_lossy(&payload)));
        Ok(())
    }
    async fn report(&self, occurrence: &str, severity: u8, line: &str, _detail: Value) -> Result<(), yoke_sdk::base::Error> {
        self.said.lock().unwrap().push(format!("report {occurrence} {severity} {line}"));
        Ok(())
    }
}

#[derive(Default)]
struct Fake {
    reading: Mutex<Reading>,
    ran: Mutex<Vec<String>>,
}

#[async_trait]
impl Cups for Fake {
    async fn read(&self) -> Result<Reading, String> {
        Ok(self.reading.lock().unwrap().clone())
    }
    async fn run(&self, program: &str, args: &[String]) -> Result<(), String> {
        self.ran.lock().unwrap().push(format!("{program} {}", args.join(" ")));
        Ok(())
    }
}

fn office(alerts: &[&str], state: &str) -> Printer {
    Printer {
        name: "Office".into(),
        description: "Brother".into(),
        state: state.into(),
        accepting: true,
        alerts: alerts.iter().map(|a| a.to_string()).collect(),
        ..Default::default()
    }
}

fn command(r#type: &str, payload: Value) -> Event {
    Event::Command(Command { id: "c-1".into(), r#type: r#type.into(), payload: payload.to_string().into_bytes() })
}

fn reports(said: Vec<String>) -> Vec<String> {
    said.into_iter().filter(|s| s.starts_with("report")).collect()
}

#[tokio::test]
async fn troubles_and_jobs_are_told_as_they_come() {
    let fake = Arc::new(Fake::default());
    let job = Job { id: "Office-3".into(), printer: "Office".into(), user: "me".into(), size: 10, submitted: "now".into() };
    *fake.reading.lock().unwrap() = Reading { running: true, default: Some("Office".into()), printers: vec![office(&[], "printing")], jobs: vec![job] };
    let p = Printers::new(fake.clone());
    let core = Core::default();
    p.refresh(&core).await.unwrap();
    assert!(reports(core.take()).is_empty());
    assert!(p.busy());
    *fake.reading.lock().unwrap() =
        Reading { running: true, default: Some("Office".into()), printers: vec![office(&["media-empty-error", "toner-low-report"], "idle")], jobs: vec![] };
    p.refresh(&core).await.unwrap();
    assert_eq!(
        reports(core.take()),
        [
            "report printers.attention 40 Brother: out of paper",
            "report printers.supply.low 30 Brother: toner or ink runs low",
            "report printers.job.done 10 the job Office-3 on Office left the queue",
        ]
    );
    // Said once.
    p.refresh(&core).await.unwrap();
    assert!(reports(core.take()).is_empty());
    p.activated(&core, STATUS).await.unwrap();
    let v: Value = serde_json::from_str(core.take()[0].strip_prefix("emit printers.status ").unwrap()).unwrap();
    assert_eq!(v["printers"][0]["default"], true);
    assert_eq!(v["printers"][0]["troubles"][0]["text"], "out of paper");
}

#[tokio::test]
async fn commands_run_cups_s_own() {
    let fake = Arc::new(Fake::default());
    let p = Printers::new(fake.clone());
    let core = Core::default();
    handle(&core, &command(CANCEL, json!({ "id": "Office-3" })), &p).await.unwrap();
    handle(&core, &command(CANCEL, json!({ "printer": "Office" })), &p).await.unwrap();
    handle(&core, &command(DEFAULT_SET, json!({ "name": "Office" })), &p).await.unwrap();
    handle(&core, &command(ENABLE_SET, json!({ "name": "Office", "on": true })), &p).await.unwrap();
    handle(&core, &command(TEST, json!({ "name": "Office" })), &p).await.unwrap();
    assert_eq!(
        fake.ran.lock().unwrap().as_slice(),
        [
            "cancel Office-3",
            "cancel -a Office",
            "lpoptions -d Office",
            "cupsenable Office",
            "lp -d Office -t Test page /usr/share/cups/data/default-testpage.pdf"
        ]
    );
    handle(&core, &command(CANCEL, json!({ "id": "-a" })), &p).await.unwrap();
    assert!(core.take().last().unwrap().starts_with("ack Failed invalid"));
}

#[tokio::test]
async fn a_printer_that_stops_answering_is_told_and_so_is_its_return() {
    let fake = Arc::new(Fake::default());
    let at = |reachable: Option<bool>| Reading { running: true, default: None, printers: vec![Printer { reachable, ..office(&[], "idle") }], jobs: vec![] };
    *fake.reading.lock().unwrap() = at(Some(true));
    let p = Printers::new(fake.clone());
    let core = Core::default();
    p.refresh(&core).await.unwrap();
    assert!(reports(core.take()).is_empty());
    *fake.reading.lock().unwrap() = at(Some(false));
    p.refresh(&core).await.unwrap();
    assert_eq!(reports(core.take()), ["report printers.attention 40 Brother: off or unreachable"]);
    p.activated(&core, STATUS).await.unwrap();
    let v: Value = serde_json::from_str(core.take()[0].strip_prefix("emit printers.status ").unwrap()).unwrap();
    assert_eq!(v["printers"][0]["reachable"], false);
    assert_eq!(v["printers"][0]["troubles"][0]["text"], "off or unreachable");
    *fake.reading.lock().unwrap() = at(Some(true));
    p.refresh(&core).await.unwrap();
    assert_eq!(reports(core.take()), ["report printers.attention 10 Brother: answers again"]);
    // Where it cannot be tried, nothing is said.
    *fake.reading.lock().unwrap() = at(None);
    p.refresh(&core).await.unwrap();
    assert!(reports(core.take()).is_empty());
}
