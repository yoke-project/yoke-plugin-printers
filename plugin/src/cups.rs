//! CUPS, as its own commands say it: `lpstat` for the printers and the jobs, `cancel`, `lpoptions`, `lp`,
//! `cupsenable` and `cupsdisable` to act. Read with `LC_ALL=C`, so that the words are those parsed.
//!
//! CUPS does not know whether a printer is switched on: it finds out when it sends it a job. So each
//! reading also tries every printer where it is reached — a TCP connection to its host and port for a
//! printer on the network, the device on the USB bus for one on USB — and says so as `reachable`.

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
    /// Whether it answered where it is reached at the last reading: its host and port, or its device on
    /// the USB bus; `None` where that cannot be tried (a printer found by DNS-SD, a file, a driver's own
    /// scheme).
    pub reachable: Option<bool>,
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
            let printer =
                printers.iter().map(|p| p.name.as_str()).filter(|n| id.starts_with(&format!("{n}-"))).max_by_key(|n| n.len()).unwrap_or("").to_string();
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

/// Where a printer is reached, as its device URI says, and so how it is tried.
#[derive(Debug, Clone, PartialEq)]
pub enum Target {
    /// A host and a port: `lpd` 515, `ipp` and `http` 631, `ipps` 631, `https` 443, `socket` 9100,
    /// unless the URI names one.
    Tcp(String, u16),
    /// A printer on USB, as CUPS's `usb` backend names it: its make, its model, its serial number.
    Usb { make: String, model: String, serial: Option<String> },
    /// What cannot be tried from here.
    Unknown,
}

fn unescape(s: &str) -> String {
    let mut out = Vec::new();
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'%' if i + 2 < b.len() => match std::str::from_utf8(&b[i + 1..i + 3]).ok().and_then(|h| u8::from_str_radix(h, 16).ok()).ok_or(()) {
                Ok(v) => {
                    out.push(v);
                    i += 3;
                    continue;
                }
                Err(_) => out.push(b'%'),
            },
            b'+' => out.push(b' '),
            c => out.push(c),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// A device URI's target: `lpd://BRW8CC84BCC0785/BINARY_P1` is `Tcp("BRW8CC84BCC0785", 515)`.
pub fn target(uri: &str) -> Target {
    let Some((scheme, rest)) = uri.split_once("://") else {
        return Target::Unknown;
    };
    let scheme = scheme.to_ascii_lowercase();
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if scheme == "usb" {
        let mut parts = rest.splitn(2, '/');
        let make = unescape(parts.next().unwrap_or(""));
        let path = parts.next().unwrap_or("");
        let (model, query) = path.split_once('?').unwrap_or((path, ""));
        let serial = query.split('&').find_map(|kv| kv.strip_prefix("serial=")).map(unescape).filter(|s| !s.is_empty());
        return Target::Usb { make, model: unescape(model), serial };
    }
    let port = match scheme.as_str() {
        "lpd" => 515,
        "ipp" | "ipps" | "http" => 631,
        "https" => 443,
        "socket" => 9100,
        _ => return Target::Unknown,
    };
    // `user@host`, then `[v6]:port` or `host:port`.
    let hostport = authority.rsplit('@').next().unwrap_or("");
    if hostport.is_empty() {
        return Target::Unknown;
    }
    let (host, port) = if let Some(v6) = hostport.strip_prefix('[') {
        let (h, after) = v6.split_once(']').unwrap_or((v6, ""));
        (h.to_string(), after.strip_prefix(':').and_then(|p| p.parse().ok()).unwrap_or(port))
    } else {
        match hostport.rsplit_once(':') {
            Some((h, p)) if p.parse::<u16>().is_ok() => (h.to_string(), p.parse().unwrap()),
            _ => (hostport.to_string(), port),
        }
    };
    // A printer found by DNS-SD is named by its service, not a host.
    if host.contains("._") {
        return Target::Unknown;
    }
    Target::Tcp(unescape(&host), port)
}

/// A USB device on the bus, as `/sys/bus/usb/devices/*` says it.
#[derive(Debug, Clone, Default)]
pub struct UsbDevice {
    pub manufacturer: String,
    pub product: String,
    pub serial: String,
}

/// Whether a printer on USB is on the bus: by its serial number where the URI names one, else by its make
/// and its model. CUPS writes a model as the printer gives it, sometimes with its make in front.
pub fn on_bus(make: &str, model: &str, serial: Option<&str>, bus: &[UsbDevice]) -> bool {
    let norm = |s: &str| s.to_ascii_lowercase().split_whitespace().collect::<Vec<_>>().join(" ");
    bus.iter().any(|d| match serial {
        Some(s) => d.serial.trim() == s,
        None => {
            let (m, p) = (norm(&d.manufacturer), norm(&d.product));
            let (make, model) = (norm(make), norm(model));
            !p.is_empty()
                && (model == p || model.ends_with(&p) || p.ends_with(&model))
                && (make.is_empty() || m.contains(&make) || make.contains(&m) || model.contains(&make))
        }
    })
}

fn usb_bus() -> Vec<UsbDevice> {
    let read = |d: &std::path::Path, f: &str| std::fs::read_to_string(d.join(f)).map(|s| s.trim().to_string()).unwrap_or_default();
    std::fs::read_dir("/sys/bus/usb/devices")
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|d| d.join("product").exists())
        .map(|d| UsbDevice { manufacturer: read(&d, "manufacturer"), product: read(&d, "product"), serial: read(&d, "serial") })
        .collect()
}

/// How long a printer's host is given to answer.
const KNOCK: Duration = Duration::from_secs(1);

/// Tries every printer where it is reached, all at once.
async fn reach(printers: &mut [Printer]) {
    let bus = if printers.iter().any(|p| matches!(target(&p.device), Target::Usb { .. })) { usb_bus() } else { vec![] };
    let mut knocks = tokio::task::JoinSet::new();
    for (i, p) in printers.iter_mut().enumerate() {
        match target(&p.device) {
            Target::Tcp(host, port) => {
                knocks.spawn(async move {
                    let up = tokio::time::timeout(KNOCK, tokio::net::TcpStream::connect((host.as_str(), port))).await;
                    (i, matches!(up, Ok(Ok(_))))
                });
            }
            Target::Usb { make, model, serial } => p.reachable = Some(on_bus(&make, &model, serial.as_deref(), &bus)),
            Target::Unknown => p.reachable = None,
        }
    }
    while let Some(Ok((i, up))) = knocks.join_next().await {
        printers[i].reachable = Some(up);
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
        reach(&mut printers).await;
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
    fn a_device_uri_says_where_to_knock() {
        assert_eq!(target("lpd://BRW8CC84BCC0785/BINARY_P1"), Target::Tcp("BRW8CC84BCC0785".into(), 515));
        assert_eq!(target("ipp://lab.local:8631/ipp/print"), Target::Tcp("lab.local".into(), 8631));
        assert_eq!(target("ipps://printer/ipp/print"), Target::Tcp("printer".into(), 631));
        assert_eq!(target("socket://192.168.1.50"), Target::Tcp("192.168.1.50".into(), 9100));
        assert_eq!(target("socket://[fe80::1]:9101"), Target::Tcp("fe80::1".into(), 9101));
        assert_eq!(target("lpd://me@host/queue"), Target::Tcp("host".into(), 515));
        assert_eq!(target("dnssd://Brother%20MFC._ipp._tcp.local/?uuid=x"), Target::Unknown);
        assert_eq!(target("cups-pdf:/"), Target::Unknown);
        assert_eq!(target("file:///dev/null"), Target::Unknown);
        assert_eq!(
            target("usb://Brother/MFC-L2710DW%20series?serial=E78123A9N123456"),
            Target::Usb { make: "Brother".into(), model: "MFC-L2710DW series".into(), serial: Some("E78123A9N123456".into()) }
        );
    }

    #[test]
    fn a_usb_printer_is_found_on_the_bus() {
        let bus = vec![
            UsbDevice { manufacturer: "Brother".into(), product: "MFC-L2710DW series".into(), serial: "E78123A9N123456".into() },
            UsbDevice { manufacturer: "Logitech".into(), product: "C270 HD WEBCAM".into(), serial: String::new() },
        ];
        assert!(on_bus("Brother", "MFC-L2710DW series", Some("E78123A9N123456"), &bus));
        assert!(!on_bus("Brother", "MFC-L2710DW series", Some("OTHER"), &bus));
        assert!(on_bus("Brother", "MFC-L2710DW series", None, &bus));
        assert!(!on_bus("Zebra", "ZD421", None, &bus));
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
