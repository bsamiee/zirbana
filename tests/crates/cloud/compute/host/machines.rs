use uuid::Uuid;
use zirbana_accounts::{Lookup, Provider, Recorded, Refusal, Resource, Standing};
use zirbana_compute::machines::{Change, DiskDisposition, DiskRetention, Machine, Power, Size};

use crate::cloud::{Cloud, Outcome, settled};

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn an_adopted_machine_changes_for_its_owner_and_leaves_with_its_disk() -> Outcome<()> {
    let cloud = Cloud::start().await?;
    let (machines, owner, request) = (cloud.machines(), Uuid::new_v4(), Uuid::new_v4());
    let held = Recorded { identity: cloud.launched().await?.identity, owner: Some(owner) };
    let stranger = Recorded { owner: Some(Uuid::new_v4()), ..held.clone() };
    let refusal = |outcome: Result<_, zirbana_accounts::ProviderError>| outcome.err().and_then(|error: zirbana_accounts::ProviderError| error.refusal());
    let id = &held.identity.id;
    let larger = Size::Named("t3.small".to_owned());
    let resize = Change::Resize(&larger);

    let running = machines.read(Lookup::Id(id)).await?.ok_or("the machine is gone")?;
    let standings = [resize, Change::Power(Power::On)].map(|change| Machine::compare(&running, &change, Provider::Aws));
    assert_eq!(standings, [Standing::Refused(Refusal::State("it changes size while stopped")), Standing::Settled]);
    assert_eq!((running.owner, machines.read(Lookup::Owner(owner)).await?), (None, None), "a machine someone else made carries no owner");
    machines.adopt(&held).await?;
    assert_eq!(machines.read(Lookup::Owner(owner)).await?.map(|found| found.identity), Some(held.identity.clone()));
    assert_eq!(refusal(machines.adopt(&stranger).await), Some(Refusal::Foreign), "an owned machine is not adopted again");

    assert_eq!(refusal(machines.change(&stranger, &Change::Power(Power::Off), request).await), Some(Refusal::Foreign), "another owner changes nothing");
    assert!(refusal(machines.change(&held, &resize, request).await).is_some(), "a running machine keeps its size");
    assert!(refusal(machines.remove(&held, request).await).is_some(), "a running machine stays");

    let is_done = |change: Change<'static>| move |found: &_| Machine::compare(found, &change, Provider::Aws) == Standing::Settled;
    machines.change(&held, &Change::Power(Power::Off), request).await?;
    settled(machines, id, is_done(Change::Power(Power::Off))).await?;
    machines.change(&held, &resize, request).await?;
    settled(machines, id, |found| Machine::compare(found, &resize, Provider::Aws) == Standing::Settled).await?;

    let disposition = Change::Retain(DiskDisposition::uniform(DiskRetention::Delete));
    machines.change(&held, &disposition, request).await?;
    settled(machines, id, is_done(disposition)).await?;
    machines.remove(&held, request).await?;
    assert_eq!((machines.read(Lookup::Id(id)).await?, machines.read(Lookup::Owner(owner)).await?), (None, None));
    Ok(())
}
