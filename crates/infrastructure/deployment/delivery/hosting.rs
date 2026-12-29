use core::{fmt::Display, num::NonZero};
use std::{collections::BTreeSet, env, path::PathBuf};

use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use serde_with::{base64::Base64, serde_as};
use tokio::io::AsyncWriteExt;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana_code_hosts::{Commit, GitHub};
use zirbana_state::records::Fingerprint;

use super::records::{Comment, Entry, Journal, WorkflowRun};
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
    pub(super) fn requested() -> bool { [REVISION, PLAN_BASIS].into_iter().any(|name| env::var_os(name).is_some()) }

    pub(super) fn received() -> Result<Option<Self>, DeploymentError> {
        env::var_os(PLAN_BASIS).filter(|value| !value.is_empty()).map(|value| zirbana::decoding::read(value.as_encoded_bytes()).map_err(|_| ReconcileError::PlanAdvanced.into())).transpose()
    }

    async fn output(&self, run: &Run, github: &GitHub, workflow: Option<(&Journal, &WorkflowRun)>) -> Result<(), DeploymentError> {
        let basis = serde_json::to_string(self)?;
        append(run, "GITHUB_OUTPUT", || format!("basis={basis}\n")).await?;
        if let Some((journal, action)) = workflow
            && let Err(error) = journal.publish_commit(run, github, action.id).await
        {
            tracing::warn!(run = %action.id, %error, "GitHub delivery status remains pending");
        }
        Ok(())
    }
}

pub(super) struct Reviewed {
    digest: Fingerprint,
    key: Option<SecretString>,
}

impl Reviewed {
    pub(super) async fn load(approval: Option<Approval>, run: &Run, document: &Document, name: &Name, host: &Host) -> Result<Option<Self>, DeploymentError> {
        let Some(Approval { digest, initial }) = approval else { return Ok(None) };
        let key = match initial {
            None => None,
            Some(_) if document.state.is_none() => {
                let path = local(host, document, name, digest);
                Some(run.bounded(async || Ok::<_, DeploymentError>(fs_err::tokio::read_to_string(path).await?.into())).await?)
            }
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

// --- [APPROVAL]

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
    if plan.is_partial() || env::var_os("GITHUB_OUTPUT").is_none() {
        return Ok((plan, None));
    }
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
    Ok((plan, Some(Approval { digest, initial })))
}

// --- [PREVIEW_RETIREMENT]

impl Active {
    pub(super) async fn deactivate(&self, run: &Run, delivery: Option<&Delivery<'_>>, journal: &Journal) -> Result<(), DeploymentError> {
        if self.deployments.is_empty() {
            return Ok(());
        }
        let recorded;
        let (github, log) = match delivery {
            Some(delivery) => (&delivery.github, delivery.workflow.as_ref().map(|workflow| &workflow.log)),
            None => {
                let client = client(stated(TOKEN).map(SecretString::from).as_ref())?;
                recorded = run.bounded(async || Ok::<_, DeploymentError>(GitHub::by_id(client, self.preview.source.repository).await?)).await?;
                (&recorded, None)
            }
        };
        journal.retire(run, github, &self.deployments, log).await
    }
}

// --- [PLANS]

impl Delivery<'_> {
    pub(super) async fn plan(&self, pull: Option<NonZero<u64>>, reply: &mut dyn Reply<crate::requests::releases::Delivery>) -> Result<(), DeploymentError> {
        if let Some(number) = pull
            && self.workflow.is_none()
            && !matches!(self.pull(&self.run, number).await?, Pull::Stage(..))
        {
            return Ok(());
        }
        let trusted = self.trusted(self.revision.filter(|_| pull.is_none())).await?;
        let Prepared { run, definition, host, .. } = &trusted;
        let records = match &self.workflow {
            Some(_) => Some(Journal::open(&trusted, &self.environment).await?),
            None => None,
        };
        let workflow = records.as_ref().zip(self.workflow.as_ref());
        if let Some((journal, action)) = workflow
            && let Some(entry) = journal.reviewed(run, action, self.revision, pull, None).await?
        {
            let posting = journal.comment(run, &self.github, &entry);
            if let Some(approval) = &entry.approval {
                let (posted, written) = tokio::join!(posting, append(run, "GITHUB_STEP_SUMMARY", || entry.summary()));
                crate::errors::both(posted, written)?;
                return approval.output(run, &self.github, workflow).await;
            }
            posting.await?;
        }
        let (source, preview, supersedes, (plan, proposed_approval)) = match pull {
            Some(number) => {
                let Pull::Stage(template, preview) = self.pull(run, number).await? else { return Ok(()) };
                let checkout = run.bounded(async || Ok::<_, DeploymentError>(self.checkout(preview.source).await?)).await?;
                let host = host.staged(checkout.path().to_owned());
                let state = self.state(&trusted).await?;
                let (document, active) = state.stage(definition.document(), template, preview)?;
                let proposed = Box::pin(planned(run, &document, active.name(), &host, &state.subject(trusted.source, &active))).await.map_err(|error| definition.with_source(error))?;
                self.current(run, trusted.source, preview).await?;
                (preview.source, Some(preview), active.deployments, proposed)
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
                (source, None, BTreeSet::new(), proposed)
            }
        };
        let announce = async {
            let Some((journal, action)) = workflow else { return Ok(proposed_approval) };
            let text = escaped(&plan);
            let markdown = |limit| {
                let (body, rest) = text.split_at(text.floor_char_boundary(limit));
                let more = if rest.is_empty() { "" } else { "\n\nSee the workflow run for the complete plan." };
                format!("### Delivery plan for `{}` at `{}`\n\n[Workflow run]({})\n\n<pre>{body}</pre>{more}\n", plan.environment, source.id, action.log)
            };
            let lookup = async {
                match pull {
                    Some(pull) => Ok(Some(pull)),
                    None => run.bounded(async || Ok::<_, DeploymentError>(self.github.merged_pull(source, &self.branch).await?)).await,
                }
            };
            let (found, written) = tokio::join!(lookup, append(run, "GITHUB_STEP_SUMMARY", || markdown(1_000_000)));
            let post = async {
                let comment = match found? {
                    Some(number) => Some((number, markdown(60_000))),
                    None if proposed_approval.is_some() && written.is_ok() => None,
                    None => return Ok(None),
                };
                let entry = Entry::new(action.clone(), source, (&self.environment, plan.environment.clone()), preview, supersedes, proposed_approval, comment);
                let entry = journal.remember(run, entry).await?;
                journal.comment(run, &self.github, &entry).await?;
                Ok(entry.approval)
            };
            crate::errors::both(post.await, written).map(|(approval, ())| approval)
        };
        let reported = announce.await;
        let sent = reply.send(&super::Report::Plan(&plan));
        let partial = plan.is_partial().then(|| DeploymentError::PartialPlan(Box::new(plan)));
        let ((), approval) = crate::errors::both(DeploymentError::all(sent.err().into_iter().chain(partial)), reported)?;
        match approval {
            Some(approval) => approval.output(run, &self.github, workflow).await,
            None => Ok(()),
        }
    }
}

// --- [WORKFLOW_RUNS]

impl WorkflowRun {
    pub(super) fn current(revision: Option<Commit>) -> Result<Option<Self>, ReconcileError> {
        if env::var_os("GITHUB_ACTIONS").is_none() || !Approval::requested() {
            return Ok(None);
        }
        let action = revision.and_then(|_| {
            let server = stated("GITHUB_SERVER_URL")?;
            let repository = stated("GITHUB_REPOSITORY")?;
            let id = stated("GITHUB_RUN_ID")?.parse().ok()?;
            let attempt = stated("GITHUB_RUN_ATTEMPT")?.parse().ok()?;
            let log = format!("{server}/{repository}/actions/runs/{id}").parse().ok()?;
            Some(Self { id, attempt, log })
        });
        action.map(Some).ok_or(ReconcileError::PlanAdvanced)
    }
}

// --- [JOB_SUMMARIES]

impl Entry {
    fn summary(&self) -> String {
        let link = match &self.comment {
            Some(Comment::Pending { body, .. }) => return body.to_string(),
            Some(Comment::Published { pull, id, .. }) => self.action.log.join(&format!("../../pull/{pull}#issuecomment-{id}")).ok(),
            None => self.action.log.join(&format!("{}/attempts/{}", self.action.id, self.summary_attempt)).ok(),
        };
        let link = link.as_ref().unwrap_or(&self.action.log);
        format!("### Delivery plan for `{}` at `{}`\n\n[Original plan]({link})\n", self.target, self.source.id)
    }
}

fn escaped(text: impl Display) -> String { text.to_string().replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;") }

pub(super) async fn drift_summary(run: &Run, commit: Commit, report: &crate::drift::Report) -> Result<(), DeploymentError> {
    append(run, "GITHUB_STEP_SUMMARY", || format!("### Resource differences\n\nRelease `{}`\n\n<pre>{}</pre>\n", commit.id, escaped(report))).await
}

async fn append(run: &Run, variable: &str, text: impl FnOnce() -> String) -> Result<(), DeploymentError> {
    let Some(path) = env::var_os(variable) else { return Ok(()) };
    run.bounded(async || {
        let mut file = fs_err::tokio::OpenOptions::new().create(true).append(true).open(path).await?;
        file.write_all(text().as_bytes()).await?;
        Ok(file.flush().await?)
    })
    .await
}
