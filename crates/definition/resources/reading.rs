use core::error::Error;
use core::fmt;
use core::marker::PhantomData;
use core::num::NonZero;
use core::ops::Deref;
use core::str::FromStr;
use std::env;
use std::ffi::OsString;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [READING]

pub trait Value: Sized {
    fn read(variables: &mut Variables<'_>) -> Option<Self>;
}

#[macro_export]
macro_rules! record {
    ($($(#[$about:meta])* pub struct $name:ident {
        $($(#[$note:meta])* $field:ident: $typed:ty = $property:literal,)*
    })*) => {$(
        $(#[$about])*
        #[derive(Debug, Clone, PartialEq, Eq)]
        pub struct $name {
            $($(#[$note])* pub $field: $typed,)*
        }

        impl Value for $name {
            fn read(variables: &mut Variables<'_>) -> Option<Self> {
                $(let $field = variables.property($property);)*
                Some(Self { $($field: $field?,)* })
            }
        }
    )*};
}

pub(crate) use record;

#[derive(Debug)]
pub struct Resource<T> {
    app: &'static str,
    variable: &'static str,
    value: PhantomData<fn() -> T>,
}

impl<T: Value> Resource<T> {
    #[must_use]
    pub const fn new(app: &'static str, variable: &'static str) -> Self {
        Self {
            app,
            variable,
            value: PhantomData,
        }
    }

    pub fn read(&self) -> Result<T, Unset> {
        self.find(&|name| env::var_os(name), true)
    }

    pub fn read_from<S: Into<OsString>>(
        &self,
        source: impl Fn(&str) -> Option<S>,
    ) -> Result<T, Unset> {
        self.find(&|name| source(name).map(Into::into), false)
    }

    fn find(
        &self,
        source: &dyn Fn(&str) -> Option<OsString>,
        is_environment: bool,
    ) -> Result<T, Unset> {
        let mut faults = Vec::new();
        let found = T::read(&mut Variables {
            source,
            name: self.variable.to_owned(),
            faults: &mut faults,
        });
        found.ok_or(Unset {
            app: self.app,
            faults,
            is_environment,
        })
    }
}

pub struct Variables<'read> {
    source: &'read dyn Fn(&str) -> Option<OsString>,
    name: String,
    faults: &'read mut Vec<Fault>,
}

impl Variables<'_> {
    pub fn property<T: Value>(&mut self, property: &str) -> Option<T> {
        T::read(&mut Variables {
            source: self.source,
            name: format!("{}_{property}", self.name),
            faults: self.faults,
        })
    }

    pub fn parsed<T>(
        &mut self,
        expected: &'static str,
        parse: impl FnOnce(&str) -> Option<T>,
    ) -> Option<T> {
        let value = self.text()?;
        parse(&value).or_else(|| self.refused(Reason::Malformed { value, expected }))
    }

    fn text(&mut self) -> Option<String> {
        match (self.source)(&self.name).map(OsString::into_string) {
            Some(Ok(text)) => Some(text),
            Some(Err(_)) => self.refused(Reason::NotUnicode),
            None => self.refused(Reason::Missing),
        }
    }

    fn refused<T>(&mut self, reason: Reason) -> Option<T> {
        let variable = self.name.clone();
        self.faults.push(Fault { variable, reason });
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
pub struct Fault {
    pub variable: String,
    pub reason: Reason,
}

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

impl fmt::Display for Fault {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let variable = &self.variable;
        match &self.reason {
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
        let faults: Vec<_> = self.faults.iter().map(Fault::to_string).collect();
        let faults = faults.join(", ");
        write!(formatter, "app {app} cannot read its resources: {faults}")?;
        if self.is_environment {
            write!(
                formatter,
                ": start it with `zirbana exec app:{app} -- <command>`"
            )?;
        }
        Ok(())
    }
}

impl fmt::Debug for Unset {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, formatter)
    }
}

impl Error for Unset {}

// --- [VALUES]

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
        variables.text().map(Self)
    }
}

impl Value for String {
    fn read(variables: &mut Variables<'_>) -> Option<Self> {
        variables.text()
    }
}

impl Value for NonZero<u16> {
    fn read(variables: &mut Variables<'_>) -> Option<Self> {
        variables.parsed("a port from 1 to 65535", canonical)
    }
}

impl Value for i64 {
    fn read(variables: &mut Variables<'_>) -> Option<Self> {
        variables.parsed("a whole number", canonical)
    }
}

impl Value for bool {
    fn read(variables: &mut Variables<'_>) -> Option<Self> {
        variables.parsed("true or false", canonical)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn canonical<T: FromStr + ToString>(text: &str) -> Option<T> {
    text.parse()
        .ok()
        .filter(|value: &T| value.to_string() == text)
}
