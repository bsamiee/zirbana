#![feature(array_try_map, default_field_values, map_try_insert, nonpoison_mutex, sync_nonpoison)]

use core::sync::atomic::{AtomicUsize, Ordering};
use core::{assert_matches, cmp::Reverse, error::Error, future::pending, iter, pin::pin, time::Duration};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs::File;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, nonpoison::Mutex};
use std::time::SystemTime;

use async_trait::async_trait;
use futures::{FutureExt, StreamExt, TryStreamExt, stream};
use jiff::Timestamp;
use percent_encoding::percent_decode_str;
use proptest::{prelude::prop_assert_eq, property_test};
use rstest::rstest;
use tempfile::NamedTempFile;
use tokio::time::{Instant, sleep, timeout};
use url::form_urlencoded;
use uuid::Uuid;
use zirbana_accounts::{Provider, ProviderError, Refusal};
use zirbana_accounts_tests::{Bytes, Request};
use zirbana_backup::{
    Archive, Backend, Capture, Expiry, Extent, Need, Object, ObjectVersion, Policy, Problem, Repository, RepositoryError, RetainedArchive, Selection, Store, Subject, Terms, Unread, Upload, Uploaded,
    Versions,
};
use zirbana_backup_tests::{Archives, a_cut_backup_keeps_what_it_reports, contents, file, keeps_the_contract, prune, prune_by, subject};
use zirbana_faults::{Failpoint, Fault, Pause, Schedule, SweepError, block_on, block_on_paused, interleave, sweep};

// --- [MODULES] -------------------------------------------------------------------------

mod azure;
mod google;
mod host;

// --- [VALUES] --------------------------------------------------------------------------

const ARCHIVE: &[u8] = b"archive";
const OTHER: &[u8] = b"other contents";
const PROVIDER: Provider = Provider::Other("The store of the cases");

static BEGAN: LazyLock<(Timestamp, Instant)> = LazyLock::new(|| (Timestamp::now(), Instant::now()));

// --- [TYPES] ---------------------------------------------------------------------------

// --- [OBJECT_STORE]

#[derive(Debug, Clone)]
struct Stored {
    contents: Vec<u8> = Vec::new(),
    record: Option<String> = None,
    received: Timestamp = Timestamp::UNIX_EPOCH,
}

#[derive(Debug, Clone)]
struct FaultyStore {
    objects: Arc<Mutex<BTreeMap<String, Stored>>>,
    point: Arc<Failpoint>,
    unread: Option<String> = None,
    listed_until: Timestamp = Timestamp::MAX,
}

impl FaultyStore {
    fn new() -> Self { Self { objects: Arc::default(), point: Failpoint::off(), .. } }
    fn fork(&self) -> Self { Self { objects: Arc::new(Mutex::new(self.objects.lock().clone())), ..Self::new() } }
    fn behind(self, point: &Arc<Failpoint>) -> Self { Self { point: Arc::clone(point), ..self } }

    fn archives(self) -> io::Result<Archives> { Archives::new(Store::new(self)) }
    fn keys(&self) -> Vec<String> { self.objects.lock().keys().cloned().collect() }

    async fn call<T>(&self, effect: impl FnOnce(&mut BTreeMap<String, Stored>) -> T) -> Result<T, ProviderError> {
        self.point.call(async { Ok(effect(&mut self.objects.lock())) }, || ProviderError::TimedOut).await
    }

    async fn read<T>(&self, key: &str, part: impl FnOnce(&Stored) -> T) -> Result<Option<T>, ProviderError> {
        (self.unread.as_deref() != Some(key)).ok_or_else(|| PROVIDER.refuse(key, Refusal::Invalid("its login may not read it")))?;
        self.call(|objects| objects.get(key).map(part)).await
    }
}

#[async_trait]
impl Backend for FaultyStore {
    fn provider(&self) -> Provider { PROVIDER }

    async fn list(&self, prefix: &str, _: Versions) -> Result<Vec<ObjectVersion>, ProviderError> {
        let is_listed = |(key, stored): &(&String, &Stored)| key.starts_with(prefix) && stored.received <= self.listed_until;
        Ok(self.objects.lock().iter().filter(is_listed).map(|(key, stored)| ObjectVersion { key: key.clone(), version: None, received: stored.received }).collect())
    }

    async fn find(&self, key: &str, _: Option<&str>) -> Result<Option<Object>, ProviderError> {
        self.read(key, |Stored { contents, record, .. }| Object { version: None, bytes: contents.len() as u64, record: record.clone(), hold: None }).await
    }

    async fn create(&self, key: &str, Upload { file, record, .. }: Upload<'_>) -> Result<Uploaded, ProviderError> {
        let contents = fs_err::read(file).map_err(ProviderError::NotSent)?;
        let created =
            self.call(|objects| objects.try_insert(key.to_owned(), Stored { contents, record, received: now() }).map_or(Uploaded::PreconditionFailed, |_| Uploaded::Stored { version: None }));
        created.await.map_err(ProviderError::mutation)
    }

    async fn download(&self, key: &str, _: Option<&str>, mut file: File) -> Result<bool, ProviderError> {
        let contents = self.read(key, |stored| stored.contents.clone()).await?;
        contents.map(|contents| file.write_all(&contents)).transpose().map(|written| written.is_some()).map_err(ProviderError::NotSent)
    }

    async fn remove(&self, key: &str, _: Option<&str>) -> Result<(), ProviderError> { self.call(|objects| drop(objects.remove(key))).await.map_err(ProviderError::mutation) }
}

// --- [PROGRAMS]

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Act {
    Save(u128),
    Replace(u128),
    Remove(u128),
    Reserve(u128),
    Prove(u128),
    Prune,
}

impl Act {
    const EVERY: [Self; 9] = [Self::Save(4), Self::Replace(4), Self::Remove(1), Self::Remove(2), Self::Remove(4), Self::Reserve(1), Self::Prove(1), Self::Prove(2), Self::Prune];

    async fn run(self, store: FaultyStore, archives: &[Archive]) -> Result<(), RepositoryError> {
        let orders = store.archives()?;
        let receipt = |id| archives.iter().find(|archive| archive.id.uuid.as_u128() == id).ok_or_else(|| io::Error::from(io::ErrorKind::NotFound));
        let capture = |id| Capture { id: Uuid::from_u128(id), ..orders.capture(4) };
        match self {
            Self::Save(id) => orders.save(capture(id)).await.map(drop),
            Self::Replace(id) => {
                orders.remove(&orders.subject, &Uuid::from_u128(id).into()).await?;
                let other = file(OTHER)?;
                orders.save(Capture { file: other.path(), ..capture(id) }).await.map(drop)
            }
            Self::Remove(id) => orders.remove(&orders.subject, &Uuid::from_u128(id).into()).await,
            Self::Reserve(id) => {
                let request = Uuid::new_v4();
                let reserved = orders.reserve(receipt(id)?, request, Extent::Archive).await;
                if reserved.is_err() {
                    orders.release(&orders.subject, request).await?;
                }
                reserved
            }
            Self::Prove(id) => prove(&orders, receipt(id)?).await,
            Self::Prune => orders.expire().await.map(|pruned| assert_matches!(pruned.findings.as_slice(), [])),
        }
    }
}

struct Ended {
    act: Act,
    is_done: bool,
    left: BTreeMap<u128, u64>,
}

impl Ended {
    async fn after(act: Act, store: &FaultyStore, point: &Arc<Failpoint>, archives: &[Archive]) -> Result<Self, RepositoryError> {
        let is_done = match Box::pin(act.run(store.clone().behind(point), archives)).await {
            Ok(()) => true,
            Err(RepositoryError::Archive { .. }) => false,
            Err(failure) => return Err(failure),
        };
        Ok(Self { act, is_done, left: held(store).await? })
    }

    fn holds(&self, other: &Self) -> bool {
        match self.act {
            _ if !self.is_done => true,
            Act::Save(id) => self.left.get(&id) == Some(&(ARCHIVE.len() as u64)),
            Act::Replace(id) => self.left.get(&id) == Some(&(OTHER.len() as u64)),
            Act::Remove(id) => !self.left.contains_key(&id) || [Act::Save(id), Act::Replace(id)].contains(&other.act),
            Act::Reserve(id) | Act::Prove(id) => self.left.contains_key(&id),
            Act::Prune => true,
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn query(request: &Request<Bytes>) -> HashMap<String, String> { form_urlencoded::parse(request.uri().query().unwrap_or_default().as_bytes()).into_owned().collect() }

fn object_name(request: &Request<Bytes>) -> String {
    let name = request.uri().path().rsplit_once('/').map_or("", |(_, name)| name);
    percent_decode_str(name).decode_utf8_lossy().into_owned()
}

fn now() -> Timestamp {
    let (recorded, began) = *BEGAN;
    recorded + began.elapsed()
}

fn remaining(archive: &Archive, need: Need) -> RetainedArchive { RetainedArchive { archive: archive.clone(), need } }

async fn prove(storage: &Repository, archive: &Archive) -> Result<(), RepositoryError> {
    let (_, proof) = storage.download(archive, NamedTempFile::new()?).await?.rehearse(async |_| Ok::<_, RepositoryError>(())).await?;
    storage.record_rehearsal(proof).await
}

async fn held(store: &FaultyStore) -> Result<BTreeMap<u128, u64>, RepositoryError> {
    let orders = store.fork().archives()?;
    Ok(orders.list(Some(&orders.subject), Versions::Current).await?.archives.into_iter().map(|archive| (archive.id.uuid.as_u128(), archive.bytes)).collect())
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn stored() -> io::Result<(FaultyStore, Archives)> {
    let store = FaultyStore::new();
    Ok((store.clone(), store.archives()?))
}

fn unfinished(folder: &Path, key: &str, age: Duration) -> io::Result<PathBuf> {
    let received = SystemTime::try_from(Timestamp::now() - age).map_err(io::Error::other)?;
    let stage = folder.join(".unfinished").join(format!("{key}.a1b2c3"));
    fs_err::create_dir_all(&stage)?;
    fs_err::write(stage.join("contents"), b"half")?;
    [stage.join("contents"), stage.clone()].into_iter().try_for_each(|path| fs_err::File::open(path)?.file().set_modified(received))?;
    Ok(stage)
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [STORES]

#[tokio::test]
async fn a_folder_keeps_the_contract() -> Result<(), Box<dyn Error>> {
    let folder = tempfile::tempdir()?;
    keeps_the_contract(Store::folder(folder.path().join("archives")), &contents(20_000)).await
}

#[rstest]
#[tokio::test]
async fn interrupted_backups_preserve_listed_archives(#[values(Fault::LostRequest, Fault::LostReply, Fault::CrashBefore, Fault::CrashAfter)] fault: Fault) -> Result<(), SweepError<RepositoryError>> {
    let large = contents(200_000);
    sweep(fault, 1, async |point| {
        let store = FaultyStore::new();
        let interrupted = Store::new(store.clone().behind(point));
        a_cut_backup_keeps_what_it_reports(Store::new(store), interrupted, "production", &large, async |backup| point.run(backup).await).await
    })
    .await
}

#[rstest]
#[tokio::test]
async fn programs_that_do_not_know_each_other_keep_what_they_report_and_delete_nothing_that_is_needed(#[values(&[], &[1], &[1, 2])] rehearsed: &'static [u128]) -> Result<(), Box<dyn Error>> {
    let (base, orders) = stored()?;
    let archives = orders.saved([1, 2, 3]).await?;
    for archive in archives.iter().filter(|archive| rehearsed.contains(&archive.id.uuid.as_u128())) {
        prove(&orders, archive).await?;
    }
    for (first, second) in Act::EVERY.into_iter().flat_map(|first| Act::EVERY.map(|second| (first, second))).filter(|(first, second)| first != second) {
        let interleaved = interleave(async |point| {
            let store = base.fork();
            let (one, other) = point.run(Ended::after(first, &store, &point.first, &archives), Ended::after(second, &store, &point.second, &archives)).await;
            let (both, left) = ([one?, other?], held(&store).await?);
            let proven = rehearsed.iter().copied().chain(both.iter().filter_map(|ended| if let Act::Prove(id) = ended.act { ended.is_done.then_some(id) } else { None })).collect::<BTreeSet<_>>();
            let [one, other] = &both;
            for (ended, later) in [(one, other), (other, one)] {
                assert!(ended.holds(later), "{:?} was reported and does not hold: {:?}", ended.act, ended.left);
                let is_reserved = ended.is_done && matches!(ended.act, Act::Reserve(id) if !left.contains_key(&id));
                assert!(!is_reserved, "{:?} deleted what {:?} had reserved", later.act, ended.act);
                let [before, after] = [&ended.left, &left].map(|archives| proven.iter().any(|id| archives.contains_key(id)));
                assert!(after || !before || matches!(later.act, Act::Remove(_) | Act::Replace(_)), "{:?} deleted the last rehearsed archive", later.act);
                let newest = ended.left.last_key_value().map(|(id, _)| id);
                assert!(later.act != Act::Prune || newest.is_none_or(|newest| left.contains_key(newest)), "a run deleted the newest archive {newest:?}");
            }
            Ok::<_, RepositoryError>(())
        });
        interleaved.await.map_err(|broken| format!("{first:?} beside {second:?}, {broken}"))?;
    }
    Ok(())
}

// --- [CAPTURES]

#[tokio::test]
async fn the_settings_of_a_database_fit_into_the_metadata_amazon_takes() -> Result<(), Box<dyn Error>> {
    const MOST_BYTES: usize = 2 << 10;
    let (store, orders) = stored()?;
    let settings = (0..80).map(|index| (format!("autovacuum_vacuum_cost_limit_{index}"), format!("{}MB", index * 64))).collect::<BTreeMap<_, _>>();
    let Capture { subject, id, captured, expiry, file, .. } = orders.capture(1);
    let saved = orders.save(Capture { subject, id, captured, expiry, description: &settings, file, .. }).await?;
    let record = store.objects.lock().values().find_map(|stored| stored.record.clone()).ok_or("the archive has no record")?;
    assert!("archive".len() + record.len() <= MOST_BYTES, "{} bytes of a record under its name", record.len());
    assert_eq!(orders.refresh(&saved).await?.read_description::<BTreeMap<String, String>>()?, settings);
    Ok(())
}

#[tokio::test]
async fn a_login_without_read_access_saves_an_archive_and_gets_no_receipt_for_one_that_is_there() -> Result<(), Box<dyn Error>> {
    let (store, orders) = stored()?;
    let writer = FaultyStore { unread: Some(orders.key(&orders.subject, Uuid::from_u128(1))), ..store }.archives()?;
    let [saved] = writer.saved([1]).await?;
    assert_eq!(saved.bytes, ARCHIVE.len() as u64, "the first save compares nothing");
    assert_matches!(writer.saved([1]).await, Err(RepositoryError::Unread(unread)) if unread.id == saved.id, "nobody can compare what is there");
    Ok(())
}

// --- [FOLDERS]

#[tokio::test]
async fn what_killed_saves_left_in_a_folder_goes_by_its_age_unless_it_is_reserved() -> Result<(), Box<dyn Error>> {
    const DAY: Duration = Duration::from_hours(24);
    let folder = tempfile::tempdir()?;
    let orders = Archives::new(Store::folder(folder.path().to_owned()))?;
    let mail = subject("mail");
    let stages = [(&orders.subject, 1, 1), (&orders.subject, 2, 8), (&orders.subject, 3, 6), (&orders.subject, 4, 0), (&mail, 2, 8)];
    let stages = stages.try_map(|(subject, id, days)| unfinished(folder.path(), &orders.key(subject, Uuid::from_u128(id)), DAY * days))?;
    let left = || stages.each_ref().map(|stage| fs_err::exists(stage).ok()).map(Option::unwrap_or_default);
    let [archive] = orders.saved([1]).await?;
    assert_eq!(left(), [true, false, true, true, true], "a save ends what a killed one of its subject left more than a week ago");

    orders.reserve(&archive, Uuid::new_v4(), Extent::Archive).await?;
    let policy = Policy { keep: Duration::MAX, idle: Duration::from_hours(1) };
    assert_matches!(prune_by(&orders, &orders.subject, policy, || true, |_| false).await?.findings.as_slice(), []);
    assert_eq!(left(), [true, false, false, true, true], "the uploads of a reserved archive, of killed saves, of one that runs and of another subject");
    Ok(())
}

#[tokio::test]
async fn an_archive_without_its_contents_is_unread_and_one_with_others_gets_no_receipt_when_it_is_saved_again() -> Result<(), Box<dyn Error>> {
    let folder = tempfile::tempdir()?;
    let orders = Archives::new(Store::folder(folder.path().to_owned()))?;
    let [damaged, emptied] = orders.saved([1, 2]).await?;
    let contents = |archive: &Archive| folder.path().join(orders.key(&orders.subject, archive.id.uuid)).join("contents");
    fs_err::remove_file(contents(&emptied))?;
    let listing = orders.list(Some(&orders.subject), Versions::Current).await?;
    assert_eq!((listing.archives, listing.unread.into_iter().map(|unread| unread.id).collect::<Vec<_>>()), (vec![damaged.clone()], vec![emptied.id]));
    fs_err::write(contents(&damaged), b"damaged")?;
    assert_matches!(orders.saved([1]).await, Err(RepositoryError::Archive { problem: Problem::Damaged { actual }, .. }) if actual != damaged.sha256);
    Ok(())
}

// --- [DISCOVERY]

#[property_test]
fn listing_and_removal_match_the_exact_subject(#[strategy = "[a-z0-9 ./=%é-]{1,6}"] service: String, #[strategy = "\\PC{1,6}"] name: String, #[strategy = "[a-z0-9 ./=%é-]{1,3}"] suffix: String) {
    let own = Subject { service: service.clone(), name: name.clone() };
    let others = [Subject { service: format!("{service}{suffix}"), name: name.clone() }, Subject { service, name: format!("{name}{suffix}") }];
    let (listed, left) = block_on(async {
        let (store, repository) = stored()?;
        store.objects.lock().extend(iter::once(&own).chain(&others).map(|subject| (repository.key(subject, Uuid::nil()), Stored { .. })));
        let listed = repository.list(Some(&own), Versions::Current).await?.unread;
        repository.remove(&own, &Uuid::nil().into()).await?;
        Ok((listed, repository.subjects(Versions::Current).await?))
    })?;
    prop_assert_eq!(listed.iter().map(|unread| &unread.subject).collect::<Vec<_>>(), [&own]);
    prop_assert_eq!(left, BTreeSet::from(others));
}

#[rstest]
#[case::without_its_record(true)]
#[case::read_denied(false)]
#[tokio::test]
async fn an_unread_archive_blocks_automatic_selection(#[case] is_readable: bool) -> Result<(), Box<dyn Error>> {
    let (store, orders) = stored()?;
    let [older, unread] = orders.saved([10, 20]).await?;
    let key = orders.key(&orders.subject, unread.id.uuid);
    store.objects.lock().insert(key.clone(), Stored { .. });
    let reader = FaultyStore { unread: (!is_readable).then_some(key), ..store }.archives()?;
    let latest = async || reader.find(&orders.subject, &Selection::Latest).await;
    let is_expected = |found: &Unread| found.id == unread.id && found.bytes.is_some() == is_readable;
    assert_matches!(latest().await, Err(RepositoryError::Unread(found)) if is_expected(&found), "the unread archive could be the newest");
    let [fresh] = orders.saved([30]).await?;
    assert_matches!(latest().await, Err(RepositoryError::Unread(found)) if is_expected(&found), "nobody knows when it was captured");
    assert_eq!(reader.find(&orders.subject, &fresh.id.clone().into()).await?.as_ref(), Some(&fresh), "explicit archive selection");
    let pruned = reader.expire().await?;
    assert_eq!(pruned.expired, [older]);
    assert_matches!(pruned.findings.as_slice(), [RepositoryError::Unread(found)] if is_expected(found), "retention reports unread archives");
    reader.remove(&orders.subject, &unread.id).await?;
    assert_eq!(latest().await?, Some(fresh));
    Ok(())
}

#[tokio::test]
async fn the_latest_archive_is_none_a_restore_set_aside() -> Result<(), Box<dyn Error>> {
    let (_, orders) = stored()?;
    let [backup] = orders.saved([1]).await?;
    orders.save(Capture { expiry: Expiry::At(Timestamp::MAX), ..orders.capture(2) }).await?;
    assert_eq!(orders.find(&orders.subject, &Selection::Latest).await?, Some(backup));
    Ok(())
}

// --- [RESERVATIONS]

#[rstest]
#[tokio::test]
async fn a_reservation_keeps_its_extent_until_it_is_released_or_its_request_has_ended(
    #[values(Extent::Archive, Extent::Subject)] extent: Extent,
    #[values(true, false)] is_released: bool,
) -> Result<(), Box<dyn Error>> {
    let ((store, orders), request) = (stored()?, Uuid::from_u128(9));
    let [reserved, other, latest] = orders.saved([1, 2, 3]).await?;
    for _ in 0..2 {
        prove(&orders, &latest).await?;
    }
    orders.reserve(&reserved, request, extent).await?;
    let refused = orders.remove(&orders.subject, &reserved.id).await;
    assert_matches!(refused, Err(RepositoryError::Archive { id, problem: Problem::Needed(Need::Reserved { request: by }), .. }) if (id, by) == (reserved.id.uuid, request));

    let (recent, older) = (remaining(&latest, Need::Recent), [other, reserved.clone()]);
    let (free, protected) = older.split_at(usize::from(extent == Extent::Archive));
    let staying = iter::once(recent.clone()).chain(protected.iter().map(|archive| remaining(archive, Need::Reserved { request }))).collect::<Vec<_>>();
    for (has_ended, expired, staying) in [(false, free, staying), (true, protected, vec![recent])] {
        if has_ended && is_released {
            orders.release(&orders.subject, request).await?;
            assert_matches!(orders.reserve(&reserved, request, extent).await, Err(RepositoryError::Released { .. }), "a late repetition would protect nothing");
        }
        let is_over = |asked: Uuid| has_ended && !is_released && asked == request;
        let previewed = orders.preview(&orders.subject, Duration::ZERO, async |asked| is_over(asked)).await?;
        let pruned = prune_by(&orders, &orders.subject, Policy { keep: Duration::ZERO, .. }, || true, is_over).await?;
        for pruned in [previewed, pruned] {
            assert_eq!((pruned.expired.as_slice(), &pruned.remaining), (expired, &staying), "beside a request that has ended: {has_ended}");
        }
    }
    orders.remove(&orders.subject, &latest.id).await?;
    let emptied = orders.expire().await?;
    assert_matches!((emptied.expired.as_slice(), emptied.remaining.as_slice(), emptied.restorable_since()), ([], [], None), "every archive is gone");
    assert_eq!(store.keys(), [""; 0], "retention clears what finished operations recorded");
    Ok(())
}

#[tokio::test]
async fn a_listing_that_lags_admits_neither_a_restore_nor_a_deletion() -> Result<(), Box<dyn Error>> {
    let (store, orders) = stored()?;
    let [archive] = orders.saved([1]).await?;
    let lagging = FaultyStore { listed_until: now(), ..store }.archives()?;
    assert_matches!(lagging.reserve(&archive, Uuid::from_u128(9), Extent::Archive).await, Err(RepositoryError::Storage(ProviderError::Unusable { .. })));
    assert_matches!(lagging.remove(&orders.subject, &archive.id).await, Err(RepositoryError::Storage(ProviderError::Unusable { .. })));
    assert_eq!(orders.refresh(&archive).await?, archive);
    Ok(())
}

// --- [LEASES]

#[property_test]
fn leased_work_takes_turns(schedule: Schedule) {
    let (peak, finished) = block_on_paused(async {
        let (store, inside, peak) = (FaultyStore::new(), AtomicUsize::new(0), AtomicUsize::new(0));
        let storages = [(); 3].map(|()| store.clone().archives());
        let working = async |orders: &Archives| {
            let work = async || {
                peak.fetch_max(inside.fetch_add(1, Ordering::Relaxed) + 1, Ordering::Relaxed);
                sleep(Duration::from_mins(1)).await;
                inside.fetch_sub(1, Ordering::Relaxed);
            };
            orders.leased(&orders.subject, Terms { patience: Duration::from_hours(6), .. }, work).await
        };
        let outcomes = schedule.run(storages.iter().flatten().map(|orders| working(orders).boxed_local())).await;
        (peak.load(Ordering::Relaxed), outcomes.iter().filter(|outcome| outcome.is_ok()).count())
    })?;
    prop_assert_eq!((peak, finished), (1, 3));
}

#[tokio::test(start_paused = true)]
async fn a_request_that_died_holds_its_subject_for_the_term_it_stated() -> Result<(), Box<dyn Error>> {
    let (store, [long, short]) = (FaultyStore::new(), [60, 1].map(|minutes| Terms { term: Duration::from_mins(minutes), .. }));
    let [killed, next] = [(); 2].try_map(|()| store.clone().archives())?;
    let renewed = timeout(long.term * 6, killed.leased(&killed.subject, long, pending::<()>)).await;
    assert!(renewed.is_err(), "ended before it was killed: {renewed:?}");
    let take_turn = async || next.leased(&next.subject, short, async || ()).await;
    sleep(short.term * 2).await;
    assert_matches!(take_turn().await, Err(RepositoryError::Leased { .. }), "the next request asks for a shorter term");
    sleep(long.term).await;
    take_turn().await?;
    assert_matches!(next.expire().await?.findings.as_slice(), []);
    assert_eq!(store.keys(), [""; 0], "a run clears the entries of ended leases");
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_request_that_stalled_until_others_closed_it_does_no_work() -> Result<(), Box<dyn Error>> {
    let (store, stalling, terms) = (FaultyStore::new(), Pause::after(0), Terms { .. });
    let (stalled, next) = (store.clone().behind(&stalling.point).archives()?, store.archives()?);
    let mut late = pin!(stalled.leased(&stalled.subject, terms, async || ()));
    let stalling = stalling.during(&mut late).await?;
    sleep(terms.term * 2).await;
    next.leased(&next.subject, terms, async || ()).await?;
    stalling.resume();
    assert_matches!(late.await, Err(RepositoryError::Released { .. }), "a third request would not see it at work");
    Ok(())
}

#[rstest]
#[case::a_renewal_without_an_answer(Fault::LostRequest.at(1), false, true)]
#[case::a_store_that_stays_silent(Fault::CrashBefore.at(1), false, false)]
#[case::an_operator_who_releases_its_request(Failpoint::off(), true, false)]
#[tokio::test(start_paused = true)]
async fn leased_work_ends_before_somebody_else_could_begin(#[case] point: Arc<Failpoint>, #[case] is_released: bool, #[case] is_finished: bool) -> Result<(), Box<dyn Error>> {
    let (store, terms, began) = (FaultyStore::new(), Terms { .. }, Instant::now());
    let (worker, operator) = (store.clone().behind(&point).archives()?, store.archives()?);
    let releasing = async {
        sleep(Duration::from_secs(1)).await;
        match operator.leased(&operator.subject, terms, async || ()).await {
            Err(RepositoryError::Leased { request, .. }) if is_released => operator.release(&operator.subject, request).await,
            Err(RepositoryError::Leased { .. }) => Ok(()),
            taken => Err(io::Error::other(format!("two requests at a time: {taken:?}")).into()),
        }
    };
    let (outcome, released) = tokio::join!(worker.leased(&worker.subject, terms, || sleep(terms.term * 2)), releasing);
    released?;
    let is_lapsed = matches!(outcome, Err(RepositoryError::Lapsed { .. }));
    assert_eq!((outcome.is_ok(), is_lapsed, began.elapsed() < terms.term), (is_finished, !is_finished, !is_finished), "{outcome:?} after {:?}", began.elapsed());
    Ok(())
}

// --- [DELETION]

#[rstest]
#[case::the_last_rehearsed_one(&[1, 2], 2, 1)]
#[case::the_newest_one(&[], 3, 2)]
#[tokio::test]
async fn an_archive_whose_deletion_is_open_displaces_no_other_and_takes_no_new_contents(#[case] rehearsed: &[u128], #[case] abandoned: u64, #[case] displaced: u128) -> Result<(), Box<dyn Error>> {
    let ((store, orders), point) = (stored()?, Fault::CrashAfter.at(0));
    let archives = orders.saved([1, 2, 3]).await?;
    for archive in archives.iter().filter(|archive| rehearsed.contains(&archive.id.uuid.as_u128())) {
        prove(&orders, archive).await?;
    }
    let abandoned = orders.capture(abandoned);
    let archive = archives.iter().find(|archive| archive.id.uuid == abandoned.id).ok_or("no such archive")?;
    let killed = store.behind(&point).archives()?;
    assert_matches!(point.run(killed.remove(&orders.subject, &archive.id)).await, None, "the deletion was announced");
    let refused = orders.save(abandoned).await;
    let Err(RepositoryError::Archive { problem: Problem::Deleting { request }, .. }) = refused else { return Err(format!("saving {} again returned {refused:?}", archive.id).into()) };
    assert_matches!(orders.reserve(archive, Uuid::new_v4(), Extent::Archive).await, Err(RepositoryError::Archive { problem: Problem::Deleting { .. }, .. }), "a restore could lose it");
    let is_expired = async || Ok::<_, RepositoryError>(orders.expire().await?.expired.iter().any(|archive| archive.id.uuid.as_u128() == displaced));
    assert!(!is_expired().await?, "archive {displaced} goes while its successor is on its way out");
    orders.release(&orders.subject, request).await?;
    assert!(is_expired().await?, "its successor counts again");
    Ok(())
}

#[tokio::test]
async fn a_rehearsal_counts_for_the_contents_it_had_and_not_for_a_replacement() -> Result<(), Box<dyn Error>> {
    let (store, orders) = stored()?;
    let archives = orders.saved([1, 2, 3]).await?;
    for archive in &archives {
        prove(&orders, archive).await?;
    }
    let [fallback, proven, stale] = archives;
    let (_, repeated) = orders.download(&stale, NamedTempFile::new()?).await?.rehearse(async |_| Ok::<_, RepositoryError>(())).await?;
    store.objects.lock().remove(&orders.key(&orders.subject, stale.id.uuid));
    let orders = orders.of(OTHER)?;
    let [replacement, _] = orders.saved([3, 4]).await?;
    assert_matches!(orders.record_rehearsal(repeated).await, Err(RepositoryError::Archive { id, problem: Problem::Conflict, .. }) if id == stale.id.uuid);
    assert_eq!(orders.expire().await?.expired, [replacement, fallback]);
    assert_eq!(orders.refresh(&proven).await?, proven);
    Ok(())
}

// --- [EXPIRY]

#[rstest]
#[case::age_counts_from_the_newest_capture(&[(1, Expiry::Scheduled), (2, Expiry::Scheduled), (5, Expiry::Scheduled)], &[], &[None, Some(Need::Recent), Some(Need::Recent)])]
#[case::a_capture_ahead_of_its_receipt_counts_from_the_receipt(&[(1, Expiry::Scheduled), (3, Expiry::Scheduled), (90, Expiry::Scheduled)], &[(2, 5)], &[None, Some(Need::Recent), Some(Need::Recent)])]
#[case::a_capture_ahead_of_all_receipts_holds_up_no_expiry(&[(90, Expiry::Scheduled), (1, Expiry::Scheduled), (9, Expiry::Scheduled)], &[(0, 1)], &[Some(Need::Recent), None, Some(Need::Recent)])]
#[case::archives_outside_the_schedule_set_no_age(&[(1, Expiry::Scheduled), (90, Expiry::Never)], &[], &[Some(Need::Recent), Some(Need::Requested)])]
#[case::ends_need_no_schedule(&[(1, Expiry::At(Timestamp::UNIX_EPOCH)), (2, Expiry::At(Timestamp::MAX)), (3, Expiry::Never)], &[], &[None, Some(Need::Until(Timestamp::MAX)), Some(Need::Requested)])]
#[tokio::test]
async fn pruning_deletes_what_its_preview_lists(#[case] captures: &[(u64, Expiry)], #[case] receipts: &[(u128, u64)], #[case] needs: &[Option<Need>]) -> Result<(), Box<dyn Error>> {
    let ((store, orders), damaged) = (stored()?, Uuid::from_u128(100));
    store.objects.lock().insert(orders.key(&orders.subject, damaged), Stored { .. });
    let saving = stream::iter(iter::zip(0.., captures)).then(async |(id, &(second, expiry))| orders.save(Capture { expiry, id: Uuid::from_u128(id), ..orders.capture(second) }).await);
    let saved = saving.try_collect::<Vec<_>>().await?;
    for &(id, second) in receipts {
        store.objects.lock().entry(orders.key(&orders.subject, Uuid::from_u128(id))).and_modify(|stored| stored.received = Timestamp::UNIX_EPOCH + Duration::from_secs(second));
    }
    let keep = Duration::from_secs(3);
    let expired = iter::zip(&saved, needs).filter(|(_, need)| need.is_none()).map(|(archive, _)| archive.clone()).collect::<Vec<_>>();
    let mut staying = iter::zip(&saved, needs).filter_map(|(archive, need)| Some(remaining(archive, (*need)?))).collect::<Vec<_>>();
    staying.sort_by_key(|remaining| Reverse(remaining.archive.captured));

    for pruned in [orders.preview(&orders.subject, keep, async |_| false).await?, prune(&orders, &orders.subject, keep).await?] {
        assert_eq!((&pruned.expired, &pruned.remaining, pruned.restorable_since()), (&expired, &staying, staying.last().map(|remaining| remaining.archive.captured)));
        assert_matches!(pruned.findings.as_slice(), [RepositoryError::Unread(unread)] if unread.id.uuid == damaged);
    }
    let current = orders.list(Some(&orders.subject), Versions::Current).await?;
    assert_eq!(current.archives, staying.into_iter().map(|remaining| remaining.archive).collect::<Vec<_>>());
    Ok(())
}

#[tokio::test]
async fn a_run_names_what_it_did_not_reach_once_it_is_refused() -> Result<(), Box<dyn Error>> {
    let ((_, orders), request) = (stored()?, Uuid::from_u128(9));
    let [oldest, reserved, next, latest] = orders.saved([1, 2, 3, 4]).await?;
    orders.reserve(&reserved, request, Extent::Archive).await?;
    let stopping = async |admitted, has_ended| {
        let asked = AtomicUsize::new(0);
        prune_by(&orders, &orders.subject, Policy { keep: Duration::ZERO, .. }, || asked.fetch_add(1, Ordering::Relaxed) < admitted, |_| has_ended).await
    };
    assert_matches!(stopping(0, true).await, Err(RepositoryError::Unreached { subject }) if subject == orders.subject);
    let unchanged = stopping(1, true).await?;
    assert_matches!((unchanged.expired.as_slice(), unchanged.findings.as_slice()), ([], [RepositoryError::Unreached { .. }]));
    assert!(orders.is_reserved(&orders.subject, &reserved.id).await?, "nobody released the request of {}", reserved.id);
    let pruned = stopping(2, false).await?;
    assert_matches!(pruned.findings.as_slice(), [RepositoryError::Unreached { .. }]);
    assert_eq!((pruned.restorable_since(), pruned.expired), (Some(oldest.captured), vec![next]));
    assert_eq!(pruned.remaining, [remaining(&latest, Need::Recent), remaining(&reserved, Need::Reserved { request }), remaining(&oldest, Need::Overdue)]);
    assert_eq!(orders.list(Some(&orders.subject), Versions::Current).await?.archives, [latest, reserved, oldest]);
    Ok(())
}
