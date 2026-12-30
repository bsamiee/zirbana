use core::iter;
use std::collections::BTreeSet;

use heck::{ToLowerCamelCase, ToUpperCamelCase};
use itertools::Itertools;
use serde_json::Value;
use zirbana::names::{DOTNET_MEMBERS, csharp_identifier};

use crate::declarations::{Admitted, Body, Catalog, Form, Type, Usage, quoted, split_qualified, unique};
use crate::schema::Width;

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) struct Spelled {
    pub(crate) text: String,
    pub(crate) is_value: bool,
    is_choice: bool,
}

impl Spelled {
    fn value(text: impl Into<String>) -> Self { Self { text: text.into(), is_value: true, is_choice: false } }

    fn reference(text: impl Into<String>) -> Self { Self { text: text.into(), is_value: false, is_choice: false } }
}

#[derive(Clone, Copy)]
pub(crate) struct Spelling<'catalog, 'schema> {
    pub(crate) catalog: &'catalog Catalog<'schema>,
    pub(crate) usage: Usage,
}

impl Spelling<'_, '_> {
    pub(crate) fn annotation(&self, value: &Type) -> String {
        match &value.0 {
            Form::Map(item) if matches!(item.0, Form::Expression { admitted: Admitted::Named, .. }) => "Variables".to_owned(),
            _ => self.render(value, "?").text,
        }
    }

    pub(crate) fn type_name(&self, value: &Type) -> String { self.render(value, "").text }

    fn render(&self, value: &Type, nullable_reference: &str) -> Spelled {
        value.render(&|form| match (&form, self.usage) {
            (Form::Declared(name), _) if let Some(inner) = self.catalog.alias(name) => self.render(inner, nullable_reference),
            (_, Usage::Definition) => self.spell_accepted(form),
            (_, Usage::Request | Usage::Report) => self.spell_message(form, nullable_reference),
        })
    }

    fn spell_accepted(&self, form: Form<Spelled>) -> Spelled {
        match form {
            Form::Integer(_) => Spelled::value("long"),
            Form::Json => Spelled::reference("System.Text.Json.Nodes.JsonNode"),
            Form::List { item, .. } => Spelled::reference(format!("IEnumerable<{}>", item.text)),
            Form::OneOrMany { item, .. } if item.is_choice => Spelled::reference(several(&item.text)),
            Form::Map(item) => Spelled::reference(format!("Dictionary<string, {}>", item.text)),
            Form::Uuid | Form::Microseconds => Spelled::reference("string"),
            form => self.spell_message(form, "?"),
        }
    }

    fn spell_message(&self, form: Form<Spelled>, nullable_reference: &str) -> Spelled {
        match form {
            Form::Json => Spelled::value("JsonElement"),
            Form::Null => Spelled::value("JsonElement?"),
            Form::Boolean | Form::Literal(Value::Bool(_)) => Spelled::value("bool"),
            Form::Integer(Width { unsigned, wide }) => Spelled::value(format!("{}{}", if unsigned { "u" } else { "" }, if wide { "long" } else { "int" })),
            Form::Number | Form::Literal(Value::Number(_)) => Spelled::value("double"),
            Form::Text | Form::Literal(_) => Spelled::reference("string"),
            Form::Uuid =>
                if self.catalog.is_closed() {
                    Spelled::reference("string")
                } else {
                    Spelled::value("Guid")
                },
            Form::Microseconds => Spelled::value("TimeSpan"),
            Form::List { item, .. } => Spelled::reference(format!("IReadOnlyList<{}>", item.text)),
            Form::OneOrMany { item, .. } => Spelled::reference(format!("OneOrMany<{}>", item.text)),
            Form::Tuple(items) => Spelled::reference(format!("Tuple{}<{}>", items.len(), items.iter().map(|item| &item.text).join(", "))),
            Form::Map(item) => Spelled::reference(format!("IReadOnlyDictionary<string, {}>", item.text)),
            Form::Nullable(Spelled { text, is_value, .. }) => Spelled { text: format!("{text}{}", if is_value { "?" } else { nullable_reference }), is_value, is_choice: false },
            Form::Declared(name) => {
                let body = self.catalog.body(&name);
                let is_value = match body {
                    Some(Body::Words(_)) => !self.catalog.is_reported(&name),
                    Some(Body::Union(_)) => self.usage != Usage::Definition && self.catalog.tag(&name).is_none(),
                    Some(Body::Alias(_) | Body::Record(_) | Body::Expression(_) | Body::Tree(_)) | None => false,
                };
                Spelled { text: format!("{}{}", type_name(&name), if self.catalog.is_parameterized(&name) { "<T>" } else { "" }), is_value, is_choice: matches!(body, Some(Body::Union(_))) }
            }
            Form::Applied { name, argument } => Spelled::reference(format!("{name}<{}>", argument.text)),
            Form::Parameter => Spelled::reference("T"),
            Form::Handle(name) => Spelled::reference(type_name(&name)),
            Form::Key(name) => Spelled::reference(format!("Key<{}>", type_name(&name))),
            Form::Expression { admitted: Admitted::Public, .. } => Spelled::reference("PublicExpression"),
            Form::Expression { admitted: Admitted::Named | Admitted::Unnamed, .. } => Spelled::reference("Expression"),
            Form::Tree(_) => Spelled::reference("Tree"),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [NAMES]

pub(crate) fn type_name(name: &str) -> String {
    let (module, local) = split_qualified(name);
    module.map(ToUpperCamelCase::to_upper_camel_case).into_iter().chain([local.to_owned()]).collect()
}

pub(crate) fn several(choice: &str) -> String { format!("{choice}s") }

pub(crate) fn member_name(word: &str) -> String { with_letter(word.to_upper_camel_case()) }

pub(crate) fn parameter_name(word: &str) -> String { with_letter(word.to_lower_camel_case()) }

pub(crate) fn variable(word: &str) -> String { csharp_identifier(word.to_lower_camel_case()) }

pub(crate) fn members<'word>(owner: &str, words: impl IntoIterator<Item = &'word str>) -> Vec<(&'word str, String)> {
    let mut names = iter::once(owner).chain(DOTNET_MEMBERS.iter().copied()).map(str::to_owned).collect::<BTreeSet<_>>();
    words.into_iter().map(|word| (word, unique(&mut names, &member_name(word)))).collect()
}

fn with_letter(name: String) -> String { if name.starts_with(char::is_alphabetic) { name } else { format!("_{name}") } }

// --- [DOCUMENTATION]

pub(crate) fn summary(indentation: &str, text: Option<&str>) -> String { text.map_or_else(String::new, |text| format!("{indentation}/// <summary>{}</summary>\n", prose(text))) }

pub(crate) fn parameter_summary(name: &str, text: &str) -> String { format!("    /// <param name=\"{name}\">{}</param>\n", prose(text)) }

fn prose(text: &str) -> String {
    let escaped = text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
    let line = escaped.lines().map(str::trim).filter(|line| !line.is_empty()).join(" ");
    line.split('`').zip([false, true].into_iter().cycle()).map(|(part, is_code)| if is_code { format!("<c>{part}</c>") } else { part.to_owned() }).collect()
}

pub(crate) fn address(kind: Option<&str>, name: &str) -> String { kind.map_or_else(|| name.to_owned(), |kind| format!("$\"{kind}:{{{name}}}\"")) }

pub(crate) fn key_values<'key>(rows: impl IntoIterator<Item = (&'key str, String)>) -> String { rows.into_iter().map(|(key, value)| format!("({}, {value})", quoted(key))).join(", ") }
