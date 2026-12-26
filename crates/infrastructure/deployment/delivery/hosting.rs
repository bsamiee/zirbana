use core::num::NonZero;
use std::{collections::BTreeSet, env, path::PathBuf};

use jiff::Timestamp;
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use serde_with::{base64::Base64, serde_as};
use tokio::io::AsyncWriteExt;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana_code_hosts::{Commit, DeploymentState, GitHub};
use zirbana_state::records::Fingerprint;

use super::records::{Entry, WorkflowRun};
use super::{Delivery, PLAN_BASIS, Prepared, Pull, REVISION, ReconcileError, TOKEN, client, preview::Active, stated};
use crate::DeploymentError;
use crate::host::paths::{Directory, EngineHome, Location};
use crate::host::{Host, Run};
use crate::plan::{Apps, Proposal, Review};
use crate::report::{Plan, Scope};
use crate::requests::Reply;

// --- [TYPES] ---------------------------------------------------------------------------

#[serde_as]
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub(super) struct Approval {
    pub digest: Fingerprint,
    #[serde_as(as = "Option<Base64>")]
    initial: Option<Vec<u8>>,
}

impl Approval {
    pub(super) fn received() -> Result<Option<Self>, DeploymentError> {
        env::var_os(PLAN_BASIS).filter(|value| !value.is_empty()).map(|value| zirbana::decoding::read(value.as_encoded_bytes()).map_err(|_| ReconcileError::PlanAdvanced.into())).transpose()
    }

    async fn output(&self) -> Result<(), DeploymentError> { append("GITHUB_OUTPUT", &format!("basis={}\n", serde_json::to_string(self)?)).await }
}

pub(super) struct Reviewed {
    digest: Fingerprint,
    key: Option<SecretString>,
}

impl Reviewed {
    pub(super) async fn load(approval: Option<Approval>, run: &Run, document: &Document, name: &Name, host: &Host) -> Result<Option<Self>, DeploymentError> {
        let Some(Approval { digest, initial }) = approval else {
            return env::var_os(REVISION).is_none().then_some(None).ok_or_else(|| ReconcileError::PlanAdvanced.into());
        };
        let key = match initial {
            None => None,
            Some(_) if document.state.is_none() => Some(fs_err::tokio::read_to_string(local(host, document, name, digest)).await?.into()),
            Some(sealed) => {
                let opened = crate::inspection::unsealed(run, document, host, name, &sealed).await?;
                Some(zirbana::decoding::read::<String>(opened.expose_secret())?.into())
            }
        };
        Ok(Some(Self { digest, key }))
    }

    pub(super) async fn proposal<'project>(
        reviewed: Option<&'project Self>,
        run: &Run,
        document: &'project Document,
        name: &Name,
        host: &'project Host,
        source: &impl Serialize,
    ) -> Result<Proposal<'project>, DeploymentError> {
        let review = reviewed.map_or(Review::Direct, |reviewed| Review::Delivery(reviewed.key.as_ref()));
        let proposal = Proposal::planned(run, document, name, &Apps::new(), host, review).await?;
        if let Some(approval) = reviewed {
            (basis(source, proposal.report())? == approval.digest).ok_or(ReconcileError::PlanAdvanced)?;
        }
        Ok(proposal)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn local(host: &Host, document: &Document, name: &Name, digest: Fingerprint) -> PathBuf {
    let store = EngineHome::User(&host.home).path(Location::Directory(Directory::Store)).join(document.backend.as_ref());
    let partition = document.environment(name).is_some_and(|named| named.preview).then_some(".previews");
    store.join(partition.unwrap_or_default()).join(name.as_ref()).join(format!("delivery-{digest}"))
}

fn basis(source: &impl Serialize, plan: &Plan) -> Result<Fingerprint, DeploymentError> {
    let Scope::Named { basis: Some(state), selection, schemas, .. } = &plan.scope else { return Err(ReconcileError::PlanAdvanced.into()) };
    let executable = plan.executable.as_ref().ok_or(ReconcileError::PlanAdvanced)?;
    executable.0.approval(&(source, state, selection, schemas, &plan.applications, &plan.instances, &plan.awaiting_restore))
}

async fn planned(run: &Run, document: &Document, name: &Name, host: &Host, source: &impl Serialize) -> Result<(Plan, Option<Approval>), DeploymentError> {
    let plan = Proposal::planned(run, document, name, &Apps::new(), host, Review::Delivery(None)).await?.into_report();
    let approval = if !plan.is_partial() && env::var_os("GITHUB_OUTPUT").is_some() {
        let digest = basis(source, &plan)?;
        let initial = match plan.executable.as_ref().and_then(|saved| saved.0.key.as_ref()) {
            None => None,
            Some(key) => match crate::inspection::readers(run, document, host, name).await? {
                Some(readers) => Some(readers.seal(&serde_json::to_vec(key.expose_secret())?)?),
                None => {
                    zirbana_filesystem::replace(&local(host, document, name, digest), 0o600, key.expose_secret().as_bytes())?;
                    Some(Vec::new())
                }
            },
        };
        Some(Approval { digest, initial })
    } else {
        None
    };
    Ok((plan, approval))
}

impl Active {
    pub(super) async fn deactivate(&self, run: &Run, delivery: Option<&Delivery<'_>>) -> Result<(), DeploymentError> {
        if self.deployments.is_empty() {
            return Ok(());
        }
        let recorded;
        let (github, log) = match delivery {
            Some(delivery) => (&delivery.github, delivery.actions_run().map(|workflow| workflow.log)),
            None => {
                let client = client(stated(TOKEN).map(SecretString::from).as_ref())?;
                recorded = run.bounded(async || Ok::<_, DeploymentError>(GitHub::by_id(client, self.preview.source.repository).await?)).await?;
                (&recorded, None)
            }
        };
        for id in &self.deployments {
            run.bounded(async || Ok::<_, DeploymentError>(github.deployment_status(*id, DeploymentState::Inactive, log.as_ref(), None).await?)).await?;
        }
        Ok(())
    }
}

impl Delivery<'_> {
    pub(super) async fn plan(&self, pull: Option<NonZero<u64>>, reply: &mut dyn Reply<crate::requests::releases::Delivery>) -> Result<(), DeploymentError> {
        let action = self.actions_run();
        if let Some(number) = pull
            && action.is_none()
            && !matches!(self.pull(&self.bounded, number, Timestamp::now()).await?, Pull::Stage(..))
        {
            return Ok(());
        }
        let trusted = self.trusted().await?;
        let Prepared { run, definition, host, .. } = &trusted;
        let journal = self.journal(&trusted, action.as_ref()).await?;
        if let Some((journal, action)) = journal.as_ref().zip(action.as_ref())
            && let Some(approval) = journal.reviewed(run, action, self.revision, pull).await?
        {
            return approval.output().await;
        }
        let (source, target, preview, supersedes, (plan, approval)) = match pull {
            Some(number) => {
                let Pull::Stage(template, preview) = self.pull(run, number, Timestamp::now()).await? else { return Ok(()) };
                let checkout = run.bounded(async || Ok::<_, DeploymentError>(self.checkout(preview.source).await?)).await?;
                let host = host.staged(checkout.path().to_owned());
                let state = self.state(&trusted).await?;
                let (document, active) = state.stage(definition.document(), &self.environment, template, preview)?;
                let subject = (trusted.source, &active, state.history(preview));
                let proposed = Box::pin(planned(run, &document, active.name(), &host, &subject)).await.map_err(|error| definition.with_source(error))?;
                self.current(run, trusted.source, preview).await?;
                (preview.source, active.name().clone(), Some(preview), active.deployments, proposed)
            }
            None => {
                let source = self.revision.unwrap_or(trusted.source);
                let proposing = async {
                    (trusted.source == source).ok_or(ReconcileError::RevisionAdvanced)?;
                    crate::rollback::require_delivery(run, definition.document(), &self.environment, host).await?;
                    let proposed = planned(run, definition.document(), &self.environment, host, &source).await?;
                    (self.head(run).await? == source).ok_or(ReconcileError::RevisionAdvanced)?;
                    Ok::<_, DeploymentError>(proposed)
                };
                let proposed = Box::pin(proposing).await.map_err(|error| definition.with_source(error).within(Some(self.environment.clone())))?;
                (source, self.environment.clone(), None, BTreeSet::new(), proposed)
            }
        };
        let reported = self.comment(source, pull, &plan).await;
        let sent = reply.send(&super::Report::Plan(&plan));
        let partial = plan.is_partial().then(|| DeploymentError::PartialPlan(Box::new(plan)));
        let sent = DeploymentError::all(sent.err().into_iter().chain(partial));
        DeploymentError::cleaned(sent, reported)?;
        match (approval, journal.zip(action)) {
            (Some(approval), Some((journal, action))) => {
                let entry = journal.remember(run, Entry::new(action, source, target, preview, supersedes, approval)).await?;
                entry.approval.output().await?;
                if let Err(error) = journal.publish(run, &self.github, entry.action.id).await {
                    tracing::warn!(run = %entry.action.id, %error, "GitHub delivery status remains pending");
                }
                Ok(())
            }
            (Some(approval), None) => approval.output().await,
            (None, _) => Ok(()),
        }
    }

    async fn comment(&self, source: Commit, pull: Option<NonZero<u64>>, plan: &Plan) -> Result<(), DeploymentError> {
        let Some(WorkflowRun { log, .. }) = self.actions_run() else { return Ok(()) };
        let text = plan.to_string();
        let plan_text = text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
        let heading = format!("### Delivery plan for `{}` at `{}`\n\n[Workflow run]({log})\n\n", plan.environment, source.id);
        let markdown = |limit: usize| {
            let end = plan_text.floor_char_boundary(limit.min(plan_text.len()));
            let more = if end < plan_text.len() { "\n\nSee the workflow run for the complete plan." } else { "" };
            format!("{heading}<pre>{}</pre>{more}\n", plan_text.get(..end).unwrap_or(&plan_text))
        };
        let matched = async {
            let pull = match pull {
                Some(pull) => Some(pull),
                None => self.github.merged_pull(source, &self.branch).await?,
            };
            match pull {
                Some(pull) => self.github.comment(pull, &markdown(60_000)).await.map(drop).map_err(Into::into),
                None => Ok(()),
            }
        };
        let summary = markdown(1_000_000);
        let outputs = append("GITHUB_STEP_SUMMARY", &summary);
        let (commented, outputs) = tokio::join!(self.bounded.bounded(async || matched.await), outputs);
        DeploymentError::cleaned(outputs, commented)
    }

    pub(super) fn actions_run(&self) -> Option<WorkflowRun> {
        self.revision?;
        let (server, repository, id) = (env::var("GITHUB_SERVER_URL").ok()?, env::var("GITHUB_REPOSITORY").ok()?, env::var("GITHUB_RUN_ID").ok()?.parse().ok()?);
        let attempt = env::var("GITHUB_RUN_ATTEMPT").ok()?.parse().ok()?;
        let log = format!("{server}/{repository}/actions/runs/{id}").parse().ok()?;
        Some(WorkflowRun { id, attempt, log })
    }
}

async fn append(variable: &str, text: &str) -> Result<(), DeploymentError> {
    match env::var_os(variable) {
        Some(path) => Ok(fs_err::tokio::OpenOptions::new().create(true).append(true).open(path).await?.write_all(text.as_bytes()).await?),
        None => Ok(()),
    }
}
