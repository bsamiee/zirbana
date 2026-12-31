use std::collections::BTreeMap;
use std::io::{self, ErrorKind};
use std::path::Path;

use futures::future::OptionFuture;
use jiff::Timestamp;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use tokio::time::timeout;
use zirbana::reference::{Id, Kind};
use zirbana_machine::Machine;
use zirbana_machine::files::Content;
use zirbana_state::StateFailure;

use super::installation::{CONFIGURATION, Configuration};
use super::{Controller, Exit};
use crate::host::Run;
use crate::state::controllers::{self, Enrollment, Heartbeat, RunningEngine, Trial, Update};
use crate::{DeploymentError, during};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema, derive_more::Display)]
#[serde(tag = "state", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum Request {
    #[display("")]
    Fulfilled,
    #[display("")]
    Refused,
    #[display(", asked to follow with engine {version}")]
    Open { version: String },
    #[display(", stays as it is: {reason}")]
    Withheld { reason: String },
}

impl Request {
    pub(super) fn new(update: &Update, member: &controllers::Member, engine: Option<&RunningEngine>) -> Option<Self> {
        let is_refused = |trial: &Trial| trial.bundle == update.fingerprint && !trial.is_underway();
        match (&member.obstacle, engine) {
            (Some(reason), _) => Some(Self::Withheld { reason: reason.clone() }),
            (None, Some(engine)) if engine.bundle == update.fingerprint => Some(Self::Fulfilled),
            (None, Some(engine)) if engine.trial.as_ref().is_some_and(is_refused) => Some(Self::Refused),
            (None, _) => update.bundle.version(&member.asset).map(|version| Self::Open { version: version.to_owned() }),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Member {
    pub leads: bool,
    pub is_active: bool,
    pub request: Option<Request>,
}

struct Next<'enrollment> {
    machine: &'enrollment Id<{ Kind::Machine }>,
    update: &'enrollment Update,
    asset: &'enrollment str,
    trial: Trial,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [ORDER]

pub fn next(members: &BTreeMap<Id<{ Kind::Machine }>, Member>) -> Option<&Id<{ Kind::Machine }>> {
    let is_refused = members.values().any(|member| member.request == Some(Request::Refused));
    let waiting = members.iter().filter(|(_, member)| !is_refused && member.is_active && matches!(member.request, Some(Request::Open { .. })));
    waiting.min_by_key(|(machine, member)| (member.leads, *machine)).map(|(machine, _)| machine)
}

impl Controller {
    async fn next_engine<'enrollment>(&self, enrollment: &'enrollment Enrollment) -> Result<Option<Next<'enrollment>>, DeploymentError> {
        let Some(((own, member), update)) = self.member(enrollment).zip(enrollment.desired.as_ref()) else { return Ok(None) };
        let Some(Request::Open { version }) = Request::new(update, member, Some(&self.engine(member)?)) else { return Ok(None) };
        let roster = self.fleet.roster(enrollment).await?;
        let others = roster.heartbeats().map(|(machine, member, at, Heartbeat { engine, leadership, .. })| {
            (machine.clone(), Member { leads: leadership.is_some(), is_active: roster.is_recent(at), request: Request::new(update, member, Some(engine)) })
        });
        let this = Member { leads: self.leading.borrow().is_some(), is_active: true, request: Some(Request::Open { version: version.clone() }) };
        let members = others.chain([(own.clone(), this)]).collect();
        let trial = Trial { bundle: update.fingerprint, version, since: Timestamp::now(), refusal: None };
        Ok((next(&members) == Some(own)).then_some(Next { machine: own, update, asset: &member.asset, trial }))
    }
}

// --- [TRIALS]

impl Controller {
    pub(super) async fn update(&self, run: &Run, enrollment: &Enrollment) -> Result<Option<Exit>, DeploymentError> {
        let updating = async {
            let next = if self.is_superseded().await? { None } else { self.next_engine(enrollment).await? };
            Ok(OptionFuture::from(next.map(|next| self.install(run, next))).await.transpose()?.flatten())
        };
        let locked = async || Machine::LOCAL.root().while_locked(&self.installation.lock, updating).await?;
        let updated = run.renewed().within(self.document.timeout).bounded(locked).await;
        DeploymentError::cleaned(updated, self.forget_trial().await)
    }

    async fn install(&self, run: &Run, Next { machine, update, asset, trial }: Next<'_>) -> Result<Option<Exit>, DeploymentError> {
        let (local, installation) = (Machine::LOCAL, &self.installation);
        let configuration = Configuration { bundle: update.bundle.clone(), ..self.configuration.clone() };
        let place = async |file: &str, path: &Path| {
            let blob = update.blobs.get(file).ok_or_else(|| StateFailure::conflict(&self.fleet.enrollment, format_args!("has no engine asset `{file}`")))?;
            let engine = Content::file(self.fleet.enrollment.open(blob).await?, 0o755);
            Ok(local.root().place([(path, engine)]).await.map(drop)?)
        };
        let revision = installation.stage(&local, &configuration, place).await?;
        self.settle(Some(trial.clone())).await?;
        let Err(refusal) = self.prove(&installation.root.join(&revision), asset).await else {
            installation.activate(&local, &revision).await?;
            self.trial.send_replace(None);
            tracing::info!(%machine, version = trial.version, "activated controller engine");
            return Ok(Some(Exit::Restart));
        };
        let reason = refusal.to_string();
        self.begin_on_trial(run).await.map_err(during(format_args!("repeat what engine {} failed at: {reason}", trial.version)))?;
        tracing::warn!(%machine, version = trial.version, reason, "refused controller engine");
        self.settle(Some(Trial { refusal: Some(reason), ..trial })).await?;
        installation.prune().await?;
        Ok(None)
    }

    async fn prove(&self, revision: &Path, asset: &str) -> Result<(), DeploymentError> {
        let (lease, engine, document) = (self.fleet.main.lease, revision.join(asset), revision.join(CONFIGURATION));
        let command = [engine.as_os_str(), "internal".as_ref(), "controller".as_ref(), "--prove".as_ref(), document.as_os_str()];
        let ended = timeout(lease, Machine::LOCAL.exec(command)).await;
        let unanswered = |_| io::Error::new(ErrorKind::TimedOut, format!("`{}` gave no answer within {lease:?}", engine.display()));
        Ok(ended.map_err(unanswered)?.map(drop)?)
    }

    async fn settle(&self, trial: Option<Trial>) -> Result<(), DeploymentError> {
        self.installation.record_trial(trial.as_ref()).await?;
        self.trial.send_replace(trial);
        Ok(())
    }

    pub(super) async fn forget_trial(&self) -> Result<(), DeploymentError> {
        let is_underway = self.trial.borrow().as_ref().is_some_and(Trial::is_underway);
        if is_underway { self.settle(None).await } else { Ok(()) }
    }
}
