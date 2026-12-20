use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, Write};
use std::path::Path;

use plist::{Dictionary, Value};
use sysexits::ExitCode;
use tempfile::TempDir;

use super::{listed, tended};

fn job(path: &Path, label: &str, limits: Option<(u64, Option<u64>)>, arguments: &[&str]) -> io::Result<()> {
    let mut fields = Dictionary::new();
    fields.insert("Label".to_owned(), label.into());
    fields.insert("ProgramArguments".to_owned(), Value::Array(arguments.iter().copied().map(Value::from).collect()));
    limits.into_iter().for_each(|(size, count)| {
        fields.insert("ZirbanaLogsMaxSize".to_owned(), Value::Integer(size.into()));
        count.into_iter().for_each(|count| {
            fields.insert("ZirbanaLogsMaxFiles".to_owned(), Value::Integer(count.into()));
        });
    });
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
    job(&agents.join("zirbana.tend.plist"), "zirbana.tend", None, &[program, "tend"])?;
    [(&agents, "zirbana.tools.local.writer", Some(5)), (&daemons, "zirbana.tools.local.manual", None), (&agents, "zirbana.tools.local.exact", Some(2))]
        .into_iter()
        .try_for_each(|(folder, label, count)| job(&folder.join(format!("{label}.plist")), label, Some((8, count)), &["/bin/cat"]))?;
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
    [agents.as_path(), blocked.as_path(), stale.as_path()].into_iter().try_for_each(fs_err::create_dir_all)?;
    job(&agents.join(format!("{label}.plist")), label, Some((8, Some(5))), &["/bin/cat"])?;
    fs_err::write(&log, "0123456789\n")?;
    fs_err::write(&third, "third\n")?;
    fs_err::os::unix::fs::symlink(&socket, &socket)?;
    let output = tended(home.path())?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    let mut failures = stderr.lines();
    let (trim, unreachable) = (failures.next().unwrap_or_default(), failures.next().unwrap_or_default());
    assert_eq!((ExitCode::try_from(output.status), output.stdout.as_slice(), failures.next()), (Ok(ExitCode::IoErr), b"".as_slice(), None), "{stderr}");
    assert!(
        trim.contains(&blocked.display().to_string())
            && trim.contains("Is a directory")
            && unreachable.contains(&socket.display().to_string())
            && unreachable.contains("Too many levels of symbolic links"),
        "{stderr}"
    );
    assert_eq!(
        (fs_err::read_to_string(log)?, fs_err::read_to_string(third)?, fs_err::exists(stale)?),
        ("0123456789\n".to_owned(), "third\n".to_owned(), false),
        "failed rotation preserves both files and does not prevent independent cleanup"
    );
    Ok(())
}
