//! CUPS, as its own commands say it: `lpstat` for the printers and the jobs, `cancel`, `lpoptions`, `lp`,
//! `cupsenable` and `cupsdisable` to act. Read with `LC_ALL=C`, so that the words are those parsed.

use std::time::Duration;

use async_trait::async_trait;
use serde::Serialize;
use tokio::process::Command;

pub const TEST_PAGE: &str = "/usr/share/cups/data/default-testpage.pdf";
const WAIT: Duration = Duration::from_secs(15);

#[derive(Debug, Clone, PartialEq, Serialize, Default)]
pub struct Printer {
    pub name: String,
    pub description: String,
    pub location: String,
    pub device: String,
    /// `idle`, `printing` or `stopped`.
    pub state: String,
    /// The job it prints, by its id.
    pub job: Option<String>,
    pub accepting: bool,
    /// What CUPS says of it where it is stopped.
    pub message: String,
    /// IPP's printer-state-reasons, as `lpstat -l` calls them alerts: `media-empty`, `toner-low`…
    pub alerts: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Job {
    pub id: String,
    pub printer: String,
    pub user: String,
    pub size: u64,
    pub submitted: String,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize)]
pub struct Reading {
    pub running: bool,
    pub default: Option<String>,
    pub printers: Vec<Printer>,
    pub jobs: Vec<Job>,
}

/// What the Plugin asks CUPS. Behind a trait, so that a test stands in for it.
#[async_trait]
pub trait Cups: Send + Sync {
    async fn read(&self) -> Result<Reading, String>;
    /// One of CUPS's commands, with its arguments; what it said on failure.
    async fn run(&self, program: &str, args: &[String]) -> Result<(), String>;
}

/// `lpstat -l -p`: a `printer` line, and its details indented under it.
pub fn printers(text: &str) -> Vec<Printer> {
    let mut out: Vec<Printer> = vec![];
    let mut message_next = false;
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("printer ") {
            let name = rest.split_whitespace().next().unwrap_or("").to_string();
            let state = if rest.contains(" disabled since") {
                "stopped"
            } else if rest.contains(" now printing ") {
                "printing"
            } else {
                "idle"
            };
            let job = rest.split(" now printing ").nth(1).and_then(|r| r.split_whitespace().next()).map(|j| j.trim_end_matches('.').to_string());
            out.push(Printer { name, state: state.into(), job, accepting: true, ..Default::default() });
            message_next = state == "stopped";
            continue;
        }
        let Some(p) = out.last_mut() else { continue };
        let t = line.trim();
        if message_next && line.starts_with('\t') && !t.contains(':') {
            p.message = t.to_string();
            message_next = false;
            continue;
        }
        message_next = false;
        if let Some(v) = t.strip_prefix("Description:") {
            p.description = v.trim().into();
        } else if let Some(v) = t.strip_prefix("Location:") {
            p.location = v.trim().into();
        } else if let Some(v) = t.strip_prefix("Alerts:") {
            p.alerts = v.split(|c: char| c == ',' || c.is_whitespace()).map(str::trim).filter(|a| !a.is_empty() && *a != "none").map(str::to_string).collect();
        }
    }
    out
}

/// `lpstat -o`: one job a line, `<printer>-<n> <user> <size> <date>`.
pub fn jobs(text: &str, printers: &[Printer]) -> Vec<Job> {
    text.lines()
        .filter(|l| !l.starts_with(char::is_whitespace))
        .filter_map(|l| {
            let mut w = l.split_whitespace();
            let id = w.next()?.to_string();
            let user = w.next()?.to_string();
            let size = w.next()?.parse().ok()?;
            let submitted = w.collect::<Vec<_>>().join(" ");
            let printer = printers.iter().map(|p| p.name.as_str()).filter(|n| id.starts_with(&format!("{n}-"))).max_by_key(|n| n.len()).unwrap_or("").to_string();
            Some(Job { id, printer, user, size, submitted })
        })
        .collect()
}

/// `lpstat -v` and `lpstat -a`: each printer's device, and whether it takes jobs.
pub fn devices(text: &str, accepting: &str, printers: &mut [Printer]) {
    for line in text.lines() {
        if let Some((name, uri)) = line.strip_prefix("device for ").and_then(|r| r.split_once(": ")) {
            if let Some(p) = printers.iter_mut().find(|p| p.name == name) {
                p.device = uri.trim().into();
            }
        }
    }
    for line in accepting.lines() {
        let name = line.split_whitespace().next().unwrap_or("");
        if let Some(p) = printers.iter_mut().find(|p| p.name == name) {
            p.accepting = line.contains(" accepting requests") && !line.contains(" not accepting");
        }
    }
}

pub struct System;

async fn output(program: &str, args: &[&str]) -> Result<String, String> {
    let mut command = Command::new(program);
    command.args(args).env("LC_ALL", "C").kill_on_drop(true);
    if std::env::var_os("PATH").is_none() {
        command.env("PATH", "/usr/local/bin:/usr/bin:/bin");
    }
    let out = tokio::time::timeout(WAIT, command.output())
        .await
        .map_err(|_| format!("{program} took longer than {WAIT:?}"))?
        .map_err(|e| format!("{program} does not run: {e}"))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    } else {
        let err = String::from_utf8_lossy(&out.stderr);
        Err(err.lines().find(|l| !l.trim().is_empty()).unwrap_or("failed").trim().to_string())
    }
}

#[async_trait]
impl Cups for System {
    async fn read(&self) -> Result<Reading, String> {
        let running = output("lpstat", &["-r"]).await.map(|t| t.contains("is running")).unwrap_or(false);
        if !running {
            return Ok(Reading::default());
        }
        let default = output("lpstat", &["-d"]).await.ok().and_then(|t| t.split_once(": ").map(|(_, d)| d.trim().to_string()));
        // With no printer, lpstat fails rather than list none.
        let mut printers = printers(&output("lpstat", &["-l", "-p"]).await.unwrap_or_default());
        devices(&output("lpstat", &["-v"]).await.unwrap_or_default(), &output("lpstat", &["-a"]).await.unwrap_or_default(), &mut printers);
        let jobs = jobs(&output("lpstat", &["-o"]).await.unwrap_or_default(), &printers);
        Ok(Reading { running, default, printers, jobs })
    }

    async fn run(&self, program: &str, args: &[String]) -> Result<(), String> {
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        output(program, &args).await.map(|_| ()).map_err(|e| format!("{program}: {e}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LPSTAT: &str = "printer Office is idle.  enabled since Sun Dec  6 15:51:28 2026\n\tForm mounted:\n\tDescription: Brother MFC-L2710DW\n\tAlerts: toner-low\n\tLocation: Study\nprinter Lab now printing Lab-12.  enabled since Sun Dec  6 15:51:28 2026\n\tDescription: Laser\n\tAlerts: none\nprinter Old disabled since Sun Dec  6 15:51:28 2026 -\n\tPaused by the administrator\n\tDescription: Old one\n\tAlerts: media-empty-error, paused\n";

    #[test]
    fn reads_the_printers() {
        let p = printers(LPSTAT);
        assert_eq!(p.len(), 3);
        assert_eq!(p[0].state, "idle");
        assert_eq!(p[0].description, "Brother MFC-L2710DW");
        assert_eq!(p[0].location, "Study");
        assert_eq!(p[0].alerts, ["toner-low"]);
        assert_eq!(p[1].state, "printing");
        assert_eq!(p[1].job.as_deref(), Some("Lab-12"));
        assert!(p[1].alerts.is_empty());
        assert_eq!(p[2].state, "stopped");
        assert_eq!(p[2].message, "Paused by the administrator");
        assert_eq!(p[2].alerts, ["media-empty-error", "paused"]);
    }

    #[test]
    fn reads_the_jobs_and_devices() {
        let mut p = printers(LPSTAT);
        let j = jobs("Lab-12   me   2048   Wed Dec  9 20:00:00 2026\nOffice-3 me 10 now\n", &p);
        assert_eq!(j[0].printer, "Lab");
        assert_eq!(j[0].size, 2048);
        assert_eq!(j[1].printer, "Office");
        devices("device for Lab: ipp://lab/ipp\n", "Lab not accepting requests since x -\n\treason\nOffice accepting requests since x\n", &mut p);
        assert_eq!(p[1].device, "ipp://lab/ipp");
        assert!(!p[1].accepting);
        assert!(p[0].accepting);
    }
}
