use zirbana::reference::{Id, Kind};

use super::{Partial, operations, request};
use crate::releases::rollouts::Status;

// --- [TYPES] ---------------------------------------------------------------------------

#[request(environment)]
pub struct Progress {
    #[arg(value_name = "APP", help = "Show these apps alone, such as `app:shop`. Defaults to every app")]
    #[serde(default)]
    pub apps: Vec<Id<{ Kind::App }>>,
}

#[request(environment)]
pub struct Continue {
    #[arg(help = "The app whose new version takes its next step, such as `app:shop`")]
    pub app: Id<{ Kind::App }>,
}

#[request(environment)]
pub struct Abort {
    #[arg(help = "The app that returns to its former version, such as `app:shop`")]
    pub app: Id<{ Kind::App }>,
    #[arg(long, help = "Why, as the record of the release will say it")]
    pub reason: Option<String>,
}

// --- [COMPOSITION] ---------------------------------------------------------------------

operations! {
    release status: Read Progress(apps) = operator.release_status(&apps.into_iter().collect()) => Status, "Show which release each app and host runs, and how far a new version is";
    release continue: Change Continue(app) = operator.continue_release(&app) => Partial<Status>, "Pass the step that a new version waits at, or go on without waiting for its comparison";
    release abort: Change Abort(app, reason) = operator.abort_release(&app, reason.unwrap_or_else(|| "a person took it back".to_owned())) => Partial<Status>,
        "Return an app to its former version while a new one takes over";
}
