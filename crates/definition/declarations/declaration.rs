use core::marker::PhantomData;
use core::panic::Location;
use core::sync::atomic::{AtomicU64, Ordering};
use std::collections::BTreeMap;
use std::sync::Arc;

use serde_json::{Number, Value};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [TRAITS]

/// Who can read a value: everybody, the program that receives it, or the entry a secret takes its name from.
pub trait Secrecy {
    type With<Other: Secrecy>: Secrecy;
    type WithPrivate: Secrecy;
    type Setting: Secrecy;
}

/// Values of this secrecy can stand in a place for others.
#[diagnostic::on_unimplemented(
    message = "a place for `{Place}` values cannot hold one that is `{Self}`",
    label = "this value is `{Self}`",
    note = "`Public` values are text, whole numbers, booleans and outputs without a secret, such as `db.host()`",
    note = "`Private` values can have secrets in them that have a name, such as `secret(\"TOKEN\")`, `db.password()` or a setting that holds one"
)]
pub trait Admitted<Place> {}

/// Name of a queue, a bucket or a secret, or [`Unnamed`].
pub trait Naming {
    type Form;
    type Secrecy: Secrecy;

    fn into_name(self) -> Option<String>;
}

/// Value that a setting, a join or a function such as `base64` takes.
#[diagnostic::on_unimplemented(
    message = "`{Self}` is no value a program can receive",
    label = "expected text, a whole number, a boolean, an output, a setting or an expression",
    note = "data for `json` and `toml` can also have any number in it, `json!` and `tree!`"
)]
pub trait Operand {
    type Level: Secrecy;

    fn into_expression(self) -> Expression<Self::Level>;
}

/// One item, an array or another iterator of them, or a tuple of items that differ in type.
#[diagnostic::on_unimplemented(message = "`{Self}` is neither a `{Item}` nor several of them", label = "expected one `{Item}`, an iterator of them, or a tuple")]
pub trait Elements<Item, Form> {
    fn into_items(self) -> Vec<Item>;
}

/// Part of an object that another place refers to.
#[diagnostic::on_unimplemented(message = "`{Self}` is no part of `{Owner}`", label = "expected a request or a setting by reference, or the name of a process such as `\"web\"`")]
pub trait Selection<Owner> {
    type Selected;

    fn select(&self, owner: &Owner) -> Self::Selected;
}

// --- [REPRESENTATION]

#[derive(Debug, Clone)]
pub(crate) struct Declaration {
    pub(crate) builder: &'static str,
    pub(crate) tag: Option<&'static str>,
    pub(crate) segment: Option<&'static str>,
    pub(crate) site: &'static Location<'static>,
    pub(crate) identity: u64,
    pub(crate) content: Arc<Content>,
    pub(crate) owner: Option<Arc<Self>>,
}

impl Declaration {
    #[track_caller]
    fn new(builder: &'static str, tag: Option<&'static str>, segment: Option<&'static str>, content: Content) -> Self {
        static DECLARED: AtomicU64 = AtomicU64::new(0);
        Self { builder, tag, segment, site: Location::caller(), identity: DECLARED.fetch_add(1, Ordering::Relaxed), content: Arc::new(content), owner: None }
    }

    pub(crate) fn address(&self) -> Option<String> {
        let text = |field: &str| if let Some(Content::Json(Value::String(text))) = self.content.field(field) { Some(text) } else { None };
        text("id").cloned().or_else(|| Some(format!("{}:{}", self.segment?, text("name")?)))
    }

    pub(crate) fn reference(&self) -> Option<String> { self.address().filter(|_| self.tag.is_none() || self.segment.is_some()) }
    pub(crate) fn name(&self) -> String { self.reference().unwrap_or_else(|| format!("{}(...)", self.builder)) }
}

#[derive(Debug, Clone)]
pub(crate) enum Content {
    Json(Value),
    List(Vec<Self>),
    Map(BTreeMap<String, Self>),
    Join(Vec<Self>),
    Address(String, Option<&'static Location<'static>>),
    Declared(Declaration),
    Handle(Declaration),
    Output(Box<Self>, &'static str),
    Setting(Declaration),
    Invalid(String),
}

impl Content {
    pub(crate) fn rows(&self) -> impl Iterator<Item = (&str, &Self)> {
        let rows = if let Self::Map(rows) = self { Some(rows) } else { None };
        rows.into_iter().flatten().map(|(key, row)| (key.as_str(), row))
    }

    pub(crate) const fn declaration(&self) -> Option<&Declaration> { if let Self::Declared(declaration) = self { Some(declaration) } else { None } }

    fn field(&self, key: &str) -> Option<&Self> { if let Self::Map(fields) = self { fields.get(key) } else { None } }

    pub(crate) fn tagged(self, tag: &str) -> Self { Self::Map(BTreeMap::from([(tag.to_owned(), self)])) }

    fn declared(self) -> Self {
        match self {
            Self::Handle(declaration) | Self::Setting(declaration) if declaration.owner.is_none() => Self::Declared(declaration),
            Self::List(items) => Self::List(items.into_iter().map(Self::declared).collect()),
            Self::Map(rows) => Self::Map(rows.into_iter().map(|(name, row)| (name, row.declared())).collect()),
            other => other,
        }
    }

    fn without(self, dropped: &[&str]) -> Self {
        match self {
            Self::Handle(declaration) => Self::Map(declaration.content.rows().filter(|(key, _)| !dropped.contains(key)).map(|(key, field)| (key.to_owned(), field.clone())).collect()),
            other => other,
        }
    }

    fn update(self, key: &str, value: impl FnOnce(Option<Self>) -> Self) -> Self {
        match self {
            Self::Map(mut fields) => {
                let value = value(fields.remove(key));
                fields.insert(key.to_owned(), value);
                Self::Map(fields)
            }
            Self::Declared(declaration) => Self::Declared(Declaration { content: Arc::new(Arc::unwrap_or_clone(declaration.content).update(key, value)), ..declaration }),
            _ => Self::Invalid(format!("`{key}` beside a value that has no fields")),
        }
    }

    fn into_items(self) -> Vec<Self> { if let Self::List(items) = self { items } else { vec![self] } }

    fn join(self, part: Self) -> Self {
        let parts = if let Self::Join(parts) = self { parts } else { vec![self] };
        Self::Join(parts.into_iter().chain([part]).collect())
    }
}

impl Default for Content {
    fn default() -> Self { Self::Map(BTreeMap::new()) }
}

impl From<Value> for Content {
    fn from(data: Value) -> Self { Self::Json(data) }
}

impl From<f64> for Content {
    fn from(number: f64) -> Self { Number::from_f64(number).map_or_else(|| Self::Invalid(number.to_string()), |number| Self::Json(number.into())) }
}

impl<Own: Clone> From<&Own> for Content
where Self: From<Own>
{
    fn from(own: &Own) -> Self { own.clone().into() }
}

#[derive(Debug, Clone, Default)]
pub(crate) struct Body<Mark = ()>(pub(crate) Content, PhantomData<Mark>);

impl<Mark> Body<Mark> {
    pub(crate) fn of(content: impl Into<Content>) -> Self { Self(content.into(), PhantomData) }

    #[track_caller]
    pub(crate) fn declared(builder: &'static str, tag: Option<&'static str>, segment: Option<&'static str>) -> Self {
        Self::of(Content::Declared(Declaration::new(builder, tag, segment, Content::default())))
    }

    #[track_caller]
    pub(crate) fn granted(address: impl Into<String>) -> Self { Self::of(Content::Address(address.into(), Some(Location::caller()))) }

    pub(crate) fn output<Level>(&self, field: &'static str) -> Expression<Level> { Expression(Body::of(Content::Output(Box::new(self.0.clone()), field))) }

    pub(crate) fn owned_by<Owner>(&self, owner: &Body<Owner>) -> Self {
        let owned = |declaration: &Declaration| Declaration { owner: owner.0.declaration().cloned().map(Arc::new), ..declaration.clone() };
        Self::of(match &self.0 {
            Content::Declared(declaration) => Content::Declared(owned(declaration)),
            Content::Setting(declaration) => Content::Setting(owned(declaration)),
            other => other.clone(),
        })
    }

    pub(crate) fn child(&self, kind: &str, name: &str) -> Body { Body::of(Content::Address(format!("{}/{kind}:{name}", self.address()), None)) }

    pub(crate) fn only_child(&self, field: &str, kind: &str, implied: &str) -> Body {
        let rows = self.0.declaration().and_then(|declaration| declaration.content.field(field));
        match rows.into_iter().flat_map(Content::rows).map(|(name, _)| name).collect::<Vec<_>>().as_slice() {
            [] => self.child(kind, implied),
            [name] => self.child(kind, name),
            names => Body::of(Content::Invalid(format!("{}, which has several {field}. Choose {}", self.address(), names.join(" or ")))),
        }
    }

    pub(crate) fn set(self, key: &str, value: impl Into<Content>) -> Self { self.update(key, |_| value.into()) }

    pub(crate) fn with<Place>(self, key: &str, value: impl Into<Place>) -> Self
    where Content: From<Place> {
        self.set(key, Into::<Place>::into(value))
    }

    pub(crate) fn with_items<Item, Form>(self, key: &str, items: impl Elements<Item, Form>) -> Self
    where Content: From<Item> {
        let items = items.into_items().into_iter().map(Content::from);
        self.update(key, |list| Content::List(list.into_iter().flat_map(Content::into_items).chain(items).collect()))
    }

    pub(crate) fn with_row<Place>(self, key: &str, name: impl Into<String>, value: impl Into<Place>) -> Self
    where Content: From<Place> {
        self.update(key, |rows| rows.unwrap_or_default().update(&Into::<String>::into(name), |_| Into::<Place>::into(value).into()))
    }

    pub(crate) fn with_row_items<Item, Form>(self, key: &str, name: impl Into<String>, items: impl Elements<Item, Form>) -> Self
    where Content: From<Item> {
        let items = items.into_items().into_iter().map(Content::from).collect::<Vec<_>>();
        let value = <[Content; 1]>::try_from(items).map_or_else(Content::List, |[only]| only);
        self.with_row::<Content>(key, name, value)
    }

    pub(crate) fn with_rows<Name, Row>(self, key: &str, rows: impl IntoIterator<Item = (Name, Row)>, with_row: impl Fn(Self, &str, Name, Row) -> Self) -> Self {
        rows.into_iter().fold(self.set(key, Content::default()), |body, (name, row)| with_row(body, key, name, row))
    }

    pub(crate) fn with_address(self, kind: &str, name: impl Into<String>) -> Self { self.set("id", format!("{kind}:{}", Into::<String>::into(name))) }

    pub(crate) fn with_name(self, key: &str, name: impl Naming) -> Self {
        match name.into_name() {
            Some(name) => self.set(key, name),
            None => self,
        }
    }

    pub(crate) fn with_copy<Place>(self, key: &str, value: impl Into<Place>, dropped: &[&str]) -> Self
    where Content: From<Place> {
        self.set(key, Content::from(Into::<Place>::into(value)).without(dropped))
    }

    pub(crate) fn declaring(self, key: &str) -> Self { self.update(key, |field| field.unwrap_or_default().declared()) }

    fn update(self, key: &str, value: impl FnOnce(Option<Content>) -> Content) -> Self { Self::of(self.0.update(key, value)) }
}

impl<Mark> From<Body<Mark>> for Content {
    fn from(body: Body<Mark>) -> Self {
        match body.0 {
            Self::Declared(declaration) => Self::Handle(declaration),
            other => other,
        }
    }
}

// --- [MACROS]

macro_rules! types {
    (@address $name:ident [$($mark:tt)*]) => {};
    (@address $name:ident [$($mark:tt)*] fixed) => {
        impl $($mark)* $name $($mark)* {
            /// Address in a definition, as commands, plans and records name it.
            pub fn address(&self) -> String { self.0.address() }
        }
    };
    (@address $name:ident [$($mark:tt)*] requested) => {
        impl $($mark)* $name $($mark)* {
            /// Address in a definition, or why no single one belongs to this handle. A request without a name has one within an app, as in `api.select(&db).address()`.
            pub fn address(&self) -> ::std::io::Result<String> { self.0.requested_address() }
        }
    };
    ($(
        $(#[$attribute:meta])*
        $name:ident $(: $empty:ident)? $(<$mark:ident = $default:ty>)? $(by $builder:ident)? $(at $address:ident)? $(from $($source:ty $(as $role:ty)? $(=> $tag:literal)?),+)?;
    )+) => {$(
        $(#[$attribute])*
        $(#[doc = concat!("What [`", stringify!($builder), "`] declares.")])?
        #[must_use]
        #[derive(Debug, Clone $(, $empty)?)]
        pub struct $name $(<$mark = $default>)? (pub(crate) $crate::declaration::Body $(<$mark>)?);

        $(impl $name {
            pub fn new() -> Self { <Self as $empty>::default() }
        })?

        $crate::declaration::types! { @address $name [$(<$mark>)?] $($address)? }

        impl $(<$mark>)? $name $(<$mark>)? {
            /// The JSON of this value, as a command of the engine takes it, or everything it refuses.
            pub fn document(&self) -> ::std::io::Result<$crate::serde_json::Value> { self.0.document() }
        }

        impl $(<$mark: Clone>)? From<&Self> for $name $(<$mark>)? {
            fn from(own: &Self) -> Self { own.clone() }
        }

        impl $(<$mark>)? From<$name $(<$mark>)?> for $crate::declaration::Content {
            fn from(own: $name $(<$mark>)?) -> Self { own.0.into() }
        }

        $($(
            impl From<$source> for $name {
                fn from(source: $source) -> Self { (&source).into() }
            }

            impl From<&$source> for $name {
                fn from(source: &$source) -> Self { Self($crate::declaration::Body::of($crate::declaration::Content::from($(<$role>::sole)?(source))$(.tagged($tag))?)) }
            }
        )+)?
    )+};
}

macro_rules! words {
    ($($(#[$doc:meta])* $name:ident { $($(#[$word_doc:meta])* $word:ident = $text:literal),+ $(,)? })+) => {$(
        $(#[$doc])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        pub enum $name {
            $($(#[$word_doc])* $word),+
        }

        impl From<$name> for $crate::declaration::Content {
            fn from(word: $name) -> Self {
                Self::from(match word {
                    $($name::$word => $text),+
                })
            }
        }
    )+};
}

macro_rules! parts {
    ($owner:ty: $part:ident by $kind:literal in $($name:ty),+) => {$(
        impl $crate::declaration::Selection<$owner> for $name {
            type Selected = $part;

            fn select(&self, owner: &$owner) -> $part { $part(owner.0.child($kind, self)) }
        }
    )+};
    ($owner:ident: $($part:ty),+) => {$(
        impl $crate::declaration::Selection<$owner> for $part {
            type Selected = Self;

            fn select(&self, owner: &$owner) -> Self { Self(self.0.owned_by(&owner.0)) }
        }
    )+};
}

// --- [MARKERS]

/// Takes its name from the key that holds it, as in `.settings("token", secret(Unnamed))` or `.resources("jobs", queue(Unnamed))`.
#[derive(Debug, Clone, Copy)]
pub struct Unnamed;

impl Naming for Unnamed {
    type Form = Self;
    type Secrecy = Self;

    fn into_name(self) -> Option<String> { None }
}

impl Secrecy for Unnamed {
    type With<Other: Secrecy> = Self;
    type WithPrivate = Self;
    type Setting = Private;
}

impl Admitted<Self> for Unnamed {}

/// Belongs to another environment, as what [`granted`](crate::granted) returns does. `Postgres<Granted>` has the outputs of a `Postgres`, and nothing here changes it.
#[derive(Debug, Clone, Copy)]
pub struct Granted;

/// Everybody can read the value, as they can a build argument.
#[derive(Debug, Clone, Copy)]
pub struct Public;

impl Secrecy for Public {
    type With<Other: Secrecy> = Other;
    type WithPrivate = Private;
    type Setting = Self;
}

impl<Place: Secrecy> Admitted<Place> for Public {}

/// The value can have a secret in it, such as a login. Programs, settings and files receive it.
#[derive(Debug, Clone, Copy)]
pub struct Private;

impl Secrecy for Private {
    type With<Other: Secrecy> = Other::WithPrivate;
    type WithPrivate = Self;
    type Setting = Self;
}

impl Admitted<Self> for Private {}

impl Admitted<Unnamed> for Private {}

// --- [EXPRESSIONS]

types! {
    /// Content a program, setting or build receives: a literal, a field of a declared object, a setting, a secret or a join.
    Expression<Level = Private>;
}

impl<Level> Expression<Level> {
    /// Join values into one text, in order and with nothing between them.
    pub fn join(parts: impl IntoIterator<Item = Self>) -> Self { Self(Body::of(Content::Join(parts.into_iter().map(Content::from).collect()))) }
}

impl<Level: Secrecy> Expression<Level> {
    /// Join this value and the next one into one text.
    pub fn append<Part: Operand>(self, part: Part) -> Expression<Level::With<Part::Level>> { Expression(Body::of(Content::from(self).join(part.into_expression().into()))) }
}

impl<Level: Secrecy> Operand for Expression<Level> {
    type Level = Level;

    fn into_expression(self) -> Self { self }
}

types! {
    /// Value that several places read. An app declares it under a key.
    Setting<Level = Private>;
}

impl<Level: Secrecy> Operand for Setting<Level> {
    type Level = Level;

    fn into_expression(self) -> Expression<Level> { Expression(self.0) }
}

types! {
    /// Place for a value that a program, a setting or a build receives. `Input<Public>` takes what everybody can read.
    Input<Level = Private>;
}

impl<Own: Operand<Level: Admitted<Place>>, Place> From<Own> for Input<Place> {
    fn from(own: Own) -> Self { Self(Body::of(own.into_expression())) }
}

types! {
    /// Structured data: an object, a list, a number, `null`, or a value that keeps its type. [`tree!`](crate::tree) writes one.
    Tree<Level = Private>;
}

impl<Level> Tree<Level> {
    pub fn array(items: impl IntoIterator<Item = Self>) -> Self { Self(Body::of(Content::List(items.into_iter().map(Content::from).collect()).tagged("array"))) }
    pub fn object(fields: impl IntoIterator<Item = (String, Self)>) -> Self { Self(Body::of(Content::Map(fields.into_iter().map(|(name, field)| (name, field.into())).collect()).tagged("object"))) }
}

impl<Level: Secrecy> Tree<Level> {
    /// Put an item at the end of an array.
    pub fn item<Item: Secrecy>(self, item: impl Into<Tree<Item>>) -> Tree<Level::With<Item>> { Tree(Body::of(self.0.0).with_items::<Tree<Item>, Tree<Item>>("array", item)) }

    /// Put a field into an object.
    pub fn field<Field: Secrecy>(self, name: &str, field: impl Into<Tree<Field>>) -> Tree<Level::With<Field>> { Tree(Body::of(self.0.0).with_row::<Tree<Field>>("object", name, field)) }
}

impl<Own: Operand<Level = Level>, Level: Secrecy> From<Own> for Tree<Level> {
    fn from(own: Own) -> Self { Self(own.into_expression().0) }
}

impl From<f64> for Tree<Public> {
    fn from(number: f64) -> Self { Self(Body::of(number)) }
}

impl From<Value> for Tree<Public> {
    fn from(data: Value) -> Self {
        match data {
            Value::Array(items) => Self::array(items.into_iter().map(Self::from)),
            Value::Object(fields) => Self::object(fields.into_iter().map(|(name, field)| (name, field.into()))),
            scalar @ (Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_)) => Self(Body::of(scalar)),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

/// Declare a value that more than one place reads, or that another object takes from its app.
#[track_caller]
pub fn setting<Value: Operand>(value: Value) -> Setting<<Value::Level as Secrecy>::Setting> {
    Setting(Body::of(Content::Setting(Declaration::new("setting", None, Some("setting"), value.into_expression().into()))))
}

/// Join text and values into one text, in order and with nothing between them. Everybody can read it when they can read each part.
#[macro_export]
macro_rules! join {
    ($($part:expr),+ $(,)?) => {
        $crate::Expression::<$crate::Public>::join([])$(.append($part))+
    };
}

/// Write structured data as JSON reads, with declared values in any place.
#[macro_export]
macro_rules! tree {
    (@array ($array:expr)) => {
        $array
    };
    (@array ($array:expr) $value:tt $(, $($rest:tt)*)?) => {
        $crate::tree!(@array ($array.item($crate::tree!($value))) $($($rest)*)?)
    };
    (@array ($array:expr) $value:expr $(, $($rest:tt)*)?) => {
        $crate::tree!(@array ($array.item($value)) $($($rest)*)?)
    };
    (@object ($object:expr)) => {
        $object
    };
    (@object ($object:expr) $key:literal : $value:tt $(, $($rest:tt)*)?) => {
        $crate::tree!(@object ($object.field($key, $crate::tree!($value))) $($($rest)*)?)
    };
    (@object ($object:expr) $key:literal : $value:expr $(, $($rest:tt)*)?) => {
        $crate::tree!(@object ($object.field($key, $value)) $($($rest)*)?)
    };
    (null) => {
        $crate::serde_json::Value::Null
    };
    ([$($items:tt)*]) => {
        $crate::tree!(@array ($crate::Tree::<$crate::Public>::array([])) $($items)*)
    };
    ({ $($fields:tt)* }) => {
        $crate::tree!(@object ($crate::Tree::<$crate::Public>::object([])) $($fields)*)
    };
    ($value:expr) => {
        $crate::Tree::from($value)
    };
}

impl<Text: Into<String>> Naming for Text {
    type Form = ();
    type Secrecy = Private;

    fn into_name(self) -> Option<String> { Some(self.into()) }
}

impl<Own: Operand + Clone> Operand for &Own {
    type Level = Own::Level;

    fn into_expression(self) -> Expression<Own::Level> { self.clone().into_expression() }
}

macro_rules! literals {
    ($($source:ty),+) => {$(
        impl From<$source> for Content {
            fn from(literal: $source) -> Self { Self::Json(literal.into()) }
        }

        impl Operand for $source {
            type Level = Public;

            fn into_expression(self) -> Expression<Public> { Expression(Body::of(self)) }
        }
    )+};
}

literals!(&str, String, bool, i32, i64, u16, u32);

impl<Item, Own: Into<Item>> Elements<Item, Item> for Own {
    fn into_items(self) -> Vec<Item> { vec![self.into()] }
}

impl<Item, Items: IntoIterator<Item: Into<Item>>> Elements<Item, Vec<Item>> for Items {
    fn into_items(self) -> Vec<Item> { self.into_iter().map(Into::into).collect() }
}

macro_rules! tuples {
    ($first:ident $($rest:ident)*) => {
        impl<Item, $first: Into<Item>, $($rest: Into<Item>),*> Elements<Item, (Item, Item)> for ($first, $($rest),*) {
            #[expect(non_snake_case, reason = "Each member is bound under the name of its type")]
            fn into_items(self) -> Vec<Item> {
                let ($first, $($rest),*) = self;
                vec![$first.into(), $($rest.into()),*]
            }
        }

        tuples!($($rest)*);
    };
    () => {};
}

tuples!(First Second Third Fourth Fifth Sixth Seventh Eighth);

// --- [EXPORTS] -------------------------------------------------------------------------

pub(crate) use {parts, types, words};
