use core::assert_matches;
use core::cell::RefCell;
use core::error::Error;
use core::num::NonZero;
use core::time::Duration;
use std::collections::BTreeMap;
use std::io::ErrorKind;

use itertools::Itertools;
use jiff::Timestamp;
use rstest::rstest;
use secrecy::ExposeSecret;
use serde_json::{Value, json};
use zirbana_postgres::PostgresError;
use zirbana_postgres::pgbackrest::{
    Archive, ArchiveError, Archiving, AzureLogin, BackupKind, BaseBackup, Cluster, Fault, GoogleLogin, LocalLock, Policy, Problem, Reader, Repository, S3Login, Segment, ServerWal, Stanza, StanzaLock,
    Store, Target, Unrecoverable, UriStyle, Writer,
};
use zirbana_postgres::replication::Lsn;

// --- [VALUES] --------------------------------------------------------------------------

const DAY: Duration = Duration::from_hours(24);

const SYSTEM: u64 = 7_431_804_457_120_934_401;

const POLICY: Policy = Policy { objective: Duration::from_mins(5), every: DAY, full: Duration::from_hours(7 * 24), keep: Duration::from_hours(14 * 24) };

const TRANSACTION: u64 = 0x200;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, Default)]
struct Stored {
    segments: &'static [(u32, [u64; 2], i64)],
    histories: &'static [(u32, &'static str)],
    backups: &'static [(u32, [u64; 2])],
}

impl Stored {
    fn files(self) -> Vec<String> {
        let segments = self.segments.iter().flat_map(|&(timeline, [first, last], _)| (first..=last).map(move |number| Segment { timeline, number }));
        let segments = segments.map(|segment| format!("{:.16}/{segment}-{:040x}.zst", segment.to_string(), segment.number));
        segments.chain(self.histories.iter().map(|(timeline, _)| format!("{timeline:08X}.history"))).collect()
    }

    fn list(self, folder: &str) -> Vec<u8> {
        let inner = folder.strip_prefix("archive/main/19-1").and_then(|inner| inner.strip_prefix('/'));
        let names = self.files().into_iter().filter_map(|path| match (inner, path.split_once('/')) {
            (None, Some((directory, _))) => Some(directory.to_owned()),
            (None, None) => Some(path),
            (Some(wanted), Some((directory, name))) => (directory == wanted).then(|| name.to_owned()),
            (Some(_), None) => None,
        });
        lines(names.sorted().dedup())
    }

    fn times(self, segment: &str, position: &str) -> Result<Vec<u8>, Box<dyn Error>> {
        let (segment, position) = (segment.parse::<Segment>()?, position.parse::<Lsn>()?);
        let delay = self.segments.iter().find(|&&(timeline, [first, last], _)| timeline == segment.timeline && (first..=last).contains(&segment.number)).map(|(.., delay)| delay);
        let ended = Timestamp::from_second(minutes(segment.number) + delay.ok_or_else(|| format!("{segment} is not stored"))?)?;
        let side = if segment.start().0 + TRANSACTION < position.0 { "before" } else { "after" };
        Ok(json!({side: ended}).to_string().into_bytes())
    }

    fn answer(self, words: &[&str]) -> Result<Vec<u8>, PostgresError> {
        let refused = |reason: String| PostgresError::Refused { subject: "store".to_owned(), reason };
        match words {
            ["pgbackrest", "info", ..] => Ok(self.description().to_string().into_bytes()),
            ["pgbackrest", "repo-ls", _, "--recurse", "archive/main/19-1"] => Ok(lines(self.files())),
            ["pgbackrest", "repo-ls", _, folder] => Ok(self.list(folder)),
            ["pgbackrest", "repo-get", _, path] =>
                Ok(self.histories.iter().filter(|(timeline, _)| path.ends_with(&format!("/{timeline:08X}.history"))).flat_map(|(_, history)| history.bytes()).collect()),
            ["bash", .., "archive/main/19-1", segment, position] => self.times(segment, position).map_err(|failure| refused(failure.to_string())),
            _ => Err(refused(format!("was not expected to run {words:?}"))),
        }
    }

    fn description(self) -> Value {
        let backups = self.backups.iter().map(|&(timeline, wal)| {
            let [start, stop] = wal.map(|number| Segment { timeline, number });
            backup(&format!("{timeline}-{}F", start.number), 1, [start, stop], minutes(stop.number) - 30)
        });
        described(&[json!({"id": 1, "repo-key": 1, "system-id": SYSTEM, "version": "19"})], &backups.collect::<Vec<_>>())
    }

    async fn read(self, known: &Archive, writer: Option<Writer>) -> Result<Archive, PostgresError> {
        let stanza = Stanza::try_from("main".to_owned())?;
        Reader { stanza: &stanza, concurrency: const { NonZero::new(2).unwrap() }, run: async |_: &'static str, words: &[&str]| self.answer(words) }.archive(known, writer).await
    }
}

// --- [FIXTURES] ------------------------------------------------------------------------

const fn minutes(count: u64) -> i64 { count.cast_signed() * 60 }

fn lines(names: impl IntoIterator<Item = String>) -> Vec<u8> { names.into_iter().flat_map(|name| name.into_bytes().into_iter().chain(*b"\n")).collect() }

fn described(databases: &[Value], backups: &[Value]) -> Value {
    let status = json!({"code": 0, "message": "ok"});
    json!([{"name": "main", "status": status, "db": databases, "archive": [], "backup": backups, "repo": [{"key": 1, "cipher": "none", "status": status}]}])
}

fn backup(label: &str, cluster: u32, [start, stop]: [Segment; 2], stopped: i64) -> Value {
    json!({
        "label": label, "type": "full", "prior": null, "reference": null, "database": {"id": cluster, "repo-key": 1}, "backrest": {"format": 5, "version": "2.60.2"},
        "archive": {"start": start, "stop": stop}, "lsn": {"start": start.start(), "stop": Lsn(stop.start().0 + 0x158)}, "timestamp": {"start": stopped - 20, "stop": stopped},
        "info": {"size": 31_000_000, "delta": 31_000_000, "repository": {"delta": 4_000_000, "size-map": 1, "delta-map": 1}},
        "error": false, "annotation": {"image": "registry/postgres@sha256:19", "settings": r#"{"max_connections": "200", "shared_preload_libraries": "auto_explain, \"/opt/our libs/audit\""}"#}
    })
}

fn writer(timeline: u32, through: i64) -> Result<Option<Writer>, jiff::Error> {
    Ok(Some(Writer { system: SYSTEM, timeline, archived: None, archived_through: Some(Timestamp::from_second(through)?) }))
}

fn base_backup(label: &str, kind: BackupKind, day: i64) -> Result<BaseBackup, Box<dyn Error>> {
    let (started, first) = (Timestamp::from_second(day * 86_400)?, Segment { timeline: 1, number: 2 });
    let position = format!("{SYSTEM}-1-0/2000158").parse()?;
    let (image, settings) = (None, BTreeMap::new());
    Ok(BaseBackup { label: label.to_owned(), kind, position, first, last: first, started, completed: started, bytes: 1, stored_bytes: 1, image, settings, is_damaged: false })
}

async fn forked() -> Result<Archive, Box<dyn Error>> {
    let histories = &[(2, "1\t0/6000148\tno recovery target specified\n")];
    Ok(Stored { segments: &[(1, [2, 8], 0), (2, [6, 9], 60)], histories, backups: &[(1, [3, 3]), (1, [7, 7])] }.read(&Archive::default(), writer(2, 700)?).await?)
}

fn instant(second: i64, timeline: Option<u32>) -> Result<Target, jiff::Error> { Ok(Target::Instant { at: Timestamp::from_second(second)?, timeline }) }

fn position(system: u64, position: &str) -> Result<Target, Box<dyn Error>> { Ok(Target::Position(format!("{system}-{position}").parse()?)) }

fn archiving(store: Store) -> Result<Archiving, PostgresError> {
    let repository = Repository { store, path: String::new(), authority: None, passphrase: None };
    Ok(Archiving { stanza: "shop.main".to_owned().try_into()?, repository, policy: POLICY, .. })
}

fn s3(endpoint: &str) -> Result<Store, Box<dyn Error>> {
    let login = S3Login::AccessKey { id: "AKIA".into(), secret: "s3cr=t".into(), token: None };
    Ok(Store::S3 { endpoint: endpoint.parse()?, region: "eu-central-1".to_owned(), bucket: "archives".to_owned(), uri_style: UriStyle::Path, login })
}

fn google(bucket: &str) -> Result<Store, Box<dyn Error>> { Ok(Store::Google { endpoint: "https://storage.googleapis.com".parse()?, bucket: bucket.to_owned(), login: GoogleLogin::Instance }) }

fn azure(address: &str, key: &str) -> Result<Store, Box<dyn Error>> {
    let login = AzureLogin::SharedKey(key.into());
    Ok(Store::Azure { endpoint: address.parse()?, account: "shop".to_owned(), container: "archives".to_owned(), login })
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [CONFIGURATION]

#[rstest]
#[case::path_in_the_endpoint(s3("https://storage.example.com/s3")?)]
#[case::login_in_the_endpoint(s3("https://key@storage.example.com")?)]
#[case::other_scheme(s3("ftp://storage.example.com")?)]
#[case::option_after_a_line_break(google("archives\nrepo1-storage-verify-tls=n")?)]
#[case::empty_key(azure("https://shop.blob.core.windows.net", "")?)]
fn a_value_pgbackrest_would_read_as_another_is_refused(#[case] store: Store) -> Result<(), Box<dyn Error>> {
    let written = archiving(store)?.files("/data");
    assert_matches!(written, Err(PostgresError::Refused { subject, .. }) if subject == "archive repository");
    Ok(())
}

#[rstest]
#[case::cloud("https://shop.blob.core.windows.net")]
#[case::server_with_accounts_in_its_paths("http://azurite:10000")]
fn pgbackrest_calls_the_address_of_the_account(#[case] address: &str) -> Result<(), Box<dyn Error>> {
    let [(_, configuration), ..] = archiving(azure(address, "a2V5")?)?.files("/data")?;
    let options = configuration.expose_secret().lines().filter_map(|line| line.split_once('=')).collect::<BTreeMap<_, _>>();
    let [style, endpoint, account] = ["repo1-azure-uri-style", "repo1-azure-endpoint", "repo1-azure-account"].map(|name| options.get(name).copied());
    let called = match (style, endpoint, account) {
        (Some("host"), Some(endpoint), Some(account)) => endpoint.replacen("//", &format!("//{account}."), 1),
        (Some("path"), Some(endpoint), Some(_)) => endpoint.to_owned(),
        _ => return Err(format!("no account to reach in {style:?}, {endpoint:?} and {account:?}").into()),
    };
    assert_eq!(called, address, "pgBackRest puts the account in front of the endpoint in the style `host`");
    Ok(())
}

#[rstest]
#[case::section_of_all_stanzas("global")]
#[case::command_after_the_name("main; id")]
#[case::option("-main")]
#[case::path("shop/main")]
#[case::empty("")]
fn a_stanza_that_no_shell_word_section_and_folder_can_share_is_refused(#[case] name: &str) {
    assert_matches!(Stanza::try_from(name.to_owned()), Err(PostgresError::Refused { .. }));
}

#[test]
fn one_program_at_a_time_changes_a_stanza() -> Result<(), Box<dyn Error>> {
    let folder = tempfile::tempdir()?;
    let acquire = |stanza: &str| Ok::<_, Box<dyn Error>>(LocalLock::acquire(folder.path(), stanza.to_owned().try_into()?));
    let held = acquire("main")??;
    assert_eq!(acquire("main")?.map(drop).map_err(|refused| refused.kind()), Err(ErrorKind::WouldBlock));
    let other = acquire("other")??;
    let archiving = archiving(google("archives")?)?;
    assert_matches!(Archiving { stanza: held.stanza().clone(), ..archiving }.admit(&other), Err(PostgresError::Refused { .. }));
    held.release()?;
    acquire("main")??.release()?;
    Ok(())
}

// --- [SETTINGS]

#[rstest]
#[case::half_of_the_objective(Duration::from_mins(5), "150s")]
#[case::zero_would_switch_it_off(Duration::from_millis(900), "1s")]
fn a_segment_is_closed_well_before_the_objective_ends(#[case] objective: Duration, #[case] expected: &str) -> Result<(), Box<dyn Error>> {
    let archiving = Archiving { policy: Policy { objective, ..POLICY }, ..archiving(google("archives")?)? };
    assert_eq!(archiving.settings().iter().find(|(name, _)| *name == "archive_timeout").map(|(_, timeout)| timeout.as_str()), Some(expected));
    Ok(())
}

// --- [CONTENTS]

#[rstest]
#[case::one_timeline(
    Stored { segments: &[(1, [2, 9], 0)], backups: &[(1, [3, 3]), (1, [6, 7])], ..Stored::default() },
    writer(1, 600)?,
    &[(1, 1, [151, 600], true, "1-3F 1-6F")]
)]
#[case::server_that_is_gone(Stored { segments: &[(1, [2, 9], 0)], backups: &[(1, [3, 3])], ..Stored::default() }, None, &[(1, 1, [151, 540], false, "1-3F")])]
#[case::server_that_archives_elsewhere(
    Stored { segments: &[(1, [2, 8], 0)], backups: &[(1, [3, 3])], ..Stored::default() },
    writer(1, 600)?.map(|writer| Writer { archived: Some(Segment { timeline: 1, number: 9 }), ..writer }),
    &[(1, 1, [151, 480], false, "1-3F")]
)]
#[case::backup_whose_wal_expired(Stored { segments: &[(1, [5, 9], 0)], backups: &[(1, [3, 3]), (1, [6, 7])], ..Stored::default() }, None, &[(1, 1, [391, 540], false, "1-6F")])]
#[case::no_backup(Stored { segments: &[(1, [1, 9], 0)], ..Stored::default() }, writer(1, 600)?, &[])]
#[case::gap_and_a_backup_after_it(
    Stored { segments: &[(1, [2, 5], 0), (1, [7, 12], 0)], backups: &[(1, [3, 3]), (1, [8, 9])], ..Stored::default() },
    writer(1, 900)?,
    &[(1, 1, [151, 300], false, "1-3F"), (1, 1, [511, 900], true, "1-8F")]
)]
#[case::promoted_standby(
    Stored { segments: &[(1, [2, 5], 0), (2, [6, 9], 0)], histories: &[(2, "1\t0/6000148\tno recovery target specified\n")], backups: &[(1, [3, 3]), (2, [7, 7])] },
    writer(2, 600)?,
    &[(1, 2, [151, 300], false, "1-3F"), (2, 2, [360, 600], true, "1-3F 2-7F")]
)]
#[case::former_writer_went_on_after_the_fork(
    Stored { segments: &[(1, [2, 8], 0), (2, [6, 9], 60)], histories: &[(2, "1\t0/6000148\tno recovery target specified\n")], backups: &[(1, [3, 3]), (1, [7, 7])] },
    writer(2, 700)?,
    &[(1, 1, [151, 480], false, "1-3F 1-7F"), (2, 2, [420, 700], true, "1-3F")]
)]
#[case::only_backup_was_taken_from_a_writer_already_replaced(
    Stored { segments: &[(1, [2, 7], 0), (2, [6, 9], 0)], histories: &[(2, "1\t0/6000148\tno recovery target specified\n")], backups: &[(1, [7, 7])] },
    writer(2, 600)?,
    &[(1, 1, [391, 391], false, "1-7F")]
)]
#[case::segments_missing_before_the_fork(
    Stored { segments: &[(1, [2, 4], 0), (2, [6, 9], 0)], histories: &[(2, "1\t0/6000148\tno recovery target specified\n")], backups: &[(1, [3, 3]), (2, [8, 8])] },
    writer(2, 600)?,
    &[(1, 1, [151, 240], false, "1-3F"), (2, 2, [451, 600], true, "2-8F")]
)]
#[case::history_missing(
    Stored { segments: &[(1, [2, 5], 0), (2, [6, 9], 0)], backups: &[(1, [3, 3]), (2, [8, 8])], ..Stored::default() },
    writer(2, 600)?,
    &[(1, 1, [151, 300], false, "1-3F"), (2, 2, [451, 600], true, "2-8F")]
)]
#[case::recovered_from_a_timeline_that_was_given_up(
    Stored {
        segments: &[(1, [2, 8], 0), (2, [9, 10], 0), (3, [5, 14], 360)],
        histories: &[(2, "1\t0/9000028\tno recovery target specified\n"), (3, "1\t0/5000148\tbefore 2026-12-29 17:00:00+00\n")],
        backups: &[(1, [3, 3]), (1, [7, 7])],
    },
    writer(3, 1_300)?,
    &[(1, 2, [151, 480], false, "1-3F 1-7F"), (2, 2, [540, 600], false, "1-3F 1-7F"), (3, 3, [660, 1_300], true, "1-3F")]
)]
#[tokio::test]
async fn intervals_end_at_gaps_and_with_the_last_change_of_a_timeline(
    #[case] stored: Stored,
    #[case] writer: Option<Writer>,
    #[case] expected: &[(u32, u32, [i64; 2], bool, &str)],
) -> Result<(), Box<dyn Error>> {
    let archive = stored.read(&Archive::default(), writer).await?;
    let intervals = archive.intervals().map(|interval| {
        let instants = [interval.instants.start(), interval.instants.end()].map(|instant| instant.as_second());
        (interval.timeline, interval.followed, instants, interval.is_current, interval.backups.iter().map(|backup| backup.label.as_str()).join(" "))
    });
    let expected = expected.iter().map(|&(timeline, followed, instants, is_current, backups)| (timeline, followed, instants, is_current, backups.to_owned()));
    assert_eq!(intervals.collect::<Vec<_>>(), expected.collect::<Vec<_>>(), "timeline, the one to follow, seconds, whether it is written, base backups");
    Ok(())
}

#[tokio::test]
async fn replay_has_to_reach_the_fork_or_the_last_segment() -> Result<(), Box<dyn Error>> {
    let histories = &[(2, "1\t0/6000148\tno recovery target specified\n")];
    let archive = Stored { segments: &[(1, [2, 5], 0), (2, [6, 9], 0)], histories, backups: &[(1, [3, 3])] }.read(&Archive::default(), writer(2, 600)?).await?;
    let positions = archive.intervals().map(|interval| [interval.positions.start(), interval.positions.end()].map(ToString::to_string)).collect::<Vec<_>>();
    assert_eq!(positions, [["0/03000158", "0/06000148"], ["0/06000148", "0/09000000"]]);
    let first = archive.clusters.iter().flat_map(|cluster| &cluster.backups).next().ok_or("the archive lists no base backup")?;
    let settings = [("max_connections", "200"), ("shared_preload_libraries", "auto_explain, \"/opt/our libs/audit\"")].map(|(name, value)| (name.to_owned(), value.to_owned()));
    let expected = (Some("registry/postgres@sha256:19"), BTreeMap::from(settings), 31_000_000, 4_000_000, 151);
    assert_eq!((first.image.as_deref(), first.settings.clone(), first.bytes, first.stored_bytes, first.completed.as_second()), expected, "{first:?}");
    Ok(())
}

#[tokio::test]
async fn a_cluster_keeps_its_own_intervals_when_another_takes_its_place_and_when_it_returns() -> Result<(), Box<dyn Error>> {
    let segment = |number| Segment { timeline: 1, number };
    let databases = [(1, 11), (2, 12), (3, 11)].map(|(id, system)| json!({"id": id, "repo-key": 1, "system-id": system, "version": "19"}));
    let info = described(&databases, &[backup("a", 1, [segment(3); 2], 150), backup("b", 2, [segment(2); 2], 750), backup("c", 3, [segment(8); 2], 950)]);
    let stored = BTreeMap::from([("archive/main/19-1", (2..=5, 0)), ("archive/main/19-2", (1..=4, 600)), ("archive/main/19-3", (6..=9, 600))]);
    let stanza = Stanza::try_from("main".to_owned())?;
    let run = async |_: &'static str, words: &[&str]| {
        Ok(match words {
            ["pgbackrest", "info", ..] => info.to_string().into_bytes(),
            [.., "--recurse", folder] if let Some((numbers, _)) = stored.get(folder) => lines(numbers.clone().map(|number| format!("0000000100000000/{}-{number:040x}.zst", segment(number)))),
            [.., folder, last, _] if let Some(&(_, delay)) = stored.get(folder) => {
                let ended = last.parse::<Segment>().ok().and_then(|last| Timestamp::from_second(delay + minutes(last.number)).ok());
                json!({"before": ended}).to_string().into_bytes()
            }
            _ => return Err(PostgresError::Refused { subject: "store".to_owned(), reason: format!("was not expected to run {words:?}") }),
        })
    };
    let writer = Writer { system: 11, timeline: 1, archived: Some(segment(9)), archived_through: Some(Timestamp::from_second(1_500)?) };
    let archive = Reader { stanza: &stanza, concurrency: const { NonZero::new(2).unwrap() }, run }.archive(&Archive::default(), Some(writer)).await?;
    let intervals =
        archive.intervals().map(|interval| (interval.system, [interval.instants.start(), interval.instants.end()].map(|instant| instant.as_second()), interval.is_current)).collect::<Vec<_>>();
    assert_eq!(intervals, [(11, [151, 300], false), (12, [751, 840], false), (11, [951, 1_500], true)], "cluster, seconds and whether it is written");
    Ok(())
}

#[tokio::test]
async fn a_review_lists_what_can_have_changed_since_the_last_one() -> Result<(), Box<dyn Error>> {
    let histories = &[(2, "1\t2/58000148\tno recovery target specified\n")];
    let before = Stored { segments: &[(1, [100, 599], 0)], histories: &[], backups: &[(1, [120, 121])] };
    let after = Stored { segments: &[(1, [110, 599], 0), (2, [600, 1_100], 0)], histories, backups: &[(1, [120, 121])] };
    let known = before.read(&Archive::default(), writer(1, 36_100)?).await?;
    let (stanza, runs) = (Stanza::try_from("main".to_owned())?, RefCell::new(Vec::new()));
    let run = async |command: &'static str, words: &[&str]| {
        runs.borrow_mut().extend((command == "repo-ls").then(|| words.last().map(|&folder| folder.to_owned())).flatten());
        after.answer(words)
    };
    let review = Reader { stanza: &stanza, concurrency: const { NonZero::new(1).unwrap() }, run }.archive(&known, writer(2, 66_100)?).await?;
    let listed = ["", "/0000000100000000", "/0000000100000002", "/0000000200000002", "/0000000200000003", "/0000000200000004"].map(|directory| format!("archive/main/19-1{directory}"));
    assert_eq!(runs.into_inner(), listed, "the whole directory between the oldest and the newest of timeline 1 is known");
    let instants = |archive: &Archive| archive.intervals().map(|interval| [interval.instants.start(), interval.instants.end()].map(|instant| instant.as_second())).collect::<Vec<_>>();
    let whole = after.read(&Archive::default(), writer(2, 66_100)?).await?;
    let wal = |archive: &Archive| archive.clusters.iter().flat_map(|cluster| cluster.timelines.values()).map(|timeline| timeline.wal.clone()).collect::<Vec<_>>();
    assert_eq!(wal(&review), wal(&whole));
    assert_eq!(
        (instants(&whole), instants(&review)),
        (vec![[7_231, 35_940], [36_000, 66_100]], vec![[7_231, 36_100], [36_000, 66_100]]),
        "what the former writer had confirmed is known in a review alone"
    );
    Ok(())
}

#[tokio::test]
async fn an_empty_store_holds_nothing_and_one_that_refuses_is_an_error() -> Result<(), Box<dyn Error>> {
    let answer = async |code: u32, message: &str| {
        let repository = json!({"key": 1, "cipher": "none", "status": {"code": code, "message": message}});
        let info = json!([{"name": "main", "status": {"code": code, "message": "other"}, "db": [], "archive": [], "backup": [], "repo": [repository]}]);
        let stanza = Stanza::try_from("main".to_owned())?;
        let run = async |_: &'static str, _: &[&str]| Ok(info.to_string().into_bytes());
        Reader { stanza: &stanza, concurrency: const { NonZero::new(1).unwrap() }, run }.archive(&Archive::default(), None).await
    };
    assert_eq!(answer(1, "missing stanza path").await?, Archive::default());
    for (message, expected) in
        [("[ProtocolError] HTTP request failed with 403 (Forbidden)", Fault::StoreRefused), ("[HostConnectError] unable to connect", Fault::StoreUnreachable), ("[KernelError] ?", Fault::Other)]
    {
        assert_matches!(answer(99, message).await, Err(PostgresError::Archive(ArchiveError { fault, .. })) if fault == expected, "{message}");
    }
    Ok(())
}

#[rstest]
#[case::own_code(Some(45), "P00  ERROR: [045]: WAL segment 000000010000000000000003 already exists in the repo1 archive with a different checksum", Fault::WalDiverged)]
#[case::store_refused_an_expiry(
    Some(104),
    "P00  ERROR: [039]: repo1: HTTP request failed with 403 (Forbidden)\nP00  ERROR: [104]: expire command encountered 1 error(s), check the log file for details",
    Fault::StoreRefused
)]
#[case::store_was_away_for_a_push(Some(103), "P00  ERROR: [103]: unable to find a valid repository:\n       repo1: [HostConnectError] unable to connect to 'store:9000'", Fault::StoreUnreachable)]
#[case::code_without_a_case(Some(25), "P00  ERROR: [025]: assertion failed", Fault::Other)]
#[case::signal_with_the_number_of_a_code(None, "`expire` ended by signal 26", Fault::Other)]
fn a_failure_is_named_by_its_cause_also_below_another_one(#[case] code: Option<u32>, #[case] output: &str, #[case] expected: Fault) -> Result<(), PostgresError> {
    let stanza = Stanza::try_from("main".to_owned())?;
    assert_eq!(ArchiveError::new(&stanza, "expire", code, output.to_owned()).fault, expected, "{output}");
    Ok(())
}

// --- [COMPLETION]

#[rstest]
#[case::archiver_that_never_came_so_far(
    Stored { segments: &[(1, [2, 5], 0)], ..Stored::default() },
    ("000000010000000000000009", None),
    &["000000010000000000000004", "000000010000000000000008", "000000010000000000000006", "000000010000000000000009", "00000001000000000000000A"],
    &["000000010000000000000006", "000000010000000000000008"]
)]
#[case::standby_that_took_over(
    Stored { segments: &[(1, [2, 4], 0)], ..Stored::default() },
    ("000000020000000000000008", Some("1\t0/6000148\tno recovery target specified\n")),
    &[
        "000000010000000000000004", "000000010000000000000005", "000000010000000000000006", "000000010000000000000006.partial",
        "000000020000000000000006", "000000020000000000000007", "000000020000000000000008", "00000002.history",
    ],
    &["00000002.history", "000000010000000000000005", "000000020000000000000006", "000000020000000000000007"]
)]
#[case::expired_in_the_store(Stored { segments: &[(1, [5, 6], 0)], ..Stored::default() }, ("000000010000000000000007", None), &["000000010000000000000003", "000000010000000000000004"], &[])]
#[case::timeline_of_another_server(
    Stored { segments: &[(1, [2, 5], 0)], ..Stored::default() },
    ("000000030000000000000006", Some("1\t0/6000148\tno recovery target specified\n")),
    &["00000002.history", "000000020000000000000006", "00000003.history"],
    &["00000003.history"]
)]
#[case::empty_store(Stored::default(), ("000000010000000000000002", None), &["000000010000000000000001", "000000010000000000000002"], &["000000010000000000000001"])]
#[tokio::test]
async fn a_server_adds_the_whole_segments_of_its_own_line_that_the_store_lacks(
    #[case] stored: Stored,
    #[case] (current, history): (&str, Option<&str>),
    #[case] files: &[&str],
    #[case] expected: &[&str],
) -> Result<(), Box<dyn Error>> {
    let server = ServerWal { system: SYSTEM, current: current.parse()?, history: history.map(str::to_owned), files: files.iter().copied().map(str::to_owned).collect() };
    let stanza = Stanza::try_from("main".to_owned())?;
    let reader = Reader { stanza: &stanza, concurrency: const { NonZero::new(2).unwrap() }, run: async |_: &'static str, words: &[&str]| stored.answer(words) };
    assert_eq!(reader.missing_wal(&server).await?, expected);
    Ok(())
}

// --- [TARGETS]

#[rstest]
#[case::newest(Target::Newest, "1-3F along 2")]
#[case::as_a_backup_became_consistent(instant(391, None)?, "1-7F along 1")]
#[case::second_before_it(instant(390, None)?, "1-3F along 1")]
#[case::after_the_fork(instant(500, None)?, "1-3F along 2")]
#[case::on_both_timelines(instant(450, None)?, "more than one of 1, 2")]
#[case::on_the_former_timeline(instant(450, Some(1))?, "1-7F along 1")]
#[case::on_the_timeline_that_followed(instant(450, Some(2))?, "1-3F along 2")]
#[case::other_timeline_than_stated(instant(400, Some(2))?, "outside of 1, 2")]
#[case::before_the_first_backup(instant(150, None)?, "outside of 1, 2")]
#[case::not_archived_yet(instant(701, None)?, "outside of 1, 2")]
#[case::position_in_the_last_segment(position(SYSTEM, "1-0/8800000")?, "1-7F along 1")]
#[case::position_before_the_later_backup(position(SYSTEM, "1-0/7000157")?, "1-3F along 1")]
#[case::position_past_the_last_segment(position(SYSTEM, "1-0/9000000")?, "outside of 1, 2")]
#[case::position_the_timeline_never_had(position(SYSTEM, "2-0/6000147")?, "outside of 1, 2")]
#[case::position_of_another_cluster(position(1, "1-0/7000000")?, "outside of 1, 2")]
#[tokio::test]
async fn a_target_leads_to_one_backup_and_timeline_or_to_what_can_be_chosen(#[case] target: Target, #[case] expected: &str) -> Result<(), Box<dyn Error>> {
    let named = |windows: Vec<u32>| windows.iter().map(ToString::to_string).collect::<Vec<_>>().join(", ");
    let resolved = match target.resolve(&forked().await?) {
        Ok(recovery) => {
            let options = recovery.restore_options(&[]);
            let timeline = options.iter().find_map(|option| option.strip_prefix("--target-timeline=")).ok_or("no timeline is stated")?;
            format!("{} along {timeline}", recovery.backup().label)
        }
        Err(Unrecoverable::Ambiguous { windows, .. }) => format!("more than one of {}", named(windows.iter().map(|window| window.timeline).collect())),
        Err(Unrecoverable::Outside { windows, .. }) => format!("outside of {}", named(windows.iter().map(|window| window.timeline).collect())),
        Err(Unrecoverable::Empty) => "nothing".to_owned(),
    };
    assert_eq!(resolved, expected, "{target}");
    Ok(())
}

#[tokio::test]
async fn the_last_instant_of_a_timeline_that_was_continued_leads_along_one_line() -> Result<(), Box<dyn Error>> {
    let histories = &[(2, "1\t0/6000148\tno recovery target specified\n")];
    let stored = Stored { segments: &[(1, [2, 5], 0), (2, [6, 9], -60)], histories, backups: &[(1, [3, 3])] };
    let archive = stored.read(&Archive::default(), writer(2, 600)?).await?;
    let recovery = instant(300, None)?.resolve(&archive)?;
    assert_eq!(recovery.reaches().to_string(), "0/09000000", "both timelines hold the instant, and one replay reaches it");
    Ok(())
}

#[rstest]
#[case::instant(instant(500, None)?, &[("recovery_target_time", "1970-01-01 00:08:20.000000+00"), ("recovery_target_inclusive", "on")])]
#[case::position(position(SYSTEM, "1-0/7000000")?, &[("recovery_target_lsn", "0/07000000"), ("recovery_target_inclusive", "off")])]
#[case::newest(Target::Newest, &[])]
#[tokio::test]
async fn replay_includes_the_instant_and_ends_before_the_position(#[case] target: Target, #[case] expected: &[(&str, &str)]) -> Result<(), Box<dyn Error>> {
    let stop = target.resolve(&forked().await?)?.stop();
    assert_eq!(stop.iter().flatten().map(|(name, value)| (*name, value.as_str())).collect::<Vec<_>>(), expected);
    Ok(())
}

#[rstest]
#[case::whole_server(None, "null", Some(vec![]))]
#[case::database_of_the_backup(Some("shop"), "null", Some(vec![16_500]))]
#[case::database_created_after_the_backup(Some("late"), "null", Some(vec![16_400, 16_500]))]
#[case::tablespace(None, r#"[{"name": "fast", "oid": 16600, "destination": "/mnt/fast"}]"#, None)]
#[tokio::test]
async fn one_database_leaves_the_files_of_the_others_out(#[case] database: Option<&str>, #[case] tablespaces: &str, #[case] expected: Option<Vec<u32>>) -> Result<(), Box<dyn Error>> {
    let databases = r#"[{"name": "postgres", "oid": 5}, {"name": "shop", "oid": 16400}, {"name": "large", "oid": 16500}]"#;
    let description = format!(r#"[{{"name": "main", "backup": [{{"label": "1-3F", "database-ref": {databases}, "tablespace": {tablespaces}}}]}}]"#);
    let excluded = Target::Newest.resolve(&forked().await?)?.databases_beside(description.as_bytes(), database);
    assert_eq!(excluded.ok(), expected, "{database:?} beside {tablespaces}");
    Ok(())
}

// --- [POLICY]

#[rstest]
#[case::nothing_yet(&[], 0, Some(BackupKind::Full))]
#[case::day_before(&[(BackupKind::Full, 0), (BackupKind::Incremental, 5)], 6 * 86_400 + 90, Some(BackupKind::Incremental))]
#[case::timer_was_early(&[(BackupKind::Full, 0), (BackupKind::Incremental, 6)], 7 * 86_400 - 90, Some(BackupKind::Full))]
#[case::asked_again_within_the_day(&[(BackupKind::Full, 0), (BackupKind::Incremental, 6)], 6 * 86_400 + 72_000, None)]
#[case::missed_runs(&[(BackupKind::Full, 0)], 30 * 86_400, Some(BackupKind::Full))]
#[case::clock_went_back(&[(BackupKind::Full, 9)], 8 * 86_400, None)]
#[case::newest_full_counts(&[(BackupKind::Full, 0), (BackupKind::Full, 7), (BackupKind::Incremental, 8)], 9 * 86_400, Some(BackupKind::Incremental))]
fn a_base_backup_follows_at_the_run_nearest_to_its_time(#[case] backups: &[(BackupKind, i64)], #[case] now: i64, #[case] expected: Option<BackupKind>) -> Result<(), Box<dyn Error>> {
    let backups = backups.iter().map(|&(kind, day)| base_backup("", kind, day)).collect::<Result<Vec<_>, _>>()?;
    assert_eq!(POLICY.next_backup(&backups, Timestamp::from_second(now)?), expected);
    Ok(())
}

#[tokio::test]
async fn a_review_names_gaps_lost_histories_and_what_nobody_expired() -> Result<(), Box<dyn Error>> {
    let histories = &[(2, "1\t0/8000148\tno recovery target specified\n")];
    let stored = Stored { segments: &[(1, [2, 3], 0), (1, [5, 6], 0), (2, [8, 9], 0), (3, [10, 11], 0)], histories, backups: &[] };
    let elsewhere = Segment { timeline: 3, number: 12 };
    let mut archive = stored.read(&Archive::default(), writer(3, 900)?.map(|writer| Writer { archived: Some(elsewhere), ..writer })).await?;
    let backups = [("0F", BackupKind::Full, 0), ("0F_1I", BackupKind::Incremental, 1), ("7F", BackupKind::Full, 7), ("8F", BackupKind::Full, 14)];
    let backups = backups.into_iter().map(|(label, kind, day)| base_backup(label, kind, day)).collect::<Result<Vec<_>, _>>()?;
    archive.clusters.first_mut().ok_or("the archive lists no cluster")?.backups.clone_from(&backups);
    let [oldest, following, _, newest] = backups.as_slice() else { return Err(format!("four base backups, and not {backups:?}").into()) };
    let review = |day: i64| Ok::<_, jiff::Error>(archive.problems(&POLICY, Timestamp::from_second(day * 86_400)?).collect::<Vec<_>>());
    let segment = |timeline, number| Segment { timeline, number };
    let always = [
        Problem::Overdue(newest),
        Problem::Elsewhere(elsewhere),
        Problem::Gap { after: segment(1, 3), before: segment(1, 5) },
        Problem::Gap { after: segment(1, 6), before: segment(2, 8) },
        Problem::MissingHistory { timeline: 3 },
    ];
    let expiring = archive.expiring(&POLICY, Timestamp::from_second(21 * 86_400)?).map(|backup| backup.label.as_str()).collect::<Vec<_>>();
    assert_eq!((review(21)?, expiring), (always.to_vec(), vec!["0F", "0F_1I"]), "within a day of the expiry, and what it removes");
    assert_eq!(review(22)?, always.into_iter().chain([Problem::Unexpired(oldest), Problem::Unexpired(following)]).collect::<Vec<_>>(), "a day later");
    Ok(())
}

#[rstest]
#[case::nothing_to_recover_from(&[], 0, true)]
#[case::run_is_half_an_interval_late(&[0, 1], 2 * 86_400 + 43_200, false)]
#[case::run_did_not_happen(&[0, 1], 2 * 86_400 + 43_201, true)]
fn base_backups_that_stopped_are_a_problem(#[case] days: &[i64], #[case] now: i64, #[case] is_problem: bool) -> Result<(), Box<dyn Error>> {
    let backups = days.iter().map(|&day| base_backup("", BackupKind::Incremental, day)).collect::<Result<_, _>>()?;
    let archive = Archive { clusters: vec![Cluster { id: "19-1".to_owned(), system: SYSTEM, version: "19".to_owned(), timelines: BTreeMap::new(), backups }], writer: None };
    let problem = archive.clusters.iter().flat_map(|cluster| &cluster.backups).next_back().map_or(Problem::NoBaseBackup, Problem::Overdue);
    assert_eq!(archive.problems(&POLICY, Timestamp::from_second(now)?).collect::<Vec<_>>(), is_problem.then_some(problem).into_iter().collect::<Vec<_>>());
    Ok(())
}
