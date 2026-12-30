use core::assert_matches;
use core::error::Error;
use core::num::NonZero;
use core::time::Duration;
use std::collections::BTreeSet;
use std::io::{self, ErrorKind, Read};
use std::path::Path;

use k8s_openapi::api::core::v1::{self, HostPathVolumeSource, PersistentVolume, PersistentVolumeSpec, Pod};
use k8s_openapi::apimachinery::pkg::api::resource::Quantity;
use k8s_openapi::apimachinery::pkg::apis::meta::v1::ObjectMeta;
use kube::api::{DeleteParams, PostParams};
use rstest::rstest;
use tar::{Builder, EntryType, Header};
use tokio::io::{AsyncReadExt, AsyncWriteExt, duplex};
use tokio::time::{Instant, sleep, timeout};
use zirbana_kubernetes::claims::{Claim, Storage};
use zirbana_kubernetes::files::{Folder, OpenClaim};
use zirbana_kubernetes::program::{Mount, Program, User};
use zirbana_kubernetes::tasks::Dispatch;
use zirbana_kubernetes::{KubernetesError, Namespace};
use zirbana_kubernetes_tests::{SharedCluster, deadline, pod, project, unique};

use crate::host::claims::claim;
use crate::host::tasks::{NAME, WAITS_FOR_WORD, ended, give_word, prepare, remove, start, supervise};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
enum Loss {
    Caller,
    Pod,
    Rest,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Entry {
    path: String,
    kind: EntryKind,
    owner: [u64; 2],
    mode: u32,
    modified: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum EntryKind {
    Directory,
    File(Vec<u8>),
    Link(String),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn contents() -> Vec<Entry> {
    let entry = |path: &str, kind, owner, mode, modified| Entry { path: path.to_owned(), kind, owner, mode, modified };
    vec![
        entry("", EntryKind::Directory, [4242, 4243], 0o2750, 1_000_000_000),
        entry("private", EntryKind::Directory, [0, 0], 0o700, 1_000_000_001),
        entry("private/key", EntryKind::File(b"secret".to_vec()), [4242, 0], 0o600, 1_100_000_000),
        entry("page", EntryKind::File(b"page\n".to_vec()), [4242, 4243], 0o4640, 1_200_000_000),
        entry("current", EntryKind::Link("page".to_owned()), [4242, 4243], 0o777, 1_300_000_000),
    ]
}

fn packed(entries: &[Entry]) -> io::Result<Vec<u8>> {
    let mut archive = Builder::new(Vec::new());
    entries.iter().try_for_each(|Entry { path, kind, owner: [user, group], mode, modified }| {
        let mut header = Header::new_gnu();
        header.set_uid(*user);
        header.set_gid(*group);
        header.set_mode(*mode);
        header.set_mtime(*modified);
        let (entry, bytes) = match kind {
            EntryKind::Directory => (EntryType::Directory, <&[u8]>::default()),
            EntryKind::File(bytes) => (EntryType::Regular, bytes.as_slice()),
            EntryKind::Link(_) => (EntryType::Symlink, <&[u8]>::default()),
        };
        header.set_entry_type(entry);
        header.set_size(bytes.len() as u64);
        let path = Path::new(".").join(path);
        match kind {
            EntryKind::Link(target) => archive.append_link(&mut header, path, target),
            EntryKind::Directory | EntryKind::File(_) => archive.append_data(&mut header, path, bytes),
        }
    })?;
    archive.into_inner()
}

fn unpacked(archive: &[u8]) -> io::Result<BTreeSet<Entry>> {
    let text = |path: &Path| path.to_str().map(str::to_owned).ok_or_else(|| io::Error::from(ErrorKind::InvalidFilename));
    let mut archive = tar::Archive::new(archive);
    let entries = archive.entries()?.map(|entry| {
        let mut entry = entry?;
        let path = text(&entry.path()?)?.trim_start_matches("./").trim_end_matches('/').to_owned();
        let link = entry.link_name()?.map(|target| text(&target)).transpose()?;
        let (header, mut bytes) = (entry.header().clone(), Vec::new());
        entry.read_to_end(&mut bytes)?;
        let kind = match (header.entry_type(), link) {
            (EntryType::Directory, _) => EntryKind::Directory,
            (_, Some(target)) => EntryKind::Link(target),
            (_, None) => EntryKind::File(bytes),
        };
        Ok(Entry { path, kind, owner: [header.uid()?, header.gid()?], mode: header.mode()?, modified: header.mtime()? })
    });
    entries.collect()
}

async fn open(shared: &SharedCluster, namespace: &Namespace, claim: &Claim, uid: &str) -> Result<OpenClaim, KubernetesError> { namespace.open_claim(claim, uid, &shared.tools(), deadline()).await }

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_folder_holds_what_its_archive_held_and_stays_while_a_program_mounts_it() -> Result<(), Box<dyn Error + Send + Sync>> {
    let shared = SharedCluster::of_this_run().await?;
    let namespace = shared.namespace("files").await?;
    let uid = namespace.provide(&claim()).await?.uid;
    let (folder, archive) = (Folder::new("r1")?, packed(&contents())?);

    let files = open(&shared, &namespace, &claim(), &uid).await?;
    assert_eq!(files.write(&folder, archive.as_slice()).await?, "");
    let mut read = Vec::new();
    files.read(Some(&folder)).await?.read_to_end(&mut read).await?;
    assert_eq!(unpacked(&read)?, contents().into_iter().collect());
    assert_matches!(files.write(&folder, archive.as_slice()).await, Err(KubernetesError::Exists { .. }));

    let mount = Mount { claim: claim().name, folder: Some(folder.to_string()), .. };
    let reader = prepare(&namespace, &Program { mounts: [("/data".to_owned(), mount)].into(), ..shared.program(&format!("{WAITS_FOR_WORD}; cat /data/page")) }).await?;
    start(&namespace, &reader, deadline(), None).await?;
    assert_matches!(files.remove(&folder).await, Err(KubernetesError::InUse { pods, .. }) if pods.iter().eq([NAME]));
    give_word(&namespace).await?;
    assert_eq!((ended(supervise(&reader, None, Dispatch::Start).await?), reader.output(10).await?.as_deref()), (Ok((0, None)), Some("ran\npage\n")));

    files.remove(&folder).await?;
    assert_eq!(files.folders().await?, BTreeSet::new());
    files.close(deadline()).await?;
    remove(&namespace, reader).await?;
    Ok(namespace.delete_claim(&claim(), &uid, deadline()).await?)
}

#[rstest]
#[case::its_caller_is_gone(Loss::Caller)]
#[case::its_pod_is_evicted(Loss::Pod)]
#[case::the_rest_never_comes(Loss::Rest)]
#[tokio::test]
async fn a_folder_cut_between_two_files_is_not_there_and_is_filled_anew(#[case] loss: Loss) -> Result<(), Box<dyn Error + Send + Sync>> {
    const END: usize = 1024;
    const TAKEN: Duration = Duration::from_secs(3);
    let shared = SharedCluster::of_this_run().await?;
    let namespace = shared.namespace("cut").await?;
    let uid = namespace.provide(&claim()).await?.uid;
    let (folder, archive) = (Folder::new("r1")?, packed(&contents())?);
    let (mut sender, stalled) = duplex(archive.len());
    let (cut, _) = archive.split_last_chunk::<END>().ok_or("the archive has no end marks")?;
    sender.write_all(cut).await?;

    let files = open(&shared, &namespace, &claim(), &uid).await?;
    match loss {
        Loss::Caller => assert_matches!(timeout(TAKEN, files.write(&folder, stalled)).await, Err(_)),
        Loss::Pod => {
            let evicting = async {
                sleep(TAKEN).await;
                let [pod] = namespace.consumers(&claim().name).await?.try_into().map_err(|pods| format!("one pod should mount the claim: {pods:?}"))?;
                namespace.objects::<Pod>().delete(&pod, &DeleteParams::default()).await?;
                Ok::<_, Box<dyn Error + Send + Sync>>(())
            };
            let (written, evicted) = tokio::join!(files.write(&folder, stalled), evicting);
            evicted?;
            assert_matches!(written, Err(failure) if failure.is_transient());
        }
        Loss::Rest => assert_matches!(files.write(&folder, cut).await, Err(failure @ KubernetesError::Failed { .. }) if !failure.is_transient()),
    }
    drop(files);

    let files = open(&shared, &namespace, &claim(), &uid).await?;
    assert_eq!(files.folders().await?, BTreeSet::new());
    files.write(&folder, archive.as_slice()).await?;
    assert_eq!(files.folders().await?, BTreeSet::from([folder]));
    Ok(files.close(deadline()).await?)
}

#[tokio::test]
async fn staged_files_replace_a_whole_claim_once_no_program_mounts_it_and_can_be_given_up_until_then() -> Result<(), Box<dyn Error + Send + Sync>> {
    const SOON: Duration = Duration::from_secs(3);
    let shared = SharedCluster::of_this_run().await?;
    let namespace = shared.namespace("replaced").await?;
    let uid = namespace.provide(&claim()).await?.uid;
    let (first, second, archive) = (Folder::new("r1")?, Folder::new("r2")?, packed(&contents())?);
    let mount = Mount { claim: claim().name, .. };
    let writer = Program { mounts: [("/data".to_owned(), mount)].into(), ..shared.program(&format!("mkdir /data/.hidden && echo old >/data/former && {WAITS_FOR_WORD}; ls -A /data")) };
    let writer = prepare(&namespace, &writer).await?;
    start(&namespace, &writer, deadline(), None).await?;

    let files = open(&shared, &namespace, &claim(), &uid).await?;
    let size = files.room().await?.bytes;
    assert_matches!(files.stage(&first, size + 1, archive.as_slice()).await, Err(KubernetesError::Room { .. }));
    files.stage(&first, 0, archive.as_slice()).await?;
    assert!(files.discard(&first).await?, "nothing of the archive had replaced a file yet");
    files.stage(&second, 0, archive.as_slice()).await?;
    assert_matches!(files.exchange(&second, Instant::now() + SOON).await, Err(KubernetesError::InUse { pods, .. }) if pods.iter().eq([NAME]));
    give_word(&namespace).await?;
    assert_eq!(ended(supervise(&writer, None, Dispatch::Start).await?), Ok((0, None)));

    assert_matches!(files.exchange(&first, deadline()).await, Err(KubernetesError::Failed { .. }));
    files.exchange(&second, deadline()).await?;
    assert!(!files.discard(&second).await?, "the files of the archive are there already");
    files.exchange(&second, deadline()).await?;
    let mut read = Vec::new();
    files.read(None).await?.read_to_end(&mut read).await?;
    let below = |entries: BTreeSet<Entry>| entries.into_iter().filter(|entry| !entry.path.is_empty()).collect::<BTreeSet<_>>();
    assert_eq!(below(unpacked(&read)?), below(contents().into_iter().collect()));
    files.close(deadline()).await?;
    remove(&namespace, writer).await?;
    Ok(namespace.delete_claim(&claim(), &uid, deadline()).await?)
}

#[tokio::test]
async fn a_claim_is_opened_for_the_group_of_the_program_that_mounts_it() -> Result<(), Box<dyn Error + Send + Sync>> {
    const GROUP: u32 = 2000;
    let shared = SharedCluster::of_this_run().await?;
    let namespace = shared.namespace("group").await?;
    let uid = namespace.provide(&claim()).await?.uid;
    let (mount, user) = (Mount { claim: claim().name, .. }, User { id: 1000, group: Some(GROUP) });
    let program = prepare(&namespace, &Program { mounts: [("/data".to_owned(), mount)].into(), user: Some(user), ..shared.program(WAITS_FOR_WORD) }).await?;
    start(&namespace, &program, deadline(), None).await?;

    let files = open(&shared, &namespace, &claim(), &uid).await?;
    let pod = namespace.objects::<Pod>().get(&format!("{}-files", claim().name)).await?;
    assert_eq!(pod.spec.and_then(|spec| spec.security_context?.fs_group), Some(GROUP.into()));
    files.close(deadline()).await?;
    give_word(&namespace).await?;
    assert_eq!(ended(supervise(&program, None, Dispatch::Start).await?), Ok((0, None)));
    remove(&namespace, program).await?;
    Ok(namespace.delete_claim(&claim(), &uid, deadline()).await?)
}

#[tokio::test]
async fn a_folder_has_its_name_once_the_sender_of_its_archive_has_ended() -> Result<(), Box<dyn Error + Send + Sync>> {
    const LATE: Duration = Duration::from_secs(3);
    let shared = SharedCluster::of_this_run().await?;
    let namespace = shared.namespace("late").await?;
    let uid = namespace.provide(&claim()).await?.uid;
    let (folder, archive) = (Folder::new("r1")?, packed(&contents())?);
    let (mut sender, received) = duplex(2 * archive.len());
    sender.write_all(&archive).await?;

    let files = open(&shared, &namespace, &claim(), &uid).await?;
    let begun = Instant::now();
    let ending = async move {
        sleep(LATE).await;
        sender.shutdown().await
    };
    let (written, ended) = tokio::join!(files.write(&folder, received), ending);
    ended?;
    written?;
    assert!(begun.elapsed() >= LATE, "the folder got its name after {:?}", begun.elapsed());
    assert_eq!(files.folders().await?, BTreeSet::from([folder]));
    Ok(files.close(deadline()).await?)
}

#[tokio::test]
async fn callers_that_open_one_claim_at_once_take_turns_and_leave_the_pod_of_others_alone() -> Result<(), Box<dyn Error + Send + Sync>> {
    let shared = SharedCluster::of_this_run().await?;
    let namespace = shared.namespace("turns").await?;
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

    let name = format!("{}-files", claim().name);
    namespace.objects::<Pod>().create(&PostParams::default(), &pod(&name, &shared.program("sleep 300"))).await?;
    assert_matches!(open(&shared, &namespace, &claim(), &uid).await, Err(KubernetesError::Foreign { object }) if object.name == name);
    Ok(())
}

#[tokio::test]
async fn a_volume_too_small_for_an_archive_keeps_its_space_for_the_next() -> Result<(), Box<dyn Error + Send + Sync>> {
    const SIZE: NonZero<u64> = NonZero::new(8 << 20).unwrap();
    let shared = SharedCluster::of_this_run().await?;
    let (namespace, class) = (shared.namespace("full").await?, unique("small"));
    let spec = PersistentVolumeSpec {
        access_modes: Some(vec![claim().access.to_string()]),
        capacity: Some([("storage".to_owned(), Quantity(SIZE.to_string()))].into()),
        host_path: Some(HostPathVolumeSource { path: "/srv/small".to_owned(), type_: None }),
        storage_class_name: Some(class.clone()),
        ..PersistentVolumeSpec::default()
    };
    let volume = PersistentVolume { metadata: ObjectMeta { name: Some(class.clone()), ..ObjectMeta::default() }, spec: Some(spec), status: None };
    namespace.objects::<PersistentVolume>().create(&PostParams::default(), &volume).await?;
    let claim = Claim { storage: Storage::Provisioned { class: Some(class), bytes: SIZE }, ..claim() };
    let uid = namespace.provide(&claim).await?.uid;

    let archive = |mebibytes: usize| packed(&[Entry { path: "data".to_owned(), kind: EntryKind::File(vec![1; mebibytes << 20]), owner: [0, 0], mode: 0o644, modified: 0 }]);
    let files = open(&shared, &namespace, &claim, &uid).await?;
    assert_matches!(files.write(&Folder::new("large")?, archive(12)?.as_slice()).await, Err(failure @ KubernetesError::Failed { .. }) if !failure.is_transient());
    let small = Folder::new("small")?;
    files.write(&small, archive(6)?.as_slice()).await?;
    assert_eq!(files.folders().await?, BTreeSet::from([small]));
    Ok(files.close(deadline()).await?)
}

#[tokio::test]
async fn a_namespace_that_admits_no_root_says_so_and_keeps_no_pod() -> Result<(), Box<dyn Error + Send + Sync>> {
    let shared = SharedCluster::of_this_run().await?;
    let namespace = shared.cluster.namespace(unique("restricted"), project("shop")?);
    let labels = namespace.owner().labels().into_iter().chain([("pod-security.kubernetes.io/enforce".to_owned(), "restricted".to_owned())]).collect();
    let object = v1::Namespace { metadata: ObjectMeta { labels: Some(labels), name: Some(namespace.name().to_owned()), ..ObjectMeta::default() }, ..v1::Namespace::default() };
    namespace.objects::<v1::Namespace>().create(&PostParams::default(), &object).await?;
    namespace.create(deadline()).await?;
    let uid = namespace.provide(&claim()).await?.uid;

    let refused = open(&shared, &namespace, &claim(), &uid).await.map(drop);
    assert_eq!((refused.map_err(|failure| failure.kind()), namespace.consumers(&claim().name).await?), (Err(ErrorKind::PermissionDenied), Vec::new()));
    Ok(())
}
