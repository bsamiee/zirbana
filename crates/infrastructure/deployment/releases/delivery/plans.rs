use core::fmt::Display;
use std::collections::BTreeSet;

use futures::future::OptionFuture;
use uuid::Uuid;
use zirbana_code_hosts::Commit;
use zirbana_code_hosts::github::{GitHub, Publication, actions::Context};

use super::preview::Previews;
use super::records::{Entry, Journal};
use super::{Candidate, Delivery, Phase, Pull, Report};
use crate::DeploymentError;
use crate::errors::both;
use crate::host::Run;
use crate::plan::report::Plan;
use crate::plan::{Extent, Proposal, Purpose, Review};
use crate::releases::reviews::unadmitted;

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Delivery<'_> {
    // --- [PLANS]

    pub(super) async fn check(&self, source: Commit) -> Result<(), DeploymentError> {
        let checking = self.at(source, async |operator| {
            let intended = operator.declared().await?;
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
            let (run, journal) = (operator.run, Journal::open(operator, operator.name()).await?);
            if let Some(job) = &self.recorded
                && let Some(entry) = journal.reviewed(job, pull, None).await?
            {
                let posting = journal.comment(&self.github, &entry);
                match entry.approval() {
                    Some(_) if entry.workflow.attempt < job.run.attempt && entry.phase != Phase::Planned => {
                        posting.await?;
                        if let (Phase::Waiting(reason), _) = journal.recover(self, &entry).await? {
                            return self.wait(run, &entry.target, &reason).await;
                        }
                    }
                    Some(approval) => {
                        let published = entry.comments.values().find_map(|comment| if let Publication::Published(url) = comment { Some(url) } else { None });
                        let linked = || format!("### Delivery plan for `{}` at `{}`\n\n[Original plan]({})\n", entry.target, entry.source.id, published.unwrap_or(&entry.plan));
                        let summary = entry.text.as_ref().map_or_else(linked, ToString::to_string);
                        let (posted, written) = tokio::join!(posting, self.summarize(run, &summary));
                        both(posted, written)?;
                        return self.approve(&journal, approval).await;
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
            let proposing = candidate.intending(self, None, async |operator, intended, original| {
                let Proposal { plan, executable, .. } = operator.plan(intended, Review { extent: Extent::Apps(Purpose::Deliver), original, .. }).await?;
                candidate.require_current(self).await?;
                if self.job.is_none() || plan.is_partial() {
                    return Ok((plan, None));
                }
                let saved = executable.ok_or_else(|| unadmitted(operator.name()))?;
                journal.keep(&saved).await?;
                Ok((plan, Some(saved.revision.id)))
            });
            let (plan, approval) = Box::pin(proposing).await.map_err(|error| candidate.located(error))?;
            let announced = match &self.recorded {
                Some(job) => self.announce(&journal, job, &candidate, &plan, approval).await,
                None => Ok(()),
            };
            both(self.send(Report::Plan(Box::new(plan))), announced)?;
            OptionFuture::from(approval.map(|approval| self.approve(&journal, approval))).await.unwrap_or(Ok(()))
        });
        planning.await
    }

    async fn announce(&self, journal: &Journal<'_>, job: &Context, candidate: &Candidate<'_>, plan: &Plan, approval: Option<Uuid>) -> Result<(), DeploymentError> {
        let (run, source) = (journal.operator.run, candidate.source);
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
                return Ok(());
            }
            let entry = Entry::new(job, candidate, approval, pulls, preformatted(&title, plan, GitHub::COMMENT_LIMIT));
            journal.remember(&entry).await?;
            journal.comment(&self.github, &entry).await
        };
        let posted = posting.await;
        both(posted, written).map(drop)
    }

    async fn approve(&self, journal: &Journal<'_>, approval: Uuid) -> Result<(), DeploymentError> {
        if let Some(job) = &self.job {
            journal.operator.run.bounded(async || Ok::<_, DeploymentError>(job.set_output("basis", &approval.to_string()).await?)).await?;
        }
        if let Some(job) = &self.recorded
            && let Err(error) = journal.publish(&self.github, approval, None).await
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

pub(super) fn preformatted(title: &str, report: impl Display, limit: usize) -> String {
    const MORE: &str = "\n\nSee the workflow run for the complete report.";
    let text = report.to_string().replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
    let document = |text: &str, more: &str| format!("{title}\n\n<pre>{text}</pre>{more}\n");
    Some(document(&text, "")).filter(|whole| whole.len() <= limit).unwrap_or_else(|| {
        let room = limit.saturating_sub(document("", MORE).len());
        let start = text.split_at(text.floor_char_boundary(room)).0;
        document(start.rsplit_once('\n').map_or(start, |(lines, _)| lines), MORE)
    })
}
