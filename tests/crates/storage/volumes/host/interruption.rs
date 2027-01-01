use core::error::Error;
use core::future::ready;

use futures::future::OptionFuture;
use jiff::{SignedDuration, Timestamp};
use rstest::rstest;
use uuid::Uuid;
use zirbana_ssh_tests::Container;
use zirbana_volumes::mounts::Format;
use zirbana_volumes::{Data, Dataset, VolumeError, Writers};

use super::machines::{Site, WITHIN, is_in_use, losing_power};

// --- [VALUES] --------------------------------------------------------------------------

const NEXT: Uuid = Uuid::from_u128(3);

// --- [FIXTURES] ------------------------------------------------------------------------

// --- [SETUP]

async fn stoppable() -> Result<(Container, Site), Box<dyn Error>> {
    let (container, disk) = Site::on_disk("debian", Format::Ext4).await?;
    disk.machine.ensure_program("rsync", "rsync", WITHIN).await?;
    Ok((container, disk))
}

async fn own_files(disk: &Site, id: Uuid) -> Result<(), Box<dyn Error>> { Ok(disk.write(&disk.create::<Data>(id, 1).await?.path(), "own").await?) }

async fn own_version(disk: &Site, id: Uuid) -> Result<(), Box<dyn Error>> {
    disk.create::<Dataset>(id, 1).await?.publish(&disk.tree("own").await?, Timestamp::UNIX_EPOCH).await?;
    Ok(())
}

// --- [CHANGES]

async fn creation(disk: &Site, id: Uuid) -> Result<String, Box<dyn Error>> {
    let mut made = disk.create::<Data>(Uuid::from_u128(id.as_u128() ^ 1), 2).await?;
    made.discard(NEXT).await?;
    disk.write(&made.path(), "made").await?;
    Ok(disk.entry(&made.path()).await?)
}

async fn restore(disk: &Site, id: Uuid) -> Result<String, Box<dyn Error>> {
    let mut data = disk.open::<Data>(id).await?;
    data.stage(NEXT, disk.tree("next").await?.archive().await?).await?;
    let files = data.install(NEXT).await?;
    data.discard(NEXT).await?;
    Ok(disk.entry(&files).await?)
}

async fn move_in(disk: &Site, id: Uuid) -> Result<String, Box<dyn Error>> {
    let (mut data, source) = (disk.open::<Data>(id).await?, disk.tree("next").await?);
    for writers in [Writers::Running, Writers::Stopped(&[(&disk.machine, &disk.mount)])] {
        data.copy(NEXT, source.path(), writers, WITHIN).await?;
    }
    let files = data.install(NEXT).await?;
    data.discard(NEXT).await?;
    Ok(disk.entry(&files).await?)
}

async fn capture(disk: &Site, id: Uuid) -> Result<String, Box<dyn Error>> {
    let mut data = disk.open::<Data>(id).await?;
    let captured = data.capture(NEXT, &[], WITHIN, WITHIN, ready(Ok::<_, VolumeError>(()))).await?;
    let entry = disk.entry(captured.path()).await?;
    data.discard(NEXT).await?;
    Ok(entry)
}

async fn publication(disk: &Site, id: Uuid) -> Result<String, Box<dyn Error>> {
    let mut dataset = disk.open::<Dataset>(id).await?;
    let next = dataset.publish(&disk.tree("next").await?, Timestamp::UNIX_EPOCH).await?;
    dataset.retain(|version, _| *version == next, SignedDuration::ZERO, Timestamp::UNIX_EPOCH).await?;
    Ok(disk.entry(dataset.tree(next)?.path()).await?)
}

async fn removal(disk: &Site, id: Uuid) -> Result<String, Box<dyn Error>> {
    disk.remove(id).await?;
    Ok(format!("{:?}", disk.record(id).await?))
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::creation(own_files, creation, "made")]
#[case::restore(own_files, restore, "next")]
#[case::move_from_another_folder(own_files, move_in, "next")]
#[case::capture(own_files, capture, "own")]
#[case::publication_and_the_end_of_the_version_before(own_version, publication, "next")]
#[case::removal(own_files, removal, "None")]
#[tokio::test]
async fn a_change_that_stopped_anywhere_is_finished_by_the_same_calls(
    #[case] prepare: impl AsyncFn(&Site, Uuid) -> Result<(), Box<dyn Error>>,
    #[case] change: impl AsyncFn(&Site, Uuid) -> Result<String, Box<dyn Error>>,
    #[case] outcome: &str,
) -> Result<(), Box<dyn Error>> {
    let (_container, disk) = stoppable().await?;
    for programs in 0.. {
        let id = Uuid::new_v4();
        prepare(&disk, id).await?;
        let whole = losing_power(&disk.machine, programs, Box::pin(change(&disk, id))).await?;
        let [folders, named] = disk.folders().await?;
        assert!(named.is_subset(&folders), "after {programs} programs, a record names a folder that is gone: {named:?} of {folders:?}");
        let is_whole = whole.is_some();
        let answer = if let Some(answer) = whole { answer } else { Box::pin(change(&disk, id)).await };
        let [folders, named] = disk.folders().await?;
        assert_eq!((answer.map_err(|failure| failure.to_string()), folders), (Ok(outcome.to_owned()), named), "after {programs} programs");
        if is_whole {
            assert_ne!(programs, 0, "the change ran no program that could stop it");
            break;
        }
    }
    Ok(())
}

#[rstest]
#[case::is_given_up(false)]
#[case::is_followed_by_another_one(true)]
#[tokio::test]
async fn no_files_are_lost_or_move_under_a_program_when_an_exchange_stopped_anywhere_and(#[case] is_followed: bool) -> Result<(), Box<dyn Error>> {
    const OTHER: Uuid = Uuid::from_u128(4);
    let (_container, disk) = stoppable().await?;
    for programs in 0.. {
        let id = Uuid::new_v4();
        own_files(&disk, id).await?;
        let mut data = disk.open::<Data>(id).await?;
        let present = data.path();
        data.stage(NEXT, disk.tree("next").await?.archive().await?).await?;
        let is_whole = losing_power(&disk.machine, programs, Box::pin(data.install(NEXT))).await?.is_some();
        let mut data = disk.open::<Data>(id).await?;
        let kept = if data.former(NEXT).is_some() { "next" } else { "own" };
        if let Ok(started) = disk.entry(&present).await {
            let working = Box::pin(async {
                data.capture(OTHER, &[], WITHIN, WITHIN, ready(Ok::<_, VolumeError>(()))).await?;
                data.discard(OTHER).await?;
                let installed = data.install(NEXT).await.map(drop);
                let former = OptionFuture::from(data.former(NEXT).as_deref().map(|former| disk.entry(former))).await.transpose()?;
                Ok::<_, VolumeError>(([installed, data.discard(NEXT).await], former))
            });
            let (answers, former) = disk.while_mounted(&present, working).await??;
            assert!(answers.iter().all(|answer| answer.is_ok() || is_in_use(answer)), "after {programs} programs: {answers:?}");
            assert_eq!(former, (kept == "next").then(|| "own".to_owned()), "the files from before the exchange, after {programs} programs");
            assert_eq!(disk.entry(&present).await?, started, "no file moved under the program after {programs} programs");
        }
        if is_followed {
            data.stage(OTHER, disk.tree("other").await?.archive().await?).await?;
            assert_eq!(data.install(OTHER).await?, present, "a disk keeps the path that its programs have mounted");
            assert_eq!(disk.entry(&data.former(OTHER).ok_or("the former files are gone")?).await?, kept, "after {programs} programs");
        }
        data.discard(NEXT).await?;
        data.discard(OTHER).await?;
        let [folders, named] = disk.folders().await?;
        assert_eq!((disk.entry(&present).await?.as_str(), folders), (if is_followed { "other" } else { kept }, named), "after {programs} programs");
        if is_whole {
            assert_ne!(programs, 0, "the exchange ran no program that could stop it");
            break;
        }
    }
    Ok(())
}
