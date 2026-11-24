//! The pure half of the supervisor driver: the property list launchd reads and the unit systemd reads for a daemon `resolved` gives, the status
//! `launchctl list` prints, the folder the engine keeps its own files in, and the arithmetic of a lifetime.
//!
//! Written ahead of its code from `DESIGN.md` sections 08.2 to 08.4 and 11, decisions [102], [205], [220], [226], [227], [230], [232], [233],
//! [236] to [239], [241], [252], [382] to [386], and [391] of its section 16, and `SHAPE.md` section 03.4. The interface these tests call, in
//! `zirbana_planner::supervisor`, with no file written, no job loaded, and no clock read:
//! - `property_list(backend, environment, daemon, home)`: the bytes of the property list of a resolved daemon, a
//!   `zirbana_document::Daemon<zirbana_resolver::Keep>`
//! - `unit(backend, environment, daemon, home)`: a `Unit` holding the text of the daemon's service unit and of the environment file it names
//! - `status(label, exit, output)`: the `Status` that `launchctl list <label>` printed with that exit code, or an error naming the label, exit, and
//!   output
//! - `kept(scope, home, own)`: where the engine keeps one of its own files, an `Own`: its folder, a daemon's log, uploaded file, or environment file,
//!   its own copy, or a container's deadline
//! - `deadline(created, time)`, `renewed(deadline, now, time)`, and `expired(deadline, now)`: a first deadline, a renewal, and expiry at an instant
//!
//! `property_list` and `unit` write what the resolver leaves to the host where a daemon states none: a default `PATH`, the engine's folder as its
//! folder, and no user (decision [391]). No stage writes a default stop signal, so a unit states `KillSignal=` only where the daemon states a signal,
//! and systemd's own `SIGTERM` stands otherwise (decision [386]). Both write `command` as given: the supervisor driver makes a bare program absolute
//! before them, along its host's `PATH` or as the uploaded file of `binary` (decisions [232] and [383]).
//!
//! A property list is compared byte for byte in the form `plutil -convert xml1` writes, keys in byte order, as decision [230] states. A unit and an
//! environment file are compared as the lines of each section in one order, since no line orders sections or directives.
//!
//! Owed elsewhere, and tested nowhere here:
//! - The two refusals of decision [383], which the next landing over `crates/document` writes: a program holding `/` past its first character, a
//!   `Value` refusal at its path, and a program that differs from its uploaded file's name, a refusal at check
//! - The pure parts of the driver slice: `zirbana.colima` (decision [209]), `zirbana.tend` (decisions [49], [250], [251]), the domain and folder of a
//!   job (decision [231]), removal by prefix (decision [240]), and the deadline file with traffic renewal (decisions [20], [50], [226], [228])

use core::error::Error;
use core::num::NonZero;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use jiff::{SignedDuration, Span, Timestamp, ToSpan as _};
use proptest::prelude::{Strategy as _, any, prop_assert, prop_assert_eq, prop_oneof, proptest};
use rstest::rstest;
use zirbana_document::{Daemon, Document, DocumentError, Scope, decoded};
use zirbana_planner::supervisor::{Own, Status, Unit, deadline, expired, kept, property_list, renewed, status, unit};
use zirbana_resolver::{Keep, Resources, System, resolved};
use zirbana_types::{Duration, Name};

const ENGINE: &str = env!("CARGO_PKG_VERSION");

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

/// `KeepAlive` of a daemon restarted on failure alone, the default of a daemon (DESIGN 08.2[02], 08.2 kept thing [01]).
const KEEP_ALIVE_ON_FAILURE: &str = "\t<key>KeepAlive</key>\n\t<dict>\n\t\t<key>SuccessfulExit</key>\n\t\t<false/>\n\t</dict>\n";

/// A golden document with `<version>` written as the engine's, decoded.
fn golden(document: &str) -> Result<Document, DocumentError> { decoded(document.replace("<version>", ENGINE).as_bytes()) }

/// A document of backend `tools` whose `local` holds the daemon `sync` of command `/opt/sync/sync --watch`, with these fields after its command.
fn sync(fields: &str) -> Result<Document, DocumentError> {
    decoded(format!(r#"{{"schema":"{ENGINE}","backend":"tools","local":{{"daemons":[{{"id":"daemon:sync","command":["/opt/sync/sync","--watch"]{fields}}}]}}}}"#).as_bytes())
}

/// The daemon of this name in a document, as `resolved` gives it on a system: the one place the suite builds a resolved daemon and reads a field of it.
fn daemon_of(document: &Document, system: System, name: &str) -> Result<Daemon<Keep>, Box<dyn Error>> {
    let Resources { containers: _, daemons, instances: _ } = resolved(document, system).map_err(|refusals| refusals.iter().map(ToString::to_string).collect::<Vec<_>>().join("\n"))?;
    let name = Name::try_new(name)?;
    daemons.into_iter().find(|daemon| daemon.id.name == name).ok_or_else(|| format!("no daemon `{name}` resolved").into())
}

/// The property list of the daemon `sync` of a document in `local`, on a Mac whose user's home is `MAC_HOME`, as text.
fn plist_of(document: &Document) -> Result<String, Box<dyn Error>> {
    Ok(String::from_utf8(property_list(&document.backend, &Name::try_new("local")?, &daemon_of(document, System::Mac, "sync")?, Path::new(MAC_HOME))?)?)
}

/// The unit of the daemon `sync` of a document in `local`, on Linux whose user's home is `LINUX_HOME`.
fn unit_of(document: &Document) -> Result<Unit, Box<dyn Error>> { Ok(unit(&document.backend, &Name::try_new("local")?, &daemon_of(document, System::Linux, "sync")?, Path::new(LINUX_HOME))) }

/// A golden text with each fragment replaced by the text after it, each fragment found exactly once first, so a row cannot pass on a fragment its golden lacks.
fn edited(golden: &str, edits: &[(&str, &str)]) -> Result<String, String> {
    edits.iter().try_fold(golden.to_owned(), |text, (old, new)| match text.matches(old).count() {
        1 => Ok(text.replacen(old, new, 1)),
        found => Err(format!("fragment `{old}` found {found} times")),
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

/// Each daemon a unit's `[Unit]` section names under a directive, one line each or one list, since no line fixes either form (DESIGN [382]), sorted
/// and with each repeat kept, so a daemon named twice is seen.
fn named(service: &str, directive: &str) -> Vec<String> {
    let prefix = format!("{directive}=");
    let mut named = sections(service).remove("Unit").unwrap_or_default().iter().filter_map(|line| line.strip_prefix(&prefix)).flat_map(str::split_whitespace).map(str::to_owned).collect::<Vec<_>>();
    named.sort();
    named
}

// --- [GOLDEN]

#[rstest]
#[case::user_scope(include_str!("../fixtures/daemon-user-bare/document.json"), include_str!("../fixtures/daemon-user-bare/launchd.plist"))]
#[case::system_scope(include_str!("../fixtures/daemon-system-bare/document.json"), include_str!("../fixtures/daemon-system-bare/launchd.plist"))]
#[case::every_field_launchd_honors_under_user_scope(include_str!("../fixtures/daemon-user-full-mac/document.json"), include_str!("../fixtures/daemon-user-full-mac/launchd.plist"))]
#[case::every_field_launchd_honors_under_system_scope(include_str!("../fixtures/daemon-system-full-mac/document.json"), include_str!("../fixtures/daemon-system-full-mac/launchd.plist"))]
fn golden_document_renders_its_golden_property_list(#[case] document: &str, #[case] want: &str) -> Result<(), Box<dyn Error>> {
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
fn golden_document_renders_its_golden_unit_and_environment_file(#[case] document: &str, #[case] service: &str, #[case] environment: &str) -> Result<(), Box<dyn Error>> {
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
#[case::ready_on_a_port(r#","keep":{"ready":{"tcp":9100,"within":"30s"}}"#, &[])]
#[case::ready_on_a_path(r#","keep":{"ready":{"http":":9100/metrics"}}"#, &[])]
#[case::ready_on_a_command(r#","keep":{"ready":{"exec":["/opt/sync/sync","--check"]}}"#, &[])]
// launchd sends `TERM` then `KILL` alone, and no key states a signal (DESIGN 08.2[05]).
#[case::stop_signal_stated(r#","keep":{"stop":{"signal":"TERM"}}"#, &[])]
// `stop.within` rounded up to whole seconds, a day counting 24 hours (DESIGN [220]).
#[case::stop_within_one_nanosecond(r#","keep":{"stop":{"within":"1ns"}}"#, &[("<integer>10</integer>", "<integer>1</integer>")])]
#[case::stop_within_half_a_second(r#","keep":{"stop":{"within":"500ms"}}"#, &[("<integer>10</integer>", "<integer>1</integer>")])]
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
fn each_daemon_field_becomes_its_launchd_key(#[case] fields: &str, #[case] edits: &[(&str, &str)]) -> Result<(), Box<dyn Error>> {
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
fn command_becomes_program_arguments_in_its_order(#[case] command: &str, #[case] arguments: &str) -> Result<(), Box<dyn Error>> {
    let document = golden(&format!(r#"{{"schema":"<version>","backend":"tools","local":{{"daemons":[{{"id":"daemon:sync","command":{command}}}]}}}}"#))?;
    let want = edited(MAC_BARE, &[("\t\t<string>/opt/sync/sync</string>\n\t\t<string>--watch</string>\n", arguments)])?;
    assert_eq!(plist_of(&document)?, want, "property list of the daemon `sync` with command: {command}");
    Ok(())
}

#[test]
fn property_list_names_the_backend_the_environment_and_the_daemon_under_its_home() -> Result<(), Box<dyn Error>> {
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
    let daemon = daemon_of(&document, System::Mac, "indexer")?;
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
#[case::stop_within_half_a_second(r#","keep":{"stop":{"within":"500ms"}}"#, &[("TimeoutStopSec=10", "TimeoutStopSec=1")])]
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
fn each_daemon_field_becomes_its_systemd_directive(#[case] fields: &str, #[case] edits: &[(&str, &str)]) -> Result<(), Box<dyn Error>> {
    let rendered = unit_of(&sync(fields)?)?;
    assert_eq!(sections(&rendered.service), sections(&edited(LINUX_BARE, edits)?), "unit of the daemon `sync` with fields: {fields}");
    assert_eq!(sections(&rendered.environment), sections(LINUX_BARE_ENVIRONMENT), "environment file of the daemon `sync` with fields: {fields}");
    Ok(())
}

/// Every stated signal is written, `TERM` among them, though it is systemd's own default (DESIGN [382]).
#[rstest]
fn every_signal_becomes_the_kill_signal_of_its_unit(#[values("HUP", "INT", "QUIT", "KILL", "USR1", "USR2", "TERM", "WINCH")] signal: &str) -> Result<(), Box<dyn Error>> {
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
#[case::stated_path_replaces_the_default(r#","env":{"PATH":"/opt/bin"}"#, &[("PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin", "PATH=/opt/bin")])]
#[case::stated_path_needing_quotes(r#","env":{"PATH":"/opt/my bin:/usr/bin"}"#, &[("PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin", "PATH=\"/opt/my bin:/usr/bin\"")])]
fn each_variable_becomes_a_line_of_the_environment_file(#[case] fields: &str, #[case] edits: &[(&str, &str)]) -> Result<(), Box<dyn Error>> {
    let rendered = unit_of(&sync(fields)?)?;
    assert_eq!(sections(&rendered.environment), sections(&edited(LINUX_BARE_ENVIRONMENT, edits)?), "environment file of the daemon `sync` with fields: {fields}");
    assert_eq!(sections(&rendered.service), sections(LINUX_BARE), "unit of the daemon `sync` with fields: {fields}");
    Ok(())
}

#[rstest]
#[case::one_daemon(r#"["daemon:net"]"#, &["zirbana.tools.local.net.service"])]
#[case::two_daemons(r#"["daemon:net","daemon:cache"]"#, &["zirbana.tools.local.cache.service", "zirbana.tools.local.net.service"])]
fn daemon_after_others_orders_and_wants_each_unit(#[case] after: &str, #[case] want: &[&str]) -> Result<(), Box<dyn Error>> {
    let document = golden(&format!(
        r#"{{"schema":"<version>","backend":"tools","local":{{"daemons":[
            {{"id":"daemon:sync","command":["/opt/sync/sync","--watch"],"after":{after}}},
            {{"id":"daemon:net","command":["/opt/net/net"]}},
            {{"id":"daemon:cache","command":["/opt/cache/cache"]}}
        ]}}}}"#
    ))?;
    let service = unit_of(&document)?.service;
    assert_eq!(named(&service, "After"), want, "DESIGN 08.3[08], [382]: `After=` of a daemon after {after}");
    assert_eq!(named(&service, "Wants"), want, "DESIGN 08.3[08], [382]: `Wants=` of a daemon after {after}");
    Ok(())
}

#[test]
fn unit_names_the_backend_the_environment_and_the_daemon_under_its_home() -> Result<(), Box<dyn Error>> {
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
    let daemon = daemon_of(&document, System::Linux, "exporter")?;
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
#[case::program_needing_quotes(r#"["/opt/my $dir/sync%1","--watch"]"#, r#"ExecStart="/opt/my $$dir/sync%%1" --watch"#)]
fn command_becomes_exec_start_in_its_order(#[case] command: &str, #[case] line: &str) -> Result<(), Box<dyn Error>> {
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
#[case::exited_with_a_code("zirbana.test.exited", 0, EXITED, Status::Exited { code: 3 })]
// A process id inside an argument is no key of the job (DESIGN [233]).
#[case::exited_with_a_process_id_in_its_arguments(
    "zirbana.test.exited",
    0,
    "{\n\t\"Label\" = \"zirbana.test.exited\";\n\t\"LastExitStatus\" = 768;\n\t\"ProgramArguments\" = (\n\t\t\"/bin/echo\";\n\t\t\"\\\"PID\\\" = 999;\";\n\t);\n};\n",
    Status::Exited { code: 3 }
)]
// Exit 113 decides alone, whatever the output holds.
#[case::not_loaded("zirbana.test.absent", 113, "Could not find service \"zirbana.test.absent\" in domain for port\n", Status::Unloaded)]
#[case::not_loaded_with_no_output("zirbana.test.absent", 113, "", Status::Unloaded)]
#[case::not_loaded_beside_a_printed_job("zirbana.test.absent", 113, RUNNING, Status::Unloaded)]
fn launchctl_list_decodes_into_the_status_of_its_job(#[case] label: &str, #[case] exit: i32, #[case] output: &str, #[case] want: Status) -> Result<(), Box<dyn Error>> {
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
#[case::negative_wait_status(0, "{\n\t\"Label\" = \"zirbana.test.negative\";\n\t\"LastExitStatus\" = -1;\n};\n")]
// A wait status holds 16 bits.
#[case::wait_status_past_sixteen_bits(0, "{\n\t\"Label\" = \"zirbana.test.big\";\n\t\"LastExitStatus\" = 65536;\n};\n")]
fn launchctl_list_of_another_exit_or_no_status_fails_naming_its_label_exit_and_output(#[case] exit: i32, #[case] output: &str) -> Result<(), Box<dyn Error>> {
    let label = "zirbana.tools.local.sync";
    let message = status(label, exit, output).err().ok_or_else(|| format!("a status read from exit {exit}, output: {output}"))?.to_string();
    assert!(
        message.contains(label) && message.contains(&exit.to_string()) && message.contains(output.trim()),
        "DESIGN [233]: an error naming `{label}`, exit {exit}, and output `{output}`, got: {message}"
    );
    Ok(())
}

/// Every exit code of a job's last run decodes from its wait status, the code shifted up 8 bits (DESIGN [233]).
#[test]
fn every_exit_code_decodes_from_its_wait_status() -> Result<(), Box<dyn Error>> {
    assert!(EXITED.contains("\t\"LastExitStatus\" = 768;\n"), "the copied text holds its wait status");
    for code in 0..=u8::MAX {
        let output = EXITED.replace("\t\"LastExitStatus\" = 768;\n", &format!("\t\"LastExitStatus\" = {};\n", u32::from(code) << 8));
        assert_eq!(status("zirbana.test.exited", 0, &output)?, Status::Exited { code }, "output: {output}");
    }
    Ok(())
}

/// Every signal that ended a job's last run decodes from its wait status, the low 7 bits, with or without the core dump bit 0x80 (DESIGN [233]).
#[test]
fn every_signal_decodes_from_its_wait_status() -> Result<(), Box<dyn Error>> {
    assert!(EXITED.contains("\t\"LastExitStatus\" = 768;\n"), "the copied text holds its wait status");
    for (signal, dumped) in (1_u8..=31).flat_map(|number| [(number, number), (number, number | 0x80)]) {
        let output = EXITED.replace("\t\"LastExitStatus\" = 768;\n", &format!("\t\"LastExitStatus\" = {dumped};\n"));
        assert_eq!(status("zirbana.test.exited", 0, &output)?, Status::Signalled { signal: NonZero::new(signal).ok_or("a signal above zero")? }, "output: {output}");
    }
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
// An uploaded binary keeps its file's base name inside its daemon's folder (DESIGN [383]).
#[case::uploaded_binary_under_user_scope(Scope::User, MAC_HOME, Own::Upload { name: "zirbana.tools.local.sync", file: "syncd" }, "/Users/dev/.zirbana/daemons/zirbana.tools.local.sync/syncd")]
#[case::uploaded_binary_under_system_scope(
    Scope::System,
    LINUX_HOME,
    Own::Upload { name: "zirbana.tools.home.exporter", file: "exporter" },
    "/var/lib/zirbana/daemons/zirbana.tools.home.exporter/exporter"
)]
#[case::environment_file_under_user_scope(Scope::User, LINUX_HOME, Own::Environment { name: "zirbana.tools.local.sync" }, "/home/dev/.zirbana/daemons/zirbana.tools.local.sync.env")]
#[case::environment_file_under_system_scope(Scope::System, LINUX_HOME, Own::Environment { name: "zirbana.tools.home.exporter" }, "/var/lib/zirbana/daemons/zirbana.tools.home.exporter.env")]
#[case::own_copy_under_user_scope(Scope::User, MAC_HOME, Own::Engine { version: "1.4.2" }, "/Users/dev/.zirbana/engine/1.4.2/zirbana")]
#[case::own_copy_under_system_scope(Scope::System, LINUX_HOME, Own::Engine { version: "1.4.2" }, "/var/lib/zirbana/engine/1.4.2/zirbana")]
#[case::deadline_on_a_mac(Scope::User, MAC_HOME, Own::Deadline { name: "zirbana.tools.local.search" }, "/Users/dev/.zirbana/deadlines/zirbana.tools.local.search")]
#[case::deadline_on_a_machine(Scope::System, LINUX_HOME, Own::Deadline { name: "zirbana.tools.home.search" }, "/var/lib/zirbana/deadlines/zirbana.tools.home.search")]
fn engine_keeps_each_of_its_files_under_its_own_folder(#[case] scope: Scope, #[case] home: &str, #[case] own: Own<'_>, #[case] want: &str) {
    assert_eq!(kept(scope, Path::new(home), own), PathBuf::from(want), "DESIGN [205], [226], [236], [239], [241], [383]: home {home}, want {want}");
}

// --- [LIFETIME]

#[rstest]
#[case::one_nanosecond("2026-11-24T10:00:00.999999999Z", 1.nanosecond(), "2026-11-24T10:00:01Z")]
#[case::one_second("2026-11-24T10:00:00Z", 1.second(), "2026-11-24T10:00:01Z")]
#[case::half_a_second_from_a_fraction("2026-11-24T10:00:00.750Z", 500.milliseconds(), "2026-11-24T10:00:01.250Z")]
#[case::an_hour_and_a_half("2026-11-24T10:00:00Z", 1.hour().minutes(30), "2026-11-24T11:30:00Z")]
#[case::two_days("2026-11-24T10:00:00Z", 2.days(), "2026-11-26T10:00:00Z")]
#[case::one_week("2026-11-24T10:00:00Z", 1.week(), "2026-12-01T10:00:00Z")]
// New York leaves daylight time on 2026-11-01, and a deadline in UTC counts 48 hours across it.
#[case::two_days_across_a_change_of_clocks("2026-10-31T12:00:00Z", 2.days(), "2026-11-02T12:00:00Z")]
#[case::across_a_year_end("2026-12-31T23:00:00Z", 2.hours(), "2027-01-01T01:00:00Z")]
#[case::across_a_leap_day("2028-02-28T12:00:00Z", 1.day(), "2028-02-29T12:00:00Z")]
fn first_deadline_is_its_creation_plus_its_stated_time_in_utc(#[case] created: Timestamp, #[case] time: Span, #[case] want: Timestamp) -> Result<(), Box<dyn Error>> {
    assert_eq!(deadline(created, Duration::try_from(time)?)?, want, "DESIGN [226]: created {created}, time {time}");
    Ok(())
}

#[test]
fn first_deadline_past_the_last_instant_fails() -> Result<(), Box<dyn Error>> {
    let created = Timestamp::MAX.checked_sub(SignedDuration::from_secs(1))?;
    assert_eq!(deadline(created, Duration::try_from(2.seconds())?).ok(), None, "DESIGN [226]: a deadline 2 seconds after {created}");
    Ok(())
}

#[rstest]
#[case::a_nanosecond_before_its_deadline("2026-11-26T09:59:59.999999999Z", false)]
// "past its deadline" (DESIGN [252]) and "removed after a stated time" (DESIGN 11): the deadline itself is not past it.
#[case::at_its_deadline("2026-11-26T10:00:00Z", false)]
#[case::a_nanosecond_after_its_deadline("2026-11-26T10:00:00.000000001Z", true)]
fn expiring_thing_has_expired_once_an_instant_is_past_its_deadline(#[case] now: Timestamp, #[case] want: bool) -> Result<(), Box<dyn Error>> {
    assert_eq!(expired("2026-11-26T10:00:00Z".parse()?, now), want, "deadline 2026-11-26T10:00:00Z, now {now}");
    Ok(())
}

/// A renewal moves a deadline to the later of itself and now plus the stated time, written only when that moves it by more than 5% of that time (DESIGN [227]).
/// Ten seconds' 5% is 500 milliseconds, an hour's is 3 minutes, two days' is 2 hours 24 minutes, 21 nanoseconds' is 1.05, and 200 days', past 2^53
/// nanoseconds, is 10 days.
#[rstest]
#[case::now_plus_time_before_the_deadline("2026-11-24T10:00:00Z", "2026-11-24T08:00:00Z", 1.hour(), _)]
#[case::now_plus_time_at_the_deadline("2026-11-24T10:00:00Z", "2026-11-24T09:00:00Z", 1.hour(), _)]
#[case::moved_by_a_second_less_than_five_percent("2026-11-24T10:00:00Z", "2026-11-24T09:02:59Z", 1.hour(), _)]
#[case::moved_by_exactly_five_percent("2026-11-24T10:00:00Z", "2026-11-24T09:03:00Z", 1.hour(), _)]
#[case::moved_by_a_second_more_than_five_percent("2026-11-24T10:00:00Z", "2026-11-24T09:03:01Z", 1.hour(), "2026-11-24T10:03:01Z")]
#[case::ten_seconds_moved_by_exactly_five_percent("2026-11-24T10:00:10Z", "2026-11-24T10:00:00.500Z", 10.seconds(), _)]
#[case::ten_seconds_moved_by_a_nanosecond_more("2026-11-24T10:00:10Z", "2026-11-24T10:00:00.500000001Z", 10.seconds(), "2026-11-24T10:00:10.500000001Z")]
#[case::one_nanosecond_moved_by_one_nanosecond("2026-11-24T10:00:00Z", "2026-11-24T10:00:00Z", 1.nanosecond(), "2026-11-24T10:00:00.000000001Z")]
#[case::twenty_one_nanoseconds_moved_by_one("2026-11-24T10:00:00.000000021Z", "2026-11-24T10:00:00.000000001Z", 21.nanoseconds(), _)]
#[case::twenty_one_nanoseconds_moved_by_two("2026-11-24T10:00:00.000000021Z", "2026-11-24T10:00:00.000000002Z", 21.nanoseconds(), "2026-11-24T10:00:00.000000023Z")]
#[case::already_past_the_deadline("2026-11-24T10:00:00Z", "2026-11-24T10:30:00Z", 1.hour(), "2026-11-24T11:30:00Z")]
#[case::two_days_moved_by_exactly_five_percent("2026-11-26T10:00:00Z", "2026-11-24T12:24:00Z", 2.days(), _)]
#[case::two_days_moved_by_a_second_more("2026-11-26T10:00:00Z", "2026-11-24T12:24:01Z", 2.days(), "2026-11-26T12:24:01Z")]
#[case::two_hundred_days_moved_by_exactly_five_percent("2027-06-12T00:00:00Z", "2026-12-04T00:00:00Z", 200.days(), _)]
#[case::two_hundred_days_moved_by_a_nanosecond_more("2027-06-12T00:00:00Z", "2026-12-04T00:00:00.000000001Z", 200.days(), "2027-06-22T00:00:00.000000001Z")]
fn renewal_moves_a_deadline_only_by_more_than_five_percent_of_its_time(
    #[case] deadline: Timestamp,
    #[case] now: Timestamp,
    #[case] time: Span,
    #[case(opt)] want: Option<Timestamp>,
) -> Result<(), Box<dyn Error>> {
    assert_eq!(renewed(deadline, now, Duration::try_from(time)?)?, want, "deadline {deadline}, now {now}, time {time}");
    Ok(())
}

#[test]
fn renewal_past_the_last_instant_fails() -> Result<(), Box<dyn Error>> {
    let deadline = Timestamp::MAX.checked_sub(SignedDuration::from_secs(1))?;
    assert_eq!(renewed(deadline, Timestamp::MAX, Duration::try_from(2.seconds())?).ok(), None, "DESIGN [227]: a renewal 2 seconds after the last instant");
    Ok(())
}

// --- [PROPERTIES]

/// A deadline as its second and nanosecond, a stated time in nanoseconds below a second, up to 30 days, or between 200 and 400 days past 2^53
/// nanoseconds, and how far now plus that time lies past the deadline in nanoseconds, drawn so each band of decision [227] is reached: not later,
/// later by up to 5%, within 10 nanoseconds of 5%, past 5%, and past the whole time.
fn renewal() -> impl proptest::strategy::Strategy<Value = (i64, i32, i128, i128)> {
    let time = prop_oneof![1_i128..=999_999_999, 1_000_000_000_i128..=2_592_000_000_000_000, 17_280_000_000_000_000_i128..=34_560_000_000_000_000];
    (1_700_000_000_i64..=1_900_000_000, 0_i32..1_000_000_000, time).prop_flat_map(|(second, nanosecond, time)| {
        let twentieth = time / 20;
        prop_oneof![-time..=0, 0..=twentieth, (twentieth - 10).max(-time)..=twentieth + 10, twentieth + 1..=time.max(twentieth + 1), time + 1..=time * 2]
            .prop_map(move |moved| (second, nanosecond, time, moved))
    })
}

proptest! {
    /// A job that prints a process id is running as that process, whatever its last run returned and in either order of the two keys (DESIGN [233]).
    #[test]
    fn job_with_a_process_id_is_running_whatever_its_last_run_returned(pid in any::<NonZero<u32>>(), last in 0_u32..=65_535, pid_first in any::<bool>()) {
        prop_assert!(RESTARTED.contains("\t\"LastExitStatus\" = 512;\n\t\"PID\" = 71692;\n"), "the copied text holds a wait status, then a process id");
        let pair = if pid_first { format!("\t\"PID\" = {pid};\n\t\"LastExitStatus\" = {last};\n") } else { format!("\t\"LastExitStatus\" = {last};\n\t\"PID\" = {pid};\n") };
        let output = RESTARTED.replace("\t\"LastExitStatus\" = 512;\n\t\"PID\" = 71692;\n", &pair);
        prop_assert_eq!(status("zirbana.test.restarted", 0, &output)?, Status::Running { pid }, "output: {}", output);
    }

    /// A renewal writes now plus the stated time exactly when that lies past the deadline by more than 5% of the time, and a renewal of that written
    /// deadline at the same instant writes nothing (DESIGN [227]).
    #[test]
    fn renewal_writes_now_plus_its_time_or_nothing((second, nanosecond, nanoseconds, moved) in renewal()) {
        let deadline = Timestamp::new(second, nanosecond)?;
        let span = SignedDuration::from_nanos_i128(nanoseconds);
        let later = deadline.checked_add(SignedDuration::from_nanos_i128(moved))?;
        let (now, time) = (later.checked_sub(span)?, Duration::try_from(Span::try_from(span)?)?);
        let want = (moved * 20 > nanoseconds).then_some(later);
        prop_assert_eq!(renewed(deadline, now, time)?, want, "deadline {}, now {}, time {}ns", deadline, now, nanoseconds);
        prop_assert_eq!(renewed(later, now, time)?, None, "a second renewal of {} at {} for {}ns", later, now, nanoseconds);
    }

    /// A first deadline is creation plus its stated time, alive before and through the deadline itself, and expired a nanosecond past it (DESIGN 11,
    /// [226], [252]).
    #[test]
    fn expiring_thing_is_alive_through_its_first_deadline_and_expired_past_it(
        second in 1_700_000_000_i64..=1_900_000_000,
        nanosecond in 0_i32..1_000_000_000,
        nanoseconds in prop_oneof![1_i128..=999_999_999, 1_000_000_000_i128..=2_592_000_000_000_000],
    ) {
        let created = Timestamp::new(second, nanosecond)?;
        let span = SignedDuration::from_nanos_i128(nanoseconds);
        let first = deadline(created, Duration::try_from(Span::try_from(span)?)?)?;
        prop_assert_eq!(first, created.checked_add(span)?, "deadline of {} plus {}ns", created, nanoseconds);
        prop_assert!(!expired(first, created), "expired at its creation {}, deadline {}", created, first);
        prop_assert!(!expired(first, first.checked_sub(SignedDuration::from_nanos(1))?), "expired a nanosecond before its deadline {}", first);
        prop_assert!(!expired(first, first), "expired at its deadline {}", first);
        prop_assert!(expired(first, first.checked_add(SignedDuration::from_nanos(1))?), "alive a nanosecond past its deadline {}", first);
    }
}
