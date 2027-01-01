use core::{cell::RefCell, fmt::Display};
use std::collections::BTreeMap;
use std::error::Report;
use std::path::{Path, PathBuf};

use futures::future::join_all;
use rmcp::model::JsonObject;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::{sync::watch, task::JoinHandle, time::Instant};
use tokio_util::sync::CancellationToken;
use zirbana::errors::grouped;
use zirbana_deployment::definition::Language;
use zirbana_deployment::host::{Host, Run};
use zirbana_deployment::requests::{Call, Invocation, Kind, Operation, Project, Request, Surface};
use zirbana_deployment::{Cancel, DeploymentError, Failure, FailureClass};

use crate::server::{Connection, ConnectionState};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Default)]
pub(crate) struct Sessions(RefCell<Vec<Session>>);

impl Sessions {
    pub(crate) fn status(&self) -> BTreeMap<String, JsonObject> {
        let sessions = self.0.borrow();
        let running = sessions.iter().filter(|session| !session.stop.is_cancelled());
        grouped(running.map(|session| (session.root.display().to_string(), [(session.operation.to_owned(), json!(session.progress.borrow().status))])))
    }

    fn take(&self, is_meant: impl Fn(&Session) -> bool) -> Vec<Session> { self.0.borrow_mut().extract_if(.., |session| is_meant(session)).collect() }
}

#[expect(clippy::empty_structs_with_brackets, reason = "Tool arguments decode from a JSON object, which a unit struct refuses")]
#[derive(Deserialize, JsonSchema, clap::Args)]
pub(crate) struct Down {}

#[derive(Serialize, JsonSchema)]
pub(crate) struct Stopped {
    ended: bool,
}

struct Session {
    root: PathBuf,
    operation: &'static str,
    started: Instant,
    stop: CancellationToken,
    progress: watch::Receiver<Progress>,
    running: JoinHandle<Result<(), DeploymentError>>,
}

impl Session {
    async fn finish(sessions: Vec<Self>) -> Result<(), DeploymentError> {
        let ended = join_all(sessions.into_iter().map(|session| {
            session.stop.cancel();
            session.running
        }))
        .await;
        DeploymentError::all(ended.into_iter().filter_map(|result| result.map_err(|error| DeploymentError::reported(FailureClass::Defect, error.to_string())).flatten().err()))
    }
}

#[derive(Default, Serialize)]
#[serde(rename_all = "camelCase")]
enum Status {
    #[default]
    Starting,
    Running(Value),
    Lost(Box<Failure<Value>>),
}

#[derive(Default)]
struct Progress {
    status: Status,
    has_settled: bool,
}

struct Updates(watch::Sender<Progress>);

impl Surface for Updates {
    fn report(&mut self, report: &(impl Serialize + Display)) -> Result<(), DeploymentError> {
        let report = serde_json::to_value(report)?;
        self.0.send_modify(|progress| progress.status = Status::Running(report));
        Ok(())
    }

    fn settle(&mut self) { self.0.send_modify(|progress| progress.has_settled = true); }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Connection {
    pub(crate) async fn start<O: Operation>(self, request: Request<O>, run: Run, host: Host) -> Invocation {
        match request.open(run, &host).await {
            Ok(call) => call.run.clone().answer(self.hold(call).await),
            Err(refused) => refused.into(),
        }
    }

    pub(crate) async fn stop(self, request: Request<Down>, run: Run, host: Host) -> Invocation {
        let stated = request.place.directory.as_ref().map(|directory| host.root.join(directory));
        let directory = stated.clone().unwrap_or_else(|| host.root.clone());
        let run = run.with_directory(stated);
        let opened = request.place.open(run.clone(), &host, Project::Directory).await;
        run.answer(self.end(&directory, opened).await.map(|stopped| json!(stopped)))
    }

    async fn hold<O: Operation>(&self, call: Call<O>) -> Result<Value, DeploymentError> {
        let ConnectionState { children, sessions, .. } = self.0.as_ref();
        let (run, root) = (call.run.clone(), call.host.root.clone());
        let is_same = |session: &Session| session.operation == O::ID && session.root == root;
        let former = if matches!(O::KIND, Kind::Watch { overlaps: false }) { sessions.take(is_same) } else { Vec::new() };
        drop(Session::finish(former).await);
        let started = Instant::now();
        let (updates, mut progress) = watch::channel(Progress::default());
        let running = children.spawn_local(async move {
            let run = call.run.clone();
            let mut updates = Updates(updates);
            let ended = call.perform(&mut updates).await;
            ended.map(drop).inspect_err(|error| {
                tracing::warn!(command = O::NAME, error = %Report::new(error), "session ended");
                updates.0.send_modify(|progress| progress.status = Status::Lost(Box::new(run.failure(error, None))));
            })
        });
        sessions.0.borrow_mut().push(Session { root: root.clone(), operation: O::ID, started, stop: run.cancellation.clone(), progress: progress.clone(), running });
        let settled = match progress.wait_for(|progress| progress.has_settled || matches!(progress.status, Status::Lost(_))).await.as_deref() {
            Ok(Progress { status: Status::Running(report), .. }) => Some(report.clone()),
            Ok(Progress { status: Status::Starting | Status::Lost(_), .. }) | Err(_) => None,
        };
        if let Some(report) = settled.filter(|_| progress.has_changed().is_ok() && !run.cancellation.is_cancelled()) {
            drop(Session::finish(sessions.take(|session| is_same(session) && session.started < started)).await);
            if !run.cancellation.is_cancelled() {
                return Ok(report);
            }
        }
        let own = sessions.take(|session| session.progress.same_channel(&progress));
        let is_cancelled = own.is_empty() || run.cancellation.is_cancelled();
        Session::finish(own).await?;
        Err(if is_cancelled { run.ended(Cancel::Requested) } else { DeploymentError::reported(FailureClass::Defect, format!("{} ended before its session settled", O::NAME)) })
    }

    async fn end(&self, directory: &Path, opened: Result<(Run, Host), DeploymentError>) -> Result<Stopped, DeploymentError> {
        let project = match opened {
            Ok((_, Host { root: folder, .. })) => Language::project_at(&folder).await.map(|(root, language)| (folder, language.map(|_| root))),
            Err(refused) => Err(refused),
        };
        let take = |path: &Path| {
            let held = self.0.sessions.take(|session| session.root == path).into_iter().filter(|session| !session.running.is_finished()).collect::<Vec<_>>();
            (!held.is_empty()).then_some(held)
        };
        let held = match project {
            Ok((folder, root)) => folder.ancestors().take_while(|path| root.as_ref().is_none_or(|root| path.starts_with(root))).find_map(take),
            Err(error) => Some(take(directory).ok_or(error)?),
        };
        let stopped = Stopped { ended: held.is_some() };
        Session::finish(held.unwrap_or_default()).await.map(|()| stopped)
    }
}
