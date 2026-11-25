//! The property list launchd reads of a job.

use core::iter;
use std::collections::BTreeMap;
use std::io;

use itertools::Itertools as _;
use quick_xml::events::{BytesDecl, BytesEnd, BytesStart, BytesText, Event};
use quick_xml::reader::Reader;
use quick_xml::writer::Writer;
use zirbana_document::{CommandLine, Daemon, Limits, Logs, Scope};
use zirbana_resolver::Keep;
use zirbana_types::{Os, Restart, Size, Stop};

use super::path;
use crate::tend::MINUTES;

/// One value of a property list.
enum Value<'job> {
    String(&'job str),
    /// An integer as its digits, wide enough for every count and size a job states.
    Integer(i128),
    Bool(bool),
    Array(Vec<Self>),
    Dict(BTreeMap<&'job str, Self>),
}

/// The property list of a daemon's job `name` running `program` with its arguments (decision 230), its output to `log` and its folder `cwd`,
/// loading in each domain of its scope.
///
/// It holds the `PATH` of decision 232 where the daemon states none.
pub(super) fn job(name: &str, program: &str, daemon: &Daemon<Keep, Scope>, log: &str, cwd: &str) -> io::Result<Vec<u8>> {
    let Daemon {
        id: _,
        command: CommandLine { program: _, arguments },
        binary: _,
        scope,
        env,
        cwd: _,
        user,
        limits: Limits { memory: _, cpus: _, files },
        after: _,
        logs: Logs { max_size: Size(limit) },
        keep: Keep { start: _, restart, attempts: _, ready: _, stop: Stop { signal: _, within } },
        on: (),
    } = daemon;
    let files = || files.map(|files| Value::Dict(BTreeMap::from([("NumberOfFiles", Value::Integer(files.get().into()))])));
    let variables = iter::once(("PATH", path(Os::Macos))).chain(env.iter().map(|(key, value)| (key.as_str(), value.as_str())));
    let job = [
        ("EnvironmentVariables", Some(Value::Dict(variables.map(|(key, value)| (key, Value::String(value))).collect()))),
        ("ExitTimeOut", Some(Value::Integer(within.seconds().into()))),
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
        ("ProgramArguments", Some(Value::Array(iter::once(program).chain(arguments.iter().map(String::as_str)).map(Value::String).collect()))),
        ("RunAtLoad", Some(Value::Bool(true))),
        ("SoftResourceLimits", files()),
        ("StandardErrorPath", Some(Value::String(log))),
        ("StandardOutPath", Some(Value::String(log))),
        ("UserName", user.as_deref().map(Value::String)),
        ("WorkingDirectory", Some(Value::String(cwd))),
        (LIMIT, Some(Value::Integer(limit.get().into()))),
    ];
    plist(job.into_iter().filter_map(|(key, value)| Some((key, value?))).collect())
}

/// The key of a job's own dictionary that holds the size in bytes its log rotates past, which launchd loads past as a key it does not know
/// (decision 485).
const LIMIT: &str = "ZirbanaLogsMaxSize";

/// The size a property list's own dictionary holds under the key of the limit, none where it holds no integer above zero there.
///
/// Every element of that dictionary is read whole, so a key of a nested dictionary, as a variable of `EnvironmentVariables`, is none.
#[cfg_attr(dylint_lib = "rasm_lints", expect(discarded_error, reason = "Decision 485: a file whose limit reads as no count above zero states none, and its log stays unrotated"))]
pub(super) fn limit(bytes: &[u8]) -> Option<Size> {
    let mut reader = Reader::from_reader(bytes);
    reader.config_mut().trim_text(true);
    // The first two starts open `plist` and its dictionary, and each element after them is its tag beside its text, an empty one holding none.
    let mut opened = 0_u8;
    let elements = iter::from_fn(|| {
        loop {
            match reader.read_event().ok()? {
                Event::Start(_) if opened < 2 => opened += 1,
                Event::Start(start) => return Some((start.name().as_ref().to_owned(), Some(reader.read_text(start.name()).ok()?))),
                Event::Empty(empty) => return Some((empty.name().as_ref().to_owned(), None)),
                Event::End(_) | Event::Eof => return None,
                Event::Text(_) | Event::CData(_) | Event::Comment(_) | Event::Decl(_) | Event::PI(_) | Event::DocType(_) | Event::GeneralRef(_) => (),
            }
        }
    });
    elements.tuple_windows().find_map(|((tag, key), (kind, value))| match (tag.as_str(), key.as_deref(), kind.as_str(), value) {
        ("key", Some(LIMIT), "integer", Some(value)) => value.parse().ok().map(Size),
        _ => None,
    })
}

/// The job `name` of the `tend` timer: `program` with `tend` and the arguments naming what it sweeps at minutes 0, 15, 30, and 45 of each hour
/// (decision 250), at low I/O priority and `Nice` 1, as `com.apple.newsyslog` states beside its own `StartCalendarInterval`.
pub(super) fn timer(name: &str, scope: Scope, program: &str, swept: &[String]) -> io::Result<Vec<u8>> {
    let minutes = (0..60).step_by(MINUTES.into()).map(|minute| Value::Dict(BTreeMap::from([("Minute", Value::Integer(minute))])));
    plist(BTreeMap::from([
        ("Label", Value::String(name)),
        ("LimitLoadToSessionType", sessions(scope)),
        ("LowPriorityIO", Value::Bool(true)),
        ("Nice", Value::Integer(1)),
        ("ProgramArguments", Value::Array(iter::chain([program, "tend"], swept.iter().map(String::as_str)).map(Value::String).collect())),
        ("StartCalendarInterval", Value::Array(minutes.collect())),
    ]))
}

/// A property list of one job's keys, as `plutil -convert xml1` writes it: the XML declaration, Apple's doctype, and tab indentation, the root
/// dictionary at the margin (decision 230).
fn plist(job: BTreeMap<&str, Value<'_>>) -> io::Result<Vec<u8>> {
    fn written<W>(writer: &mut Writer<W>, value: &Value<'_>) -> io::Result<()>
    where W: io::Write {
        let text = |text: &str| BytesText::from_escaped(escaped(text));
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

/// Whether a property list's text names `program`, as its writer escapes it.
pub(super) fn names(text: &str, program: &str) -> bool { text.contains(&escaped(program)) }

/// Text as `plutil` writes it inside an element: `&`, `<`, and `>` as entities and every other character as it is, where quick-xml's
/// `partial_escape` writes `\r` as `&#13;` (decision 230).
fn escaped(text: &str) -> String { text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;") }

/// The session types of a scope's launchd domains: `Aqua` and `Background` for a user's `gui/<uid>` and `user/<uid>`, and `System` for the system,
/// since launchd refuses a job whose list names another domain's session.
fn sessions(scope: Scope) -> Value<'static> {
    let types = match scope {
        Scope::User => ["Aqua", "Background"].as_slice(),
        Scope::System => ["System"].as_slice(),
    };
    Value::Array(types.iter().copied().map(Value::String).collect())
}
