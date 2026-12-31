use core::marker::PhantomData;
use core::panic::Location;
use core::sync::atomic::{AtomicU64, Ordering};
use std::collections::BTreeMap;
use std::io;
use std::sync::Arc;

use serde_json::{Number, Value};

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) type Site = &'static Location<'static>;

// --- [DECLARATIONS]

#[derive(Debug)]
pub(crate) struct Kind {
    pub(crate) builder: &'static str,
    pub(crate) tag: Option<&'static str>,
    pub(crate) segment: Option<&'static str>,
    pub(crate) shared: Option<(&'static str, &'static str)>,
}

impl Kind {
    pub(crate) const fn new(builder: &'static str) -> Self { Self { builder, tag: None, segment: None, shared: None } }
}

#[derive(Debug, Clone)]
pub(crate) struct Declaration<Marker = ()> {
    pub(crate) kind: &'static Kind,
    pub(crate) site: Site,
    pub(crate) identity: u64,
    pub(crate) content: Arc<Content>,
    pub(crate) owner: Option<Arc<Declaration>>,
    marker: PhantomData<Marker>,
}

impl<Marker> Declaration<Marker> {
    #[track_caller]
    pub(crate) fn new(kind: &'static Kind, content: Content) -> Self {
        static DECLARED: AtomicU64 = AtomicU64::new(0);
        Self { kind, site: Location::caller(), identity: DECLARED.fetch_add(1, Ordering::Relaxed), content: Arc::new(content), owner: None, marker: PhantomData }
    }

    pub(crate) fn erased(&self) -> Declaration {
        let Self { kind, site, identity, content, owner, marker: PhantomData } = self;
        Declaration { kind, site, identity: *identity, content: Arc::clone(content), owner: owner.clone(), marker: PhantomData }
    }
}

impl Declaration {
    pub(crate) fn fields(&self) -> impl Iterator<Item = (&str, &Content)> { self.content.rows() }

    fn stated_address(&self) -> Option<&str> { self.fields().find_map(|(_, content)| if let Content::Address(address) | Content::Recorded(address) = content { Some(address.as_str()) } else { None }) }

    pub(crate) fn address(&self) -> Option<&str> { self.stated_address().filter(|_| self.kind.tag.is_none()) }

    pub(crate) fn own_address(&self) -> String { self.stated_address().map_or_else(|| self.name(), str::to_owned) }

    pub(crate) fn is_recorded(&self) -> bool { self.fields().any(|(_, content)| matches!(content, Content::Recorded(_))) }

    pub(crate) fn reference(&self) -> Option<String> {
        let name = |field: &str| self.fields().filter(|(key, _)| *key == field).find_map(|(_, content)| if let Content::Json(Value::String(text)) = content { Some(text) } else { None });
        let shared = || self.kind.shared.and_then(|(field, kind)| Some(format!("{kind}:{}", name(field)?)));
        self.address().map(str::to_owned).or_else(shared)
    }

    pub(crate) fn name(&self) -> String { self.reference().unwrap_or_else(|| format!("{}(...)", self.kind.builder)) }

    pub(crate) fn has_rows(&self) -> bool { self.fields().any(|(_, field)| field.rows().any(|(_, row)| row.identity().is_some())) }

    pub(crate) fn keys(&self, identity: u64) -> Vec<&str> { self.fields().flat_map(|(_, field)| field.rows()).filter(|(_, row)| row.identity() == Some(identity)).map(|(key, _)| key).collect() }

    pub(crate) fn declarations(&self) -> impl Iterator<Item = &Self> {
        let lists = self.fields().filter_map(|(_, field)| if let Content::List(items) = field { Some(items) } else { None });
        lists.flatten().filter_map(|item| if let Content::Declared(declaration) = item { Some(declaration) } else { None })
    }

    pub(crate) fn child(&self, field: &str, kind: &str, implied: &str) -> Result<String, String> {
        let names = self.fields().filter(|(key, _)| *key == field).flat_map(|(_, content)| content.rows()).map(|(key, _)| key).collect::<Vec<_>>();
        match names.as_slice() {
            [] => Ok(format!("{}/{kind}:{implied}", self.name())),
            [name] => Ok(format!("{}/{kind}:{name}", self.name())),
            [..] => Err(format!("{}, which has several {field}. Choose {}", self.name(), names.join(" or "))),
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) enum Producer {
    Declared(Declaration),
    Address(Result<String, String>),
}

impl<Marker> From<&Declaration<Marker>> for Producer {
    fn from(declaration: &Declaration<Marker>) -> Self { Self::Declared(declaration.erased()) }
}

impl From<&String> for Producer {
    fn from(address: &String) -> Self { Self::Address(Ok(address.clone())) }
}

impl From<&Result<String, String>> for Producer {
    fn from(address: &Result<String, String>) -> Self { Self::Address(address.clone()) }
}

// --- [CONTENTS]

#[derive(Debug, Clone)]
pub(crate) enum Content {
    Json(Value),
    List(Vec<Self>),
    Map(BTreeMap<String, Self>),
    Tagged(&'static str, Box<Self>),
    Join(Vec<Self>),
    Address(String),
    Recorded(String),
    Reference(Result<String, String>),
    Declared(Declaration),
    Handle(Declaration),
    Output(Producer, &'static str),
    Setting(Declaration),
    Invalid(String),
}

impl Content {
    pub(crate) fn record<const COUNT: usize>(fields: [(&str, Option<Self>); COUNT]) -> Self { Self::Map(fields.into_iter().filter_map(|(key, value)| Some((key.to_owned(), value?))).collect()) }

    pub(crate) fn declared<Own>(own: Own) -> Self
    where Self: From<Own> {
        match own.into() {
            Self::Handle(declaration) | Self::Setting(declaration) if declaration.owner.is_none() => Self::Declared(declaration),
            other => other,
        }
    }

    pub(crate) fn address(name: impl Into<String>, kind: &str) -> Self { Self::Address(format!("{kind}:{}", name.into())) }

    pub(crate) fn recorded(address: impl Into<String>) -> Self { Self::Recorded(address.into()) }

    pub(crate) fn name<Naming>(name: Name<Naming>) -> Option<Self> { name.0.map(Self::from) }

    pub(crate) fn operand(value: impl Operand) -> Self { value.into_expression().0 }

    pub(crate) fn data(value: impl Data) -> Self { value.into_tree().0 }

    pub(crate) fn without<Source, const COUNT: usize>(source: Source, dropped: [&str; COUNT]) -> Self
    where Self: From<Source> {
        match source.into() {
            Self::Handle(declaration) => Self::Map(declaration.fields().filter(|(key, _)| !dropped.contains(key)).map(|(key, field)| (key.to_owned(), field.clone())).collect()),
            other => other,
        }
    }

    pub(crate) fn tagged(self, tag: &'static str) -> Self { Self::Tagged(tag, Box::new(self)) }

    pub(crate) fn rows(&self) -> impl Iterator<Item = (&str, &Self)> {
        let rows = if let Self::Map(rows) = self { Some(rows) } else { None };
        rows.into_iter().flatten().map(|(key, row)| (key.as_str(), row))
    }

    const fn identity(&self) -> Option<u64> { if let Self::Declared(declaration) = self { Some(declaration.identity) } else { None } }

    pub(crate) fn one_or_several<Item, Form: ?Sized, Given: Elements<Item, Form>>(given: Given) -> Self
    where Self: From<Item> {
        let mut items = given.into_items().into_iter().map(Self::from).collect::<Vec<_>>();
        items.pop_if(|_| Given::IS_ONE).unwrap_or(Self::List(items))
    }

    fn append(self, items: impl IntoIterator<Item = Self>) -> Self {
        match self {
            Self::List(list) => Self::List(list.into_iter().chain(items).collect()),
            _ => Self::Invalid("items beside a value that is no list".to_owned()),
        }
    }

    fn join(self, part: Self) -> Self {
        match self {
            Self::Join(parts) => Self::Join(parts.into_iter().chain([part]).collect()),
            first => Self::Join(vec![first, part]),
        }
    }

    fn map_tagged(self, map: impl FnOnce(Self) -> Self) -> Self {
        match self {
            Self::Tagged(tag, content) => map(*content).tagged(tag),
            other => map(other),
        }
    }
}

impl From<Value> for Content {
    fn from(data: Value) -> Self {
        match data {
            Value::Array(items) => items.into(),
            Value::Object(fields) => Self::Map(fields.into_iter().map(|(name, field)| (name, field.into())).collect()),
            scalar @ (Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_)) => Self::Json(scalar),
        }
    }
}

impl<Marker> From<Declaration<Marker>> for Content {
    fn from(declaration: Declaration<Marker>) -> Self { Self::Handle(declaration.erased()) }
}

impl From<f64> for Content {
    fn from(number: f64) -> Self { Number::from_f64(number).map_or_else(|| Self::Invalid(number.to_string()), |number| Self::Json(number.into())) }
}

impl<Item> From<Vec<Item>> for Content
where Self: From<Item>
{
    fn from(items: Vec<Item>) -> Self { Self::List(items.into_iter().map(Self::from).collect()) }
}

impl<Row> From<BTreeMap<String, Row>> for Content
where Self: From<Row>
{
    fn from(rows: BTreeMap<String, Row>) -> Self { Self::Map(rows.into_iter().map(|(name, row)| (name, row.into())).collect()) }
}

impl<Own: Clone> From<&Own> for Content
where Self: From<Own>
{
    fn from(own: &Own) -> Self { own.clone().into() }
}

pub(crate) trait Fields: Sized {
    fn update(self, key: &str, value: impl FnOnce(Option<Content>) -> Content) -> Self;

    fn with(self, key: &str, value: Content) -> Self { self.update(key, |_| value) }

    fn with_items<Item>(self, key: &str, items: Vec<Item>, convert: impl Fn(Item) -> Content) -> Self {
        self.update(key, |list| list.unwrap_or(const { Content::List(Vec::new()) }).append(items.into_iter().map(convert)))
    }

    fn with_row(self, key: &str, name: impl Into<String>, value: Content) -> Self { self.update(key, |rows| rows.unwrap_or(const { Content::Map(BTreeMap::new()) }).with(&name.into(), value)) }
}

impl Fields for Content {
    fn update(self, key: &str, value: impl FnOnce(Option<Self>) -> Self) -> Self {
        match self {
            Self::Map(mut fields) => {
                let value = value(fields.remove(key));
                fields.insert(key.to_owned(), value);
                Self::Map(fields)
            }
            _ => Self::Invalid(format!("`{key}` beside a value that has no fields")),
        }
    }
}

impl<Marker> Fields for Declaration<Marker> {
    fn update(self, key: &str, value: impl FnOnce(Option<Content>) -> Content) -> Self { Self { content: Arc::new(Arc::unwrap_or_clone(self.content).update(key, value)), ..self } }
}

// --- [SECRECY]

/// Everybody can read the value, as they can a build argument.
#[derive(Debug, Clone, Copy)]
pub struct Public;

/// The value can have a secret in it, such as a login. Programs, settings and files receive it.
#[derive(Debug, Clone, Copy)]
pub struct Private;

/// Takes its name from the key that holds it, as in `.settings("token", secret(Unnamed))` or `.resources("jobs", queue(Unnamed))`.
#[derive(Debug, Clone, Copy)]
pub struct Unnamed;

/// Has a name of its own, as `queue("letters")` has. Several apps can use it.
#[derive(Debug, Clone, Copy)]
pub struct Named;

/// Who can read a value: everybody, the program that receives it, or the entry a secret takes its name from.
pub trait Secrecy {
    type With<Other: Secrecy>: Secrecy;
    type WithPrivate: Secrecy;
    type Setting: Secrecy;
}

impl Secrecy for Public {
    type With<Other: Secrecy> = Other;
    type WithPrivate = Private;
    type Setting = Self;
}

impl Secrecy for Private {
    type With<Other: Secrecy> = Other::WithPrivate;
    type WithPrivate = Self;
    type Setting = Self;
}

impl Secrecy for Unnamed {
    type With<Other: Secrecy> = Self;
    type WithPrivate = Self;
    type Setting = Private;
}

/// Values of this secrecy can stand in a place for others.
#[diagnostic::on_unimplemented(
    message = "a place for `{Place}` values cannot hold one that is `{Self}`",
    label = "this value is `{Self}`",
    note = "`Public` values are text, whole numbers, booleans and outputs without a secret, such as `db.host()`",
    note = "`Private` values can have secrets in them that have a name, such as `secret(\"TOKEN\")`, `db.password()` or a setting that holds one"
)]
pub trait Admitted<Place> {}

impl Admitted<Private> for Public {}

impl Admitted<Unnamed> for Public {}

impl Admitted<Unnamed> for Private {}

/// Whether something has a name of its own.
pub trait Naming {
    type Secrecy: Secrecy;
}

impl Naming for Named {
    type Secrecy = Private;
}

impl Naming for Unnamed {
    type Secrecy = Self;
}

/// Name of a queue, a bucket or a secret, or [`Unnamed`].
#[derive(Debug, Clone)]
pub struct Name<Naming>(Option<String>, PhantomData<Naming>);

impl<Text: Into<String>> From<Text> for Name<Named> {
    fn from(name: Text) -> Self { Self(Some(name.into()), PhantomData) }
}

impl From<Unnamed> for Name<Unnamed> {
    fn from(_: Unnamed) -> Self { Self(None, PhantomData) }
}

// --- [EXPRESSIONS]

/// Content a program, setting or build receives: a literal, a field of a declared object, a setting, a secret or a join.
#[must_use]
#[derive(Debug, Clone)]
pub struct Expression<Level = Private>(Content, PhantomData<Level>);

/// Value that several places read. An app declares it under a key.
#[must_use]
#[derive(Debug, Clone)]
pub struct Setting<Level = Private>(Declaration<Level>);

/// Value that a setting, a join or a function such as `base64` takes.
#[diagnostic::on_unimplemented(message = "`{Self}` is no value a program can receive", label = "expected text, a whole number, a boolean, an output, a setting or an expression")]
pub trait Operand {
    type Level: Secrecy;

    fn into_expression(self) -> Expression<Self::Level>;
}

macro_rules! literals {
    ($($source:ty),+) => {$(
        impl From<$source> for Content {
            fn from(literal: $source) -> Self { Self::Json(literal.into()) }
        }

        impl<Level> From<$source> for Expression<Level> {
            fn from(literal: $source) -> Self { Self(literal.into(), PhantomData) }
        }

        impl Operand for $source {
            type Level = Public;

            fn into_expression(self) -> Expression<Public> { self.into() }
        }
    )+};
}

literals!(&str, String, bool, i32, i64, u16, u32);

impl<Level> From<&String> for Expression<Level> {
    fn from(text: &String) -> Self { text.as_str().into() }
}

macro_rules! places {
    ($($place:ident),+) => {$(
        impl<Level: Admitted<$place>> From<Expression<Level>> for Expression<$place> {
            fn from(expression: Expression<Level>) -> Self { Self(expression.0, PhantomData) }
        }

        impl<Level: Admitted<$place>> From<&Expression<Level>> for Expression<$place> {
            fn from(expression: &Expression<Level>) -> Self { Self(expression.0.clone(), PhantomData) }
        }

        impl<Level: Admitted<$place>> From<Setting<Level>> for Expression<$place> {
            fn from(setting: Setting<Level>) -> Self { (&setting).into() }
        }

        impl<Level: Admitted<$place>> From<&Setting<Level>> for Expression<$place> {
            fn from(setting: &Setting<Level>) -> Self { Self(Content::Setting(setting.0.erased()), PhantomData) }
        }
    )+};
}

places!(Public, Private, Unnamed);

impl<Level: Clone> From<&Self> for Expression<Level> {
    fn from(expression: &Self) -> Self { expression.clone() }
}

impl<Level> From<Setting<Level>> for Expression<Level> {
    fn from(setting: Setting<Level>) -> Self { (&setting).into() }
}

impl<Level> From<&Setting<Level>> for Expression<Level> {
    fn from(setting: &Setting<Level>) -> Self { Self(Content::Setting(setting.0.erased()), PhantomData) }
}

impl<Level> From<Expression<Level>> for Content {
    fn from(expression: Expression<Level>) -> Self { expression.0 }
}

impl<Level: Secrecy> Operand for Expression<Level> {
    type Level = Level;

    fn into_expression(self) -> Self { self }
}

impl<Level: Secrecy> Operand for Setting<Level> {
    type Level = Level;

    fn into_expression(self) -> Expression<Level> { self.into() }
}

impl<Own: Operand + Clone> Operand for &Own {
    type Level = Own::Level;

    fn into_expression(self) -> Expression<Own::Level> { self.clone().into_expression() }
}

impl<Level> Expression<Level> {
    #[track_caller]
    pub(crate) fn declared(kind: &'static Kind, content: Content) -> Self { Self(Content::Handle(Declaration::new(kind, content)), PhantomData) }

    pub(crate) fn output(producer: impl Into<Producer>, field: &'static str) -> Self { Self(Content::Output(producer.into(), field), PhantomData) }

    /// The JSON of this value, or everything it refuses.
    pub fn document(&self) -> io::Result<Value> { self.0.document() }

    /// Join values into one text, in order and with nothing between them.
    pub fn join(parts: impl IntoIterator<Item = Self>) -> Self { Self(Content::Join(parts.into_iter().map(Content::from).collect()), PhantomData) }
}

impl<Level: Secrecy> Expression<Level> {
    /// Join this value and the next one into one text.
    pub fn append<Part: Operand>(self, part: Part) -> Expression<Level::With<Part::Level>> { Expression(self.0.join(part.into_expression().0), PhantomData) }
}

// --- [DATA]

/// Structured data: an object, a list, a number, `null`, or a value that keeps its type. [`tree!`](crate::tree) writes one.
#[must_use]
#[derive(Debug, Clone)]
pub struct Tree<Level = Private>(Content, PhantomData<Level>);

/// Value that structured data can hold in any place.
#[diagnostic::on_unimplemented(message = "`{Self}` is no value of structured data", label = "expected a value a program can receive, a number, `json!` or `tree!`")]
pub trait Data {
    type Level: Secrecy;

    fn into_tree(self) -> Tree<Self::Level>;
}

impl<Own: Operand> Data for Own {
    type Level = Own::Level;

    fn into_tree(self) -> Tree<Own::Level> { Tree(self.into_expression().0, PhantomData) }
}

impl Data for f64 {
    type Level = Public;

    fn into_tree(self) -> Tree<Public> { Tree(self.into(), PhantomData) }
}

impl Data for Value {
    type Level = Public;

    fn into_tree(self) -> Tree<Public> {
        match self {
            Self::Array(items) => Tree::array(items.into_iter().map(Data::into_tree)),
            Self::Object(fields) => Tree::object(fields.into_iter().map(|(name, field)| (name, field.into_tree()))),
            scalar @ (Self::Null | Self::Bool(_) | Self::Number(_) | Self::String(_)) => Tree(Content::Json(scalar), PhantomData),
        }
    }
}

impl<Level: Secrecy> Data for Tree<Level> {
    type Level = Level;

    fn into_tree(self) -> Self { self }
}

impl<Level> From<Tree<Level>> for Content {
    fn from(tree: Tree<Level>) -> Self { tree.0 }
}

impl<Level> Tree<Level> {
    /// The JSON of this data as a definition holds it, or everything it refuses.
    pub fn document(&self) -> io::Result<Value> { self.0.document() }

    pub fn array(items: impl IntoIterator<Item = Self>) -> Self { Self(Content::from(items.into_iter().collect::<Vec<_>>()).tagged("array"), PhantomData) }

    pub fn object(fields: impl IntoIterator<Item = (String, Self)>) -> Self { Self(Content::from(fields.into_iter().collect::<BTreeMap<_, _>>()).tagged("object"), PhantomData) }
}

impl<Level: Secrecy> Tree<Level> {
    /// Put an item at the end of an array.
    pub fn item<Item: Data>(self, item: Item) -> Tree<Level::With<Item::Level>> { Tree(self.0.map_tagged(|items| items.append([item.into_tree().0])), PhantomData) }

    /// Put a field into an object.
    pub fn field<Field: Data>(self, name: &str, field: Field) -> Tree<Level::With<Field::Level>> { Tree(self.0.map_tagged(|fields| fields.with(name, field.into_tree().0)), PhantomData) }
}

// --- [LISTS]

/// One item, an array or another iterator of them, or a tuple of items that differ in type.
#[diagnostic::on_unimplemented(message = "`{Self}` is neither a `{Item}` nor several of them", label = "expected one `{Item}`, an iterator of them, or a tuple")]
pub trait Elements<Item, Form: ?Sized> {
    /// Whether this is one item. A place for one or several writes it without a list.
    const IS_ONE: bool = false;

    fn into_items(self) -> Vec<Item>;
}

impl<Item, Own: Into<Item>> Elements<Item, Item> for Own {
    const IS_ONE: bool = true;

    fn into_items(self) -> Vec<Item> { vec![self.into()] }
}

impl<Item, Items: IntoIterator<Item: Into<Item>>> Elements<Item, [Item]> for Items {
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

// --- [SELECTION]

/// Part of an object that another place refers to.
#[diagnostic::on_unimplemented(message = "`{Self}` is no part of `{Owner}`", label = "expected a request or a setting by reference, or the name of a process such as `\"web\"`")]
pub trait Selection<Owner> {
    type Selected;

    fn select(self, owner: &Owner) -> Self::Selected;
}

pub(crate) trait Owned {
    fn owned_by(self, owner: &Declaration) -> Self;
}

impl<Marker> Owned for Declaration<Marker> {
    fn owned_by(self, owner: &Declaration) -> Self { Self { owner: Some(Arc::new(owner.clone())), ..self } }
}

impl<Level> Owned for Setting<Level> {
    fn owned_by(self, owner: &Declaration) -> Self { Self(self.0.owned_by(owner)) }
}

// --- [GENERATED_TYPES]

macro_rules! words {
    ($(#[$doc:meta])* $name:ident { $($(#[$word_doc:meta])* $word:ident = $text:literal),+ $(,)? }) => {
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
    };
}

macro_rules! typed {
    ($(#[$doc:meta])* $name:ident $(<$naming:ident>)? ($held:ty) |$own:ident| $document:expr) => {
        $(#[$doc])*
        #[must_use]
        #[derive(Debug, Clone)]
        pub struct $name $(<$naming = $crate::declaration::Named>)? ($held);

        impl $(<$naming>)? $name $(<$naming>)? {
            /// The JSON of this value, as a command of the engine takes it, or everything it refuses.
            pub fn document(&self) -> ::std::io::Result<$crate::serde_json::Value> {
                let $own = &self.0;
                $document
            }
        }

        impl $(<$naming: Clone>)? From<&Self> for $name $(<$naming>)? {
            fn from(own: &Self) -> Self { own.clone() }
        }

        impl $(<$naming>)? From<$name $(<$naming>)?> for $crate::declaration::Content {
            fn from(own: $name $(<$naming>)?) -> Self { own.0.into() }
        }
    };
}

macro_rules! record {
    ($(#[$doc:meta])* $name:ident { $($fields:tt)* }) => {
        $crate::declaration::record! {
            $(#[$doc])*
            $name() { $($fields)* }
        }

        impl Default for $name {
            fn default() -> Self { Self::new() }
        }
    };
    ($(#[$doc:meta])* $name:ident $parameters:tt { $($fields:tt)* }) => {
        $crate::declaration::typed! { $(#[$doc])* $name($crate::declaration::Content) |content| content.document() }

        impl $name {
            $crate::declaration::constructor! { $(#[$doc])* new $parameters -> Self = |content| Self(content) }

            $crate::declaration::setters! { from $($fields)* }
        }

        impl From<$crate::serde_json::Value> for $name {
            fn from(data: $crate::serde_json::Value) -> Self { Self(data.into()) }
        }
    };
}

macro_rules! choice {
    (
        $(#[$doc:meta])*
        $name:ident {
            $(
                $($(#[$case_doc:meta])* fn $case:ident $(= $word:literal)? $(($($parameters:tt)*) $(-> $own:ident { $($fields:tt)* })?)?)?
                $($tag:literal: { $($tagged:path $(as $tagged_role:path)?),+ })?
                $(from $($source:ident $(::$member:ident)* $(<$naming:ident>)? $(as $role:path)?),+)?;
            )*
        }
    ) => {
        $crate::declaration::typed! { $(#[$doc])* $name($crate::declaration::Content) |content| content.document() }

        impl $name {
            $($($crate::declaration::case! { $(#[$case_doc])* $case $(= $word)? $(($($parameters)*) $(-> $own)?)? })?)*
        }

        $($($($(
            $crate::declaration::typed! { $own($crate::declaration::Content) |content| content.document() }

            impl $own {
                $crate::declaration::setters! { from $($fields)* }
            }

            $crate::declaration::source! { $name: $own }
        )?)?)?)*
        $($($($crate::declaration::source! { $name: $source $(::$member)* $(<$naming>)? $(as $role)? })+)?)*
        $($($($crate::declaration::source! { $name in $tag: $tagged $(as $tagged_role)? })+)?)*
    };
}

macro_rules! handle {
    (
        $(#[$doc:meta])*
        pub fn $builder:ident $(<$naming:ident>)? ($($parameters:tt)*) -> $handle:ident $(<$named:ident>)? $(at $address:ident)? {
            $(kind { $($property:ident: $value:expr),* $(,)? })?
            $(constants { $($constant:ident: $text:literal),* $(,)? })?
            $(options { $($options:tt)* })?
            $(declares { $($declared:tt)* })?
            $(outputs { $($outputs:tt)* })?
            $(selects { $($parts:tt)* })?
        }
    ) => {
        $crate::declaration::typed! {
            $(#[$doc])*
            $handle $(<$naming>)? ($crate::declaration::Declaration $(<$naming>)?) |declaration| $crate::declaration::Content::Declared(declaration.erased()).document()
        }

        impl $(<$naming>)? $handle $(<$naming>)? {
            $($crate::declaration::address! { $address })?
            $($crate::declaration::setters! { from $($options)* })?
            $($crate::declaration::setters! { declared $($declared)* })?
            $($crate::declaration::outputs! { $($outputs)* })?
        }

        impl $(<$naming>)? $crate::declaration::Owned for $handle $(<$naming>)? {
            fn owned_by(self, owner: &$crate::declaration::Declaration) -> Self { Self(self.0.owned_by(owner)) }
        }

        $crate::declaration::constructor! {
            $(#[$doc])*
            $builder $(<$naming>)? ($($parameters)*) $(+ [$($constant = $text),*])? -> $handle $(<$naming>)? = |content| $handle($crate::declaration::Declaration::new(
                const { &$crate::declaration::Kind { $($($property: Some($value),)*)? ..$crate::declaration::Kind::new(stringify!($builder)) } },
                content,
            ))
        }

        $($crate::declaration::selects! { $handle: $($parts)* })?
    };
}

macro_rules! expression {
    ($(#[$doc:meta])* pub fn $function:ident $(<$naming:ident: $bound:path>)? ($($parameters:tt)*) -> $result:ty { tag: $tag:literal }) => {
        $crate::declaration::constructor! {
            $(#[$doc])*
            $function $(<$naming: $bound>)? ($($parameters)*) -> $result = |content| <$result>::declared(
                const { &$crate::declaration::Kind { tag: Some($tag), ..$crate::declaration::Kind::new(stringify!($function)) } },
                content,
            )
        }
    };
}

macro_rules! child {
    (
        $(#[$doc:meta])*
        $name:ident of $owner:ident { field: $field:literal, kind: $kind:literal, implied: $implied:literal }
        $(outputs { $($outputs:tt)* })?
    ) => {
        $(#[$doc])*
        #[must_use]
        #[derive(Debug, Clone)]
        pub struct $name<Address = Result<String, String>>(Address);

        impl $name {
            /// Address in a definition, or why this handle stands for no single one.
            pub fn address(&self) -> ::std::io::Result<String> { self.0.clone().map_err($crate::evaluation::unresolved) }

            $($crate::declaration::outputs! { $($outputs)* })?
        }

        impl $name<String> {
            /// Address in a definition, as commands, plans and records name it.
            pub fn address(&self) -> String { self.0.clone() }

            $($crate::declaration::outputs! { $($outputs)* })?
        }

        impl<Address: Clone> From<&Self> for $name<Address> {
            fn from(child: &Self) -> Self { child.clone() }
        }

        impl From<$name<String>> for $name {
            fn from(child: $name<String>) -> Self { Self(Ok(child.0)) }
        }

        impl From<&$name<String>> for $name {
            fn from(child: &$name<String>) -> Self { child.clone().into() }
        }

        impl From<$owner> for $name {
            fn from(owner: $owner) -> Self { (&owner).into() }
        }

        impl From<&$owner> for $name {
            fn from(owner: &$owner) -> Self { Self(owner.0.child($field, $kind, $implied)) }
        }

        impl From<$name> for $crate::declaration::Content {
            fn from(child: $name) -> Self { Self::Reference(child.0) }
        }

        impl From<$name<String>> for $crate::declaration::Content {
            fn from(child: $name<String>) -> Self { Self::Reference(Ok(child.0)) }
        }

        impl $crate::declaration::Selection<$owner> for &str {
            type Selected = $name<String>;

            fn select(self, owner: &$owner) -> $name<String> { $name(format!("{}/{}:{self}", owner.0.name(), $kind)) }
        }

        impl $crate::declaration::Selection<$owner> for &String {
            type Selected = $name<String>;

            fn select(self, owner: &$owner) -> $name<String> { self.as_str().select(owner) }
        }
    };
}

macro_rules! address {
    (stated) => {
        /// Address in a definition, as commands, plans and records name it.
        pub fn address(&self) -> String { self.0.own_address() }
    };
    (requested) => {
        /// Address in a definition, which one without a name of its own has once an app declares it, as in `api.select(&db).address()`.
        pub fn address(&self) -> ::std::io::Result<String> { self.0.erased().requested_address() }
    };
}

// --- [MEMBERS]

macro_rules! key {
    ($name:ident) => {
        stringify!($name)
    };
    ($name:ident $key:literal) => {
        $key
    };
}

macro_rules! constructor {
    (
        $(#[$doc:meta])*
        $name:ident $(<$naming:ident $(: $trait:path)?>)? (
            $(
                $(#[doc = $text:expr])*
                $argument:ident $(= $key:literal)?:
                $($one:path)? $([$item:path; $form:ident])? $({$row:path})? $(|$own:ident: $bound:path|)? $(=> $conversion:ident($($operand:expr),*))?
            ),* $(,)?
        ) $(+ [$($constant:ident = $value:literal),*])? -> $result:ty = |$content:ident| $build:expr
    ) => {
        $(#[$doc])*
        $($(#[doc = concat!("- `", stringify!($argument), "`:", $text)])*)*
        #[track_caller]
        pub fn $name<$($naming $(: $trait)?,)? $($($form: ?Sized,)? $($own: $bound,)?)*>(
            $($argument: $(impl Into<$one>)? $(impl $crate::declaration::Elements<$item, $form>)? $(impl IntoIterator<Item = (impl Into<String>, impl Into<$row>)>)? $($own)?),*
        ) -> $result {
            let $content = $crate::declaration::Content::record([
                $((
                    $crate::declaration::key!($argument $($key)?),
                    $crate::declaration::value!($argument: $($one)? $([$item; $form])? $({$row})? $(|$own|)? $(=> $conversion($($operand),*))?).into(),
                ),)*
                $($((stringify!($constant), Some($value.into())),)*)?
            ]);
            $build
        }
    };
}

macro_rules! value {
    ($argument:ident: [$item:path; $form:ident]) => {
        $crate::declaration::Content::from($crate::declaration::Elements::<$item, $form>::into_items($argument))
    };
    ($argument:ident: {$row:path}) => {
        $crate::declaration::Content::from($argument.into_iter().map(|(name, row)| (name.into(), Into::<$row>::into(row))).collect::<::std::collections::BTreeMap<String, _>>())
    };
    ($argument:ident: |$own:ident| => $conversion:ident()) => {
        $crate::declaration::Content::$conversion($argument)
    };
    ($argument:ident: $one:path) => {
        $crate::declaration::Content::from(Into::<$one>::into($argument))
    };
    ($argument:ident: $one:path => $conversion:ident($($operand:expr),*)) => {
        $crate::declaration::Content::$conversion(Into::<$one>::into($argument) $(, $operand)*)
    };
}

macro_rules! case {
    ($(#[$doc:meta])* $case:ident = $word:literal) => {
        $(#[$doc])*
        pub fn $case() -> Self { Self($word.into()) }
    };
    ($(#[$doc:meta])* $case:ident $parameters:tt) => {
        $crate::declaration::constructor! { $(#[$doc])* $case $parameters -> Self = |content| Self(content) }
    };
    ($(#[$doc:meta])* $case:ident $parameters:tt -> $own:ident) => {
        $crate::declaration::constructor! { $(#[$doc])* $case $parameters -> $own = |content| $own(content) }
    };
}

macro_rules! source {
    ($name:ident: text) => {
        $crate::declaration::source! { $name: String }

        impl From<&str> for $name {
            fn from(text: &str) -> Self { Self(text.into()) }
        }
    };
    ($name:ident: expression) => {
        impl<Source> From<Source> for $name
        where $crate::declaration::Expression: From<Source>
        {
            fn from(source: Source) -> Self { Self($crate::declaration::Expression::<$crate::declaration::Private>::from(source).into()) }
        }
    };
    ($name:ident $(in $tag:literal)?: $source:path $(as $role:path)?) => {
        impl From<$source> for $name {
            fn from(source: $source) -> Self { (&source).into() }
        }

        impl From<&$source> for $name {
            fn from(source: &$source) -> Self { Self($crate::declaration::Content::from($(<$role>::from)?(source)) $(.tagged($tag))?) }
        }
    };
}

macro_rules! shared {
    ($group:ident { $($fields:tt)* }) => {
        macro_rules! $group {
            () => {
                $crate::declaration::setters! { from $($fields)* }
            };
        }

        pub(crate) use $group;
    };
}

macro_rules! setters {
    ($conversion:ident ..$group:ident; $($fields:tt)*) => {
        $crate::$group! {}

        $crate::declaration::setters! { $conversion $($fields)* }
    };
    ($conversion:ident $($(#[$doc:meta])* $field:ident $(= $key:literal)?: $($one:path)? $([$item:path])? $({$row:path})? $({[$listed:path]})?;)*) => {
        $($crate::declaration::setter! { $conversion, $crate::declaration::key!($field $($key)?), $(#[$doc])* $field: $($one)? $([$item])? $({$row})? $({[$listed]})? })*
    };
}

macro_rules! setter {
    ($conversion:ident, $key:expr, $(#[$doc:meta])* $field:ident: [$item:path]) => {
        $(#[$doc])*
        pub fn $field<Form: ?Sized>(self, $field: impl $crate::declaration::Elements<$item, Form>) -> Self {
            Self($crate::declaration::Fields::with_items(self.0, $key, $crate::declaration::Elements::<$item, Form>::into_items($field), $crate::declaration::Content::$conversion))
        }
    };
    ($conversion:ident, $key:expr, $(#[$doc:meta])* $field:ident: {[$item:path]}) => {
        $(#[$doc])*
        pub fn $field<Form: ?Sized>(self, name: impl Into<String>, value: impl $crate::declaration::Elements<$item, Form>) -> Self {
            Self($crate::declaration::Fields::with_row(self.0, $key, name, $crate::declaration::Content::one_or_several::<$item, Form, _>(value)))
        }
    };
    ($conversion:ident, $key:expr, $(#[$doc:meta])* $field:ident: {$row:path}) => {
        $(#[$doc])*
        pub fn $field(self, name: impl Into<String>, value: impl Into<$row>) -> Self {
            Self($crate::declaration::Fields::with_row(self.0, $key, name, $crate::declaration::Content::$conversion(Into::<$row>::into(value))))
        }
    };
    ($conversion:ident, $key:expr, $(#[$doc:meta])* $field:ident: $one:path) => {
        $(#[$doc])*
        pub fn $field(self, $field: impl Into<$one>) -> Self { Self($crate::declaration::Fields::with(self.0, $key, $crate::declaration::Content::$conversion(Into::<$one>::into($field)))) }
    };
}

macro_rules! outputs {
    ($($level:path { $($output:ident $(= $key:literal)?),* $(,)? })*) => {$($(
        pub fn $output(&self) -> $crate::declaration::Expression<$level> { $crate::declaration::Expression::output(&self.0, $crate::declaration::key!($output $($key)?)) }
    )*)*};
}

macro_rules! selects {
    ($owner:ident: $($part:path),* $(,)?) => {
        impl $owner {
            /// Take a part of it for another place: a request or a setting by its handle, or a process by its name.
            pub fn select<Part: $crate::declaration::Selection<Self>>(&self, part: Part) -> Part::Selected { part.select(self) }
        }

        $(impl $crate::declaration::Selection<$owner> for &$part {
            type Selected = $part;

            fn select(self, owner: &$owner) -> $part { $crate::declaration::Owned::owned_by(self.clone(), &owner.0) }
        })*
    };
}

pub(crate) use {address, case, child, choice, constructor, expression, handle, key, outputs, record, selects, setter, setters, shared, source, typed, value, words};

// --- [OPERATIONS] ----------------------------------------------------------------------

/// Declare a value that more than one place reads, or that another object takes from its app.
#[track_caller]
pub fn setting<Value: Operand>(value: Value) -> Setting<<Value::Level as Secrecy>::Setting> {
    const KIND: Kind = Kind { segment: Some("setting"), ..Kind::new("setting") };
    Setting(Declaration::new(&KIND, value.into_expression().into()))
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
    (@array ($array:expr) null $(, $($rest:tt)*)?) => {
        $crate::tree!(@array ($array.item($crate::tree!(null))) $($($rest)*)?)
    };
    (@array ($array:expr) [$($inner:tt)*] $(, $($rest:tt)*)?) => {
        $crate::tree!(@array ($array.item($crate::tree!([$($inner)*]))) $($($rest)*)?)
    };
    (@array ($array:expr) { $($inner:tt)* } $(, $($rest:tt)*)?) => {
        $crate::tree!(@array ($array.item($crate::tree!({ $($inner)* }))) $($($rest)*)?)
    };
    (@array ($array:expr) $value:expr $(, $($rest:tt)*)?) => {
        $crate::tree!(@array ($array.item($value)) $($($rest)*)?)
    };
    (@object ($object:expr)) => {
        $object
    };
    (@object ($object:expr) $key:literal : null $(, $($rest:tt)*)?) => {
        $crate::tree!(@object ($object.field($key, $crate::tree!(null))) $($($rest)*)?)
    };
    (@object ($object:expr) $key:literal : [$($inner:tt)*] $(, $($rest:tt)*)?) => {
        $crate::tree!(@object ($object.field($key, $crate::tree!([$($inner)*]))) $($($rest)*)?)
    };
    (@object ($object:expr) $key:literal : { $($inner:tt)* } $(, $($rest:tt)*)?) => {
        $crate::tree!(@object ($object.field($key, $crate::tree!({ $($inner)* }))) $($($rest)*)?)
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
        $crate::Data::into_tree($value)
    };
}
