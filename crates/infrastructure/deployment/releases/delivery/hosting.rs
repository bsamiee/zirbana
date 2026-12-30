use core::fmt::Display;
use std::collections::BTreeSet;
use std::env;
use std::error::Report;

use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana_code_hosts::Commit;
use zirbana_code_hosts::github::{GitHub, actions::Context};
use zirbana_state::StateFailure;
use zirbana_state::records::Fingerprint;

use super::records::{Comment, Entry, Journal};
use super::{Delivery, PLAN_BASIS, Phase, Prepared, Pull, ReconcileError, credential, preview::Active};
use crate::DeploymentError;
use crate::definition::target::{self, Apps};
use crate::errors::Surrounding;
use crate::host::{Host, Run};
use crate::operator::Operator;
use crate::plan::report::{PartialPlan, Plan, Scope};
use crate::plan::{Intended, Original, Proposal, Review};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub(super) struct Approval {
    pub digest: Fingerprint,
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
        let Some(Approval { digest }) = approval else { return Ok(None) };
        let operator = Operator::connecting(run, document, Some(target::environment(document, name)?), host);
        let key = run.bounded(async || Ok::<_, DeploymentError>(initial(&operator, digest).await?.read().await?)).await?;
        Ok(Some(Self { digest, key: key.map(SecretString::from) }))
    }

    pub(super) async fn forget(reviewed: Option<&Self>, run: &Run, document: &Document, name: &Name, host: &Host) {
        let Some(Self { digest, key: Some(_) }) = reviewed else { return };
        let forgetting = run.bounded(async || {
            let operator = Operator::connecting(run, document, Some(target::environment(document, name)?), host);
            Ok::<_, DeploymentError>(initial(&operator, *digest).await?.remove().await?)
        });
        forgetting.await.unwrap_or_else(|error| tracing::warn!(environment = %name, error = %Report::new(error), "the key of the first plan is still in the store"));
    }

    pub(super) async fn proposal<'project>(
        reviewed: Option<&'project Self>,
        run: &Run,
        intended: &'project Intended<'_>,
        host: &'project Host,
        (source, original): (&impl Serialize, Option<Original<'project>>),
    ) -> Result<Proposal<'project>, DeploymentError> {
        let review = match (reviewed, original) {
            (Some(reviewed), original) => Review::Delivery { key: reviewed.key.as_ref(), original },
            (None, Some(original)) => Review::Preview(original),
            (None, None) => Review::Direct,
        };
        let proposal = Proposal::planned(run, intended, &Apps::new(), host, review).await?;
        if let Some(approval) = reviewed {
            (basis(source, proposal.report())? == approval.digest).ok_or(ReconcileError::PlanAdvanced)?;
        }
        Ok(proposal)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [APPROVAL]

async fn initial(operator: &Operator<'_>, digest: Fingerprint) -> Result<zirbana_state::Document<String>, DeploymentError> {
    Ok(operator.store().await?.environment(&operator.name()).document(&format!("delivery-{digest}")))
}

fn basis(source: &impl Serialize, plan: &Plan) -> Result<Fingerprint, DeploymentError> {
    let Scope::Named { basis: Some(state), selection, schemas, .. } = &plan.scope else { return Err(ReconcileError::PlanAdvanced.into()) };
    let executable = plan.executable.as_ref().ok_or(ReconcileError::PlanAdvanced)?;
    executable.0.approval(&(source, state, selection, schemas, &plan.applications, &plan.inputs, &plan.instances, &plan.awaiting_restore))
}

// --- [PREVIEW_RETIREMENT]

impl Active {
    pub(super) async fn deactivate(&self, run: &Run, delivery: Option<&Delivery<'_>>, journal: &Journal) -> Result<(), DeploymentError> {
        let Some(_) = self.deployment else { return Ok(()) };
        let recorded;
        let (github, log) = match delivery {
            Some(delivery) => (&delivery.github, delivery.recorded.as_ref().map(|job| &job.run.url)),
            None => {
                let client = GitHub::client(credential().as_ref())?;
                recorded = run.bounded(async || Ok::<_, DeploymentError>(GitHub::by_id(client, self.preview.source.repository).await?)).await?;
                (&recorded, None)
            }
        };
        journal.retire(run, github, self.name(), log).await
    }
}

// --- [PLANS]

impl Delivery<'_> {
    pub(super) async fn check(&self, source: Commit, send: &mut dyn FnMut(&super::Report<'_>) -> Result<(), DeploymentError>) -> Result<(), DeploymentError> {
        let Prepared { run, definition, host, .. } = &self.prepare(&self.run, source).await?;
        let planned = Box::pin(crate::plan::inspect(run, definition.document(), &self.environment, &Apps::new(), host, false)).await;
        let plan = planned.map_err(|error| definition.with_source(error).within(Some(Surrounding::of(definition.document(), &self.environment))))?;
        let title = format!("### Plan for `{}` with the merge group at `{}`", plan.environment, source.id);
        let written = self.summarize(run, &preformatted(&title, &plan, Context::SUMMARY_LIMIT)).await;
        let sent = send(&super::Report::Plan(&plan));
        let partial = plan.is_partial().then(|| PartialPlan(Box::new(plan)).into());
        DeploymentError::all(sent.err().into_iter().chain(written.err()).chain(partial))
    }

    pub(super) async fn plan(&self, send: &mut dyn FnMut(&super::Report<'_>) -> Result<(), DeploymentError>) -> Result<(), DeploymentError> {
        let pull = self.recorded.as_ref().and_then(|job| job.event.pull());
        let trusted = match pull {
            Some(_) => self.trusted(None).await?,
            None => self.revision().await?,
        };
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
            match &entry.approval {
                Some(_) if entry.is_spent(job.run.attempt) => {
                    posting.await?;
                    if let (Phase::Waiting(reason), _) = journal.recover(self, &trusted, &entry).await? {
                        return self.wait(run, &entry.target, &reason).await;
                    }
                }
                Some(approval) => {
                    let summary = entry.summary();
                    let (posted, written) = tokio::join!(posting, self.summarize(run, &summary));
                    crate::errors::both(posted, written)?;
                    return self.approve(run, approval, record).await;
                }
                None => posting.await?,
            }
        }
        let (source, preview, (plan, proposed_approval)) = match pull {
            Some(number) => {
                let Pull::Stage(template, preview) = self.pull(run, number).await? else { return Ok(()) };
                let checkout = run.bounded(async || Ok::<_, DeploymentError>(self.checkout(preview.source).await?)).await?;
                let host = host.staged(checkout.path().to_owned());
                let state = self.state(&trusted).await?;
                let (document, active) = state.stage(definition.document(), template, preview)?;
                let original = state.original(definition.document(), template, preview);
                let proposing = async {
                    let intended = Intended::read(run, &document, active.name(), &host).await?;
                    self.propose(run, &intended, &host, (&state.subject(trusted.source, &active), original)).await
                };
                let proposed = Box::pin(proposing).await.map_err(|error| definition.with_source(error).within(Some(Surrounding::preview(active.name()))))?;
                self.current(run, trusted.source, preview).await?;
                (preview.source, Some(preview), proposed)
            }
            None => {
                let source = self.recorded.as_ref().map_or(trusted.source, |job| job.commit);
                let proposing = async {
                    (trusted.source == source).ok_or(ReconcileError::RevisionAdvanced)?;
                    crate::releases::rollback::require_delivery(run, definition.document(), &self.environment, host).await?;
                    self.require_current(&trusted, source).await?;
                    let intended = self.intended(run, definition.document(), host).await?;
                    let proposed = self.propose(run, &intended, host, (&source, None)).await?;
                    self.require_current(&trusted, source).await?;
                    Ok::<_, DeploymentError>(proposed)
                };
                let proposed = Box::pin(proposing).await.map_err(|error| definition.with_source(error).within(Some(Surrounding::of(definition.document(), &self.environment))))?;
                (source, None, proposed)
            }
        };
        let announce = async {
            let Some((journal, job)) = record else { return Ok(proposed_approval) };
            let title = format!("### Delivery plan for `{}` at `{}`\n\n[Workflow run]({})", plan.environment, source.id, job.run.url);
            let lookup = async {
                let commits = job.event.commits().iter().copied().filter(|commit| *commit != source).chain([source]);
                match pull {
                    Some(pull) => Ok(BTreeSet::from([pull])),
                    None => run.bounded(async || Ok::<_, DeploymentError>(self.github.merged_pulls(commits, &self.branch).await?)).await,
                }
            };
            let summary = preformatted(&title, &plan, Context::SUMMARY_LIMIT);
            let (found, written) = tokio::join!(lookup, self.summarize(run, &summary));
            let post = async {
                let pulls = found?;
                if pulls.is_empty() && (proposed_approval.is_none() || written.is_err()) {
                    return Ok(None);
                }
                let text = preformatted(&title, &plan, GitHub::COMMENT_LIMIT);
                let entry = Entry::new(job.run.clone(), source, (&self.environment, plan.environment.clone()), preview, proposed_approval, (pulls, text));
                let entry = journal.remember(run, entry).await?;
                journal.comment(run, &self.github, &entry).await?;
                Ok(entry.approval)
            };
            crate::errors::both(post.await, written).map(|(approval, ())| approval)
        };
        let reported = announce.await;
        let sent = send(&super::Report::Plan(&plan));
        let partial = plan.is_partial().then(|| PartialPlan(Box::new(plan)).into());
        let ((), approval) = crate::errors::both(DeploymentError::all(sent.err().into_iter().chain(partial)), reported)?;
        match approval {
            Some(approval) => self.approve(run, &approval, record).await,
            None => Ok(()),
        }
    }

    async fn propose(&self, run: &Run, intended: &Intended<'_>, host: &Host, (source, original): (&impl Serialize, Option<Original<'_>>)) -> Result<(Plan, Option<Approval>), DeploymentError> {
        let Intended { document, environment, .. } = intended;
        let plan = Proposal::planned(run, intended, &Apps::new(), host, Review::Delivery { key: None, original }).await?.into_report();
        if plan.is_partial() || self.job.is_none() {
            return Ok((plan, None));
        }
        let (digest, operator) = (basis(source, &plan)?, Operator::connecting(run, document, Some(target::environment(document, environment)?), host));
        if let Some(key) = plan.executable.as_ref().and_then(|saved| saved.0.key.as_ref()) {
            let keeping = run.bounded(async || {
                let kept = initial(&operator, digest).await?;
                Ok::<_, DeploymentError>(kept.revise(|_| Ok::<_, StateFailure>((key.expose_secret().to_owned(), ()))).await?)
            });
            keeping.await?;
        }
        Ok((plan, Some(Approval { digest })))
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
        let published = self.comments.values().find_map(|comment| match comment {
            Comment::Published(url) => Some(url),
            Comment::Pending(_) => None,
        });
        let linked = || format!("### Delivery plan for `{}` at `{}`\n\n[Original plan]({})\n", self.target, self.source.id, published.unwrap_or(&self.plan));
        self.text.as_ref().map_or_else(linked, ToString::to_string)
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
