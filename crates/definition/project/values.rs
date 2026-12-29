use core::fmt;
use std::collections::BTreeMap;

use itertools::Itertools;
use schemars::JsonSchema;
use serde::{Deserialize, Deserializer, Serialize};
use serde_untagged::UntaggedEnumVisitor;

use crate::errors::{self, Site};
use crate::names::{Domain, Host, Key, Name, VariableName};
use crate::reference::{Address, Id, Kind, Segment};
use crate::resource::connection::{Interface, Property};
use crate::schema::{Annotation, builder, record};

// --- [TYPES] ---------------------------------------------------------------------------

pub type ProgramEnvironment = BTreeMap<VariableName, ProgramValue>;

#[record(PartialOrd, Ord, strum::IntoStaticStr, derive_more::Display, derive_more::From)]
#[schemars(description = "Text, a whole number or a boolean.")]
#[serde(untagged, expecting = "expected text, a whole number or a boolean. Write a fraction as text, such as `\"1.1\"`")]
pub enum SettingValue {
    #[from(&str, String)]
    #[strum(serialize = "text")]
    Text(String),
    #[strum(serialize = "a whole number")]
    Integer(i64),
    #[strum(serialize = "a boolean")]
    Boolean(bool),
}

macro_rules! program_value {
    ($($(#[$variant:meta])* $name:ident { $($(#[$option:meta])* $field:ident: $type:ty),+ $(,)? }),+ $(,)?) => {
        #[serde_with::skip_serializing_none]
        #[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema, derive_more::From)]
        #[serde(rename_all = "camelCase", deny_unknown_fields)]
        #[schemars(transform = Interface::program(), description = "Environment value supplied to a program as text, a reference, or a join of values.")]
        pub enum ProgramValue {
            $($(#[$variant])* #[from(skip)] $name { $($(#[$option])* $field: $type),+ },)+
            #[serde(untagged)]
            #[from(&str, String)]
            Text(String),
        }

        impl<'de> Deserialize<'de> for ProgramValue {
            fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                #[derive(Deserialize)]
                #[serde(rename_all = "camelCase", deny_unknown_fields)]
                enum Expression {
                    $($name { $($field: $type),+ },)+
                }
                UntaggedEnumVisitor::new()
                    .expecting("text or an object with one program value kind")
                    .string(|text| Ok(Self::from(text)))
                    .map(|fields| fields.deserialize().map(|expression| match expression {
                        $(Expression::$name { $($field),+ } => Self::$name { $($field),+ },)+
                    }))
                    .deserialize(deserializer)
            }
        }
    };
}

program_value! {
    #[schemars(transform = builder(&["key", "field"]))]
    ConnectionField {
        #[schemars(transform = Annotation::Reference(vec!["app"]))]
        app: Option<Id<{ Kind::App }>>,
        key: Key,
        field: Property,
    },
    #[schemars(transform = builder(&["key"]))]
    AppSetting {
        #[schemars(transform = Annotation::Reference(vec!["app"]))]
        app: Option<Id<{ Kind::App }>>,
        key: Key,
    },
    #[schemars(transform = builder(&["name"]))]
    NamedSecret { name: VariableName },
    #[schemars(transform = builder(&["domain"]))]
    PublicUrl { domain: Domain, local: Option<String> },
    #[schemars(transform = builder(&["machine"]))]
    MachineAddress {
        #[schemars(transform = Annotation::Reference(vec!["machine"]))]
        machine: Id<{ Kind::Machine }>,
        local: Option<Host>,
    },
    #[schemars(transform = builder(&["parts"]))]
    Join {
        #[schemars(transform = Annotation::Inferred)]
        parts: Vec<ProgramValue>,
    },
}

impl ProgramValue {
    pub fn connections(&self) -> impl Iterator<Item = (Option<&Id<{ Kind::App }>>, &Key, Property)> { self.parts().filter_map(Self::connection) }

    pub(crate) const fn connection(&self) -> Option<(Option<&Id<{ Kind::App }>>, &Key, Property)> {
        match self {
            Self::ConnectionField { app, key, field } => Some((app.as_ref(), key, *field)),
            _ => None,
        }
    }

    pub fn parts(&self) -> impl Iterator<Item = &Self> { self.leaves(|part, _| part) }

    pub(crate) fn located<'value, T>(&'value self, root: impl Fn() -> Site, select: impl Fn(&'value Self) -> Option<T>) -> impl Iterator<Item = (Site, T)> {
        self.leaves(move |part, path| {
            let selected = select(part)?;
            let mut site = root();
            site.field.0.extend(path.iter().flat_map(|&(index, _)| [errors::Segment::Key("join".into()), errors::Segment::Key("parts".into()), errors::Segment::Index(index)]));
            Some((site, selected))
        })
        .flatten()
    }

    fn leaves<'value, T>(&'value self, project: impl Fn(&'value Self, &[(usize, &'value [Self])]) -> T) -> impl Iterator<Item = T> {
        let mut path = Vec::new();
        let mut next = Some(self);
        core::iter::from_fn(move || {
            loop {
                let (index, parts) = match next.take() {
                    Some(Self::Join { parts }) => (0, parts.as_slice()),
                    Some(part) => return Some(project(part, &path)),
                    None => {
                        let (index, rest) = path.pop()?;
                        (index + 1, rest)
                    }
                };
                next = parts.split_first().map(|(part, rest)| {
                    path.push((index, rest));
                    part
                });
            }
        })
    }
}

impl fmt::Display for ProgramValue {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ConnectionField { app: Some(app), key, field } => write!(out, "{field} of `{app}` resource `{key}`"),
            Self::ConnectionField { app: None, key, field } => write!(out, "{field} of this app's resource `{key}`"),
            Self::AppSetting { app: Some(app), key } => write!(out, "`{app}` setting `{key}`"),
            Self::AppSetting { app: None, key } => write!(out, "this app's setting `{key}`"),
            Self::NamedSecret { name } => write!(out, "secret `{name}`"),
            Self::PublicUrl { domain, .. } => write!(out, "public URL of `{domain}`"),
            Self::MachineAddress { machine, .. } => write!(out, "address of `{machine}`"),
            Self::Join { .. } => write!(out, "join of [{}]", self.parts().format(", ")),
            Self::Text(_) => out.write_str("literal text"),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn app_name<'owner>(owner: &'owner Address, app: Option<&'owner Id<{ Kind::App }>>) -> Option<&'owner Name> {
    app.map(Id::name).or_else(|| match owner.root() {
        Segment::App(name) => Some(name),
        _ => None,
    })
}
