use uuid::Uuid;
use zirbana_compute::machines::{Change, DiskDisposition, DiskRetention, MachineIdentity};

use crate::cloud::{Cloud, Outcome, SIZE, finished};

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn an_adopted_machine_changes_for_its_owner_and_leaves_with_its_disk() -> Outcome<()> {
    let cloud = Cloud::start().await?;
    let (machines, larger, owner) = (cloud.machines(SIZE), cloud.machines("t3.small"), Uuid::new_v4());
    let machine = cloud.launched().await?;
    let held = MachineIdentity { id: &machine.id, immutable: &machine.id, owner: Some(owner) };
    let stranger = MachineIdentity { owner: Some(Uuid::new_v4()), ..held };
    let status = async |operation: &_| machines.status(operation).await;

    assert_eq!((machines.recover(owner, None).await?, machines.is_adopted(held).await?), (None, false), "a machine someone else made carries no owner");
    finished(machines.adopt(held).await?.operation, status).await?;
    let recovered = machines.recover(owner, None).await?.and_then(|receipt| receipt.id);
    assert_eq!((recovered.as_ref(), machines.adopt(held).await?.operation), (Some(&machine.id), None), "a second adoption asks for nothing");
    assert!(machines.adopt(stranger).await.is_err_and(|error| error.rejected()), "an owned machine is not adopted again");

    assert!(machines.update(stranger, Change::Power(false), Uuid::new_v4()).await.is_err_and(|error| error.rejected()), "another owner changes nothing");
    assert!(larger.update(held, Change::Resize, Uuid::new_v4()).await.is_err_and(|error| error.rejected()), "a running machine keeps its size");
    assert!(machines.delete(held, DiskDisposition::uniform(DiskRetention::Retain), Uuid::new_v4()).await.is_err_and(|error| error.rejected()), "a running machine stays");

    finished(machines.update(held, Change::Power(false), Uuid::new_v4()).await?.operation, status).await?;
    finished(larger.update(held, Change::Resize, Uuid::new_v4()).await?.operation, status).await?;
    let resized = machines.read(&machine.id).await?.ok_or("the machine is gone")?;
    assert_eq!((resized.is_stopped(), larger.matches_size(&resized)), (true, true));

    let disposition = DiskDisposition::uniform(DiskRetention::Delete);
    finished(machines.update(held, Change::DiskRetention(disposition), Uuid::new_v4()).await?.operation, status).await?;
    finished(machines.delete(held, disposition, Uuid::new_v4()).await?.operation, status).await?;
    assert_eq!((machines.is_deleted(held).await?, machines.recover(owner, None).await?), (true, None));
    Ok(())
}
