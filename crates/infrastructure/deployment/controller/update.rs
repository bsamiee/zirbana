use std::collections::BTreeMap;
use std::error::Report;
use std::io::{self, ErrorKind};
use std::path::Path;

use futures::future::OptionFuture;
use jiff::Timestamp;
use tokio::time::timeout;
use zirbana::reference::{Id, Kind};
use zirbana_machine::Machine;
use zirbana_machine::files::Content;
use zirbana_state::StateFailure;
use zirbana_state::records::Fingerprint;

use super::installation::{CONFIGURATION, Configuration};
use super::{Controller, Exit};
use crate::DeploymentError;
use crate::host::Run;
use crate::state::controllers::{Enrollment, Role, Trial, Update};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Standing {
    Former,
    Updated,
    Refused,
}

impl Standing {
    pub(super) fn new(bundle: Fingerprint, running: Fingerprint, trial: Option<&Trial>) -> Self {
        match trial.filter(|trial| trial.bundle == bundle && !trial.is_underway()) {
            Some(_) => Self::Refused,
            None if running == bundle => Self::Updated,
            None => Self::Former,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Member {
    pub leads: bool,
    pub is_active: bool,
    pub standing: Standing,
}

struct Next<'enrollment> {
    machine: &'enrollment Id<{ Kind::Machine }>,
    update: &'enrollment Update,
    asset: &'enrollment str,
    trial: Trial,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [ORDER]

#[must_use]
pub fn is_next(own: &Id<{ Kind::Machine }>, members: &BTreeMap<Id<{ Kind::Machine }>, Member>) -> bool {
    let is_earlier = |machine: &Id<{ Kind::Machine }>, member: &Member| members.get(own).is_some_and(|this| (member.leads, machine) < (this.leads, own));
    members.iter().all(|(machine, member)| match member.standing {
        Standing::Refused => false,
        Standing::Updated => true,
        Standing::Former => !(member.is_active && is_earlier(machine, member)),
    })
}

impl Controller {
    async fn next_engine<'enrollment>(&self, enrollment: &'enrollment Enrollment) -> Result<Option<Next<'enrollment>>, DeploymentError> {
        let fleet = self.connection.current();
        let Some(((own, member), update)) = self.member(enrollment).zip(enrollment.desired.as_ref()) else { return Ok(None) };
        let (bundle, version) = (Fingerprint::of(&update.bundle)?, update.version(member));
        let Some(version) = version.filter(|_| bundle != self.bundle) else { return Ok(None) };
        let roster = fleet.roster(enrollment).await?;
        let others = roster.heartbeats().filter_map(|(machine, member, at, heartbeat)| {
            let standing = Standing::new(bundle, heartbeat.bundle, heartbeat.trial.as_ref());
            let is_active = roster.is_recent(at);
            update.version(member).map(|_| (machine.clone(), Member { leads: matches!(heartbeat.role, Role::Leader { .. }), is_active, standing }))
        });
        let this = Member { leads: self.leading.borrow().is_some(), is_active: true, standing: Standing::new(bundle, self.bundle, self.trial.borrow().as_ref()) };
        let members = others.chain([(own.clone(), this)]).collect();
        let trial = Trial { bundle, version: version.to_owned(), since: Timestamp::now(), refusal: None };
        Ok(is_next(own, &members).then_some(Next { machine: own, update, asset: &member.asset, trial }))
    }
}

// --- [TRIALS]

impl Controller {
    pub(super) async fn update(&self, run: &Run, enrollment: &Enrollment) -> Result<Option<Exit>, DeploymentError> {
        let updating = async || {
            if self.next_engine(enrollment).await?.is_none() {
                return Ok(None);
            }
            let installing = async {
                let latest = self.connection.current().read().await?;
                let is_superseded = self.is_superseded().await?;
                let next = self.next_engine(&latest).await?.filter(|_| !is_superseded);
                Ok(OptionFuture::from(next.map(|next| self.install(run, next))).await.transpose()?.flatten())
            };
            Machine::LOCAL.root().while_locked(&self.installation.lock, installing, DeploymentError::from).await
        };
        let updated = run.renewed().within(self.document.timeout).bounded(updating).await;
        DeploymentError::cleaned(updated, self.forget_trial().await)
    }

    async fn install(&self, run: &Run, Next { machine, update, asset, trial }: Next<'_>) -> Result<Option<Exit>, DeploymentError> {
        let (local, installation) = (Machine::LOCAL, &self.installation);
        let configuration = Configuration { bundle: update.bundle.clone(), ..self.configuration.clone() };
        let place = async |file: &str, path: &Path| {
            let fleet = self.connection.current();
            let blob = update.blobs.get(file).ok_or_else(|| StateFailure::conflict(&fleet.enrollment, format_args!("has no engine asset `{file}`")))?;
            let engine = Content::file(fleet.enrollment.open(blob).await?, 0o755);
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
        let reason = Report::new(&refusal).to_string();
        self.begin_on_trial(run).await.map_err(|error| error.during(format!("repeat what engine {} failed at: {reason}", trial.version)))?;
        tracing::warn!(%machine, version = trial.version, reason, "refused controller engine");
        self.settle(Some(Trial { refusal: Some(reason), ..trial })).await?;
        installation.prune().await?;
        Ok(None)
    }

    async fn prove(&self, revision: &Path, asset: &str) -> Result<(), DeploymentError> {
        let (lease, engine, document) = (self.leadership.lease, revision.join(asset), revision.join(CONFIGURATION));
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
