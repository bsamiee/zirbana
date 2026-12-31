use core::{fmt::Display, iter};
use std::{io, path::Path, process::Command};

use heck::AsLowerCamelCase;
use itertools::Itertools;
use serde_json::{Value, json};
use tempfile::TempDir;
use zirbana::{names::python_identifier, schema::EXTENSION};
use zirbana_bindings::Language;
use zirbana_project_tests::samples::{definition, forms};

use crate::languages::{Failure, PYTHON_PACKAGES, ROOT, SCRATCH, filename, printed};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub(crate) enum Syntax {
    TypeScript,
    Python,
}

impl Syntax {
    pub(crate) fn project(self) -> io::Result<TempDir> {
        TempDir::new_in(match self {
            Self::TypeScript => env!("CARGO_MANIFEST_DIR"),
            Self::Python => SCRATCH,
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

    pub(crate) fn assert_typed(self, project: &Path, stems: &[impl AsRef<str>]) -> Result<(), Failure> {
        let files = stems.iter().map(|stem| project.join(filename(self.into(), stem.as_ref()))).collect_vec();
        let output = match self {
            Self::TypeScript => {
                let (root, settings) = (Path::new(ROOT), self.project()?);
                let options = json!({ "extends": root.join("tests/fixtures/tsconfig.json"), "compilerOptions": { "types": ["node"] }, "files": files });
                fs_err::write(settings.path().join("tsconfig.json"), options.to_string())?;
                Command::new(root.join("node_modules/.bin/tsc")).args(["--pretty", "false", "-p"]).arg(settings.path()).output()?
            }
            Self::Python => Command::new("ty").args(["check", "--project", ROOT, "--extra-search-path", PYTHON_PACKAGES]).args(files).output()?,
        };
        assert!(output.status.success(), "{}", printed(&output));
        Ok(())
    }
}

impl From<Syntax> for Language {
    fn from(syntax: Syntax) -> Self {
        match syntax {
            Syntax::TypeScript => Self::TypeScript,
            Syntax::Python => Self::Python,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Order {
    Argument(usize),
    Declaration,
    Option,
}

pub(crate) struct Program<'schema> {
    pub(crate) syntax: Syntax,
    pub(crate) schema: &'schema Value,
}

impl<'schema> Program<'schema> {
    pub(crate) fn render(&self, document: &Value) -> String {
        let backend = self.render_value(self.schema, document, self.schema.get("title").and_then(Value::as_str).unwrap_or_default());
        match self.syntax {
            Syntax::TypeScript => format!("export default {backend};\n"),
            Syntax::Python => format!("import typing, zirbana; true, false, null = True, False, None; project = {backend}\n"),
        }
    }

    fn render_value(&self, node: &'schema Value, value: &Value, name: &'schema str) -> String {
        let (name, target) = definition(self.schema, node).unwrap_or((name, node));
        match value {
            _ if ["reference", "kind"].iter().any(|word| role(node, word).or_else(|| role(target, word)).is_some()) => self.syntax.unchecked(value),
            _ if let Some((tag, builder)) = role(node, "copied").and_then(Value::as_str).and_then(|tag| Some((tag, self.find_tagged_variant(tag)?))) =>
                self.syntax.unchecked(self.render_call(builder, &json!({ tag: value }), name)),
            _ if target.get(EXTENSION).is_some_and(|annotation| annotation == "tree") => self.render_data(target, value, name),
            _ if let Some(form) = forms(target).and_then(|forms| forms.iter().find(|form| self.matches_schema(form, value))) => self.render_value(form, value, name),
            _ if *value == json!({ "secret": {} }) => self.syntax.unchecked(self.render_call(target, value, name)),
            _ if role(target, "builder").is_some() => self.render_call(target, value, name),
            _ if let Some(parts) = value.pointer("/join/parts").and_then(Value::as_array) => self.render_join(parts),
            Value::Object(fields) => {
                let is_public = node.get(EXTENSION).is_some_and(|annotation| annotation == "public");
                let row = target.get("patternProperties").and_then(|patterns| patterns.as_object()?.values().next()).or_else(|| target.get("additionalProperties"));
                let rows = fields.iter().map(|(key, field)| {
                    let held = target.get("properties").and_then(|known| known.get(key)).or(row).unwrap_or(target);
                    let text = self.render_value(held, field, name);
                    format!("{}: {}", Value::from(key.as_str()), if is_public { self.syntax.unchecked(text) } else { text })
                });
                format!("{{{}}}", rows.format(", "))
            }
            Value::Array(items) => format!("[{}]", items.iter().map(|item| self.render_value(target.get("items").unwrap_or(target), item, name)).format(", ")),
            _ => value.to_string(),
        }
    }

    fn render_data(&self, tree: &'schema Value, value: &Value, name: &'schema str) -> String {
        let expression = forms(tree).into_iter().flatten().find(|form| form.get("$ref").is_some_and(|target| target != "#/$defs/Tree")).unwrap_or(tree);
        match value {
            _ if let Some(Value::Object(fields)) = value.get("object") =>
                format!("{{{}}}", fields.iter().map(|(key, field)| format!("{}: {}", Value::from(key.as_str()), self.render_data(tree, field, name))).format(", ")),
            _ if let Some(Value::Array(items)) = value.get("array") => format!("[{}]", items.iter().map(|item| self.render_data(tree, item, name)).format(", ")),
            Value::Null | Value::Number(_) => value.to_string(),
            _ => self.render_value(expression, value, name),
        }
    }

    fn render_join(&self, parts: &[Value]) -> String {
        let expression = self.schema.pointer("/$defs/Expression").unwrap_or(self.schema);
        let text = |marker: &str| parts.iter().map(|part| format!("{marker}{{{}}}", self.render_value(expression, part, "Expression"))).join("");
        match self.syntax {
            Syntax::TypeScript => format!("{}`{}`", self.syntax.function("join"), text("$")),
            Syntax::Python => format!("t\"{}\"", text("")),
        }
    }

    fn render_call(&self, builder: &'schema Value, value: &Value, name: &'schema str) -> String {
        let tagged = properties(builder).exactly_one().ok().and_then(|(tag, payload)| {
            let record = definition(self.schema, payload).map_or(payload, |(_, target)| target);
            is_record(record).then_some((tag, record, value.get(tag)?))
        });
        let (name, record, given) = tagged.unwrap_or((name, builder, value));

        let fields = properties(record).filter(|(_, node)| node.get(EXTENSION).is_none_or(|word| word != "version")).collect_vec();
        let built = |node: &'schema Value| definition(self.schema, node.get("items").unwrap_or(node)).filter(|(_, target)| role(target, "builder").is_some()).map(|(function, _)| function);
        let returned = fields.iter().filter_map(|&(_, node)| built(node)).counts();
        let positional = role(builder, "builder").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).collect_vec();
        let order = |key: &str, node: &'schema Value| match positional.iter().position(|held| *held == key) {
            Some(index) => Order::Argument(index),
            None if built(node).is_some_and(|function| returned.get(function) == Some(&1)) => Order::Declaration,
            None => Order::Option,
        };
        let required = record.get("required").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).collect_vec();
        let has_options_first = matches!(self.syntax, Syntax::TypeScript) && fields.iter().any(|&(key, node)| required.contains(&key) && order(key, node) == Order::Option);
        let stated = fields.iter().filter_map(|&(key, node)| Some((order(key, node), key, node, given.get(key)?)));
        let written = stated.sorted_by_key(|(rank, ..)| (has_options_first && *rank == Order::Declaration, *rank)).map(|(rank, key, node, held)| {
            let text = self.render_value(node, held, name);
            let text = match (rank, self.syntax) {
                (Order::Argument(_), _) if key == "id" => Value::from(held.as_str().and_then(|id| id.split_once(':')).map(|(_, local)| local)).to_string(),
                (Order::Declaration, Syntax::TypeScript) if held.is_array() => format!("...{text}"),
                (Order::Declaration, Syntax::Python) if held.is_array() => format!("*{text}"),
                (Order::Argument(_) | Order::Declaration, _) => text,
                (Order::Option, Syntax::TypeScript) => format!("{key}: {text}"),
                (Order::Option, Syntax::Python) => format!("{}={text}", python_identifier(key)),
            };
            (rank == Order::Option, text)
        });
        let grouped = written.chunk_by(|(is_option, _)| *is_option);
        let arguments = grouped.into_iter().map(|(is_option, texts)| {
            let texts = texts.map(|(_, text)| text).join(", ");
            match self.syntax {
                Syntax::TypeScript if is_option => format!("{{ {texts} }}"),
                Syntax::TypeScript | Syntax::Python => texts,
            }
        });
        format!("{}({})", self.syntax.function(name), arguments.format(", "))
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

fn role<'schema>(node: &'schema Value, role: &str) -> Option<&'schema Value> { node.get(EXTENSION)?.get(role) }

fn is_record(node: &Value) -> bool { node.get("type").is_some_and(|word| word == "object") }

fn properties(node: &Value) -> impl Iterator<Item = (&str, &Value)> { node.get("properties").and_then(Value::as_object).into_iter().flatten().map(|(key, field)| (key.as_str(), field)) }
