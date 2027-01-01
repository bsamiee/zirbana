use core::{assert_matches, error::Error};
use std::collections::BTreeSet;
use std::io;
use std::path::Path;

use futures::future::join;
use jiff::Timestamp;
use rstest::rstest;
use tempfile::TempDir;
use tokio::io::AsyncReadExt;
use tokio::sync::Notify;
use tokio::time::timeout;
use uuid::Uuid;
use zirbana_machine::Machine;
use zirbana_volumes::mounts::Format;
use zirbana_volumes::{Attribute, Data, Dataset, MountRefusal, Permissions, Summary, Tree, Volume, VolumeError, VolumeRefusal, Writers};

use super::machines::{Site, WITHIN, is_in_use, refusal};

// --- [VALUES] --------------------------------------------------------------------------

const VOLUME: Uuid = Uuid::from_u128(1);
const TARGET: Uuid = Uuid::from_u128(2);
const FIRST: Uuid = Uuid::from_u128(3);
const SECOND: Uuid = Uuid::from_u128(4);

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn archived(data: &mut Volume<Data>) -> Result<Vec<u8>, Box<dyn Error>> {
    let mut archive = Vec::new();
    data.capture::<VolumeError>(FIRST, &[], WITHIN, WITHIN, async { Ok(()) }).await?.archive().await?.read_to_end(&mut archive).await?;
    data.discard(FIRST).await?;
    Ok(archive)
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::another_filesystem_covers("mount -t tmpfs tmpfs /mnt", MountRefusal::Unmounted)]
#[case::this_machine_exports(r"mkdir -p /var/lib/nfs && printf '/mnt\t*(rw)\n' >/var/lib/nfs/etab", MountRefusal::Exported)]
#[tokio::test]
async fn no_volume_is_made_on_a_disk_that(#[case] change: &str, #[case] expected: MountRefusal) -> Result<(), Box<dyn Error>> {
    let (_container, disk) = Site::on_disk("debian", Format::Ext4).await?;
    disk.sh(change, &[]).await?;
    assert_matches!(disk.create::<Data>(VOLUME, 1).await, Err(VolumeError::Mount { refusal, .. }) if refusal == expected);
    assert_eq!(disk.sh("ls -A /mnt | grep -v lost+found || :", &[]).await?, "", "neither the volume nor its record is there");
    Ok(())
}

#[rstest]
#[case::torn_record(r#"printf torn 1<>"$1.lock""#, VolumeRefusal::Unreadable, None)]
#[case::emptied_record(r#": >"$1.lock""#, VolumeRefusal::Unreadable, None)]
#[case::deleted_record(r#"rm -- "$1.lock""#, VolumeRefusal::Unreadable, None)]
#[case::missing_files(r#"mv -- "$1" /root/files"#, VolumeRefusal::Missing, Some(1))]
#[tokio::test]
async fn a_damaged_volume_waits_for_a_person(#[case] damage: &str, #[case] expected: VolumeRefusal, #[case] owner: Option<u32>) -> Result<(), Box<dyn Error>> {
    const REPAIR: &str = r#"test ! -e /root/files || mv -- /root/files "$1" && echo "$2" 1<>"$1.lock""#;
    let (_container, disk) = Site::on_disk("debian", Format::Ext4).await?;
    let mut data = disk.create::<Data>(VOLUME, 1).await?;
    let (directory, files) = (data.directory(), data.path());
    disk.write(&files, "whole").await?;
    let record = disk.sh(r#"cat -- "$1.lock""#, &[&directory]).await?;
    disk.sh(damage, &[&directory]).await?;
    assert_eq!(disk.record(VOLUME).await?, Some((owner, Some(expected.clone()))));
    assert_eq!(refusal(disk.create::<Data>(VOLUME, 1).await), Ok(expected), "nobody makes another one in its place");
    assert_eq!(disk.mount.removable::<u32>(&disk.machine, VOLUME).await.ok().flatten(), owner, "nobody deletes what has no owner");
    disk.sh(REPAIR, &[&directory, Path::new(&record)]).await?;
    data.permit(&Permissions { mode: Some(0o700), .. }).await?;
    assert_eq!((disk.record(VOLUME).await?, disk.entry(&files).await?.as_str()), (Some((Some(1), None)), "whole"), "its own record counts again, also behind the newline of `echo`");
    Ok(())
}

#[tokio::test]
async fn a_volume_has_one_owner_at_a_time_and_one_kind_for_good() -> Result<(), Box<dyn Error>> {
    let (_container, disk) = Site::on_disk("debian", Format::Ext4).await?;
    let files = disk.create::<Data>(VOLUME, 1).await?.path();
    disk.write(&files, "kept").await?;
    assert_eq!(refusal(disk.create::<Data>(VOLUME, 2).await), Ok(VolumeRefusal::Taken));
    assert_eq!(disk.mount.assign::<Data>(&disk.machine, VOLUME, &2).await?.path(), files, "a new owner moves no file");
    assert_eq!(refusal(disk.create::<Data>(VOLUME, 1).await), Ok(VolumeRefusal::Taken));
    assert_eq!(refusal(disk.mount.assign::<Dataset>(&disk.machine, VOLUME, &1).await), Ok(VolumeRefusal::Data));
    let kept = disk.mount.remove(&disk.machine, VOLUME, async |owner: Option<u32>| Err::<(), _>(Box::<dyn Error>::from(format!("{owner:?} keeps it")))).await;
    assert_eq!(kept.map_err(|refusal| refusal.to_string()), Err("Some(2) keeps it".to_owned()));
    let refused = disk.while_mounted(&files, disk.remove(VOLUME)).await?;
    assert!(is_in_use(&refused), "a program still has its files: {refused:?}");
    assert_eq!((disk.record(VOLUME).await?, disk.entry(&files).await?.as_str()), (Some((Some(2), None)), "kept"));
    Ok(())
}

#[tokio::test]
async fn a_creation_that_waited_for_a_removal_makes_the_volume_anew() -> Result<(), Box<dyn Error>> {
    const WAITED_FOR: &str = "until grep -qsx flock /proc/[0-9]*/comm; do sleep 0.1; done";
    let (_container, disk) = Site::on_disk("debian", Format::Ext4).await?;
    disk.create::<Data>(VOLUME, 1).await?;
    let locked = Notify::new();
    let admit = async |_: Option<u32>| {
        locked.notify_one();
        disk.sh(WAITED_FOR, &[]).await.map(drop).map_err(VolumeError::from)
    };
    let creating = async {
        locked.notified().await;
        disk.create::<Data>(VOLUME, 2).await
    };
    let (removed, created) = timeout(WITHIN, Box::pin(join(disk.mount.remove(&disk.machine, VOLUME, admit), creating))).await?;
    removed?;
    disk.write(&created?.path(), "anew").await?;
    assert_eq!(disk.record(VOLUME).await?, Some((Some(2), None)));
    Ok(())
}

#[tokio::test]
async fn a_copy_names_the_attributes_its_target_cannot_hold_and_the_next_one_does_not_try_them_again() -> Result<(), Box<dyn Error>> {
    let ((_container, disk), target) = (Site::on_disk("debian", Format::Ext4).await?, Path::new("/plain/files"));
    disk.machine.ensure_program("setfattr", "attr", WITHIN).await?;
    let source = Tree::new(disk.machine.clone(), "/mnt/source");
    disk.sh("mkdir /mnt/source /plain && printf first >/mnt/source/entry && setfattr -n user.team -v media /mnt/source/entry && mount -t ramfs ramfs /plain", &[]).await?;
    let first = source.copy(target, None, &BTreeSet::new(), Writers::Running, WITHIN).await?;
    assert_eq!(first.refused, [Attribute::Xattrs].into(), "{}", first.remarks);
    let last = source.copy(target, None, &first.refused, Writers::Stopped(&[]), WITHIN).await?;
    assert_eq!((last.refused, last.remarks.as_str()), (first.refused, "the filesystem takes no extended attributes of these files"), "rsync refused nothing any more");
    assert_eq!(disk.entry(target).await?, "first");
    Ok(())
}

#[rstest]
#[case::copied(Format::Ext4)]
#[case::cloned(Format::Xfs)]
#[tokio::test]
async fn files_move_while_their_programs_write_and_back_beside_those_from_before(#[case] format: Format) -> Result<(), Box<dyn Error>> {
    let (_container, disk) = Site::on_disk("debian", format).await?;
    let (away, mut home) = (disk.create::<Data>(VOLUME, 1).await?.path(), disk.create::<Data>(TARGET, 2).await?);
    let writers = [(&disk.machine, &disk.mount)];
    disk.write(&away, "first").await?;
    home.permit(&Permissions { owner: Some("1000:1000".parse()?), mode: Some(0o750) }).await?;
    home.copy(FIRST, &away, Writers::Running, WITHIN).await?;
    assert_eq!(refusal(home.install(FIRST).await), Ok(VolumeRefusal::Unstaged(FIRST)), "programs wrote during the copy");
    disk.write(&away, "second").await?;
    assert_eq!(home.copy(FIRST, &away, Writers::Stopped(&writers), WITHIN).await?, "", "a disk keeps every attribute of another one");
    let files = home.install(FIRST).await?;
    home.discard(FIRST).await?;
    assert_eq!((disk.entry(&files).await?.as_str(), disk.sh(r#"stat -c '%a %u:%g' -- "$1""#, &[&files]).await?.as_str()), ("second", "750 1000:1000"));

    home.copy(SECOND, &away, Writers::Stopped(&writers), WITHIN).await?;
    disk.write(&home.install(SECOND).await?, "latest").await?;
    let former = home.former(SECOND).ok_or("the former files are gone")?;
    assert_eq!((disk.entry(&files).await?.as_str(), disk.entry(&former).await?.as_str()), ("latest", "second"), "a write in place reaches one of both");
    Ok(())
}

#[rstest]
#[case::copied(Format::Ext4)]
#[case::cloned(Format::Xfs)]
#[tokio::test]
async fn a_restore_and_a_capture_do_not_wait_for_each_other_and_the_archive_has_the_files_from_before(#[case] format: Format) -> Result<(), Box<dyn Error>> {
    let (_container, disk) = Site::on_disk("debian", format).await?;
    let mut data = disk.create::<Data>(VOLUME, 1).await?;
    disk.write(&data.path(), "own").await?;
    let mut restored = disk.open::<Data>(VOLUME).await?;
    let restoring = async {
        restored.stage(FIRST, disk.tree("next").await?.archive().await?).await?;
        restored.install(FIRST).await?;
        Ok::<_, Box<dyn Error>>(restored.discard(FIRST).await?)
    };
    let captured = timeout(WITHIN, Box::pin(data.capture(SECOND, &[], WITHIN, WITHIN, restoring))).await??;
    assert_eq!((disk.entry(captured.path()).await?.as_str(), disk.entry(&data.path()).await?.as_str()), ("own", "next"));
    Ok(())
}

#[rstest]
#[tokio::test]
async fn versions_and_restores_work_with_the_tools_of_each_system(#[values("ubuntu_22_04", "debian_12", "almalinux_9")] system: &str) -> Result<(), Box<dyn Error>> {
    const FILL: &str = r#"cd -- "$1" && truncate -s 1M sparse && printf end >>sparse && ln entry linked && ln -s entry link && mkdir -m 750 .hidden && chmod g+s ../.."#;
    let ((_container, disk), folder) = (Site::on_disk(system, Format::Ext4).await?, TempDir::new()?);
    fs_err::create_dir(folder.path().join("empty"))?;
    fs_err::write(folder.path().join("with space"), "first")?;
    fs_err::os::unix::fs::symlink("with space", folder.path().join("entry"))?;
    let mut dataset = disk.create::<Dataset>(VOLUME, 1).await?;
    let published = dataset.publish(&Tree::new(Machine::LOCAL, folder.path()), Timestamp::UNIX_EPOCH).await?;
    assert_eq!(disk.entry(dataset.tree(published)?.path()).await?, "first");

    let mut data = disk.create::<Data>(TARGET, 1).await?;
    let files = data.path();
    disk.write(&files, "before").await?;
    disk.sh(FILL, &[&files]).await?;
    let archive = archived(&mut data).await?;
    let summary = Summary::read(archive.as_slice())?;
    assert_eq!((summary.files, summary.bytes), (3, (1 << 20) + 3 + 2 * 6));
    dataset.unpack(summary.id, archive.as_slice(), Timestamp::UNIX_EPOCH).await?;
    let expected = Summary::read(io::empty())?.id;
    let refused = refusal(dataset.unpack(expected, archive.as_slice(), Timestamp::UNIX_EPOCH).await);
    assert_eq!(refused, Ok(VolumeRefusal::OtherVersion { expected, found: summary.id }), "an archive is the same version before and after a machine unpacks it");
    assert_eq!(dataset.contents.versions.keys().copied().collect::<BTreeSet<_>>(), [published, summary.id].into());
    disk.sh(r#"mkfifo "$1/pipe""#, &[&files]).await?;
    let archive = archived(&mut data).await?;
    assert_eq!(Summary::read(archive.as_slice())?, Summary { uncovered: 1, ..summary }, "a pipe has no content to cover");

    data.empty(FIRST).await?;
    let emptied = data.install(FIRST).await?;
    data.discard(FIRST).await?;
    assert_eq!(disk.sh(r#"ls -A -- "$1""#, &[&emptied]).await?, "");
    data.stage(SECOND, archive.as_slice()).await?;
    let restored = data.install(SECOND).await?;
    let hidden = disk.sh(r#"stat -c %a -- "$1/.hidden""#, &[&restored]).await?;
    assert_eq!((disk.entry(&restored).await?.as_str(), hidden.as_str()), ("before", "750"), "a folder keeps its mode in a volume of a group");
    Ok(())
}
