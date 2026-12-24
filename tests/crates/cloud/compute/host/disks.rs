use core::num::NonZero;

use futures::TryStreamExt;
use uuid::Uuid;
use zirbana_accounts::{Lookup, Recorded, Refusal};
use zirbana_compute::disks::{Change, Placement, Request};

use crate::cloud::{Cloud, GIBIBYTE, Outcome, settled};

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_disk_keeps_its_owner_through_growth_attachment_and_snapshots() -> Outcome<()> {
    let cloud = Cloud::start().await?;
    let (disks, snapshots, owner, request) = (cloud.disks(), cloud.snapshots(), Uuid::new_v4(), Uuid::new_v4());
    let holder = cloud.adopted(Uuid::new_v4()).await?;
    let machine = cloud.machines().require(&holder).await?;

    let created = disks.create(Request { bytes: GIBIBYTE, kind: None, snapshot: None }, owner).await?;
    let id = created.id.ok_or("the disk has no ID")?;
    let unattached = settled(disks, &id, |disk| disk.ready).await?;
    assert_eq!((unattached.observed.bytes, unattached.observed.attached.len(), unattached.is_owned_by(owner)), (Some(GIBIBYTE.get()), 0, true));
    let held = Recorded { identity: unattached.identity.clone(), owner: Some(owner) };
    let doubled = Change::Grow(GIBIBYTE.saturating_mul(const { NonZero::new(2).unwrap() }));
    let stranger = Recorded { owner: Some(Uuid::new_v4()), ..held.clone() };
    assert_eq!(disks.change(&stranger, &doubled, request).await.err().and_then(|error| error.refusal()), Some(Refusal::Foreign), "another owner grows nothing");
    disks.change(&held, &doubled, request).await?;
    settled(disks, &id, |disk| disk.observed.bytes == Some(2 * GIBIBYTE.get())).await?;

    let place = Placement { machine: &machine, interface: Some("/dev/sdf") };
    disks.change(&held, &Change::Attach(place), request).await?;
    let attached = settled(disks, &id, |disk| disk.ready && !disk.observed.attached.is_empty()).await?;
    assert_eq!(attached.observed.attached.first().map(|attachment| attachment.machine.as_str()), Some(machine.identity.id.as_str()));
    assert!(disks.remove(&held, request).await.is_err_and(|error| error.rejected()), "an attached disk stays");

    let copy = Uuid::new_v4();
    let taken = snapshots.create(&attached, copy).await?.id.ok_or("the snapshot has no ID")?;
    let snapshot = settled(snapshots, &taken, |snapshot| snapshot.ready).await?;
    assert_eq!((snapshot.observed.source.as_deref(), snapshot.is_owned_by(copy)), (Some(id.as_str()), true));
    snapshots.remove(&Recorded { identity: snapshot.identity, owner: Some(copy) }, request).await?;
    disks.change(&held, &Change::Detach(place), request).await?;
    settled(disks, &id, |disk| disk.ready && disk.observed.attached.is_empty()).await?;

    let listed = disks.discover().try_collect::<Vec<_>>().await?;
    assert!(listed.iter().any(|found| found.identity == held.identity) && listed.iter().any(|found| found.owner.is_none()), "discovery shows owned and unmarked disks");
    disks.remove(&held, request).await?;
    assert_eq!(disks.read(Lookup::Owner(owner)).await?, None);
    Ok(())
}
