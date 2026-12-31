use core::{cell::RefCell, fmt::Display};
use std::collections::BTreeMap;
use std::error::Report;
use std::path::{Path, PathBuf};

use futures::future::join_all;
use rmcp::model::JsonObject;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::{sync::watch, task::JoinHandle};
use tokio_util::sync::CancellationToken;
use zirbana_deployment::definition::Language;
use zirbana_deployment::host::{Host, Run};
use zirbana_deployment::requests::{Arguments, Call, Invocation, Kind, Operation, Project, Request, Surface};
use zirbana_deployment::{Cancel, DeploymentError, Failure, FailureClass};

use crate::server::{Connection, ConnectionState};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [STATUS]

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

// --- [SESSIONS]

struct Session {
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

#[derive(Default)]
pub(crate) struct Sessions(RefCell<BTreeMap<PathBuf, BTreeMap<&'static str, Vec<Session>>>>);

impl Sessions {
    pub(crate) fn status(&self) -> JsonObject {
        let current = |held: &Vec<Session>| held.iter().rev().find(|session| !session.stop.is_cancelled()).map(|session| json!(session.progress.borrow().status));
        let sessions = self.0.borrow();
        let running = sessions.iter().map(|(root, held)| (root, held.iter().filter_map(|(operation, held)| Some(((*operation).to_owned(), current(held)?))).collect::<JsonObject>()));
        running.filter(|(_, held)| !held.is_empty()).map(|(root, held)| (root.display().to_string(), Value::Object(held))).collect()
    }
}

#[expect(clippy::empty_structs_with_brackets, reason = "Tool arguments decode from a JSON object, which a unit struct refuses")]
#[derive(Deserialize, JsonSchema, clap::Args)]
pub(crate) struct Down {}

impl Arguments for Down {
    type On = Project;

    fn on(&self) -> Project { Project::Directory }
}

#[derive(Serialize, JsonSchema)]
pub(crate) struct Stopped {
    ended: bool,
}

impl Connection {
    pub(crate) async fn start<O: Operation>(self, request: Request<O>, run: Run, host: Host) -> Invocation {
        match request.open(run, &host).await {
            Ok(call) => call.run.clone().answer(self.hold(call).await),
            Err(refused) => refused.into(),
        }
    }

    async fn hold<O: Operation>(&self, call: Call<O>) -> Result<Value, DeploymentError> {
        let ConnectionState { children, sessions: Sessions(sessions), .. } = self.0.as_ref();
        let (run, root) = (call.run.clone(), call.host.root.clone());
        let stop = run.cancellation().clone();
        let is_exclusive = matches!(O::KIND, Kind::Watch { overlaps: false });
        let former = is_exclusive.then(|| sessions.borrow_mut().get_mut(&root)?.remove(O::ID)).flatten();
        drop(Session::finish(former.unwrap_or_default()).await);
        let (updates, mut progress) = watch::channel(Progress::default());
        let running = children.spawn_local(async move {
            let run = call.run.clone();
            let mut updates = Updates(updates);
            let ended = call.perform(&mut updates).await;
            ended.map(drop).inspect_err(|error| {
                tracing::warn!(command = O::NAME, error = %Report::new(error), "session ended");
                updates.0.send_modify(|progress| progress.status = Status::Lost(run.failure(error, None)));
            })
        });
        sessions.borrow_mut().entry(root.clone()).or_default().entry(O::ID).or_default().push(Session { stop: stop.clone(), progress: progress.clone(), running });
        let settled = match progress.wait_for(|progress| progress.has_settled || matches!(progress.status, Status::Lost(_))).await.as_deref() {
            Ok(Progress { status: Status::Running(report), .. }) => Some(report.clone()),
            Ok(Progress { status: Status::Starting | Status::Lost(_), .. }) | Err(_) => None,
        };
        let cancelled = || run.ended(Cancel::Requested);
        let (report, replaced) = {
            let mut sessions = sessions.borrow_mut();
            let held = sessions.get_mut(&root).and_then(|held| held.get_mut(O::ID)).ok_or_else(cancelled)?;
            let (index, session) = held.iter().enumerate().find(|(_, session)| session.progress.same_channel(&progress)).ok_or_else(cancelled)?;
            match settled.filter(|_| !stop.is_cancelled() && !session.running.is_finished()) {
                Some(report) => (Some(report), held.drain(..index).collect()),
                None => (None, vec![held.try_remove(index).ok_or_else(cancelled)?]),
            }
        };
        let was_cancelled = stop.is_cancelled();
        let finished = Session::finish(replaced).await;
        match report {
            Some(report) if !stop.is_cancelled() => Ok(report),
            report => {
                finished?;
                Err((was_cancelled || report.is_some()).then(cancelled).unwrap_or_else(|| DeploymentError::reported(FailureClass::Defect, format!("{} ended before its session settled", O::NAME))))
            }
        }
    }

    pub(crate) async fn stop(self, request: Request<Down>, run: Run, host: Host) -> Invocation {
        let stated = request.place.directory.as_ref().map(|directory| host.root.join(directory));
        let directory = stated.clone().unwrap_or_else(|| host.root.clone());
        let run = run.with_directory(stated);
        let opened = request.open(run.clone(), &host).await;
        run.answer(self.end(&directory, opened).await.map(|stopped| json!(stopped)))
    }

    async fn end(&self, directory: &Path, opened: Result<Call<Down>, DeploymentError>) -> Result<Stopped, DeploymentError> {
        let Sessions(sessions) = &self.0.sessions;
        let project = match opened {
            Ok(Call { host: Host { root: folder, .. }, .. }) => Language::project_at(&folder).await.map(|(root, language)| (folder, language.map(|_| root))),
            Err(refused) => Err(refused),
        };
        let held = {
            let mut sessions = sessions.borrow_mut();
            let mut take = |path: &Path| {
                let held = sessions.remove(path)?.into_values().flatten().filter(|session| !session.running.is_finished()).collect::<Vec<_>>();
                (!held.is_empty()).then_some(held)
            };
            match project {
                Ok((folder, root)) => folder.ancestors().take_while(|path| root.as_ref().is_none_or(|root| path.starts_with(root))).find_map(take),
                Err(error) => Some(take(directory).ok_or(error)?),
            }
        };
        let stopped = Stopped { ended: held.is_some() };
        Session::finish(held.unwrap_or_default()).await.map(|()| stopped)
    }
}
