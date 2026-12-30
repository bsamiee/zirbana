use core::time::Duration;
use std::collections::BTreeSet;

use schemars::JsonSchema;
use serde::Deserialize;
use tokio::time::sleep;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::{Address, Id, Kind, Segment};

use super::{Answered, Operation, Reply, Single, declared, operations};
use crate::definition::target;
use crate::host::{Host, Run};
use crate::operator::Operator;
use crate::releases::rollouts::{self, OpenRollout, Status};
use crate::state::controllers::installed;
use crate::{DeploymentError, FailureClass};

// --- [VALUES] --------------------------------------------------------------------------

const LOOK: Duration = Duration::from_secs(5);

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct Progress {
    #[arg(help = "The named environment")]
    pub environment: Name,
    #[arg(value_name = "APP", help = "Show these apps alone, such as `app:shop`. Defaults to every app")]
    #[serde(default)]
    pub apps: Vec<Id<{ Kind::App }>>,
}

impl Operation for Progress {
    type Answer<'answer> = Single<Status>;

    async fn answer(self, lifetime: &Run, host: &Host, reply: Reply<'_, Self>) -> Result<Answered, DeploymentError> {
        let Self { environment, apps } = self;
        let apps = apps.into_iter().collect();
        let status = declared(lifetime, host, Some(&environment), async |run, document| {
            let operator = Operator::connecting(run, document, Some(target::environment(document, &environment)?), host);
            run.bounded(async || rollouts::status(&operator, &apps).await).await
        });
        reply.send(&status.await?)
    }
}

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct Continue {
    #[arg(help = "The named environment")]
    pub environment: Name,
    #[arg(help = "The app whose new version takes its next step, such as `app:shop`")]
    pub app: Id<{ Kind::App }>,
}

impl Operation for Continue {
    type Answer<'answer> = Single<Status>;

    async fn answer(self, lifetime: &Run, host: &Host, reply: Reply<'_, Self>) -> Result<Answered, DeploymentError> {
        let Self { environment, app } = self;
        let status = declared(lifetime, host, Some(&environment), async |run, document| {
            let operator = Operator::connecting(run, document, Some(target::environment(document, &environment)?), host);
            rollouts::promote(run, &operator, &app).await?;
            Box::pin(followed(run, &operator, (document, &environment, host), &app)).await
        });
        let (status, stranded) = status.await?;
        Answered::with(reply.send(&status), stranded)
    }
}

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct Abort {
    #[arg(help = "The named environment")]
    pub environment: Name,
    #[arg(help = "The app that returns to its former version, such as `app:shop`")]
    pub app: Id<{ Kind::App }>,
    #[arg(long, help = "Why, as the record of the release will say it")]
    pub reason: Option<String>,
}

impl Operation for Abort {
    type Answer<'answer> = Single<Status>;

    async fn answer(self, lifetime: &Run, host: &Host, reply: Reply<'_, Self>) -> Result<Answered, DeploymentError> {
        let Self { environment, app, reason } = self;
        let status = declared(lifetime, host, Some(&environment), async |run, document| {
            let operator = Operator::connecting(run, document, Some(target::environment(document, &environment)?), host);
            rollouts::abort(run, &operator, &app, reason.unwrap_or_else(|| "a person took it back".to_owned())).await?;
            Box::pin(followed(run, &operator, (document, &environment, host), &app)).await
        });
        let (status, stranded) = status.await?;
        Answered::with(reply.send(&status), stranded)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn followed(run: &Run, operator: &Operator<'_>, (document, environment, host): (&Document, &Name, &Host), app: &Id<{ Kind::App }>) -> Result<(Status, Option<DeploymentError>), DeploymentError> {
    let apps = BTreeSet::from([app.clone()]);
    let is_led = run.bounded(async || Ok::<_, DeploymentError>(document.state.is_some() && installed(&operator.store().await?.environment(&operator.name())).await?)).await?;
    let reading = async || run.bounded(async || rollouts::status(operator, &apps).await).await;
    let mut status = reading().await?;
    while !is_led && underway(&status).next().is_some() {
        Box::pin(rollouts::tick(run, document, environment, host)).await?;
        status = reading().await?;
        let stranded = underway(&status).map(OpenRollout::stranded).collect::<Option<Vec<_>>>().filter(|reasons| !reasons.is_empty());
        if let Some(reasons) = stranded {
            let failure = DeploymentError::reported(FailureClass::Unavailable, reasons.join("; ")).at(Address::from(app).child(Segment::Release));
            return Ok((status, Some(failure)));
        }
        let pausing = run.bounded(async || {
            sleep(LOOK).await;
            Ok::<_, DeploymentError>(())
        });
        pausing.await?;
    }
    Ok((status, None))
}

fn underway(status: &Status) -> impl Iterator<Item = &OpenRollout> { status.apps.values().filter_map(|app| app.rollout.as_ref()).filter(|rollout| !rollout.is_paused()) }

// --- [COMPOSITION] ---------------------------------------------------------------------

operations! {
    release status: Read Progress, "Show which release each app and host runs, and how far a new version is";
    release continue: Change Continue, "Pass the step that a new version waits at, or go on without waiting for its comparison";
    release abort: Change Abort, "Return an app to its former version while a new one takes over";
}
