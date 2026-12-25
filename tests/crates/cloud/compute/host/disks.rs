use core::num::NonZero;

use uuid::Uuid;
use zirbana_accounts::Recorded;
use zirbana_accounts_tests::bought;
use zirbana_compute::disks::{Change, Placement, Request};

use crate::cloud::{Cloud, GIBIBYTE, Outcome, settled};

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_disk_grows_and_moves_onto_and_off_a_machine() -> Outcome<()> {
    let cloud = Cloud::start().await?;
    let (disks, owner, request) = (cloud.disks(), Uuid::new_v4(), Uuid::new_v4());
    let machine = cloud.machines().require(&cloud.adopted(Uuid::new_v4()).await?).await?;
    let made = bought(disks, Request { bytes: GIBIBYTE, kind: None, snapshot: None }, owner).await?;
    let held = Recorded { identity: made.identity, owner: Some(owner) };
    let (id, doubled) = (&held.identity.id, GIBIBYTE.saturating_mul(const { NonZero::new(2).unwrap() }));
    settled(disks, id, |disk| disk.ready && disk.observed.bytes == Some(GIBIBYTE.get()) && disk.observed.attached.is_empty()).await?;

    disks.change(&held, &Change::Grow(doubled), request).await?;
    settled(disks, id, |disk| disk.observed.bytes == Some(doubled.get())).await?;
    let place = Placement { machine: &machine, interface: Some("/dev/sdf") };
    disks.change(&held, &Change::Attach(place), request).await?;
    let attached = settled(disks, id, |disk| disk.ready && !disk.observed.attached.is_empty()).await?;
    assert_eq!(attached.observed.attached.first().map(|attachment| attachment.machine.as_str()), Some(machine.identity.id.as_str()));
    assert!(disks.remove(&held, request).await.is_err_and(|error| error.rejected()), "an attached disk stays");
    disks.change(&held, &Change::Detach(place), request).await?;
    settled(disks, id, |disk| disk.ready && disk.observed.attached.is_empty()).await?;
    Ok(())
}
