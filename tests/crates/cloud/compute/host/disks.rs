use core::num::NonZero;

use uuid::Uuid;
use zirbana_accounts::Lookup;
use zirbana_compute::machines::MachineIdentity;

use crate::cloud::{Cloud, GIBIBYTE, Outcome, finished};

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_disk_keeps_its_owner_through_growth_attachment_and_snapshots() -> Outcome<()> {
    let cloud = Cloud::start().await?;
    let (disks, owner, maker) = (cloud.disks(), Uuid::new_v4(), Uuid::new_v4());
    let status = async |operation: &_| disks.status(operation).await;
    let machine = cloud.adopted(maker).await?;
    let holder = MachineIdentity { id: &machine.id, immutable: &machine.id, owner: Some(maker) };

    finished(disks.create(GIBIBYTE, None, owner).await?.operation, status).await?;
    let disk = disks.read(Lookup::Owner(owner)).await?.ok_or("the disk has no owner")?;
    assert_eq!((disk.observed.bytes, disk.observed.attached.len()), (Some(GIBIBYTE.get()), 0));
    let doubled = GIBIBYTE.saturating_mul(const { NonZero::new(2).unwrap() });
    assert!(disks.grow(&disk.identity, doubled, Some(Uuid::new_v4()), Uuid::new_v4()).await.is_err_and(|error| error.rejected()), "another owner grows nothing");
    finished(disks.grow(&disk.identity, doubled, Some(owner), Uuid::new_v4()).await?.operation, status).await?;

    finished(disks.attach(&disk.identity, holder, Some("/dev/sdf"), Some(owner), Uuid::new_v4()).await?.operation, status).await?;
    let attached = disks.read(Lookup::Id(&disk.identity.id)).await?.ok_or("the disk is gone")?;
    assert_eq!((attached.observed.bytes, attached.observed.attached.first().map(|held| held.machine.as_str())), (Some(doubled.get()), Some(machine.id.as_str())));
    assert!(disks.delete(&attached, Uuid::new_v4()).await.is_err_and(|error| error.rejected()), "an attached disk stays");

    let copy = Uuid::new_v4();
    finished(disks.create_snapshot(&disk.identity, Some(owner), copy).await?.operation, status).await?;
    let snapshot = disks.read_snapshot(Some(&disk.identity), Lookup::Owner(copy)).await?.ok_or("the snapshot has no owner")?;
    finished(disks.detach(&disk.identity, holder, Some("/dev/sdf"), Some(owner), Uuid::new_v4()).await?.operation, status).await?;
    finished(disks.delete_snapshot(Some(&disk.identity), &snapshot, Uuid::new_v4()).await?.operation, status).await?;
    let detached = disks.read(Lookup::Id(&disk.identity.id)).await?.ok_or("the disk is gone")?;
    finished(disks.delete(&detached, Uuid::new_v4()).await?.operation, status).await?;
    assert_eq!(disks.read(Lookup::Owner(owner)).await?, None);
    Ok(())
}
