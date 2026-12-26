use core::{fmt::Display, iter, mem};
use std::process::{Command, Output};
use std::{collections::BTreeMap, io, path::Path};

use heck::{AsLowerCamelCase, ToLowerCamelCase};
use itertools::{Either, Itertools};
use serde_json::{Value, json};
use tempfile::TempDir;
use zirbana::resource::connection::Interface;
use zirbana::{names::python_identifier, schema::EXTENSION};
use zirbana_project_tests::samples::{definition, forms};

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const ROOT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../..");
const PYTHON_PACKAGES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../../sdks/python/zirbana/python");
const SUPPLIER: &str = "app:sample-values";

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) type Failure = Box<dyn core::error::Error>;

#[derive(Debug, Clone, Copy)]
pub(crate) enum Runtime {
    TypeScript,
    Python,
}

impl Runtime {
    pub(crate) fn project(self) -> io::Result<TempDir> {
        TempDir::new_in(match self {
            Self::TypeScript => env!("CARGO_MANIFEST_DIR"),
            Self::Python => env!("CARGO_TARGET_TMPDIR"),
        })
    }

    fn function(self, name: &str) -> String {
        let (module, local) = name.split_once('.').map_or((None, name), |(module, local)| (Some(module), local));
        let local = AsLowerCamelCase(local).to_string();
        match self {
            Self::TypeScript => format!("(await import('{}')).{}", iter::chain(["zirbana"], module).join("/"), iter::chain(module, [local.as_str()]).join(".")),
            Self::Python => iter::chain(["zirbana"], module).chain([python_identifier(&local).as_str()]).join("."),
        }
    }

    fn unchecked(self, value: impl Display) -> String {
        match self {
            Self::TypeScript => format!("({value} as any)"),
            Self::Python => format!("typing.cast(typing.Any, {value})"),
        }
    }

    pub(crate) fn filename(self, stem: &str) -> String {
        match self {
            Self::TypeScript => format!("{stem}.ts"),
            Self::Python => format!("{stem}.py"),
        }
    }

    pub(crate) fn assert_typed(self, project: &Path, stems: &[impl AsRef<str>]) -> io::Result<()> {
        let (checker, options): (_, &[&str]) = match self {
            Self::TypeScript => (concat!(env!("CARGO_MANIFEST_DIR"), "/../../../node_modules/.bin/tsc"), &[
                "--noEmit",
                "--strict",
                "--exactOptionalPropertyTypes",
                "--module",
                "nodenext",
                "--allowImportingTsExtensions",
                "--types",
                "node",
                "--pretty",
                "false",
            ]),
            Self::Python => ("ty", &["check", "--project", ROOT, "--extra-search-path", PYTHON_PACKAGES]),
        };
        let output = Command::new(checker).args(options).args(stems.iter().map(|stem| project.join(self.filename(stem.as_ref())))).output()?;
        assert!(output.status.success(), "{}", output_text(&output));
        Ok(())
    }

    pub(crate) fn evaluate(self, project: &Path, stem: &str) -> Result<(Value, BTreeMap<String, (String, usize)>), Failure> {
        let (runtime, evaluator): (_, &[&str]) = match self {
            Self::TypeScript => ("node", &[concat!(env!("CARGO_MANIFEST_DIR"), "/../../../sdks/typescript/zirbana/evaluation.ts")]),
            Self::Python => ("python3", &["-B", "-m", "zirbana.evaluation"]),
        };
        let written = TempDir::new_in(env!("CARGO_TARGET_TMPDIR"))?;
        let output = Command::new(runtime).args(evaluator).arg(written.path()).arg(self.filename(stem)).env("PYTHONPATH", PYTHON_PACKAGES).current_dir(project).output()?;
        if !output.status.success() {
            return Err(output_text(&output).into());
        }
        let document = zirbana::decoding::read(&fs_err::read(written.path().join("document.json"))?)?;
        let sites = zirbana::decoding::read::<Vec<(Vec<Value>, String, usize)>>(&fs_err::read(written.path().join("positions.json"))?)?;
        let place = |steps: Vec<Value>| steps.iter().fold(String::new(), |above, step| format!("{above}/{}", step.as_str().map_or_else(|| step.to_string(), str::to_owned)));
        Ok((document, sites.into_iter().map(|(steps, file, line)| (place(steps), (file, line))).collect()))
    }

    pub(crate) fn evaluate_statements(self, statements: &str) -> Result<Value, Failure> {
        let names = "app, backend, environment, local, node, postgres, queue, route";
        let import = match self {
            Self::TypeScript => format!("import {{ {names} }} from 'zirbana';"),
            Self::Python => format!("from zirbana import {names}"),
        };
        let project = self.project()?;
        fs_err::write(project.path().join(self.filename("backend")), format!("{import}\n{statements}\n"))?;
        self.evaluate(project.path(), "backend").map(|(document, _)| document)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Order {
    Argument(usize),
    Declaration,
    Option,
}

pub(crate) struct Program<'schema> {
    language: Runtime,
    schema: &'schema Value,
    pub(crate) text: String,
    pub(crate) document: Value,
    calls: usize,
    pub(crate) lines: BTreeMap<String, usize>,
}

impl<'schema> Program<'schema> {
    pub(crate) fn new(language: Runtime, schema: &'schema Value, mut document: Value) -> io::Result<Self> {
        let mut program = Self { language, schema, text: String::new(), document: Value::Null, calls: 0, lines: BTreeMap::new() };
        let (start, end) = match language {
            Runtime::TypeScript => {
                let supplying_app = supply_program_values(&mut document);
                let fields = document.as_object_mut().ok_or(io::ErrorKind::InvalidData)?;
                let apps = fields.entry("apps").or_insert_with(|| json!([])).as_array_mut().ok_or(io::ErrorKind::InvalidData)?;
                let builder = schema.pointer("/$defs/App").ok_or(io::ErrorKind::InvalidData)?;
                let supplier = program.render_call(builder, &supplying_app, &format!("/apps/{}", apps.len()), "App");
                apps.push(supplying_app);
                (format!("const supplier ={supplier}; export default "), ";")
            }
            Runtime::Python => ("import typing, zirbana; true, false = True, False; project = (".to_owned(), ")"),
        };
        let source = document.clone();
        program.document = document;
        let backend = program.render_value(schema, &source, "", schema.get("title").and_then(Value::as_str).unwrap_or_default());
        Ok(Self { text: format!("{start}{backend}{end}\n"), ..program })
    }

    fn record_python_line(&mut self, place: &str) {
        match self.language {
            Runtime::TypeScript => (),
            Runtime::Python => _ = self.lines.insert(place.to_owned(), self.calls + 1),
        }
    }

    fn render_value(&mut self, node: &'schema Value, value: &Value, place: &str, name: &'schema str) -> String {
        let (name, target) = definition(self.schema, node).unwrap_or((name, node));
        match value {
            _ if matches!(self.language, Runtime::TypeScript) && (value == SUPPLIER && place.ends_with("/app") || value.get("id").is_some_and(|id| id == SUPPLIER)) => "supplier".to_owned(),
            _ if ["reference", "kind"].iter().any(|word| role(node, word).or_else(|| role(target, word)).is_some()) => self.language.unchecked(value),
            _ if let Some((tag, builder)) = role(node, "copied").and_then(Value::as_str).and_then(|tag| Some((tag, self.find_tagged_variant(tag)?))) => {
                let (calls, lines) = (self.calls, mem::take(&mut self.lines));
                let copied = self.render_call(builder, &json!({ tag: value }), place, name);
                (self.calls, self.lines) = (calls, lines);
                self.language.unchecked(copied.trim_start())
            }
            _ if let Some(form) = forms(target).and_then(|forms| forms.iter().find(|form| self.matches_schema(form, value))) => self.render_value(form, value, place, name),
            _ if role(target, "builder").is_some() => self.render_call(target, value, place, name),
            Value::Object(fields) => {
                let row = target.get("patternProperties").and_then(|patterns| patterns.as_object()?.values().next()).or_else(|| target.get("additionalProperties"));
                let mut rows = fields.iter().map(|(key, field)| {
                    let held = target.get("properties").and_then(|known| known.get(key)).or(row).unwrap_or(target);
                    let place = format!("{place}/{key}");
                    self.record_python_line(&place);
                    format!("{}: {}", Value::from(key.as_str()), self.render_value(held, field, &place, name))
                });
                format!("{{{}}}", rows.join(", "))
            }
            Value::Array(items) => {
                let item = target.get("items").unwrap_or(target);
                let mut rows = items.iter().enumerate().map(|(index, held)| {
                    let place = format!("{place}/{index}");
                    self.record_python_line(&place);
                    self.render_value(item, held, &place, name)
                });
                format!("[{}]", rows.join(", "))
            }
            _ => value.to_string(),
        }
    }

    fn render_call(&mut self, builder: &'schema Value, value: &Value, place: &str, name: &'schema str) -> String {
        self.calls += 1;
        self.lines.insert(place.to_owned(), self.calls + 1);
        let (language, schema) = (self.language, self.schema);
        let tagged = properties(builder).exactly_one().ok().and_then(|(tag, payload)| {
            let record = definition(schema, payload).map_or(payload, |(_, target)| target);
            is_record(record).then_some((tag, record, value.get(tag)?, format!("{place}/{tag}")))
        });
        let (name, record, given, place) = tagged.unwrap_or_else(|| (name, builder, value, place.to_owned()));

        let fields = properties(record).collect::<BTreeMap<_, _>>();
        let built = |node: &'schema Value| definition(schema, node.get("items").unwrap_or(node)).filter(|(_, target)| role(target, "builder").is_some()).map(|(function, _)| function);
        let returned = fields.values().copied().filter_map(built).counts();
        let positional = role(builder, "builder").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).collect_vec();
        let order = |key: &str, node| match positional.iter().position(|held| *held == key) {
            Some(index) => Order::Argument(index),
            None if built(node).is_some_and(|function| returned.get(function) == Some(&1)) => Order::Declaration,
            None => Order::Option,
        };
        let stated = fields.iter().filter(|(_, node)| node.get(EXTENSION).is_none_or(|word| word != "version")).filter_map(|(&key, &node)| Some((order(key, node), key, node, given.get(key)?)));
        let (arguments, options): (Vec<_>, Vec<_>) = stated.sorted_by_key(|(rank, ..)| *rank).partition_map(|(rank, key, node, held)| {
            let place = format!("{place}/{key}");
            match rank {
                Order::Declaration => (),
                _ => self.record_python_line(&place),
            }
            let text = self.render_value(node, held, &place, name);
            match (rank, language) {
                (Order::Argument(_), _) if key == "id" => Either::Left(Value::from(held.as_str().and_then(|id| id.split_once(':')).map(|(_, local)| local)).to_string()),
                (Order::Declaration, Runtime::TypeScript) if held.is_array() => Either::Left(format!("...{text}")),
                (Order::Declaration, Runtime::Python) if held.is_array() => Either::Left(format!("*{text}")),
                (Order::Argument(_) | Order::Declaration, _) => Either::Left(text),
                (Order::Option, Runtime::TypeScript) => Either::Right(format!("{key}: {text}")),
                (Order::Option, Runtime::Python) => Either::Right(format!("{}={text}", python_identifier(key))),
            }
        });
        let options = match language {
            Runtime::TypeScript if !options.is_empty() => vec![format!("{{ {} }}", options.join(", "))],
            _ => options,
        };

        for (key, _) in fields.iter().filter(|(_, node)| role(node, "copied").is_some()) {
            let copied = self.document.pointer_mut(&format!("{place}/{key}")).and_then(Value::as_object_mut);
            copied.into_iter().for_each(|source| source.retain(|held, _| !fields.contains_key(held.as_str())));
        }
        format!("\n{}({})", language.function(name), [arguments, options].concat().join(", "))
    }

    fn find_tagged_variant(&self, tag: &str) -> Option<&'schema Value> {
        let definitions = self.schema.get("$defs")?.as_object()?.values();
        definitions.filter_map(forms).flatten().find(|form| properties(form).any(|(key, _)| key == tag))
    }

    fn matches_schema(&self, form: &Value, value: &Value) -> bool {
        let target = definition(self.schema, form).map_or(form, |(_, target)| target);
        let is_whole = || {
            is_record(target) == value.is_object()
                && target.get("const").is_none_or(|word| word == value)
                && target.get("enum").and_then(Value::as_array).is_none_or(|words| words.contains(value))
                && value.as_object().is_none_or(|fields| fields.keys().all(|key| properties(target).any(|(known, _)| known == key)))
        };
        forms(target).map_or_else(is_whole, |forms| forms.iter().any(|other| self.matches_schema(other, value)))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn output_text(output: &Output) -> String { [&output.stdout, &output.stderr].map(|bytes| String::from_utf8_lossy(bytes).into_owned()).concat() }

fn role<'schema>(node: &'schema Value, role: &str) -> Option<&'schema Value> { node.get(EXTENSION)?.get(role) }

fn is_record(node: &Value) -> bool { node.get("type").is_some_and(|word| word == "object") }

fn properties(node: &Value) -> impl Iterator<Item = (&str, &Value)> { node.get("properties").and_then(Value::as_object).into_iter().flatten().map(|(key, field)| (key.as_str(), field)) }

fn supply_program_values(document: &mut Value) -> Value {
    let resources = [
        ("db", Interface::RelationalDatabase, json!({"postgres": {}})),
        ("media", Interface::ObjectStorage, json!({"bucket": {}})),
        ("cache", Interface::Cache, json!({"cache": {}})),
        ("events", Interface::Stream, json!({"stream": {}})),
        ("login", Interface::IdentityConfidentialClient, json!({"identity": {"callback": "/signin"}})),
    ];
    let keys = resources.iter().flat_map(|(key, interface, _)| interface.properties().iter().map(move |field| (field.to_string().to_lower_camel_case(), *key))).collect();
    link_program_values(document, &keys);
    let resources = Value::from_iter(resources.into_iter().map(|(key, _, resource)| (key.to_owned(), resource)));
    json!({"id": SUPPLIER, "source": {"node": {"path": "."}}, "resources": resources, "settings": {"region": "eu"}})
}

fn link_program_values(value: &mut Value, keys: &BTreeMap<String, &str>) {
    match value {
        Value::Array(items) => items.iter_mut().for_each(|item| link_program_values(item, keys)),
        Value::Object(fields) => {
            let resource = fields.get("connectionField").and_then(|program| program.get("field")).and_then(Value::as_str).and_then(|field| keys.get(field)).copied();
            let mut link = |tag, key: Option<&str>| {
                let program = fields.get_mut(tag).and_then(Value::as_object_mut);
                program.zip(key).into_iter().for_each(|(program, key)| {
                    program.insert("app".to_owned(), json!(SUPPLIER));
                    program.insert("key".to_owned(), json!(key));
                });
            };
            link("connectionField", resource);
            link("appSetting", Some("region"));
            fields.values_mut().for_each(|field| link_program_values(field, keys));
        }
        _ => (),
    }
}
