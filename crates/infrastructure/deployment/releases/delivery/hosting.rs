use core::fmt::Display;
use std::{collections::BTreeSet, env, path::PathBuf};

use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use serde_with::{base64::Base64, serde_as};
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana_code_hosts::{Commit, GitHub, actions::Context};
use zirbana_state::records::Fingerprint;

use super::records::{Comment, Entry, Journal};
use super::{Delivery, PLAN_BASIS, Prepared, Pull, ReconcileError, credential, preview::Active};
use crate::DeploymentError;
use crate::definition::target::{self, Apps};
use crate::host::paths::{EngineHome, Location};
use crate::host::{Host, Run};
use crate::operator::Operator;
use crate::plan::report::{Plan, Scope};
use crate::plan::{Original, Proposal, Review, seal, unseal};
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
    pub(super) fn requested() -> bool { env::var_os(PLAN_BASIS).is_some() }

    pub(super) fn received() -> Result<Option<Self>, DeploymentError> {
        env::var_os(PLAN_BASIS).filter(|value| !value.is_empty()).map(|value| zirbana::decoding::read(value.as_encoded_bytes()).map_err(|_| ReconcileError::PlanAdvanced.into())).transpose()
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
                let operator = Operator::connecting(run, document, Some(target::environment(document, name)?), host);
                Some(unseal::<String>(run, &operator, &sealed).await?.into())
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
        (source, original): (&impl Serialize, Option<Original<'project>>),
    ) -> Result<Proposal<'project>, DeploymentError> {
        let review = match (reviewed, original) {
            (Some(reviewed), original) => Review::Delivery { key: reviewed.key.as_ref(), original },
            (None, Some(original)) => Review::Preview(original),
            (None, None) => Review::Direct,
        };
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
    let store = EngineHome::User(&host.home).path(Location::Store).join(document.backend.as_ref());
    let partition = document.environment(name).is_some_and(|named| named.preview).then_some(".previews");
    store.join(partition.unwrap_or_default()).join(name.as_ref()).join(format!("delivery-{digest}"))
}

fn basis(source: &impl Serialize, plan: &Plan) -> Result<Fingerprint, DeploymentError> {
    let Scope::Named { basis: Some(state), selection, schemas, .. } = &plan.scope else { return Err(ReconcileError::PlanAdvanced.into()) };
    let executable = plan.executable.as_ref().ok_or(ReconcileError::PlanAdvanced)?;
    executable.0.approval(&(source, state, selection, schemas, &plan.applications, &plan.inputs, &plan.instances, &plan.awaiting_restore))
}

// --- [PREVIEW_RETIREMENT]

impl Active {
    pub(super) async fn deactivate(&self, run: &Run, delivery: Option<&Delivery<'_>>, journal: &Journal) -> Result<(), DeploymentError> {
        if self.deployments.is_empty() {
            return Ok(());
        }
        let recorded;
        let (github, log) = match delivery {
            Some(delivery) => (&delivery.github, delivery.recorded.as_ref().map(|job| &job.run.url)),
            None => {
                let client = GitHub::client(credential().as_ref())?;
                recorded = run.bounded(async || Ok::<_, DeploymentError>(GitHub::by_id(client, self.preview.source.repository).await?)).await?;
                (&recorded, None)
            }
        };
        journal.retire(run, github, &self.deployments, log).await
    }
}

// --- [PLANS]

impl Delivery<'_> {
    pub(super) async fn plan(&self, reply: &mut dyn Reply<crate::requests::releases::Delivery>) -> Result<(), DeploymentError> {
        let pull = self.recorded.as_ref().and_then(|job| job.event.pull());
        let trusted = self.trusted(self.recorded.as_ref().filter(|_| pull.is_none())).await?;
        let Prepared { run, definition, host, .. } = &trusted;
        let records = match &self.recorded {
            Some(_) => Some(Journal::open(&trusted, &self.environment).await?),
            None => None,
        };
        let record = records.as_ref().zip(self.recorded.as_ref());
        if let Some((journal, job)) = record
            && let Some(entry) = journal.reviewed(run, job, pull, None).await?
        {
            let posting = journal.comment(run, &self.github, &entry);
            if let Some(approval) = &entry.approval {
                let summary = entry.summary();
                let (posted, written) = tokio::join!(posting, self.summarize(run, &summary));
                crate::errors::both(posted, written)?;
                return self.approve(run, approval, record).await;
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
                let original = state.original(definition.document(), template);
                let proposed =
                    Box::pin(self.propose(run, &document, active.name(), &host, (&state.subject(trusted.source, &active), original))).await.map_err(|error| definition.with_source(error))?;
                self.current(run, trusted.source, preview).await?;
                (preview.source, Some(preview), active.deployments, proposed)
            }
            None => {
                let source = self.recorded.as_ref().map_or(trusted.source, |job| job.commit);
                let proposing = async {
                    (trusted.source == source).ok_or(ReconcileError::RevisionAdvanced)?;
                    crate::releases::rollback::require_delivery(run, definition.document(), &self.environment, host).await?;
                    let proposed = self.propose(run, definition.document(), &self.environment, host, (&source, None)).await?;
                    (self.head(run).await? == source).ok_or(ReconcileError::RevisionAdvanced)?;
                    Ok::<_, DeploymentError>(proposed)
                };
                let proposed = Box::pin(proposing).await.map_err(|error| definition.with_source(error).within(Some(self.environment.clone())))?;
                (source, None, BTreeSet::new(), proposed)
            }
        };
        let announce = async {
            let Some((journal, job)) = record else { return Ok(proposed_approval) };
            let title = format!("### Delivery plan for `{}` at `{}`\n\n[Workflow run]({})", plan.environment, source.id, job.run.url);
            let lookup = async {
                match pull {
                    Some(pull) => Ok(Some(pull)),
                    None => run.bounded(async || Ok::<_, DeploymentError>(self.github.merged_pull(source, &self.branch).await?)).await,
                }
            };
            let summary = preformatted(&title, &plan, Context::SUMMARY_LIMIT);
            let (found, written) = tokio::join!(lookup, self.summarize(run, &summary));
            let post = async {
                let comment = match found? {
                    Some(number) => Some((number, preformatted(&title, &plan, GitHub::COMMENT_LIMIT))),
                    None if proposed_approval.is_some() && written.is_ok() => None,
                    None => return Ok(None),
                };
                let entry = Entry::new(job.run.clone(), source, (&self.environment, plan.environment.clone()), preview, supersedes, proposed_approval, comment);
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
            Some(approval) => self.approve(run, &approval, record).await,
            None => Ok(()),
        }
    }

    async fn propose(
        &self,
        run: &Run,
        document: &Document,
        name: &Name,
        host: &Host,
        (source, original): (&impl Serialize, Option<Original<'_>>),
    ) -> Result<(Plan, Option<Approval>), DeploymentError> {
        let plan = Proposal::planned(run, document, name, &Apps::new(), host, Review::Delivery { key: None, original }).await?.into_report();
        if plan.is_partial() || self.job.is_none() {
            return Ok((plan, None));
        }
        let (digest, operator) = (basis(source, &plan)?, Operator::connecting(run, document, Some(target::environment(document, name)?), host));
        let initial = match plan.executable.as_ref().and_then(|saved| saved.0.key.as_ref()) {
            None => None,
            Some(key) => match seal(run, &operator, &key.expose_secret()).await? {
                Some(sealed) => Some(sealed),
                None => {
                    zirbana_filesystem::replace(&local(host, document, name, digest), Some(0o600), key.expose_secret().as_bytes())?;
                    Some(Vec::new())
                }
            },
        };
        Ok((plan, Some(Approval { digest, initial })))
    }

    async fn approve(&self, run: &Run, approval: &Approval, record: Option<(&Journal, &Context)>) -> Result<(), DeploymentError> {
        if let Some(job) = &self.job {
            let basis = serde_json::to_string(approval)?;
            run.bounded(async || Ok::<_, DeploymentError>(job.set_output("basis", &basis).await?)).await?;
        }
        if let Some((journal, job)) = record
            && let Err(error) = journal.publish_commit(run, &self.github, job.run.id).await
        {
            tracing::warn!(run = %job.run.id, %error, "GitHub delivery status remains pending");
        }
        Ok(())
    }

    pub(super) async fn summarize(&self, run: &Run, markdown: &str) -> Result<(), DeploymentError> {
        match &self.job {
            Some(job) => run.bounded(async || Ok(job.summarize(markdown).await?)).await,
            None => Ok(()),
        }
    }
}

// --- [REPORTS]

impl Entry {
    fn summary(&self) -> String {
        let plan = match &self.comment {
            Some(Comment::Pending { body, .. }) => return body.to_string(),
            Some(Comment::Published { url, .. }) => url,
            None => &self.plan,
        };
        format!("### Delivery plan for `{}` at `{}`\n\n[Original plan]({plan})\n", self.target, self.source.id)
    }
}

pub(super) fn drift_summary(commit: Commit, report: &crate::plan::drift::Report) -> String {
    preformatted(&format!("### Resource differences\n\nRelease `{}`", commit.id), report, Context::SUMMARY_LIMIT)
}

fn preformatted(title: &str, report: impl Display, limit: usize) -> String {
    const MORE: &str = "\n\nSee the workflow run for the complete report.";
    let text = report.to_string().replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
    let document = |text: &str, more: &str| format!("{title}\n\n<pre>{text}</pre>{more}\n");
    Some(document(&text, "")).filter(|whole| whole.len() <= limit).unwrap_or_else(|| {
        let room = limit.saturating_sub(document("", MORE).len());
        let start = text.split_at(text.floor_char_boundary(room)).0;
        document(start.rsplit_once('\n').map_or(start, |(lines, _)| lines), MORE)
    })
}
