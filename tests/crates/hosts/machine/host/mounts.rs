use core::{assert_matches, error::Error, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::path::Path;

use futures::future::join;
use zirbana_machine::commands::Privilege;
use zirbana_machine::mounts::{DirectoryChange, Format, Mount};
use zirbana_machine::{Machine, MachineError};
use zirbana_ssh_tests::Container;

// --- [VALUES] --------------------------------------------------------------------------

const CATALOG: &str = ".owners";

// --- [FIXTURES] ------------------------------------------------------------------------

struct Disk {
    machine: Machine,
    mount: Mount,
    _container: Container,
}

impl Disk {
    async fn attach() -> Result<Self, Box<dyn Error>> {
        let (container, client) = Container::start().await?;
        let machine = Machine::from(client);
        Format::Ext4.install(&machine, Duration::from_mins(2)).await?;
        let uuid = container.mount_ext4("/disk", "/mnt")?.parse()?;
        let mount = Mount { path: "/mnt".into(), uuid, format: Format::Ext4 };
        Ok(Self { machine, mount, _container: container })
    }

    async fn apply(&self, change: DirectoryChange<u32>) -> Result<BTreeMap<String, u32>, MachineError> {
        self.mount.directories(&self.machine, Path::new(CATALOG), async |records, _| Ok((records.clone(), change))).await
    }

    async fn inspect(&self) -> Result<(BTreeMap<String, u32>, BTreeSet<OsString>), MachineError> {
        self.mount.directories(&self.machine, Path::new(CATALOG), async |records, names| Ok(((records.clone(), names.clone()), DirectoryChange::<u32>::Inspect))).await
    }
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_filesystem_covering_the_disk_cannot_receive_a_new_directory() -> Result<(), Box<dyn Error>> {
    let disk = Disk::attach().await?;
    disk.machine.exec(["mount", "-t", "tmpfs", "tmpfs", "/mnt"], &[], Privilege::Root).await?;
    let create = DirectoryChange::Create { name: "store".to_owned(), record: 1 };
    assert_matches!(disk.apply(create).await, Err(MachineError::Command { .. }), "the recorded disk is underneath a different filesystem");
    let files = disk.machine.existing([Path::new("/mnt/store"), Path::new("/mnt/.owners")], Privilege::Root).await?;
    assert_eq!(files, BTreeSet::new(), "neither publication nor its ownership record belongs on the covering filesystem");
    Ok(())
}

#[tokio::test]
async fn only_an_unfinished_creation_can_publish_a_missing_directory() -> Result<(), Box<dyn Error>> {
    let disk = Disk::attach().await?;
    let name = "store".to_owned();
    disk.machine.exec(["mkdir", "/mnt/.owners"], &[], Privilege::Root).await?;
    disk.machine.exec(["chattr", "+i", "/mnt"], &[], Privilege::Root).await?;
    let create = DirectoryChange::Create { name: name.clone(), record: 1 };
    assert_matches!(disk.apply(create).await, Err(MachineError::Command { .. }), "publication requires a writable mount root");
    disk.machine.exec(["chattr", "-i", "/mnt"], &[], Privilege::Root).await?;
    let keep = DirectoryChange::Keep { name: name.clone(), record: 1 };
    let pending = disk.apply(keep.clone()).await?;
    let owner = BTreeMap::from([(name, 1)]);
    assert_eq!(pending, owner, "the interrupted publication retained the directory's owner");
    disk.machine.exec(["rmdir", "/mnt/store"], &[], Privilege::Root).await?;
    assert_matches!(disk.apply(keep).await, Err(MachineError::Command { .. }), "the published directory was lost");
    assert_eq!(disk.apply(DirectoryChange::Inspect).await?, owner, "a missing directory keeps its original ownership");
    Ok(())
}

#[tokio::test]
async fn a_replacement_at_the_same_name_cannot_inherit_the_directory_or_its_deletion() -> Result<(), Box<dyn Error>> {
    let disk = Disk::attach().await?;
    let name = "store".to_owned();
    disk.apply(DirectoryChange::Create { name: name.clone(), record: 1 }).await?;
    disk.apply(DirectoryChange::Keep { name: name.clone(), record: 2 }).await?;
    let (_, untracked) = disk.inspect().await?;
    disk.machine.exec(["mv", "/mnt/store", "/mnt/original"], &[], Privilege::Root).await?;
    let replacement = Path::new("/mnt/store/entry");
    let value = disk.mount.uuid.as_bytes();
    disk.machine.write(replacement, value, 0o600, Privilege::Root).await?;
    let keep = DirectoryChange::Keep { name: name.clone(), record: 3 };
    assert_matches!(disk.apply(keep.clone()).await, Err(MachineError::Command { .. }), "a different inode cannot inherit ownership");
    assert_matches!(disk.apply(DirectoryChange::Remove { name: name.clone() }).await, Err(MachineError::Command { .. }), "deletion belongs to the original inode");
    assert_eq!(disk.machine.read(replacement, Privilege::Root).await?.as_deref(), Some(value.as_slice()), "the replacement must survive both attempts");
    assert_eq!(disk.apply(DirectoryChange::Inspect).await?, BTreeMap::from([(name.clone(), 2)]), "both refusals preserve the last committed owner");
    let stale = disk
        .mount
        .directories(&disk.machine, Path::new(CATALOG), async |_, _| {
            disk.machine.exec(["mv", "/mnt/.owners", "/mnt/.former"], &[], Privilege::Root).await?;
            Ok::<_, MachineError>(((), keep))
        })
        .await;
    assert_matches!(stale, Err(MachineError::Command { .. }), "a lost record cannot turn a replacement into a new adoption");
    let orphans = &untracked | &BTreeSet::from([OsString::from("original"), OsString::from(&name)]);
    assert_eq!(disk.inspect().await?, (BTreeMap::new(), orphans), "a missing catalog makes both directories untracked");
    let exchanged = disk
        .mount
        .directories(&disk.machine, Path::new(CATALOG), async |_, _| {
            disk.machine.exec(["mv", "/mnt/store", "/mnt/exchanged"], &[], Privilege::Root).await?;
            disk.machine.exec(["mv", "/mnt/original", "/mnt/store"], &[], Privilege::Root).await?;
            Ok::<_, MachineError>(((), DirectoryChange::Keep { name, record: 4_u32 }))
        })
        .await;
    assert_matches!(exchanged, Err(MachineError::Command { .. }), "a decision about an unclaimed directory cannot enroll a different inode");
    let current = "exchanged".to_owned();
    let previous = disk.apply(DirectoryChange::Keep { name: current.clone(), record: 3 }).await?;
    let claimed = disk.apply(DirectoryChange::Read { name: current.clone() }).await?;
    let contents = disk.machine.read(Path::new("/mnt/exchanged/entry"), Privilege::Root).await?;
    assert_eq!((previous, claimed, contents.as_deref()), (BTreeMap::new(), BTreeMap::from([(current, 3)]), Some(value.as_slice())), "a fresh decision claims the displaced directory with its data");
    Ok(())
}

#[tokio::test]
async fn an_interrupted_removal_cannot_reopen_and_a_retry_leaves_the_neighbor_owned() -> Result<(), Box<dyn Error>> {
    let disk = Disk::attach().await?;
    let [name, neighbor] = ["file\tstore", "shared"].map(str::to_owned);
    let store = disk.apply(DirectoryChange::Create { name: name.clone(), record: 1 });
    let shared = disk.apply(DirectoryChange::Create { name: neighbor.clone(), record: 2 });
    assert_matches!(
        join(store, shared).await,
        (Ok(left), Ok(right)) if left.is_empty() && right.contains_key(&name) || right.is_empty() && left.contains_key(&neighbor),
        "the second creator must observe the first directory's ownership"
    );
    let remove = DirectoryChange::Remove { name: name.clone() };
    let nested = format!("/mnt/{name}/neighbor");
    let immutable = format!("/mnt/{name}/held");
    let entry = Path::new("/mnt/shared/entry");
    let value = disk.mount.uuid.as_bytes();
    disk.machine.write(entry, value, 0o600, Privilege::Root).await?;
    disk.machine.exec(["mkdir", &nested], &[], Privilege::Root).await?;
    disk.machine.exec(["mount", "--bind", "/mnt/shared", &nested], &[], Privilege::Root).await?;
    assert_matches!(disk.apply(remove.clone()).await, Err(MachineError::Command { .. }), "the neighbor is mounted inside the directory");
    disk.machine.exec(["umount", &nested], &[], Privilege::Root).await?;
    disk.machine.exec(["touch", &immutable], &[], Privilege::Root).await?;
    disk.machine.exec(["chattr", "+i", &immutable], &[], Privilege::Root).await?;
    assert_matches!(disk.apply(remove.clone()).await, Err(MachineError::Command { .. }), "an immutable file interrupts deletion");
    let keep = DirectoryChange::Keep { name: name.clone(), record: 1 };
    assert_matches!(disk.apply(keep).await, Err(MachineError::Command { .. }), "a partially deleted tree must stay closed");
    let held = disk.apply(DirectoryChange::PreviewRemoval { name: name.clone() }).await?;
    disk.machine.exec(["find", "/mnt", "-name", "held", "-exec", "chattr", "-i", "{}", "+"], &[], Privilege::Root).await?;
    disk.apply(remove).await?;
    let remaining = disk.apply(DirectoryChange::Read { name: neighbor.clone() }).await?;
    assert_eq!(disk.machine.read(entry, Privilege::Root).await?.as_deref(), Some(value.as_slice()), "the neighbor kept its data");
    assert_eq!((held, remaining), (BTreeMap::from([(name, 1), (neighbor.clone(), 2)]), BTreeMap::from([(neighbor, 2)])), "the interrupted owner retires on retry");
    Ok(())
}
