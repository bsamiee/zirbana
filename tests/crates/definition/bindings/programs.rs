use core::fmt::Display;
use core::iter;
use std::collections::BTreeMap;

use heck::AsLowerCamelCase;
use itertools::{Either, Itertools};
use serde_json::{Value, json};
use zirbana::names::python_identifier;
use zirbana::schema::EXTENSION;
use zirbana_project_tests::samples::{definition, forms};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub(crate) enum Language {
    TypeScript,
    Python,
}

impl Language {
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
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Order {
    Argument(usize),
    Part,
    Option,
}

pub(crate) struct Program<'schema> {
    language: Language,
    schema: &'schema Value,
    pub(crate) text: String,
    pub(crate) document: Value,
    calls: usize,
    pub(crate) lines: BTreeMap<String, usize>,
}

impl<'schema> Program<'schema> {
    pub(crate) fn new(language: Language, schema: &'schema Value, document: &Value) -> Self {
        let mut program = Self { language, schema, text: String::new(), document: document.clone(), calls: 0, lines: BTreeMap::new() };
        let backend = program.written(schema, document, "", schema.get("title").and_then(Value::as_str).unwrap_or_default());
        let text = match language {
            Language::TypeScript => format!("export default {backend};\n"),
            Language::Python => format!("import typing, zirbana; true, false = True, False; project = ({backend})\n"),
        };
        Self { text, ..program }
    }

    fn stands(&mut self, place: &str) -> Option<usize> { matches!(self.language, Language::Python).then(|| self.lines.insert(place.to_owned(), self.calls + 1)).flatten() }

    fn written(&mut self, node: &'schema Value, value: &Value, place: &str, name: &'schema str) -> String {
        let (name, target) = definition(self.schema, node).unwrap_or((name, node));
        match value {
            _ if ["reference", "kind"].iter().any(|word| role(node, word).or_else(|| role(target, word)).is_some()) => self.language.unchecked(value),
            _ if let Some((tag, builder)) = role(node, "copied").and_then(Value::as_str).and_then(|tag| Some((tag, self.tagged(tag)?))) => {
                let (calls, lines) = (self.calls, self.lines.clone());
                let copied = self.called(builder, &json!({ tag: value }), place, name);
                (self.calls, self.lines) = (calls, lines);
                self.language.unchecked(copied.trim_start())
            }
            _ if let Some(form) = forms(target).and_then(|forms| forms.iter().find(|form| self.admits(form, value))) => self.written(form, value, place, name),
            _ if role(target, "builder").is_some() => self.called(target, value, place, name),
            Value::Object(fields) => {
                let row = target.get("patternProperties").and_then(|patterns| patterns.as_object()?.values().next()).or_else(|| target.get("additionalProperties"));
                let rows = fields.iter().map(|(key, field)| {
                    let held = target.get("properties").and_then(|known| known.get(key)).or(row).unwrap_or(target);
                    let place = format!("{place}/{key}");
                    self.stands(&place);
                    format!("{}: {}", Value::from(key.as_str()), self.written(held, field, &place, name))
                });
                format!("{{{}}}", rows.collect_vec().join(", "))
            }
            Value::Array(items) => {
                let item = target.get("items").unwrap_or(target);
                let rows = items.iter().enumerate().map(|(index, held)| {
                    let place = format!("{place}/{index}");
                    self.stands(&place);
                    self.written(item, held, &place, name)
                });
                format!("[{}]", rows.collect_vec().join(", "))
            }
            _ => value.to_string(),
        }
    }

    fn called(&mut self, builder: &'schema Value, value: &Value, place: &str, name: &'schema str) -> String {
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
            None if built(node).is_some_and(|function| returned.get(function) == Some(&1)) => Order::Part,
            None => Order::Option,
        };
        let stated = fields.iter().filter(|(_, node)| node.get(EXTENSION).is_none_or(|word| word != "version")).filter_map(|(&key, &node)| Some((order(key, node), key, node, given.get(key)?)));
        let (arguments, options): (Vec<_>, Vec<_>) = stated.sorted_by_key(|(rank, ..)| *rank).partition_map(|(rank, key, node, held)| {
            let place = format!("{place}/{key}");
            (rank != Order::Part).then(|| self.stands(&place));
            let text = self.written(node, held, &place, name);
            match (rank, language) {
                (Order::Argument(_), _) if key == "id" => Either::Left(Value::from(held.as_str().and_then(|id| id.split_once(':')).map(|(_, local)| local)).to_string()),
                (Order::Part, Language::TypeScript) if held.is_array() => Either::Left(format!("...{text}")),
                (Order::Part, Language::Python) if held.is_array() => Either::Left(format!("*{text}")),
                (Order::Argument(_) | Order::Part, _) => Either::Left(text),
                (Order::Option, Language::TypeScript) => Either::Right(format!("{key}: {text}")),
                (Order::Option, Language::Python) => Either::Right(format!("{}={text}", python_identifier(key))),
            }
        });
        let options = match language {
            Language::TypeScript if !options.is_empty() => vec![format!("{{ {} }}", options.join(", "))],
            _ => options,
        };

        for (key, _) in fields.iter().filter(|(_, node)| role(node, "copied").is_some()) {
            let copied = self.document.pointer_mut(&format!("{place}/{key}")).and_then(Value::as_object_mut);
            copied.into_iter().for_each(|source| source.retain(|held, _| !fields.contains_key(held.as_str())));
        }
        format!("\n{}({})", language.function(name), [arguments, options].concat().join(", "))
    }

    fn tagged(&self, tag: &str) -> Option<&'schema Value> {
        let definitions = self.schema.get("$defs")?.as_object()?.values();
        definitions.filter_map(forms).flatten().find(|form| properties(form).any(|(key, _)| key == tag))
    }

    fn admits(&self, form: &Value, value: &Value) -> bool {
        let target = definition(self.schema, form).map_or(form, |(_, target)| target);
        let is_whole = || {
            is_record(target) == value.is_object()
                && target.get("const").is_none_or(|word| word == value)
                && target.get("enum").and_then(Value::as_array).is_none_or(|words| words.contains(value))
                && value.as_object().is_none_or(|fields| fields.keys().all(|key| properties(target).any(|(known, _)| known == key)))
        };
        forms(target).map_or_else(is_whole, |forms| forms.iter().any(|other| self.admits(other, value)))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn role<'schema>(node: &'schema Value, role: &str) -> Option<&'schema Value> { node.get(EXTENSION)?.get(role) }

fn is_record(node: &Value) -> bool { node.get("type").is_some_and(|word| word == "object") }

fn properties(node: &Value) -> impl Iterator<Item = (&str, &Value)> { node.get("properties").and_then(Value::as_object).into_iter().flatten().map(|(key, field)| (key.as_str(), field)) }
