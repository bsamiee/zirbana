use core::{fmt::Display, iter, mem};
use std::process::{Command, Output};
use std::{collections::BTreeMap, io, path::Path};

use heck::AsLowerCamelCase;
use itertools::{Either, Itertools};
use serde_json::{Value, json};
use tempfile::TempDir;
use zirbana::{names::python_identifier, schema::EXTENSION};
use zirbana_project_tests::samples::{definition, forms};

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const ROOT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../..");
const PYTHON_PACKAGES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../../sdks/python/zirbana/python");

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
        let files = stems.iter().map(|stem| project.join(self.filename(stem.as_ref()))).collect_vec();
        let output = match self {
            Self::TypeScript => {
                let (root, settings) = (Path::new(ROOT), self.project()?);
                let options = json!({ "extends": root.join("tests/fixtures/tsconfig.json"), "compilerOptions": { "types": ["node"] }, "files": files });
                fs_err::write(settings.path().join("tsconfig.json"), options.to_string())?;
                Command::new(root.join("node_modules/.bin/tsc")).args(["--pretty", "false", "-p"]).arg(settings.path()).output()?
            }
            Self::Python => Command::new("ty").args(["check", "--project", ROOT, "--extra-search-path", PYTHON_PACKAGES]).args(files).output()?,
        };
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
        read_evaluation(written.path())
    }

    pub(crate) fn evaluate_statements(self, statements: &str) -> Result<(Value, BTreeMap<String, (String, usize)>), Failure> {
        let names = "app, backend, bucket, environment, grant, granted, json, local, node, override, postgres, queue, route";
        let import = match self {
            Self::TypeScript => format!("import {{ {names} }} from 'zirbana';"),
            Self::Python => format!("from zirbana import {names}"),
        };
        let project = self.project()?;
        fs_err::write(project.path().join(self.filename("backend")), format!("{import}\n{statements}\n"))?;
        self.evaluate(project.path(), "backend")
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
    pub(crate) fn new(language: Runtime, schema: &'schema Value, document: Value) -> Self {
        let source = document.clone();
        let mut program = Self { language, schema, text: String::new(), document, calls: 0, lines: BTreeMap::new() };
        let (start, end) = match language {
            Runtime::TypeScript => ("export default ", ";"),
            Runtime::Python => ("import typing, zirbana; true, false, null = True, False, None; project = (", ")"),
        };
        let backend = program.render_value(schema, &source, "", schema.get("title").and_then(Value::as_str).unwrap_or_default());
        Self { text: format!("{start}{backend}{end}\n"), ..program }
    }

    fn record_python_line(&mut self, place: &str) {
        match self.language {
            Runtime::TypeScript => (),
            Runtime::Python => _ = self.lines.entry(place.to_owned()).or_insert(self.calls + 1),
        }
    }

    fn render_value(&mut self, node: &'schema Value, value: &Value, place: &str, name: &'schema str) -> String {
        let (name, target) = definition(self.schema, node).unwrap_or((name, node));
        match value {
            _ if ["reference", "kind"].iter().any(|word| role(node, word).or_else(|| role(target, word)).is_some()) => self.language.unchecked(value),
            _ if let Some((tag, builder)) = role(node, "copied").and_then(Value::as_str).and_then(|tag| Some((tag, self.find_tagged_variant(tag)?))) => {
                let (calls, lines) = (self.calls, mem::take(&mut self.lines));
                let copied = self.render_call(builder, &json!({ tag: value }), place, name);
                (self.calls, self.lines) = (calls, lines);
                self.language.unchecked(copied.trim_start())
            }
            _ if target.get(EXTENSION).is_some_and(|annotation| annotation == "tree") => self.render_data(target, value, place, name),
            _ if let Some(form) = forms(target).and_then(|forms| forms.iter().find(|form| self.matches_schema(form, value))) => self.render_value(form, value, place, name),
            _ if role(target, "builder").is_some() => {
                let call = self.render_call(target, value, place, name);
                if *value == json!({ "secret": {} }) { self.language.unchecked(call) } else { call }
            }
            _ if let Some(parts) = value.pointer("/join/parts").and_then(Value::as_array) => self.render_join(parts, place),
            Value::Object(fields) => {
                let is_public = node.get(EXTENSION).is_some_and(|annotation| annotation == "public");
                let row = target.get("patternProperties").and_then(|patterns| patterns.as_object()?.values().next()).or_else(|| target.get("additionalProperties"));
                let mut rows = fields.iter().map(|(key, field)| {
                    let held = target.get("properties").and_then(|known| known.get(key)).or(row).unwrap_or(target);
                    let place = format!("{place}/{key}");
                    self.record_python_line(&place);
                    let text = self.render_value(held, field, &place, name);
                    format!("{}: {}", Value::from(key.as_str()), if is_public { self.language.unchecked(text) } else { text })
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

    fn render_data(&mut self, tree: &'schema Value, value: &Value, place: &str, name: &'schema str) -> String {
        let expression = forms(tree).into_iter().flatten().find(|form| form.get("$ref").is_some_and(|target| target != "#/$defs/Tree")).unwrap_or(tree);
        match value {
            _ if let Some(Value::Object(fields)) = value.get("object") => {
                let mut rows = fields.iter().map(|(key, field)| {
                    let place = format!("{place}/object/{key}");
                    self.record_python_line(&place);
                    format!("{}: {}", Value::from(key.as_str()), self.render_data(tree, field, &place, name))
                });
                format!("{{{}}}", rows.join(", "))
            }
            _ if let Some(Value::Array(items)) = value.get("array") => {
                let mut rows = items.iter().enumerate().map(|(index, item)| {
                    let place = format!("{place}/array/{index}");
                    self.record_python_line(&place);
                    self.render_data(tree, item, &place, name)
                });
                format!("[{}]", rows.join(", "))
            }
            Value::Null | Value::Number(_) => value.to_string(),
            _ => self.render_value(expression, value, place, name),
        }
    }

    fn render_join(&mut self, parts: &[Value], place: &str) -> String {
        let expression = self.schema.pointer("/$defs/Expression").unwrap_or(self.schema);
        let marker = match self.language {
            Runtime::TypeScript => {
                self.calls += 1;
                self.lines.insert(place.to_owned(), self.calls + 1);
                "$"
            }
            Runtime::Python => "",
        };
        let text = parts.iter().enumerate().map(|(index, part)| format!("{marker}{{{}}}", self.render_value(expression, part, &format!("{place}/join/parts/{index}"), "Expression"))).join("");
        match self.language {
            Runtime::TypeScript => format!("\n{}`{text}`", self.language.function("join")),
            Runtime::Python => format!("t\"{text}\""),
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
        let required = record.get("required").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).collect_vec();
        let mut options = fields.iter().filter(|(key, node)| order(key, node) == Order::Option && node.get(EXTENSION).is_none_or(|word| word != "version"));
        let has_options_first = matches!(language, Runtime::TypeScript) && options.any(|(key, _)| required.contains(key));
        let stated = fields.iter().filter(|(_, node)| node.get(EXTENSION).is_none_or(|word| word != "version")).filter_map(|(&key, &node)| Some((order(key, node), key, node, given.get(key)?)));
        let (arguments, options): (Vec<_>, Vec<_>) = stated.sorted_by_key(|(rank, ..)| (has_options_first && *rank == Order::Declaration, *rank)).partition_map(|(rank, key, node, held)| {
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
        let (leading, held) = arguments.split_at(positional.iter().filter(|key| given.get(**key).is_some()).count());
        let written = if has_options_first { [leading, &options, held].concat() } else { [leading, held, &options].concat() };

        for (key, _) in fields.iter().filter(|(_, node)| role(node, "copied").is_some()) {
            let copied = self.document.pointer_mut(&format!("{place}/{key}")).and_then(Value::as_object_mut);
            copied.into_iter().for_each(|source| source.retain(|held, _| !fields.contains_key(held.as_str())));
        }
        format!("\n{}({})", language.function(name), written.join(", "))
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

// --- [FIXTURES] ------------------------------------------------------------------------

pub(crate) fn spellings() -> Result<(schemars::Schema, Value), Failure> {
    let rule = |tag: &str| {
        let payload = json!({ "properties": { "in": { "type": "string" } }, "required": ["in"] });
        json!({ "x-builder": { "builder": ["in"] }, "properties": { tag: payload }, "required": [tag] })
    };
    let partition = |variant: &str, every: &str| json!({ "title": variant, "properties": { "every": { "type": every } }, "required": ["every"] });
    let port = json!({ "anyOf": [{ "title": "Name", "type": "string" }, { "title": "Number", "type": "integer" }] });
    let ports = json!({ "anyOf": [port, { "title": "List", "type": "array", "items": port }] });
    let schema = json!({
        "title": "Backend",
        "x-builder": { "builder": ["max-size"] },
        "properties": {
            "2fa": { "type": "boolean" }, "max-size": { "type": "integer" }, "read-only": { "type": "boolean" }, "rest": { "$ref": "#/$defs/Rest" },
            "partitions": { "items": { "$ref": "#/$defs/Partition" } },
            "delivery": { "$ref": "#/$defs/Delivery" }, "ports": ports, "labels": { "type": "object", "additionalProperties": ports },
            "rules": { "items": { "$ref": "#/$defs/Rule" } }, "window": { "$ref": "#/$defs/Window" }
        },
        "required": ["max-size"],
        "$defs": {
            "Delivery": { "anyOf": [rule("github")] }, "Partition": { "anyOf": [partition("Time", "string"), partition("Count", "integer")] },
            "Rest": { "type": "object" }, "Rule": { "anyOf": [rule("delete"), rule("none")] },
            "Window": { "properties": { "from": { "enum": ["a", "b"] }, "max-age": { "type": "integer" } }, "required": ["from"] }
        }
    });
    let (partitions, rules) = (json!([{ "every": "1d" }, { "every": 7 }]), json!([{ "delete": { "in": "a" } }, { "none": { "in": "b" } }]));
    let document = json!({ "2fa": true, "max-size": 5, "read-only": true, "window": { "from": "a", "max-age": 1 }, "rest": {}, "rules": rules, "partitions": partitions, "ports": ["http", 7], "labels": { "a": ["http", 7], "b": "http" }, "delivery": { "github": { "in": "c" } } });
    Ok((schema.try_into()?, document))
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn read_evaluation(written: &Path) -> Result<(Value, BTreeMap<String, (String, usize)>), Failure> {
    let document = zirbana::decoding::read(&fs_err::read(written.join("document.json"))?)?;
    let sites = zirbana::decoding::read::<Vec<(Vec<Value>, String, usize)>>(&fs_err::read(written.join("positions.json"))?)?;
    let place = |steps: Vec<Value>| steps.iter().fold(String::new(), |above, step| format!("{above}/{}", step.as_str().map_or_else(|| step.to_string(), str::to_owned)));
    Ok((document, sites.into_iter().map(|(steps, file, line)| (place(steps), (file, line))).collect()))
}

pub(crate) fn assert_lines(sites: &BTreeMap<String, (String, usize)>, folder: &Path, starts: [(&str, &str); 3]) -> io::Result<()> {
    let line = |(file, start): (&str, &str)| {
        let text = fs_err::read_to_string(folder.join(file))?;
        Ok(text.lines().position(|line| line.trim_start().starts_with(start)).map(|index| (file.to_owned(), index + 1)))
    };
    let wanted = starts.into_iter().map(line).collect::<io::Result<Vec<_>>>()?;
    let written = ["/local/instances/0", "/environments/0", ""].map(|place| sites.get(place).cloned());
    assert_eq!(written.as_slice(), wanted, "a record stands where its builder was called, inside a function as well");
    Ok(())
}

pub(crate) fn output_text(output: &Output) -> String { [&output.stdout, &output.stderr].map(|bytes| String::from_utf8_lossy(bytes).into_owned()).concat() }

fn role<'schema>(node: &'schema Value, role: &str) -> Option<&'schema Value> { node.get(EXTENSION)?.get(role) }

fn is_record(node: &Value) -> bool { node.get("type").is_some_and(|word| word == "object") }

fn properties(node: &Value) -> impl Iterator<Item = (&str, &Value)> { node.get("properties").and_then(Value::as_object).into_iter().flatten().map(|(key, field)| (key.as_str(), field)) }
