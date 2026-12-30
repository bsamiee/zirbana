use core::{fmt, iter};
use std::collections::BTreeMap;

use itertools::Itertools;
use schemars::JsonSchema;
use serde::de::value::MapAccessDeserializer;
use serde::de::{Error, MapAccess, Unexpected};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Number;
use serde_untagged::UntaggedEnumVisitor;
use validated::Validated;

use crate::decoding::Peeked;
use crate::errors::{Refusal, Site};
use crate::names::VariableName;
use crate::reference::{Definition, Producer, Rewrite, Rewriter};
use crate::resource::connection::{Encoding, Interface, Property};
use crate::schema::{Annotation, builder, record};

// --- [MODULES] -------------------------------------------------------------------------

mod content;
mod view;

// --- [TYPES] ---------------------------------------------------------------------------

pub type ProgramEnvironment = BTreeMap<VariableName, Expression>;

#[record(PartialOrd, Ord, strum::IntoStaticStr, derive_more::Display, derive_more::From)]
#[schemars(description = "Text, a whole number or a boolean.")]
#[serde(untagged, expecting = "expected text, a whole number or a boolean. Write a fraction as text, such as `\"1.1\"`")]
pub enum SettingValue {
    #[from(&str, String)]
    #[strum(serialize = "text")]
    Text(String),
    #[from]
    #[strum(serialize = "a whole number")]
    Integer(i64),
    #[from]
    #[strum(serialize = "a boolean")]
    Boolean(bool),
}

impl From<&SettingValue> for Encoding {
    fn from(value: &SettingValue) -> Self {
        match value {
            SettingValue::Text(_) => Self::Text,
            SettingValue::Integer(_) => Self::Integer,
            SettingValue::Boolean(_) => Self::Flag,
        }
    }
}

// --- [EXPRESSIONS]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema, strum::VariantNames)]
#[strum(serialize_all = "camelCase")]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[schemars(transform = Interface::outputs(), description = "Value a program, setting or build receives: a literal, a field of a declared object, a secret, a join of values, or structured data.")]
pub enum Expression {
    #[schemars(description = "Field of a declared object, resolved for the program that reads it.", transform = builder(&["from", "field"]))]
    Output(Output),
    #[schemars(description = "Entry of the application secret source.", transform = builder(&["name"]))]
    Secret(Secret),
    #[schemars(description = "Value with another one of the same type on the development computer.", transform = builder(&["value", "local"]))]
    LocalValue(Box<LocalValue>),
    #[schemars(description = "Text of each part in order, with nothing between them.")]
    Join(Join),
    #[schemars(description = "Structured data as JSON text, each value with its type. Readers of YAML take it too.", transform = builder(&["value"]))]
    Json {
        #[schemars(description = "Data to write.")]
        value: Box<Tree>,
    },
    #[schemars(description = "Structured data as a TOML document, each value with its type.", transform = builder(&["value"]))]
    Toml {
        #[schemars(description = "Object to write. TOML has no `null`.")]
        value: Box<Tree>,
    },
    #[schemars(description = "Bytes that Base64 text stands for, such as a keystore from a secret store.", transform = builder(&["value"]))]
    Base64 {
        #[schemars(description = "Base64 text. It can have line breaks and leave out its padding.")]
        value: Box<Self>,
    },
    #[serde(untagged)]
    Literal(SettingValue),
}

#[record(PartialOrd, Ord, derive_more::Display)]
#[display("{field} of `{from}`")]
pub struct Output {
    #[schemars(description = "Object that supplies the value, such as `app:shop/database:db`, `app:shop/process:web` or `machine:web`.")]
    pub from: Producer,
    #[schemars(description = "Field of that object, such as `poolUrl`.")]
    pub field: Property,
}

#[record(Default, PartialOrd, Ord)]
pub struct Secret {
    #[schemars(description = "Name of the entry. Omit it in an app setting to read the variable scoped to the app and its key, or in a build secret to read the entry with the name of that secret.")]
    pub name: Option<VariableName> = None,
}

#[record]
pub struct LocalValue {
    #[schemars(description = "Value in named environments.")]
    pub value: Expression,
    #[schemars(description = "Value on the development computer.")]
    pub local: Expression,
}

#[record]
pub struct Join {
    pub parts: Vec<Expression>,
}

impl<T> From<T> for Expression
where SettingValue: From<T>
{
    fn from(value: T) -> Self { Self::Literal(value.into()) }
}

impl<Owner> Rewrite<Owner> for Expression {
    fn rewritten(self, rewriter: &mut impl Rewriter) -> Self {
        match self {
            Self::Literal(SettingValue::Text(text)) => Self::Literal(SettingValue::Text(rewriter.private(text))),
            Self::Output(output) => Self::Output(Rewrite::<Definition>::rewritten(output, rewriter)),
            Self::LocalValue(value) => Self::LocalValue(Rewrite::<Definition>::rewritten(value, rewriter)),
            Self::Join(join) => Self::Join(Rewrite::<Definition>::rewritten(join, rewriter)),
            Self::Json { value } => Self::Json { value: Rewrite::<Definition>::rewritten(value, rewriter) },
            Self::Toml { value } => Self::Toml { value: Rewrite::<Definition>::rewritten(value, rewriter) },
            Self::Base64 { value } => Self::Base64 { value: Rewrite::<Definition>::rewritten(value, rewriter) },
            Self::Secret(_) | Self::Literal(SettingValue::Integer(_) | SettingValue::Boolean(_)) => self,
        }
    }
}

impl<'de> Deserialize<'de> for Expression {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase", deny_unknown_fields)]
        enum Derived {
            Output(Output),
            Secret(Secret),
            LocalValue(Box<LocalValue>),
            Join(Join),
            Json { value: Box<Tree> },
            Toml { value: Box<Tree> },
            Base64 { value: Box<Expression> },
        }
        UntaggedEnumVisitor::new()
            .expecting("text, a whole number, a boolean, `output`, `secret`, `localValue`, `join`, `json`, `toml` or `base64`. Write a fraction as text, such as `\"1.1\"`")
            .string(|text| Ok(Self::from(text)))
            .i64(|number| Ok(Self::from(number)))
            .bool(|flag| Ok(Self::from(flag)))
            .map(|fields| {
                fields.deserialize().map(|derived| match derived {
                    Derived::Output(output) => Self::Output(output),
                    Derived::Secret(secret) => Self::Secret(secret),
                    Derived::LocalValue(value) => Self::LocalValue(value),
                    Derived::Join(join) => Self::Join(join),
                    Derived::Json { value } => Self::Json { value },
                    Derived::Toml { value } => Self::Toml { value },
                    Derived::Base64 { value } => Self::Base64 { value },
                })
            })
            .deserialize(deserializer)
    }
}

// --- [TREES]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema, crate::Rewrite)]
#[serde(rename_all = "camelCase")]
#[schemars(rename = "Tree", transform = Annotation::Tree, description = "Structured data: an object, a list, a number, `null`, or a value that keeps its type.")]
pub enum Tree<Leaf = Expression> {
    #[schemars(description = "Data by key.")]
    Object(BTreeMap<String, Self>),
    #[schemars(description = "Data in order.")]
    Array(Vec<Self>),
    #[serde(untagged)]
    Number(Number),
    #[serde(untagged)]
    Null,
    #[serde(untagged)]
    Leaf(Leaf),
}

impl<'de> Deserialize<'de> for Tree {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        UntaggedEnumVisitor::new()
            .expecting("text, a number, a boolean, `null`, `object`, `array`, or a value such as `output` or `secret`")
            .unit(|| Ok(Self::Null))
            .string(|text| Ok(Self::Leaf(text.into())))
            .bool(|flag| Ok(Self::Leaf(flag.into())))
            .i64(|number| Ok(Self::Leaf(number.into())))
            .u64(|number| Ok(i64::try_from(number).map_or_else(|_| Self::Number(number.into()), |whole| Self::Leaf(whole.into()))))
            .f64(|number| Number::from_f64(number).map(Self::Number).ok_or_else(|| Error::invalid_value(Unexpected::Float(number), &"a finite number")))
            .map(|mut rest| {
                let first = rest.next_key::<String>()?;
                match first.as_deref() {
                    Some("object") => rest.next_value().map(Self::Object),
                    Some("array") => rest.next_value().map(Self::Array),
                    _ => Expression::deserialize(MapAccessDeserializer::new(Peeked { first, rest })).map(Self::Leaf),
                }
            })
            .deserialize(deserializer)
    }
}

impl Tree {
    pub(crate) fn check_table(&self, at: Site) -> Vec<Refusal> {
        let Self::Object(_) = self else { return vec![at.refuse("a TOML document is a table. Give `toml` an object")] };
        let refused = self.nodes(at).filter_map(|(at, node)| match node {
            Self::Null => Some(at.refuse("TOML has no `null`. Leave the key out")),
            Self::Number(number) if number.is_u64() && !number.is_i64() => Some(at.refuse(format!("TOML has whole numbers up to {}. State a greater one as text", i64::MAX))),
            Self::Object(_) | Self::Array(_) | Self::Number(_) | Self::Leaf(_) => None,
        });
        refused.collect()
    }
}

impl<Leaf> Tree<Leaf> {
    fn nodes(&self, at: Site) -> Box<dyn Iterator<Item = (Site, &Self)> + '_> {
        let within: Box<dyn Iterator<Item = (Site, &Self)> + '_> = match self {
            Self::Object(fields) => {
                let at = at.key("object");
                Box::new(fields.iter().flat_map(move |(key, value)| value.nodes(at.key(key))))
            }
            Self::Array(items) => Box::new(at.rows("array", items).flat_map(|(at, item)| item.nodes(at))),
            Self::Number(_) | Self::Null | Self::Leaf(_) => Box::new(iter::empty()),
        };
        Box::new(iter::once((at, self)).chain(within))
    }

    pub(crate) fn leaves(&self) -> Box<dyn Iterator<Item = &Leaf> + '_> {
        match self {
            Self::Object(fields) => Box::new(fields.values().flat_map(Self::leaves)),
            Self::Array(items) => Box::new(items.iter().flat_map(Self::leaves)),
            Self::Leaf(leaf) => Box::new(iter::once(leaf)),
            Self::Number(_) | Self::Null => Box::new(iter::empty()),
        }
    }

    pub(crate) fn traverse<'tree, T>(&'tree self, at: Site, read: &impl Fn(Site, &'tree Leaf) -> Validated<T, Refusal>) -> Validated<Tree<T>, Refusal> {
        match self {
            Self::Object(fields) => {
                let at = at.key("object");
                let fields = fields.iter().map(|(key, value)| value.traverse(at.key(key), read).map(|value| (key.clone(), value)));
                fields.collect::<Validated<_, _>>().map(Tree::Object)
            }
            Self::Array(items) => at.rows("array", items).map(|(place, item)| item.traverse(place, read)).collect::<Validated<_, _>>().map(Tree::Array),
            Self::Number(number) => Validated::Good(Tree::Number(number.clone())),
            Self::Null => Validated::Good(Tree::Null),
            Self::Leaf(leaf) => read(at, leaf).map(Tree::Leaf),
        }
    }
}

impl<Leaf: fmt::Display> fmt::Display for Tree<Leaf> {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Object(fields) => write!(out, "{{{}}}", fields.iter().format_with(", ", |(key, value), write| write(&format_args!("\"{}\": {value}", key.escape_debug())))),
            Self::Array(items) => write!(out, "[{}]", items.iter().format(", ")),
            Self::Number(number) => write!(out, "{number}"),
            Self::Null => out.write_str("null"),
            Self::Leaf(leaf) => write!(out, "{leaf}"),
        }
    }
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use content::{Content, Field, Form, Source, Supplier};
pub(crate) use view::Evaluation;
pub use view::View;
