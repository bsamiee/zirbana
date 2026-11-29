use core::iter;
use core::num::{NonZero, ParseIntError, TryFromIntError};
use core::time::Duration;
use std::borrow::Cow;
use std::collections::BTreeMap;
use std::io;

use itertools::Itertools as _;
use quick_xml::escape::unescape;
use quick_xml::events::{BytesDecl, BytesEnd, BytesStart, BytesText, Event};
use quick_xml::reader::Reader;
use quick_xml::writer::Writer;
use zirbana_document::{CommandLine, Daemon, Limits, Logs};
use zirbana_resolver::Keep;
use zirbana_types::{Os, Restart, Scope, Size, Stop};

use super::{Filed, path};
use crate::tend::MINUTES;

// --- [CONSTANTS] -----------------------------------------------------------------------

const EXIT_TIMEOUT: &str = "ExitTimeOut";

const LIMIT: &str = "ZirbanaLogsMaxSize";

const KEPT: &str = "ZirbanaLogsMaxFiles";

const PROGRAM: &str = "ProgramArguments";

// --- [MODELS] --------------------------------------------------------------------------

enum Value<'list> {
    String(Cow<'list, str>),
    Integer(u64),
    Bool(bool),
    Array(Vec<Self>),
    Dict(BTreeMap<Cow<'list, str>, Self>),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn job(name: &str, program: &str, daemon: &Daemon<Keep, Scope>, log: &str, cwd: &str) -> Vec<u8> {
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
        logs,
        keep: Keep { start: _, restart, attempts: _, ready: _, stop: Stop { signal: _, within } },
        on: (),
    } = daemon;
    let files = || files.map(|files| Value::Dict(BTreeMap::from([("NumberOfFiles".into(), Value::Integer(files.get().into()))])));
    let variables = iter::once(("PATH", path(Os::Macos))).chain(env.iter().map(|(key, value)| (key.as_ref(), value.as_str())));
    let alive = match restart {
        Restart::Never => None,
        Restart::OnFailure => Some(Value::Dict(BTreeMap::from([("SuccessfulExit".into(), Value::Bool(false))]))),
        Restart::Always => Some(Value::Bool(true)),
    };
    let keys = [
        ("EnvironmentVariables", Some(Value::Dict(variables.map(|(key, value)| (key.into(), Value::String(value.into()))).collect()))),
        (EXIT_TIMEOUT, Some(Value::Integer(within.seconds().unsigned_abs()))),
        ("HardResourceLimits", files()),
        ("KeepAlive", alive),
        ("RunAtLoad", Some(Value::Bool(true))),
        ("SoftResourceLimits", files()),
        ("UserName", user.as_ref().map(|user| Value::String(user.as_ref().into()))),
        ("WorkingDirectory", Some(Value::String(cwd.into()))),
    ];
    let arguments = iter::once(program).chain(arguments.iter().map(String::as_str));
    plist(name, *scope, arguments, log, *logs, keys.into_iter().filter_map(|(key, value)| Some((key, value?))))
}

pub(super) fn timer<'list>(name: &'list str, scope: Scope, removed: &'list [String; 4], tended: impl Iterator<Item = &'list str>, log: &'list str) -> Vec<u8> {
    const WRAPPER: &str = r#"test -e "$5" || { rm -f "$1" "$2"; rmdir "$3" "$4"; exec launchctl remove "$0"; }; shift 4; exec "$@""#;
    let minutes = (0..60).step_by(MINUTES.into()).map(|minute| Value::Dict(BTreeMap::from([("Minute".into(), Value::Integer(minute))])));
    let keys = [("LowPriorityIO", Value::Bool(true)), ("Nice", Value::Integer(1)), ("StartCalendarInterval", Value::Array(minutes.collect()))];
    let words = iter::chain(["/bin/sh", "-c", WRAPPER, name], removed.iter().map(String::as_str)).chain(tended);
    plist(name, scope, words, log, Logs::default(), keys)
}

pub(super) fn parsed(bytes: &[u8]) -> Filed {
    let Some(mut job) = dict(bytes) else { return Filed::default() };
    let mut counted = |key: &str| match job.remove(key) {
        Some(Value::Integer(count)) => NonZero::new(count),
        Some(Value::String(_) | Value::Bool(_) | Value::Array(_) | Value::Dict(_)) | None => None,
    };
    let (limit, files, stop) = (counted(LIMIT), counted(KEPT), counted(EXIT_TIMEOUT));
    let files = match files.map(NonZero::<u32>::try_from) {
        Some(Ok(kept)) => Some(kept),
        Some(Err(TryFromIntError { .. })) | None => None,
    };
    let items = match job.remove(PROGRAM) {
        Some(Value::Array(items)) => items,
        Some(Value::String(_) | Value::Integer(_) | Value::Bool(_) | Value::Dict(_)) | None => Vec::new(),
    };
    let words = items.into_iter().filter_map(|item| match item {
        Value::String(word) => Some(word.into_owned()),
        Value::Integer(_) | Value::Bool(_) | Value::Array(_) | Value::Dict(_) => None,
    });
    Filed { limit: limit.map(Size), files, words: words.collect(), stop: stop.map(|seconds| Duration::from_secs(seconds.get())) }
}

#[expect(clippy::expect_used, reason = "`quick-xml`'s writer states each write as an `io::Result`, and a write into a `Vec<u8>` meets no I/O")]
fn plist<'list>(
    name: &'list str,
    scope: Scope,
    program: impl Iterator<Item = &'list str>,
    log: &'list str,
    Logs { max_size: Size(limit), max_files }: Logs,
    keys: impl IntoIterator<Item = (&'static str, Value<'list>)>,
) -> Vec<u8> {
    fn written<W>(writer: &mut Writer<W>, value: &Value<'_>) -> io::Result<()>
    where W: io::Write {
        let escaped = |text: &str| {
            text.chars().fold(String::with_capacity(text.len()), |mut escaped, character| {
                match character {
                    '&' => escaped.push_str("&amp;"),
                    '<' => escaped.push_str("&lt;"),
                    '>' => escaped.push_str("&gt;"),
                    _ => escaped.push(character),
                }
                escaped
            })
        };
        match value {
            Value::String(string) => writer.create_element("string").write_text_content(BytesText::from_escaped(escaped(string)))?,
            Value::Integer(integer) => writer.create_element("integer").write_text_content(BytesText::from_escaped(integer.to_string()))?,
            Value::Bool(flag) => writer.create_element(flag.to_string()).write_empty()?,
            Value::Array(items) => writer.create_element("array").write_inner_content(|inner| items.iter().try_for_each(|item| written(inner, item)))?,
            Value::Dict(entries) => writer.create_element("dict").write_inner_content(|inner| {
                entries.iter().try_for_each(|(key, entry)| {
                    inner.create_element("key").write_text_content(BytesText::from_escaped(escaped(key)))?;
                    written(inner, entry)
                })
            })?,
        };
        Ok(())
    }
    let document = |job: &Value<'_>| -> io::Result<Vec<u8>> {
        let mut header = Writer::new_with_indent(Vec::new(), b'\t', 1);
        header.write_event(Event::Decl(BytesDecl::new("1.0", Some("UTF-8"), None)))?;
        header.write_event(Event::DocType(BytesText::from_escaped(r#"plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd""#)))?;
        header.write_event(Event::Start(BytesStart::new("plist").with_attributes([("version", "1.0")])))?;
        let mut writer = Writer::new_with_indent(header.into_inner(), b'\t', 1);
        writer.write_indent()?;
        written(&mut writer, job)?;
        writer.write_event(Event::End(BytesEnd::new("plist")))?;
        writer.write_indent()?;
        Ok(writer.into_inner())
    };
    let sessions = match scope {
        Scope::User => ["Aqua", "Background"].as_slice(),
        Scope::System => ["System"].as_slice(),
    };
    let shared = [
        ("Label", Value::String(name.into())),
        ("LimitLoadToSessionType", Value::Array(sessions.iter().map(|session| Value::String((*session).into())).collect())),
        (PROGRAM, Value::Array(program.map(|word| Value::String(word.into())).collect())),
        ("StandardErrorPath", Value::String(log.into())),
        ("StandardOutPath", Value::String(log.into())),
        (LIMIT, Value::Integer(limit.get())),
        (KEPT, Value::Integer(max_files.get().into())),
    ];
    let job = iter::chain(shared, keys).map(|(key, value)| (Cow::Borrowed(key), value)).collect();
    document(&Value::Dict(job)).expect("a write into memory meets no I/O")
}

#[cfg_attr(dylint_lib = "rasm_lints", expect(discarded_error, reason = "A list `quick-xml` cannot read states no entry, as launchd loads no list it cannot read"))]
fn dict(bytes: &[u8]) -> Option<BTreeMap<Cow<'static, str>, Value<'static>>> {
    fn content(reader: &mut Reader<&[u8]>, element: &BytesStart<'_>) -> Option<String> {
        let text = reader.read_text(element.name()).ok()?;
        Some(unescape(&text).ok()?.into_owned())
    }
    fn children(reader: &mut Reader<&[u8]>) -> Option<Vec<Value<'static>>> {
        let items = iter::from_fn(|| {
            loop {
                break match reader.read_event().ok() {
                    Some(Event::Start(start)) => Some(value(reader, &start)),
                    Some(Event::End(_) | Event::Eof) => None,
                    Some(Event::Empty(_)) | None => Some(None),
                    Some(Event::Text(_) | Event::CData(_) | Event::Comment(_) | Event::Decl(_) | Event::PI(_) | Event::DocType(_) | Event::GeneralRef(_)) => continue,
                };
            }
        });
        items.collect()
    }
    fn value(reader: &mut Reader<&[u8]>, element: &BytesStart<'_>) -> Option<Value<'static>> {
        match element.name().as_ref() {
            "plist" => children(reader)?.into_iter().exactly_one().ok(),
            "array" => children(reader).map(Value::Array),
            "dict" => children(reader)?
                .into_iter()
                .tuples::<(_, _)>()
                .map(|pair| match pair {
                    (Value::String(word), entry) => Some((word, entry)),
                    (Value::Integer(_) | Value::Bool(_) | Value::Array(_) | Value::Dict(_), _) => None,
                })
                .collect::<Option<_>>()
                .map(Value::Dict),
            "true" => content(reader, element).map(|_| Value::Bool(true)),
            "false" => content(reader, element).map(|_| Value::Bool(false)),
            "integer" => content(reader, element).map(|text| match text.parse() {
                Ok(integer) => Value::Integer(integer),
                Err(ParseIntError { .. }) => Value::String(text.into()),
            }),
            _ => content(reader, element).map(|text| Value::String(text.into())),
        }
    }
    let mut reader = Reader::from_reader(bytes);
    reader.config_mut().trim_text(true);
    reader.config_mut().expand_empty_elements = true;
    match children(&mut reader)?.into_iter().exactly_one().ok()? {
        Value::Dict(job) => Some(job),
        Value::String(_) | Value::Integer(_) | Value::Bool(_) | Value::Array(_) => None,
    }
}
