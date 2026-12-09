//! printers: the printers CUPS knows and their jobs, as a Yoke Plugin unit.

use std::sync::Arc;
use std::time::Duration;

use printers::cups::System;
use printers::plugin::{declaration, handle, Printers};
use yoke_sdk::plugin::{start, Event};

/// How often CUPS is read while a job is in the queue, and otherwise.
const BUSY: Duration = Duration::from_secs(3);
const IDLE: Duration = Duration::from_secs(30);

#[tokio::main]
async fn main() {
    if std::env::args().nth(1).as_deref() == Some("--manifest") {
        print!("{}", declaration().manifest());
        return;
    }
    let unit = match start(&declaration()).await {
        Ok(unit) => Arc::new(unit),
        Err(err) => {
            eprintln!("printers: {err}");
            std::process::exit(1);
        }
    };
    let p = Printers::new(Arc::new(System));
    let _ = unit.health(0, "reading CUPS's printers and jobs").await;
    let _ = p.refresh(unit.as_ref()).await;
    let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).expect("printers listens for SIGTERM");
    let mut next = tokio::time::Instant::now() + IDLE;
    loop {
        tokio::select! {
            event = unit.next() => match event {
                None | Some(Event::Ended(_)) => return,
                Some(Event::Activated(a)) => {
                    if let Err(err) = p.activated(unit.as_ref(), &a.stream).await {
                        eprintln!("printers: {err}");
                    }
                }
                Some(Event::Stopped { stream }) => p.stopped(&stream),
                Some(event) => {
                    let (unit, p) = (unit.clone(), p.clone());
                    tokio::spawn(async move {
                        if let Err(err) = handle(unit.as_ref(), &event, &p).await {
                            eprintln!("printers: {err}");
                        }
                    });
                }
            },
            _ = tokio::time::sleep_until(next) => {
                let _ = p.refresh(unit.as_ref()).await;
                next = tokio::time::Instant::now() + if p.busy() { BUSY } else { IDLE };
            }
            _ = term.recv() => {
                let _ = unit.close().await;
                while let Some(event) = unit.next().await {
                    if matches!(event, Event::Ended(_)) {
                        break;
                    }
                }
                return;
            }
        }
    }
}
