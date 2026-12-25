use std::collections::{BTreeMap, BTreeSet};

use heck::AsLowerCamelCase;
use itertools::Itertools;
use serde_json::Value;
use zirbana::errors::{Pointer, Segment};
use zirbana::names::python_identifier;
use zirbana::schema::EXTENSION;
use zirbana_project_tests::samples::{definition, forms};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Language {
    TypeScript,
    Python,
}

impl Language {
    fn spelled(self, name: &str) -> String {
        match self {
            Self::TypeScript => name.to_owned(),
            Self::Python => python_identifier(name),
        }
    }

    fn unchecked(self, value: &str) -> String {
        match self {
            Self::TypeScript => format!("({value} as any)"),
            Self::Python => format!("cast(Any, {value})"),
        }
    }
}

pub(crate) struct Program<'schema> {
    language: Language,
    schema: &'schema Value,
    imports: BTreeSet<String>,
    pub(crate) calls: Vec<Pointer>,
    pub(crate) lines: BTreeMap<Pointer, usize>,
}

struct Call<'schema, 'given> {
    name: &'given str,
    record: &'schema Value,
    given: &'given Value,
    place: Pointer,
}

impl<'schema> Program<'schema> {
    pub(crate) fn new(language: Language, schema: &'schema Value, document: &Value) -> (Self, String) {
        let mut program = Self { language, schema, imports: BTreeSet::new(), calls: Vec::new(), lines: BTreeMap::new() };
        let backend = program.written(schema, document, &Pointer::default(), "Backend");
        let imports = program.imports.iter().join("; ");
        let text = match language {
            Language::TypeScript => format!("{imports}; export default {backend};\n"),
            Language::Python => format!("from typing import Any, cast; {imports}; project = ({backend})\n"),
        };
        (program, text)
    }

    fn stands(&mut self, place: &Pointer) { self.lines.insert(place.clone(), self.calls.len() + 1); }

    fn calls(&mut self, place: &Pointer) {
        self.calls.push(place.clone());
        self.stands(place);
    }

    fn written(&mut self, node: &'schema Value, value: &Value, place: &Pointer, name: &str) -> String {
        if role(node, "reference").is_some() {
            return self.language.unchecked(&value.to_string());
        }
        if let Some((defined, target)) = definition(self.schema, node) {
            return if role(target, "kind").is_some() { self.language.unchecked(&value.to_string()) } else { self.written(target, value, place, defined) };
        }
        if let Some(form) = forms(node).and_then(|forms| forms.iter().find(|form| self.admits(form, value))) {
            let tagged = role(form, "builder").and_then(|_| value.as_object()?.iter().next()).and_then(|(tag, given)| Some((tag, given, form.get("properties")?.get(tag)?)));
            let Some((tag, given, payload)) = tagged else { return self.written(form, value, place, name) };
            let payload = definition(self.schema, payload).map_or(payload, |(_, target)| target);
            let is_record = payload.get("type").is_some_and(|word| word == "object");
            self.calls(place);
            return self.called(
                form,
                &if is_record { Call { name: tag, record: payload, given, place: place.join([Segment::Key(tag.clone())]) } } else { Call { name, record: form, given: value, place: place.clone() } },
            );
        }
        match value {
            _ if role(node, "builder").is_some() => {
                self.calls(place);
                self.called(node, &Call { name, record: node, given: value, place: place.clone() })
            }
            Value::Object(fields) => {
                let each = ["patternProperties", "additionalProperties"]
                    .into_iter()
                    .find_map(|keyword| node.get(keyword))
                    .map(|items| items.as_object().and_then(|held| held.values().next()).filter(|item| item.is_object()).unwrap_or(items));
                let rows = fields.iter().map(|(key, field)| {
                    let inner = node.get("properties").and_then(|known| known.get(key)).or(each).unwrap_or(node);
                    let at = place.join([Segment::Key(key.clone())]);
                    self.stands(&at);
                    format!("{}: {}", Value::from(key.as_str()), self.written(inner, field, &at, name))
                });
                format!("{{{}}}", rows.collect_vec().join(", "))
            }
            Value::Array(items) => format!("[{}]", self.items(node, items, place).join(", ")),
            Value::Bool(flag) if self.language == Language::Python => if *flag { "True" } else { "False" }.to_owned(),
            _ => value.to_string(),
        }
    }

    fn items(&mut self, node: &'schema Value, items: &[Value], place: &Pointer) -> Vec<String> {
        let each = items.iter().enumerate().map(|(index, item)| {
            let at = place.join([Segment::Index(index)]);
            self.stands(&at);
            self.written(node.get("items").unwrap_or(node), item, &at, "")
        });
        each.collect()
    }

    fn called(&mut self, builder: &'schema Value, Call { name, record, given, place }: &Call<'schema, '_>) -> String {
        let positional = role(builder, "builder").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).collect_vec();
        let fields = record.get("properties").and_then(Value::as_object).into_iter().flatten().collect_vec();
        let parts = fields.iter().filter(|(key, _)| !positional.contains(&key.as_str())).filter_map(|(key, node)| Some((key.as_str(), self.built(node)?))).collect_vec();
        let is_part = |key: &str| parts.iter().any(|(held, target)| *held == key && parts.iter().filter(|(_, other)| other == target).count() == 1);
        let (module, local) = name.split_once('.').map_or((None, *name), |(module, local)| (Some(module), local));
        let function = self.language.spelled(&AsLowerCamelCase(local).to_string());
        self.imports.insert(match (self.language, module) {
            (Language::TypeScript, None) => format!("import {{ {function} }} from 'zirbana'"),
            (Language::TypeScript, Some(module)) => format!("import {{ {module} }} from 'zirbana/{module}'"),
            (Language::Python, module) => format!("from zirbana import {}", module.unwrap_or(&function)),
        });

        let stated = |key: &str| Some((fields.iter().find(|(held, _)| *held == key)?.1, given.get(key)?, place.join([Segment::Key(key.to_owned())])));
        let mut arguments = Vec::new();
        for key in &positional {
            let Some((node, value, at)) = stated(key) else { break };
            self.stands(&at);
            let identity = value.as_str().and_then(|id| id.split_once(':')).filter(|_| *key == "id").map(|(_, id)| Value::from(id).to_string());
            arguments.push(match (identity, role(node, "copied").and_then(Value::as_str), definition(self.schema, node)) {
                (Some(identity), ..) => identity,
                (_, Some(tag), Some((_, target))) => {
                    let lines = self.lines.clone();
                    let copied = self.called(self.tagged(tag).unwrap_or(node), &Call { name: tag, record: target, given: value, place: at });
                    self.lines = lines;
                    self.language.unchecked(copied.trim_start())
                }
                _ => self.written(node, value, &at, ""),
            });
        }
        for (node, value, at) in fields.iter().filter(|(key, _)| is_part(key)).filter_map(|(key, _)| stated(key)) {
            match value {
                Value::Array(items) => arguments.extend(self.items(node, items, &at)),
                _ => arguments.push(self.written(node, value, &at, "")),
            }
        }
        let mut options = Vec::new();
        for (key, _) in fields.iter().filter(|(key, node)| !positional.contains(&key.as_str()) && !is_part(key) && node.get(EXTENSION).is_none_or(|word| word != "version")) {
            let Some((node, value, at)) = stated(key) else { continue };
            self.stands(&at);
            let option = self.written(node, value, &at, "");
            options.push(if self.language == Language::Python { format!("{}={option}", self.language.spelled(key)) } else { format!("{key}: {option}") });
        }
        if self.language == Language::Python {
            arguments.extend(options);
        } else if !options.is_empty() {
            arguments.push(format!("{{ {} }}", options.join(", ")));
        }
        format!("\n{}{function}({})", module.map_or_else(String::new, |module| format!("{module}.")), arguments.join(", "))
    }

    fn built(&self, node: &'schema Value) -> Option<&'schema str> {
        definition(self.schema, node.get("items").unwrap_or(node)).filter(|(_, target)| role(target, "builder").is_some()).map(|(name, _)| name)
    }

    fn tagged(&self, tag: &str) -> Option<&'schema Value> {
        let definitions = self.schema.get("$defs")?.as_object()?.values();
        definitions.filter_map(forms).flatten().find(|form| form.get("properties").is_some_and(|fields| fields.get(tag).is_some()))
    }

    fn admits(&self, form: &Value, value: &Value) -> bool {
        let form = definition(self.schema, form).map_or(form, |(_, target)| target);
        let typed = |word: &str| form.get("type").is_some_and(|held| held == word);
        match (forms(form), form.get("const"), form.get("enum").and_then(Value::as_array), value) {
            (Some(forms), ..) => forms.iter().any(|other| self.admits(other, value)),
            (_, Some(word), ..) => word == value,
            (_, _, Some(words), _) => words.contains(value),
            (.., Value::Object(fields)) => form.get("properties").and_then(Value::as_object).is_some_and(|known| fields.keys().all(|key| known.contains_key(key))),
            (.., Value::String(_)) => typed("string"),
            (.., Value::Bool(_)) => typed("boolean"),
            (.., Value::Number(_)) => typed("integer"),
            (.., Value::Array(_)) => typed("array"),
            (.., Value::Null) => false,
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn role<'schema>(node: &'schema Value, role: &str) -> Option<&'schema Value> { node.get(EXTENSION)?.get(role) }
