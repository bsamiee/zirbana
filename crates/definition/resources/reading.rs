use core::{error::Error, fmt, marker::PhantomData, num::NonZero, ops::Deref, str::FromStr};
use std::{env, ffi::OsString};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [VALUES]

pub trait Value: Sized {
    fn read(variables: &mut Variables<'_>) -> Result<Self, Rejection>;
}

pub trait Scalar: Sized {
    const EXPECTED: &'static str;

    fn parse(text: &str) -> Option<Self>;
}

impl<T: Scalar> Value for T {
    fn read(variables: &mut Variables<'_>) -> Result<Self, Rejection> {
        match variables.text() {
            Some(text) => variables.parse(text),
            None => Err(variables.reject(Reason::Missing)),
        }
    }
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

        impl $crate::Value for $name {
            fn read(
                variables: &mut $crate::Variables<'_>,
            ) -> ::core::result::Result<Self, $crate::Rejection> {
                $(let $field = variables.property($suffix);)*
                ::core::result::Result::Ok(Self { $($field: $field?,)* })
            }
        }
    )*};
}

pub struct Variables<'read> {
    source: &'read mut dyn FnMut(&str) -> Option<OsString>,
    name: String,
    faults: Vec<Fault>,
}

impl Variables<'_> {
    pub fn property<T: Value>(&mut self, suffix: &str) -> Result<T, Rejection> {
        let prefix = self.name.len();
        self.name.extend(["_", suffix]);
        let value = T::read(self);
        self.name.truncate(prefix);
        value
    }

    fn text(&mut self) -> Option<OsString> {
        (self.source)(&self.name)
    }

    fn parse<T: Scalar>(&mut self, text: OsString) -> Result<T, Rejection> {
        let value = text
            .into_string()
            .map_err(|_| self.reject(Reason::NotUnicode))?;
        let expected = T::EXPECTED;
        T::parse(&value).ok_or_else(|| self.reject(Reason::Malformed { value, expected }))
    }

    fn reject(&mut self, reason: Reason) -> Rejection {
        let variable = self.name.clone();
        self.faults.push(Fault { variable, reason });
        Rejection(())
    }
}

impl fmt::Debug for Variables<'_> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "Variables({})", self.name)
    }
}

// --- [RESOURCES]

#[derive(Debug)]
pub struct Resource<T, R = ()> {
    pub app: &'static str,
    pub variable: &'static str,
    pub request: R,
    pub(crate) value: PhantomData<fn() -> T>,
}

impl<T, R: Copy> Clone for Resource<T, R> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<T, R: Copy> Copy for Resource<T, R> {}

impl<T> Resource<T> {
    #[must_use]
    pub const fn new(app: &'static str, variable: &'static str) -> Self {
        Self {
            app,
            variable,
            request: (),
            value: PhantomData,
        }
    }
}

impl<T: Value, R> Resource<T, R> {
    pub fn read(&self) -> Result<T, Unset> {
        self.read_from(|name| env::var_os(name))
            .map_err(|error| Unset {
                is_environment: true,
                ..error
            })
    }

    pub fn read_from<S: Into<OsString>>(
        &self,
        mut source: impl FnMut(&str) -> Option<S>,
    ) -> Result<T, Unset> {
        let mut variables = Variables {
            source: &mut |name| source(name).map(Into::into),
            name: self.variable.to_owned(),
            faults: Vec::new(),
        };
        T::read(&mut variables).map_err(|Rejection(())| Unset {
            app: self.app,
            faults: variables.faults,
            is_environment: false,
        })
    }
}

// --- [FAILURES]

#[derive(Debug)]
pub struct Rejection(());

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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DatabaseUrl(Secret);

impl<T: Into<String>> From<T> for DatabaseUrl {
    fn from(url: T) -> Self {
        const PUBLIC_ROOTS: &str = "sslrootcert=system";
        let url = url.into();
        let verified = url.split_once('?').and_then(|(address, query)| {
            let is_kept = |name: &&str| *name != PUBLIC_ROOTS && !name.starts_with("sslmode=");
            let kept = query
                .split('&')
                .filter(is_kept)
                .chain(["sslmode=verify-full"]);
            query
                .split('&')
                .any(|name| name == PUBLIC_ROOTS)
                .then(|| format!("{address}?{}", kept.collect::<Vec<_>>().join("&")))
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

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<T: Scalar> Value for Option<T> {
    fn read(variables: &mut Variables<'_>) -> Result<Self, Rejection> {
        variables
            .text()
            .map(|text| variables.parse(text))
            .transpose()
    }
}

macro_rules! scalars {
    ($($ty:ty: $expected:literal = |$text:ident| $value:expr;)+) => {$(
        impl Scalar for $ty {
            const EXPECTED: &'static str = $expected;

            fn parse($text: &str) -> Option<Self> {
                $value
            }
        }
    )+};
}

scalars! {
    String: "text" = |text| Some(text.to_owned());
    Secret: "text" = |text| Some(text.into());
    DatabaseUrl: "a URL" = |text| Some(text.into());
    bool: "true or false" = |text| text.parse().ok();
    i64: "a whole number" = |text| parse_integer(text);
    NonZero<u16>: "a port from 1 to 65535" = |text| parse_integer(text);
}

pub(crate) fn parse_integer<T: FromStr>(text: &str) -> Option<T> {
    match text.as_bytes() {
        [b'0'] | [b'1'..=b'9', ..] | [b'-', b'1'..=b'9', ..] => text.parse().ok(),
        _ => None,
    }
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub(crate) use record;
