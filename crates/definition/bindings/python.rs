use itertools::{Either, Itertools};
use serde_json::Value;
use zirbana::names::python_identifier;

use crate::declarations::{Admitted, Body, Case, Catalog, Declaration, Field, Form, Type, Usage, quoted, split_qualified};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
pub(crate) struct Spelling<'catalog, 'schema> {
    pub(crate) catalog: &'catalog Catalog<'schema>,
    pub(crate) package: &'catalog str,
    pub(crate) module: Option<&'catalog str>,
    pub(crate) usage: Usage,
}

impl Spelling<'_, '_> {
    pub(crate) fn annotation(&self, value: &Type) -> String { value.render(&|form| self.spell(form)) }

    pub(crate) fn named(&self, name: &str) -> String {
        match split_qualified(name) {
            (own, local) if own == self.module => local.to_owned(),
            (own, local) => format!("{}.{local}", own.unwrap_or(self.package)),
        }
    }

    pub(crate) fn declaration(&self, name: &str, description: &str, body: &Body<'_>, translate: &impl Fn(&str) -> String) -> String {
        let local = split_qualified(name).1;
        let target = if self.catalog.is_parameterized(name) { format!("{local}[T]") } else { local.to_owned() };
        match body {
            Body::Record(fields) => self.record(local, &target, description, fields, translate),
            Body::Words(words) => [listed(0, &format!("type {target} = Literal["), &words.iter().map(|word| quoted(&word.text)).collect::<Vec<_>>(), "]"), docstring(0, description)].join("\n"),
            body => format!("type {target} = {}\n{}", self.body(body), docstring(0, description)),
        }
    }

    fn record(&self, name: &str, target: &str, description: &str, fields: &[Field<'_>], translate: &impl Fn(&str) -> String) -> String {
        let closed = if self.usage == Usage::Report { "" } else { ", closed=True" };
        let annotated = |field: &Field<'_>| {
            let own = self.annotation(&field.value);
            if field.is_required() { own } else { format!("NotRequired[{own}]") }
        };
        let (members, keywords): (Vec<_>, Vec<_>) = fields.iter().partition(|field| is_member(field.name));
        let functional = |class: &str, closed: &str| {
            let entries = keywords.iter().map(|field| format!("    {}: {},\n", quoted(field.name), quoted(&annotated(field)))).join("");
            format!("{class} = TypedDict({}, {{\n{entries}}}{closed})\n", quoted(class))
        };
        match (members.as_slice(), keywords.as_slice()) {
            ([], [_, ..]) => [functional(name, closed), docstring(0, description)].concat(),
            (members, keywords) => {
                let base = format!("_{name}");
                let (above, base) = if keywords.is_empty() { (String::new(), "TypedDict") } else { ([functional(&base, "").as_str(), "\n\n"].concat(), base.as_str()) };
                let summary = docstring(4, description);
                let entries = members.iter().map(|field| format!("    {}: {}\n{}", field.name, annotated(field), docstring(4, &translate(field.description.unwrap_or_default())))).join("");
                let gap = if summary.is_empty() || entries.is_empty() { "" } else { "\n" };
                let empty = if summary.is_empty() && entries.is_empty() { "    pass\n" } else { "" };
                format!("{above}class {target}({base}{closed}):\n{summary}{gap}{entries}{empty}")
            }
        }
    }

    pub(crate) fn body(&self, body: &Body<'_>) -> String {
        match body {
            Body::Alias(value) | Body::Tree(value) => self.annotation(value),
            Body::Words(words) => format!("Literal[{}]", words.iter().map(|word| quoted(&word.text)).join(", ")),
            Body::Union(cases) => self.union(cases),
            Body::Expression(values) => values.iter().map(|value| self.annotation(value)).join(" | "),
            Body::Record(_) => format!("{}[str, object]", self.mapping()),
        }
    }

    const fn mapping(&self) -> &'static str { if matches!(self.usage, Usage::Definition) { "Mapping" } else { "dict" } }

    fn union(&self, cases: &[Case<'_>]) -> String {
        let (words, rest): (Vec<_>, Vec<_>) =
            cases.iter().partition_map(|case| if let Form::Literal(value) = &case.value.0 { Either::Left(literal(value)) } else { Either::Right(self.annotation(&case.value)) });
        let words = (!words.is_empty()).then(|| format!("Literal[{}]", words.join(", ")));
        words.into_iter().chain(rest).unique().join(" | ")
    }

    fn spell(&self, form: Form<String>) -> String {
        match form {
            Form::Json => match self.usage {
                Usage::Definition => "Mapping[str, object] | bool".to_owned(),
                Usage::Request | Usage::Report => "JsonValue".to_owned(),
            },
            Form::Null => "None".to_owned(),
            Form::Boolean => "bool".to_owned(),
            Form::Integer(_) => "int".to_owned(),
            Form::Number => "float".to_owned(),
            Form::Text | Form::Uuid | Form::Microseconds => "str".to_owned(),
            Form::Literal(value) => format!("Literal[{}]", literal(&value)),
            Form::List { item, .. } => format!("{}[{item}]", if self.usage == Usage::Definition { "ListOf" } else { "list" }),
            Form::OneOrMany { item, non_empty } => format!("{item} | {}", self.spell(Form::List { item: item.clone(), non_empty })),
            Form::Tuple(items) => format!("list[{}]", items.iter().unique().join(" | ")),
            Form::Map(item) => format!("{}[str, {item}]", self.mapping()),
            Form::Nullable(item) => format!("{item} | None"),
            Form::Declared(name) => match self.catalog.declarations.get(&name) {
                Some(Declaration { is_anonymous: true, body: body @ (Body::Alias(_) | Body::Words(_) | Body::Union(_)), .. }) => self.body(body),
                Some(Declaration { body: Body::Words(_), .. }) if self.usage == Usage::Report => format!("{name} | str"),
                _ if self.catalog.is_parameterized(&name) => format!("{name}[T]"),
                _ => self.named(&name),
            },
            Form::Applied { name, argument } => format!("{name}[{argument}]"),
            Form::Parameter => "T".to_owned(),
            Form::Handle(name) | Form::Tree(name) | Form::Expression { name, admitted: Admitted::Named } => self.named(&name),
            Form::Key(name) => format!("str | {}", self.named(&name)),
            Form::Expression { name, admitted: Admitted::Public } => self.named(&format!("Public{name}")),
            Form::Expression { admitted: Admitted::Unnamed, .. } => self.named("Entry"),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn listed(column: usize, open: &str, items: &[String], close: &str) -> String {
    const LINE_LENGTH: usize = 120;
    let line = format!("{open}{}{close}", items.join(", "));
    if column + line.len() < LINE_LENGTH && !line.contains('\n') {
        line
    } else {
        let indentation = " ".repeat(column);
        format!("{open}\n{}{indentation}{close}", items.iter().map(|item| format!("{indentation}    {item},\n")).join(""))
    }
}

pub(crate) fn docstring(column: usize, text: &str) -> String {
    let indentation = " ".repeat(column);
    let lines = text.lines().map(|line| line.trim_end().replace('\\', "\\\\").replace('"', "\\\"")).collect::<Vec<_>>();
    match lines.as_slice() {
        [] => String::new(),
        [line] => format!("{indentation}\"\"\"{line}\"\"\"\n"),
        [first, rest @ ..] => {
            let rest = rest.iter().map(|line| if line.is_empty() { "\n".to_owned() } else { format!("{indentation}{line}\n") }).join("");
            format!("{indentation}\"\"\"{first}\n{rest}{indentation}\"\"\"\n")
        }
    }
}

fn literal(value: &Value) -> String {
    match value {
        Value::Bool(true) => "True".to_owned(),
        Value::Bool(false) => "False".to_owned(),
        Value::Null => "None".to_owned(),
        Value::Number(_) | Value::String(_) | Value::Array(_) | Value::Object(_) => value.to_string(),
    }
}

fn is_member(name: &str) -> bool {
    name.starts_with(|head: char| head == '_' || head.is_alphabetic())
        && name.chars().all(|character| character == '_' || character.is_alphanumeric())
        && !matches!(name, "False" | "None" | "True")
        && python_identifier(name) != format!("{name}_")
        && !name.starts_with("__")
}
