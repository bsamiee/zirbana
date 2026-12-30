use itertools::Itertools;

use crate::declarations::{Admitted, Body, Case, Catalog, Declaration, Field, Form, Type, Usage, quoted, split_qualified};
use crate::schema::Width;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
pub(crate) struct Spelling<'catalog, 'schema> {
    pub(crate) catalog: &'catalog Catalog<'schema>,
    pub(crate) module: Option<&'schema str>,
    pub(crate) usage: Usage,
}

impl Spelling<'_, '_> {
    pub(crate) fn annotation(&self, value: &Type) -> String { value.render(&|form| self.spell(form)) }

    pub(crate) fn named(&self, name: &str) -> String {
        match split_qualified(name) {
            (own, local) if own == self.module => local.to_owned(),
            (own, local) => format!("{}.{local}", own.unwrap_or("definition")),
        }
    }

    pub(crate) fn body(&self, body: &Body<'_>) -> String {
        match body {
            Body::Alias(value) | Body::Tree(value) => self.annotation(value),
            Body::Words(words) => words.iter().map(|word| quoted(&word.text)).join(" | "),
            Body::Record(fields) => object(&self.members(fields)),
            Body::Union(cases) => self.union(cases),
            Body::Expression(values) => values.iter().map(|value| self.annotation(value)).join(" | "),
        }
    }

    pub(crate) fn members(&self, fields: &[Field<'_>]) -> Vec<String> {
        fields.iter().map(|field| member(field.name, field.description, field.is_required(), &self.annotation(&field.value))).collect()
    }

    fn union(&self, cases: &[Case<'_>]) -> String {
        let has_words = cases.iter().any(|case| self.catalog.is_words(&case.value));
        let members = cases.iter().map(|case| {
            let own = self.annotation(&case.value);
            if has_words && self.catalog.is_text(&case.value) { format!("({own} & Record<never, never>)") } else { own }
        });
        members.unique().join(" | ")
    }

    fn spell(&self, form: Form<String>) -> String {
        match form {
            Form::Json => if self.usage == Usage::Definition { "object | boolean" } else { "JsonValue" }.to_owned(),
            Form::Null => "null".to_owned(),
            Form::Boolean => "boolean".to_owned(),
            Form::Integer(Width { wide: true, .. }) => "number | bigint".to_owned(),
            Form::Integer(Width { wide: false, .. }) | Form::Number => "number".to_owned(),
            Form::Text | Form::Uuid | Form::Microseconds => "string".to_owned(),
            Form::Literal(value) => value.to_string(),
            Form::List { item, non_empty: false } => format!("ReadonlyArray<{item}>"),
            Form::List { item, non_empty: true } => format!("readonly [{item}, ...ReadonlyArray<{item}>]"),
            Form::OneOrMany { item, non_empty } => format!("{item} | {}", self.spell(Form::List { item: item.clone(), non_empty })),
            Form::Tuple(items) => format!("readonly [{}]", items.join(", ")),
            Form::Map(item) => format!("{{ readonly [key: string]: {item} }}"),
            Form::Nullable(item) => format!("{item} | null"),
            Form::Declared(name) => match self.catalog.declarations.get(&name) {
                Some(Declaration { is_anonymous: true, body, .. }) => self.body(body),
                Some(Declaration { body: Body::Words(_), .. }) if self.usage == Usage::Report => format!("LiteralUnion<{name}>"),
                _ if self.catalog.is_parameterized(&name) => format!("{name}<T>"),
                _ => self.named(&name),
            },
            Form::Applied { name, argument } => format!("{name}<{argument}>"),
            Form::Parameter => "T".to_owned(),
            Form::Handle(name) | Form::Tree(name) | Form::Expression { name, admitted: Admitted::Named } => self.named(&name),
            Form::Key(name) => format!("string | {}", self.named(&name)),
            Form::Expression { name, admitted: Admitted::Public } => format!("{}<Public>", self.named(&name)),
            Form::Expression { name, admitted: Admitted::Unnamed } => format!("{} | Entry<Encoding>", self.named(&name)),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn member(name: &str, description: Option<&str>, is_required: bool, value: &str) -> String {
    format!("{}readonly {}{}: {value}", comment(description.unwrap_or_default()), property(name), if is_required { "" } else { "?" })
}

pub(crate) fn object(members: &[String]) -> String {
    const LONGEST_LINE: usize = 100;
    let line = members.join("; ");
    match members {
        [] => "Record<string, never>".to_owned(),
        _ if line.len() <= LONGEST_LINE && !line.contains('\n') => format!("{{ {line} }}"),
        members => block(members),
    }
}

pub(crate) fn block(members: &[String]) -> String { format!("{{\n{}\n}}", indented(&members.iter().map(|member| format!("{member};")).join("\n"))) }

pub(crate) fn comment(text: &str) -> String {
    let lines = text.lines().map(|line| line.replace("*/", "*\\/")).collect::<Vec<_>>();
    match lines.as_slice() {
        [] => String::new(),
        [line] => format!("/** {line} */\n"),
        lines => format!("/**\n{} */\n", lines.iter().map(|line| [" *", if line.is_empty() { "" } else { " " }, line, "\n"].concat()).collect::<String>()),
    }
}

pub(crate) fn property(key: &str) -> String {
    let is_identifier =
        key.starts_with(|first: char| first.is_ascii_alphabetic() || matches!(first, '_' | '$')) && key.chars().all(|character| character.is_ascii_alphanumeric() || matches!(character, '_' | '$'));
    if is_identifier { key.to_owned() } else { quoted(key) }
}

pub(crate) fn indented(text: &str) -> String { text.lines().map(|line| if line.is_empty() { String::new() } else { format!("    {line}") }).join("\n") }
