use core::{fmt, iter, num::NonZero, ops::RangeInclusive};
use std::collections::{BTreeMap, BTreeSet};

use futures::future::join_all;
use futures::stream::{self, StreamExt, TryStreamExt};
use itertools::{Itertools, chain};
use jiff::{SignedDuration, Timestamp};
use serde::Deserialize;
use serde_json::Deserializer;

use super::archive::{Archive, BackupKind, BaseBackup, Cluster, Segment, Timeline, Writer};
use super::{ArchiveError, Recovery, Stanza};
use crate::errors::PostgresError;
use crate::replication::{Lsn, Position};

// --- [VALUES] --------------------------------------------------------------------------

const TIMES: &str = r#"
staged=$(mktemp --directory)
trap 'rm --recursive --force "$staged"' EXIT
folder=$1/${2%????????}
name=$(pgbackrest "$0" repo-ls --filter="^$2-" "$folder")
[ -n "$name" ] || { echo '{}'; exit; }
pgbackrest "$0" repo-get "$folder/$name" >"$staged/stored"
zstd --decompress --force --quiet --stdout "$staged/stored" >"$staged/$2"
{ TZ=UTC LC_ALL=C pg_waldump --rmgr=Transaction --rmgr=XLOG "$staged/$2" || :; } 2>/dev/null | gawk -v position="$3" '
    function bytes(lsn, halves) { split(lsn, halves, "/"); return strtonum("0x" halves[1]) * 2 ^ 32 + strtonum("0x" halves[2]) }
    match($0, /lsn: ([0-9A-F\/]+), .*desc: (COMMIT|ABORT|END_OF_RECOVERY).* ([0-9]{4}-[0-9]{2}-[0-9]{2}) ([0-9:.]+) UTC/, record) {
        side = bytes(record[1]) < bytes(position) ? "before" : "after"
        if (side == "before" || !(side in times)) times[side] = record[3] "T" record[4] "Z"
    }
    END { for (side in times) printf "%s\"%s\":\"%s\"", count++ ? "," : "{", side, times[side]; print count ? "}" : "{}" }'
"#;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub struct Reader<'run, Run> {
    pub stanza: &'run Stanza,
    pub concurrency: NonZero<usize>,
    pub run: Run,
}

#[derive(Clone, Copy, Default, Deserialize)]
struct Times {
    before: Option<Timestamp>,
    after: Option<Timestamp>,
}

// --- [WIRE]

#[derive(Deserialize)]
struct Description {
    db: Vec<Database>,
    backup: Vec<StoredBackup>,
    repo: Vec<StoredRepository>,
}

#[derive(Deserialize)]
#[serde(rename_all = "kebab-case")]
struct Database {
    id: u32,
    system_id: u64,
    version: String,
}

#[derive(Deserialize)]
struct DatabaseId {
    id: u32,
}

#[derive(Deserialize)]
struct NamedObject {
    name: String,
    oid: u32,
}

#[derive(Deserialize)]
struct StoredRepository {
    status: Status,
}

#[derive(Deserialize)]
struct Status {
    code: u32,
    message: String,
}

impl Status {
    const FAILED: u32 = 99;
}

#[derive(Deserialize)]
struct StoredBackup {
    label: String,
    #[serde(rename = "type")]
    kind: BackupKind,
    archive: Bounds<Segment>,
    lsn: Bounds<Lsn>,
    timestamp: Bounds<Seconds>,
    database: DatabaseId,
    info: BackupSize,
    #[serde(default)]
    error: bool,
    #[serde(default)]
    annotation: Annotation,
    #[serde(default, rename = "database-ref")]
    databases: Vec<NamedObject>,
    tablespace: Option<Vec<NamedObject>>,
}

impl StoredBackup {
    fn of(self, system: u64) -> BaseBackup {
        let Self { label, kind, archive, lsn, timestamp, info, error, annotation, .. } = self;
        let settings = annotation.settings.map(|settings| PostgresError::decode::<BTreeMap<String, String>>("settings of a base backup", Deserializer::from_str(&settings))).transpose();
        let is_damaged = error || settings.is_err();
        BaseBackup {
            label,
            kind,
            position: Position { system, timeline: archive.start.timeline, lsn: lsn.stop },
            first: archive.start,
            last: archive.stop,
            started: timestamp.start.0,
            completed: timestamp.stop.0.saturating_add(SignedDuration::from_secs(1)).unwrap_or(Timestamp::MAX),
            bytes: info.size,
            stored_bytes: info.repository.delta,
            image: annotation.image,
            settings: settings.ok().flatten().unwrap_or_default(),
            is_damaged,
        }
    }
}

#[derive(Default, Deserialize)]
struct Annotation {
    image: Option<String>,
    settings: Option<String>,
}

#[derive(Deserialize)]
struct Bounds<T> {
    start: T,
    stop: T,
}

#[derive(Deserialize)]
struct BackupSize {
    size: u64,
    repository: StoredSize,
}

#[derive(Deserialize)]
struct StoredSize {
    delta: u64,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
enum StoredEntry {
    File,
    Link,
    Path,
    Special,
}

#[derive(Clone, Copy, Deserialize)]
struct Seconds(#[serde(with = "jiff::fmt::serde::timestamp::second::required")] Timestamp);

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<Run: AsyncFn(&'static str, &[&str]) -> Result<Vec<u8>, PostgresError>> Reader<'_, Run> {
    pub async fn archive(&self, known: &Archive, writer: Option<Writer>) -> Result<Archive, PostgresError> {
        let listing = self.clusters().await?.into_iter().map(async |cluster| {
            let known = known.clusters.iter().find(|known| (known.system, &known.id) == (cluster.system, &cluster.id));
            Ok::<_, PostgresError>(Cluster { timelines: self.timelines_of(&cluster, known).await?, ..cluster })
        });
        let listed = Archive { clusters: join_all(listing).await.into_iter().collect::<Result<_, _>>()?, writer };
        let dating = listed.with_writer().map(async |(cluster, writer)| self.dated(cluster, writer).await);
        Ok(Archive { clusters: join_all(dating).await.into_iter().collect::<Result<_, _>>()?, writer })
    }

    pub async fn clusters(&self) -> Result<Vec<Cluster>, PostgresError> {
        let Some(Description { db, backup, .. }) = self.described(&[]).await? else { return Ok(Vec::new()) };
        let mut backups = backup.into_iter().map(|backup| (backup.database.id, backup)).into_group_map();
        let clusters = db.into_iter().map(|Database { id, system_id, version }| {
            let backups = backups.remove(&id).unwrap_or_default().into_iter().map(|backup| backup.of(system_id)).collect();
            Cluster { id: format!("{version}-{id}"), system: system_id, version, timelines: BTreeMap::new(), backups }
        });
        Ok(clusters.collect())
    }

    pub async fn available(&self, recovery: &Recovery) -> Result<Recovery, PostgresError> {
        let (target, BaseBackup { label, position, .. }) = (recovery.target(), recovery.backup());
        if self.clusters().await?.iter().flat_map(|cluster| &cluster.backups).any(|backup| backup.label == *label) {
            return Ok(recovery.clone());
        }
        let refused = |reason: fmt::Arguments<'_>| PostgresError::refused(self.stanza, format_args!("no longer has base backup {label}, and {reason}"));
        let other = target.resolve(&self.archive(&Archive::default(), None).await?).map_err(|unreached| refused(format_args!("{unreached}")))?;
        let is_same_line = (other.timeline(), other.backup().position.system) == (recovery.timeline(), position.system);
        let is_followed = is_same_line.ok_or_else(|| refused(format_args!("another one leads to {target} along timeline {} alone. Resolve the target again", other.timeline())));
        is_followed.map(|()| other)
    }

    pub async fn databases_beside(&self, recovery: &Recovery, databases: &[&str]) -> Result<Vec<u32>, PostgresError> {
        const FIRST_USER_OID: u32 = 16384;
        let label = &recovery.backup().label;
        let backups = self.described(&[&format!("--set={label}")]).await?.map_or_default(|described| described.backup);
        let tablespaces = backups.iter().flat_map(|backup| backup.tablespace.iter().flatten());
        PostgresError::unless(format_args!("base backup {label}"), tablespaces.map(|tablespace| format!("holds tablespace `{}`, whose folder the running server uses", tablespace.name)))?;
        let is_left_out = |name: &str| !databases.is_empty() && !databases.contains(&name);
        let others = backups.iter().flat_map(|backup| &backup.databases).filter(|other| other.oid >= FIRST_USER_OID && is_left_out(&other.name));
        Ok(others.map(|other| other.oid).collect())
    }

    pub async fn stanzas(&self) -> Result<Vec<Stanza>, PostgresError> { Ok(self.names(&["backup"]).await?.into_iter().filter_map(|name| Stanza::try_from(name).ok()).collect()) }

    pub async fn timelines(&self, system: u64) -> Result<BTreeSet<u32>, PostgresError> {
        let clusters = self.clusters().await?.into_iter().filter(|cluster| cluster.system == system);
        let listing = clusters.map(async |cluster| self.names(&[&self.folder(&cluster)]).await);
        let names = join_all(listing).await.into_iter().collect::<Result<Vec<_>, _>>()?.concat();
        Ok(names.iter().filter_map(|name| history(name).or_else(|| Segment::first_in(name).map(|directory| directory.timeline))).collect())
    }

    // --- [LISTINGS]

    async fn timelines_of(&self, cluster: &Cluster, known: Option<&Cluster>) -> Result<BTreeMap<u32, Timeline>, PostgresError> {
        let folder = self.folder(cluster);
        let (complete, names) = match known {
            None => (Vec::new(), self.names(&["--recurse", &folder]).await?),
            Some(known) => {
                let names = self.names(&[&folder]).await?;
                let (complete, open) = known.split(names.iter().filter_map(|name| Segment::first_in(name)));
                let nested = self.nested(&folder, open).await?;
                (complete, names.into_iter().chain(nested).collect())
            }
        };
        let reading = names.iter().filter_map(|name| history(name)).map(async |timeline| {
            let file = self.pgbackrest("repo-get", &[&format!("{folder}/{timeline:08X}.history")]).await?;
            let forks = forks(&String::from_utf8_lossy(&file)).ok_or_else(|| PostgresError::refused("archive", format_args!("holds an unreadable history of timeline {timeline}")))?;
            Ok::<_, PostgresError>((timeline, forks))
        });
        let mut forks = stream::iter(reading).buffer_unordered(self.concurrency.get()).try_collect::<BTreeMap<_, _>>().await?;
        let mut wal = contiguous(&complete, &names).into_group_map();
        let timelines = chain!(wal.keys(), forks.keys()).copied().collect::<BTreeSet<_>>();
        let timelines = timelines.into_iter().map(|timeline| {
            let listed = Timeline { forks: forks.remove(&timeline), wal: wal.remove(&timeline).unwrap_or_default(), ..Timeline::default() };
            (timeline, listed.recalling(known.and_then(|known| known.timelines.get(&timeline))))
        });
        Ok(timelines.collect())
    }

    async fn nested(&self, folder: &str, directories: impl IntoIterator<Item = Segment>) -> Result<Vec<String>, PostgresError> {
        let listing = directories.into_iter().map(async |directory| self.names(&[&format!("{folder}/{}", directory.directory())]).await);
        stream::iter(listing).buffer_unordered(self.concurrency.get()).try_concat().await
    }

    async fn names(&self, arguments: &[&str]) -> Result<Vec<String>, PostgresError> {
        let listed = self.pgbackrest("repo-ls", &[&["--output=json"], arguments].concat()).await?;
        let listed = PostgresError::decode::<BTreeMap<String, StoredEntry>>("pgbackrest repo-ls", Deserializer::from_slice(&listed))?;
        Ok(listed.into_keys().filter_map(|path| Some(path.rsplit('/').next()?.to_owned())).collect())
    }

    // --- [TIMES]

    async fn dated(&self, cluster: &Cluster, writer: Option<Writer>) -> Result<Cluster, PostgresError> {
        let cluster = cluster.clone().with_times(writer.and_then(|writer| cluster.confirmed_by(&writer)));
        let reading = cluster.undated().map(async |(timeline, position)| Ok::<_, PostgresError>((timeline, position, self.times(&cluster, timeline, position).await?)));
        let times = stream::iter(reading).buffer_unordered(self.concurrency.get()).try_collect::<Vec<_>>().await?;
        Ok(cluster.with_times(times))
    }

    async fn times(&self, cluster: &Cluster, timeline: u32, position: Lsn) -> Result<Times, PostgresError> {
        let (option, folder, position_text) = (self.stanza_option(), self.folder(cluster), position.to_string());
        let mut times = Times::default();
        for segment in cluster.segments_before(timeline, position) {
            let read = (self.run)("repo-get", &["bash", "-ec", TIMES, &option, &folder, &segment.to_string(), &position_text]).await?;
            let Times { before, after } = PostgresError::decode("pg_waldump", Deserializer::from_slice(&read))?;
            times = Times { before, after: times.after.or(after) };
            if before.is_some() {
                break;
            }
        }
        Ok(times)
    }

    // --- [COMMANDS]

    async fn described(&self, arguments: &[&str]) -> Result<Option<Description>, PostgresError> {
        let described = self.pgbackrest("info", &[&["--output=json"], arguments].concat()).await?;
        let described = PostgresError::decode::<Vec<Description>>("pgbackrest info", Deserializer::from_slice(&described))?.into_iter().next();
        let failed = described.iter().flat_map(|described| &described.repo).find(|repository| repository.status.code == Status::FAILED);
        let failed = failed.map(|repository| ArchiveError::new(self.stanza, "info", None, repository.status.message.clone()));
        failed.map_or(Ok(described), |failed| Err(failed.into()))
    }

    pub(crate) async fn pgbackrest(&self, command: &'static str, arguments: &[&str]) -> Result<Vec<u8>, PostgresError> {
        (self.run)(command, &[&["pgbackrest", command, &self.stanza_option()], arguments].concat()).await
    }

    fn stanza_option(&self) -> String { format!("--stanza={}", self.stanza) }

    fn folder(&self, cluster: &Cluster) -> String { format!("archive/{}/{}", self.stanza, cluster.id) }
}

// --- [NAMES]

fn history(name: &str) -> Option<u32> { u32::from_str_radix(name.strip_suffix(".history")?, 16).ok() }

fn stored(names: &[String]) -> impl Iterator<Item = (Segment, &str)> {
    names.iter().filter_map(|name| {
        let (segment, file) = name.split_once('-')?;
        Some((segment.parse().ok()?, file.split_once('.').map_or(file, |(hash, _)| hash)))
    })
}

fn contiguous(complete: &[Segment], names: &[String]) -> impl Iterator<Item = (u32, RangeInclusive<u64>)> {
    let complete = complete.iter().map(|&Segment { timeline, number }| (timeline, number..=number + Segment::PER_DIRECTORY - 1));
    let unambiguous = stored(names).into_group_map().into_iter().filter(|(_, hashes)| hashes.iter().all_equal());
    let single = unambiguous.map(|(Segment { timeline, number }, _)| (timeline, number..=number));
    complete.chain(single).sorted_by_key(|(timeline, wal)| (*timeline, *wal.start())).coalesce(|(timeline, left), (next, right)| {
        let is_adjacent = timeline == next && left.end() + 1 == *right.start();
        is_adjacent.then(|| (timeline, *left.start()..=*right.end())).ok_or(((timeline, left), (next, right)))
    })
}

fn forks(history: &str) -> Option<BTreeMap<u32, Lsn>> {
    let lines = history.lines().map(str::trim).filter(|line| !line.is_empty() && !line.starts_with('#'));
    lines.map(|line| line.split('\t').next_tuple().and_then(|(timeline, fork)| Some((timeline.parse().ok()?, fork.parse().ok()?)))).collect()
}

// --- [KNOWN_CONTENTS]

impl Cluster {
    fn split(&self, directories: impl Iterator<Item = Segment> + Clone) -> (Vec<Segment>, Vec<Segment>) {
        let oldest = directories.clone().map(|directory| (directory.timeline, directory.number)).into_grouping_map().min();
        directories.partition(|&Segment { timeline, number }| {
            let is_expiring = oldest.get(&timeline) == Some(&number);
            !is_expiring && self.segments(timeline, number).is_some_and(|wal| wal.contains(&(number + Segment::PER_DIRECTORY - 1)))
        })
    }

    fn confirmed_by(&self, writer: &Writer) -> Option<(u32, Lsn, Times)> {
        let last = *self.timelines.get(&writer.timeline)?.wal.last()?.end();
        let through = writer.reaches(self)?;
        Some((writer.timeline, Segment { timeline: writer.timeline, number: last }.end(), Times { before: Some(through), after: None }))
    }

    fn with_times(self, times: impl IntoIterator<Item = (u32, Lsn, Times)>) -> Self {
        let mut times = times.into_iter().map(|(timeline, position, times)| (timeline, (position, times))).into_group_map();
        let timelines = self.timelines.into_iter().map(|(timeline, contents)| {
            let times = times.remove(&timeline).unwrap_or_default();
            let began = contents.began.or_else(|| times.iter().find_map(|(_, times)| times.after));
            let through = contents.through.into_iter().chain(times.into_iter().filter_map(|(position, times)| Some((position, times.before?)))).collect();
            (timeline, Timeline { forks: contents.forks, began, wal: contents.wal, through })
        });
        Self { timelines: timelines.collect(), ..self }
    }
}

impl Timeline {
    fn recalling(self, known: Option<&Self>) -> Self {
        let Some(known) = known.filter(|known| known.forks == self.forks) else { return self };
        let fork = self.fork().and_then(|(_, fork)| known.through.get_key_value(&fork));
        let ends = self.wal.iter().filter_map(|wal| {
            let [first, last] = [wal.start(), wal.end()].map(|&number| Segment { timeline: 0, number });
            known.through.range(first.start()..=last.end()).next_back()
        });
        let through = iter::chain(fork, ends).map(|(&position, &through)| (position, through)).collect();
        Self { began: known.began, through, ..self }
    }
}
