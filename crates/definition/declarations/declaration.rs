use core::panic::Location;
use core::sync::atomic::{AtomicU64, Ordering};
use std::{collections::BTreeMap, sync::Arc};

use serde_json::{Number, Value};

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) type Site = &'static Location<'static>;

// --- [DECLARATIONS]

#[derive(Debug)]
pub(crate) struct Kind {
    pub(crate) builder: &'static str,
    pub(crate) tag: Option<&'static str>,
    pub(crate) identity: Option<&'static str>,
    pub(crate) shared: Option<(&'static str, &'static str)>,
    pub(crate) segment: Option<&'static str>,
    pub(crate) child: Option<Child>,
}

#[derive(Debug)]
pub(crate) struct Child {
    pub(crate) field: &'static str,
    pub(crate) kind: &'static str,
    pub(crate) implied: &'static str,
}

#[derive(Debug, Clone)]
pub(crate) struct Declaration {
    pub(crate) kind: &'static Kind,
    pub(crate) site: Site,
    pub(crate) identity: u64,
    pub(crate) fields: Arc<BTreeMap<String, Content>>,
    pub(crate) holder: Option<Arc<Self>>,
}

impl Declaration {
    #[track_caller]
    pub(crate) fn new(kind: &'static Kind) -> Self { Self { kind, site: Location::caller(), identity: identity(), fields: Arc::default(), holder: None } }

    pub(crate) fn held_by(&self, holder: &Self) -> Self { Self { holder: Some(Arc::new(holder.clone())), ..self.clone() } }

    fn text(&self, field: &str) -> Option<&str> { if let Some(Content::Json(Value::String(text))) = self.fields.get(field) { Some(text) } else { None } }

    pub(crate) fn address(&self) -> Option<&str> { self.kind.identity.filter(|_| self.kind.tag.is_none()).and_then(|field| self.text(field)) }

    pub(crate) fn reference(&self) -> Option<String> {
        let shared = || self.kind.shared.and_then(|(field, kind)| Some(format!("{kind}:{}", self.text(field)?)));
        self.address().map(str::to_owned).or_else(shared)
    }

    pub(crate) fn name(&self) -> String { self.reference().unwrap_or_else(|| format!("{}(...)", self.kind.builder)) }

    pub(crate) fn child(&self, name: &str) -> String {
        let kind = self.kind.child.as_ref().map_or("", |child| child.kind);
        format!("{}/{kind}:{name}", self.name())
    }

    pub(crate) fn only_child(&self) -> Result<String, String> {
        let Some(Child { field, implied, .. }) = &self.kind.child else { return Ok(self.name()) };
        let names = if let Some(Content::Map(rows)) = self.fields.get(*field) { rows.keys().map(String::as_str).collect() } else { Vec::new() };
        match names.as_slice() {
            [] => Ok(self.child(implied)),
            [name] => Ok(self.child(name)),
            [..] => Err(format!("{}, which has several {field}. Choose {}", self.name(), names.join(" or "))),
        }
    }

    pub(crate) fn has_rows(&self) -> bool { self.fields.values().any(|field| matches!(field, Content::Map(rows) if rows.values().any(|row| row.identity().is_some()))) }

    pub(crate) fn keys(&self, identity: u64) -> Vec<&str> {
        let rows = self.fields.values().filter_map(|field| if let Content::Map(rows) = field { Some(rows) } else { None });
        rows.flatten().filter(|(_, row)| row.identity() == Some(identity)).map(|(key, _)| key.as_str()).collect()
    }

    pub(crate) fn listed(&self) -> impl Iterator<Item = &Self> {
        let lists = self.fields.values().filter_map(|field| if let Content::List(items) = field { Some(items) } else { None });
        lists.flatten().filter_map(|item| if let Content::Declared(declaration) = item { Some(declaration) } else { None })
    }
}

// --- [VALUES]

#[derive(Debug, Clone)]
pub(crate) enum Content {
    Json(Value),
    List(Vec<Self>),
    Map(BTreeMap<String, Self>),
    Tagged(&'static str, Box<Self>),
    Declared(Declaration),
    Given(Declaration),
    Only(Declaration),
    Copied(Declaration, &'static [&'static str]),
    Output(Producer, &'static str),
    Assigned(Setting),
    Unwritable(String),
}

impl From<Value> for Content {
    fn from(data: Value) -> Self {
        match data {
            Value::Array(items) => Self::List(items.into_iter().map(Self::from).collect()),
            Value::Object(fields) => Self::Map(fields.into_iter().map(|(name, field)| (name, field.into())).collect()),
            scalar @ (Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_)) => Self::Json(scalar),
        }
    }
}

impl Content {
    pub(crate) const fn record() -> Self { Self::Map(BTreeMap::new()) }

    pub(crate) fn text(text: impl Into<String>) -> Self { Self::Json(Value::String(text.into())) }

    pub(crate) fn address(kind: &str, name: impl Into<String>) -> Self { Self::text(format!("{kind}:{}", name.into())) }

    pub(crate) fn integer(number: impl Into<i64>) -> Self { Self::Json(number.into().into()) }

    pub(crate) fn number(number: impl Into<f64>) -> Self {
        let number = number.into();
        Number::from_f64(number).map_or_else(|| Self::Unwritable(number.to_string()), |number| Self::Json(Value::Number(number)))
    }

    pub(crate) const fn flag(flag: bool) -> Self { Self::Json(Value::Bool(flag)) }

    pub(crate) fn declared(self) -> Self {
        match self {
            Self::Given(declaration) if declaration.holder.is_none() => Self::Declared(declaration),
            Self::Output(Producer::Setting(setting), _) if setting.holder.is_none() => Self::Assigned(setting),
            other => other,
        }
    }

    pub(crate) fn linked(self, tag: &'static str) -> Self { if matches!(self, Self::Json(_) | Self::Only(_)) { Self::Tagged(tag, Box::new(self)) } else { self.declared() } }

    const fn identity(&self) -> Option<u64> {
        match self {
            Self::Declared(declaration) => Some(declaration.identity),
            Self::Assigned(setting) => Some(setting.identity),
            _ => None,
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) enum Producer {
    Declared(Declaration),
    Child(String),
    Setting(Setting),
}

macro_rules! fields {
    ($($type:ident: |$own:ident| $fields:expr;)+) => {$(
        impl $type {
            pub(crate) fn with(mut self, key: &str, value: Content) -> Self {
                let $own = &mut self;
                if let Some(fields) = $fields {
                    fields.insert(key.to_owned(), value);
                }
                self
            }

            pub(crate) fn extended(mut self, key: &str, items: impl Iterator<Item = Content>) -> Self {
                let $own = &mut self;
                if let Some(Content::List(list)) = $fields.map(|fields| fields.entry(key.to_owned()).or_insert_with(|| Content::List(Vec::new()))) {
                    list.extend(items);
                }
                self
            }

            pub(crate) fn entered(mut self, key: &str, name: impl Into<String>, value: Content) -> Self {
                let $own = &mut self;
                if let Some(Content::Map(rows)) = $fields.map(|fields| fields.entry(key.to_owned()).or_insert_with(Content::record)) {
                    rows.insert(name.into(), value);
                }
                self
            }
        }
    )+};
}

fields! {
    Declaration: |own| Some(Arc::make_mut(&mut own.fields));
    Content: |own| own.rows();
}

impl Content {
    const fn rows(&mut self) -> Option<&mut BTreeMap<String, Self>> { if let Self::Map(rows) = self { Some(rows) } else { None } }
}

impl Declaration {
    pub(crate) fn given(self, key: &str, value: Option<Content>) -> Self { if let Some(value) = value { self.with(key, value) } else { self } }
}

// --- [EXPRESSIONS]

macro_rules! outputs {
    ($($(#[$doc:meta])* $name:ident),+) => {$(
        $(#[$doc])*
        #[must_use]
        #[derive(Debug, Clone)]
        pub struct $name(pub(crate) Content);

        impl $name {
            pub(crate) const fn new(producer: Producer, field: &'static str) -> Self { Self(Content::Output(producer, field)) }
        }
    )+};
}

outputs! {
    /// Field of a declared object, which a program reads once it runs.
    Output,
    /// Private field of a declared object, such as a password or a URL that holds one.
    PrivateOutput
}

macro_rules! expressions {
    ($($(#[$doc:meta])* $name:ident: $($source:ty),+;)+) => {$(
        $(#[$doc])*
        #[must_use]
        #[derive(Debug, Clone)]
        pub struct $name(pub(crate) Content);

        impl $name {
            pub(crate) fn into_content(self) -> Content { self.0 }
        }

        impl From<&str> for $name {
            fn from(text: &str) -> Self { Self(Content::text(text)) }
        }

        impl From<String> for $name {
            fn from(text: String) -> Self { Self(Content::text(text)) }
        }

        impl From<bool> for $name {
            fn from(flag: bool) -> Self { Self(Content::flag(flag)) }
        }

        impl From<Setting> for $name {
            fn from(setting: Setting) -> Self { Self(Content::Output(Producer::Setting(setting), "value")) }
        }

        impl From<&Setting> for $name {
            fn from(setting: &Setting) -> Self { setting.clone().into() }
        }

        $(impl From<$source> for $name {
            fn from(value: $source) -> Self { Self(value.0) }
        })+

        expressions!(@integers $name: i32, i64, u16, u32);
    )+};
    (@integers $name:ident: $($number:ty),+) => {$(
        impl From<$number> for $name {
            fn from(number: $number) -> Self { Self(Content::integer(number)) }
        }
    )+};
}

expressions! {
    /// Content a program, setting or build receives: a literal, a field of a declared object, a setting, a secret or a join.
    Expression: Output, PrivateOutput, PublicExpression;
    /// Content everybody can read, such as a build argument.
    PublicExpression: Output;
    /// Structured data: an object, a list, a number, `null`, or a value that keeps its type. [`tree!`](crate::tree) writes one.
    Tree: Output, PrivateOutput, Expression;
}

impl Expression {
    pub fn join(parts: impl IntoIterator<Item = Self>) -> Self {
        let parts = Content::List(parts.into_iter().map(Self::into_content).collect());
        Self(Content::Tagged("join", Box::new(Content::Map([("parts".to_owned(), parts)].into()))))
    }
}

impl From<f64> for Tree {
    fn from(number: f64) -> Self { Self(Content::number(number)) }
}

impl From<Value> for Tree {
    fn from(data: Value) -> Self {
        match data {
            Value::Array(items) => Self::array(items.into_iter().map(Self::from)),
            Value::Object(fields) => Self::object(fields.into_iter().map(|(name, field)| (name, field.into()))),
            scalar @ (Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_)) => Self(Content::Json(scalar)),
        }
    }
}

impl Tree {
    pub const fn null() -> Self { Self(Content::Json(Value::Null)) }

    pub fn array(items: impl IntoIterator<Item = Self>) -> Self { Self(Content::Tagged("array", Box::new(Content::List(items.into_iter().map(Self::into_content).collect())))) }

    pub fn object(fields: impl IntoIterator<Item = (String, Self)>) -> Self {
        Self(Content::Tagged("object", Box::new(Content::Map(fields.into_iter().map(|(name, field)| (name, field.into_content())).collect()))))
    }
}

// --- [SETTINGS]

/// Setting that several places read. An app declares it under a key.
#[must_use]
#[derive(Debug, Clone)]
pub struct Setting {
    pub(crate) site: Site,
    pub(crate) identity: u64,
    pub(crate) content: Arc<Expression>,
    pub(crate) holder: Option<Arc<Declaration>>,
}

impl Setting {
    pub(crate) fn held_by(&self, holder: &Declaration) -> Self { Self { holder: Some(Arc::new(holder.clone())), ..self.clone() } }
}

// --- [SELECTION]

/// Part of an app that another place refers to: a request, a setting, or a process by its name.
pub trait Selection<Owner> {
    type Selected;

    fn select(self, owner: &Owner) -> Self::Selected;
}

// --- [GENERATED_TYPES]

macro_rules! handle {
    ($(#[$doc:meta])* $name:ident = $kind:expr;) => {
        $(#[$doc])*
        #[must_use]
        #[derive(Debug, Clone)]
        pub struct $name($crate::declaration::Declaration);

        impl $name {
            const KIND: $crate::declaration::Kind = $kind;

            pub(crate) fn into_content(self) -> $crate::declaration::Content { $crate::declaration::Content::Given(self.0) }
        }
    };
}

macro_rules! child {
    ($(#[$doc:meta])* $name:ident;) => {
        $(#[$doc])*
        #[must_use]
        #[derive(Debug, Clone)]
        pub struct $name(String);

        impl $name {
            pub(crate) fn into_content(self) -> $crate::declaration::Content { $crate::declaration::Content::text(self.0) }
        }

        impl From<&Self> for $name {
            fn from(child: &Self) -> Self { child.clone() }
        }
    };
}

macro_rules! record {
    ($(#[$doc:meta])* $name:ident;) => {
        $(#[$doc])*
        #[must_use]
        #[derive(Debug, Clone)]
        pub struct $name($crate::declaration::Content);

        impl $name {
            pub const fn new() -> Self { Self($crate::declaration::Content::record()) }

            pub(crate) fn into_content(self) -> $crate::declaration::Content { self.0 }
        }

        impl Default for $name {
            fn default() -> Self { Self::new() }
        }

        impl From<$crate::serde_json::Value> for $name {
            fn from(data: $crate::serde_json::Value) -> Self { Self(data.into()) }
        }

        impl From<&Self> for $name {
            fn from(record: &Self) -> Self { record.clone() }
        }
    };
}

macro_rules! choice {
    ($(#[$doc:meta])* $name:ident { $($source:ty => |$value:ident| $build:expr;)* }) => {
        $(#[$doc])*
        #[must_use]
        #[derive(Debug, Clone)]
        pub struct $name($crate::declaration::Content);

        impl $name {
            pub(crate) fn into_content(self) -> $crate::declaration::Content { self.0 }
        }

        $(impl From<$source> for $name {
            fn from($value: $source) -> Self { Self($build) }
        })*
    };
}

macro_rules! words {
    ($(#[$doc:meta])* $name:ident { $($word:ident = $text:literal),+ $(,)? }) => {
        $(#[$doc])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        pub enum $name {
            $($word),+
        }

        impl $name {
            pub(crate) fn into_content(self) -> $crate::declaration::Content {
                $crate::declaration::Content::text(match self {
                    $(Self::$word => $text),+
                })
            }
        }
    };
}

pub(crate) use {child, choice, handle, record, words};

// --- [OPERATIONS] ----------------------------------------------------------------------

fn identity() -> u64 {
    static DECLARED: AtomicU64 = AtomicU64::new(0);
    DECLARED.fetch_add(1, Ordering::Relaxed)
}

/// Declare a setting that more than one place reads, or that another object takes from its app.
#[track_caller]
pub fn setting(value: impl Into<Expression>) -> Setting { Setting { site: Location::caller(), identity: identity(), content: Arc::new(value.into()), holder: None } }

/// Join text and values into one text, in order and with nothing between them.
#[macro_export]
macro_rules! join {
    ($($part:expr),+ $(,)?) => {
        $crate::Expression::join([$($crate::Expression::from($part)),+])
    };
}

/// Write structured data as JSON reads, with declared values in any place.
#[macro_export]
macro_rules! tree {
    (@array ($($done:tt)*)) => {
        $crate::Tree::array([$($done)*])
    };
    (@array ($($done:tt)*) null $(, $($rest:tt)*)?) => {
        $crate::tree!(@array ($($done)* $crate::tree!(null),) $($($rest)*)?)
    };
    (@array ($($done:tt)*) [$($inner:tt)*] $(, $($rest:tt)*)?) => {
        $crate::tree!(@array ($($done)* $crate::tree!([$($inner)*]),) $($($rest)*)?)
    };
    (@array ($($done:tt)*) { $($inner:tt)* } $(, $($rest:tt)*)?) => {
        $crate::tree!(@array ($($done)* $crate::tree!({ $($inner)* }),) $($($rest)*)?)
    };
    (@array ($($done:tt)*) $value:expr $(, $($rest:tt)*)?) => {
        $crate::tree!(@array ($($done)* $crate::Tree::from($value),) $($($rest)*)?)
    };
    (@object ($($done:tt)*)) => {
        $crate::Tree::object([$($done)*])
    };
    (@object ($($done:tt)*) $key:literal : null $(, $($rest:tt)*)?) => {
        $crate::tree!(@object ($($done)* (::std::string::String::from($key), $crate::tree!(null)),) $($($rest)*)?)
    };
    (@object ($($done:tt)*) $key:literal : [$($inner:tt)*] $(, $($rest:tt)*)?) => {
        $crate::tree!(@object ($($done)* (::std::string::String::from($key), $crate::tree!([$($inner)*])),) $($($rest)*)?)
    };
    (@object ($($done:tt)*) $key:literal : { $($inner:tt)* } $(, $($rest:tt)*)?) => {
        $crate::tree!(@object ($($done)* (::std::string::String::from($key), $crate::tree!({ $($inner)* })),) $($($rest)*)?)
    };
    (@object ($($done:tt)*) $key:literal : $value:expr $(, $($rest:tt)*)?) => {
        $crate::tree!(@object ($($done)* (::std::string::String::from($key), $crate::Tree::from($value)),) $($($rest)*)?)
    };
    (null) => {
        $crate::Tree::null()
    };
    ([$($items:tt)*]) => {
        $crate::tree!(@array () $($items)*)
    };
    ({ $($fields:tt)* }) => {
        $crate::tree!(@object () $($fields)*)
    };
    ($value:expr) => {
        $crate::Tree::from($value)
    };
}
