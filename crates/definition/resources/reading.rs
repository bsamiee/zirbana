use core::{error::Error, fmt, marker::PhantomData, num::NonZero, ops::Deref, str::FromStr};
use std::{borrow::Cow, env, ffi::OsString};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [RESOURCES]

pub trait Value: Sized {
    fn read(variables: &mut Variables<'_>) -> Option<Self>;
}

#[macro_export]
macro_rules! record {
    ($($(#[$record_attr:meta])* $visibility:vis struct $name:ident {
        $($(#[$field_attr:meta])* $field:ident: $ty:ty = $suffix:literal),* $(,)?
    })*) => {$(
        $(#[$record_attr])*
        #[derive(Debug, Clone, PartialEq, Eq)]
        $visibility struct $name {
            $($(#[$field_attr])* $visibility $field: $ty,)*
        }

        impl Value for $name {
            fn read(variables: &mut Variables<'_>) -> ::core::option::Option<Self> {
                $(let $field = variables.property($suffix);)*
                ::core::option::Option::Some(Self { $($field: $field?,)* })
            }
        }
    )*};
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Request {
    pub key: &'static str,
    pub declaration: &'static str,
    pub local: Option<&'static str>,
}

#[derive(Debug)]
pub struct Resource<T> {
    pub(crate) app: &'static str,
    pub(crate) variable: &'static str,
    pub(crate) request: Option<Request>,
    pub(crate) value: PhantomData<fn() -> T>,
}

impl<T> Clone for Resource<T> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<T> Copy for Resource<T> {}

impl<T> Resource<T> {
    #[must_use]
    pub const fn new(app: &'static str, variable: &'static str) -> Self {
        Self {
            app,
            variable,
            request: None,
            value: PhantomData,
        }
    }

    #[must_use]
    pub const fn with_request(self, request: Request) -> Self {
        Self {
            request: Some(request),
            ..self
        }
    }

    #[must_use]
    pub const fn variable(self) -> &'static str {
        self.variable
    }

    #[must_use]
    pub const fn request(self) -> Option<Request> {
        self.request
    }
}

impl<T: Value> Resource<T> {
    pub fn read(self) -> Result<T, Unset> {
        self.read_from(|name| env::var_os(name))
            .map_err(|error| Unset {
                is_environment: true,
                ..error
            })
    }

    pub fn read_from<S: Into<OsString>>(
        self,
        mut source: impl FnMut(&str) -> Option<S>,
    ) -> Result<T, Unset> {
        let mut variables = Variables {
            source: &mut |name| source(name).map(Into::into),
            name: Cow::Borrowed(self.variable),
            faults: Vec::new(),
        };
        T::read(&mut variables).ok_or(Unset {
            app: self.app,
            faults: variables.faults,
            is_environment: false,
        })
    }
}

pub struct Variables<'read> {
    source: &'read mut dyn FnMut(&str) -> Option<OsString>,
    name: Cow<'read, str>,
    faults: Vec<Fault>,
}

impl Variables<'_> {
    pub fn property<T: Value>(&mut self, suffix: &str) -> Option<T> {
        let prefix = self.name.len();
        let name = self.name.to_mut();
        name.push('_');
        name.push_str(suffix);
        let value = T::read(self);
        self.name.to_mut().truncate(prefix);
        value
    }

    pub fn parsed<T>(
        &mut self,
        expected: &'static str,
        parse: impl FnOnce(&str) -> Option<T>,
    ) -> Option<T> {
        let value = String::read(self)?;
        parse(&value).or_else(|| self.reject(Reason::Malformed { value, expected }))
    }

    fn reject<T>(&mut self, reason: Reason) -> Option<T> {
        self.faults.push(Fault {
            variable: self.name.to_string(),
            reason,
        });
        None
    }
}

impl fmt::Debug for Variables<'_> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "Variables({})", self.name)
    }
}

// --- [FAILURES]

#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Reason {
    Missing,
    NotUnicode,
    Malformed {
        value: String,
        expected: &'static str,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fault {
    pub variable: String,
    pub reason: Reason,
}

impl fmt::Display for Fault {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { variable, reason } = self;
        match reason {
            Reason::Missing => write!(formatter, "{variable} is not set"),
            Reason::NotUnicode => write!(formatter, "{variable} is not UTF-8 text"),
            Reason::Malformed { value, expected } => {
                write!(formatter, "{variable} holds ")?;
                fmt::Debug::fmt(value, formatter)?;
                write!(formatter, ", not {expected}")
            }
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct Unset {
    pub app: &'static str,
    pub faults: Vec<Fault>,
    pub is_environment: bool,
}

impl fmt::Display for Unset {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let app = self.app;
        write!(formatter, "app {app} cannot read its resources: ")?;
        self.faults.iter().try_fold("", |separator, fault| {
            write!(formatter, "{separator}{fault}").map(|()| ", ")
        })?;
        self.is_environment
            .then(|| {
                write!(
                    formatter,
                    ": start it with `zirbana exec app:{app} -- <command>`"
                )
            })
            .transpose()
            .map(drop)
    }
}

impl fmt::Debug for Unset {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, formatter)
    }
}

impl Error for Unset {}

// --- [CREDENTIALS]

#[derive(Clone, PartialEq, Eq)]
pub struct Secret(String);

impl<T: Into<String>> From<T> for Secret {
    fn from(text: T) -> Self {
        Self(text.into())
    }
}

impl Deref for Secret {
    type Target = str;

    fn deref(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("<hidden>")
    }
}

impl Value for Secret {
    fn read(variables: &mut Variables<'_>) -> Option<Self> {
        String::read(variables).map(Self)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DatabaseUrl(Secret);

impl<T: Into<String>> From<T> for DatabaseUrl {
    fn from(url: T) -> Self {
        const PUBLIC_ROOTS: &str = "sslrootcert=system";
        let url = url.into();
        let parameters = url
            .split_once('?')
            .map(|(address, query)| (address, query.split('&')));
        let verified =
            parameters.filter(|(_, stated)| stated.clone().any(|name| name == PUBLIC_ROOTS));
        let verified = verified.map(|(address, stated)| {
            let others =
                stated.filter(|name| *name != PUBLIC_ROOTS && !name.starts_with("sslmode="));
            let parameters = others.chain(["sslmode=verify-full"]).collect::<Vec<_>>();
            format!("{address}?{}", parameters.join("&"))
        });
        Self(verified.unwrap_or(url).into())
    }
}

impl Deref for DatabaseUrl {
    type Target = str;

    fn deref(&self) -> &str {
        &self.0
    }
}

impl Value for DatabaseUrl {
    fn read(variables: &mut Variables<'_>) -> Option<Self> {
        String::read(variables).map(Self::from)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Value for String {
    fn read(variables: &mut Variables<'_>) -> Option<Self> {
        match (variables.source)(&variables.name).map(OsString::into_string) {
            Some(Ok(text)) => Some(text),
            Some(Err(_)) => variables.reject(Reason::NotUnicode),
            None => variables.reject(Reason::Missing),
        }
    }
}

impl<T: Value> Value for Option<T> {
    fn read(variables: &mut Variables<'_>) -> Option<Self> {
        let Some(text) = (variables.source)(&variables.name) else {
            return Some(None);
        };
        let mut present = Some(text);
        let mut own = Variables {
            source: &mut |_| present.take(),
            name: Cow::Borrowed(&variables.name),
            faults: Vec::new(),
        };
        let value = T::read(&mut own);
        let faults = own.faults;
        variables.faults.extend(faults);
        value.map(Some)
    }
}

fn parse_integer<T: FromStr>(text: &str) -> Option<T> {
    match text.as_bytes() {
        [b'0'] | [b'1'..=b'9', ..] | [b'-', b'1'..=b'9', ..] => text.parse().ok(),
        _ => None,
    }
}

macro_rules! scalar {
    ($ty:ty, $expected:literal, $parse:expr) => {
        impl Value for $ty {
            fn read(variables: &mut Variables<'_>) -> Option<Self> {
                variables.parsed($expected, $parse)
            }
        }
    };
}

scalar!(bool, "true or false", |text| text.parse().ok());
scalar!(i64, "a whole number", parse_integer);
scalar!(NonZero<u16>, "a port from 1 to 65535", parse_integer);

// --- [EXPORTS] -------------------------------------------------------------------------

pub(crate) use record;
