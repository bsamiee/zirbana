//! The pure half of the supervisor driver: the property list launchd reads and the unit systemd reads for a daemon `resolved` gives, the status
//! `launchctl list` and `systemctl show` print, the plan of a host's daemons against the files and status a driver read, the folder the engine
//! keeps its own files in, and the renewal of a lifetime.
//!
//! Written ahead of its code from `DESIGN.md` sections 08.2 to 08.4 and 11, decisions 102, 205, 220, 227, 230 to 241, 382 to 386, 391, 405, 421,
//! 430, and 431 of its section 16, open rows 129 and 143 of `STANDARD.md` section 08, rule 11 of its section 02, and `SHAPE.md` section 03.4. The
//! interface these tests call, in `zirbana_planner::supervisor`, with no file read or written, no job loaded, no command run, and no clock read:
//! - `property_list(backend, environment, daemon, home)`: the bytes of the property list of a resolved daemon, a
//!   `zirbana_document::Daemon<zirbana_resolver::Keep, Scope>`
//! - `unit(backend, environment, daemon, home)`: a `Unit` holding the text of the daemon's service unit and of the environment file it names
//! - `status(label, exit, output)` and `unit_status(unit, exit, output)`: the `Status` that `launchctl list <label>` or `systemctl show <unit>` of
//!   `MainPID`, `ExecMainCode`, `ExecMainStatus`, and `NeedDaemonReload` printed with that exit code, or an error naming the command, exit, and
//!   output
//! - `planned(backend, environment, home, wanted, held, loaded)`: one `Change` per daemon's name, from each wanted daemon beside what its
//!   supervisor reads, a `Rendered`, and the `Status` of its job, against each file the driver read with its bytes and each name the supervisor
//!   lists as loaded
//! - `kept(scope, home, own)`: where the engine keeps one of its own files, an `Own`: its folder, a daemon's log, its environment file, its
//!   uploaded binary, the engine's own copy, a deadline file, or the session process's socket
//! - `timer(os, scope, home, version)`: every file of the `tend` timer by path, with its bytes (`DESIGN.md` section 08.5, decisions 241, 250,
//!   and 251)
//! - `renewed(deadline, now, time)`: a renewal at an instant
//! - `renewal(record, deadline, container, stats, now)`: the deadline file a sweep writes, a `Record`, from the file it read, the label's deadline,
//!   the container's `zirbana.time` label, and a one-shot `stats` (decisions 226 to 228)
//!
//! A property list states the session types of its scope's domains, `Aqua` and `Background` for `gui/<uid>` and `user/<uid>`, and `System` for
//! `system`, since `launchctl bootstrap` refuses a job naming another domain's session with exit 5 (open row 129, tried on macOS 27.2.1).
//!
//! `property_list` and `unit` write what the resolver leaves to the host where a daemon states none: a default `PATH`, the engine's folder as its
//! folder, and no user (decision 391). No stage writes a default stop signal, so a unit states `KillSignal=` only where the daemon states a signal,
//! and systemd's own `SIGTERM` stands otherwise (decision 386). Both write `command` as given: the supervisor driver makes a bare program absolute
//! before them, along its host's `PATH` or as the uploaded file of `binary` (decisions 232 and 383).
//!
//! A property list is compared byte for byte in the form `plutil -convert xml1` writes, keys in byte order, as decision 230 states. A unit and an
//! environment file are compared as the lines of each section in one order, since no line orders sections or directives.
//!
//! What each change is, by the bytes on disk and the status of the job (decisions 233, 235, and 405):
//! - A daemon's bytes differ where any file its supervisor reads is absent from `held` or holds other bytes, and a job is loaded where its status
//!   is anything but `Status::Unloaded`
//! - `Load`: a daemon whose start is not `'manual'` and whose job is unloaded, whatever its bytes
//! - `Reload`: a daemon whose job is loaded and whose bytes differ, whatever its start
//! - `Write`: a daemon whose start is `'manual'`, whose job is unloaded, and whose bytes differ
//! - `Unchanged`: a daemon whose bytes are equal and whose job is loaded, or whose start is `'manual'` and whose bytes are equal
//! - `Remove`: a name under `zirbana.<backend>.<environment>.` that a held file carries and no wanted daemon has, a held file's name being the
//!   prefix and the first dot-free word after it, where that word is a `Name` (decision 240), and a name `loaded` lists that no wanted daemon has
//!   and no held file carries, with no file (decision 431)
//! - One change per name, and two where a held file of a wanted name sits at a path its wanted files lack, its `Remove` first (decision 430), in
//!   byte order of the names
//!
//! Owed elsewhere, and tested nowhere here:
//! - A program that differs from its uploaded file's name, a refusal at check, and a program found nowhere on its host (decisions 383, 419)
//! - `zirbana.colima` (decision 209), loading the timer, an uploaded binary, the own copy, and lingering as changes of the plan (decision 241,
//!   section 08.2 row 01), and a sweep at an instant, which `tests/src/tend.rs` holds (decision 252)

use core::assert_matches;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::{Path, PathBuf};
use std::string::FromUtf8Error;

use bollard_stubs::models::{ContainerNetworkStats, ContainerStatsResponse, ContainerSummary};
use jiff::{SignedDuration, Span, Timestamp, ToSpan as _};
use nonempty_collections::NEVec;
use proptest::collection::btree_set;
use proptest::prelude::{Strategy as _, any, prop_assert, prop_assert_eq, prop_oneof, proptest};
use rstest::rstest;
use zirbana_document::{Daemon, Document, DocumentError, Scope, decoded};
use zirbana_planner::supervisor::{Change, Own, ParseStatusError, Record, Rendered, RenewalError, Status, Unit, kept, planned, property_list, renewal, renewed, status, timer, unit, unit_status};
use zirbana_resolver::{Keep, Os, Resources, resolved};
use zirbana_types::{Duration, Name, Refusal};

const VERSION: &str = env!("CARGO_PKG_VERSION");

/// What fails a case before its assertions run.
#[derive(Debug, thiserror::Error)]
enum Failure {
    #[error(transparent)]
    Document(#[from] DocumentError),
    #[error("refused at resolve: {0:?}")]
    Resolved(NEVec<Refusal>),
    #[error(transparent)]
    Refused(#[from] Refusal),
    #[error("no daemon `{0}` resolved")]
    Unresolved(Name),
    #[error("fragment `{fragment}` found {found} times")]
    Fragment { fragment: String, found: usize },
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error(transparent)]
    Text(#[from] FromUtf8Error),
    #[error(transparent)]
    Status(#[from] ParseStatusError),
    #[error(transparent)]
    Time(#[from] jiff::Error),
    #[error(transparent)]
    Renewal(#[from] RenewalError),
    #[error(transparent)]
    Record(#[from] serde_path_to_error::Error<serde_json::Error>),
}

/// Home of the user on the Mac every property list is rendered for.
const MAC_HOME: &str = "/Users/dev";

/// Home of the user on the Linux computer every unit is rendered for.
const LINUX_HOME: &str = "/home/dev";

/// Property list of the daemon `sync` that states its command alone, on a Mac, against which each row of a field states its change.
const MAC_BARE: &str = include_str!("../fixtures/daemon-user-bare/launchd.plist");

/// Unit of the daemon `sync` that states its command alone, on Linux, against which each row of a field states its change.
const LINUX_BARE: &str = include_str!("../fixtures/daemon-user-bare/systemd.service");

/// Environment file of the daemon `sync` that states its command alone, on Linux.
const LINUX_BARE_ENVIRONMENT: &str = include_str!("../fixtures/daemon-user-bare/systemd.env");

/// `KeepAlive` of a daemon restarted on failure alone, the default of a daemon: row 02 of `DESIGN.md` section 08.2, and its first kept thing.
const KEEP_ALIVE_ON_FAILURE: &str = "\t<key>KeepAlive</key>\n\t<dict>\n\t\t<key>SuccessfulExit</key>\n\t\t<false/>\n\t</dict>\n";

/// A golden document with `<version>` written as the engine's, decoded.
fn golden(document: &str) -> Result<Document, DocumentError> { decoded(document.replace("<version>", VERSION).as_bytes()) }

/// A document of backend `tools` whose `local` holds these daemons, decoded.
fn local(daemons: &str) -> Result<Document, DocumentError> { decoded(format!(r#"{{"schema":"{VERSION}","backend":"tools","local":{{"daemons":[{daemons}]}}}}"#).as_bytes()) }

/// A document of backend `tools` whose `local` holds the daemon `sync` of command `/opt/sync/sync --watch`, with these fields after its command.
fn sync(fields: &str) -> Result<Document, DocumentError> { local(&format!(r#"{{"id":"daemon:sync","command":["/opt/sync/sync","--watch"]{fields}}}"#)) }

/// Every daemon `resolved` gives a document on a system: the one place the suite builds a resolved daemon.
fn resolved_daemons(document: &Document, system: Os) -> Result<Vec<Daemon<Keep, Scope>>, Failure> {
    let Resources { containers: _, daemons, instances: _ } = resolved(document, system).map_err(Failure::Resolved)?;
    Ok(daemons)
}

/// The daemon of this name in a document, as `resolved` gives it on a system.
fn daemon_of(document: &Document, system: Os, name: &str) -> Result<Daemon<Keep, Scope>, Failure> {
    let name = Name::try_new(name)?;
    resolved_daemons(document, system)?.into_iter().find(|daemon| daemon.id.name == name).ok_or(Failure::Unresolved(name))
}

/// The property list of the daemon `sync` of a document in `local`, on a Mac whose user's home is `MAC_HOME`, as text.
fn plist_of(document: &Document) -> Result<String, Failure> {
    Ok(String::from_utf8(property_list(&document.backend, &Name::try_new("local")?, &daemon_of(document, Os::Macos, "sync")?, Path::new(MAC_HOME))?)?)
}

/// The unit of the daemon `sync` of a document in `local`, on Linux whose user's home is `LINUX_HOME`.
fn unit_of(document: &Document) -> Result<Unit, Failure> { Ok(unit(&document.backend, &Name::try_new("local")?, &daemon_of(document, Os::Linux, "sync")?, Path::new(LINUX_HOME))) }

/// A golden text with each fragment replaced by the text after it, each fragment found exactly once first, so a row cannot pass on a fragment its golden lacks.
fn edited(golden: &str, edits: &[(&str, &str)]) -> Result<String, Failure> {
    edits.iter().try_fold(golden.to_owned(), |text, (old, new)| match text.matches(old).count() {
        1 => Ok(text.replacen(old, new, 1)),
        found => Err(Failure::Fragment { fragment: (*old).to_owned(), found }),
    })
}

/// A unit or an environment file as the lines of each section, each section's lines in one order.
///
/// Lines before any section header sit under the empty name, which holds an environment file whole.
fn sections(text: &str) -> BTreeMap<String, Vec<String>> {
    let mut sections = BTreeMap::<String, Vec<String>>::new();
    let mut current = String::new();
    for line in text.lines().filter(|line| !line.trim().is_empty()) {
        if let Some(name) = line.strip_prefix('[').and_then(|rest| rest.strip_suffix(']')) {
            current = name.to_owned();
            sections.entry(current.clone()).or_default();
        } else {
            sections.entry(current.clone()).or_default().push(line.to_owned());
        }
    }
    for lines in sections.values_mut() {
        lines.sort();
    }
    sections
}

// --- [GOLDEN]

#[rstest]
#[case::user_scope(include_str!("../fixtures/daemon-user-bare/document.json"), include_str!("../fixtures/daemon-user-bare/launchd.plist"))]
#[case::system_scope(include_str!("../fixtures/daemon-system-bare/document.json"), include_str!("../fixtures/daemon-system-bare/launchd.plist"))]
#[case::every_field_launchd_honors_under_user_scope(include_str!("../fixtures/daemon-user-full-mac/document.json"), include_str!("../fixtures/daemon-user-full-mac/launchd.plist"))]
#[case::every_field_launchd_honors_under_system_scope(include_str!("../fixtures/daemon-system-full-mac/document.json"), include_str!("../fixtures/daemon-system-full-mac/launchd.plist"))]
fn golden_document_renders_its_golden_property_list(#[case] document: &str, #[case] want: &str) -> Result<(), Failure> {
    assert_eq!(plist_of(&golden(document)?)?, want, "property list of document: {document}");
    Ok(())
}

#[rstest]
#[case::user_scope(
    include_str!("../fixtures/daemon-user-bare/document.json"),
    include_str!("../fixtures/daemon-user-bare/systemd.service"),
    include_str!("../fixtures/daemon-user-bare/systemd.env")
)]
#[case::system_scope(
    include_str!("../fixtures/daemon-system-bare/document.json"),
    include_str!("../fixtures/daemon-system-bare/systemd.service"),
    include_str!("../fixtures/daemon-system-bare/systemd.env")
)]
#[case::every_field_under_user_scope(
    include_str!("../fixtures/daemon-user-full-linux/document.json"),
    include_str!("../fixtures/daemon-user-full-linux/systemd.service"),
    include_str!("../fixtures/daemon-user-full-linux/systemd.env")
)]
#[case::every_field_under_system_scope(
    include_str!("../fixtures/daemon-system-full-linux/document.json"),
    include_str!("../fixtures/daemon-system-full-linux/systemd.service"),
    include_str!("../fixtures/daemon-system-full-linux/systemd.env")
)]
fn golden_document_renders_its_golden_unit_and_environment_file(#[case] document: &str, #[case] service: &str, #[case] environment: &str) -> Result<(), Failure> {
    let rendered = unit_of(&golden(document)?)?;
    assert_eq!(sections(&rendered.service), sections(service), "unit of document: {document}");
    assert_eq!(sections(&rendered.environment), sections(environment), "environment file of document: {document}");
    Ok(())
}

// --- [LAUNCHD]

#[rstest]
// A manual start is `launchctl disable` with no `bootstrap`, and its file is every other start's (DESIGN 08.2[01]).
#[case::manual_start(r#","keep":{"start":"manual"}"#, &[])]
#[case::never_restarts(r#","keep":{"restart":"never"}"#, &[(KEEP_ALIVE_ON_FAILURE, "")])]
#[case::always_restarts(r#","keep":{"restart":"always"}"#, &[(KEEP_ALIVE_ON_FAILURE, "\t<key>KeepAlive</key>\n\t<true/>\n")])]
// The engine probes a daemon under launchd, and no key states a probe (DESIGN 08.2[04]).
#[case::ready_on_a_command(r#","keep":{"ready":{"exec":["/opt/sync/sync","--check"]}}"#, &[])]
// launchd sends `TERM` then `KILL` alone, and no key states a signal (DESIGN 08.2[05]).
#[case::stop_signal_stated(r#","keep":{"stop":{"signal":"TERM"}}"#, &[])]
// `stop.within` rounded up to whole seconds, a day counting 24 hours (DESIGN [220]).
#[case::stop_within_one_nanosecond(r#","keep":{"stop":{"within":"1ns"}}"#, &[("<integer>10</integer>", "<integer>1</integer>")])]
#[case::stop_within_one_second(r#","keep":{"stop":{"within":"1s"}}"#, &[("<integer>10</integer>", "<integer>1</integer>")])]
#[case::stop_within_a_second_and_a_nanosecond(r#","keep":{"stop":{"within":"1s 1ns"}}"#, &[("<integer>10</integer>", "<integer>2</integer>")])]
#[case::stop_within_a_day(r#","keep":{"stop":{"within":"1d"}}"#, &[("<integer>10</integer>", "<integer>86400</integer>")])]
#[case::one_open_file(
    r#","limits":{"files":1}"#,
    &[
        ("\t<key>KeepAlive</key>\n", "\t<key>HardResourceLimits</key>\n\t<dict>\n\t\t<key>NumberOfFiles</key>\n\t\t<integer>1</integer>\n\t</dict>\n\t<key>KeepAlive</key>\n"),
        ("\t<key>StandardErrorPath</key>\n", "\t<key>SoftResourceLimits</key>\n\t<dict>\n\t\t<key>NumberOfFiles</key>\n\t\t<integer>1</integer>\n\t</dict>\n\t<key>StandardErrorPath</key>\n"),
    ]
)]
// `u32::MAX` open files, past `i32::MAX`.
#[case::most_open_files(
    r#","limits":{"files":4294967295}"#,
    &[
        ("\t<key>KeepAlive</key>\n", "\t<key>HardResourceLimits</key>\n\t<dict>\n\t\t<key>NumberOfFiles</key>\n\t\t<integer>4294967295</integer>\n\t</dict>\n\t<key>KeepAlive</key>\n"),
        ("\t<key>StandardErrorPath</key>\n", "\t<key>SoftResourceLimits</key>\n\t<dict>\n\t\t<key>NumberOfFiles</key>\n\t\t<integer>4294967295</integer>\n\t</dict>\n\t<key>StandardErrorPath</key>\n"),
    ]
)]
#[case::one_variable(r#","env":{"LOG":"warn"}"#, &[("\t\t<key>PATH</key>\n", "\t\t<key>LOG</key>\n\t\t<string>warn</string>\n\t\t<key>PATH</key>\n")])]
#[case::variable_of_empty_value(r#","env":{"MODE":""}"#, &[("\t\t<key>PATH</key>\n", "\t\t<key>MODE</key>\n\t\t<string></string>\n\t\t<key>PATH</key>\n")])]
// `plutil -convert xml1` writes `&`, `<`, and `>` as entities and both quotes as they are.
#[case::variables_on_each_side_of_path(
    r#","env":{"QUERY":"a&b<c>d\"e'f","LOG":"warn"}"#,
    &[
        ("\t\t<string>/usr/bin:/bin:/usr/sbin:/sbin</string>\n", "\t\t<string>/usr/bin:/bin:/usr/sbin:/sbin</string>\n\t\t<key>QUERY</key>\n\t\t<string>a&amp;b&lt;c&gt;d\"e'f</string>\n"),
        ("\t\t<key>PATH</key>\n", "\t\t<key>LOG</key>\n\t\t<string>warn</string>\n\t\t<key>PATH</key>\n"),
    ]
)]
// `plutil -convert xml1` writes a carriage return as it is, where `&#13;` would read alike and differ in bytes.
#[case::variable_with_a_carriage_return(r#","env":{"CR":"a\rb"}"#, &[("\t\t<key>PATH</key>\n", "\t\t<key>CR</key>\n\t\t<string>a\rb</string>\n\t\t<key>PATH</key>\n")])]
#[case::variable_name_with_markup(r#","env":{"A&B<C>":"1"}"#, &[("\t\t<key>PATH</key>\n", "\t\t<key>A&amp;B&lt;C&gt;</key>\n\t\t<string>1</string>\n\t\t<key>PATH</key>\n")])]
// Byte order puts each capital before `_` and `_` before each small letter (DESIGN [230]).
#[case::variables_in_byte_order_of_their_names(
    r#","env":{"lower":"1","_under":"2","Zed":"3"}"#,
    &[(
        "\t\t<string>/usr/bin:/bin:/usr/sbin:/sbin</string>\n",
        "\t\t<string>/usr/bin:/bin:/usr/sbin:/sbin</string>\n\t\t<key>Zed</key>\n\t\t<string>3</string>\n\t\t<key>_under</key>\n\t\t<string>2</string>\n\t\t<key>lower</key>\n\t\t<string>1</string>\n",
    )]
)]
#[case::stated_path_replaces_the_default(r#","env":{"PATH":"/opt/bin"}"#, &[("<string>/usr/bin:/bin:/usr/sbin:/sbin</string>", "<string>/opt/bin</string>")])]
#[case::folder_stated_with_markup(r#","cwd":"/srv/a&b<c>""#, &[("<string>/Users/dev/.zirbana</string>", "<string>/srv/a&amp;b&lt;c&gt;</string>")])]
#[case::logs_at_a_stated_size(r#","logs":{"max":"1GiB"}"#, &[])]
fn each_daemon_field_becomes_its_launchd_key(#[case] fields: &str, #[case] edits: &[(&str, &str)]) -> Result<(), Failure> {
    assert_eq!(plist_of(&sync(fields)?)?, edited(MAC_BARE, edits)?, "property list of the daemon `sync` with fields: {fields}");
    Ok(())
}

#[rstest]
#[case::program_alone(r#"["/opt/sync/sync"]"#, "\t\t<string>/opt/sync/sync</string>\n")]
#[case::program_and_three_arguments(
    r#"["/opt/sync/sync","--watch","--from","/srv/in"]"#,
    "\t\t<string>/opt/sync/sync</string>\n\t\t<string>--watch</string>\n\t\t<string>--from</string>\n\t\t<string>/srv/in</string>\n"
)]
#[case::program_with_markup(r#"["/opt/a&b<c>/sync"]"#, "\t\t<string>/opt/a&amp;b&lt;c&gt;/sync</string>\n")]
#[case::argument_with_markup(r#"["/opt/sync/sync","a&b<c>"]"#, "\t\t<string>/opt/sync/sync</string>\n\t\t<string>a&amp;b&lt;c&gt;</string>\n")]
fn command_becomes_program_arguments_in_its_order(#[case] command: &str, #[case] arguments: &str) -> Result<(), Failure> {
    let document = golden(&format!(r#"{{"schema":"<version>","backend":"tools","local":{{"daemons":[{{"id":"daemon:sync","command":{command}}}]}}}}"#))?;
    let want = edited(MAC_BARE, &[("\t\t<string>/opt/sync/sync</string>\n\t\t<string>--watch</string>\n", arguments)])?;
    assert_eq!(plist_of(&document)?, want, "property list of the daemon `sync` with command: {command}");
    Ok(())
}

#[test]
fn property_list_names_the_backend_the_environment_and_the_daemon_under_its_home() -> Result<(), Failure> {
    let document = golden(r#"{"schema":"<version>","backend":"search-tools","local":{"daemons":[{"id":"daemon:indexer","command":["/opt/sync/sync","--watch"]}]}}"#)?;
    let want = edited(
        MAC_BARE,
        &[
            ("<string>zirbana.tools.local.sync</string>", "<string>zirbana.search-tools.home.indexer</string>"),
            ("ErrorPath</key>\n\t<string>/Users/dev/.zirbana/logs/zirbana.tools.local.sync.log", "ErrorPath</key>\n\t<string>/Users/ops/.zirbana/logs/zirbana.search-tools.home.indexer.log"),
            ("OutPath</key>\n\t<string>/Users/dev/.zirbana/logs/zirbana.tools.local.sync.log", "OutPath</key>\n\t<string>/Users/ops/.zirbana/logs/zirbana.search-tools.home.indexer.log"),
            ("<string>/Users/dev/.zirbana</string>", "<string>/Users/ops/.zirbana</string>"),
        ],
    )?;
    let daemon = daemon_of(&document, Os::Macos, "indexer")?;
    let rendered = String::from_utf8(property_list(&document.backend, &Name::try_new("home")?, &daemon, Path::new("/Users/ops"))?)?;
    assert_eq!(rendered, want, "DESIGN 08.4[01], [236]: search-tools, home, indexer, /Users/ops");
    Ok(())
}

// --- [SYSTEMD]

#[rstest]
// A manual start runs no `systemctl enable`, and its unit is every other start's (DESIGN 08.2[01]).
#[case::manual_start(r#","keep":{"start":"manual"}"#, &[])]
#[case::boot_under_user_scope(r#","keep":{"start":"boot"}"#, &[])]
#[case::never_restarts(r#","keep":{"restart":"never"}"#, &[("Restart=on-failure", "Restart=no")])]
#[case::always_restarts(r#","keep":{"restart":"always"}"#, &[("Restart=on-failure", "Restart=always")])]
#[case::one_attempt(r#","keep":{"attempts":1}"#, &[("StartLimitIntervalSec=0", "StartLimitBurst=1\nStartLimitIntervalSec=infinity")])]
// `u32::MAX` attempts, past `i32::MAX`.
#[case::most_attempts(r#","keep":{"attempts":4294967295}"#, &[("StartLimitIntervalSec=0", "StartLimitBurst=4294967295\nStartLimitIntervalSec=infinity")])]
#[case::ready_on_notice(r#","keep":{"ready":"notify"}"#, &[("Type=exec", "Type=notify")])]
#[case::ready_on_a_port(r#","keep":{"ready":{"tcp":9100,"within":"30s"}}"#, &[])]
#[case::ready_on_a_path(r#","keep":{"ready":{"http":":9100/metrics"}}"#, &[])]
#[case::ready_on_a_command(r#","keep":{"ready":{"exec":["/opt/sync/sync","--check"]}}"#, &[])]
// `stop.within` rounded up to whole seconds, a day counting 24 hours (DESIGN [220]).
#[case::stop_within_one_nanosecond(r#","keep":{"stop":{"within":"1ns"}}"#, &[("TimeoutStopSec=10", "TimeoutStopSec=1")])]
#[case::stop_within_one_second(r#","keep":{"stop":{"within":"1s"}}"#, &[("TimeoutStopSec=10", "TimeoutStopSec=1")])]
#[case::stop_within_a_second_and_a_nanosecond(r#","keep":{"stop":{"within":"1s 1ns"}}"#, &[("TimeoutStopSec=10", "TimeoutStopSec=2")])]
#[case::stop_within_a_day(r#","keep":{"stop":{"within":"1d"}}"#, &[("TimeoutStopSec=10", "TimeoutStopSec=86400")])]
// 8 GiB is 8 × 1024³ bytes, past `u32::MAX`, and 100 MB is 100 × 1000² bytes, where systemd's own `M` is 1024² (DESIGN [382]).
#[case::memory_past_four_gibibytes(r#","limits":{"memory":"8GiB"}"#, &[("Type=exec", "Type=exec\nMemoryMax=8589934592")])]
#[case::memory_in_decimal_units(r#","limits":{"memory":"100 MB"}"#, &[("Type=exec", "Type=exec\nMemoryMax=100000000")])]
#[case::one_processor(r#","limits":{"cpus":1}"#, &[("Type=exec", "Type=exec\nCPUQuota=100%")])]
// 1000 processors at 100% each is 100000%, past `u16::MAX`.
#[case::a_thousand_processors(r#","limits":{"cpus":1000}"#, &[("Type=exec", "Type=exec\nCPUQuota=100000%")])]
#[case::one_open_file(r#","limits":{"files":1}"#, &[("Type=exec", "Type=exec\nLimitNOFILE=1")])]
#[case::most_open_files(r#","limits":{"files":4294967295}"#, &[("Type=exec", "Type=exec\nLimitNOFILE=4294967295")])]
#[case::folder_stated(r#","cwd":"/srv/sync""#, &[("WorkingDirectory=/home/dev/.zirbana", "WorkingDirectory=/srv/sync")])]
#[case::logs_at_a_stated_size(r#","logs":{"max":"1GiB"}"#, &[])]
fn each_daemon_field_becomes_its_systemd_directive(#[case] fields: &str, #[case] edits: &[(&str, &str)]) -> Result<(), Failure> {
    let rendered = unit_of(&sync(fields)?)?;
    assert_eq!(sections(&rendered.service), sections(&edited(LINUX_BARE, edits)?), "unit of the daemon `sync` with fields: {fields}");
    assert_eq!(sections(&rendered.environment), sections(LINUX_BARE_ENVIRONMENT), "environment file of the daemon `sync` with fields: {fields}");
    Ok(())
}

/// Every stated signal is written, `TERM` among them, though it is systemd's own default (decision 382).
#[rstest]
fn every_signal_becomes_the_kill_signal_of_its_unit(#[values("HUP", "INT", "QUIT", "KILL", "USR1", "USR2", "TERM", "WINCH")] signal: &str) -> Result<(), Failure> {
    let fields = format!(r#","keep":{{"stop":{{"signal":"{signal}"}}}}"#);
    let line = format!("Type=exec\nKillSignal=SIG{signal}");
    let rendered = unit_of(&sync(&fields)?)?;
    assert_eq!(sections(&rendered.service), sections(&edited(LINUX_BARE, &[("Type=exec", line.as_str())])?), "unit of the daemon `sync` with fields: {fields}");
    Ok(())
}

#[rstest]
#[case::one_variable(r#","env":{"LOG":"warn"}"#, &[("PATH=", "LOG=warn\nPATH=")])]
#[case::variable_of_empty_value(r#","env":{"MODE":""}"#, &[("PATH=", "MODE=\nPATH=")])]
#[case::two_variables(r#","env":{"QUERY":"text","LOG":"warn"}"#, &[("PATH=", "LOG=warn\nQUERY=text\nPATH=")])]
// A value of `A-Z a-z 0-9 _ . / : @ + , = -` alone is bare, any other in double quotes with `\` and `"` escaped and `$` and `%` as written (DESIGN
// [384]), each character outside that set quoting a value alone.
#[case::value_of_safe_characters(r#","env":{"ADDR":"AZaz09_./:@+,=-"}"#, &[("PATH=", "ADDR=AZaz09_./:@+,=-\nPATH=")])]
#[case::value_with_a_space(r#","env":{"Q":"two words"}"#, &[("PATH=", "Q=\"two words\"\nPATH=")])]
#[case::value_with_a_double_quote(r#","env":{"Q":"say\"hi\""}"#, &[("PATH=", concat!(r#"Q="say\"hi\"""#, "\nPATH="))])]
#[case::value_with_a_backslash(r#","env":{"Q":"a\\b"}"#, &[("PATH=", concat!(r#"Q="a\\b""#, "\nPATH="))])]
#[case::value_with_a_dollar(r#","env":{"Q":"$HOME"}"#, &[("PATH=", "Q=\"$HOME\"\nPATH=")])]
#[case::value_with_a_percent(r#","env":{"Q":"100%"}"#, &[("PATH=", "Q=\"100%\"\nPATH=")])]
#[case::value_with_a_single_quote(r#","env":{"Q":"it's"}"#, &[("PATH=", "Q=\"it's\"\nPATH=")])]
#[case::value_past_ascii(r#","env":{"Q":"café"}"#, &[("PATH=", "Q=\"café\"\nPATH=")])]
#[case::stated_path_replaces_the_default(r#","env":{"PATH":"/opt/bin"}"#, &[("PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin", "PATH=/opt/bin")])]
#[case::stated_path_needing_quotes(r#","env":{"PATH":"/opt/my bin:/usr/bin"}"#, &[("PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin", "PATH=\"/opt/my bin:/usr/bin\"")])]
fn each_variable_becomes_a_line_of_the_environment_file(#[case] fields: &str, #[case] edits: &[(&str, &str)]) -> Result<(), Failure> {
    let rendered = unit_of(&sync(fields)?)?;
    assert_eq!(sections(&rendered.environment), sections(&edited(LINUX_BARE_ENVIRONMENT, edits)?), "environment file of the daemon `sync` with fields: {fields}");
    assert_eq!(sections(&rendered.service), sections(LINUX_BARE), "unit of the daemon `sync` with fields: {fields}");
    Ok(())
}

#[rstest]
#[case::one_daemon(r#"["daemon:net"]"#, "After=zirbana.tools.local.net.service\nWants=zirbana.tools.local.net.service\n")]
#[case::two_daemons(
    r#"["daemon:net","daemon:cache"]"#,
    "After=zirbana.tools.local.net.service\nWants=zirbana.tools.local.net.service\nAfter=zirbana.tools.local.cache.service\nWants=zirbana.tools.local.cache.service\n"
)]
fn daemon_after_others_orders_and_wants_each_unit(#[case] after: &str, #[case] ordered: &str) -> Result<(), Failure> {
    let document = golden(&format!(
        r#"{{"schema":"<version>","backend":"tools","local":{{"daemons":[
            {{"id":"daemon:sync","command":["/opt/sync/sync","--watch"],"after":{after}}},
            {{"id":"daemon:net","command":["/opt/net/net"]}},
            {{"id":"daemon:cache","command":["/opt/cache/cache"]}}
        ]}}}}"#
    ))?;
    let want = edited(LINUX_BARE, &[("[Unit]\n", format!("[Unit]\n{ordered}").as_str())])?;
    assert_eq!(sections(&unit_of(&document)?.service), sections(&want), "DESIGN 08.3[08], [382]: unit of a daemon after {after}");
    Ok(())
}

#[test]
fn unit_names_the_backend_the_environment_and_the_daemon_under_its_home() -> Result<(), Failure> {
    let document = golden(
        r#"{"schema":"<version>","backend":"search-tools","local":{"daemons":[
            {"id":"daemon:exporter","command":["/opt/sync/sync","--watch"],"after":["daemon:net"]},
            {"id":"daemon:net","command":["/opt/net/net"]}
        ]}}"#,
    )?;
    let want = edited(
        LINUX_BARE,
        &[
            ("[Unit]\n", "[Unit]\nAfter=zirbana.search-tools.home.net.service\nWants=zirbana.search-tools.home.net.service\n"),
            ("EnvironmentFile=/home/dev/.zirbana/daemons/zirbana.tools.local.sync.env", "EnvironmentFile=/home/ops/.zirbana/daemons/zirbana.search-tools.home.exporter.env"),
            ("WorkingDirectory=/home/dev/.zirbana", "WorkingDirectory=/home/ops/.zirbana"),
            ("StandardOutput=append:/home/dev/.zirbana/logs/zirbana.tools.local.sync.log", "StandardOutput=append:/home/ops/.zirbana/logs/zirbana.search-tools.home.exporter.log"),
            ("StandardError=append:/home/dev/.zirbana/logs/zirbana.tools.local.sync.log", "StandardError=append:/home/ops/.zirbana/logs/zirbana.search-tools.home.exporter.log"),
        ],
    )?;
    let daemon = daemon_of(&document, Os::Linux, "exporter")?;
    let rendered = unit(&document.backend, &Name::try_new("home")?, &daemon, Path::new("/home/ops"));
    assert_eq!(sections(&rendered.service), sections(&want), "DESIGN 08.4[01], [236], [239]: search-tools, home, exporter, /home/ops");
    assert_eq!(sections(&rendered.environment), sections(LINUX_BARE_ENVIRONMENT), "environment file of search-tools, home, exporter");
    Ok(())
}

#[rstest]
#[case::program_alone(r#"["/opt/sync/sync"]"#, "ExecStart=/opt/sync/sync")]
#[case::program_and_three_arguments(r#"["/opt/sync/sync","--watch","--from","/srv/in"]"#, "ExecStart=/opt/sync/sync --watch --from /srv/in")]
// An argument of `A-Z a-z 0-9 _ . / : @ + , = -` alone is bare, any other in double quotes with `\` and `"` escaped, and `$` and `%` are doubled in
// every argument (DESIGN [384]), each character outside that set quoting an argument alone; an empty argument is quoted, else it would be none.
#[case::arguments_of_safe_characters(r#"["/opt/sync/sync","AZaz09_./:@+,=-"]"#, "ExecStart=/opt/sync/sync AZaz09_./:@+,=-")]
#[case::quoted_arguments(r#"["/opt/sync/sync","two words","say\"hi\"","a\\b","$HOME","100%","it's",""]"#, r#"ExecStart=/opt/sync/sync "two words" "say\"hi\"" "a\\b" "$$HOME" "100%%" "it's" """#)]
// systemd runs the program's path with its specifiers expanded and no variable, so its `$` is written once (open row [143], tried on systemd 257).
#[case::program_needing_quotes(r#"["/opt/my $dir/sync%1","--watch"]"#, r#"ExecStart="/opt/my $dir/sync%%1" --watch"#)]
// systemd ends a unit's line at a line break and at a carriage return, so each is the escape it reads inside the quotes, where a backslash before an
// `n` stays two characters (open row [143], `systemd.syntax(7)`).
#[case::line_break_and_carriage_return(r#"["/opt/sync/sync","first\nsecond","a\rb","a\\nb"]"#, r#"ExecStart=/opt/sync/sync "first\nsecond" "a\rb" "a\\nb""#)]
fn command_becomes_exec_start_in_its_order(#[case] command: &str, #[case] line: &str) -> Result<(), Failure> {
    let document = golden(&format!(r#"{{"schema":"<version>","backend":"tools","local":{{"daemons":[{{"id":"daemon:sync","command":{command}}}]}}}}"#))?;
    let want = edited(LINUX_BARE, &[("ExecStart=/opt/sync/sync --watch", line)])?;
    assert_eq!(sections(&unit_of(&document)?.service), sections(&want), "unit of the daemon `sync` with command: {command}");
    Ok(())
}

// --- [STATUS]

/// Text `launchctl list zirbana.test.running` printed on macOS 27.2.1 for a job running as process 66682 whose last run exited 0.
const RUNNING: &str = concat!(
    "{\n",
    "\t\"LimitLoadToSessionType\" = \"Aqua\";\n",
    "\t\"Label\" = \"zirbana.test.running\";\n",
    "\t\"OnDemand\" = true;\n",
    "\t\"LastExitStatus\" = 0;\n",
    "\t\"PID\" = 66682;\n",
    "\t\"Program\" = \"/bin/sh\";\n",
    "\t\"ProgramArguments\" = (\n",
    "\t\t\"/bin/sh\";\n",
    "\t\t\"-c\";\n",
    "\t\t\"exec /bin/sleep 600\";\n",
    "\t);\n",
    "};\n",
);

/// Text `launchctl list zirbana.test.restarted` printed on macOS 27.2.1 for a job running as process 71692 after a run that exited 2, a wait
/// status of 512.
const RESTARTED: &str = concat!(
    "{\n",
    "\t\"LimitLoadToSessionType\" = \"Aqua\";\n",
    "\t\"Label\" = \"zirbana.test.restarted\";\n",
    "\t\"OnDemand\" = false;\n",
    "\t\"LastExitStatus\" = 512;\n",
    "\t\"PID\" = 71692;\n",
    "\t\"Program\" = \"/bin/sh\";\n",
    "\t\"ProgramArguments\" = (\n",
    "\t\t\"/bin/sh\";\n",
    "\t\t\"-c\";\n",
    "\t\t\"test -f /tmp/zirbana-test-marker && exec /bin/sleep 600; touch /tmp/zirbana-test-marker; exit 2\";\n",
    "\t);\n",
    "};\n",
);

/// Text `launchctl list zirbana.test.exited` printed on macOS 27.2.1 for a job whose last run exited 3, a wait status of 768.
const EXITED: &str = concat!(
    "{\n",
    "\t\"LimitLoadToSessionType\" = \"Aqua\";\n",
    "\t\"Label\" = \"zirbana.test.exited\";\n",
    "\t\"OnDemand\" = true;\n",
    "\t\"LastExitStatus\" = 768;\n",
    "\t\"Program\" = \"/bin/sh\";\n",
    "\t\"ProgramArguments\" = (\n",
    "\t\t\"/bin/sh\";\n",
    "\t\t\"-c\";\n",
    "\t\t\"exit 3\";\n",
    "\t);\n",
    "};\n",
);

#[rstest]
#[case::running("zirbana.test.running", 0, RUNNING, Status::Running { pid: const { NonZero::new(66_682).unwrap() } })]
#[case::running_again_after_a_failed_run("zirbana.test.restarted", 0, RESTARTED, Status::Running { pid: const { NonZero::new(71_692).unwrap() } })]
#[case::running_with_no_last_run("zirbana.test.fresh", 0, "{\n\t\"Label\" = \"zirbana.test.fresh\";\n\t\"PID\" = 4242;\n};\n", Status::Running { pid: const { NonZero::new(4_242).unwrap() } })]
#[case::running_beside_a_wait_status_of_no_number("zirbana.test.fresh", 0, "{\n\t\"PID\" = 4242;\n\t\"LastExitStatus\" = abc;\n};\n", Status::Running { pid: const { NonZero::new(4_242).unwrap() } })]
#[case::exited_with_a_code("zirbana.test.exited", 0, EXITED, Status::Exited { code: 3 })]
// The core dump bit 0x80 beside no signal bits is an exit, its code the high byte: 896 is 0x0380.
#[case::exited_with_the_core_dump_bit_and_no_signal("zirbana.test.exited", 0, "{\n\t\"LastExitStatus\" = 896;\n};\n", Status::Exited { code: 3 })]
// A process id in a nested dictionary, two tabs in as `launchctl list` prints `_AdditionalProperties` on macOS 27.2.1, is no key of the job (DESIGN
// [233]).
#[case::exited_with_a_process_id_in_a_nested_dictionary(
    "zirbana.test.exited",
    0,
    "{\n\t\"_AdditionalProperties\" = {\n\t\t\"PID\" = 999;\n\t};\n\t\"Label\" = \"zirbana.test.exited\";\n\t\"LastExitStatus\" = 768;\n};\n",
    Status::Exited { code: 3 }
)]
// Exit 113 decides alone, whatever the output holds.
#[case::not_loaded("zirbana.test.absent", 113, "Could not find service \"zirbana.test.absent\" in domain for port\n", Status::Unloaded)]
#[case::not_loaded_with_no_output("zirbana.test.absent", 113, "", Status::Unloaded)]
#[case::not_loaded_beside_a_printed_job("zirbana.test.absent", 113, RUNNING, Status::Unloaded)]
fn launchctl_list_decodes_into_the_status_of_its_job(#[case] label: &str, #[case] exit: i32, #[case] output: &str, #[case] want: Status) -> Result<(), Failure> {
    assert_eq!(status(label, exit, output)?, want, "DESIGN [233], `launchctl list {label}`, exit {exit}, output: {output}");
    Ok(())
}

#[rstest]
#[case::another_exit_with_a_status_printed(5, RUNNING)]
#[case::exit_below_not_loaded(112, "Could not find service \"zirbana.tools.local.sync\"\n")]
#[case::exit_above_not_loaded(114, "Could not find service \"zirbana.tools.local.sync\"\n")]
#[case::negative_exit(-1, "launchctl ended by a signal\n")]
#[case::neither_key(0, "{\n\t\"Label\" = \"zirbana.test.idle\";\n};\n")]
#[case::no_output(0, "")]
#[case::process_id_of_zero(0, "{\n\t\"Label\" = \"zirbana.test.zero\";\n\t\"PID\" = 0;\n};\n")]
#[case::process_id_of_no_number(0, "{\n\t\"Label\" = \"zirbana.test.bad\";\n\t\"PID\" = abc;\n};\n")]
// A process id that reads as no number fails the reading even beside a wait status that reads.
#[case::process_id_of_no_number_beside_a_wait_status(0, "{\n\t\"PID\" = abc;\n\t\"LastExitStatus\" = 768;\n};\n")]
#[case::negative_wait_status(0, "{\n\t\"Label\" = \"zirbana.test.negative\";\n\t\"LastExitStatus\" = -1;\n};\n")]
// A wait status holds 16 bits.
#[case::wait_status_past_sixteen_bits(0, "{\n\t\"Label\" = \"zirbana.test.big\";\n\t\"LastExitStatus\" = 65536;\n};\n")]
// A key of the job sits one tab in and ends with `;`, so a wait status two tabs in, a key indented by spaces, and a key with no `;` are no key.
#[case::wait_status_in_a_nested_dictionary_alone(0, "{\n\t\"_AdditionalProperties\" = {\n\t\t\"LastExitStatus\" = 768;\n\t};\n};\n")]
#[case::process_id_indented_by_spaces(0, "{\n    \"PID\" = 42;\n};\n")]
#[case::process_id_with_no_semicolon(0, "{\n\t\"PID\" = 42\n};\n")]
fn launchctl_list_of_another_exit_or_no_status_fails_naming_its_label_exit_and_output(#[case] exit: i32, #[case] output: &str) {
    let label = "zirbana.tools.local.sync";
    let message = status(label, exit, output).err().map(|refused| refused.to_string());
    assert_eq!(message, Some(format!("`launchctl list {label}` exited {exit} with no status of its job: {output}")), "DESIGN [233]");
}

/// Every exit code of a job's last run decodes from its wait status, the code shifted up 8 bits (decision 233).
#[test]
fn every_exit_code_decodes_from_its_wait_status() -> Result<(), Failure> {
    assert!(EXITED.contains("\t\"LastExitStatus\" = 768;\n"), "the copied text holds its wait status");
    for code in 0..=u8::MAX {
        let output = EXITED.replace("\t\"LastExitStatus\" = 768;\n", &format!("\t\"LastExitStatus\" = {};\n", u32::from(code) << 8));
        assert_eq!(status("zirbana.test.exited", 0, &output)?, Status::Exited { code }, "output: {output}");
    }
    Ok(())
}

/// Every signal that ended a job's last run decodes from its wait status, the low 7 bits, whatever the core dump bit 0x80 and the high byte hold
/// (decision 233).
#[test]
fn every_signal_decodes_from_its_wait_status() -> Result<(), Failure> {
    assert!(EXITED.contains("\t\"LastExitStatus\" = 768;\n"), "the copied text holds its wait status");
    for (raw, signal) in (1_u8..=0x7F).filter_map(|raw| Some((raw, NonZero::new(raw)?))) {
        for wait in [u16::from(raw), u16::from(raw | 0x80), u16::from_le_bytes([raw, 0xFF])] {
            let output = EXITED.replace("\t\"LastExitStatus\" = 768;\n", &format!("\t\"LastExitStatus\" = {wait};\n"));
            assert_eq!(status("zirbana.test.exited", 0, &output)?, Status::Signalled { signal }, "output: {output}");
        }
    }
    Ok(())
}

/// What `systemctl show` prints of the four properties of decision 421 for a unit holding its loaded bytes, at the values systemd 257.13 read in
/// each state (`research/this-computer.md` section 07).
fn shown(pid: u32, code: u8, status: u8) -> String { format!("MainPID={pid}\nExecMainCode={code}\nExecMainStatus={status}\nNeedDaemonReload=no\n") }

#[rstest]
#[case::no_file_never_loaded(shown(0, 0, 0), Status::Unloaded)]
#[case::enabled_and_started(shown(159, 0, 0), Status::Running { pid: const { NonZero::new(159).unwrap() } })]
// A daemon a person stopped reads the signal of the stop and stays as left.
#[case::stopped_by_systemctl_stop(shown(0, 2, 15), Status::Signalled { signal: const { NonZero::new(15).unwrap() } })]
// An enabled unit keeps the record of its last run, as launchd's `LastExitStatus` does.
#[case::enabled_exit_zero_under_on_failure(shown(0, 1, 0), Status::Exited { code: 0 })]
#[case::exit_two_waiting_to_restart(shown(0, 1, 2), Status::Exited { code: 2 })]
#[case::killed_under_no(shown(0, 2, 9), Status::Signalled { signal: const { NonZero::new(9).unwrap() } })]
#[case::program_missing(shown(0, 1, 203), Status::Exited { code: 203 })]
// A main process decides alone, whatever the record of an earlier run holds.
#[case::running_after_a_run_that_exited_two(shown(360, 1, 2), Status::Running { pid: const { NonZero::new(360).unwrap() } })]
// Code 3, dumped, is a signal as code 2 is (DESIGN [421]).
#[case::dumped(shown(0, 3, 6), Status::Signalled { signal: const { NonZero::new(6).unwrap() } })]
fn systemctl_show_of_each_state_reads_as_its_status(#[case] output: String, #[case] want: Status) -> Result<(), Failure> {
    assert_eq!(unit_status("zirbana.tools.local.sync.service", 0, &output)?, want, "DESIGN [421]: output {output}");
    Ok(())
}

#[rstest]
// `ExecMainCode` 4 trapped, 5 stopped, and 6 continued end no run (DESIGN [421]).
#[case::trapped(0, shown(0, 4, 5))]
#[case::stopped(0, shown(0, 5, 19))]
#[case::continued(0, shown(0, 6, 18))]
#[case::signal_of_zero(0, shown(0, 2, 0))]
#[case::process_id_of_no_number(0, "MainPID=x\nExecMainCode=0\nExecMainStatus=0\nNeedDaemonReload=no\n".to_owned())]
#[case::no_code(0, "MainPID=0\nExecMainStatus=0\nNeedDaemonReload=no\n".to_owned())]
#[case::no_status(0, "MainPID=0\nExecMainCode=1\nNeedDaemonReload=no\n".to_owned())]
#[case::no_output(0, String::new())]
#[case::another_exit(1, shown(0, 0, 0))]
fn systemctl_show_of_another_code_exit_or_text_fails_naming_its_command(#[case] exit: i32, #[case] output: String) {
    let unit = "zirbana.tools.local.sync.service";
    let message = unit_status(unit, exit, &output).err().map(|refused| refused.to_string());
    assert_eq!(message, Some(format!("`systemctl show {unit}` exited {exit} with no status of its job: {output}")), "DESIGN [421]");
}

// --- [PLAN]

/// Property list of `sync` under user scope.
const AGENT: &str = "/Users/dev/Library/LaunchAgents/zirbana.tools.local.sync.plist";

/// Unit of `sync` under user scope.
const USER_UNIT: &str = "/home/dev/.config/systemd/user/zirbana.tools.local.sync.service";

/// Environment file of `sync` under user scope.
const USER_ENV: &str = "/home/dev/.zirbana/daemons/zirbana.tools.local.sync.env";

/// Name of the daemon `sync` of backend `tools` in `local`.
const SYNC: &str = "zirbana.tools.local.sync";

/// Bytes of the wanted property list of `sync`, written by hand: the plan compares bytes and reads none.
const PLIST: &[u8] = b"<plist of zirbana.tools.local.sync, as wanted>";

/// Bytes of a property list of `sync` that a person edited.
const EDITED: &[u8] = b"<plist of zirbana.tools.local.sync, edited by hand>";

/// Text of the wanted unit of `sync`.
const SERVICE: &str = "[Service]\nExecStart=/opt/sync/sync --watch\n";

/// Text of the wanted environment file of `sync`.
const ENVIRONMENT: &str = "PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin\n";

/// A job running as a process.
const RUNNING_JOB: Status = Status::Running { pid: NonZero::new(4_242).unwrap() };

/// Held files as the driver read them.
fn held(files: &[(&str, &[u8])]) -> BTreeMap<PathBuf, Vec<u8>> { files.iter().map(|(path, bytes)| (PathBuf::from(path), bytes.to_vec())).collect() }

/// Paths as a removal names them.
fn paths(paths: &[&str]) -> BTreeSet<PathBuf> { paths.iter().map(PathBuf::from).collect() }

/// The plan of backend `tools` in `local` under a home, with these names listed as loaded.
fn plan(home: &str, wanted: &[(Daemon<Keep, Scope>, Rendered, Status)], files: &[(&str, &[u8])], loaded: &[&str]) -> Result<Vec<Change>, Failure> {
    let loaded = loaded.iter().map(|name| (*name).to_owned()).collect::<BTreeSet<_>>();
    Ok(planned(&Name::try_new("tools")?, &Name::try_new("local")?, Path::new(home), wanted, &held(files), &loaded))
}

/// The unit and environment file of `sync`, as `unit` gives them.
fn sync_unit() -> Rendered { Rendered::Systemd(Unit { service: SERVICE.to_owned(), environment: ENVIRONMENT.to_owned() }) }

#[rstest]
#[case::no_file_and_no_job("", None, Status::Unloaded, Change::Load { name: SYNC.to_owned(), files: held(&[(AGENT, PLIST)]) })]
// A loaded job with no file was loaded from bytes the engine cannot see, so it is reloaded (DESIGN [235]).
#[case::no_file_and_a_running_job("", None, RUNNING_JOB, Change::Reload { name: SYNC.to_owned(), files: held(&[(AGENT, PLIST)]) })]
#[case::edited_file_and_no_job("", Some(EDITED), Status::Unloaded, Change::Load { name: SYNC.to_owned(), files: held(&[(AGENT, PLIST)]) })]
#[case::edited_file_and_a_running_job("", Some(EDITED), RUNNING_JOB, Change::Reload { name: SYNC.to_owned(), files: held(&[(AGENT, PLIST)]) })]
// `launchctl list` prints a loaded job alone, so a last run's exit or signal is a loaded job (DESIGN [233]).
#[case::edited_file_and_a_job_that_exited("", Some(EDITED), Status::Exited { code: 3 }, Change::Reload { name: SYNC.to_owned(), files: held(&[(AGENT, PLIST)]) })]
#[case::edited_file_and_a_job_a_signal_ended(
    "",
    Some(EDITED),
    Status::Signalled { signal: const { NonZero::new(9).unwrap() } },
    Change::Reload { name: SYNC.to_owned(), files: held(&[(AGENT, PLIST)]) }
)]
#[case::wanted_file_and_a_running_job("", Some(PLIST), RUNNING_JOB, Change::Unchanged { name: SYNC.to_owned() })]
#[case::wanted_file_and_a_job_that_exited("", Some(PLIST), Status::Exited { code: 0 }, Change::Unchanged { name: SYNC.to_owned() })]
// Presence is read by status (DESIGN 08.4[04], [235]): a wanted file whose job is gone is loaded again.
#[case::wanted_file_and_no_job("", Some(PLIST), Status::Unloaded, Change::Load { name: SYNC.to_owned(), files: held(&[(AGENT, PLIST)]) })]
// A manual daemon is written and not loaded (DESIGN 08.2[01], [405]).
#[case::manual_with_no_file(r#","keep":{"start":"manual"}"#, None, Status::Unloaded, Change::Write { name: SYNC.to_owned(), files: held(&[(AGENT, PLIST)]) })]
#[case::manual_with_an_edited_file(r#","keep":{"start":"manual"}"#, Some(EDITED), Status::Unloaded, Change::Write { name: SYNC.to_owned(), files: held(&[(AGENT, PLIST)]) })]
#[case::manual_with_its_wanted_file(r#","keep":{"start":"manual"}"#, Some(PLIST), Status::Unloaded, Change::Unchanged { name: SYNC.to_owned() })]
// A manual job a person started stays as it runs.
#[case::manual_with_its_wanted_file_started_by_hand(r#","keep":{"start":"manual"}"#, Some(PLIST), RUNNING_JOB, Change::Unchanged { name: SYNC.to_owned() })]
// A manual job a person started runs on under its new bytes (DESIGN [405], [235]).
#[case::manual_with_an_edited_file_started_by_hand(
    r#","keep":{"start":"manual"}"#,
    Some(EDITED),
    RUNNING_JOB,
    Change::Reload { name: SYNC.to_owned(), files: held(&[(AGENT, PLIST)]) }
)]
fn launchd_daemon_is_planned_from_its_bytes_on_disk_and_the_status_of_its_job(#[case] fields: &str, #[case] file: Option<&[u8]>, #[case] status: Status, #[case] want: Change) -> Result<(), Failure> {
    let daemon = daemon_of(&sync(fields)?, Os::Macos, "sync")?;
    let files = file.map(|bytes| (AGENT, bytes)).into_iter().collect::<Vec<_>>();
    assert_eq!(plan(MAC_HOME, &[(daemon, Rendered::Launchd(PLIST.to_vec()), status)], &files, &[])?, vec![want], "fields: {fields}, held: {file:?}");
    Ok(())
}

#[test]
fn launchd_daemon_under_system_scope_is_planned_in_the_system_folder() -> Result<(), Failure> {
    let daemon = daemon_of(&sync(r#","scope":"system""#)?, Os::Macos, "sync")?;
    let want = Change::Load { name: SYNC.to_owned(), files: held(&[("/Library/LaunchDaemons/zirbana.tools.local.sync.plist", PLIST)]) };
    // DESIGN 08.3[03]: `/Library/LaunchDaemons` under system scope, whatever the home.
    assert_eq!(plan(MAC_HOME, &[(daemon, Rendered::Launchd(PLIST.to_vec()), Status::Unloaded)], &[], &[])?, vec![want], "a system daemon with no file");
    Ok(())
}

#[test]
fn plan_names_the_backend_the_environment_and_the_daemon_under_its_home() -> Result<(), Failure> {
    let document = golden(r#"{"schema":"<version>","backend":"search-tools","local":{"daemons":[{"id":"daemon:indexer","command":["/opt/sync/sync"]}]}}"#)?;
    let daemon = daemon_of(&document, Os::Macos, "indexer")?;
    let changes = planned(
        &Name::try_new("search-tools")?,
        &Name::try_new("home")?,
        Path::new("/Users/ops"),
        &[(daemon, Rendered::Launchd(PLIST.to_vec()), Status::Unloaded)],
        &BTreeMap::new(),
        &BTreeSet::new(),
    );
    let want = Change::Load { name: "zirbana.search-tools.home.indexer".to_owned(), files: held(&[("/Users/ops/Library/LaunchAgents/zirbana.search-tools.home.indexer.plist", PLIST)]) };
    assert_eq!(changes, vec![want], "DESIGN 08.4[01], 08.3[03]: search-tools, home, indexer, /Users/ops");
    Ok(())
}

#[rstest]
#[case::no_files_and_no_job("", None, None, Status::Unloaded, Change::Load { name: SYNC.to_owned(), files: held(&[(USER_UNIT, SERVICE.as_bytes()), (USER_ENV, ENVIRONMENT.as_bytes())]) })]
#[case::wanted_files_and_a_running_job("", Some(SERVICE), Some(ENVIRONMENT), RUNNING_JOB, Change::Unchanged { name: SYNC.to_owned() })]
#[case::wanted_files_and_no_job(
    "",
    Some(SERVICE),
    Some(ENVIRONMENT),
    Status::Unloaded,
    Change::Load { name: SYNC.to_owned(), files: held(&[(USER_UNIT, SERVICE.as_bytes()), (USER_ENV, ENVIRONMENT.as_bytes())]) }
)]
// Each file decides alone: a variable changed by hand reloads a daemon whose unit is as wanted (DESIGN [239], [235]).
#[case::edited_environment_file(
    "",
    Some(SERVICE),
    Some("PATH=/opt/bin\n"),
    RUNNING_JOB,
    Change::Reload { name: SYNC.to_owned(), files: held(&[(USER_UNIT, SERVICE.as_bytes()), (USER_ENV, ENVIRONMENT.as_bytes())]) }
)]
#[case::edited_unit(
    "",
    Some("[Service]\nExecStart=/opt/sync/sync\n"),
    Some(ENVIRONMENT),
    RUNNING_JOB,
    Change::Reload { name: SYNC.to_owned(), files: held(&[(USER_UNIT, SERVICE.as_bytes()), (USER_ENV, ENVIRONMENT.as_bytes())]) }
)]
#[case::environment_file_gone(
    "",
    Some(SERVICE),
    None,
    Status::Exited { code: 1 },
    Change::Reload { name: SYNC.to_owned(), files: held(&[(USER_UNIT, SERVICE.as_bytes()), (USER_ENV, ENVIRONMENT.as_bytes())]) }
)]
#[case::unit_gone(
    "",
    None,
    Some(ENVIRONMENT),
    RUNNING_JOB,
    Change::Reload { name: SYNC.to_owned(), files: held(&[(USER_UNIT, SERVICE.as_bytes()), (USER_ENV, ENVIRONMENT.as_bytes())]) }
)]
#[case::manual_with_no_files(
    r#","keep":{"start":"manual"}"#,
    None,
    None,
    Status::Unloaded,
    Change::Write { name: SYNC.to_owned(), files: held(&[(USER_UNIT, SERVICE.as_bytes()), (USER_ENV, ENVIRONMENT.as_bytes())]) }
)]
fn systemd_daemon_is_planned_from_the_bytes_of_its_unit_and_its_environment_file(
    #[case] fields: &str,
    #[case] service: Option<&str>,
    #[case] environment: Option<&str>,
    #[case] status: Status,
    #[case] want: Change,
) -> Result<(), Failure> {
    let daemon = daemon_of(&sync(fields)?, Os::Linux, "sync")?;
    let files = [service.map(|text| (USER_UNIT, text.as_bytes())), environment.map(|text| (USER_ENV, text.as_bytes()))].into_iter().flatten().collect::<Vec<_>>();
    assert_eq!(plan(LINUX_HOME, &[(daemon, sync_unit(), status)], &files, &[])?, vec![want], "fields: {fields}, unit: {service:?}, environment file: {environment:?}");
    Ok(())
}

#[test]
fn systemd_daemon_under_system_scope_is_planned_in_the_system_folders() -> Result<(), Failure> {
    let daemon = daemon_of(&sync(r#","scope":"system""#)?, Os::Linux, "sync")?;
    let files = held(&[("/etc/systemd/system/zirbana.tools.local.sync.service", SERVICE.as_bytes()), ("/var/lib/zirbana/daemons/zirbana.tools.local.sync.env", ENVIRONMENT.as_bytes())]);
    // DESIGN 08.3[03] and [239]: `/etc/systemd/system`, and the environment file in `/var/lib/zirbana` of decision [205].
    assert_eq!(plan(LINUX_HOME, &[(daemon, sync_unit(), Status::Unloaded)], &[], &[])?, vec![Change::Load { name: SYNC.to_owned(), files }], "a system daemon with no file");
    Ok(())
}

#[rstest]
#[case::property_list_no_row_wants(MAC_HOME, &["/Users/dev/Library/LaunchAgents/zirbana.tools.local.old.plist"], vec![Change::Remove {
    name: "zirbana.tools.local.old".to_owned(),
    files: paths(&["/Users/dev/Library/LaunchAgents/zirbana.tools.local.old.plist"]),
}])]
#[case::system_property_list_no_row_wants(MAC_HOME, &["/Library/LaunchDaemons/zirbana.tools.local.old.plist"], vec![Change::Remove {
    name: "zirbana.tools.local.old".to_owned(),
    files: paths(&["/Library/LaunchDaemons/zirbana.tools.local.old.plist"]),
}])]
// A name's unit and environment file leave together.
#[case::unit_and_environment_file_no_row_wants(
    LINUX_HOME,
    &["/home/dev/.config/systemd/user/zirbana.tools.local.old.service", "/home/dev/.zirbana/daemons/zirbana.tools.local.old.env"],
    vec![Change::Remove {
        name: "zirbana.tools.local.old".to_owned(),
        files: paths(&["/home/dev/.config/systemd/user/zirbana.tools.local.old.service", "/home/dev/.zirbana/daemons/zirbana.tools.local.old.env"]),
    }]
)]
#[case::environment_file_left_alone(LINUX_HOME, &["/home/dev/.zirbana/daemons/zirbana.tools.local.old.env"], vec![Change::Remove {
    name: "zirbana.tools.local.old".to_owned(),
    files: paths(&["/home/dev/.zirbana/daemons/zirbana.tools.local.old.env"]),
}])]
// The engine's own jobs share the shorter prefix and are never removed by it (DESIGN [240]).
#[case::own_colima_job(MAC_HOME, &["/Users/dev/Library/LaunchAgents/zirbana.colima.plist"], vec![])]
#[case::own_tend_job(MAC_HOME, &["/Users/dev/Library/LaunchAgents/zirbana.tend.plist"], vec![])]
#[case::own_tend_timer(LINUX_HOME, &["/home/dev/.config/systemd/user/zirbana.tend.timer", "/home/dev/.config/systemd/user/zirbana.tend.service"], vec![])]
#[case::another_backend(MAC_HOME, &["/Users/dev/Library/LaunchAgents/zirbana.shop.local.old.plist"], vec![])]
#[case::another_environment_of_its_backend(LINUX_HOME, &["/home/dev/.config/systemd/user/zirbana.tools.staging.old.service"], vec![])]
// A prefix ends at its dot: `local-two` and `tools-x` begin with the text of `local` and `tools` alone.
#[case::an_environment_whose_name_begins_with_its_own(MAC_HOME, &["/Users/dev/Library/LaunchAgents/zirbana.tools.local-two.old.plist"], vec![])]
#[case::a_backend_whose_name_begins_with_its_own(MAC_HOME, &["/Users/dev/Library/LaunchAgents/zirbana.tools-x.local.old.plist"], vec![])]
#[case::a_job_of_another_program(MAC_HOME, &["/Users/dev/Library/LaunchAgents/com.example.sync.plist"], vec![])]
// A file named the prefix and one extension names no daemon, and neither does a word after the prefix that is no name (DESIGN [240]).
#[case::file_named_its_prefix(MAC_HOME, &["/Users/dev/Library/LaunchAgents/zirbana.tools.local.plist"], vec![])]
#[case::word_that_is_no_name(MAC_HOME, &["/Users/dev/Library/LaunchAgents/zirbana.tools.local.Old.plist"], vec![])]
// A daemon's rotated logs leave with it, its name the first word after the prefix (DESIGN [236], [240]).
#[case::rotated_logs_of_an_unwanted_daemon(
    MAC_HOME,
    &["/Users/dev/Library/LaunchAgents/zirbana.tools.local.web.plist", "/Users/dev/.zirbana/logs/zirbana.tools.local.web.log", "/Users/dev/.zirbana/logs/zirbana.tools.local.web.log.3"],
    vec![Change::Remove {
        name: "zirbana.tools.local.web".to_owned(),
        files: paths(&[
            "/Users/dev/Library/LaunchAgents/zirbana.tools.local.web.plist",
            "/Users/dev/.zirbana/logs/zirbana.tools.local.web.log",
            "/Users/dev/.zirbana/logs/zirbana.tools.local.web.log.3",
        ]),
    }]
)]
fn held_file_of_its_own_prefix_no_row_wants_is_removed_and_every_other_is_left(#[case] home: &str, #[case] files: &[&str], #[case] want: Vec<Change>) -> Result<(), Failure> {
    let files = files.iter().map(|path| (*path, b"<held>".as_slice())).collect::<Vec<_>>();
    assert_eq!(plan(home, &[], &files, &[])?, want, "DESIGN 08.4[02], [240]: held {files:?}");
    Ok(())
}

#[test]
fn loaded_job_whose_file_is_gone_is_removed() -> Result<(), Failure> {
    let want = vec![Change::Remove { name: "zirbana.tools.local.web".to_owned(), files: BTreeSet::new() }];
    // DESIGN [431]: a name the supervisor lists as loaded that no row wants and no held file carries is unloaded.
    assert_eq!(plan(MAC_HOME, &[], &[], &["zirbana.tools.local.web"])?, want, "loaded `zirbana.tools.local.web`, nothing held");
    Ok(())
}

#[rstest]
// The engine's own jobs and other environments stay, whatever the supervisor lists (DESIGN [240]).
#[case::own_job(&["zirbana.colima", "zirbana.tend"])]
#[case::another_environment(&["zirbana.tools.staging.web"])]
#[case::name_past_a_daemon_s(&["zirbana.tools.local.web.service"])]
// A loaded name a row wants is that row's.
#[case::wanted(&["zirbana.tools.local.sync"])]
fn loaded_name_outside_the_prefix_or_wanted_is_no_removal(#[case] loaded: &[&str]) -> Result<(), Failure> {
    let daemon = daemon_of(&sync("")?, Os::Macos, "sync")?;
    let want = vec![Change::Unchanged { name: SYNC.to_owned() }];
    assert_eq!(plan(MAC_HOME, &[(daemon, Rendered::Launchd(PLIST.to_vec()), RUNNING_JOB)], &[(AGENT, PLIST)], loaded)?, want, "DESIGN [240], [431]: loaded {loaded:?}");
    Ok(())
}

#[test]
fn daemon_whose_scope_changed_removes_its_old_file_before_its_change() -> Result<(), Failure> {
    let daemon = daemon_of(&sync("")?, Os::Macos, "sync")?;
    let old = "/Library/LaunchDaemons/zirbana.tools.local.sync.plist";
    let want = vec![Change::Remove { name: SYNC.to_owned(), files: paths(&[old]) }, Change::Load { name: SYNC.to_owned(), files: held(&[(AGENT, PLIST)]) }];
    // DESIGN [430]: wanted under user scope, its file held under system scope.
    assert_eq!(plan(MAC_HOME, &[(daemon, Rendered::Launchd(PLIST.to_vec()), Status::Unloaded)], &[(old, PLIST)], &[])?, want, "held at {old}");
    Ok(())
}

#[test]
fn plan_of_no_daemon_and_no_file_is_empty() -> Result<(), Failure> {
    assert_eq!(plan(MAC_HOME, &[], &[], &[])?, vec![], "no row and nothing held");
    Ok(())
}

#[test]
fn every_daemon_and_every_file_of_its_prefix_takes_one_change_in_byte_order_of_names() -> Result<(), Failure> {
    // Rows written out of name order, so a plan in document order fails (rule [11] of `STANDARD.md` section 02).
    let document = local(
        r#"{"id":"daemon:sync","command":["/opt/sync/sync"]},
           {"id":"daemon:net","command":["/opt/net/net"]},
           {"id":"daemon:watch","command":["/opt/watch/watch"],"keep":{"start":"manual"}},
           {"id":"daemon:cache","command":["/opt/cache/cache"]}"#,
    )?;
    let mut jobs = BTreeMap::from([("sync", ("<sync>", RUNNING_JOB)), ("net", ("<net>", RUNNING_JOB)), ("watch", ("<watch>", Status::Unloaded)), ("cache", ("<cache>", Status::Unloaded))]);
    let wanted = resolved_daemons(&document, Os::Macos)?
        .into_iter()
        .map(|daemon| {
            let (bytes, status) = jobs.remove(daemon.id.name.as_ref()).ok_or_else(|| Failure::Unresolved(daemon.id.name.clone()))?;
            Ok::<_, Failure>((daemon, Rendered::Launchd(bytes.as_bytes().to_vec()), status))
        })
        .collect::<Result<Vec<_>, _>>()?;
    let agents = |name: &str| format!("/Users/dev/Library/LaunchAgents/zirbana.{name}.plist");
    let (sync, net, watch, cache, old) = (agents("tools.local.sync"), agents("tools.local.net"), agents("tools.local.watch"), agents("tools.local.cache"), agents("tools.local.old"));
    let (colima, shop) = (agents("colima"), agents("shop.local.sync"));
    let files = [(&sync, "<sync, edited>"), (&net, "<net>"), (&old, "<old>"), (&colima, "<colima>"), (&shop, "<shop>")].map(|(path, text)| (path.as_str(), text.as_bytes()));
    let want = vec![
        Change::Load { name: "zirbana.tools.local.cache".to_owned(), files: held(&[(cache.as_str(), b"<cache>")]) },
        Change::Unchanged { name: "zirbana.tools.local.net".to_owned() },
        Change::Remove { name: "zirbana.tools.local.old".to_owned(), files: paths(&[old.as_str()]) },
        Change::Reload { name: "zirbana.tools.local.sync".to_owned(), files: held(&[(sync.as_str(), b"<sync>")]) },
        Change::Write { name: "zirbana.tools.local.watch".to_owned(), files: held(&[(watch.as_str(), b"<watch>")]) },
    ];
    assert_eq!(plan(MAC_HOME, &wanted, &files, &[])?, want, "four rows of each kind, a stray file, and two files outside the prefix");
    Ok(())
}

// --- [FOLDER]

#[rstest]
#[case::user_scope_on_a_mac(Scope::User, MAC_HOME, Own::Folder, "/Users/dev/.zirbana")]
#[case::user_scope_on_linux(Scope::User, LINUX_HOME, Own::Folder, "/home/dev/.zirbana")]
#[case::system_scope_on_linux(Scope::System, LINUX_HOME, Own::Folder, "/var/lib/zirbana")]
#[case::system_scope_on_a_mac(Scope::System, MAC_HOME, Own::Folder, "/var/lib/zirbana")]
#[case::log_under_user_scope(Scope::User, LINUX_HOME, Own::Log { name: "zirbana.tools.local.sync" }, "/home/dev/.zirbana/logs/zirbana.tools.local.sync.log")]
#[case::log_under_system_scope(Scope::System, LINUX_HOME, Own::Log { name: "zirbana.tools.home.exporter" }, "/var/lib/zirbana/logs/zirbana.tools.home.exporter.log")]
#[case::environment_file_under_user_scope(Scope::User, LINUX_HOME, Own::Environment { name: "zirbana.tools.local.sync" }, "/home/dev/.zirbana/daemons/zirbana.tools.local.sync.env")]
#[case::environment_file_under_system_scope(Scope::System, LINUX_HOME, Own::Environment { name: "zirbana.tools.home.exporter" }, "/var/lib/zirbana/daemons/zirbana.tools.home.exporter.env")]
#[case::uploaded_binary_under_user_scope(Scope::User, MAC_HOME, Own::Upload { name: "zirbana.tools.local.sync", file: "syncd" }, "/Users/dev/.zirbana/daemons/zirbana.tools.local.sync/syncd")]
#[case::own_copy_under_system_scope(Scope::System, LINUX_HOME, Own::Engine { version: "1.4.2" }, "/var/lib/zirbana/engine/1.4.2/zirbana")]
#[case::deadline_under_user_scope(Scope::User, MAC_HOME, Own::Deadline { name: "zirbana.tools.local.search" }, "/Users/dev/.zirbana/deadlines/zirbana.tools.local.search")]
#[case::deadline_under_system_scope(Scope::System, LINUX_HOME, Own::Deadline { name: "zirbana.tools.home.search" }, "/var/lib/zirbana/deadlines/zirbana.tools.home.search")]
// The session process listens on `session/<engine version>.sock`, which `tend` tries for each version (DESIGN 12, [242], [252]).
#[case::session_socket_under_user_scope(Scope::User, MAC_HOME, Own::Session { version: "1.4.2" }, "/Users/dev/.zirbana/session/1.4.2.sock")]
fn engine_keeps_each_of_its_files_under_its_own_folder(#[case] scope: Scope, #[case] home: &str, #[case] own: Own<'_>, #[case] want: &str) {
    assert_eq!(kept(scope, Path::new(home), own), PathBuf::from(want), "DESIGN [205], [226], [236], [239], [241], [242]: home {home}, want {want}");
}

// --- [TIMER]

#[test]
fn tend_on_a_mac_is_a_calendar_agent_running_the_own_copy() -> Result<(), Failure> {
    /// The property list of `zirbana.tend` for engine 1.4.2 under `MAC_HOME`, written by hand in the form `plutil -convert xml1` writes: the own copy
    /// and `tend` (DESIGN 08.4[07], [241]), at minutes 0, 15, 30, and 45 (DESIGN 08.5, [250]), in both domains of a user (DESIGN [251]).
    const TEND_AGENT: &str = concat!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n",
        "<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n",
        "<plist version=\"1.0\">\n",
        "<dict>\n",
        "\t<key>Label</key>\n",
        "\t<string>zirbana.tend</string>\n",
        "\t<key>LimitLoadToSessionType</key>\n",
        "\t<array>\n",
        "\t\t<string>Aqua</string>\n",
        "\t\t<string>Background</string>\n",
        "\t</array>\n",
        "\t<key>ProgramArguments</key>\n",
        "\t<array>\n",
        "\t\t<string>/Users/dev/.zirbana/engine/1.4.2/zirbana</string>\n",
        "\t\t<string>tend</string>\n",
        "\t</array>\n",
        "\t<key>StartCalendarInterval</key>\n",
        "\t<array>\n",
        "\t\t<dict>\n\t\t\t<key>Minute</key>\n\t\t\t<integer>0</integer>\n\t\t</dict>\n",
        "\t\t<dict>\n\t\t\t<key>Minute</key>\n\t\t\t<integer>15</integer>\n\t\t</dict>\n",
        "\t\t<dict>\n\t\t\t<key>Minute</key>\n\t\t\t<integer>30</integer>\n\t\t</dict>\n",
        "\t\t<dict>\n\t\t\t<key>Minute</key>\n\t\t\t<integer>45</integer>\n\t\t</dict>\n",
        "\t</array>\n",
        "</dict>\n",
        "</plist>\n",
    );
    let files = timer(Os::Macos, Scope::User, Path::new(MAC_HOME), "1.4.2")?;
    let want = held(&[("/Users/dev/Library/LaunchAgents/zirbana.tend.plist", TEND_AGENT.as_bytes())]);
    assert_eq!(files, want, "DESIGN 08.5, [241], [250], [251]: engine 1.4.2 under {MAC_HOME}");
    Ok(())
}

/// A timer unit and the service it starts, as decision [250] states the timer, each compared as the lines of each section.
#[rstest]
#[case::user_timer_of_a_linux_computer(Scope::User, LINUX_HOME, "/home/dev/.config/systemd/user", "[Service]\nType=oneshot\nExecStart=/home/dev/.zirbana/engine/1.4.2/zirbana tend\n")]
// A machine's baseline holds a system timer (DESIGN [251]), its own copy in `/var/lib/zirbana` (DESIGN [205]).
#[case::system_timer_of_a_machine(Scope::System, LINUX_HOME, "/etc/systemd/system", "[Service]\nType=oneshot\nExecStart=/var/lib/zirbana/engine/1.4.2/zirbana tend\n")]
// A home past the characters a unit writes bare is quoted as any argument is (DESIGN [384]).
#[case::home_needing_quotes(Scope::User, "/home/d ev", "/home/d ev/.config/systemd/user", "[Service]\nType=oneshot\nExecStart=\"/home/d ev/.zirbana/engine/1.4.2/zirbana\" tend\n")]
fn tend_on_linux_is_a_persistent_timer_running_the_own_copy(#[case] scope: Scope, #[case] home: &str, #[case] folder: &str, #[case] service: &str) -> Result<(), Failure> {
    let files = timer(Os::Linux, scope, Path::new(home), "1.4.2")?;
    let read = |name: &str| files.get(&Path::new(folder).join(name)).map(|bytes| sections(&String::from_utf8_lossy(bytes)));
    assert_eq!(files.len(), 2, "a timer and its service under {folder}: {files:?}");
    assert_eq!(read("zirbana.tend.timer"), Some(sections("[Timer]\nOnCalendar=*:0/15\nPersistent=true\n\n[Install]\nWantedBy=timers.target\n")), "DESIGN 08.5, [250]");
    assert_eq!(read("zirbana.tend.service"), Some(sections(service)), "DESIGN 08.4[07], [241]: engine 1.4.2 under {home}");
    Ok(())
}

// --- [LIFETIME]

/// A renewal moves a deadline to the later of itself and now plus the stated time, written only when that moves it by more than 5% of that time (decision 227).
/// Ten seconds' 5% is 500 milliseconds, 21 nanoseconds' is 1.05, and 200 days', past 2^53 nanoseconds, is 10 days.
#[rstest]
#[case::now_plus_time_before_the_deadline("2026-11-24T10:00:00Z", "2026-11-24T08:00:00Z", 1.hour(), _)]
#[case::now_plus_time_at_the_deadline("2026-11-24T10:00:00Z", "2026-11-24T09:00:00Z", 1.hour(), _)]
#[case::ten_seconds_moved_by_exactly_five_percent("2026-11-24T10:00:10Z", "2026-11-24T10:00:00.500Z", 10.seconds(), _)]
#[case::ten_seconds_moved_by_a_nanosecond_more("2026-11-24T10:00:10Z", "2026-11-24T10:00:00.500000001Z", 10.seconds(), "2026-11-24T10:00:10.500000001Z")]
#[case::one_nanosecond_moved_by_one_nanosecond("2026-11-24T10:00:00Z", "2026-11-24T10:00:00Z", 1.nanosecond(), "2026-11-24T10:00:00.000000001Z")]
#[case::twenty_one_nanoseconds_moved_by_one("2026-11-24T10:00:00.000000021Z", "2026-11-24T10:00:00.000000001Z", 21.nanoseconds(), _)]
#[case::twenty_one_nanoseconds_moved_by_two("2026-11-24T10:00:00.000000021Z", "2026-11-24T10:00:00.000000002Z", 21.nanoseconds(), "2026-11-24T10:00:00.000000023Z")]
#[case::already_past_the_deadline("2026-11-24T10:00:00Z", "2026-11-24T10:30:00Z", 1.hour(), "2026-11-24T11:30:00Z")]
#[case::two_hundred_days_moved_by_exactly_five_percent("2027-06-12T00:00:00Z", "2026-12-04T00:00:00Z", 200.days(), _)]
#[case::two_hundred_days_moved_by_a_nanosecond_more("2027-06-12T00:00:00Z", "2026-12-04T00:00:00.000000001Z", 200.days(), "2027-06-22T00:00:00.000000001Z")]
fn renewal_moves_a_deadline_only_by_more_than_five_percent_of_its_time(
    #[case] deadline: Timestamp,
    #[case] now: Timestamp,
    #[case] time: Span,
    #[case(opt)] want: Option<Timestamp>,
) -> Result<(), Failure> {
    assert_eq!(renewed(deadline, now, Duration::try_from(time)?)?, want, "deadline {deadline}, now {now}, time {time}");
    Ok(())
}

#[test]
fn renewal_reaches_the_last_instant_and_fails_a_nanosecond_past_it() -> Result<(), Failure> {
    let (deadline, time) = (Timestamp::MAX.checked_sub(SignedDuration::from_secs(10))?, Duration::try_from(2.seconds())?);
    let last = Timestamp::MAX.checked_sub(SignedDuration::from_secs(2))?;
    assert_eq!(renewed(deadline, last, time)?, Some(Timestamp::MAX), "DESIGN [227]: 2 seconds after {last}, 10 past the deadline");
    assert_eq!(renewed(deadline, last.checked_add(SignedDuration::from_nanos(1))?, time).ok(), None, "DESIGN [227]: a nanosecond later");
    Ok(())
}

#[rstest]
#[case::no_bytes_yet(r#"{"deadline":"2026-11-26T10:00:00Z","received":0}"#, Record { deadline: Timestamp::constant(1_795_687_200, 0), received: 0 })]
// `u64::MAX` bytes, the counter Docker's `rx_bytes` holds.
#[case::most_bytes(r#"{"deadline":"2027-01-01T00:00:00Z","received":18446744073709551615}"#, Record { deadline: Timestamp::constant(1_798_761_600, 0), received: u64::MAX })]
fn deadline_file_holds_the_deadline_and_the_bytes_received(#[case] file: &str, #[case] want: Record) -> Result<(), Failure> {
    assert_eq!(serde_path_to_error::deserialize::<_, Record>(&mut serde_json::Deserializer::from_str(file))?, want, "DESIGN [226], the plan's 04.7[02]: {file}");
    Ok(())
}

/// A listed container renewed by `activity` whose `zirbana.time` label holds this text (decision 212).
fn summary(time: &str) -> ContainerSummary {
    let labels = [("zirbana.lifetime", "expiring"), ("zirbana.renew", "activity"), ("zirbana.time", time)].map(|(key, value)| (key.to_owned(), value.to_owned()));
    ContainerSummary { names: Some(vec!["/zirbana.tools.local.search".to_owned()]), labels: Some(labels.into_iter().collect()), ..ContainerSummary::default() }
}

/// A one-shot `stats` of a container: no networks, or each network with the bytes it received and sent.
fn stats(networks: Option<&[(&str, u64, u64)]>) -> ContainerStatsResponse {
    let networks = networks.map(|networks| {
        networks.iter().map(|(name, received, sent)| ((*name).to_owned(), ContainerNetworkStats { rx_bytes: Some(*received), tx_bytes: Some(*sent), ..ContainerNetworkStats::default() })).collect()
    });
    ContainerStatsResponse { networks, ..ContainerStatsResponse::default() }
}

/// A deadline file of 2026-11-24T10:00:00Z, written when the container had received 1000 bytes, of a container renewed by one hour, whose label's
/// deadline of 2026-11-26T10:00:00Z the file's replaces.
#[rstest]
// A container with no network is never renewed by traffic, its networks absent or empty (the plan's 04.7[03]).
#[case::networks_absent(None, "2026-11-24T09:30:00Z", None)]
#[case::networks_empty(Some(&[][..]), "2026-11-24T09:30:00Z", None)]
#[case::bytes_unchanged(Some(&[("zirbana.tools.local", 1000, 50)][..]), "2026-11-24T09:30:00Z", None)]
// The bytes of every network are summed: 600 and 400 are the 1000 of the record (DESIGN [228]).
#[case::bytes_unchanged_across_two_networks(Some(&[("zirbana.tools.local", 600, 50), ("bridge", 400, 50)][..]), "2026-11-24T09:30:00Z", None)]
// Sent bytes renew nothing, since a container that polls out would renew itself (DESIGN [228]).
#[case::sent_bytes_alone_changed(Some(&[("zirbana.tools.local", 1000, 99_999)][..]), "2026-11-24T09:30:00Z", None)]
// One packet of 70 bytes reached an idle container on a bridge every few minutes (`research/this-computer.md` 04[21]).
#[case::an_idle_packet(Some(&[("zirbana.tools.local", 1070, 50)][..]), "2026-11-24T09:30:00Z", None)]
// "more than 16 KiB" above the record (DESIGN [228]): 16384 bytes above is none, and one byte past it renews.
#[case::at_the_floor(Some(&[("zirbana.tools.local", 17_384, 50)][..]), "2026-11-24T09:30:00Z", None)]
#[case::a_byte_past_the_floor(Some(&[("zirbana.tools.local", 17_385, 50)][..]), "2026-11-24T09:30:00Z", Some(("2026-11-24T10:30:00Z", 17_385)))]
#[case::past_the_floor_across_two_networks(Some(&[("zirbana.tools.local", 10_000, 50), ("bridge", 7_385, 50)][..]), "2026-11-24T09:30:00Z", Some(("2026-11-24T10:30:00Z", 17_385)))]
// A restart starts the counters again, so a lower count is a new baseline that renews nothing (DESIGN [228]).
#[case::fewer_bytes(Some(&[("zirbana.tools.local", 200, 50)][..]), "2026-11-24T09:30:00Z", Some(("2026-11-24T10:00:00Z", 200)))]
// Now plus an hour is the deadline itself, which `renewed` writes nothing for (DESIGN [227]).
#[case::past_the_floor_while_the_deadline_is_an_hour_away(Some(&[("zirbana.tools.local", 17_385, 50)][..]), "2026-11-24T09:00:00Z", None)]
fn traffic_renews_a_deadline_when_the_bytes_received_pass_the_floor(#[case] networks: Option<&[(&str, u64, u64)]>, #[case] now: Timestamp, #[case] want: Option<(&str, u64)>) -> Result<(), Failure> {
    let record = Record { deadline: "2026-11-24T10:00:00Z".parse()?, received: 1000 };
    let want = want.map(|(deadline, received)| deadline.parse().map(|deadline| Record { deadline, received })).transpose()?;
    let label = "2026-11-26T10:00:00Z".parse()?;
    assert_eq!(renewal(Some(&record), label, &summary("1h"), &stats(networks), now)?, want, "DESIGN [227], [228]: networks {networks:?}, now {now}");
    Ok(())
}

#[rstest]
// A first sweep records the label's deadline and the bytes its interface took as it came up, and renews nothing (DESIGN [228]).
#[case::bytes_of_an_interface_come_up(1432)]
#[case::bytes_past_any_floor(99_999)]
fn first_sweep_records_the_labels_deadline_and_renews_nothing(#[case] received: u64) -> Result<(), Failure> {
    let label: Timestamp = "2026-11-24T10:00:00Z".parse()?;
    let observed = renewal(None, label, &summary("1h"), &stats(Some(&[("zirbana.tools.local", received, 50)])), "2026-11-24T09:30:00Z".parse()?)?;
    assert_eq!(observed, Some(Record { deadline: label, received }), "DESIGN [228]: no deadline file, {received} bytes");
    Ok(())
}

#[test]
fn renewal_reads_its_time_from_the_label() -> Result<(), Failure> {
    let (record, label, now) = (Record { deadline: "2026-11-24T10:00:00Z".parse()?, received: 1000 }, "2026-11-26T10:00:00Z".parse()?, "2026-11-24T09:30:00Z".parse()?);
    let traffic = stats(Some(&[("zirbana.tools.local", 17_385, 50)]));
    // DESIGN [212], [227]: now plus the label's hour and a half.
    let want = Record { deadline: "2026-11-24T11:00:00Z".parse()?, received: 17_385 };
    assert_eq!(renewal(Some(&record), label, &summary("1h 30m"), &traffic, now)?, Some(want), "`zirbana.time` of `1h 30m`");
    assert_matches!(renewal(Some(&record), label, &summary("soon"), &traffic, now), Err(RenewalError::Jiff(_)), "`zirbana.time` of `soon`");
    Ok(())
}

// --- [PROPERTIES]

proptest! {
    /// A job that prints a process id is running as that process, whatever its last run returned and in either order of the two keys (decision 233).
    #[test]
    fn job_with_a_process_id_is_running_whatever_its_last_run_returned(pid in any::<NonZero<u32>>(), last in 0_u32..=65_535, pid_first in any::<bool>()) {
        prop_assert!(RESTARTED.contains("\t\"LastExitStatus\" = 512;\n\t\"PID\" = 71692;\n"), "the copied text holds a wait status, then a process id");
        let pair = if pid_first { format!("\t\"PID\" = {pid};\n\t\"LastExitStatus\" = {last};\n") } else { format!("\t\"LastExitStatus\" = {last};\n\t\"PID\" = {pid};\n") };
        let output = RESTARTED.replace("\t\"LastExitStatus\" = 512;\n\t\"PID\" = 71692;\n", &pair);
        prop_assert_eq!(status("zirbana.test.restarted", 0, &output)?, Status::Running { pid }, "output: {}", output);
    }

    /// A renewal writes now plus the stated time exactly when that lies past the deadline by more than 5% of the time, and a renewal of that written
    /// deadline at the same instant writes nothing (decision 227).
    ///
    /// A deadline is drawn as its second and nanosecond from 1938 to 2033, a stated time in nanoseconds below a second, up to 30 days, or between 200
    /// and 400 days past 2^53 nanoseconds, and how far now plus that time lies past the deadline so each band of the decision is reached: not later,
    /// later by up to 5%, within 10 nanoseconds of 5%, past 5%, and past the whole time.
    #[test]
    fn renewal_writes_now_plus_its_time_or_nothing(
        (second, nanosecond, nanoseconds, moved) in (
            -1_000_000_000_i64..=2_000_000_000,
            0_i32..1_000_000_000,
            prop_oneof![1_i128..=999_999_999, 1_000_000_000_i128..=2_592_000_000_000_000, 17_280_000_000_000_000_i128..=34_560_000_000_000_000],
        )
            .prop_flat_map(|(second, nanosecond, time)| {
                let twentieth = time / 20;
                prop_oneof![-time..=0, 0..=twentieth, (twentieth - 10).max(-time)..=twentieth + 10, twentieth + 1..=time.max(twentieth + 1), time + 1..=time * 2]
                    .prop_map(move |moved| (second, nanosecond, time, moved))
            }),
    ) {
        let deadline = Timestamp::new(second, nanosecond)?;
        let span = SignedDuration::from_nanos_i128(nanoseconds);
        let later = deadline.checked_add(SignedDuration::from_nanos_i128(moved))?;
        let (now, time) = (later.checked_sub(span)?, Duration::try_from(Span::try_from(span)?)?);
        let want = (moved * 20 > nanoseconds).then_some(later);
        prop_assert_eq!(renewed(deadline, now, time)?, want, "deadline {}, now {}, time {}ns", deadline, now, nanoseconds);
        prop_assert_eq!(renewed(later, now, time)?, None, "a second renewal of {} at {} for {}ns", later, now, nanoseconds);
    }

    /// Every wanted daemon and every name under the prefix that a held file alone carries take one change each, a load for an unloaded daemon and a
    /// removal for a held name, in byte order of names, and a held name outside the prefix takes none (rule 11 of `STANDARD.md` section 02,
    /// decisions 235 and 240).
    #[test]
    fn plan_names_each_wanted_and_each_stray_name_once_in_order(
        wanted in btree_set("[a-z][a-z0-9]{0,5}", 0..5),
        stray in btree_set("[a-z][a-z0-9]{0,5}", 0..5),
        foreign in btree_set("[a-z][a-z0-9]{0,5}", 0..3),
    ) {
        let rows = wanted.iter().map(|name| format!(r#"{{"id":"daemon:{name}","command":["/opt/{name}"]}}"#)).collect::<Vec<_>>().join(",");
        let daemons = resolved_daemons(&local(&rows)?, Os::Macos)?;
        let jobs = daemons.into_iter().map(|daemon| (daemon, Rendered::Launchd(b"<wanted>".to_vec()), Status::Unloaded)).collect::<Vec<_>>();
        let agent = |name: &str| format!("/Users/dev/Library/LaunchAgents/zirbana.{name}.plist");
        let files = stray.iter().map(|name| agent(&format!("tools.local.{name}"))).chain(foreign.iter().map(|name| agent(&format!("shop.local.{name}")))).collect::<Vec<_>>();
        let held_files = files.iter().map(|path| (path.as_str(), b"<held>".as_slice())).collect::<Vec<_>>();
        let changes = plan(MAC_HOME, &jobs, &held_files, &[])?;
        // The reference: a union of two sets, each name of it a load where a row wants it and a removal otherwise, and no change of another kind.
        let want = wanted.union(&stray).map(|name| Some((format!("zirbana.tools.local.{name}"), wanted.contains(name)))).collect::<Vec<_>>();
        let got = changes.iter().map(|change| match change {
            Change::Load { name, files: _ } => Some((name.clone(), true)),
            Change::Remove { name, files: _ } => Some((name.clone(), false)),
            Change::Reload { name: _, files: _ } | Change::Write { name: _, files: _ } | Change::Unchanged { name: _ } => None,
        }).collect::<Vec<_>>();
        prop_assert_eq!(got, want, "wanted {:?}, stray {:?}, foreign {:?}", wanted, stray, foreign);
    }
}
