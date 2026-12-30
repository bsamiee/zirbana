use core::{num::NonZero, time::Duration};

use serde_json::Value;
use uuid::Uuid;
use zirbana_accounts::{Observation, Supplier};
use zirbana_accounts_tests::{Internet, Outcome, bought, keeps_the_contract};
use zirbana_volumes::filesystems::{MountTarget, MountTargetRequest, Request, SharedFilesystem, Snapshot};

// --- [MODULES] -------------------------------------------------------------------------

mod aws;
mod azure;
mod google;
mod offers;

// --- [VALUES] --------------------------------------------------------------------------

const TEBIBYTE: NonZero<u64> = NonZero::new(1 << 40).unwrap();

// --- [FIXTURES] ------------------------------------------------------------------------

fn at<'value>(value: &'value Value, pointer: &str) -> &'value Value { value.pointer(pointer).unwrap_or(&Value::Null) }

fn merged(object: Value, fields: Value) -> Value {
    match (object, fields) {
        (Value::Object(object), Value::Object(fields)) => Value::Object(object.into_iter().chain(fields).collect()),
        (object, _) => object,
    }
}

async fn ordered(filesystems: &dyn Supplier<SharedFilesystem>, request: Request<'_>) -> Outcome<Observation<SharedFilesystem>> {
    let owner = Uuid::new_v4();
    let made = bought(filesystems, request, owner).await?;
    let reference = filesystems.record(&made, Some(owner)).await?;
    Ok(filesystems.settle(&reference, &request, Uuid::new_v4(), Duration::from_mins(10)).await?)
}

async fn mounted(targets: &dyn Supplier<MountTarget>, filesystem: &Observation<SharedFilesystem>, subnet: &str) -> Outcome<Observation<MountTarget>> {
    bought(targets, MountTargetRequest { filesystem, subnet, security_groups: None }, Uuid::new_v4()).await
}

async fn keeps_the_contract_of_filesystems(internet: &Internet, filesystems: &dyn Supplier<SharedFilesystem>, request: Request<'static>) -> Outcome {
    keeps_the_contract::<SharedFilesystem, _>(internet, filesystems, async || Ok(()), |()| request).await
}

async fn keeps_the_contract_of_mount_targets(
    internet: &Internet,
    filesystems: &dyn Supplier<SharedFilesystem>,
    targets: &dyn Supplier<MountTarget>,
    request: Request<'static>,
    subnet: &'static str,
) -> Outcome {
    let stage = async || ordered(filesystems, request).await;
    keeps_the_contract::<MountTarget, _>(internet, targets, stage, |filesystem| MountTargetRequest { filesystem, subnet, security_groups: None }).await
}

async fn keeps_the_contract_of_snapshots(internet: &Internet, filesystems: &dyn Supplier<SharedFilesystem>, snapshots: &dyn Supplier<Snapshot>, request: Request<'static>) -> Outcome {
    keeps_the_contract::<Snapshot, _>(internet, snapshots, async || ordered(filesystems, request).await, |filesystem| filesystem).await
}
