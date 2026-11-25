//! The file an app on the `python` base reads its resources through, `zirbana/__init__.py` inside its package (decision 344), and the folder it sits in.
//!
//! It holds, over the standard library alone, one frozen dataclass per key its app requests and `Resources` over them, `resources()`, which reads
//! every variable at its call and fails once naming each one missing or malformed (decision 297), and `fixtures`, one `Fixture[R]` per share holding
//! its request in its document form and its record's class (decisions 497 and 503). Each password, URL, key, and secret is a field `repr` leaves out
//! (decision 500), and a key that would name what Python reserves, or what the file defines or reads where that name stands, takes an underscore
//! after it, as PEP 8 spells a name that would clash.

use core::fmt;
use std::io;
use std::path::{Path, PathBuf};

use genco::lang::python;
use genco::quote;
use genco::tokens::quoted;
use heck::{AsSnakeCase, AsUpperCamelCase};
use serde::Deserialize;
use zirbana_catalog::{Member, Property, secret};
use zirbana_types::Key;

use super::types::spelled;
use crate::{App, CodegenError, Need, Needed};

/// What a field reads its variable as: text, a port, or the word of its member (decision 376).
#[derive(Clone, Copy)]
enum Held {
    Text,
    Port,
    Word(Member),
}

/// A field of a record: its name, the variable it reads, how it reads it, and whether `repr` leaves it out.
struct Field<'app> {
    name: String,
    variable: &'app str,
    held: Held,
    hidden: bool,
}

/// A key as Python spells its class and its field: each with an underscore after a name the file defines where its class stands, or that a field of
/// `Resources` would shadow for the fields after it, beside the keywords `spelled` marks.
fn named(key: &Key) -> (String, String) {
    let marked = |mut name: String, taken: &[&str]| {
        if taken.contains(&name.as_str()) {
            name.push('_');
        }
        name
    };
    (marked(AsUpperCamelCase(key.as_ref()).to_string(), &["Resources", "Fixture", "Fixtures"]), marked(spelled(key.as_ref()), &["str", "field"]))
}

/// The file of `app`, byte for byte: its header, each key's record, `Resources`, `resources()` with each helper a field reads, and `fixtures`.
///
/// # Errors
/// `genco`'s, where it refuses the tokens as a stream it cannot format.
pub fn written(app: &App) -> Result<String, fmt::Error> {
    // The helpers of `resources()`, each indented as its body sits: `read` beneath every other, over the variables as they stand at the call, then
    // each helper a field reads, written where one does. Each holds an f-string, which no Rust token spells.
    const NOT_SET: &str = r#"f"{name} is not set""#;
    const NOT_PORT: &str = r#"f"{name} holds {value!r}, not a port from 1 to 65535""#;
    const NOT_WORD: &str = r#"f"{name} holds {value!r}, not {member!r}""#;
    let dataclass = &quote!(@$(python::import("dataclasses", "dataclass"))(frozen=True, slots=True, kw_only=True));
    let field = &python::import("dataclasses", "field");
    let literal = &python::import("typing", "Literal").qualified();
    let fixed = &python::import("typing", "Final").qualified();
    let declared = |name: &str, fields: &[Field<'_>]| {
        let lines = fields.iter().map(|entry| match (entry.held, entry.hidden) {
            (Held::Text, false) => quote!($(&entry.name): str),
            (Held::Text, true) => quote!($(&entry.name): str = $field(repr=False)),
            (Held::Port, _) => quote!($(&entry.name): int),
            (Held::Word(member), _) => quote!($(&entry.name): $literal[$(quoted(member.to_string()))]),
        });
        quote! {
            $dataclass
            class $name:
                $(for line in lines => $line$['\r'])
        }
    };
    let read = |entry: &Field<'_>| match entry.held {
        Held::Text => quote!(text($(quoted(entry.variable)))),
        Held::Port => quote!(port($(quoted(entry.variable)))),
        Held::Word(member) => quote!(word($(quoted(entry.variable)), $(quoted(member.to_string())))),
    };
    let records = app.needs.iter().map(|(key, Need { needed, variables })| {
        let member = match needed {
            Needed::Share { category: _, member, request: _ } => Some(*member),
            Needed::Process => None,
        };
        let fields = variables.iter().map(|(property, variable)| {
            let held = match (property, member) {
                (Property::Port, _) => Held::Port,
                (Property::Store, Some(member)) => Held::Word(member),
                (
                    Property::Store
                    | Property::Host
                    | Property::User
                    | Property::Password
                    | Property::Database
                    | Property::Url
                    | Property::PoolUrl
                    | Property::Endpoint
                    | Property::Region
                    | Property::Bucket
                    | Property::AccessKeyId
                    | Property::SecretAccessKey
                    | Property::Prefix
                    | Property::Name
                    | Property::Retention,
                    _,
                ) => Held::Text,
            };
            Field { name: AsSnakeCase(property.to_string()).to_string(), variable, held, hidden: secret(*property) }
        });
        (named(key), needed, fields.collect::<Vec<_>>())
    });
    let records = records.collect::<Vec<_>>();
    let settings = app.settings.iter().map(|(key, setting)| Field { name: named(key).1, variable: &setting.variable, held: Held::Text, hidden: setting.secret }).collect::<Vec<_>>();
    let every = records.iter().flat_map(|(_, _, fields)| fields).chain(&settings).collect::<Vec<_>>();
    let reads = |form: fn(Held) -> bool| every.iter().any(|entry| form(entry.held));
    let typed = records
        .iter()
        .map(|((class, name), _, _)| quote!($name: $class))
        .chain(settings.iter().map(|setting| if setting.hidden { quote!($(&setting.name): str = $field(repr=False)) } else { quote!($(&setting.name): str) }));
    let typed = typed.collect::<Vec<_>>();
    let found = records.iter().map(|((class, name), _, fields)| quote!($name=$class($(for entry in fields join (, ) => $(&entry.name)=$(read(entry)))),));
    let found = found.chain(settings.iter().map(|setting| quote!($(&setting.name)=$(read(setting)),)));
    let called = &app.name;
    let refused = format!(r#"raise LookupError(f"app {called} cannot read its resources: {{', '.join(refused)}}: start it with `zirbana exec {called} -- <command>`")"#);
    let body = if every.is_empty() {
        quote!(return Resources())
    } else {
        quote! {
            refused: list[str] = []
            $['\n']
            def read(name: str, /) -> str | None:
                if (value := $(python::import("os", "environ")).get(name)) is None:
                    refused.append($NOT_SET)
                return value
            $(if reads(|held| matches!(held, Held::Text)) {
                $['\n']
                def text(name: str, /) -> str:
                    return read(name) or ""
            })
            $(if reads(|held| matches!(held, Held::Port)) {
                $['\n']
                def port(name: str, /) -> int:
                    match read(name):
                        case None:
                            return 0
                        case value if $(python::import("re", "fullmatch"))("[1-9][0-9]{0,4}", value) and int(value) <= 65535:
                            return int(value)
                        case value:
                            refused.append($NOT_PORT)
                            return 0
            })
            $(if reads(|held| matches!(held, Held::Word(_))) {
                $['\n']
                def word[Word: str](name: str, member: Word, /) -> Word:
                    if (value := read(name)) is not None and value != member:
                        refused.append($NOT_WORD)
                    return member
            })
            $['\n']
            found = Resources(
                $(for line in found => $line$['\r'])
            )
            if refused:
                $refused
            return found
        }
    };
    let shared = records.iter().filter_map(|((class, name), needed, _)| match needed {
        Needed::Share { category: _, member: _, request } => Some((class, name, request.to_string())),
        Needed::Process => None,
    });
    let shared = shared.collect::<Vec<_>>();
    let tokens: python::Tokens = quote! {
        $(for ((record, _), _, fields) in &records => $(declared(record, fields))$['\n'])
        $dataclass
        class Resources:
            $(for line in &typed => $line$['\r'])
            $(if typed.is_empty() { pass })
        $['\n']
        def resources() -> Resources:
            $body
        $['\n']
        $dataclass
        class Fixture[R]:
            request: str
            record: type[R]
        $['\n']
        $dataclass
        class Fixtures:
            $(for (class, name, _) in &shared => $(*name): Fixture[$(*class)]$['\r'])
            $(if shared.is_empty() { pass })
        $['\n']
        $(if shared.is_empty() {
            fixtures: $fixed = Fixtures()
        } else {
            fixtures: $fixed = Fixtures(
                $(for (class, name, request) in &shared => $(*name)=Fixture(request=$(quoted(request)), record=$(*class)),$['\r'])
            )
        })
    };
    let header = format!("# Generated by zirbana from the declaration of app `{called}` at each command that starts from the definition: change the declaration, never this file.\n\n");
    tokens.to_file_string().map(|source| [header.as_str(), &source].concat())
}

/// What `pyproject.toml` states of the package an app's code imports: `[project].name`, and the module `uv_build` builds in its place where
/// `[tool.uv.build-backend]` names one, as `uv init` writes for a name that spells no module.
#[derive(Deserialize)]
struct Pyproject {
    project: Project,
    tool: Option<Tool>,
}

#[derive(Deserialize)]
struct Project {
    name: String,
}

#[derive(Deserialize)]
struct Tool {
    uv: Option<Uv>,
}

#[derive(Deserialize)]
struct Uv {
    #[serde(rename = "build-backend")]
    backend: Option<Backend>,
}

#[derive(Deserialize)]
struct Backend {
    #[serde(rename = "module-name")]
    module: Option<String>,
}

/// Where the file of an app in `folder` sits: `zirbana/__init__.py` inside the package its `pyproject.toml` names (decision 344).
///
/// The package sits under `src/` where `held` finds its folder there, and at the app's root otherwise, where an app with no package of its own reads
/// it as a namespace package (open row 94). It is the module `[tool.uv.build-backend]` names, a dotted one a folder per part, or else `[project].name`
/// as `uv_build` spells a module of it: in lower case, each run of `-`, `_`, and `.` one underscore.
///
/// # Errors
/// A `pyproject.toml` `read` fails on, or one that states no project name, or a module that is not one name, and a folder `held` fails to read.
pub fn path(folder: &Path, read: impl FnOnce(&Path) -> io::Result<String>, held: impl FnOnce(&Path) -> io::Result<bool>) -> Result<PathBuf, CodegenError> {
    let config = folder.join("pyproject.toml");
    let text = read(&config).map_err(|source| CodegenError::Unread { config: config.clone(), source })?;
    let Pyproject { project, tool } = toml::from_str(&text).map_err(|source| CodegenError::Project { config: config.clone(), source: Box::new(source) })?;
    let stated = tool.and_then(|tool| tool.uv).and_then(|uv| uv.backend).and_then(|backend| backend.module);
    let module = stated
        .map_or_else(|| PathBuf::from(project.name.to_ascii_lowercase().split(['-', '_', '.']).filter(|part| !part.is_empty()).collect::<Vec<_>>().join("_")), |module| module.split('.').collect());
    let packaged = folder.join("src").join(&module);
    let package = if held(&packaged).map_err(|source| CodegenError::Unread { config: packaged.clone(), source })? { packaged } else { folder.join(module) };
    Ok(package.join("zirbana/__init__.py"))
}
