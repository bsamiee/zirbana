use uuid::Uuid;
use zirbana_accounts::{Lookup, Provider, Refusal, Resource, Standing};
use zirbana_compute::machines::{Change, DiskDisposition, DiskRetention, Machine, Power, Size};

use crate::cloud::{Cloud, Outcome, settled};

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_machine_stops_before_it_is_resized_or_removed() -> Outcome<()> {
    let cloud = Cloud::start().await?;
    let (machines, request) = (cloud.machines(), Uuid::new_v4());
    let held = cloud.adopted(Uuid::new_v4()).await?;
    let id = &held.identity.id;
    let larger = Size::Named("t3.small".to_owned());
    let (off, resize) = (Change::Power(Power::Off), Change::Resize(&larger));
    let disposition = Change::Retain(DiskDisposition::uniform(DiskRetention::Delete));
    let is_state = |answer: Result<_, zirbana_accounts::ProviderError>| answer.is_err_and(|error: zirbana_accounts::ProviderError| matches!(error.refusal(), Some(Refusal::State(_))));
    assert!(is_state(machines.change(&held, &resize, request).await) && is_state(machines.remove(&held, request).await), "a running machine keeps its size and stays");

    for change in [off, resize, disposition] {
        machines.change(&held, &change, request).await?;
        settled(machines, id, |found| Machine::compare(found, &change, Provider::Aws) == Standing::Settled).await?;
    }
    machines.remove(&held, request).await?;
    assert_eq!(machines.read(Lookup::Id(id)).await?, None);
    Ok(())
}
