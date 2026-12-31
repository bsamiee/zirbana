use core::{assert_matches, error::Error};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use futures::future::join;
use jiff::Timestamp;
use rstest::rstest;
use tempfile::TempDir;
use tokio::io::AsyncReadExt;
use uuid::Uuid;
use zirbana_machine::files::Content;
use zirbana_machine::{Machine, MachineError};
use zirbana_ssh_tests::Container;
use zirbana_volumes::catalog::{Catalog, Entry, Listing, OwnedEntry, Volume};
use zirbana_volumes::mounts::{DiskFilesystem, Format, Mount, Source};
use zirbana_volumes::{Attributes, Contents, Data, Folders, Permissions, Restored, Summary, Tree, VolumeError, VolumeRefusal, Writers};

use super::machines::WITHIN;

// --- [FIXTURES] ------------------------------------------------------------------------

struct Disk {
    machine: Machine,
    mount: Mount,
    _container: Container,
}

impl Disk {
    async fn attach(system: &str) -> Result<Self, Box<dyn Error>> { Self::formatted(system, Format::Ext4).await }

    async fn formatted(system: &str, format: Format) -> Result<Self, Box<dyn Error>> {
        let (container, client) = Container::on(system).await?;
        let machine = Machine::from(client);
        let (package, create): (_, &[&str]) = match format {
            Format::Ext4 => ("e2fsprogs", &["mkfs.ext4", "-q", "-F"]),
            Format::Xfs => ("xfsprogs", &["mkfs.xfs", "-q"]),
        };
        machine.ensure_program(create.first().ok_or("no program makes the filesystem")?, package, WITHIN).await?;
        let filesystem = DiskFilesystem { uuid: container.mount_disk(create, "/mnt")?.parse()?, format };
        Ok(Self { machine: machine.root(), mount: Mount { path: "/mnt".into(), source: Source::Device(filesystem) }, _container: container })
    }

    async fn catalog<R>(&self, work: impl AsyncFnOnce(Catalog<u32>) -> Result<R, VolumeError>) -> Result<R, VolumeError> { self.mount.catalog(&self.machine, work).await }

    async fn create(&self, name: &str, id: u128, contents: Contents, owner: u32) -> Result<(BTreeSet<String>, Volume), VolumeError> {
        let creating = async |catalog: Catalog<u32>| {
            let names = catalog.owners().map(|(name, _)| name.to_owned()).collect();
            match catalog.entry(name).await? {
                Entry::Vacant(entry) => Ok((names, entry.create(Uuid::from_u128(id), contents, &Permissions { .. }, owner).await?)),
                taken => taken.owned().map(|entry| (names, entry.volume())),
            }
        };
        self.catalog(creating).await
    }

    async fn owner(&self, name: &str) -> Result<Result<Option<u32>, VolumeRefusal>, VolumeError> {
        let looking = async |catalog: Catalog<u32>| {
            let owner = catalog.owner(name).copied();
            catalog.entry(name).await?.owned().map(|_| owner)
        };
        match self.catalog(looking).await {
            Ok(owner) => Ok(Ok(owner)),
            Err(VolumeError::Volume { refusal, .. }) => Ok(Err(refusal)),
            Err(failure) => Err(failure),
        }
    }

    async fn remove(&self, name: &str) -> Result<(), VolumeError> { self.catalog(async |catalog: Catalog<u32>| catalog.entry(name).await?.removal().await?.run().await).await }

    async fn exec(&self, command: &[&str]) -> Result<(), MachineError> { self.machine.exec(command).await.map(drop) }

    async fn has(&self, path: impl AsRef<Path>) -> Result<bool, MachineError> { Ok(!self.machine.observe::<()>([path.as_ref()]).await?.is_empty()) }

    async fn write(&self, volume: &Volume, content: &str) -> Result<PathBuf, Box<dyn Error>> {
        let Volume::Data(data) = volume else { return Err("the volume holds no data".into()) };
        let entry = data.path().join("entry");
        self.machine.place([(entry.as_path(), Content::file(content, 0o640))]).await?;
        Ok(entry)
    }
}

async fn captured(data: &Data) -> Result<Vec<u8>, Box<dyn Error>> {
    let mut archive = Vec::new();
    let capture = data.snapshots().capture::<VolumeError>(Uuid::from_u128(1), &[], WITHIN, WITHIN, async { Ok(()) }).await?;
    capture.read().await?.read_to_end(&mut archive).await?;
    capture.discard().await?;
    Ok(archive)
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_filesystem_covering_the_disk_cannot_receive_a_volume() -> Result<(), Box<dyn Error>> {
    let disk = Disk::attach("debian").await?;
    disk.exec(&["mount", "-t", "tmpfs", "tmpfs", "/mnt"]).await?;
    assert!(disk.create("store", 1, Contents::Data, 1).await.is_err(), "the recorded disk is underneath a different filesystem");
    assert!(!disk.has("/mnt/.volumes").await?, "neither the volume nor its record belongs on the covering filesystem");
    Ok(())
}

#[tokio::test]
async fn a_creation_that_stopped_finds_its_own_volume_and_a_lost_one_is_not_made_again() -> Result<(), Box<dyn Error>> {
    let disk = Disk::attach("debian").await?;
    disk.create("neighbor", 2, Contents::Data, 2).await?;
    let directory = disk.mount.directory(Uuid::from_u128(1));
    let path = directory.to_str().ok_or("the directory is no UTF-8")?;
    disk.exec(&["mkdir", path]).await?;
    disk.exec(&["chattr", "+i", "/mnt/.volumes"]).await?;
    assert!(disk.create("store", 1, Contents::Data, 1).await.is_err(), "nobody can name the volume in an immutable catalog");
    let folders = async || disk.machine.exec(["find", path, "-mindepth", "1", "-type", "d"]).await;
    let made = folders().await?;
    disk.exec(&["chattr", "-i", "/mnt/.volumes"]).await?;
    assert_eq!(disk.owner("store").await?, Err(VolumeRefusal::Vacant));
    disk.create("store", 1, Contents::Data, 1).await?;
    assert_eq!((disk.owner("store").await?, folders().await?), (Ok(Some(1)), made), "the second call takes the folder of the first");
    disk.exec(&["mv", path, "/root/store"]).await?;
    assert_eq!((disk.owner("store").await?, disk.create("store", 1, Contents::Data, 1).await.is_err()), (Err(VolumeRefusal::Missing), true));
    assert!(!disk.has(path).await?, "missing files keep their record and stay missing");
    Ok(())
}

#[tokio::test]
async fn volumes_say_their_names_and_kinds_when_the_catalog_is_lost() -> Result<(), Box<dyn Error>> {
    let disk = Disk::attach("debian").await?;
    let (_, store) = disk.create("store", 1, Contents::Data, 1).await?;
    disk.create("dataset", 2, Contents::Versions, 2).await?;
    let entry = disk.write(&store, "kept").await?;
    disk.exec(&["sh", "-c", "mv /mnt/.volumes/lock /mnt/.volumes/*.json /root/"]).await?;
    let unrecorded = disk.catalog(async |catalog: Catalog<u32>| Ok(catalog.unrecorded().map(str::to_owned).collect::<Vec<_>>())).await?;
    assert_eq!((unrecorded, disk.owner("store").await?), (vec!["dataset".to_owned(), "store".to_owned()], Err(VolumeRefusal::Unrecorded)));
    let adopting = async |catalog: Catalog<u32>| match catalog.entry("dataset").await? {
        Entry::Unrecorded(entry) => entry.adopt(3).await,
        other => other.owned().map(OwnedEntry::volume),
    };
    assert_matches!(disk.catalog(adopting).await?, Volume::Versions(_));
    assert_matches!(disk.remove("store").await, Err(VolumeError::Volume { refusal: VolumeRefusal::Unrecorded, .. }), "nobody deletes what has no owner");
    assert_eq!((disk.owner("dataset").await?, disk.machine.read(&entry).await?.as_deref()), (Ok(Some(3)), Some(b"kept".as_slice())));
    Ok(())
}

#[tokio::test]
async fn a_volume_whose_lock_names_no_record_waits_for_a_person_and_the_catalog_does_not() -> Result<(), Box<dyn Error>> {
    const WRITE: &str = r#"printf %s "$2" 1<>"$1""#;
    let disk = Disk::attach("debian").await?;
    let (_, store) = disk.create("store", 1, Contents::Data, 1).await?;
    let (entry, lock) = (disk.write(&store, "whole").await?, store.directory().join("lock"));
    let write = async |path: &Path, name: &str| disk.exec(&["sh", "-c", WRITE, "sh", path.to_str().ok_or_else(|| disk.machine.malformed("path of a lock", None))?, name]).await;
    let name = String::from_utf8(disk.machine.read(&lock).await?.ok_or("the volume has no lock file")?)?;
    write(&lock, "torn").await?;
    assert_eq!((name.len(), disk.owner("store").await?), (36, Err(VolumeRefusal::Unreadable)));
    assert_matches!(disk.remove("store").await, Err(VolumeError::Volume { refusal: VolumeRefusal::Unreadable, .. }));
    assert_matches!(disk.create("store", 1, Contents::Data, 1).await, Err(VolumeError::Volume { refusal: VolumeRefusal::Unreadable, .. }));
    write(&lock, &format!("{name}\n")).await?;
    let Volume::Data(data) = &store else { return Err("the volume holds no data".into()) };
    data.permit(&Permissions { mode: Some(0o700), .. }).await?;
    assert_eq!(
        (disk.owner("store").await?, disk.machine.read(&entry).await?.as_deref()),
        (Ok(Some(1)), Some(b"whole".as_slice())),
        "its own record again, also after a change behind a newline of `echo`"
    );

    write(Path::new("/mnt/.volumes/lock"), "torn").await?;
    assert_eq!(disk.owner("store").await?, Err(VolumeRefusal::Unrecorded), "the volume says its name, and nobody else knows its owner");
    Ok(())
}

#[tokio::test]
async fn a_removal_that_stopped_leaves_nothing_to_open_and_the_neighbor_untouched() -> Result<(), Box<dyn Error>> {
    let disk = Disk::attach("debian").await?;
    let [name, neighbor] = ["file\tstore", "shared"];
    let (left, right) = Box::pin(join(disk.create(name, 1, Contents::Data, 1), disk.create(neighbor, 2, Contents::Data, 2))).await;
    let ((left, volume), (right, shared)) = (left?, right?);
    assert_eq!(left.len() + right.len(), 1, "one creator sees the volume of the other: {left:?} and {right:?}");
    let (entry, kept) = (disk.write(&volume, "gone").await?, disk.write(&shared, "kept").await?);
    let (entry, files) = (entry.to_str().ok_or("the entry is no UTF-8")?, entry.parent().and_then(Path::to_str).ok_or("the files are no UTF-8")?);
    disk.exec(&["mkdir", "/program"]).await?;
    disk.exec(&["mount", "--bind", files, "/program"]).await?;
    assert_matches!(disk.remove(name).await, Err(VolumeError::InUse { mounts, .. }) if mounts.contains(Path::new("/program")), "a program still has its files");
    disk.exec(&["umount", "/program"]).await?;
    disk.exec(&["chattr", "+i", entry]).await?;
    assert_matches!(disk.remove(name).await, Err(VolumeError::Machine(_)), "an immutable file stops the deletion");
    assert_eq!(disk.owner(name).await?, Err(VolumeRefusal::Removing), "what is left of it cannot be opened");
    disk.exec(&["chattr", "-i", entry]).await?;
    disk.remove(name).await?;
    let owners = disk.catalog(async |catalog: Catalog<u32>| Ok(catalog.owners().map(|(name, owner)| (name.to_owned(), *owner)).collect::<BTreeMap<_, _>>())).await?;
    assert_eq!((owners, disk.has(volume.directory()).await?), (BTreeMap::from([(neighbor.to_owned(), 2)]), false));
    assert_eq!(disk.machine.read(&kept).await?.as_deref(), Some(b"kept".as_slice()));
    Ok(())
}

#[tokio::test]
async fn a_copy_names_the_attributes_its_target_cannot_hold_and_the_next_one_does_not_try_them_again() -> Result<(), Box<dyn Error>> {
    let (disk, target) = (Disk::attach("debian").await?, Path::new("/plain/files"));
    disk.machine.ensure_program("setfattr", "attr", WITHIN).await?;
    let (_, volume) = disk.create("uploads", 1, Contents::Data, 1).await?;
    let entry = disk.write(&volume, "first").await?;
    disk.exec(&["setfattr", "-n", "user.team", "-v", "media", entry.to_str().ok_or("the entry is no UTF-8")?]).await?;
    disk.exec(&["mkdir", "/plain"]).await?;
    disk.exec(&["mount", "-t", "ramfs", "ramfs", "/plain"]).await?;
    let source = Tree::new(disk.machine.clone(), entry.parent().ok_or("the entry has no folder")?);
    let first = source.copy(target, None, Attributes::ALL, Writers::Running, WITHIN).await?;
    assert_eq!(first.attributes, Attributes { acls: true, xattrs: false }, "{}", first.remarks);
    let last = source.copy(target, None, first.attributes, Writers::Stopped(&[]), WITHIN).await?;
    assert_eq!((last.attributes, last.remarks.as_str()), (first.attributes, "the filesystem takes no extended attributes of these files"), "rsync refused nothing any more");
    assert_eq!(disk.machine.read(&target.join("entry")).await?.as_deref(), Some(b"first".as_slice()));
    Ok(())
}

#[tokio::test]
async fn files_move_into_another_volume_while_their_programs_write_and_the_last_copy_alone_can_be_installed() -> Result<(), Box<dyn Error>> {
    let disk = Disk::attach("debian").await?;
    let ((_, former), (_, next)) = (disk.create("uploads", 1, Contents::Data, 1).await?, disk.create("moving", 2, Contents::Data, 2).await?);
    let entry = disk.write(&former, "first").await?;
    let (Volume::Data(former), Volume::Data(next)) = (former, next) else { return Err("a volume holds no data".into()) };
    next.permit(&Permissions { owner: Some("1000:1000".parse()?), mode: Some(0o750) }).await?;
    let restoration = next.restoration(Uuid::from_u128(3));
    let writers = [(&disk.machine, &disk.mount)];
    restoration.copy(&former.path(), Writers::Running, WITHIN).await?;
    assert_matches!(restoration.install().await, Err(VolumeError::Unstaged { .. }), "programs wrote during the copy");
    disk.machine.place([(entry.as_path(), Content::file("second", 0o640))]).await?;
    assert_eq!(restoration.copy(&former.path(), Writers::Stopped(&writers), WITHIN).await?, "", "Ext4 keeps every attribute of Ext4");
    let moved = restoration.install().await?;
    restoration.discard().await?;
    let root = disk.machine.exec([Path::new("stat"), Path::new("-c"), Path::new("%a %u:%g"), &moved.path()]).await?;
    assert_eq!((disk.machine.read(&moved.path().join("entry")).await?.as_deref(), root.trim_ascii()), (Some(b"second".as_slice()), b"750 1000:1000".as_slice()));

    let rename = async |name| disk.catalog(async |catalog: Catalog<u32>| catalog.entry("moving").await?.owned()?.rename(name).await).await;
    assert_matches!(rename("uploads").await, Err(VolumeError::Volume { refusal: VolumeRefusal::Taken { .. }, .. }));
    let Volume::Data(renamed) = rename("archive").await? else { return Err("the volume holds no data".into()) };
    assert_eq!(renamed.path(), moved.path(), "a new name moves no file");
    let listed = disk.mount.volumes::<u32>(&disk.machine).await?.into_values().map(|Listing { name, owner, folders, is_filling }| match folders {
        Ok(Folders::Data(folders)) => Ok((name, (owner, folders.current, is_filling))),
        other => Err(format!("`{name}` has {other:?}")),
    });
    let expected = [("archive".to_owned(), (Some(2), moved.folder(), false)), ("uploads".to_owned(), (Some(1), former.folder(), false))];
    assert_eq!(listed.collect::<Result<BTreeMap<_, _>, _>>()?, expected.into());
    Ok(())
}

#[rstest]
#[case::in_one_go("true")]
#[case::cut_after_the_present_files_were_set_aside(r#"mv -T "$1" "$3""#)]
#[case::cut_after_the_next_ones_took_their_place(r#"mv -T "$1" "$3" && mv -T "$2" "$1""#)]
#[tokio::test]
async fn files_are_replaced_whole_at_the_path_they_had(#[case] cut: &str) -> Result<(), Box<dyn Error>> {
    let disk = Disk::attach("debian").await?;
    let (_, volume) = disk.create("uploads", 1, Contents::Data, 1).await?;
    disk.write(&volume, "present").await?;
    let Volume::Data(data) = volume else { return Err("the volume holds no data".into()) };
    let packing = "mkdir /next && printf archived >/next/entry && exec tar --create --file=- --directory=/next .";
    let (id, archive) = (Uuid::from_u128(3), disk.machine.exec(["sh", "-ec", packing]).await?);
    let restoration = data.restoration(id);
    restoration.stage(archive.as_slice()).await?;
    let listed = disk.mount.volumes::<u32>(&disk.machine).await?.into_values().find(|volume| volume.name == "uploads").ok_or("the volume is not listed")?;
    let Ok(Folders::Data(folders)) = listed.folders else { return Err("the volume lists no data".into()) };
    let Some(&Restored::Staged(folder)) = folders.restorations.get(&id) else { return Err(format!("the archive is staged: {folders:?}").into()) };
    let present = data.path();
    let own = present.parent().ok_or("the files stand in no folder")?;
    let (staged, held) = (own.with_file_name(folder.to_string()).join("files"), own.join("former"));
    disk.machine.exec([Path::new("sh"), Path::new("-ec"), Path::new(cut), Path::new("sh"), &present, &staged, &held]).await?;

    let read = async |files: PathBuf| Ok::<_, Box<dyn Error>>(disk.machine.read(&files.join("entry")).await?);
    for _ in 0..2 {
        restoration.replace().await?;
        let former = restoration.former().await?.ok_or("the former files are gone")?;
        assert_eq!((read(present.clone()).await?.as_deref(), read(former).await?.as_deref()), (Some(b"archived".as_slice()), Some(b"present".as_slice())), "`{cut}`");
    }
    restoration.discard().await?;
    assert_eq!(read(present).await?.as_deref(), Some(b"archived".as_slice()), "the files of the archive stay once the former ones go");
    Ok(())
}

#[rstest]
#[tokio::test]
async fn a_move_back_onto_the_same_files_leaves_those_from_before_alone(#[values(Format::Ext4, Format::Xfs)] format: Format) -> Result<(), Box<dyn Error>> {
    let disk = Disk::formatted("debian", format).await?;
    let ((_, away), (_, home)) = (disk.create("away", 1, Contents::Data, 1).await?, disk.create("home", 2, Contents::Data, 2).await?);
    disk.write(&away, "same").await?;
    let (Volume::Data(away), Volume::Data(home)) = (away, home) else { return Err("a volume holds no data".into()) };
    let [there, back] = [3, 4].map(|id| home.restoration(Uuid::from_u128(id)));
    let writers = [(&disk.machine, &disk.mount)];
    there.copy(&away.path(), Writers::Stopped(&writers), WITHIN).await?;
    there.install().await?;
    there.discard().await?;
    back.copy(&away.path(), Writers::Stopped(&writers), WITHIN).await?;
    let entry = back.install().await?.path().join("entry");
    disk.exec(&["sh", "-c", r#"printf late | dd of="$1" conv=notrunc status=none"#, "sh", entry.to_str().ok_or("the entry is no UTF-8")?]).await?;
    let former = back.former().await?.ok_or("the former files are gone")?.join("entry");
    assert_eq!(
        (disk.machine.read(&entry).await?.as_deref(), disk.machine.read(&former).await?.as_deref()),
        (Some(b"late".as_slice()), Some(b"same".as_slice())),
        "a write in place reaches one of both"
    );
    Ok(())
}

#[rstest]
#[tokio::test]
async fn versions_and_restores_work_with_the_tools_of_each_system(#[values("ubuntu_22_04", "debian_12", "almalinux_9")] system: &str) -> Result<(), Box<dyn Error>> {
    let (disk, folder) = (Disk::attach(system).await?, TempDir::new()?);
    fs_err::create_dir(folder.path().join("empty"))?;
    fs_err::write(folder.path().join("with space"), "first")?;
    fs_err::os::unix::fs::symlink("with space", folder.path().join("link"))?;
    let (_, Volume::Versions(versions)) = disk.create("dataset", 1, Contents::Versions, 1).await? else { return Err("the volume holds no versions".into()) };
    let published = versions.publish(&Tree::new(Machine::LOCAL, folder.path()), Timestamp::UNIX_EPOCH).await?;
    assert_eq!(disk.machine.read(&versions.tree(published).await?.path().join("link")).await?.as_deref(), Some(b"first".as_slice()));

    let (_, volume) = disk.create("uploads", 2, Contents::Data, 1).await?;
    let entry = disk.write(&volume, "before").await?;
    let Volume::Data(data) = volume else { return Err("the volume holds no data".into()) };
    let files = data.path();
    let fill = r#"cd -- "$1" && truncate -s 1M sparse && printf end >>sparse && ln entry linked && ln -s entry link && mkdir -m 750 .hidden && chmod g+s ../.."#;
    disk.exec(&["sh", "-c", fill, "sh", files.to_str().ok_or("the files are no UTF-8")?]).await?;
    let archive = captured(&data).await?;
    let summary = Summary::read(archive.as_slice())?;
    let unpacked = versions.restoration(Uuid::from_u128(3)).stage(archive.as_slice()).await?;
    assert_eq!((summary.id, summary.files, summary.bytes), (unpacked, 3, (1 << 20) + 3 + 2 * 6), "an archive is the same version before and after a machine unpacks it");
    disk.machine.exec([Path::new("mkfifo"), &data.path().join("pipe")]).await?;
    let archive = captured(&data).await?;
    assert_eq!(Summary::read(archive.as_slice())?, Summary { uncovered: 1, ..summary }, "a pipe has no content to cover");
    let empty = data.empty().await?;
    assert_eq!((disk.has(empty.path()).await?, disk.has(empty.path().join("entry")).await?, disk.has(entry).await?), (true, false, false));
    let restoration = empty.restoration(Uuid::from_u128(2));
    restoration.stage(archive.as_slice()).await?;
    let restored = restoration.install().await?;
    let hidden = disk.machine.exec([Path::new("stat"), Path::new("-c"), Path::new("%a"), &restored.path().join(".hidden")]).await?;
    assert_eq!(
        (disk.machine.read(&restored.path().join("entry")).await?.as_deref(), hidden.trim_ascii()),
        (Some(b"before".as_slice()), b"750".as_slice()),
        "a folder keeps its mode in a volume of a group"
    );
    Ok(())
}
