use jiff::civil::Date;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana::reference::{Address, EnvironmentAddress};

use super::{choice, describe, operations};
use crate::DeploymentError;
use crate::images::ImageReport;
use crate::observation::cost;
use crate::plan::drift;
use crate::rotation::{Course, Plan, Requested, Rotated};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
#[schemars(transform = describe::<Self>)]
pub struct BillingPeriod {
    #[arg(long = "billed-from", required = false, requires = "until", help = "Read account billing for a date range starting on this UTC date")]
    #[schemars(with = "String", extend("format" = "date"))]
    pub from: Date,
    #[arg(long = "billed-until", required = false, requires = "from", help = "End date excluded from account billing reads")]
    #[schemars(with = "String", extend("format" = "date"))]
    pub until: Date,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema, derive_more::Display, derive_more::From)]
#[serde(tag = "kind", content = "value", rename_all = "camelCase")]
pub enum RotateReport {
    Plan(Plan),
    Rotated(Rotated),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

choice! {
    Course {
        Withdraw { #[arg(long, help = "Return to the former logins and end the new ones, for as long as no former login has ended")] withdraw: bool } => Self::Withdraw,
        Renew {
            #[arg(value_name = "ADDRESS", help = "The installed services, apps or machines to rotate. Defaults to every supported credential")]
            addresses: Vec<Address>,
        } => Self::Renew(addresses.into_iter().collect()),
    }
}

// --- [COMPOSITION] ---------------------------------------------------------------------

operations! {
    drift: Read Drift(environment) = |operator| operator.drift() => drift::Report: drift::Report::into_failures,
        "Compare declared, recorded and observed resources and report differences";

    inventory: Read Inventory(environment) {
        #[arg(long, help = "List only objects with no matching declaration")]
        undeclared: bool,
    } = |operator| operator.account_objects(undeclared) => drift::Inventory, "List objects visible in the environment's configured accounts";

    cost: Read Cost(environment) {
        #[command(flatten)]
        billed: Option<BillingPeriod>,
    } = |operator| operator.costs(billed.map(|BillingPeriod { from, until }| from..until)) => cost::Report, "Report provider catalog tariffs and optional account billing evidence";

    images: Replace Images(Target::Local) {
        #[arg(long, help = "Remove the images nothing needs. Without it, they are listed")]
        apply: bool,
    } = |context| context.images(apply) => ImageReport, "Show why each image of the backend stays in its registry, and remove those nothing needs";

    rotate: Change Rotate(environment) {
        #[arg(long, help = "Resume or retrieve the recorded rotation by ID")]
        id: Option<Uuid>,
        #[arg(long, help = "Carry the plan out")]
        apply: bool,
        #[arg(long, help = "Let the programs that the plan names stop while they get their new login")]
        interrupt: bool,
        #[command(flatten)]
        #[serde(default)]
        course: Course,
    } = |operator| async {
        let requested = Requested { course, id, interrupt };
        Ok::<(RotateReport, Vec<_>), DeploymentError>(if apply {
            let (rotated, failure) = Box::pin(operator.rotate(requested)).await?;
            let failures = failure.into_iter().chain(rotated.failures()).collect();
            (rotated.into(), failures)
        } else {
            let plan = Box::pin(operator.rotation(requested)).await?;
            let failures = plan.failures().collect();
            (plan.into(), failures)
        })
    } => RotateReport, "Show which programs new credentials replace, or issue them and retire the former ones";

    grant list: Read Grants(environment) = |operator| operator.list_grants() => GrantList: GrantList::into_failures,
        "List what the environment lends and borrows, who uses it, and what each import waits for";

    grant revoke: Change Revoke(environment, "The named environment that lends the object") {
        #[arg(help = "The object as `grant list` names it, such as app:api/database:db")]
        object: Address,
        #[arg(help = "The environment that loses its access, such as shop/production")]
        consumer: EnvironmentAddress,
        #[arg(long, help = "End the access. Without it, the answer names the programs that would lose it")]
        apply: bool,
        #[arg(long, help = "Take a revocation back, so that the next apply issues a login again")]
        withdraw: bool,
    } = |operator| operator.revoke_grant(&object, &consumer, withdraw, apply) => RevocationReport, "Show which programs lose their access to a lent object, or end it with its sessions at once";
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use crate::grants::access::{BorrowedObject, GrantList, LentObject, LoginStage, ProgramUse, Revocation, RevocationReport};
