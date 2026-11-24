//! The property list launchd reads of a job.

use core::iter;
use std::collections::BTreeMap;
use std::io;

use quick_xml::events::{BytesDecl, BytesEnd, BytesStart, BytesText, Event};
use quick_xml::writer::Writer;
use zirbana_document::{Daemon, Limits, Scope};
use zirbana_resolver::Keep;
use zirbana_types::{Restart, Stop};

use crate::tend::MINUTES;

/// One value of a property list.
enum Value<'job> {
    String(&'job str),
    Integer(i64),
    Bool(bool),
    Array(Vec<Self>),
    Dict(BTreeMap<&'job str, Self>),
}

/// The property list of a daemon's job `name` (decision 230), its output to `log` and its folder `cwd`, loading in each domain of its scope.
///
/// It holds the `PATH` of decision 232 where the daemon states none, and `command` as given.
pub(super) fn job(name: &str, daemon: &Daemon<Keep, Scope>, log: &str, cwd: &str) -> io::Result<Vec<u8>> {
    let Daemon {
        id: _,
        command,
        binary: _,
        scope,
        env,
        cwd: _,
        user,
        limits: Limits { memory: _, cpus: _, files },
        after: _,
        logs: _,
        keep: Keep { start: _, restart, attempts: _, ready: _, stop: Stop { signal: _, within } },
        on: _,
    } = daemon;
    let files = || files.map(|files| Value::Dict(BTreeMap::from([("NumberOfFiles", Value::Integer(files.get().into()))])));
    let variables = iter::once(("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")).chain(env.iter().map(|(key, value)| (key.as_str(), value.as_str())));
    let job = [
        ("EnvironmentVariables", Some(Value::Dict(variables.map(|(key, value)| (key, Value::String(value))).collect()))),
        ("ExitTimeOut", Some(Value::Integer(within.seconds()))),
        ("HardResourceLimits", files()),
        (
            "KeepAlive",
            match restart {
                Restart::Never => None,
                Restart::OnFailure => Some(Value::Dict(BTreeMap::from([("SuccessfulExit", Value::Bool(false))]))),
                Restart::Always => Some(Value::Bool(true)),
            },
        ),
        ("Label", Some(Value::String(name))),
        ("LimitLoadToSessionType", Some(sessions(*scope))),
        ("ProgramArguments", Some(Value::Array(iter::once(command.program.as_ref()).chain(command.arguments.iter().map(String::as_str)).map(Value::String).collect()))),
        ("RunAtLoad", Some(Value::Bool(true))),
        ("SoftResourceLimits", files()),
        ("StandardErrorPath", Some(Value::String(log))),
        ("StandardOutPath", Some(Value::String(log))),
        ("UserName", user.as_deref().map(Value::String)),
        ("WorkingDirectory", Some(Value::String(cwd))),
    ];
    plist(job.into_iter().filter_map(|(key, value)| Some((key, value?))).collect())
}

/// The job `name` of the `tend` timer: `program` with `tend` at minutes 0, 15, 30, and 45 of each hour (decision 250), at low I/O priority and
/// `Nice` 1, as `com.apple.newsyslog` states beside its own `StartCalendarInterval`.
pub(super) fn timer(name: &str, scope: Scope, program: &str) -> io::Result<Vec<u8>> {
    let minutes = (0..60).step_by(MINUTES.into()).map(|minute| Value::Dict(BTreeMap::from([("Minute", Value::Integer(minute))])));
    plist(BTreeMap::from([
        ("Label", Value::String(name)),
        ("LimitLoadToSessionType", sessions(scope)),
        ("LowPriorityIO", Value::Bool(true)),
        ("Nice", Value::Integer(1)),
        ("ProgramArguments", Value::Array(vec![Value::String(program), Value::String("tend")])),
        ("StartCalendarInterval", Value::Array(minutes.collect())),
    ]))
}

/// A property list of one job's keys, as `plutil -convert xml1` writes it: the XML declaration, Apple's doctype, and tab indentation, the root
/// dictionary at the margin (decision 230).
fn plist(job: BTreeMap<&str, Value<'_>>) -> io::Result<Vec<u8>> {
    fn written<W>(writer: &mut Writer<W>, value: &Value<'_>) -> io::Result<()>
    where W: io::Write {
        // `plutil` writes `&`, `<`, and `>` as entities and every other character as it is, where quick-xml's `partial_escape` writes `\r` as `&#13;`.
        let text = |text: &str| BytesText::from_escaped(text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;"));
        match value {
            Value::String(string) => writer.create_element("string").write_text_content(text(string))?,
            Value::Integer(integer) => writer.create_element("integer").write_text_content(BytesText::from_escaped(integer.to_string()))?,
            Value::Bool(flag) => writer.create_element(flag.to_string()).write_empty()?,
            Value::Array(items) => writer.create_element("array").write_inner_content(|writer| items.iter().try_for_each(|item| written(writer, item)))?,
            Value::Dict(entries) => writer.create_element("dict").write_inner_content(|writer| {
                entries.iter().try_for_each(|(key, entry)| {
                    writer.create_element("key").write_text_content(text(key))?;
                    written(writer, entry)
                })
            })?,
        };
        Ok(())
    }
    let mut header = Writer::new_with_indent(Vec::new(), b'\t', 1);
    header.write_event(Event::Decl(BytesDecl::new("1.0", Some("UTF-8"), None)))?;
    header.write_event(Event::DocType(BytesText::from_escaped(r#"plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd""#)))?;
    header.write_event(Event::Start(BytesStart::new("plist").with_attributes([("version", "1.0")])))?;
    // `plutil` writes the root dictionary at the margin under `plist`, so a second writer starts its indentation afresh.
    let mut writer = Writer::new_with_indent(header.into_inner(), b'\t', 1);
    writer.write_indent()?;
    written(&mut writer, &Value::Dict(job))?;
    writer.write_event(Event::End(BytesEnd::new("plist")))?;
    writer.write_indent()?;
    Ok(writer.into_inner())
}

/// The session types of a scope's launchd domains: `Aqua` and `Background` for a user's `gui/<uid>` and `user/<uid>`, and `System` for the system,
/// since launchd refuses a job whose list names another domain's session.
fn sessions(scope: Scope) -> Value<'static> {
    let types = match scope {
        Scope::User => ["Aqua", "Background"].as_slice(),
        Scope::System => ["System"].as_slice(),
    };
    Value::Array(types.iter().copied().map(Value::String).collect())
}
