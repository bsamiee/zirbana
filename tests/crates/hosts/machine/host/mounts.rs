use core::{assert_matches, error::Error, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{OsStr, OsString};
use std::path::Path;

use futures::future::join;
use zirbana_machine::commands::Privilege;
use zirbana_machine::files::Content;
use zirbana_machine::mounts::{Directories, Format, Mount};
use zirbana_machine::{Machine, MachineError};
use zirbana_ssh_tests::Container;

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

    async fn directories<R>(&self, work: impl AsyncFnOnce(&Directories<'_, u32>) -> Result<R, MachineError>) -> Result<R, MachineError> {
        self.mount.directories(&self.machine, Path::new(".owners"), work).await
    }

    async fn create(&self, name: &str, owner: u32) -> Result<BTreeMap<String, u32>, MachineError> {
        self.directories(async |directories| directories.create(name, &owner).await.map(|_| directories.owners().clone())).await
    }

    async fn keep(&self, name: &str, owner: u32) -> Result<BTreeMap<String, u32>, MachineError> {
        self.directories(async |directories| directories.keep(name, &owner).await.map(|_| directories.owners().clone())).await
    }

    async fn remove(&self, name: &str) -> Result<(), MachineError> { self.directories(async |directories| directories.remove(name).await).await }

    async fn inspect(&self) -> Result<(BTreeMap<String, u32>, BTreeSet<OsString>), MachineError> {
        self.directories(async |directories| Ok((directories.owners().clone(), directories.untracked().map(OsStr::to_owned).collect()))).await
    }

    async fn write(&self, path: &Path) -> Result<(), MachineError> { self.machine.place([(path, Content::file(self.mount.uuid.as_bytes(), 0o600))], Privilege::Root).await.map(drop) }

    async fn holds(&self, path: &Path) -> Result<bool, MachineError> { Ok(self.machine.read(path, Privilege::Root).await?.as_deref() == Some(self.mount.uuid.as_bytes().as_slice())) }
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_filesystem_covering_the_disk_cannot_receive_a_new_directory() -> Result<(), Box<dyn Error>> {
    let disk = Disk::attach().await?;
    disk.machine.exec(["mount", "-t", "tmpfs", "tmpfs", "/mnt"], &[], Privilege::Root).await?;
    assert_matches!(disk.create("store", 1).await, Err(MachineError::Failed { .. }), "the recorded disk is underneath a different filesystem");
    let files = disk.machine.observe::<()>([Path::new("/mnt/store"), Path::new("/mnt/.owners")], Privilege::Root).await?;
    assert_eq!(files, BTreeMap::new(), "neither publication nor its ownership record belongs on the covering filesystem");
    Ok(())
}

#[tokio::test]
async fn only_an_unfinished_creation_can_publish_a_missing_directory() -> Result<(), Box<dyn Error>> {
    let disk = Disk::attach().await?;
    disk.machine.exec(["mkdir", "/mnt/.owners"], &[], Privilege::Root).await?;
    disk.machine.exec(["chattr", "+i", "/mnt"], &[], Privilege::Root).await?;
    assert_matches!(disk.create("store", 1).await, Err(MachineError::Command { .. }), "publication requires a writable mount root");
    disk.machine.exec(["chattr", "-i", "/mnt"], &[], Privilege::Root).await?;
    let owner = BTreeMap::from([("store".to_owned(), 1)]);
    assert_eq!(disk.keep("store", 1).await?, owner, "the interrupted publication retained the directory's owner");
    disk.machine.exec(["rmdir", "/mnt/store"], &[], Privilege::Root).await?;
    assert_matches!(disk.keep("store", 1).await, Err(MachineError::Failed { .. }), "the published directory was lost");
    assert_eq!(disk.inspect().await?.0, owner, "a missing directory keeps its original ownership");
    Ok(())
}

#[tokio::test]
async fn a_replacement_at_the_same_name_cannot_inherit_the_directory_or_its_deletion() -> Result<(), Box<dyn Error>> {
    let disk = Disk::attach().await?;
    let replacement = Path::new("/mnt/store/entry");
    disk.create("store", 1).await?;
    disk.keep("store", 2).await?;
    let (_, untracked) = disk.inspect().await?;
    disk.machine.exec(["mv", "/mnt/store", "/mnt/original"], &[], Privilege::Root).await?;
    disk.write(replacement).await?;
    assert_matches!(disk.keep("store", 3).await, Err(MachineError::Failed { .. }), "a different inode cannot inherit ownership");
    assert_matches!(disk.remove("store").await, Err(MachineError::Failed { .. }), "deletion belongs to the original inode");
    assert!(disk.holds(replacement).await?, "the replacement must survive both attempts");
    assert_eq!(disk.inspect().await?.0, BTreeMap::from([("store".to_owned(), 2)]), "both refusals preserve the last committed owner");
    let stale = disk.directories(async |directories| {
        disk.machine.exec(["mv", "/mnt/.owners", "/mnt/.former"], &[], Privilege::Root).await?;
        directories.keep("store", &3).await
    });
    assert_matches!(stale.await, Err(MachineError::Failed { .. }), "a lost record cannot turn a replacement into a new adoption");
    let orphans = &untracked | &BTreeSet::from(["original", "store"].map(OsString::from));
    assert_eq!(disk.inspect().await?, (BTreeMap::new(), orphans), "a missing catalog makes both directories untracked");
    let exchanged = disk.directories(async |directories| {
        disk.machine.exec(["mv", "/mnt/store", "/mnt/exchanged"], &[], Privilege::Root).await?;
        disk.machine.exec(["mv", "/mnt/original", "/mnt/store"], &[], Privilege::Root).await?;
        directories.keep("store", &4).await
    });
    assert_matches!(exchanged.await, Err(MachineError::Failed { .. }), "a decision about an unclaimed directory cannot enroll a different inode");
    disk.keep("exchanged", 3).await?;
    let claimed = disk.directories(async |directories| directories.path("exchanged")).await?;
    assert_eq!((claimed.as_path(), disk.holds(&claimed.join("entry")).await?), (Path::new("/mnt/exchanged"), true), "a fresh decision claims the displaced directory with its data");
    Ok(())
}

#[tokio::test]
async fn an_interrupted_removal_cannot_reopen_and_a_retry_leaves_the_neighbor_owned() -> Result<(), Box<dyn Error>> {
    let disk = Disk::attach().await?;
    let [name, neighbor] = ["file\tstore", "shared"];
    assert_matches!(
        Box::pin(join(disk.create(name, 1), disk.create(neighbor, 2))).await,
        (Ok(left), Ok(right)) if left.is_empty() && right.contains_key(name) || right.is_empty() && left.contains_key(neighbor),
        "the second creator must observe the first directory's ownership"
    );
    let entry = Path::new("/mnt/shared/entry");
    let [nested, immutable] = ["neighbor", "held"].map(|child| format!("/mnt/{name}/{child}"));
    disk.write(entry).await?;
    disk.machine.exec(["mkdir", &nested], &[], Privilege::Root).await?;
    disk.machine.exec(["mount", "--bind", "/mnt/shared", &nested], &[], Privilege::Root).await?;
    assert_matches!(disk.remove(name).await, Err(MachineError::Failed { .. }), "the neighbor is mounted inside the directory");
    disk.machine.exec(["umount", &nested], &[], Privilege::Root).await?;
    disk.machine.exec(["touch", &immutable], &[], Privilege::Root).await?;
    disk.machine.exec(["chattr", "+i", &immutable], &[], Privilege::Root).await?;
    assert_matches!(disk.remove(name).await, Err(MachineError::Command { .. }), "an immutable file interrupts deletion");
    assert_matches!(disk.keep(name, 1).await, Err(MachineError::Failed { .. }), "a partially deleted tree must stay closed");
    disk.directories(async |directories| directories.require_removable(name)).await?;
    assert_eq!(disk.machine.observe::<()>([Path::new("/mnt").join(name).as_path()], Privilege::Root).await?, BTreeMap::new(), "nothing can open what is left of it");
    disk.machine.exec(["chattr", "-R", "-i", "/mnt/.owners"], &[], Privilege::Root).await?;
    disk.remove(name).await?;
    disk.directories(async |directories| directories.path(neighbor)).await?;
    assert_eq!((disk.inspect().await?.0, disk.holds(entry).await?), (BTreeMap::from([(neighbor.to_owned(), 2)]), true), "the interrupted owner retires on retry");
    Ok(())
}
