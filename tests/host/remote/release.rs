use core::error::Error;
use core::future::pending;
use core::iter;
use std::io;
use std::path::PathBuf;

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, copy_bidirectional};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use tokio::sync::watch;
use tokio::task::JoinSet;
use tokio_util::task::AbortOnDropHandle;
use zirbana_placement::catalog::ServiceEngine;

use crate::support::machine::Machine;

// --- [MODULES] -------------------------------------------------------------------------

mod rollback;

// --- [TYPES] ---------------------------------------------------------------------------

pub(super) struct Trial {
    pub(super) machine: Machine,
    pub(super) writes: UnboundedReceiver<String>,
    pub(super) holding: watch::Sender<fn(&str) -> bool>,
}

impl Trial {
    pub(super) async fn start(case: &str, apps: &Value) -> Result<Self, Box<dyn Error>> {
        let machine = Machine::start(case).await?;
        machine.define(apps, &json!({ "place": [{ "workload": "app:web/process:serve", "on": "machine:web", "replicas": 2 }] }))?;
        let (seen, writes) = unbounded_channel();
        let (holding, held) = watch::channel::<fn(&str) -> bool>(|_| false);
        machine.relayed(|socket, engine| {
            let (api, engine) = (UnixListener::bind(socket)?, engine.to_owned());
            Ok(AbortOnDropHandle::new(tokio::spawn(async move {
                let mut sessions = JoinSet::new();
                loop {
                    let (caller, _) = api.accept().await?;
                    sessions.spawn(relay(caller, engine.clone(), held.clone(), seen.clone()));
                    while sessions.try_join_next().is_some() {}
                }
            })))
        })?;
        Ok(Self { machine, writes, holding })
    }

    async fn application_create(&mut self) -> Result<(), Box<dyn Error>> {
        while !creates_application(&self.writes.recv().await.ok_or("the machine's Docker relay ended")?) {}
        Ok(())
    }

    pub(super) fn written(&mut self) -> Vec<String> { iter::from_fn(|| self.writes.try_recv().ok()).collect() }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn creates_application(request: &str) -> bool { request.starts_with("POST ") && request.contains("/containers/create?") && request.contains(".app.") }

async fn relay(client: UnixStream, engine: PathBuf, holding: watch::Receiver<fn(&str) -> bool>, seen: UnboundedSender<String>) -> io::Result<()> {
    let mut client = BufReader::new(client);
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        if client.read_until(b'\n', &mut head).await? == 0 {
            return Ok(());
        }
    }
    head.truncate(head.len() - 2);
    let text = String::from_utf8_lossy(&head).to_ascii_lowercase();
    let request = String::from_utf8_lossy(head.split(|&byte| byte == b'\r').next().unwrap_or_default()).into_owned();
    let observes = request.starts_with("GET ") || request.starts_with("HEAD ") || request.contains("/exec");
    let withheld = holding.borrow()(&request);
    let is_stream = text.contains("\r\nupgrade:") || request == "PRI * HTTP/2.0";
    if !observes {
        seen.send(request).map_err(io::Error::other)?;
    }
    if withheld {
        return pending().await;
    }
    let ending: &[u8] = if is_stream { b"\r\n" } else { b"Connection: close\r\n\r\n" };
    let mut engine = UnixStream::connect(engine).await?;
    engine.write_all(&[head.as_slice(), ending].concat()).await?;
    copy_bidirectional(&mut client, &mut engine).await.map(drop)
}

fn source() -> Value { json!({ "image": { "reference": ServiceEngine::Traefik.image().to_string() } }) }
