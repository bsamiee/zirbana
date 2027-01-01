use core::assert_matches;
use core::error::Error;
use core::future::pending;
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::io::{self, Read};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use futures::stream::{self, StreamExt, TryStreamExt};
use k8s_openapi::api::core::v1::{HostPathVolumeSource, PersistentVolume, PersistentVolumeSpec, Pod};
use k8s_openapi::apimachinery::pkg::api::resource::Quantity;
use k8s_openapi::apimachinery::pkg::apis::meta::v1::ObjectMeta;
use kube::api::{DeleteParams, PostParams};
use tar::{Archive, Builder, EntryType, Header};
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::time::{Instant, sleep, timeout};
use tokio_util::io::StreamReader;
use zirbana_kubernetes::claims::{Claim, Storage};
use zirbana_kubernetes::files::{Folder, OpenClaim};
use zirbana_kubernetes::program::{Mount, Program, User};
use zirbana_kubernetes::{KubernetesError, Namespace};
use zirbana_kubernetes_tests::{SharedCluster, deadline, pod, unique};

use crate::host::{TASK, WAITS_FOR_WORD, begin, claim, finish, remove};

// --- [VALUES] --------------------------------------------------------------------------

const HOLDER: &str = "data-files";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, PartialEq, Eq)]
struct Entry {
    kind: EntryType,
    content: Vec<u8>,
    owner: [u64; 2],
    mode: u32,
    modified: u64,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn packed(entries: &BTreeMap<PathBuf, Entry>) -> io::Result<Vec<u8>> {
    let mut archive = Builder::new(Vec::new());
    entries.iter().try_for_each(|(path, Entry { kind, content, owner: [user, group], mode, modified })| {
        let mut header = Header::new_gnu();
        header.set_entry_type(*kind);
        header.set_uid(*user);
        header.set_gid(*group);
        header.set_mode(*mode);
        header.set_mtime(*modified);
        let bytes: &[u8] = match kind {
            EntryType::Symlink => {
                header.set_link_name(OsStr::from_bytes(content))?;
                &[]
            }
            _ => content,
        };
        header.set_size(bytes.len() as u64);
        archive.append_data(&mut header, Path::new(".").join(path), bytes)
    })?;
    archive.into_inner()
}

fn unpacked(archive: &[u8]) -> io::Result<BTreeMap<PathBuf, Entry>> {
    let mut archive = Archive::new(archive);
    let entries = archive.entries()?.map(|entry| {
        let mut entry = entry?;
        let path = entry.path()?.strip_prefix(".").map_err(io::Error::other)?.to_owned();
        let (header, mut content) = (entry.header().clone(), entry.link_name_bytes().unwrap_or_default().into_owned());
        entry.read_to_end(&mut content)?;
        Ok((path, Entry { kind: header.entry_type(), content, owner: [header.uid()?, header.gid()?], mode: header.mode()?, modified: header.mtime()? }))
    });
    entries.collect()
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn contents() -> BTreeMap<PathBuf, Entry> {
    let entry = |path: &str, kind, content: &str, owner, mode, modified| (PathBuf::from(path), Entry { kind, content: content.as_bytes().to_vec(), owner, mode, modified });
    BTreeMap::from([
        entry("", EntryType::Directory, "", [4242, 4243], 0o2750, 1_000_000_000),
        entry("private", EntryType::Directory, "", [0, 0], 0o700, 1_000_000_001),
        entry("private/key", EntryType::Regular, "secret", [4242, 0], 0o600, 1_100_000_000),
        entry("page", EntryType::Regular, "page\n", [4242, 4243], 0o4640, 1_200_000_000),
        entry("current", EntryType::Symlink, "page", [4242, 4243], 0o777, 1_300_000_000),
    ])
}

fn sending(bytes: &[u8], end: impl Future<Output = io::Result<()>> + Send) -> impl AsyncRead + Send {
    StreamReader::new(stream::iter([Ok(bytes)]).chain(stream::once(end).map_ok(|()| <&[u8]>::default())))
}

async fn open(shared: &SharedCluster, namespace: &Namespace, claim: &Claim, uid: &str) -> Result<OpenClaim, KubernetesError> {
    namespace.open_claim(&claim.name, uid, &shared.tools(), deadline()).await
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_folder_holds_what_its_archive_held_and_stays_with_its_claim_while_a_program_mounts_it() -> Result<(), Box<dyn Error + Send + Sync>> {
    let (shared, namespace) = SharedCluster::with_namespace("files").await?;
    let uid = namespace.provide(&claim()).await?.uid;
    let (folder, archive) = (Folder::new("r1")?, packed(&contents())?);

    let files = open(&shared, &namespace, &claim(), &uid).await?;
    assert_eq!(files.write(&folder, archive.as_slice()).await?, "");
    let mut read = Vec::new();
    files.read(Some(&folder)).await?.read_to_end(&mut read).await?;
    assert_eq!(unpacked(&read)?, contents());
    assert_matches!(files.write(&folder, archive.as_slice()).await, Err(KubernetesError::Exists { .. }));

    let mount = Mount { claim: claim().name, folder: Some(folder.to_string()), .. };
    let reader = begin(&namespace, &Program { mounts: [("/data".to_owned(), mount)].into(), ..shared.program(&format!("{WAITS_FOR_WORD}; cat /data/page")) }).await?;
    assert_matches!(files.remove(&folder).await, Err(KubernetesError::InUse { pods, .. }) if pods.iter().eq([TASK]));
    assert_eq!(finish(&namespace, &reader).await?, "ran\npage\n");
    files.remove(&folder).await?;
    assert_eq!(files.folders().await?, BTreeSet::new());
    files.close(deadline()).await?;

    let delete = async |uid: &str| namespace.delete_claim(&claim().name, uid, deadline()).await;
    assert_matches!(delete(&uid).await, Err(KubernetesError::InUse { pods, .. }) if pods.iter().eq([TASK]), "Kubernetes keeps a claim for as long as an ended pod names it");
    remove(&namespace, reader).await?;
    assert_matches!(delete("the one before").await, Err(KubernetesError::Replaced { .. }));
    delete(&uid).await?;
    assert_eq!(namespace.claim(&claim().name).await?, None);
    Ok(())
}

#[tokio::test]
async fn a_folder_has_its_name_once_all_of_its_archive_is_there_and_its_sender_has_ended() -> Result<(), Box<dyn Error + Send + Sync>> {
    const END: usize = 1024;
    const LATE: Duration = Duration::from_secs(3);
    let (shared, namespace) = SharedCluster::with_namespace("cut").await?;
    let uid = namespace.provide(&claim()).await?.uid;
    let (folder, archive) = (Folder::new("r1")?, packed(&contents())?);
    let (cut, _) = archive.split_last_chunk::<END>().ok_or("the archive has no end marks")?;
    let late = async |end: io::Result<()>| {
        sleep(LATE).await;
        end
    };

    let files = open(&shared, &namespace, &claim(), &uid).await?;
    assert_matches!(files.write(&folder, cut).await, Err(failure @ KubernetesError::Failed { .. }) if !failure.is_transient());
    assert_matches!(files.write(&folder, sending(&archive, late(Err(io::Error::other("the checksum differs"))))).await, Err(KubernetesError::Input(_)));
    assert_matches!(timeout(LATE, files.write(&folder, sending(cut, pending()))).await, Err(_), "the caller gives up between two files");
    drop(files);

    let files = open(&shared, &namespace, &claim(), &uid).await?;
    let evicting = async {
        sleep(LATE).await;
        namespace.objects::<Pod>().delete(HOLDER, &DeleteParams::default()).await
    };
    let (written, evicted) = tokio::join!(files.write(&folder, sending(cut, pending())), evicting);
    evicted?;
    assert_matches!(written, Err(failure) if failure.is_transient());
    drop(files);

    let files = open(&shared, &namespace, &claim(), &uid).await?;
    assert_eq!(files.folders().await?, BTreeSet::new());
    files.write(&folder, sending(&archive, late(Ok(())))).await?;
    assert_eq!(files.folders().await?, BTreeSet::from([folder]));
    Ok(files.close(deadline()).await?)
}

#[tokio::test]
async fn staged_files_replace_a_whole_claim_once_no_program_mounts_it_and_can_be_given_up_until_then() -> Result<(), Box<dyn Error + Send + Sync>> {
    const GROUP: u32 = 2000;
    const SOON: Duration = Duration::from_secs(3);
    let (shared, namespace) = SharedCluster::with_namespace("replaced").await?;
    let uid = namespace.provide(&claim()).await?.uid;
    let (first, second, archive) = (Folder::new("r1")?, Folder::new("r2")?, packed(&contents())?);
    let mounts = BTreeMap::from([("/data".to_owned(), Mount { claim: claim().name, .. })]);
    let program = shared.program(&format!("mkdir /data/.hidden && echo old >/data/former && {WAITS_FOR_WORD}"));
    let writer = begin(&namespace, &Program { mounts, user: Some(User { id: 1000, group: Some(GROUP) }), ..program }).await?;

    let files = open(&shared, &namespace, &claim(), &uid).await?;
    let holder = namespace.objects::<Pod>().get(HOLDER).await?;
    assert_eq!(holder.spec.and_then(|spec| spec.security_context?.fs_group), Some(GROUP.into()), "Kubernetes gives a new volume to the group of its first pod");
    files.stage(&first, 0, archive.as_slice()).await?;
    assert!(files.discard(&first).await?, "nothing of the archive had replaced a file yet");
    files.stage(&second, 0, archive.as_slice()).await?;
    assert_matches!(files.exchange(&second, Instant::now() + SOON).await, Err(KubernetesError::InUse { pods, .. }) if pods.iter().eq([TASK]));
    finish(&namespace, &writer).await?;

    assert_matches!(files.exchange(&first, deadline()).await, Err(KubernetesError::Failed { .. }));
    files.exchange(&second, deadline()).await?;
    assert!(!files.discard(&second).await?, "the files of the archive are there already");
    files.exchange(&second, deadline()).await?;
    let mut read = Vec::new();
    files.read(None).await?.read_to_end(&mut read).await?;
    let below = |mut entries: BTreeMap<PathBuf, Entry>| {
        entries.remove(Path::new(""));
        entries
    };
    assert_eq!(below(unpacked(&read)?), below(contents()));
    Ok(files.close(deadline()).await?)
}

#[tokio::test]
async fn callers_that_open_one_claim_at_once_take_turns_and_leave_the_pod_of_others_alone() -> Result<(), Box<dyn Error + Send + Sync>> {
    let (shared, namespace) = SharedCluster::with_namespace("turns").await?;
    let uid = namespace.provide(&claim()).await?.uid;
    let archive = packed(&contents())?;
    let fill = async |name: &str| {
        let files = open(&shared, &namespace, &claim(), &uid).await?;
        files.write(&Folder::new(name)?, archive.as_slice()).await?;
        files.close(deadline()).await
    };
    let (first, second) = tokio::join!(fill("first"), fill("second"));
    first?;
    second?;
    let files = open(&shared, &namespace, &claim(), &uid).await?;
    assert_eq!(files.folders().await?, BTreeSet::from([Folder::new("first")?, Folder::new("second")?]));
    files.close(deadline()).await?;

    namespace.objects().create(&PostParams::default(), &pod(HOLDER, &shared.program("sleep 300"))).await?;
    assert_matches!(open(&shared, &namespace, &claim(), &uid).await, Err(KubernetesError::Foreign { object }) if object.name == HOLDER);
    Ok(())
}

#[tokio::test]
async fn an_archive_larger_than_its_volume_leaves_the_room_it_found() -> Result<(), Box<dyn Error + Send + Sync>> {
    const SIZE: NonZero<u64> = NonZero::new(8 << 20).unwrap();
    let (shared, namespace) = SharedCluster::with_namespace("full").await?;
    let class = unique("small");
    let spec = PersistentVolumeSpec {
        access_modes: Some(vec![claim().access.to_string()]),
        capacity: Some([("storage".to_owned(), Quantity(SIZE.to_string()))].into()),
        host_path: Some(HostPathVolumeSource { path: "/srv/small".to_owned(), type_: None }),
        storage_class_name: Some(class.clone()),
        ..PersistentVolumeSpec::default()
    };
    let volume = PersistentVolume { metadata: ObjectMeta { name: Some(class.clone()), ..ObjectMeta::default() }, spec: Some(spec), status: None };
    namespace.objects().create(&PostParams::default(), &volume).await?;
    let claim = Claim { storage: Storage::Provisioned { class: Some(class), bytes: SIZE }, ..claim() };
    let uid = namespace.provide(&claim).await?.uid;
    let file = Entry { kind: EntryType::Regular, content: vec![1; 12 << 20], owner: [0, 0], mode: 0o644, modified: 0 };
    let (folder, archive) = (Folder::new("large")?, packed(&BTreeMap::from([(PathBuf::from("data"), file)]))?);

    let files = open(&shared, &namespace, &claim, &uid).await?;
    let room = files.room().await?;
    assert_matches!(files.stage(&folder, room.free + 1, archive.as_slice()).await, Err(KubernetesError::Room { .. }));
    assert_matches!(files.write(&folder, archive.as_slice()).await, Err(failure @ KubernetesError::Failed { .. }) if !failure.is_transient());
    assert_eq!((files.room().await?, files.folders().await?), (room, BTreeSet::new()));
    Ok(files.close(deadline()).await?)
}
