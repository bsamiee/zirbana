//! The pure half of the supervisor driver: the files launchd and systemd read of a daemon `resolved` gives, the status `launchctl list` and
//! `systemctl show` print, the plan of a host's daemons against the files and jobs a driver read, the folder the engine keeps its own files in,
//! and the files of the `tend` timer.
//!
//! Written from `DESIGN.md` sections 08.2 to 08.5, decisions 205, 230 to 241, 250, 251, 382 to 386, 391, 405, 421, 430, and 431 of its section
//! 16, rule 11 of `STANDARD.md` section 02, and `SHAPE.md` section 03.4. The interface these tests call, in `zirbana_planner::supervisor`, with no
//! file read or written, no job loaded, no command run, and no clock read:
//! - `files(os, prefix, daemon, home)`: every file a supervisor reads of a resolved daemon named `prefix` and its id, by path, with its bytes, the
//!   prefix being `prefixed(backend, environment)` for a daemon of `local` and `OWN` for a job of the engine's own: a property
//!   list on a Mac, in the engine's `daemons` folder for a `'manual'` daemon, and a unit beside its environment file on Linux
//! - `status(os, name, exit, output)`: the `Status` that `launchctl list <label>` or `systemctl show <unit>` printed with that exit code, or an
//!   error naming the command, exit, and output
//! - `planned(os, prefix, home, wanted, held, loaded)`: each `Change` of each daemon's name, its scope and its `Act`, from the
//!   wanted daemons against each file the driver read with its bytes and the status of each job a supervisor lists, by name and scope
//! - `kept(scope, home, own)`: where the engine keeps one of its own files
//! - `timer(os, scope, home, version)`: every file of the `tend` timer by path, with its bytes
//!
//! Both writers write what the resolver leaves to the host where a daemon states none: a default `PATH`, the engine's folder as its folder, and
//! no user (decision 391), and `command` as given. A property list and a golden unit are compared byte for byte, keys in byte order as
//! `plutil -convert xml1` writes them (decision 230), and a unit of a row is compared as the lines of each section in one order, since no line
//! orders directives.
//!
//! What each change is, by the bytes on disk and the status of the job (decisions 233, 235, 405, 430, and 431):
//! - A daemon's bytes differ where any file its supervisor reads is absent from `held` or holds other bytes, and its job is loaded where its
//!   status in its own scope is anything but `Status::Unloaded` and no removal of that scope came before its change
//! - `Load`: not `'manual'`, its job unloaded, whatever its bytes; `Reload`: its job loaded and its bytes differing, whatever its start; `Write`:
//!   `'manual'`, unloaded, and differing; `Unchanged` otherwise
//! - `Remove`: in each scope where a name under the prefix holds a file or a listed job and no wanted daemon of that name runs, and in a wanted
//!   daemon's own scope for a held file at a path its files lack, first; on systemd it removes the link of `enable` too
//! - Changes of names in byte order of names
//!
//! What each program is, by where it comes from (decisions 232, 383, 419, and 441), through `located(daemons, found)`, which takes the first
//! file of each unqualified program along its supervisor's `PATH` that the driver found its scope runs, by that scope and the program's name:
//! - One from `/` is written as stated, and an unqualified one present on its host as the path `found` holds for it
//! - An unqualified one `found` lacks for the daemon's own scope is refused as `Unresolved`, naming the daemon, the program, and `local`, every
//!   refusal of one pass at once
//! - One whose `binary` uploads a file is that file in the engine's `daemons` folder of its scope, `daemons/<name>/<file>` of decision 239
//!
//! `disabled(printed, label)` reads what `launchctl print-disabled <domain>` printed: whether launchd's database of overrides holds the label
//! as disabled, which refuses its `bootstrap` until an `enable` (section 08.2 row 01).
//!
//! Owed elsewhere, and tested nowhere here: a program that differs from its uploaded file's name (decision 383), in `tests/src/resolver.rs`,
//! the agent `zirbana.lima` (decision 209), in `tests/src/guest.rs`, and an uploaded binary and the own copy as changes of the plan (decision 241).

use core::num::NonZero;
use core::{assert_matches, iter};
use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::io;
use std::os::unix::ffi::OsStrExt as _;
use std::path::{Path, PathBuf};
use std::string::FromUtf8Error;

use jiff::ToSpan as _;
use nonempty_collections::NEVec;
use rstest::rstest;
use zirbana_document::{CommandLine, Daemon, Document, DocumentError, Program, Scope};
use zirbana_planner::folder::{Own, kept};
use zirbana_planner::supervisor::{Act, Change, ParseStatusError, Status, disabled, files, located, planned, prefixed, status, timer};
use zirbana_resolver::{Keep, Resources, resolved};
use zirbana_types::{Duration, Kind, Name, Os, Ready, Refusal, Subject, TcpProbe};

use crate::document::golden;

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
    #[error("{0} files rendered")]
    Count(usize),
    #[error("fragment `{fragment}` found {found} times")]
    Fragment { fragment: String, found: usize },
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error(transparent)]
    Text(#[from] FromUtf8Error),
    #[error(transparent)]
    Status(#[from] ParseStatusError),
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

/// A document of backend `tools` whose `local` holds these daemons, decoded.
fn local(daemons: &str) -> Result<Document, DocumentError> { golden(&format!(r#"{{"schema":"<version>","backend":"tools","local":{{"daemons":[{daemons}]}}}}"#)) }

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

/// Every file of the daemon `name` of a document in an environment on a system, rendered under a home, as text in byte order of paths.
fn texts(document: &Document, system: Os, name: &str, environment: &str, home: &str) -> Result<Vec<(PathBuf, String)>, Failure> {
    let daemon = daemon_of(document, system, name)?;
    files(system, &prefixed(&document.backend, &Name::try_new(environment)?), &daemon, Path::new(home))?.into_iter().map(|(path, bytes)| Ok((path, String::from_utf8(bytes)?))).collect()
}

/// The property list of the daemon `sync` of a document in `local`, on a Mac whose user's home is `MAC_HOME`, as text.
fn plist_of(document: &Document) -> Result<String, Failure> {
    match <[_; 1]>::try_from(texts(document, Os::Macos, "sync", "local", MAC_HOME)?) {
        Ok([(_, plist)]) => Ok(plist),
        Err(files) => Err(Failure::Count(files.len())),
    }
}

/// The unit and the environment file of the daemon `sync` of a document in `local`, on Linux whose user's home is `LINUX_HOME`, as text.
fn unit_of(document: &Document) -> Result<[String; 2], Failure> {
    match <[_; 2]>::try_from(texts(document, Os::Linux, "sync", "local", LINUX_HOME)?) {
        Ok([(_, service), (_, environment)]) => Ok([service, environment]),
        Err(files) => Err(Failure::Count(files.len())),
    }
}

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

/// Each golden folder's document renders the property list beside it.
#[rstest]
fn golden_document_renders_its_golden_property_list(#[files("fixtures/daemon-*/launchd.plist")] plist: PathBuf) -> Result<(), Failure> {
    let document = golden(&fs_err::read_to_string(plist.with_file_name("document.json"))?)?;
    assert_eq!(plist_of(&document)?, fs_err::read_to_string(&plist)?, "property list {}", plist.display());
    Ok(())
}

/// Each golden folder's document renders the unit and the environment file beside it.
#[rstest]
fn golden_document_renders_its_golden_unit_and_environment_file(#[files("fixtures/daemon-*/systemd.service")] service: PathBuf) -> Result<(), Failure> {
    let document = golden(&fs_err::read_to_string(service.with_file_name("document.json"))?)?;
    let want = [fs_err::read_to_string(&service)?, fs_err::read_to_string(service.with_file_name("systemd.env"))?];
    assert_eq!(unit_of(&document)?, want, "unit {} and its environment file", service.display());
    Ok(())
}

// --- [LAUNCHD]

#[rstest]
// A manual start is a place, the engine's `daemons` folder, and its file is every other start's (DESIGN 08.2[01]).
#[case::manual_start(r#","keep":{"start":"manual"}"#, &[])]
// A daemon restarts on failure by default, `KeepAlive` of `SuccessfulExit` false (DESIGN 08.2[02]).
#[case::never_restarts(r#","keep":{"restart":"never"}"#, &[("\t<key>KeepAlive</key>\n\t<dict>\n\t\t<key>SuccessfulExit</key>\n\t\t<false/>\n\t</dict>\n", "")])]
#[case::always_restarts(r#","keep":{"restart":"always"}"#, &[("<dict>\n\t\t<key>SuccessfulExit</key>\n\t\t<false/>\n\t</dict>", "<true/>")])]
// The engine probes a daemon under launchd, and no key states a probe (DESIGN 08.2[04]).
#[case::ready_on_a_command(r#","keep":{"ready":{"exec":["/opt/sync/sync","--check"]}}"#, &[])]
// launchd sends `TERM` then `KILL` alone, and no key states a signal (DESIGN 08.2[05]).
#[case::stop_signal_stated(r#","keep":{"stop":{"signal":"TERM"}}"#, &[])]
// `stop.within` in whole seconds rounded up (DESIGN [220]), as `tests/src/local.rs` reads each boundary of it.
#[case::stop_within_a_second_and_a_nanosecond(r#","keep":{"stop":{"within":"1s 1ns"}}"#, &[("<integer>10</integer>", "<integer>2</integer>")])]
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
// The limit `tend` rotates the log past, in bytes, as the integer key `ZirbanaLogsMaxSize`, 50 MB where none is stated (DESIGN 08.3[09], [485]).
#[case::logs_at_a_stated_size(r#","logs":{"maxSize":"1GiB"}"#, &[("<integer>50000000</integer>", "<integer>1073741824</integer>")])]
// A size past `i64::MAX` bytes is written whole, as no integer of `plutil`'s holds it and no reader but `tend` reads the key.
#[case::logs_at_the_largest_size(r#","logs":{"maxSize":"18446744073709551615"}"#, &[("<integer>50000000</integer>", "<integer>18446744073709551615</integer>")])]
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
// An empty argument is an item of its own (DESIGN [230]).
#[case::empty_argument(r#"["/opt/sync/sync",""]"#, "\t\t<string>/opt/sync/sync</string>\n\t\t<string></string>\n")]
#[case::argument_with_markup(r#"["/opt/sync/sync","a&b<c>"]"#, "\t\t<string>/opt/sync/sync</string>\n\t\t<string>a&amp;b&lt;c&gt;</string>\n")]
fn command_becomes_program_arguments_in_its_order(#[case] command: &str, #[case] arguments: &str) -> Result<(), Failure> {
    let document = local(&format!(r#"{{"id":"daemon:sync","command":{command}}}"#))?;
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
    let path = PathBuf::from("/Users/ops/Library/LaunchAgents/zirbana.search-tools.home.indexer.plist");
    assert_eq!(texts(&document, Os::Macos, "indexer", "home", "/Users/ops")?, vec![(path, want)], "DESIGN 08.4[01], 08.3[03], [236]: search-tools, home, indexer, /Users/ops");
    Ok(())
}

// --- [SYSTEMD]

#[rstest]
// A manual unit has no `[Install]` section, so `reenable` leaves it linked under no target (DESIGN 08.2[01], [405]).
#[case::manual_start(r#","keep":{"start":"manual"}"#, &[("\n[Install]\nWantedBy=default.target\n", "")])]
#[case::never_restarts(r#","keep":{"restart":"never"}"#, &[("Restart=on-failure", "Restart=no")])]
#[case::always_restarts(r#","keep":{"restart":"always"}"#, &[("Restart=on-failure", "Restart=always")])]
#[case::one_attempt(r#","keep":{"attempts":1}"#, &[("StartLimitIntervalSec=0", "StartLimitBurst=1\nStartLimitIntervalSec=infinity")])]
// `u32::MAX` attempts, past `i32::MAX`.
#[case::most_attempts(r#","keep":{"attempts":4294967295}"#, &[("StartLimitIntervalSec=0", "StartLimitBurst=4294967295\nStartLimitIntervalSec=infinity")])]
// A notice waits the 60 seconds every probe waits unless `within` states another (DESIGN 08.2[04]), where systemd's own wait is 90.
#[case::ready_on_notice(r#","keep":{"ready":"notify"}"#, &[("Type=exec", "Type=notify\nTimeoutStartSec=60")])]
#[case::ready_on_a_port(r#","keep":{"ready":{"tcp":9100,"within":"30s"}}"#, &[])]
#[case::ready_on_a_path(r#","keep":{"ready":{"http":":9100/metrics"}}"#, &[])]
#[case::ready_on_a_command(r#","keep":{"ready":{"exec":["/opt/sync/sync","--check"]}}"#, &[])]
// `stop.within` in whole seconds rounded up (DESIGN [220]), as `tests/src/local.rs` reads each boundary of it.
#[case::stop_within_a_second_and_a_nanosecond(r#","keep":{"stop":{"within":"1s 1ns"}}"#, &[("TimeoutStopSec=10", "TimeoutStopSec=2")])]
// 8 GiB is 8 × 1024³ bytes, past `u32::MAX`, and 100 MB is 100 × 1000² bytes, where systemd's own `M` is 1024² (DESIGN [382]).
#[case::memory_past_four_gibibytes(r#","limits":{"memory":"8GiB"}"#, &[("Type=exec", "Type=exec\nMemoryMax=8589934592")])]
#[case::memory_in_decimal_units(r#","limits":{"memory":"100 MB"}"#, &[("Type=exec", "Type=exec\nMemoryMax=100000000")])]
#[case::one_processor(r#","limits":{"cpus":1}"#, &[("Type=exec", "Type=exec\nCPUQuota=100%")])]
// 1000 processors at 100% each is 100000%, past `u16::MAX`.
#[case::a_thousand_processors(r#","limits":{"cpus":1000}"#, &[("Type=exec", "Type=exec\nCPUQuota=100000%")])]
#[case::one_open_file(r#","limits":{"files":1}"#, &[("Type=exec", "Type=exec\nLimitNOFILE=1")])]
#[case::most_open_files(r#","limits":{"files":4294967295}"#, &[("Type=exec", "Type=exec\nLimitNOFILE=4294967295")])]
#[case::folder_stated(r#","cwd":"/srv/sync""#, &[("WorkingDirectory=/home/dev/.zirbana", "WorkingDirectory=/srv/sync")])]
// systemd expands specifiers in a path, so `%` is doubled, and the rest of the path is written as stated.
#[case::folder_with_a_percent_and_a_space(r#","cwd":"/srv/100% \"done\"""#, &[("WorkingDirectory=/home/dev/.zirbana", "WorkingDirectory=/srv/100%% \"done\"")])]
// The limit `tend` rotates the log past, in bytes, as `LogsMaxSize=` of a section `[X-Zirbana]`, which systemd ignores, 50 MB where none is stated
// (DESIGN 08.3[09], [485]).
#[case::logs_at_a_stated_size(r#","logs":{"maxSize":"1GiB"}"#, &[("LogsMaxSize=50000000", "LogsMaxSize=1073741824")])]
fn each_daemon_field_becomes_its_systemd_directive(#[case] fields: &str, #[case] edits: &[(&str, &str)]) -> Result<(), Failure> {
    let [service, environment] = unit_of(&sync(fields)?)?;
    assert_eq!(sections(&service), sections(&edited(LINUX_BARE, edits)?), "unit of the daemon `sync` with fields: {fields}");
    assert_eq!(environment, LINUX_BARE_ENVIRONMENT, "environment file of the daemon `sync` with fields: {fields}");
    Ok(())
}

/// Every stated signal is written, `TERM` among them, though it is systemd's own default (decision 382).
#[rstest]
fn every_signal_becomes_the_kill_signal_of_its_unit(#[values("HUP", "INT", "QUIT", "KILL", "USR1", "USR2", "TERM", "WINCH")] signal: &str) -> Result<(), Failure> {
    let fields = format!(r#","keep":{{"stop":{{"signal":"{signal}"}}}}"#);
    let line = format!("Type=exec\nKillSignal=SIG{signal}");
    let [service, _] = unit_of(&sync(&fields)?)?;
    assert_eq!(sections(&service), sections(&edited(LINUX_BARE, &[("Type=exec", line.as_str())])?), "unit of the daemon `sync` with fields: {fields}");
    Ok(())
}

#[rstest]
#[case::one_variable(r#","env":{"LOG":"warn"}"#, &[("PATH=", "LOG=warn\nPATH=")])]
#[case::variable_of_empty_value(r#","env":{"MODE":""}"#, &[("PATH=", "MODE=\nPATH=")])]
#[case::two_variables(r#","env":{"QUERY":"text","LOG":"warn"}"#, &[("PATH=", "LOG=warn\nPATH="), ("bin\n", "bin\nQUERY=text\n")])]
// A value of `A-Z a-z 0-9 _ . / : @ + , = -` alone is bare, any other in double quotes with `\` and `"` escaped and `$` and `%` as written (DESIGN
// [384]), each character outside that set quoting a value alone.
#[case::value_of_safe_characters(r#","env":{"ADDR":"AZaz09_./:@+,=-"}"#, &[("PATH=", "ADDR=AZaz09_./:@+,=-\nPATH=")])]
#[case::value_with_a_space(r#","env":{"Q":"two words"}"#, &[("bin\n", "bin\nQ=\"two words\"\n")])]
#[case::value_with_a_double_quote(r#","env":{"Q":"say\"hi\""}"#, &[("bin\n", concat!("bin\n", r#"Q="say\"hi\"""#, "\n"))])]
#[case::value_with_a_backslash(r#","env":{"Q":"a\\b"}"#, &[("bin\n", concat!("bin\n", r#"Q="a\\b""#, "\n"))])]
// systemd keeps a line break and a carriage return inside double quotes as they are, where `\n` there is two characters (a run on systemd 255
// and 262: `/proc/<pid>/environ` of `A="x<LF>y<CR>z"` held `x<LF>y<CR>z`).
#[case::value_with_a_line_break_and_a_carriage_return(r#","env":{"Q":"x\ny\rz"}"#, &[("bin\n", "bin\nQ=\"x\ny\rz\"\n")])]
#[case::value_with_a_dollar(r#","env":{"Q":"$HOME"}"#, &[("bin\n", "bin\nQ=\"$HOME\"\n")])]
#[case::value_with_a_percent(r#","env":{"Q":"100%"}"#, &[("bin\n", "bin\nQ=\"100%\"\n")])]
#[case::value_with_a_single_quote(r#","env":{"Q":"it's"}"#, &[("bin\n", "bin\nQ=\"it's\"\n")])]
#[case::value_past_ascii(r#","env":{"Q":"café"}"#, &[("bin\n", "bin\nQ=\"café\"\n")])]
#[case::stated_path_replaces_the_default(r#","env":{"PATH":"/opt/bin"}"#, &[("PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin", "PATH=/opt/bin")])]
#[case::stated_path_needing_quotes(r#","env":{"PATH":"/opt/my bin:/usr/bin"}"#, &[("PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin", "PATH=\"/opt/my bin:/usr/bin\"")])]
fn each_variable_becomes_a_line_of_the_environment_file(#[case] fields: &str, #[case] edits: &[(&str, &str)]) -> Result<(), Failure> {
    let [service, environment] = unit_of(&sync(fields)?)?;
    assert_eq!(environment, edited(LINUX_BARE_ENVIRONMENT, edits)?, "environment file of the daemon `sync` with fields: {fields}");
    assert_eq!(sections(&service), sections(LINUX_BARE), "unit of the daemon `sync` with fields: {fields}");
    Ok(())
}

#[rstest]
#[case::one_daemon(r#"["daemon:net"]"#, "After=zirbana.tools.local.net.service\nWants=zirbana.tools.local.net.service\n")]
#[case::two_daemons(
    r#"["daemon:net","daemon:cache"]"#,
    "After=zirbana.tools.local.net.service\nWants=zirbana.tools.local.net.service\nAfter=zirbana.tools.local.cache.service\nWants=zirbana.tools.local.cache.service\n"
)]
fn daemon_after_others_orders_and_wants_each_unit(#[case] after: &str, #[case] ordered: &str) -> Result<(), Failure> {
    let document = local(&format!(
        r#"{{"id":"daemon:sync","command":["/opt/sync/sync","--watch"],"after":{after}}},
           {{"id":"daemon:net","command":["/opt/net/net"]}},
           {{"id":"daemon:cache","command":["/opt/cache/cache"]}}"#
    ))?;
    let want = edited(LINUX_BARE, &[("[Unit]\n", format!("[Unit]\n{ordered}").as_str())])?;
    let [service, _] = unit_of(&document)?;
    assert_eq!(sections(&service), sections(&want), "DESIGN 08.3[08], [382]: unit of a daemon after {after}");
    Ok(())
}

/// Every path of the unit sits under its home, `%` doubled in each, since systemd expands specifiers in every path it reads (DESIGN [384]).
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
            ("EnvironmentFile=/home/dev/.zirbana/daemons/zirbana.tools.local.sync.env", "EnvironmentFile=/home/ops%%1/.zirbana/daemons/zirbana.search-tools.home.exporter.env"),
            ("WorkingDirectory=/home/dev/.zirbana", "WorkingDirectory=/home/ops%%1/.zirbana"),
            ("StandardOutput=append:/home/dev/.zirbana/logs/zirbana.tools.local.sync.log", "StandardOutput=append:/home/ops%%1/.zirbana/logs/zirbana.search-tools.home.exporter.log"),
            ("StandardError=append:/home/dev/.zirbana/logs/zirbana.tools.local.sync.log", "StandardError=append:/home/ops%%1/.zirbana/logs/zirbana.search-tools.home.exporter.log"),
        ],
    )?;
    let paths = ["/home/ops%1/.config/systemd/user/zirbana.search-tools.home.exporter.service", "/home/ops%1/.zirbana/daemons/zirbana.search-tools.home.exporter.env"].map(PathBuf::from);
    let [(unit, service), (variables, environment)] = <[_; 2]>::try_from(texts(&document, Os::Linux, "exporter", "home", "/home/ops%1")?).map_err(|files| Failure::Count(files.len()))?;
    assert_eq!([unit, variables], paths, "DESIGN 08.3[03], [239]: the unit and its environment file of search-tools, home, exporter under /home/ops%1");
    assert_eq!(sections(&service), sections(&want), "DESIGN 08.4[01], [236], [239], [384]: search-tools, home, exporter, /home/ops%1");
    assert_eq!(environment, LINUX_BARE_ENVIRONMENT, "environment file of search-tools, home, exporter");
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
// The program is quoted as an argument is, a line break in it written as the escape too (DESIGN [384]).
#[case::program_with_a_line_break(r#"["/opt/a\nb/sync"]"#, r#"ExecStart="/opt/a\nb/sync""#)]
fn command_becomes_exec_start_in_its_order(#[case] command: &str, #[case] line: &str) -> Result<(), Failure> {
    let document = local(&format!(r#"{{"id":"daemon:sync","command":{command}}}"#))?;
    let want = edited(LINUX_BARE, &[("ExecStart=/opt/sync/sync --watch", line)])?;
    let [service, _] = unit_of(&document)?;
    assert_eq!(sections(&service), sections(&want), "unit of the daemon `sync` with command: {command}");
    Ok(())
}

/// A path or a user systemd reads whole, holding a line break that would end its line and begin another directive, fails the unit: a stated
/// folder or user, and a home under which the environment file and the log sit, with the folder stated so the home reaches those two alone.
#[rstest]
#[case::folder(r#","cwd":"/srv/a\nExecStartPre=/bin/false""#, LINUX_HOME)]
#[case::folder_with_a_carriage_return(r#","cwd":"/srv/a\rb""#, LINUX_HOME)]
#[case::user(r#","scope":"system","user":"backup\nUser=root""#, LINUX_HOME)]
#[case::home(r#","cwd":"/srv/sync""#, "/home/a\nExecStartPre=/bin/false")]
fn path_or_user_holding_a_line_break_fails_its_unit(#[case] fields: &str, #[case] home: &str) -> Result<(), Failure> {
    assert_matches!(texts(&sync(fields)?, Os::Linux, "sync", "local", home), Err(Failure::Io(error)) if error.kind() == io::ErrorKind::InvalidInput, "fields: {fields}, home: {home:?}");
    Ok(())
}

/// A home that is no UTF-8 fails a daemon's files and the timer's, since each file is text naming a path under it.
#[rstest]
fn home_of_no_utf_8_fails_its_files(#[values(Os::Macos, Os::Linux)] system: Os) -> Result<(), Failure> {
    let home = Path::new(OsStr::from_bytes(b"/home/\xFF"));
    let daemon = daemon_of(&sync("")?, system, "sync")?;
    let kinds = [files(system, &prefixed(&Name::try_new("tools")?, &Name::try_new("local")?), &daemon, home).map(drop), timer(system, Scope::User, home, "1.4.2").map(drop)];
    assert_matches!(kinds.map(|kind| kind.map_err(|error| error.kind())), [Err(io::ErrorKind::InvalidData), Err(io::ErrorKind::InvalidData)], "{system:?}");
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
// A process id is any count of 32 bits above zero, past `i32::MAX`.
#[case::running_as_the_last_process_id("zirbana.test.fresh", 0, "{\n\t\"PID\" = 4294967295;\n};\n", Status::Running { pid: const { NonZero::new(u32::MAX).unwrap() } })]
fn launchctl_list_decodes_into_the_status_of_its_job(#[case] label: &str, #[case] exit: i32, #[case] output: &str, #[case] want: Status) -> Result<(), Failure> {
    assert_eq!(status(Os::Macos, label, exit, output)?, want, "DESIGN [233], `launchctl list {label}`, exit {exit}, output: {output}");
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
// A process id that reads as no number fails the reading even beside a wait status that reads, where alone it would fail as no key would.
#[case::process_id_of_no_number_beside_a_wait_status(0, "{\n\t\"PID\" = abc;\n\t\"LastExitStatus\" = 768;\n};\n")]
#[case::wait_status_of_no_number(0, "{\n\t\"LastExitStatus\" = abc;\n};\n")]
#[case::process_id_past_thirty_two_bits(0, "{\n\t\"PID\" = 4294967296;\n};\n")]
#[case::negative_process_id(0, "{\n\t\"PID\" = -1;\n};\n")]
#[case::negative_wait_status(0, "{\n\t\"Label\" = \"zirbana.test.negative\";\n\t\"LastExitStatus\" = -1;\n};\n")]
// A wait status holds 16 bits.
#[case::wait_status_past_sixteen_bits(0, "{\n\t\"Label\" = \"zirbana.test.big\";\n\t\"LastExitStatus\" = 65536;\n};\n")]
// A key of the job sits one tab in and ends with `;`, so a wait status two tabs in, a key indented by spaces, and a key with no `;` are no key.
#[case::wait_status_in_a_nested_dictionary_alone(0, "{\n\t\"_AdditionalProperties\" = {\n\t\t\"LastExitStatus\" = 768;\n\t};\n};\n")]
#[case::process_id_indented_by_spaces(0, "{\n    \"PID\" = 42;\n};\n")]
#[case::process_id_with_no_semicolon(0, "{\n\t\"PID\" = 42\n};\n")]
fn launchctl_list_of_another_exit_or_no_status_fails_naming_its_label_exit_and_output(#[case] exit: i32, #[case] output: &str) {
    let label = "zirbana.tools.local.sync";
    let want = format!("`launchctl list {label}` exited {exit} with no status of its job: {output}");
    assert_matches!(status(Os::Macos, label, exit, output), Err(refused) if refused.to_string() == want, "DESIGN [233]: {want}");
}

/// Every exit code of a job's last run decodes from its wait status, the code shifted up 8 bits (decision 233).
#[test]
fn every_exit_code_decodes_from_its_wait_status() -> Result<(), Failure> {
    assert!(EXITED.contains("\t\"LastExitStatus\" = 768;\n"), "the copied text holds its wait status");
    for code in 0..=u8::MAX {
        let output = EXITED.replace("\t\"LastExitStatus\" = 768;\n", &format!("\t\"LastExitStatus\" = {};\n", u32::from(code) << 8));
        assert_eq!(status(Os::Macos, "zirbana.test.exited", 0, &output)?, Status::Exited { code }, "output: {output}");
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
            assert_eq!(status(Os::Macos, "zirbana.test.exited", 0, &output)?, Status::Signalled { signal }, "output: {output}");
        }
    }
    Ok(())
}

/// What `systemctl show` prints of the four properties of decision 421 for a unit holding its loaded bytes, at the values systemd 257.13 read in
/// each state (`research/this-computer.md` section 07).
fn shown(pid: u32, code: u8, status: u8) -> String { format!("MainPID={pid}\nExecMainCode={code}\nExecMainStatus={status}\nNeedDaemonReload=no\n") }

#[rstest]
#[case::no_file_never_loaded(shown(0, 0, 0), Status::Unloaded)]
// Code 0 states no run, so no status beside it reads as one (DESIGN [421]).
#[case::never_loaded_beside_a_status(shown(0, 0, 1), Status::Unloaded)]
#[case::running_as_the_last_process_id(shown(u32::MAX, 0, 0), Status::Running { pid: const { NonZero::new(u32::MAX).unwrap() } })]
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
// A main process decides alone whatever its code, and in any order of the keys, `NeedDaemonReload` beside them.
#[case::running_beside_a_code_no_run_ends_with(shown(42, 4, 5), Status::Running { pid: const { NonZero::new(42).unwrap() } })]
#[case::keys_in_another_order("NeedDaemonReload=yes\nExecMainStatus=0\nExecMainCode=0\nMainPID=77\n".to_owned(), Status::Running { pid: const { NonZero::new(77).unwrap() } })]
// Code 3, dumped, is a signal as code 2 is (DESIGN [421]).
#[case::dumped(shown(0, 3, 6), Status::Signalled { signal: const { NonZero::new(6).unwrap() } })]
fn systemctl_show_of_each_state_reads_as_its_status(#[case] output: String, #[case] want: Status) -> Result<(), Failure> {
    assert_eq!(status(Os::Linux, "zirbana.tools.local.sync", 0, &output)?, want, "DESIGN [421]: output {output}");
    Ok(())
}

#[rstest]
// `ExecMainCode` 4 trapped, 5 stopped, and 6 continued end no run (DESIGN [421]).
#[case::trapped(0, shown(0, 4, 5))]
#[case::stopped(0, shown(0, 5, 19))]
#[case::continued(0, shown(0, 6, 18))]
#[case::signal_of_zero(0, shown(0, 2, 0))]
#[case::dumped_by_signal_zero(0, shown(0, 3, 0))]
#[case::code_seven(0, shown(0, 7, 0))]
#[case::status_past_eight_bits(0, "MainPID=0\nExecMainCode=1\nExecMainStatus=256\n".to_owned())]
#[case::code_past_eight_bits(0, "MainPID=0\nExecMainCode=256\nExecMainStatus=0\n".to_owned())]
#[case::process_id_past_thirty_two_bits(0, "MainPID=4294967296\nExecMainCode=0\nExecMainStatus=0\n".to_owned())]
#[case::no_main_process_id(0, "ExecMainCode=0\nExecMainStatus=0\n".to_owned())]
#[case::ended_by_a_signal(-1, shown(0, 0, 0))]
#[case::process_id_of_no_number(0, "MainPID=x\nExecMainCode=0\nExecMainStatus=0\nNeedDaemonReload=no\n".to_owned())]
#[case::no_code(0, "MainPID=0\nExecMainStatus=0\nNeedDaemonReload=no\n".to_owned())]
#[case::no_status(0, "MainPID=0\nExecMainCode=1\nNeedDaemonReload=no\n".to_owned())]
#[case::no_output(0, String::new())]
#[case::another_exit(1, shown(0, 0, 0))]
fn systemctl_show_of_another_code_exit_or_text_fails_naming_its_command(#[case] exit: i32, #[case] output: String) {
    let want = format!("`systemctl show zirbana.tools.local.sync.service` exited {exit} with no status of its job: {output}");
    assert_matches!(status(Os::Linux, "zirbana.tools.local.sync", exit, &output), Err(refused) if refused.to_string() == want, "DESIGN [421]: {want}");
}

// --- [PROGRAM]

/// Programs the driver found, by the scope it searched for and the program's name, with their paths.
fn found(programs: &[(Scope, &str, &str)]) -> BTreeMap<(Scope, String), String> { programs.iter().map(|(scope, program, path)| ((*scope, (*program).to_owned()), (*path).to_owned())).collect() }

/// The command of each daemon of a document on Linux as `located` gives it against these programs found.
fn commands_located(document: &Document, programs: &[(Scope, &str, &str)]) -> Result<Result<Vec<CommandLine>, NEVec<Refusal>>, Failure> {
    Ok(located(resolved_daemons(document, Os::Linux)?, &found(programs)).map(|daemons| daemons.into_iter().map(|daemon| daemon.command).collect()))
}

/// The refusal of decision 419 of the daemon `name` naming the unqualified `program`.
fn unfound(name: &str, program: &str) -> Result<Refusal, Failure> {
    Ok(Refusal::Unresolved { subject: Subject::Thing { kind: Kind::Daemon, name: Name::try_new(name)? }, names: Subject::Program(program.to_owned()), within: Box::new(Subject::Local) })
}

/// A program is written from `/` (decision 441), an unqualified one present on its host as the path the driver found along its supervisor's
/// `PATH` for its scope (decision 232), each daemon's in the order the document states them, and one from `/` as stated, whatever was found.
#[rstest]
#[case::found_along_its_path(r#"{"id":"daemon:sync","command":["syncd","600"]}"#, &[(Scope::User, "syncd", "/usr/bin/syncd")], &["/usr/bin/syncd"])]
#[case::each_of_two_found(
    r#"{"id":"daemon:sync","command":["syncd","600"]},{"id":"daemon:net","command":["netd","600"]}"#,
    &[(Scope::User, "netd", "/usr/sbin/netd"), (Scope::User, "syncd", "/usr/bin/syncd")],
    &["/usr/bin/syncd", "/usr/sbin/netd"]
)]
#[case::stated_from_the_root(
    r#"{"id":"daemon:sync","command":["/opt/sync/syncd","600"]}"#,
    &[(Scope::User, "/opt/sync/syncd", "/usr/bin/syncd"), (Scope::User, "syncd", "/usr/bin/syncd")],
    &["/opt/sync/syncd"]
)]
#[case::stated_from_the_root_and_found_nowhere(r#"{"id":"daemon:sync","command":["/opt/sync/syncd","600"]}"#, &[], &["/opt/sync/syncd"])]
// Each scope takes the file found for its own, as root runs a file this user may not.
#[case::found_for_its_scope(
    r#"{"id":"daemon:sync","command":["syncd","600"],"scope":"system"}"#,
    &[(Scope::User, "syncd", "/usr/bin/syncd"), (Scope::System, "syncd", "/usr/sbin/syncd")],
    &["/usr/sbin/syncd"]
)]
fn program_is_written_from_the_root_of_its_host(#[case] daemons: &str, #[case] programs: &[(Scope, &str, &str)], #[case] want: &[&str]) -> Result<(), Failure> {
    let want = want.iter().map(|program| CommandLine { program: Program::Absolute((*program).to_owned()), arguments: vec!["600".to_owned()] }).collect();
    assert_eq!(commands_located(&local(daemons)?, programs)?, Ok(want), "DESIGN [232], [441]: {daemons}, found {programs:?}");
    Ok(())
}

/// An unqualified program its host holds nowhere along the `PATH` of its daemon's scope is refused, naming the daemon, the program, and `local`
/// (decision 419), each daemon's refusal beside the other's in the order the document states them.
#[rstest]
#[case::nothing_found(&[], &[("sync", "syncd"), ("net", "netd")])]
#[case::another_program_found(&[(Scope::User, "syncd-agent", "/usr/bin/syncd-agent")], &[("sync", "syncd"), ("net", "netd")])]
#[case::one_of_two_found(&[(Scope::User, "netd", "/usr/sbin/netd")], &[("sync", "syncd")])]
// Root runs a file this user may not, so a program found for system scope is no finding for a daemon of user scope.
#[case::found_for_the_system_alone(&[(Scope::System, "syncd", "/usr/sbin/syncd"), (Scope::User, "netd", "/usr/sbin/netd")], &[("sync", "syncd")])]
fn unqualified_program_its_host_lacks_is_refused(#[case] programs: &[(Scope, &str, &str)], #[case] refused: &[(&str, &str)]) -> Result<(), Failure> {
    let document = local(r#"{"id":"daemon:sync","command":["syncd","--watch"]},{"id":"daemon:net","command":["netd"]}"#)?;
    let want = refused.iter().map(|(daemon, program)| unfound(daemon, program)).collect::<Result<Vec<_>, _>>()?;
    let got = commands_located(&document, programs)?.err().map(Vec::from);
    assert_eq!(got, Some(want), "DESIGN [419]: found {programs:?}");
    let printed = got.as_deref().and_then(<[_]>::first).map(ToString::to_string);
    assert_eq!(printed.as_deref(), Some("`daemon:sync` names program `syncd`, which `local` does not hold"), "DESIGN [419]: the first refusal as printed");
    Ok(())
}

/// A program of an uploaded binary is that file in the engine's `daemons` folder of its scope, `daemons/<name>/<file>` (decisions 232, 239), and
/// needs no search of its host.
#[rstest]
#[case::launchd(Os::Macos, "<string>/opt/sync/sync</string>", "<string>/Users/dev/.zirbana/daemons/zirbana.tools.local.sync/syncd</string>")]
#[case::systemd(Os::Linux, "ExecStart=/opt/sync/sync", "ExecStart=/home/dev/.zirbana/daemons/zirbana.tools.local.sync/syncd")]
fn program_of_an_uploaded_binary_is_its_file_in_the_engine_s_folder(#[case] system: Os, #[case] stated: &str, #[case] uploaded: &str) -> Result<(), Failure> {
    let document = local(r#"{"id":"daemon:sync","command":["syncd","--watch"],"binary":{"file":"./bin/syncd"}}"#)?;
    // A program of that name along the `PATH` is no upload's.
    let daemons = located(resolved_daemons(&document, system)?, &found(&[(Scope::User, "syncd", "/usr/bin/syncd")])).map_err(Failure::Resolved)?;
    let [daemon] = <[_; 1]>::try_from(daemons).map_err(|daemons| Failure::Count(daemons.len()))?;
    let service = rendered(system, &daemon)?.into_values().next().ok_or(Failure::Count(0))?;
    let golden = match system {
        Os::Macos => MAC_BARE,
        Os::Linux => LINUX_BARE,
    };
    assert_eq!(String::from_utf8(service)?, edited(golden, &[(stated, uploaded)])?, "DESIGN [232], [239] on {system:?}: `binary: {{ file: './bin/syncd' }}`");
    Ok(())
}

/// A load of a daemon whose binary is uploaded copies `file(...)` as written to its program's file in the engine's `daemons` folder, and a plan
/// that changes nothing copies nothing (DESIGN [241], [420]).
#[rstest]
#[case::launchd(Os::Macos, "/Users/dev/.zirbana/daemons/zirbana.tools.local.sync/syncd")]
#[case::systemd(Os::Linux, "/home/dev/.zirbana/daemons/zirbana.tools.local.sync/syncd")]
fn load_of_an_uploaded_binary_copies_its_file_and_an_unchanged_plan_none(#[case] system: Os, #[case] copy: &str) -> Result<(), Failure> {
    let document = local(r#"{"id":"daemon:sync","command":["syncd","--watch"],"binary":{"file":"./bin/syncd"}}"#)?;
    let daemons = located(resolved_daemons(&document, system)?, &found(&[])).map_err(Failure::Resolved)?;
    let wanted = daemons.iter().map(|daemon| rendered(system, daemon)).collect::<Result<Vec<_>, _>>()?.into_iter().flatten().collect::<BTreeMap<_, _>>();
    let (prefix, home) = (prefixed(&Name::try_new("tools")?, &Name::try_new("local")?), Path::new(home_of(system)));
    let running = BTreeMap::from([((SYNC.to_owned(), Scope::User), Status::Running { pid: NonZero::<u32>::MIN })]);
    let (first, again) = (planned(system, &prefix, home, &daemons, &BTreeMap::new(), &BTreeMap::new())?, planned(system, &prefix, home, &daemons, &wanted, &running)?);
    let load = Change { name: SYNC.to_owned(), scope: Scope::User, act: Act::Load(wanted), upload: Some((PathBuf::from(copy), PathBuf::from("./bin/syncd"))), ready: None };
    let unchanged = Change { name: SYNC.to_owned(), scope: Scope::User, act: Act::Unchanged, upload: None, ready: None };
    assert_eq!((first, again), (vec![load], vec![unchanged]), "{system:?}: `binary: {{ file: './bin/syncd' }}`");
    Ok(())
}

// --- [OVERRIDES]

/// Text `launchctl print-disabled gui/501` printed on macOS 27.2.1 on 2026-11-25, two entries of the owner's own and two of earlier trials.
const OVERRIDES: &str = concat!(
    "\tdisabled services = {\n",
    "\t\t\"com.adobe.GC.AGM\" => disabled\n",
    "\t\t\"zirbana.zirbana-trial-supervisor.local.idler\" => disabled\n",
    "\t\t\"zirbana.zirbana-trial-supervisor-orphan.local.stray\" => enabled\n",
    "\t\t\"dev.mise.pitchfork\" => enabled\n",
    "\t}\n",
);

#[rstest]
#[case::disabled("zirbana.zirbana-trial-supervisor.local.idler", true)]
#[case::enabled("zirbana.zirbana-trial-supervisor-orphan.local.stray", false)]
#[case::absent("zirbana.tools.local.sync", false)]
// A label is the whole of its quoted text: one that begins a disabled label, or that it begins, is another.
#[case::beginning_a_disabled_label("zirbana.zirbana-trial-supervisor.local", false)]
#[case::past_a_disabled_label("zirbana.zirbana-trial-supervisor.local.idler.old", false)]
#[case::ending_a_disabled_label("local.idler", false)]
fn override_database_reads_a_label_as_disabled_alone(#[case] label: &str, #[case] want: bool) {
    assert_eq!(disabled(OVERRIDES, label), want, "section 08.2 row 01: `launchctl print-disabled` of {label}");
}

// --- [PLAN]

/// Property list of `sync` under user scope.
const AGENT: &str = "/Users/dev/Library/LaunchAgents/zirbana.tools.local.sync.plist";

/// Name of the daemon `sync` of backend `tools` in `local`.
const SYNC: &str = "zirbana.tools.local.sync";

/// What the driver read of one file `files` renders of a daemon.
#[derive(Debug, Clone, Copy)]
enum Held {
    Absent,
    /// The bytes `files` renders.
    Wanted,
    /// Other bytes, as a person's edit leaves.
    Edited,
}

/// A job running as a process.
const RUNNING_JOB: Status = Status::Running { pid: NonZero::new(4_242).unwrap() };

/// Held files as the driver read them.
fn held(files: &[(&str, &[u8])]) -> BTreeMap<PathBuf, Vec<u8>> { files.iter().map(|(path, bytes)| (PathBuf::from(path), bytes.to_vec())).collect() }

/// A removal of a name in a scope, of these files.
fn removal(name: &str, scope: Scope, files: &[&str]) -> Change { Change { name: name.to_owned(), scope, act: Act::Remove(files.iter().map(PathBuf::from).collect()), upload: None, ready: None } }

/// The home every file of a system is rendered under.
const fn home_of(system: Os) -> &'static str {
    match system {
        Os::Macos => MAC_HOME,
        Os::Linux => LINUX_HOME,
    }
}

/// Every file `files` renders of a daemon of backend `tools` in `local` on a system, under its home.
fn rendered(system: Os, daemon: &Daemon<Keep, Scope>) -> Result<BTreeMap<PathBuf, Vec<u8>>, Failure> {
    Ok(files(system, &prefixed(&Name::try_new("tools")?, &Name::try_new("local")?), daemon, Path::new(home_of(system)))?)
}

/// The plan of backend `tools` in `local` on a system, each wanted daemon listed in its own scope with its status where that is not
/// `Status::Unloaded`, against these held files, beside these other jobs listed as running, by name and scope.
fn plan(system: Os, wanted: &[(Daemon<Keep, Scope>, Status)], files: &BTreeMap<PathBuf, Vec<u8>>, listed: &[(&str, Scope)]) -> Result<Vec<Change>, Failure> {
    let statuses = wanted.iter().filter(|(_, status)| *status != Status::Unloaded).map(|(daemon, status)| ((format!("zirbana.tools.local.{}", daemon.id.name), daemon.scope), *status));
    let loaded = statuses.chain(listed.iter().map(|(name, scope)| (((*name).to_owned(), *scope), RUNNING_JOB))).collect();
    let daemons = wanted.iter().map(|(daemon, _)| daemon.clone()).collect::<Vec<_>>();
    Ok(planned(system, &prefixed(&Name::try_new("tools")?, &Name::try_new("local")?), Path::new(home_of(system)), &daemons, files, &loaded)?)
}

/// The changes of the daemon `sync` of these fields on a system, each file of `files` in byte order of paths held as `held` states it and
/// absent past its end, beside the status of its job, and those files.
fn planned_sync(system: Os, fields: &str, held: &[Held], status: Status) -> Result<(Vec<Change>, BTreeMap<PathBuf, Vec<u8>>), Failure> {
    let daemon = daemon_of(&sync(fields)?, system, "sync")?;
    let wanted = rendered(system, &daemon)?;
    let files = iter::zip(&wanted, held).filter_map(|((path, bytes), held)| match held {
        Held::Absent => None,
        Held::Wanted => Some((path.clone(), bytes.clone())),
        Held::Edited => Some((path.clone(), b"<edited by hand>".to_vec())),
    });
    Ok((plan(system, &[(daemon, status)], &files.collect(), &[])?, wanted))
}

#[rstest]
#[case::no_file_and_no_job("", Held::Absent, Status::Unloaded, Act::Load)]
// A loaded job with no file was loaded from bytes the engine cannot see, so it is reloaded (DESIGN [235]).
#[case::no_file_and_a_running_job("", Held::Absent, RUNNING_JOB, Act::Reload)]
#[case::edited_file_and_no_job("", Held::Edited, Status::Unloaded, Act::Load)]
#[case::edited_file_and_a_running_job("", Held::Edited, RUNNING_JOB, Act::Reload)]
// `launchctl list` prints a loaded job alone, so a last run's exit or signal is a loaded job (DESIGN [233]).
#[case::edited_file_and_a_job_that_exited("", Held::Edited, Status::Exited { code: 3 }, Act::Reload)]
#[case::edited_file_and_a_job_a_signal_ended("", Held::Edited, Status::Signalled { signal: const { NonZero::new(9).unwrap() } }, Act::Reload)]
#[case::wanted_file_and_a_running_job("", Held::Wanted, RUNNING_JOB, |_| Act::Unchanged)]
#[case::wanted_file_and_a_job_that_exited("", Held::Wanted, Status::Exited { code: 0 }, |_| Act::Unchanged)]
#[case::wanted_file_and_a_job_a_signal_ended("", Held::Wanted, Status::Signalled { signal: const { NonZero::new(15).unwrap() } }, |_| Act::Unchanged)]
#[case::manual_with_its_wanted_file_a_signal_ended(r#","keep":{"start":"manual"}"#, Held::Wanted, Status::Signalled { signal: const { NonZero::new(15).unwrap() } }, |_| Act::Unchanged)]
// Presence is read by status (DESIGN 08.4[04], [235]): a wanted file whose job is gone is loaded again.
#[case::wanted_file_and_no_job("", Held::Wanted, Status::Unloaded, Act::Load)]
// A manual daemon is written and not loaded (DESIGN 08.2[01], [405]).
#[case::manual_with_no_file(r#","keep":{"start":"manual"}"#, Held::Absent, Status::Unloaded, Act::Write)]
#[case::manual_with_an_edited_file(r#","keep":{"start":"manual"}"#, Held::Edited, Status::Unloaded, Act::Write)]
#[case::manual_with_its_wanted_file(r#","keep":{"start":"manual"}"#, Held::Wanted, Status::Unloaded, |_| Act::Unchanged)]
// A manual job a person started stays as it runs, and runs on under its new bytes (DESIGN [405], [235]).
#[case::manual_with_its_wanted_file_started_by_hand(r#","keep":{"start":"manual"}"#, Held::Wanted, RUNNING_JOB, |_| Act::Unchanged)]
#[case::manual_with_an_edited_file_started_by_hand(r#","keep":{"start":"manual"}"#, Held::Edited, RUNNING_JOB, Act::Reload)]
fn launchd_daemon_is_planned_from_its_bytes_on_disk_and_the_status_of_its_job(
    #[case] fields: &str,
    #[case] file: Held,
    #[case] status: Status,
    #[case] want: fn(BTreeMap<PathBuf, Vec<u8>>) -> Act,
) -> Result<(), Failure> {
    let (changes, wanted) = planned_sync(Os::Macos, fields, &[file], status)?;
    assert_eq!(changes, vec![Change { name: SYNC.to_owned(), scope: Scope::User, act: want(wanted), upload: None, ready: None }], "fields: {fields}, held: {file:?}, job: {status:?}");
    Ok(())
}

/// A job its supervisor lists as unloaded, as `systemctl show` reads a unit no manager runs, is loaded as one no supervisor lists (DESIGN [235],
/// [421]).
#[rstest]
fn job_listed_as_unloaded_is_loaded(#[values(Os::Macos, Os::Linux)] system: Os) -> Result<(), Failure> {
    let daemon = daemon_of(&sync("")?, system, "sync")?;
    let wanted = rendered(system, &daemon)?;
    let loaded = BTreeMap::from([((SYNC.to_owned(), Scope::User), Status::Unloaded)]);
    let changes = planned(system, &prefixed(&Name::try_new("tools")?, &Name::try_new("local")?), Path::new(home_of(system)), &[daemon], &wanted, &loaded)?;
    assert_eq!(changes, vec![Change { name: SYNC.to_owned(), scope: Scope::User, act: Act::Load(wanted), upload: None, ready: None }], "{system:?}: its files as wanted");
    Ok(())
}

/// A property list sits where the domains of its scope load it at login or boot, and a manual one where none does (DESIGN 08.3[03], 08.2[01]).
#[rstest]
#[case::user_scope("", AGENT)]
#[case::system_scope(r#","scope":"system""#, "/Library/LaunchDaemons/zirbana.tools.local.sync.plist")]
#[case::manual_under_user_scope(r#","keep":{"start":"manual"}"#, "/Users/dev/.zirbana/daemons/zirbana.tools.local.sync.plist")]
#[case::manual_under_system_scope(r#","scope":"system","keep":{"start":"manual"}"#, "/var/lib/zirbana/daemons/zirbana.tools.local.sync.plist")]
fn property_list_sits_where_its_start_is_read(#[case] fields: &str, #[case] want: &str) -> Result<(), Failure> {
    let paths = texts(&sync(fields)?, Os::Macos, "sync", "local", MAC_HOME)?.into_iter().map(|(path, _)| path).collect::<Vec<_>>();
    assert_eq!(paths, [PathBuf::from(want)], "fields: {fields}");
    Ok(())
}

#[rstest]
#[case::no_files_and_no_job("", Held::Absent, Held::Absent, Status::Unloaded, Act::Load)]
#[case::wanted_files_and_a_running_job("", Held::Wanted, Held::Wanted, RUNNING_JOB, |_| Act::Unchanged)]
#[case::wanted_files_and_no_job("", Held::Wanted, Held::Wanted, Status::Unloaded, Act::Load)]
// Each file decides alone: a variable changed by hand reloads a daemon whose unit is as wanted (DESIGN [239], [235]).
#[case::edited_environment_file("", Held::Wanted, Held::Edited, RUNNING_JOB, Act::Reload)]
#[case::edited_unit("", Held::Edited, Held::Wanted, RUNNING_JOB, Act::Reload)]
#[case::environment_file_gone("", Held::Wanted, Held::Absent, Status::Exited { code: 1 }, Act::Reload)]
#[case::unit_gone("", Held::Absent, Held::Wanted, RUNNING_JOB, Act::Reload)]
#[case::manual_with_no_files(r#","keep":{"start":"manual"}"#, Held::Absent, Held::Absent, Status::Unloaded, Act::Write)]
#[case::manual_with_its_wanted_files(r#","keep":{"start":"manual"}"#, Held::Wanted, Held::Wanted, Status::Unloaded, |_| Act::Unchanged)]
#[case::manual_with_an_edited_unit_started_by_hand(r#","keep":{"start":"manual"}"#, Held::Edited, Held::Wanted, RUNNING_JOB, Act::Reload)]
fn systemd_daemon_is_planned_from_the_bytes_of_its_unit_and_its_environment_file(
    #[case] fields: &str,
    #[case] service: Held,
    #[case] environment: Held,
    #[case] status: Status,
    #[case] want: fn(BTreeMap<PathBuf, Vec<u8>>) -> Act,
) -> Result<(), Failure> {
    let (changes, wanted) = planned_sync(Os::Linux, fields, &[service, environment], status)?;
    assert_eq!(
        changes,
        vec![Change { name: SYNC.to_owned(), scope: Scope::User, act: want(wanted), upload: None, ready: None }],
        "fields: {fields}, unit: {service:?}, environment file: {environment:?}"
    );
    Ok(())
}

#[rstest]
#[case::launchd(Os::Macos, &["/Library/LaunchDaemons/zirbana.tools.local.sync.plist"])]
// DESIGN 08.3[03] and [239]: `/etc/systemd/system`, and the environment file in `/var/lib/zirbana` of decision [205].
#[case::systemd(Os::Linux, &["/etc/systemd/system/zirbana.tools.local.sync.service", "/var/lib/zirbana/daemons/zirbana.tools.local.sync.env"])]
fn daemon_under_system_scope_is_planned_in_the_system_folders(#[case] system: Os, #[case] paths: &[&str]) -> Result<(), Failure> {
    let (changes, wanted) = planned_sync(system, r#","scope":"system""#, &[], Status::Unloaded)?;
    assert_eq!(wanted.keys().collect::<Vec<_>>(), paths.iter().map(Path::new).collect::<Vec<_>>(), "the files of a system daemon, whatever the home");
    assert_eq!(changes, vec![Change { name: SYNC.to_owned(), scope: Scope::System, act: Act::Load(wanted), upload: None, ready: None }], "a system daemon with no file");
    Ok(())
}

#[rstest]
#[case::property_list_no_row_wants(
    Os::Macos,
    &["/Users/dev/Library/LaunchAgents/zirbana.tools.local.old.plist"],
    vec![removal("zirbana.tools.local.old", Scope::User, &["/Users/dev/Library/LaunchAgents/zirbana.tools.local.old.plist"])],
)]
#[case::system_property_list_no_row_wants(
    Os::Macos,
    &["/Library/LaunchDaemons/zirbana.tools.local.old.plist"],
    vec![removal("zirbana.tools.local.old", Scope::System, &["/Library/LaunchDaemons/zirbana.tools.local.old.plist"])],
)]
#[case::manual_property_list_no_row_wants(
    Os::Macos,
    &["/Users/dev/.zirbana/daemons/zirbana.tools.local.old.plist"],
    vec![removal("zirbana.tools.local.old", Scope::User, &["/Users/dev/.zirbana/daemons/zirbana.tools.local.old.plist"])],
)]
// A name's unit and environment file leave together, with the link `enable` made of the unit, whose dangling link keeps a unit listed.
#[case::unit_and_environment_file_no_row_wants(
    Os::Linux,
    &["/home/dev/.config/systemd/user/zirbana.tools.local.old.service", "/home/dev/.zirbana/daemons/zirbana.tools.local.old.env"],
    vec![removal("zirbana.tools.local.old", Scope::User, &[
        "/home/dev/.config/systemd/user/zirbana.tools.local.old.service",
        "/home/dev/.zirbana/daemons/zirbana.tools.local.old.env",
        "/home/dev/.config/systemd/user/default.target.wants/zirbana.tools.local.old.service",
    ])]
)]
#[case::system_unit_no_row_wants(
    Os::Linux,
    &["/etc/systemd/system/zirbana.tools.local.old.service", "/var/lib/zirbana/daemons/zirbana.tools.local.old.env"],
    vec![removal("zirbana.tools.local.old", Scope::System, &[
        "/etc/systemd/system/zirbana.tools.local.old.service",
        "/var/lib/zirbana/daemons/zirbana.tools.local.old.env",
        "/etc/systemd/system/multi-user.target.wants/zirbana.tools.local.old.service",
    ])]
)]
#[case::environment_file_left_alone(
    Os::Linux,
    &["/home/dev/.zirbana/daemons/zirbana.tools.local.old.env"],
    vec![removal("zirbana.tools.local.old", Scope::User, &[
        "/home/dev/.zirbana/daemons/zirbana.tools.local.old.env",
        "/home/dev/.config/systemd/user/default.target.wants/zirbana.tools.local.old.service",
    ])]
)]
// The engine's own jobs share the shorter prefix and are never removed by it (DESIGN [240]).
#[case::own_guest_agent(Os::Macos, &["/Users/dev/Library/LaunchAgents/zirbana.lima.plist"], vec![])]
#[case::own_tend_timer(Os::Linux, &["/home/dev/.config/systemd/user/zirbana.tend.43e915c1557a.timer", "/home/dev/.config/systemd/user/zirbana.tend.43e915c1557a.service"], vec![])]
#[case::another_backend(Os::Macos, &["/Users/dev/Library/LaunchAgents/zirbana.shop.local.old.plist"], vec![])]
#[case::another_environment_of_its_backend(Os::Linux, &["/home/dev/.config/systemd/user/zirbana.tools.staging.old.service"], vec![])]
// A prefix ends at its dot: `local-two` and `tools-x` begin with the text of `local` and `tools` alone.
#[case::an_environment_whose_name_begins_with_its_own(Os::Macos, &["/Users/dev/Library/LaunchAgents/zirbana.tools.local-two.old.plist"], vec![])]
#[case::a_backend_whose_name_begins_with_its_own(Os::Macos, &["/Users/dev/Library/LaunchAgents/zirbana.tools-x.local.old.plist"], vec![])]
#[case::a_job_of_another_program(Os::Macos, &["/Users/dev/Library/LaunchAgents/com.example.sync.plist"], vec![])]
// A file named the prefix and one extension names no daemon, and neither does a word after the prefix that is no name (DESIGN [240]).
#[case::file_named_its_prefix(Os::Macos, &["/Users/dev/Library/LaunchAgents/zirbana.tools.local.plist"], vec![])]
#[case::word_that_is_no_name(Os::Macos, &["/Users/dev/Library/LaunchAgents/zirbana.tools.local.Old.plist"], vec![])]
// One name held under both scopes leaves each, the user's first (DESIGN [430]).
#[case::one_name_under_both_scopes(
    Os::Macos,
    &["/Library/LaunchDaemons/zirbana.tools.local.web.plist", "/Users/dev/Library/LaunchAgents/zirbana.tools.local.web.plist"],
    vec![
        removal("zirbana.tools.local.web", Scope::User, &["/Users/dev/Library/LaunchAgents/zirbana.tools.local.web.plist"]),
        removal("zirbana.tools.local.web", Scope::System, &["/Library/LaunchDaemons/zirbana.tools.local.web.plist"]),
    ]
)]
fn held_file_of_its_own_prefix_no_row_wants_is_removed_and_every_other_is_left(#[case] system: Os, #[case] files: &[&str], #[case] want: Vec<Change>) -> Result<(), Failure> {
    let files = files.iter().map(|path| (*path, b"<held>".as_slice())).collect::<Vec<_>>();
    assert_eq!(plan(system, &[], &held(&files), &[])?, want, "DESIGN 08.4[02], [240]: held {files:?}");
    Ok(())
}

/// Each name the supervisor of a scope lists as loaded that no row wants and no held file carries is unloaded in that scope (DESIGN [431]), on
/// systemd with the link a person's deletion of its unit left dangling, in the folder of the target its scope's units are wanted by.
#[rstest]
#[case::user_jobs_on_a_mac(Os::Macos, Scope::User, None)]
#[case::system_jobs_on_a_mac(Os::Macos, Scope::System, None)]
#[case::user_units(Os::Linux, Scope::User, Some("/home/dev/.config/systemd/user/default.target.wants"))]
#[case::system_units(Os::Linux, Scope::System, Some("/etc/systemd/system/multi-user.target.wants"))]
fn loaded_job_whose_file_is_gone_is_removed_in_its_scope(#[case] system: Os, #[case] scope: Scope, #[case] links: Option<&str>) -> Result<(), Failure> {
    let names = ["zirbana.tools.local.api", "zirbana.tools.local.web"];
    let link = |name: &str| links.map(|folder| format!("{folder}/{name}.service"));
    let want = names.iter().map(|name| removal(name, scope, &link(name).as_deref().into_iter().collect::<Vec<_>>())).collect::<Vec<_>>();
    assert_eq!(plan(system, &[], &BTreeMap::new(), &names.map(|name| (name, scope)))?, want, "loaded {names:?} under {scope:?}, nothing held");
    Ok(())
}

#[rstest]
// The engine's own jobs and other environments stay, whatever the supervisor lists (DESIGN [240]).
#[case::own_job(&[("zirbana.lima", Scope::User), ("zirbana.tend.43e915c1557a", Scope::User)])]
#[case::another_environment(&[("zirbana.tools.staging.web", Scope::User)])]
#[case::name_past_a_daemon_s(&[("zirbana.tools.local.web.service", Scope::User)])]
fn loaded_name_outside_the_prefix_is_no_removal(#[case] listed: &[(&str, Scope)]) -> Result<(), Failure> {
    let daemon = daemon_of(&sync("")?, Os::Macos, "sync")?;
    let wanted = rendered(Os::Macos, &daemon)?;
    let want = vec![Change { name: SYNC.to_owned(), scope: Scope::User, act: Act::Unchanged, upload: None, ready: None }];
    assert_eq!(plan(Os::Macos, &[(daemon, RUNNING_JOB)], &wanted, listed)?, want, "DESIGN [240], [431]: listed {listed:?}");
    Ok(())
}

/// A daemon whose scope changed leaves its old scope first, with each file held there, or with its job alone where a person deleted its file,
/// and its change reads its job in its own scope alone (DESIGN [430], [431]).
#[rstest]
#[case::launchd_file_held_under_the_old_scope(
    Os::Macos,
    "",
    &["/Library/LaunchDaemons/zirbana.tools.local.sync.plist"],
    &[],
    removal(SYNC, Scope::System, &["/Library/LaunchDaemons/zirbana.tools.local.sync.plist"]),
    RUNNING_JOB,
    Act::Reload
)]
#[case::launchd_job_listed_under_the_old_scope(Os::Macos, "", &[], &[(SYNC, Scope::System)], removal(SYNC, Scope::System, &[]), Status::Unloaded, Act::Load)]
#[case::systemd_files_and_job_under_the_old_scope(
    Os::Linux,
    r#","scope":"system""#,
    &["/home/dev/.config/systemd/user/zirbana.tools.local.sync.service", "/home/dev/.zirbana/daemons/zirbana.tools.local.sync.env"],
    &[(SYNC, Scope::User)],
    removal(SYNC, Scope::User, &[
        "/home/dev/.config/systemd/user/zirbana.tools.local.sync.service",
        "/home/dev/.zirbana/daemons/zirbana.tools.local.sync.env",
        "/home/dev/.config/systemd/user/default.target.wants/zirbana.tools.local.sync.service",
    ]),
    Status::Unloaded,
    Act::Load
)]
#[case::systemd_job_alone_under_the_old_scope(
    Os::Linux,
    r#","scope":"system""#,
    &[],
    &[(SYNC, Scope::User)],
    removal(SYNC, Scope::User, &["/home/dev/.config/systemd/user/default.target.wants/zirbana.tools.local.sync.service"]),
    RUNNING_JOB,
    Act::Reload
)]
fn daemon_whose_scope_changed_leaves_its_old_scope_before_its_change(
    #[case] system: Os,
    #[case] fields: &str,
    #[case] files: &[&str],
    #[case] listed: &[(&str, Scope)],
    #[case] removed: Change,
    #[case] status: Status,
    #[case] act: fn(BTreeMap<PathBuf, Vec<u8>>) -> Act,
) -> Result<(), Failure> {
    let daemon = daemon_of(&sync(fields)?, system, "sync")?;
    let (scope, wanted) = (daemon.scope, rendered(system, &daemon)?);
    let files = files.iter().map(|path| (*path, b"<held>".as_slice())).collect::<Vec<_>>();
    let want = vec![removed, Change { name: SYNC.to_owned(), scope, act: act(wanted), upload: None, ready: None }];
    assert_eq!(plan(system, &[(daemon, status)], &held(&files), listed)?, want, "held {files:?}, listed {listed:?}, job in its own scope: {status:?}");
    Ok(())
}

/// A daemon turned `'manual'` on a Mac leaves the supervisor's folder with its job, and its list is written in the engine's `daemons` folder and
/// left unloaded (DESIGN [405], [430], 08.2[01]).
#[test]
fn launchd_daemon_turned_manual_leaves_its_folder_and_is_written_unloaded() -> Result<(), Failure> {
    let daemon = daemon_of(&sync(r#","keep":{"start":"manual"}"#)?, Os::Macos, "sync")?;
    let wanted = rendered(Os::Macos, &daemon)?;
    let want = vec![removal(SYNC, Scope::User, &[AGENT]), Change { name: SYNC.to_owned(), scope: Scope::User, act: Act::Write(wanted), upload: None, ready: None }];
    assert_eq!(plan(Os::Macos, &[(daemon, RUNNING_JOB)], &held(&[(AGENT, b"<held>")]), &[])?, want, "a running login daemon turned manual");
    Ok(())
}

/// Bytes are compared whole: a file of the wanted length with one byte changed is reloaded (DESIGN [235]).
#[rstest]
fn file_of_the_wanted_length_with_one_byte_changed_is_reloaded(#[values(Os::Macos, Os::Linux)] system: Os) -> Result<(), Failure> {
    let daemon = daemon_of(&sync("")?, system, "sync")?;
    let wanted = rendered(system, &daemon)?;
    let mut edited = wanted.clone();
    for byte in edited.values_mut().filter_map(|bytes| bytes.first_mut()) {
        *byte ^= 0x20;
    }
    let want = vec![Change { name: SYNC.to_owned(), scope: Scope::User, act: Act::Reload(wanted), upload: None, ready: None }];
    assert_eq!(plan(system, &[(daemon, RUNNING_JOB)], &edited, &[])?, want, "each file's first byte changed");
    Ok(())
}

#[test]
fn every_daemon_and_every_file_of_its_prefix_takes_its_changes_in_byte_order_of_names() -> Result<(), Failure> {
    // Rows written out of name order, so a plan in document order fails (rule [11] of `STANDARD.md` section 02).
    let document = local(
        r#"{"id":"daemon:sync","command":["/opt/sync/sync"]},
           {"id":"daemon:net","command":["/opt/net/net"]},
           {"id":"daemon:watch","command":["/opt/watch/watch"],"keep":{"start":"manual"}},
           {"id":"daemon:cache","command":["/opt/cache/cache"]}"#,
    )?;
    let daemons = resolved_daemons(&document, Os::Macos)?;
    let of = |name: &str| rendered(Os::Macos, &daemon_of(&document, Os::Macos, name)?);
    let (sync, net, watch, cache) = (of("sync")?, of("net")?, of("watch")?, of("cache")?);
    let statuses = BTreeMap::from([("sync", RUNNING_JOB), ("net", RUNNING_JOB), ("watch", Status::Unloaded), ("cache", Status::Unloaded)]);
    let wanted = daemons.iter().map(|daemon| (daemon.clone(), statuses.get(daemon.id.name.as_ref()).copied().unwrap_or(Status::Unloaded))).collect::<Vec<_>>();
    let agents = |name: &str| format!("/Users/dev/Library/LaunchAgents/zirbana.{name}.plist");
    let (old, lima, shop) = (agents("tools.local.old"), agents("lima"), agents("shop.local.sync"));
    let mut files = net;
    files.extend(
        [(agents("tools.local.sync"), b"<sync, edited>".to_vec()), (old.clone(), b"<old>".to_vec()), (lima, b"<lima>".to_vec()), (shop, b"<shop>".to_vec())]
            .map(|(path, bytes)| (PathBuf::from(path), bytes)),
    );
    let change = |name: &str, act| Change { name: format!("zirbana.tools.local.{name}"), scope: Scope::User, act, upload: None, ready: None };
    // Each removal comes before every wanted daemon's change, so a port or a file it frees is free when the next daemon loads (DESIGN 08.4[02]).
    let want = vec![
        removal("zirbana.tools.local.old", Scope::User, &[&old]),
        change("cache", Act::Load(cache)),
        change("net", Act::Unchanged),
        change("sync", Act::Reload(sync)),
        change("watch", Act::Write(watch)),
    ];
    assert_eq!(plan(Os::Macos, &wanted, &files, &[])?, want, "four rows of each kind, a stray file, and two files outside the prefix");
    Ok(())
}

/// A daemon's change comes after the change of each daemon its `after` names, so systemd holds the unit its `Wants=` names when it starts and a
/// probe that reads that daemon finds it running (DESIGN 08.3[08], [225]); daemons no `after` orders keep byte order of names.
#[test]
fn daemon_takes_its_change_after_each_daemon_it_starts_after() -> Result<(), Failure> {
    let document = local(
        r#"{"id":"daemon:api","command":["/opt/api/api"],"after":["daemon:db"]},
           {"id":"daemon:cache","command":["/opt/cache/cache"],"after":["daemon:api"]},
           {"id":"daemon:db","command":["/opt/db/db"]},
           {"id":"daemon:web","command":["/opt/web/web"]}"#,
    )?;
    let daemons = resolved_daemons(&document, Os::Linux)?.into_iter().map(|daemon| (daemon, Status::Unloaded)).collect::<Vec<_>>();
    let order = plan(Os::Linux, &daemons, &BTreeMap::new(), &[])?.into_iter().map(|change| change.name).collect::<Vec<_>>();
    assert_eq!(order, ["db", "web", "api", "cache"].map(|name| format!("zirbana.tools.local.{name}")), "cache after api after db, web after nothing");
    Ok(())
}

/// A load and a reload carry the probe `apply` waits on before the next change, and a change that starts nothing carries none (DESIGN [225]).
#[rstest]
#[case::load(Held::Absent, Status::Unloaded, true)]
#[case::reload(Held::Edited, RUNNING_JOB, true)]
#[case::unchanged(Held::Wanted, RUNNING_JOB, false)]
fn load_and_reload_carry_the_probe_of_their_daemon(#[case] file: Held, #[case] status: Status, #[case] waits: bool) -> Result<(), Failure> {
    let (changes, _) = planned_sync(Os::Macos, r#","keep":{"ready":{"tcp":9100,"within":"30s"}}"#, &[file], status)?;
    let probe = Ready::Tcp(TcpProbe { tcp: const { NonZero::new(9100).unwrap() }, within: Duration::try_from(30.seconds())? });
    assert_eq!(changes.into_iter().map(|change| change.ready).collect::<Vec<_>>(), [waits.then(|| Box::new(probe))], "held: {file:?}, job: {status:?}");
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
#[case::manual_property_list_under_user_scope(Scope::User, MAC_HOME, Own::Job { name: "zirbana.tools.local.sync" }, "/Users/dev/.zirbana/daemons/zirbana.tools.local.sync.plist")]
#[case::uploaded_binary_under_user_scope(Scope::User, MAC_HOME, Own::Upload { name: "zirbana.tools.local.sync", file: "syncd" }, "/Users/dev/.zirbana/daemons/zirbana.tools.local.sync/syncd")]
#[case::own_copy_under_system_scope(Scope::System, LINUX_HOME, Own::Engine { version: "1.4.2" }, "/var/lib/zirbana/engine/1.4.2/zirbana")]
#[case::deadline_under_user_scope(Scope::User, MAC_HOME, Own::Deadline { name: "zirbana.tools.local.search" }, "/Users/dev/.zirbana/deadlines/zirbana.tools.local.search")]
#[case::deadline_under_system_scope(Scope::System, LINUX_HOME, Own::Deadline { name: "zirbana.tools.home.search" }, "/var/lib/zirbana/deadlines/zirbana.tools.home.search")]
// The session process listens on `session/<engine version>.sock`, which `tend` tries for each version (DESIGN 12, [242], [252]).
#[case::session_socket_under_user_scope(Scope::User, MAC_HOME, Own::Session { version: "1.4.2" }, "/Users/dev/.zirbana/session/1.4.2.sock")]
fn engine_keeps_each_of_its_files_under_its_own_folder(#[case] scope: Scope, #[case] home: &str, #[case] own: Own<'_>, #[case] want: PathBuf) {
    assert_eq!(kept(scope, Path::new(home), own), want, "DESIGN [205], [226], [236], [239], [241], [242]: {own:?} under {scope:?} of {home}");
}

// --- [TIMER]

/// The `tend` job of a scope on a Mac: a user's in its agents folder and both of its domains (DESIGN [251]), and the system's in its daemons
/// folder and its domain, each running the own copy of its scope (DESIGN [205]).
#[rstest]
#[case::user_agent(Scope::User, "/Users/dev/Library/LaunchAgents/zirbana.tend.785167436a92.plist", &[])]
#[case::system_daemon(
    Scope::System,
    "/Library/LaunchDaemons/zirbana.tend.44fc6530d01d.plist",
    &[
        ("zirbana.tend.785167436a92", "zirbana.tend.44fc6530d01d"),
        ("\t\t<string>Aqua</string>\n\t\t<string>Background</string>\n", "\t\t<string>System</string>\n"),
        ("/Users/dev/.zirbana/engine/1.4.2/zirbana", "/var/lib/zirbana/engine/1.4.2/zirbana"),
        // A system timer sweeps the system's folder, which names no home (DESIGN 08.5, [205]).
        ("\t\t<string>--home</string>\n\t\t<string>/Users/dev</string>\n", "\t\t<string>--system</string>\n"),
    ]
)]
fn tend_on_a_mac_is_a_calendar_agent_running_the_own_copy(#[case] scope: Scope, #[case] path: &str, #[case] edits: &[(&str, &str)]) -> Result<(), Failure> {
    /// The property list of the timer of `MAC_HOME`'s folder for engine 1.4.2, its name ending in the first twelve hex digits of
    /// `printf %s /Users/dev/.zirbana | shasum -a 256` and the system's in those of `/var/lib/zirbana`, written by hand in the form
    /// `plutil -convert xml1` writes: the own copy, `tend`, and the home it sweeps (DESIGN 08.4[07], [241], [488]),
    /// at minutes 0, 15, 30, and 45 (DESIGN 08.5, [250]), in both domains of a user (DESIGN [251]), at low I/O priority
    /// and `Nice` 1 as `com.apple.newsyslog` runs.
    const TEND_AGENT: &str = concat!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n",
        "<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n",
        "<plist version=\"1.0\">\n",
        "<dict>\n",
        "\t<key>Label</key>\n",
        "\t<string>zirbana.tend.785167436a92</string>\n",
        "\t<key>LimitLoadToSessionType</key>\n",
        "\t<array>\n",
        "\t\t<string>Aqua</string>\n",
        "\t\t<string>Background</string>\n",
        "\t</array>\n",
        "\t<key>LowPriorityIO</key>\n",
        "\t<true/>\n",
        "\t<key>Nice</key>\n",
        "\t<integer>1</integer>\n",
        "\t<key>ProgramArguments</key>\n",
        "\t<array>\n",
        "\t\t<string>/Users/dev/.zirbana/engine/1.4.2/zirbana</string>\n",
        "\t\t<string>tend</string>\n",
        "\t\t<string>--home</string>\n",
        "\t\t<string>/Users/dev</string>\n",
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
    let files = timer(Os::Macos, scope, Path::new(MAC_HOME), "1.4.2")?;
    let want = held(&[(path, edited(TEND_AGENT, edits)?.as_bytes())]);
    assert_eq!(files, want, "DESIGN 08.5, [241], [250], [251]: engine 1.4.2 under {scope:?} of {MAC_HOME}");
    Ok(())
}

/// A timer unit and the service it starts, as decision [250] states the timer, each compared as the lines of each section.
#[rstest]
#[case::user_timer_of_a_linux_computer(
    Scope::User,
    LINUX_HOME,
    "/home/dev/.config/systemd/user",
    "zirbana.tend.43e915c1557a",
    "[Service]\nType=oneshot\nExecStart=/home/dev/.zirbana/engine/1.4.2/zirbana tend --home /home/dev\nNice=1\nIOSchedulingClass=idle\n"
)]
// A machine's baseline holds a system timer (DESIGN [251]), its own copy in `/var/lib/zirbana` (DESIGN [205]), sweeping that folder and naming
// no home.
#[case::system_timer_of_a_machine(
    Scope::System,
    LINUX_HOME,
    "/etc/systemd/system",
    "zirbana.tend.44fc6530d01d",
    "[Service]\nType=oneshot\nExecStart=/var/lib/zirbana/engine/1.4.2/zirbana tend --system\nNice=1\nIOSchedulingClass=idle\n"
)]
// A home past the characters a unit writes bare is quoted as the program is, its `%` doubled, and its `$` written once in the program and doubled
// in the argument that names the home (DESIGN [384]).
#[case::home_needing_quotes(
    Scope::User,
    "/home/d $v%1",
    "/home/d $v%1/.config/systemd/user",
    "zirbana.tend.77dea9c45d77",
    "[Service]\nType=oneshot\nExecStart=\"/home/d $v%%1/.zirbana/engine/1.4.2/zirbana\" tend --home \"/home/d $$v%%1\"\nNice=1\nIOSchedulingClass=idle\n"
)]
fn tend_on_linux_is_a_persistent_timer_running_the_own_copy(#[case] scope: Scope, #[case] home: &str, #[case] folder: &str, #[case] name: &str, #[case] service: &str) -> Result<(), Failure> {
    let files = timer(Os::Linux, scope, Path::new(home), "1.4.2")?.into_iter().map(|(path, bytes)| Ok((path, sections(&String::from_utf8(bytes)?)))).collect::<Result<Vec<_>, Failure>>()?;
    let timer = sections("[Timer]\nOnCalendar=*:0/15\nPersistent=true\n\n[Install]\nWantedBy=timers.target\n");
    // Each name ends in the first twelve hex digits of `printf %s <engine folder> | shasum -a 256` (DESIGN [488]).
    let want = [("service", sections(service)), ("timer", timer)].map(|(extension, lines)| (Path::new(folder).join(format!("{name}.{extension}")), lines));
    assert_eq!(files, want, "DESIGN 08.5, [250], 08.4[07], [241]: engine 1.4.2 under {home}");
    Ok(())
}
