use core::assert_matches;
use core::error::Error;
use core::num::NonZero;
use core::time::Duration;
use std::collections::BTreeMap;
use std::io::ErrorKind;

use jiff::Timestamp;
use rstest::rstest;
use secrecy::SecretString;
use serde_json::{Value, json};
use zirbana_accounts::{Provider, ProviderError, Refusal, aws_sdk, object_store::Bucket};
use zirbana_postgres::PostgresError;
use zirbana_postgres::pgbackrest::{
    AccessKey, Archive, ArchiveError, Archiving, AzureKey, AzureKeyKind, BackupKind, BaseBackup, Cluster, Fault, LocalLock, Policy, Problem, Reader, Repository, Segment, Service, Stanza, Target,
    Unrecoverable, UriStyle, Writer,
};
use zirbana_postgres::replication::{Lsn, Position};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
struct Stored {
    system: u64 = SYSTEM,
    wal: &'static [(u32, [u64; 2], i64)] = &[],
    forks: &'static [(u32, &'static str)] = &[],
    backups: &'static [(u32, [u64; 2])] = &[],
    tablespaces: &'static [&'static str] = &[],
}

impl Stored {
    fn files(self) -> impl Iterator<Item = String> {
        let segments = self.wal.iter().flat_map(|&(timeline, [first, last], _)| (first..=last).map(move |number| Segment { timeline, number }));
        let segments = segments.map(|segment| format!("{:.16}/{segment}-{:040x}.zst", segment.to_string(), segment.number));
        segments.chain(self.forks.iter().map(|(timeline, _)| format!("{timeline:08X}.history")))
    }

    fn ended(self, Segment { timeline, number }: Segment) -> Timestamp {
        let delay = self.wal.iter().find(|(own, [first, last], _)| *own == timeline && (*first..=*last).contains(&number)).map_or(0, |(.., delay)| *delay);
        Timestamp::constant(number.cast_signed() * 60 + delay, 0)
    }

    fn describe(self, id: usize) -> impl Iterator<Item = Value> {
        self.backups.iter().map(move |&(timeline, wal)| {
            let [start, stop] = wal.map(|number| Segment { timeline, number });
            let stopped = self.ended(stop).as_second() - 30;
            let tablespaces = self.tablespaces.iter().map(|name| json!({"name": name, "oid": 16_600, "destination": format!("/mnt/{name}")})).collect::<Vec<_>>();
            json!({
                "label": format!("{timeline}-{}F", start.number), "type": "full", "prior": null, "database": {"id": id, "repo-key": 1}, "archive": {"start": start, "stop": stop},
                "lsn": {"start": start.start(), "stop": Lsn(stop.start().0 + 0x158)}, "timestamp": {"start": stopped - 20, "stop": stopped},
                "info": {"size": 31_000_000, "delta": 31_000_000, "repository": {"delta": 4_000_000}}, "error": false,
                "database-ref": [{"name": "postgres", "oid": 5}, {"name": "shop", "oid": 16_400}, {"name": "ledger", "oid": 16_500}], "tablespace": tablespaces
            })
        })
    }
}

#[derive(Debug, PartialEq, Eq)]
struct Span<'archive> {
    along: [u32; 2],
    instants: [i64; 2],
    is_current: bool = false,
    backups: Vec<&'archive str>,
}

// --- [VALUES] --------------------------------------------------------------------------

pub(super) const AZURE: &str = "https://shop.blob.core.windows.net";

const DAY: i64 = 86_400;
const SYSTEM: u64 = 7_431_804_457_120_934_401;
const POLICY: Policy = Policy { objective: Duration::from_mins(5), every: Duration::from_hours(24), full: Duration::from_hours(7 * 24), keep: Duration::from_hours(14 * 24) };
const FORKED: Stored = Stored { wal: &[(1, [2, 8], 0), (2, [6, 9], 60)], forks: &[(2, "1\t0/6000148")], backups: &[(1, [3, 3]), (1, [7, 7])], .. };
const CONTINUED: Stored = Stored { wal: &[(1, [2, 5], 0), (2, [6, 9], -60)], backups: &[(1, [3, 3])], ..FORKED };

// --- [OPERATIONS] ----------------------------------------------------------------------

fn spans(archive: &Archive) -> Vec<Span<'_>> {
    let spans = archive.intervals().map(|interval| Span {
        along: [interval.timeline, interval.followed],
        instants: [interval.instants.start(), interval.instants.end()].map(|instant| instant.as_second()),
        is_current: interval.is_current,
        backups: interval.backups.iter().map(|backup| backup.label.as_str()).collect(),
    });
    spans.collect()
}

// --- [FIXTURES] ------------------------------------------------------------------------

// --- [REPOSITORIES]

pub(super) fn s3(endpoint: &str, key: Option<AccessKey>) -> Result<Archiving, Box<dyn Error>> {
    stored_at(endpoint, "archives", Service::S3 { region: "eu-central-1".to_owned(), uri_style: UriStyle::Path, key })
}

pub(super) fn google(bucket: &str, service_account: Option<SecretString>) -> Result<Archiving, Box<dyn Error>> {
    stored_at("https://storage.googleapis.com", bucket, Service::Google { service_account })
}

pub(super) fn azure(endpoint: &str, account: &str, key: Option<AzureKey>) -> Result<Archiving, Box<dyn Error>> { stored_at(endpoint, "archives", Service::Azure { account: account.to_owned(), key }) }

fn stored_at(endpoint: &str, bucket: &str, service: Service) -> Result<Archiving, Box<dyn Error>> {
    let repository = Repository { endpoint: endpoint.parse()?, bucket: bucket.to_owned(), service, path: "production".to_owned(), authority: None, passphrase: None };
    Ok(Archiving { stanza: "shop.main".to_owned().try_into()?, repository, policy: POLICY, .. })
}

// --- [PGBACKREST]

fn answer(clusters: &[Stored], words: &[&str]) -> Option<Vec<u8>> {
    const TRANSACTION: u64 = 0x200;
    let within = |path: &str| {
        let path = path.strip_prefix("archive/main/19-")?;
        let (id, inner) = path.split_once('/').unwrap_or((path, ""));
        Some((*clusters.get(id.parse::<usize>().ok()?.checked_sub(1)?)?, inner.to_owned()))
    };
    let listed = |paths: &mut dyn Iterator<Item = String>| Value::from_iter(paths.chain([".".to_owned()]).map(|path| (path, json!({"type": "path"})))).to_string().into_bytes();
    match words {
        ["pgbackrest", "info", ..] => {
            let (status, numbered) = (json!({"code": 0, "message": "ok"}), || clusters.iter().zip(1..));
            let databases = numbered().map(|(cluster, id)| json!({"id": id, "repo-key": 1, "system-id": cluster.system, "version": "19"})).collect::<Vec<_>>();
            let backups = numbered().flat_map(|(cluster, id)| cluster.describe(id)).collect::<Vec<_>>();
            Some(json!([{"name": "main", "status": status, "db": databases, "backup": backups, "repo": [{"key": 1, "cipher": "none", "status": status}]}]).to_string().into_bytes())
        }
        ["pgbackrest", "repo-ls", _, "--output=json", "--recurse", folder] => Some(listed(&mut within(folder)?.0.files())),
        ["pgbackrest", "repo-ls", _, "--output=json", folder] => {
            let (cluster, directory) = within(folder)?;
            let inside = cluster.files().filter_map(|path| match directory.as_str() {
                "" => path.split('/').next().map(str::to_owned),
                directory => Some(path.strip_prefix(directory)?.strip_prefix('/')?.to_owned()),
            });
            Some(listed(&mut inside.into_iter()))
        }
        ["pgbackrest", "repo-get", _, path] => {
            let (cluster, history) = within(path)?;
            let (_, fork) = cluster.forks.iter().find(|(timeline, _)| history == format!("{timeline:08X}.history"))?;
            Some(format!("{fork}\tno recovery target specified\n").into_bytes())
        }
        ["bash", .., folder, segment, position] => {
            let (segment, position) = (segment.parse::<Segment>().ok()?, position.parse::<Lsn>().ok()?);
            let side = if segment.start().0 + TRANSACTION < position.0 { "before" } else { "after" };
            let ended = within(folder)?.0.ended(segment);
            Some(json!({side: ended}).to_string().into_bytes())
        }
        _ => None,
    }
}

fn reader<'case>(stanza: &'case Stanza, clusters: &'case [Stored]) -> Reader<'case, impl AsyncFn(&'static str, &[&str]) -> Result<Vec<u8>, PostgresError>> {
    let run = async move |_: &'static str, words: &[&str]| {
        answer(clusters, words).ok_or_else(|| PostgresError::Refused { subject: "pgbackrest".to_owned(), reason: format!("was not expected to run {words:?}") })
    };
    Reader { stanza, concurrency: const { NonZero::new(2).unwrap() }, run }
}

async fn read(clusters: &[Stored], known: &Archive, writer: impl Into<Option<Writer>>) -> Result<Archive, PostgresError> {
    reader(&Stanza::try_from("main".to_owned())?, clusters).archive(known, writer.into()).await
}

const fn writer(timeline: u32, through: i64) -> Writer { Writer { system: SYSTEM, timeline, archived: None, archived_through: Some(Timestamp::constant(through, 0)) } }

fn base_backup(label: &str, kind: BackupKind, day: i64) -> BaseBackup {
    let (started, first, position) = (Timestamp::constant(day * DAY, 0), Segment { timeline: 1, number: 2 }, Position { system: SYSTEM, timeline: 1, lsn: Lsn(0x200_0158) });
    BaseBackup { label: label.to_owned(), kind, position, first, last: first, started, completed: started, bytes: 1, stored_bytes: 1, image: None, settings: BTreeMap::new(), is_damaged: false }
}

// --- [TARGETS]

const fn instant(second: i64, timeline: Option<u32>) -> Target { Target::Instant { at: Timestamp::constant(second, 0), timeline } }
const fn position(system: u64, timeline: u32, lsn: u64) -> Target { Target::Position(Position { system, timeline, lsn: Lsn(lsn) }) }

// --- [TESTS] ---------------------------------------------------------------------------

// --- [REPOSITORIES]

#[test]
fn a_bucket_opened_with_a_session_token_takes_no_archive_as_the_token_ends() {
    let key = aws_sdk::AccessKey { id: "id", secret: "secret", session_token: Some("token") };
    let opened = Repository::in_bucket(&Bucket::s3(Provider::Aws, "https://store.example", "auto", key, "archives"), "production".to_owned());
    assert_matches!(opened, Err(ProviderError::Refused { refusal: Refusal::Unsupported(_), .. }));
}

#[rstest]
#[case::path_in_the_endpoint(s3("https://storage.example.com/s3", None))]
#[case::option_after_a_line_break(google("archives\nrepo1-storage-verify-tls=n", None))]
#[case::empty_key(azure(AZURE, "shop", Some(AzureKey { kind: AzureKeyKind::Shared, secret: "".into() })))]
fn a_value_pgbackrest_would_read_as_another_is_refused(#[case] archiving: Result<Archiving, Box<dyn Error>>) -> Result<(), Box<dyn Error>> {
    assert_matches!(archiving?.files("/data"), Err(PostgresError::Refused { subject, .. }) if subject == "archive repository");
    Ok(())
}

#[rstest]
fn a_stanza_that_no_shell_word_section_and_folder_can_share_is_refused(#[values("global", "main; id", "-main", "shop/main")] name: &str) {
    assert_matches!(Stanza::try_from(name.to_owned()), Err(PostgresError::Refused { .. }));
}

#[test]
fn one_program_at_a_time_changes_a_stanza() -> Result<(), Box<dyn Error>> {
    let folder = tempfile::tempdir()?;
    let acquire = |stanza: &str| Ok::<_, PostgresError>(LocalLock::acquire(folder.path(), stanza.to_owned().try_into()?));
    let (held, other) = (acquire("shop.main")??, acquire("other")??);
    assert_matches!(acquire("shop.main")?, Err(refused) if refused.kind() == ErrorKind::WouldBlock);
    assert_matches!(google("archives", None)?.admit(&other), Err(PostgresError::Refused { .. }), "a change under the lock of another stanza");
    held.release()?;
    Ok(acquire("shop.main")??.release()?)
}

#[test]
fn a_segment_is_closed_well_before_the_objective_ends() -> Result<(), Box<dyn Error>> {
    let archiving = google("archives", None)?;
    let timeout = |objective| BTreeMap::from(Archiving { policy: Policy { objective, ..POLICY }, ..archiving.clone() }.settings()).remove("archive_timeout");
    let timeouts = [Duration::from_mins(5), Duration::from_millis(900)].map(timeout);
    assert_eq!(timeouts.each_ref().map(Option::as_deref), [Some("150s"), Some("1s")], "zero would switch it off");
    Ok(())
}

// --- [CONTENTS]

#[rstest]
#[case::server_is_gone_and_the_wal_of_a_backup_expired(
    &[Stored { wal: &[(1, [5, 9], 0)], backups: &[(1, [3, 3]), (1, [6, 7])], .. }],
    None::<Writer>,
    vec![Span { along: [1, 1], instants: [391, 540], backups: vec!["1-6F"], .. }]
)]
#[case::gap_and_a_backup_after_it(
    &[Stored { wal: &[(1, [2, 5], 0), (1, [7, 12], 0)], backups: &[(1, [3, 3]), (1, [8, 9])], .. }],
    writer(1, 900),
    vec![Span { along: [1, 1], instants: [151, 300], backups: vec!["1-3F"], .. }, Span { along: [1, 1], instants: [511, 900], is_current: true, backups: vec!["1-8F"] }]
)]
#[case::promoted_standby(
    &[Stored { wal: &[(1, [2, 5], 0), (2, [6, 9], 0)], backups: &[(1, [3, 3]), (2, [7, 7])], ..FORKED }],
    writer(2, 600),
    vec![Span { along: [1, 2], instants: [151, 300], backups: vec!["1-3F"], .. }, Span { along: [2, 2], instants: [360, 600], is_current: true, backups: vec!["1-3F", "2-7F"] }]
)]
#[case::former_writer_went_on_after_the_fork(
    &[FORKED],
    writer(2, 700),
    vec![Span { along: [1, 1], instants: [151, 480], backups: vec!["1-3F", "1-7F"], .. }, Span { along: [2, 2], instants: [420, 700], is_current: true, backups: vec!["1-3F"] }]
)]
#[case::only_backup_was_taken_from_a_writer_already_replaced(
    &[Stored { wal: &[(1, [2, 7], 0), (2, [6, 9], 0)], backups: &[(1, [7, 7])], ..FORKED }],
    writer(2, 600),
    vec![Span { along: [1, 1], instants: [391, 391], backups: vec!["1-7F"], .. }]
)]
#[case::segments_missing_before_the_fork(
    &[Stored { wal: &[(1, [2, 4], 0), (2, [6, 9], 0)], backups: &[(1, [3, 3]), (2, [8, 8])], ..FORKED }],
    writer(2, 600),
    vec![Span { along: [1, 1], instants: [151, 240], backups: vec!["1-3F"], .. }, Span { along: [2, 2], instants: [451, 600], is_current: true, backups: vec!["2-8F"] }]
)]
#[case::recovered_from_a_timeline_that_was_given_up(
    &[Stored { wal: &[(1, [2, 8], 0), (2, [9, 10], 0), (3, [5, 14], 360)], forks: &[(2, "1\t0/9000028"), (3, "1\t0/5000148")], ..FORKED }],
    writer(3, 1_300),
    vec![
        Span { along: [1, 2], instants: [151, 480], backups: vec!["1-3F", "1-7F"], .. },
        Span { along: [2, 2], instants: [540, 600], backups: vec!["1-3F", "1-7F"], .. },
        Span { along: [3, 3], instants: [660, 1_300], is_current: true, backups: vec!["1-3F"] },
    ]
)]
#[case::cluster_returned_after_another_had_its_place(
    &[
        Stored { wal: &[(1, [2, 5], 0)], backups: &[(1, [3, 3])], .. },
        Stored { system: 12, wal: &[(1, [1, 4], 600)], backups: &[(1, [2, 2])], .. },
        Stored { wal: &[(1, [6, 9], 600)], backups: &[(1, [8, 8])], .. },
    ],
    writer(1, 1_500),
    vec![
        Span { along: [1, 1], instants: [151, 300], backups: vec!["1-3F"], .. },
        Span { along: [1, 1], instants: [691, 840], backups: vec!["1-2F"], .. },
        Span { along: [1, 1], instants: [1_051, 1_500], is_current: true, backups: vec!["1-8F"] },
    ]
)]
#[tokio::test]
async fn intervals_end_at_gaps_and_with_the_last_change_of_a_timeline(
    #[case] clusters: &[Stored],
    #[case] writer: impl Into<Option<Writer>> + Copy,
    #[case] expected: Vec<Span<'static>>,
) -> Result<(), Box<dyn Error>> {
    let archive = read(clusters, &Archive::default(), writer).await?;
    assert_eq!(spans(&archive), expected, "timeline and the one to follow, seconds, whether it is written, base backups");
    assert_eq!(spans(&read(clusters, &archive, writer).await?), expected, "a review of what has not changed");
    Ok(())
}

#[tokio::test]
async fn a_review_finds_all_that_changed_since_the_last_one() -> Result<(), Box<dyn Error>> {
    let before = Stored { wal: &[(1, [100, 599], 0)], backups: &[(1, [120, 121])], .. };
    let after = [Stored { wal: &[(1, [110, 599], 0), (2, [600, 1_100], 0)], forks: &[(2, "1\t2/58000148")], ..before }];
    let known = read(&[before], &Archive::default(), writer(1, 36_100)).await?;
    let (whole, review) = (read(&after, &Archive::default(), writer(2, 66_100)).await?, read(&after, &known, writer(2, 66_100)).await?);
    let wal = |archive: &Archive| archive.clusters.iter().flat_map(|cluster| cluster.timelines.values()).map(|timeline| timeline.wal.clone()).collect::<Vec<_>>();
    let instants = |archive: &Archive| spans(archive).into_iter().map(|span| span.instants).collect::<Vec<_>>();
    assert_eq!(wal(&review), wal(&whole));
    assert_eq!([instants(&whole), instants(&review)], [35_940, 36_100].map(|end| vec![[7_231, end], [36_000, 66_100]]), "what the former writer had confirmed is known in a review alone");
    Ok(())
}

#[rstest]
#[case::store_refused_an_expiry(
    104,
    "P00  ERROR: [039]: repo1: HTTP request failed with 403 (Forbidden)\nP00  ERROR: [104]: expire command encountered 1 error(s), check the log file for details",
    Fault::StoreRefused
)]
#[case::store_was_away_for_a_push(103, "P00  ERROR: [103]: unable to find a valid repository:\n       repo1: [HostConnectError] unable to connect to 'store:9000'", Fault::StoreUnreachable)]
fn a_failure_is_named_by_its_cause_also_below_another_one(#[case] code: u32, #[case] output: &str, #[case] expected: Fault) -> Result<(), PostgresError> {
    assert_eq!(ArchiveError::new(&Stanza::try_from("main".to_owned())?, "expire", Some(code), output.to_owned()).fault, expected, "{output}");
    Ok(())
}

// --- [TARGETS]

#[rstest]
#[case::newest(Target::Newest, Ok(("1-3F", 2)))]
#[case::as_a_backup_became_consistent(instant(391, None), Ok(("1-7F", 1)))]
#[case::second_before_it(instant(390, None), Ok(("1-3F", 1)))]
#[case::after_the_fork(instant(500, None), Ok(("1-3F", 2)))]
#[case::on_the_former_timeline(instant(450, Some(1)), Ok(("1-7F", 1)))]
#[case::on_the_timeline_that_followed(instant(450, Some(2)), Ok(("1-3F", 2)))]
#[case::other_timeline_than_stated(instant(400, Some(2)), Err(vec![]))]
#[case::before_the_first_backup(instant(150, None), Err(vec![]))]
#[case::not_archived_yet(instant(701, None), Err(vec![]))]
#[case::position_in_the_last_segment(position(SYSTEM, 1, 0x880_0000), Ok(("1-7F", 1)))]
#[case::position_before_the_later_backup(position(SYSTEM, 1, 0x700_0157), Ok(("1-3F", 1)))]
#[case::position_past_the_last_segment(position(SYSTEM, 1, 0x900_0000), Err(vec![]))]
#[case::position_the_timeline_never_had(position(SYSTEM, 2, 0x600_0147), Err(vec![]))]
#[case::position_of_another_cluster(position(1, 1, 0x700_0000), Err(vec![]))]
#[case::on_both_timelines(instant(450, None), Err(vec![1, 2]))]
#[case::on_a_timeline_that_goes_on_in_another(instant(300, None), Ok(("1-3F", 2)), CONTINUED)]
#[tokio::test]
async fn a_target_leads_to_one_backup_and_timeline_or_says_between_which_to_choose(
    #[case] target: Target,
    #[case] expected: Result<(&str, u32), Vec<u32>>,
    #[case(default(FORKED))] stored: Stored,
) -> Result<(), Box<dyn Error>> {
    let resolved = target.resolve(&read(&[stored], &Archive::default(), writer(2, 700)).await?);
    let found = match &resolved {
        Ok(recovery) => Ok((recovery.backup().label.as_str(), recovery.timeline())),
        Err(Unrecoverable::Ambiguous { windows, .. }) => Err(windows.iter().map(|window| window.timeline).collect()),
        Err(Unrecoverable::Outside { .. }) => Err(Vec::new()),
        Err(Unrecoverable::Empty) => return Err("no base backup leads anywhere".into()),
    };
    assert_eq!(found, expected, "backup and timeline, or the timelines to choose from, for {target}: {resolved:?}");
    Ok(())
}

#[rstest]
#[case::beside_an_earlier_one(Stored { wal: &[(1, [2, 8], 0)], backups: &[(1, [3, 3])], .. }, Some("1-3F"))]
#[case::beside_later_ones_alone(Stored { wal: &[(1, [2, 8], 0)], backups: &[(1, [7, 7])], .. }, None)]
#[case::beside_one_that_leads_there_along_another_timeline(CONTINUED, None)]
#[tokio::test]
async fn a_recovery_whose_base_backup_expired_takes_another_one_on_the_same_line(#[case] stored: Stored, #[case] expected: Option<&str>) -> Result<(), Box<dyn Error>> {
    let planned = Stored { wal: &[(1, [2, 5], 0)], backups: &[(1, [3, 3]), (1, [4, 4])], .. };
    let recovery = instant(300, None).resolve(&read(&[planned], &Archive::default(), None).await?)?;
    let available = reader(&Stanza::try_from("main".to_owned())?, &[stored]).available(&recovery).await;
    assert_eq!(available.as_ref().ok().map(|recovery| (recovery.backup().label.as_str(), recovery.timeline())), expected.map(|label| (label, 1)), "{available:?}");
    assert_matches!(available, Ok(_) | Err(PostgresError::Refused { .. }));
    Ok(())
}

#[tokio::test]
async fn a_backup_with_a_tablespace_is_refused_as_its_folder_belongs_to_the_running_server() -> Result<(), Box<dyn Error>> {
    let (stanza, stored) = (Stanza::try_from("main".to_owned())?, Stored { backups: &[(1, [3, 3])], ..FORKED });
    let recovery = Target::Newest.resolve(&read(&[stored], &Archive::default(), writer(2, 700)).await?)?;
    assert_eq!(reader(&stanza, &[stored]).databases_beside(&recovery, &["shop"]).await?, [16_500], "databases whose files a recovery of one of them leaves out");
    let refused = reader(&stanza, &[Stored { tablespaces: &["fast"], ..stored }]).databases_beside(&recovery, &[]).await;
    assert_matches!(refused, Err(PostgresError::Refused { subject, .. }) if subject == "base backup 1-3F");
    Ok(())
}

// --- [POLICY]

#[rstest]
#[case::nothing_yet(&[], 0, Some(BackupKind::Full))]
#[case::timer_was_early(&[(BackupKind::Full, 0), (BackupKind::Incremental, 6)], 7 * DAY - 90, Some(BackupKind::Full))]
#[case::asked_again_within_the_day(&[(BackupKind::Full, 0), (BackupKind::Incremental, 6)], 6 * DAY + 72_000, None)]
#[case::clock_went_back(&[(BackupKind::Full, 9)], 8 * DAY, None)]
#[case::newest_full_counts(&[(BackupKind::Full, 0), (BackupKind::Full, 7), (BackupKind::Incremental, 8)], 9 * DAY, Some(BackupKind::Incremental))]
fn a_base_backup_follows_at_the_run_nearest_to_its_time(#[case] backups: &[(BackupKind, i64)], #[case] now: i64, #[case] expected: Option<BackupKind>) {
    let backups = backups.iter().map(|&(kind, day)| base_backup("", kind, day)).collect::<Vec<_>>();
    assert_eq!(POLICY.next_backup(&backups, Timestamp::constant(now, 0)), expected);
}

#[tokio::test]
async fn a_review_names_gaps_lost_histories_and_what_nobody_expired() -> Result<(), Box<dyn Error>> {
    let segment = |timeline, number| Segment { timeline, number };
    let elsewhere = Writer { archived: Some(segment(3, 12)), ..writer(3, 900) };
    let stored = Stored { wal: &[(1, [2, 3], 0), (1, [5, 6], 0), (2, [8, 9], 0), (3, [10, 11], 0)], forks: &[(2, "1\t0/8000148")], .. };
    let backups @ [oldest, following, _, newest] =
        &[("0F", BackupKind::Full, 0), ("0F_1I", BackupKind::Incremental, 1), ("7F", BackupKind::Full, 7), ("8F", BackupKind::Full, 14)].map(|(label, kind, day)| base_backup(label, kind, day));
    let Archive { clusters, writer } = read(&[stored], &Archive::default(), elsewhere).await?;
    let archive = Archive { clusters: clusters.into_iter().map(|cluster| Cluster { backups: backups.to_vec(), ..cluster }).collect(), writer };
    let always = [
        Problem::Overdue(newest),
        Problem::Elsewhere(segment(3, 12)),
        Problem::Gap { after: segment(1, 3), before: segment(1, 5) },
        Problem::Gap { after: segment(1, 6), before: segment(2, 8) },
        Problem::MissingHistory { timeline: 3 },
    ];
    let [expiry, day_later] = [21, 22].map(|day| Timestamp::constant(day * DAY, 0));
    let silent = Archive { writer: Some(Writer { archived_through: None, ..elsewhere }), ..archive.clone() };
    assert_eq!(silent.problems(&POLICY, expiry).collect::<Vec<_>>(), [&[Problem::SwitchedOff][..], &always].concat(), "of a server that archives nothing");
    let is_overdue = |elapsed| archive.problems(&POLICY, Timestamp::constant(14 * DAY + elapsed, 0)).any(|problem| problem == Problem::Overdue(newest));
    assert_eq!([DAY * 3 / 2, DAY * 3 / 2 + 1].map(is_overdue), [false, true], "a run may be late by half of its interval");
    assert_eq!(archive.expiring(&POLICY, expiry).collect::<Vec<_>>(), [oldest, following]);
    assert_eq!(archive.problems(&POLICY, expiry).collect::<Vec<_>>(), always, "within a day of the expiry");
    assert_eq!(archive.problems(&POLICY, day_later).collect::<Vec<_>>(), [&always[..], &[Problem::Unexpired(oldest), Problem::Unexpired(following)]].concat());
    Ok(())
}
