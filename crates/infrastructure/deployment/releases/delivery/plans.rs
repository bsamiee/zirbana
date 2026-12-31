use core::fmt::Display;
use std::collections::BTreeSet;

use secrecy::ExposeSecret;
use zirbana_code_hosts::Commit;
use zirbana_code_hosts::github::{GitHub, Publication, actions::Context};
use zirbana_state::StateFailure;
use zirbana_state::records::Fingerprint;

use super::preview::Previews;
use super::records::{Entry, Journal};
use super::{Candidate, Delivery, Phase, Pull, ReconcileError, Report, first_key};
use crate::DeploymentError;
use crate::errors::both;
use crate::host::Run;
use crate::operator::Operator;
use crate::plan::report::Plan;
use crate::plan::{Intended, Original, Purpose, Review, drift};

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Delivery<'_> {
    // --- [PLANS]

    pub(super) async fn check(&self, source: Commit) -> Result<(), DeploymentError> {
        let checking = self.at(source, async |operator| {
            let intended = operator.intended().await?;
            let plan = Box::pin(operator.plan(&intended, Review::default())).await?.plan;
            let title = format!("### Plan for `{}` with the merge group at `{}`", plan.environment, source.id);
            let written = self.summarize(operator.run, &preformatted(&title, &plan, Context::SUMMARY_LIMIT)).await;
            both(self.send(Report::Plan(Box::new(plan))), written).map(drop)
        });
        checking.await
    }

    pub(super) async fn plan(&self) -> Result<(), DeploymentError> {
        let pull = self.recorded.as_ref().and_then(|job| job.event.pull());
        let trusted = self.revision(pull).await?;
        let planning = self.at(trusted, async |operator| {
            let run = operator.run;
            let record = match &self.recorded {
                Some(job) => Some((Journal::open(operator, operator.name()).await?, job)),
                None => None,
            };
            if let Some((journal, job)) = &record
                && let Some(entry) = journal.reviewed(job, pull, None).await?
            {
                let posting = journal.comment(&self.github, &entry);
                match entry.approval {
                    Some(_) if entry.is_spent(job.run.attempt) => {
                        posting.await?;
                        if let (Phase::Waiting(reason), _) = journal.recover(self, &entry).await? {
                            return self.wait(run, &entry.target, &reason).await;
                        }
                    }
                    Some(approval) => {
                        let summary = entry.summary();
                        let (posted, written) = tokio::join!(posting, self.summarize(run, &summary));
                        both(posted, written)?;
                        return self.approve(run, approval, record.as_ref()).await;
                    }
                    None => posting.await?,
                }
            }
            let candidate = match pull {
                None => self.production(operator, trusted)?,
                Some(number) => {
                    let Pull::Stage(template, preview) = self.pull(run, number).await? else { return Ok(()) };
                    Previews::read(operator).await?.stage(trusted, template, preview)?
                }
            };
            let proposing = candidate.staged(self, async |operator, intended, original| self.propose(&candidate, operator, intended, original).await);
            let (plan, approval) = Box::pin(proposing).await.map_err(|error| candidate.located(error))?;
            let announced = match &record {
                Some((journal, job)) => self.announce(journal, job, &candidate, &plan, approval).await,
                None => Ok(approval),
            };
            let ((), approval) = both(self.send(Report::Plan(Box::new(plan))), announced)?;
            match approval {
                Some(approval) => self.approve(run, approval, record.as_ref()).await,
                None => Ok(()),
            }
        });
        planning.await
    }

    async fn propose(&self, candidate: &Candidate<'_>, operator: &Operator<'_>, intended: &Intended<'_>, original: Option<Original<'_>>) -> Result<(Plan, Option<Fingerprint>), DeploymentError> {
        let proposal = operator.plan(intended, Review { purpose: Purpose::Deliver(None), original, ..Review::default() }).await?;
        candidate.require_current(self).await?;
        if self.job.is_none() || proposal.plan.is_partial() {
            return Ok((proposal.plan, None));
        }
        let approval = proposal.approval(&candidate.subject()?)?.ok_or(ReconcileError::PlanAdvanced)?;
        if let Some(key) = proposal.executable.as_ref().and_then(|saved| saved.key.as_ref()) {
            let kept = first_key(&operator.partition().await?, approval);
            operator.run.bounded(async || Ok::<_, DeploymentError>(kept.revise(|_| Ok::<_, StateFailure>((key.expose_secret().to_owned(), ()))).await?)).await?;
        }
        Ok((proposal.plan, Some(approval)))
    }

    async fn announce(&self, journal: &Journal<'_>, job: &Context, candidate: &Candidate<'_>, plan: &Plan, approval: Option<Fingerprint>) -> Result<Option<Fingerprint>, DeploymentError> {
        let (run, source) = (journal.operator.run, candidate.source());
        let title = format!("### Delivery plan for `{}` at `{}`\n\n[Workflow run]({})", plan.environment, source.id, job.run.url);
        let commits = job.event.commits().iter().copied().filter(|commit| *commit != source).chain([source]);
        let looking = async {
            match candidate.preview() {
                Some(preview) => Ok(BTreeSet::from([preview.pull])),
                None => run.bounded(async || Ok::<_, DeploymentError>(self.github.merged_pulls(commits, self.branch.as_ref()).await?)).await,
            }
        };
        let summary = preformatted(&title, plan, Context::SUMMARY_LIMIT);
        let (pulls, written) = tokio::join!(looking, self.summarize(run, &summary));
        let posting = async {
            let pulls = pulls?;
            if pulls.is_empty() && (approval.is_none() || written.is_err()) {
                return Ok(None);
            }
            let entry = journal.remember(Entry::new(job, candidate, approval, pulls, preformatted(&title, plan, GitHub::COMMENT_LIMIT))).await?;
            journal.comment(&self.github, &entry).await?;
            Ok(entry.approval)
        };
        let posted = posting.await;
        both(posted, written).map(|(approval, ())| approval)
    }

    async fn approve(&self, run: &Run, approval: Fingerprint, record: Option<&(Journal<'_>, &Context)>) -> Result<(), DeploymentError> {
        if let Some(job) = &self.job {
            run.bounded(async || Ok::<_, DeploymentError>(job.set_output("basis", &approval.to_string()).await?)).await?;
        }
        if let Some((journal, job)) = record
            && let Err(error) = journal.publish_commit(&self.github, job.run.id).await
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
        let published = self.comments.values().find_map(|comment| if let Publication::Published(url) = comment { Some(url) } else { None });
        let linked = || format!("### Delivery plan for `{}` at `{}`\n\n[Original plan]({})\n", self.target, self.source.id, published.unwrap_or(&self.plan));
        self.text.as_ref().map_or_else(linked, ToString::to_string)
    }
}

pub(super) fn drift_summary(commit: Commit, report: &drift::Report) -> String { preformatted(&format!("### Resource differences\n\nRelease `{}`", commit.id), report, Context::SUMMARY_LIMIT) }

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
