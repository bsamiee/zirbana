//! The pure half of the supervisor driver: the property list launchd reads and the unit systemd reads for a daemon `resolved` gives, the status
//! `launchctl list` prints, the folder the engine keeps its own files in, and the arithmetic of a lifetime.
//!
//! Written ahead of its code from `DESIGN.md` sections 08 and 11, decisions [20], [49], [50], [112], and [205] to [241] of its section 16, and
//! `SHAPE.md` section 03.4. The interface these tests call, with no file written, no job loaded, and no clock read:
//! - `property_list(backend, environment, daemon, home)`: the text of the daemon's property list
//! - `unit(backend, environment, daemon, home)`: a `Unit` holding the text of the daemon's service unit and of the environment file it names
//! - `status(exit, output)`: the `Status` that `launchctl list <label>` printed with that exit code
//! - `kept(scope, home, own)`: where the engine keeps one of its own files, an `Own`
//! - `deadline(created, time)`, `renewed(deadline, now, time)`, and `expired(deadline, now)`: a first deadline, a renewal, and expiry at an instant
//!
//! Every fallible member returns a `Result` whose error is a `core::error::Error`, and no test reads it, since no line states a refusal of this slice.
//!
//! A property list is compared byte for byte in the form `plutil -convert xml1` writes, keys in order, since decision [235] reads drift by bytes and no
//! line orders keys. A unit and an environment file are compared as the lines of each section in one order, since no line orders sections or directives.

use core::error::Error;
use core::num::NonZero;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use jiff::{SignedDuration, Span, Timestamp, ToSpan as _};
use proptest::prelude::{Strategy as _, prop_assert, prop_assert_eq, proptest};
use rstest::rstest;
use zirbana_document::{Daemon, Document, DocumentError, Scope, decoded};
use zirbana_drivers::{Own, Status, Unit, deadline, expired, kept, property_list, renewed, status, unit};
use zirbana_resolver::{Resources, System, resolved};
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

/// Directives whose value no line states: the path `EnvironmentFile=` names (DESIGN [239]), and the delay `RestartSec=` holds (DESIGN 08.2[02]).
const OPEN: [&str; 2] = ["EnvironmentFile", "RestartSec"];

/// A golden document with `<version>` written as the engine's, decoded.
fn golden(document: &str) -> Result<Document, DocumentError> { decoded(document.replace("<version>", ENGINE).as_bytes()) }

/// A document of backend `tools` whose `local` holds the daemon `sync` of command `/opt/sync/sync --watch`, with these fields after its command.
fn sync(fields: &str) -> Result<Document, DocumentError> {
    decoded(format!(r#"{{"schema":"{ENGINE}","backend":"tools","local":{{"daemons":[{{"id":"daemon:sync","command":["/opt/sync/sync","--watch"]{fields}}}]}}}}"#).as_bytes())
}

/// The daemon `sync` of a document, as `resolved` gives it on a system.
fn resolved_sync(document: &Document, system: System) -> Result<Daemon, Box<dyn Error>> {
    let Resources { containers: _, daemons, instances: _ } = resolved(document, system).map_err(|refusals| refusals.iter().map(ToString::to_string).collect::<Vec<_>>().join("\n"))?;
    let sync = Name::try_new("sync")?;
    daemons.into_iter().find(|daemon| daemon.id.name == sync).ok_or_else(|| Box::<dyn Error>::from("no daemon `sync` resolved"))
}

/// The property list of the daemon `sync` of a document in `local`, on a Mac whose user's home is `MAC_HOME`.
fn plist_of(document: &Document) -> Result<String, Box<dyn Error>> { Ok(property_list(&document.backend, &Name::try_new("local")?, &resolved_sync(document, System::Mac)?, Path::new(MAC_HOME))?) }

/// The unit of the daemon `sync` of a document in `local`, on Linux whose user's home is `LINUX_HOME`.
fn unit_of(document: &Document) -> Result<Unit, Box<dyn Error>> { Ok(unit(&document.backend, &Name::try_new("local")?, &resolved_sync(document, System::Linux)?, Path::new(LINUX_HOME))?) }

/// A golden text with each fragment replaced by the text after it, each fragment found exactly once first, so a row cannot pass on a fragment its golden lacks.
fn edited(golden: &str, edits: &[(&str, &str)]) -> Result<String, String> {
    edits.iter().try_fold(golden.to_owned(), |text, (old, new)| match text.matches(old).count() {
        1 => Ok(text.replacen(old, new, 1)),
        found => Err(format!("fragment `{old}` found {found} times")),
    })
}

/// A unit or an environment file as the lines of each section, each section's lines in one order, and each value of a directive of `OPEN` as `<unspecified>`.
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
            let line = match line.split_once('=') {
                Some((directive, _)) if OPEN.contains(&directive) => format!("{directive}=<unspecified>"),
                Some(_) | None => line.to_owned(),
            };
            sections.entry(current.clone()).or_default().push(line);
        }
    }
    for lines in sections.values_mut() {
        lines.sort();
    }
    sections
}

/// An instant written in RFC 3339.
fn at(text: &str) -> Result<Timestamp, jiff::Error> { text.parse() }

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
#[case::nothing_beyond_the_command("", &[])]
#[case::keep_of_no_field(r#","keep":{}"#, &[])]
#[case::login_stated(r#","keep":{"start":"login"}"#, &[])]
#[case::on_failure_stated(r#","keep":{"restart":"on-failure"}"#, &[])]
#[case::never_restarts(r#","keep":{"restart":"never"}"#, &[(KEEP_ALIVE_ON_FAILURE, "")])]
#[case::always_restarts(r#","keep":{"restart":"always"}"#, &[(KEEP_ALIVE_ON_FAILURE, "\t<key>KeepAlive</key>\n\t<true/>\n")])]
#[case::unlimited_attempts_stated(r#","keep":{"attempts":"unlimited"}"#, &[])]
#[case::ready_on_a_port(r#","keep":{"ready":{"tcp":9100,"within":"30s"}}"#, &[])]
#[case::ready_on_a_path(r#","keep":{"ready":{"http":":9100/metrics"}}"#, &[])]
#[case::ready_on_a_command(r#","keep":{"ready":{"exec":["/opt/sync/sync","--check"]}}"#, &[])]
#[case::term_stated(r#","keep":{"stop":{"signal":"TERM"}}"#, &[])]
#[case::stop_of_no_field(r#","keep":{"stop":{}}"#, &[])]
#[case::stop_within_one_second(r#","keep":{"stop":{"within":"1s"}}"#, &[("<integer>10</integer>", "<integer>1</integer>")])]
#[case::stop_within_seconds(r#","keep":{"stop":{"within":"45s"}}"#, &[("<integer>10</integer>", "<integer>45</integer>")])]
#[case::stop_within_a_minute(r#","keep":{"stop":{"within":"1m"}}"#, &[("<integer>10</integer>", "<integer>60</integer>")])]
#[case::limits_of_no_field(r#","limits":{}"#, &[])]
#[case::one_open_file(
    r#","limits":{"files":1}"#,
    &[
        ("\t<key>KeepAlive</key>\n", "\t<key>HardResourceLimits</key>\n\t<dict>\n\t\t<key>NumberOfFiles</key>\n\t\t<integer>1</integer>\n\t</dict>\n\t<key>KeepAlive</key>\n"),
        ("\t<key>StandardErrorPath</key>\n", "\t<key>SoftResourceLimits</key>\n\t<dict>\n\t\t<key>NumberOfFiles</key>\n\t\t<integer>1</integer>\n\t</dict>\n\t<key>StandardErrorPath</key>\n"),
    ]
)]
#[case::open_files(
    r#","limits":{"files":4096}"#,
    &[
        ("\t<key>KeepAlive</key>\n", "\t<key>HardResourceLimits</key>\n\t<dict>\n\t\t<key>NumberOfFiles</key>\n\t\t<integer>4096</integer>\n\t</dict>\n\t<key>KeepAlive</key>\n"),
        ("\t<key>StandardErrorPath</key>\n", "\t<key>SoftResourceLimits</key>\n\t<dict>\n\t\t<key>NumberOfFiles</key>\n\t\t<integer>4096</integer>\n\t</dict>\n\t<key>StandardErrorPath</key>\n"),
    ]
)]
#[case::no_variable(r#","env":{}"#, &[])]
#[case::one_variable(r#","env":{"LOG":"warn"}"#, &[("\t\t<key>PATH</key>\n", "\t\t<key>LOG</key>\n\t\t<string>warn</string>\n\t\t<key>PATH</key>\n")])]
#[case::variable_of_empty_value(r#","env":{"MODE":""}"#, &[("\t\t<key>PATH</key>\n", "\t\t<key>MODE</key>\n\t\t<string></string>\n\t\t<key>PATH</key>\n")])]
#[case::variables_on_each_side_of_path(
    r#","env":{"QUERY":"a&b<c","LOG":"warn"}"#,
    &[
        ("\t\t<string>/usr/bin:/bin:/usr/sbin:/sbin</string>\n", "\t\t<string>/usr/bin:/bin:/usr/sbin:/sbin</string>\n\t\t<key>QUERY</key>\n\t\t<string>a&amp;b&lt;c</string>\n"),
        ("\t\t<key>PATH</key>\n", "\t\t<key>LOG</key>\n\t\t<string>warn</string>\n\t\t<key>PATH</key>\n"),
    ]
)]
#[case::folder_stated(r#","cwd":"/srv/sync""#, &[("<string>/Users/dev/.zirbana</string>", "<string>/srv/sync</string>")])]
#[case::logs_of_no_field(r#","logs":{}"#, &[])]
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
fn command_becomes_program_arguments_in_its_order(#[case] command: &str, #[case] arguments: &str) -> Result<(), Box<dyn Error>> {
    let document = golden(&format!(r#"{{"schema":"<version>","backend":"tools","local":{{"daemons":[{{"id":"daemon:sync","command":{command}}}]}}}}"#))?;
    let want = edited(MAC_BARE, &[("\t\t<string>/opt/sync/sync</string>\n\t\t<string>--watch</string>\n", arguments)])?;
    assert_eq!(plist_of(&document)?, want, "property list of the daemon `sync` with command: {command}");
    Ok(())
}

#[test]
fn label_names_the_backend_the_environment_and_the_daemon() -> Result<(), Box<dyn Error>> {
    let document = golden(r#"{"schema":"<version>","backend":"search-tools","local":{"daemons":[{"id":"daemon:indexer","command":["/opt/sync/sync","--watch"]}]}}"#)?;
    let indexer = Name::try_new("indexer")?;
    let Resources { containers: _, daemons, instances: _ } = resolved(&document, System::Mac).map_err(|refusals| refusals.iter().map(ToString::to_string).collect::<Vec<_>>().join("\n"))?;
    let daemon = daemons.into_iter().find(|daemon| daemon.id.name == indexer).ok_or("no daemon `indexer` resolved")?;
    let want = edited(
        MAC_BARE,
        &[
            ("<string>zirbana.tools.local.sync</string>", "<string>zirbana.search-tools.local.indexer</string>"),
            ("ErrorPath</key>\n\t<string>/Users/dev/.zirbana/logs/zirbana.tools.local.sync.log", "ErrorPath</key>\n\t<string>/Users/dev/.zirbana/logs/zirbana.search-tools.local.indexer.log"),
            ("OutPath</key>\n\t<string>/Users/dev/.zirbana/logs/zirbana.tools.local.sync.log", "OutPath</key>\n\t<string>/Users/dev/.zirbana/logs/zirbana.search-tools.local.indexer.log"),
        ],
    )?;
    assert_eq!(property_list(&document.backend, &Name::try_new("local")?, &daemon, Path::new(MAC_HOME))?, want, "DESIGN 08.4[01]: `zirbana.<backend>.<environment>.<name>`");
    Ok(())
}

// --- [SYSTEMD]

#[rstest]
#[case::nothing_beyond_the_command("", &[])]
#[case::keep_of_no_field(r#","keep":{}"#, &[])]
#[case::login_stated(r#","keep":{"start":"login"}"#, &[])]
#[case::boot_under_user_scope(r#","keep":{"start":"boot"}"#, &[])]
#[case::on_failure_stated(r#","keep":{"restart":"on-failure"}"#, &[])]
#[case::never_restarts(r#","keep":{"restart":"never"}"#, &[("Restart=on-failure", "Restart=no")])]
#[case::always_restarts(r#","keep":{"restart":"always"}"#, &[("Restart=on-failure", "Restart=always")])]
#[case::unlimited_attempts_stated(r#","keep":{"attempts":"unlimited"}"#, &[])]
#[case::one_attempt(r#","keep":{"attempts":1}"#, &[("StartLimitIntervalSec=0", "StartLimitBurst=1\nStartLimitIntervalSec=infinity")])]
#[case::count_of_attempts(r#","keep":{"attempts":3}"#, &[("StartLimitIntervalSec=0", "StartLimitBurst=3\nStartLimitIntervalSec=infinity")])]
#[case::ready_on_notice(r#","keep":{"ready":"notify"}"#, &[("Type=exec", "Type=notify")])]
#[case::ready_on_a_port(r#","keep":{"ready":{"tcp":9100,"within":"30s"}}"#, &[])]
#[case::ready_on_a_path(r#","keep":{"ready":{"http":":9100/metrics"}}"#, &[])]
#[case::ready_on_a_command(r#","keep":{"ready":{"exec":["/opt/sync/sync","--check"]}}"#, &[])]
#[case::stop_of_no_field(r#","keep":{"stop":{}}"#, &[])]
#[case::stop_within_one_second(r#","keep":{"stop":{"within":"1s"}}"#, &[("TimeoutStopSec=10", "TimeoutStopSec=1")])]
#[case::stop_within_seconds(r#","keep":{"stop":{"within":"45s"}}"#, &[("TimeoutStopSec=10", "TimeoutStopSec=45")])]
#[case::stop_within_a_minute(r#","keep":{"stop":{"within":"1m"}}"#, &[("TimeoutStopSec=10", "TimeoutStopSec=60")])]
#[case::limits_of_no_field(r#","limits":{}"#, &[])]
#[case::memory_in_binary_units(r#","limits":{"memory":"1GiB"}"#, &[("Type=exec", "Type=exec\nMemoryMax=1073741824")])]
#[case::memory_in_decimal_units(r#","limits":{"memory":"100 MB"}"#, &[("Type=exec", "Type=exec\nMemoryMax=100000000")])]
#[case::one_processor(r#","limits":{"cpus":1}"#, &[("Type=exec", "Type=exec\nCPUQuota=100%")])]
#[case::two_processors(r#","limits":{"cpus":2}"#, &[("Type=exec", "Type=exec\nCPUQuota=200%")])]
#[case::one_open_file(r#","limits":{"files":1}"#, &[("Type=exec", "Type=exec\nLimitNOFILE=1")])]
#[case::open_files(r#","limits":{"files":4096}"#, &[("Type=exec", "Type=exec\nLimitNOFILE=4096")])]
#[case::folder_stated(r#","cwd":"/srv/sync""#, &[("WorkingDirectory=/home/dev/.zirbana", "WorkingDirectory=/srv/sync")])]
#[case::logs_of_no_field(r#","logs":{}"#, &[])]
#[case::logs_at_a_stated_size(r#","logs":{"max":"1GiB"}"#, &[])]
fn each_daemon_field_becomes_its_systemd_directive(#[case] fields: &str, #[case] edits: &[(&str, &str)]) -> Result<(), Box<dyn Error>> {
    let rendered = unit_of(&sync(fields)?)?;
    assert_eq!(sections(&rendered.service), sections(&edited(LINUX_BARE, edits)?), "unit of the daemon `sync` with fields: {fields}");
    assert_eq!(sections(&rendered.environment), sections(LINUX_BARE_ENVIRONMENT), "environment file of the daemon `sync` with fields: {fields}");
    Ok(())
}

#[rstest]
fn every_signal_becomes_the_kill_signal_of_its_unit(#[values("HUP", "INT", "QUIT", "KILL", "USR1", "USR2", "TERM", "WINCH")] signal: &str) -> Result<(), Box<dyn Error>> {
    let fields = format!(r#","keep":{{"stop":{{"signal":"{signal}"}}}}"#);
    let line = format!("KillSignal=SIG{signal}");
    let rendered = unit_of(&sync(&fields)?)?;
    assert_eq!(sections(&rendered.service), sections(&edited(LINUX_BARE, &[("KillSignal=SIGTERM", line.as_str())])?), "unit of the daemon `sync` with fields: {fields}");
    Ok(())
}

#[rstest]
#[case::no_variable(r#","env":{}"#, &[])]
#[case::one_variable(r#","env":{"LOG":"warn"}"#, &[("PATH=", "LOG=warn\nPATH=")])]
#[case::variable_of_empty_value(r#","env":{"MODE":""}"#, &[("PATH=", "MODE=\nPATH=")])]
#[case::variables_on_each_side_of_path(r#","env":{"QUERY":"text","LOG":"warn"}"#, &[("PATH=", "LOG=warn\nQUERY=text\nPATH=")])]
fn each_variable_becomes_a_line_of_the_environment_file(#[case] fields: &str, #[case] edits: &[(&str, &str)]) -> Result<(), Box<dyn Error>> {
    let rendered = unit_of(&sync(fields)?)?;
    assert_eq!(sections(&rendered.environment), sections(&edited(LINUX_BARE_ENVIRONMENT, edits)?), "environment file of the daemon `sync` with fields: {fields}");
    assert_eq!(sections(&rendered.service), sections(LINUX_BARE), "unit of the daemon `sync` with fields: {fields}");
    Ok(())
}

#[test]
fn daemon_after_another_orders_and_wants_its_unit() -> Result<(), Box<dyn Error>> {
    let document = golden(
        r#"{"schema":"<version>","backend":"tools","local":{"daemons":[
            {"id":"daemon:sync","command":["/opt/sync/sync","--watch"],"after":["daemon:net"]},
            {"id":"daemon:net","command":["/opt/net/net"]}
        ]}}"#,
    )?;
    let want = edited(LINUX_BARE, &[("[Unit]\n", "[Unit]\nAfter=zirbana.tools.local.net.service\nWants=zirbana.tools.local.net.service\n")])?;
    assert_eq!(sections(&unit_of(&document)?.service), sections(&want), "DESIGN 08.3[08]: `After=` with `Wants=`");
    Ok(())
}

#[rstest]
#[case::program_alone(r#"["/opt/sync/sync"]"#, "ExecStart=/opt/sync/sync")]
#[case::program_and_three_arguments(r#"["/opt/sync/sync","--watch","--from","/srv/in"]"#, "ExecStart=/opt/sync/sync --watch --from /srv/in")]
fn command_becomes_exec_start_in_its_order(#[case] command: &str, #[case] line: &str) -> Result<(), Box<dyn Error>> {
    let document = golden(&format!(r#"{{"schema":"<version>","backend":"tools","local":{{"daemons":[{{"id":"daemon:sync","command":{command}}}]}}}}"#))?;
    let want = edited(LINUX_BARE, &[("ExecStart=/opt/sync/sync --watch", line)])?;
    assert_eq!(sections(&unit_of(&document)?.service), sections(&want), "unit of the daemon `sync` with command: {command}");
    Ok(())
}

// --- [STATUS]

#[rstest]
// launchctl list zirbana.test.running
#[case::running(0, include_str!("../fixtures/launchctl-list/running.txt"), Status::Running { pid: const { NonZero::new(66_682).unwrap() } })]
// launchctl list zirbana.test.restarted
#[case::running_again_after_a_failed_run(0, include_str!("../fixtures/launchctl-list/restarted.txt"), Status::Running { pid: const { NonZero::new(71_692).unwrap() } })]
// launchctl list zirbana.test.exited
#[case::exited_with_a_code(0, include_str!("../fixtures/launchctl-list/exited.txt"), Status::Exited { code: 3 })]
// launchctl list zirbana.test.idle
#[case::loaded_and_never_failed(0, include_str!("../fixtures/launchctl-list/idle.txt"), Status::Exited { code: 0 })]
// launchctl list zirbana.test.signalled
#[case::killed(0, include_str!("../fixtures/launchctl-list/signalled.txt"), Status::Signalled { signal: const { NonZero::new(9).unwrap() } })]
// launchctl list zirbana.test.running
#[case::terminated(0, include_str!("../fixtures/launchctl-list/termed.txt"), Status::Signalled { signal: const { NonZero::new(15).unwrap() } })]
// launchctl list zirbana.test.absent
#[case::not_loaded(113, "", Status::Unloaded)]
fn launchctl_list_decodes_into_the_status_of_its_job(#[case] exit: i32, #[case] output: &str, #[case] want: Status) -> Result<(), Box<dyn Error>> {
    assert_eq!(status(exit, output)?, want, "DESIGN [233], exit {exit}, output: {output}");
    Ok(())
}

// --- [FOLDER]

#[rstest]
#[case::user_scope_on_a_mac(Scope::User, MAC_HOME, Own::Folder, "/Users/dev/.zirbana")]
#[case::user_scope_on_linux(Scope::User, LINUX_HOME, Own::Folder, "/home/dev/.zirbana")]
#[case::system_scope(Scope::System, LINUX_HOME, Own::Folder, "/var/lib/zirbana")]
#[case::system_scope_of_another_home(Scope::System, "/root", Own::Folder, "/var/lib/zirbana")]
#[case::log_under_user_scope(Scope::User, LINUX_HOME, Own::Log { identity: "zirbana.tools.local.sync" }, "/home/dev/.zirbana/logs/zirbana.tools.local.sync.log")]
#[case::log_under_system_scope(Scope::System, LINUX_HOME, Own::Log { identity: "zirbana.tools.home.exporter" }, "/var/lib/zirbana/logs/zirbana.tools.home.exporter.log")]
#[case::uploaded_binary_under_user_scope(Scope::User, MAC_HOME, Own::Upload { identity: "zirbana.tools.local.sync" }, "/Users/dev/.zirbana/daemons/zirbana.tools.local.sync")]
#[case::uploaded_binary_under_system_scope(Scope::System, LINUX_HOME, Own::Upload { identity: "zirbana.tools.home.exporter" }, "/var/lib/zirbana/daemons/zirbana.tools.home.exporter")]
#[case::own_copy_under_user_scope(Scope::User, MAC_HOME, Own::Engine { version: "1.4.2" }, "/Users/dev/.zirbana/engine/1.4.2/zirbana")]
#[case::own_copy_under_system_scope(Scope::System, LINUX_HOME, Own::Engine { version: "1.4.2" }, "/var/lib/zirbana/engine/1.4.2/zirbana")]
#[case::deadline_on_a_mac(Scope::User, MAC_HOME, Own::Deadline { container: "zirbana.tools.local.search" }, "/Users/dev/.zirbana/deadlines/zirbana.tools.local.search")]
#[case::deadline_on_a_machine(Scope::System, LINUX_HOME, Own::Deadline { container: "zirbana.tools.home.search" }, "/var/lib/zirbana/deadlines/zirbana.tools.home.search")]
fn engine_keeps_each_of_its_files_under_its_own_folder(#[case] scope: Scope, #[case] home: &str, #[case] own: Own<'_>, #[case] want: &str) {
    assert_eq!(kept(scope, Path::new(home), own), PathBuf::from(want), "DESIGN [205], [226], [236], [241]: {scope:?} scope, home {home}");
}

// --- [LIFETIME]

#[rstest]
#[case::one_second("2026-11-24T10:00:00Z", 1.second(), "2026-11-24T10:00:01Z")]
#[case::an_hour_and_a_half("2026-11-24T10:00:00Z", 1.hour().minutes(30), "2026-11-24T11:30:00Z")]
#[case::two_days("2026-11-24T10:00:00Z", 2.days(), "2026-11-26T10:00:00Z")]
// New York leaves daylight time on 2026-11-01, and a deadline in UTC counts 48 hours across it.
#[case::two_days_across_a_change_of_clocks("2026-10-31T12:00:00Z", 2.days(), "2026-11-02T12:00:00Z")]
#[case::across_a_year_end("2026-12-31T23:00:00Z", 2.hours(), "2027-01-01T01:00:00Z")]
#[case::across_a_leap_day("2028-02-28T12:00:00Z", 1.day(), "2028-02-29T12:00:00Z")]
fn first_deadline_is_its_creation_plus_its_stated_time_in_utc(#[case] created: &str, #[case] time: Span, #[case] want: &str) -> Result<(), Box<dyn Error>> {
    assert_eq!(deadline(at(created)?, Duration::try_from(time)?)?, at(want)?, "DESIGN [226]: created {created}, time {time}");
    Ok(())
}

#[rstest]
#[case::at_its_creation("2026-11-24T10:00:00Z", false)]
#[case::a_second_before_its_deadline("2026-11-26T09:59:59Z", false)]
// "past its deadline" (DESIGN [252]) and "removed after a stated time" (DESIGN 11): the deadline itself is not past it.
#[case::at_its_deadline("2026-11-26T10:00:00Z", false)]
#[case::a_second_after_its_deadline("2026-11-26T10:00:01Z", true)]
#[case::a_year_after_its_deadline("2027-11-26T10:00:00Z", true)]
fn expiring_thing_has_expired_once_an_instant_is_past_its_deadline(#[case] now: &str, #[case] want: bool) -> Result<(), Box<dyn Error>> {
    assert_eq!(expired(at("2026-11-26T10:00:00Z")?, at(now)?), want, "deadline 2026-11-26T10:00:00Z, now {now}");
    Ok(())
}

/// A renewal moves a deadline to the later of itself and now plus the stated time, written only when that moves it by 5% of that time (DESIGN [227]).
/// An hour's 5% is 3 minutes, and two days' is 2 hours 24 minutes.
#[rstest]
#[case::now_plus_time_far_past_the_deadline("2026-11-24T10:00:00Z", "2026-11-24T09:30:00Z", 1.hour(), Some("2026-11-24T10:30:00Z"))]
#[case::now_plus_time_before_the_deadline("2026-11-24T10:00:00Z", "2026-11-24T08:00:00Z", 1.hour(), None)]
#[case::now_plus_time_at_the_deadline("2026-11-24T10:00:00Z", "2026-11-24T09:00:00Z", 1.hour(), None)]
#[case::moved_by_a_second_less_than_five_percent("2026-11-24T10:00:00Z", "2026-11-24T09:02:59Z", 1.hour(), None)]
#[case::moved_by_a_second_more_than_five_percent("2026-11-24T10:00:00Z", "2026-11-24T09:03:01Z", 1.hour(), Some("2026-11-24T10:03:01Z"))]
#[case::already_past_the_deadline("2026-11-24T10:00:00Z", "2026-11-24T10:30:00Z", 1.hour(), Some("2026-11-24T11:30:00Z"))]
#[case::two_days_moved_by_less_than_five_percent("2026-11-26T10:00:00Z", "2026-11-24T12:00:00Z", 2.days(), None)]
#[case::two_days_moved_by_more_than_five_percent("2026-11-26T10:00:00Z", "2026-11-24T12:30:00Z", 2.days(), Some("2026-11-26T12:30:00Z"))]
fn renewal_moves_a_deadline_only_by_five_percent_of_its_time_or_more(#[case] deadline: &str, #[case] now: &str, #[case] time: Span, #[case] want: Option<&str>) -> Result<(), Box<dyn Error>> {
    let want = want.map(at).transpose()?;
    assert_eq!(renewed(at(deadline)?, at(now)?, Duration::try_from(time)?)?, want, "deadline {deadline}, now {now}, time {time}");
    Ok(())
}

// --- [PROPERTIES]

/// Text `launchctl list zirbana.test.exited` printed for a job whose last run exited 3, a wait status of 768.
const EXITED: &str = include_str!("../fixtures/launchctl-list/exited.txt");

/// Text `launchctl list zirbana.test.restarted` printed for a job running as process 71692 after a run that exited 2, a wait status of 512.
const RESTARTED: &str = include_str!("../fixtures/launchctl-list/restarted.txt");

proptest! {
    /// Every exit code of a job's last run decodes from its wait status, the code shifted up 8 bits (DESIGN [233]).
    #[test]
    fn every_exit_code_decodes_from_its_wait_status(code in 0_u8..) {
        prop_assert!(EXITED.contains("\t\"LastExitStatus\" = 768;\n"), "the copied text holds its wait status");
        let output = EXITED.replace("\t\"LastExitStatus\" = 768;\n", &format!("\t\"LastExitStatus\" = {};\n", u32::from(code) << 8));
        prop_assert_eq!(status(0, &output)?, Status::Exited { code }, "output: {}", output);
    }

    /// Every signal that ended a job's last run decodes from its wait status, the low 7 bits (DESIGN [233]).
    #[test]
    fn every_signal_decodes_from_its_wait_status(signal in (1_u8..=31).prop_filter_map("a signal above zero", NonZero::new)) {
        prop_assert!(EXITED.contains("\t\"LastExitStatus\" = 768;\n"), "the copied text holds its wait status");
        let output = EXITED.replace("\t\"LastExitStatus\" = 768;\n", &format!("\t\"LastExitStatus\" = {signal};\n"));
        prop_assert_eq!(status(0, &output)?, Status::Signalled { signal }, "output: {}", output);
    }

    /// A job that prints a process id is running as that process, whatever its last run returned (DESIGN [233]).
    #[test]
    fn job_with_a_process_id_is_running_whatever_its_last_run_returned(pid in (1_u32..=99_998).prop_filter_map("a process id above zero", NonZero::new), last in 0_u32..=65_535) {
        prop_assert!(RESTARTED.contains("\t\"PID\" = 71692;\n") && RESTARTED.contains("\t\"LastExitStatus\" = 512;\n"), "the copied text holds a process id and a wait status");
        let output = RESTARTED.replace("\t\"PID\" = 71692;\n", &format!("\t\"PID\" = {pid};\n")).replace("\t\"LastExitStatus\" = 512;\n", &format!("\t\"LastExitStatus\" = {last};\n"));
        prop_assert_eq!(status(0, &output)?, Status::Running { pid }, "output: {}", output);
    }

    /// A renewal leaves a deadline or moves it later to now plus the stated time by 5% of that time or more, and leaves it only when that move is
    /// smaller (DESIGN [227]).
    #[test]
    fn renewal_writes_now_plus_its_time_or_nothing(deadline in 1_700_000_000_i64..=1_900_000_000, now in 1_700_000_000_i64..=1_900_000_000, seconds in 1_i64..=2_592_000) {
        let (deadline, now) = (Timestamp::from_second(deadline)?, Timestamp::from_second(now)?);
        let later = now.checked_add(SignedDuration::from_secs(seconds))?;
        match renewed(deadline, now, Duration::try_from(seconds.seconds())?)? {
            Some(moved) => {
                prop_assert_eq!(moved, later, "a written deadline is now plus the stated time");
                prop_assert!(moved.duration_since(deadline).as_secs() * 20 >= seconds, "a written deadline moves by 5% of {} seconds or more, to {}", seconds, moved);
            }
            None => prop_assert!(later.duration_since(deadline).as_secs() * 20 <= seconds, "{} moves {} by less than 5% of {} seconds, or not later", later, deadline, seconds),
        }
    }

    /// A deadline a renewal just wrote is not written again at the same instant.
    #[test]
    fn renewal_at_the_instant_it_was_written_writes_nothing(deadline in 1_700_000_000_i64..=1_900_000_000, now in 1_700_000_000_i64..=1_900_000_000, seconds in 1_i64..=2_592_000) {
        let (deadline, now, time) = (Timestamp::from_second(deadline)?, Timestamp::from_second(now)?, Duration::try_from(seconds.seconds())?);
        if let Some(moved) = renewed(deadline, now, time)? {
            prop_assert_eq!(renewed(moved, now, time)?, None, "a second renewal of {} at {}", moved, now);
        }
    }

    /// No expiring thing has expired at its own creation, and every one has a second after its first deadline (DESIGN 11, [226]).
    #[test]
    fn expiring_thing_is_alive_at_creation_and_expired_after_its_first_deadline(created in 1_700_000_000_i64..=1_900_000_000, seconds in 1_i64..=2_592_000) {
        let created = Timestamp::from_second(created)?;
        let first = deadline(created, Duration::try_from(seconds.seconds())?)?;
        prop_assert!(!expired(first, created), "expired at its creation {}, deadline {}", created, first);
        prop_assert!(expired(first, first.checked_add(SignedDuration::from_secs(1))?), "alive a second after its deadline {}", first);
    }
}
