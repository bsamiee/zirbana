use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, Write};
use std::path::Path;

use plist::{Dictionary, Value};
use serde_json::json;
use sysexits::ExitCode;
use tempfile::TempDir;

use super::{listed, tended};

fn job(path: &Path, label: &str, arguments: &[&str]) -> io::Result<()> {
    let mut fields = Dictionary::new();
    fields.insert("Label".to_owned(), label.into());
    fields.insert("ProgramArguments".to_owned(), Value::Array(arguments.iter().copied().map(Value::from).collect()));
    plist::to_file_xml(path, &fields).map_err(io::Error::other)
}

#[test]
fn tend_rotates_a_live_file_and_retains_only_named_engine_copies_and_logs() -> io::Result<()> {
    let home = TempDir::new_in("/tmp")?;
    let folder = home.path().join(".zirbana");
    let agents = home.path().join("Library/LaunchAgents");
    let (logs, engines, daemons) = (folder.join("logs"), folder.join("engine"), folder.join("daemons"));
    let (live, stale, staging) = (engines.join("1.5.0"), engines.join("0.0.1-trial"), engines.join(".staged"));
    [&agents, &logs, &daemons, &live, &stale, &staging].into_iter().try_for_each(fs_err::create_dir_all)?;
    let executable = live.join("zirbana");
    fs_err::write(&executable, b"timer's engine")?;
    fs_err::write(stale.join("zirbana"), b"unreferenced engine")?;
    let program = executable.to_str().ok_or(io::ErrorKind::InvalidData)?;
    job(&agents.join("zirbana.prune.plist"), "zirbana.prune", &[program, "prune"])?;
    [(&agents, "zirbana.tools.local.writer"), (&daemons, "zirbana.tools.local.manual"), (&agents, "zirbana.tools.local.exact")]
        .into_iter()
        .try_for_each(|(directory, label)| job(&directory.join(format!("{label}.plist")), label, &["/bin/cat"]))?;
    let limits = json!({
        "zirbana.tools.local.writer": {"maxSize": "8 B", "maxFiles": 5},
        "zirbana.tools.local.manual": {"maxSize": "8 B"},
        "zirbana.tools.local.exact": {"maxSize": "8 B", "maxFiles": 2}
    });
    fs_err::write(logs.join("limits.json"), limits.to_string())?;
    [
        ("zirbana.tools.local.writer.log", "0123456789\n"),
        ("zirbana.tools.local.writer.log.1", "first\n"),
        ("zirbana.tools.local.writer.log.2", "second\n"),
        ("zirbana.tools.local.writer.log.3", "third\n"),
        ("zirbana.tools.local.writer.log.4", "discarded\n"),
        ("zirbana.tools.local.manual.log", "123456789"),
        ("zirbana.tools.local.manual.log.1", "discarded\n"),
        ("zirbana.tools.local.exact.log", "12345678"),
        ("zirbana.tools.local.exact.log.1", "prior\n"),
        ("zirbana.tools.local.gone.log", "old daemon\n"),
        ("zirbana.tools.local.gone.log.3", "old daemon archive\n"),
        ("session.log", "active session\n"),
        ("other.log", "outside the engine\n"),
    ]
    .into_iter()
    .try_for_each(|(file, contents)| fs_err::write(logs.join(file), contents))?;

    let mut writer = fs_err::OpenOptions::new().append(true).open(logs.join("zirbana.tools.local.writer.log"))?;
    let output = tended(home.path())?;
    writer.write_all(b"after\n")?;
    assert_eq!((ExitCode::try_from(output.status), output.stdout.as_slice(), output.stderr.as_slice()), (Ok(ExitCode::Ok), b"".as_slice(), b"".as_slice()), "the launchd sweep ran with Docker down");
    let actual = fs_err::read_dir(logs)?
        .map(|entry| {
            let entry = entry?;
            let name = entry.file_name().into_string().map_err(|_| io::ErrorKind::InvalidData)?;
            Ok((name, fs_err::read_to_string(entry.path())?))
        })
        .collect::<io::Result<BTreeMap<_, _>>>()?;
    let expected = BTreeMap::from([
        ("zirbana.tools.local.writer.log", "after\n"),
        ("zirbana.tools.local.writer.log.1", "0123456789\n"),
        ("zirbana.tools.local.writer.log.2", "first\n"),
        ("zirbana.tools.local.writer.log.3", "second\n"),
        ("zirbana.tools.local.writer.log.4", "third\n"),
        ("zirbana.tools.local.manual.log", ""),
        ("zirbana.tools.local.exact.log", "12345678"),
        ("zirbana.tools.local.exact.log.1", "prior\n"),
        ("session.log", "active session\n"),
        ("other.log", "outside the engine\n"),
        ("limits.json", limits.to_string().as_str()),
    ])
    .into_iter()
    .map(|(file, content)| (file.to_owned(), content.to_owned()))
    .collect::<BTreeMap<_, _>>();
    assert_eq!(actual, expected, "open writers, default retention, size boundary, and unrelated files");
    assert_eq!(listed(&engines)?, BTreeSet::from([staging, live]), "the copy referenced by the timer and staged work survive");
    assert_eq!(fs_err::read(executable)?, b"timer's engine", "the referenced copy survives intact");
    Ok(())
}

#[test]
fn tend_reports_independent_failures_and_still_retires_an_obsolete_copy() -> io::Result<()> {
    let home = TempDir::new_in("/tmp")?;
    let agents = home.path().join("Library/LaunchAgents");
    let logs = home.path().join(".zirbana/logs");
    let stale = home.path().join(".zirbana/engine/unused");
    let socket = home.path().join("docker.sock");
    let label = "zirbana.tools.local.writer";
    let log = logs.join(format!("{label}.log"));
    let third = log.with_added_extension("3");
    let blocked = log.with_added_extension("4");
    let healthy_label = "zirbana.tools.local.healthy";
    let healthy = logs.join(format!("{healthy_label}.log"));
    [agents.as_path(), blocked.as_path(), stale.as_path()].into_iter().try_for_each(fs_err::create_dir_all)?;
    job(&agents.join(format!("{label}.plist")), label, &["/bin/cat"])?;
    job(&agents.join(format!("{healthy_label}.plist")), healthy_label, &["/bin/cat"])?;
    let limits = BTreeMap::from([(label, json!({"maxSize": "8 B", "maxFiles": 5})), (healthy_label, json!({"maxSize": "8 B", "maxFiles": 2}))]);
    fs_err::write(logs.join("limits.json"), json!(limits).to_string())?;
    fs_err::write(&log, "0123456789\n")?;
    fs_err::write(&third, "third\n")?;
    fs_err::write(&healthy, "different daemon\n")?;
    fs_err::os::unix::fs::symlink(&socket, &socket)?;
    let output = tended(home.path())?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!((ExitCode::try_from(output.status), output.stdout.as_slice()), (Ok(ExitCode::Unavailable), b"".as_slice()), "{stderr}");
    let failures = stderr.lines().collect::<Vec<_>>();
    assert_eq!(failures.len(), 2, "{stderr}");
    [(&blocked, "Is a directory"), (&socket, "Too many levels of symbolic links")].into_iter().for_each(|(subject, cause)| {
        assert!(failures.iter().any(|line| line.contains(&subject.display().to_string()) && line.contains(cause)), "{stderr}");
    });
    assert_eq!(
        (fs_err::read(log)?, fs_err::read(third)?, fs_err::read(&healthy)?, fs_err::read(healthy.with_added_extension("1"))?, fs_err::exists(stale)?),
        (b"0123456789\n".to_vec(), b"third\n".to_vec(), Vec::new(), b"different daemon\n".to_vec(), false),
        "failed rotation preserves both files while the other log rotates and the stale engine is removed"
    );
    Ok(())
}
