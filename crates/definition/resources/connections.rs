use core::marker::PhantomData;
use core::num::NonZero;
use core::ops::Deref;
use core::{error, fmt};
use std::env;
use std::ffi::OsString;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [READING]

pub trait Value: Sized {
    fn read(variables: &mut Variables<'_>, name: &str) -> Option<Self>;
}

#[derive(Debug)]
pub struct Resource<T> {
    app: &'static str,
    variable: &'static str,
    value: PhantomData<fn() -> T>,
}

impl<T: Value> Resource<T> {
    #[must_use]
    pub const fn new(app: &'static str, variable: &'static str) -> Self { Self { app, variable, value: PhantomData } }

    pub fn read(&self) -> Result<T, Unset> { self.read_from(|name| env::var_os(name)) }

    pub fn read_from<S: Into<OsString>>(&self, source: impl Fn(&str) -> Option<S>) -> Result<T, Unset> {
        let mut variables = Variables { source: &|name| source(name).map(Into::into), faults: Vec::new() };
        let found = self.find(&mut variables);
        found.ok_or(Unset { app: self.app, faults: variables.faults })
    }

    pub fn find(&self, variables: &mut Variables<'_>) -> Option<T> { T::read(variables, self.variable) }
}

pub struct Variables<'source> {
    source: &'source dyn Fn(&str) -> Option<OsString>,
    faults: Vec<Fault>,
}

impl fmt::Debug for Variables<'_> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result { formatter.debug_struct("Variables").field("faults", &self.faults).finish_non_exhaustive() }
}

impl Variables<'_> {
    pub fn property<T: Value>(&mut self, name: &str, property: &str) -> Option<T> { T::read(self, &format!("{name}_{}", property.to_ascii_uppercase())) }

    fn text(&mut self, name: &str) -> Option<String> {
        let fault = match (self.source)(name).map(OsString::into_string) {
            Some(Ok(text)) => return Some(text),
            Some(Err(_)) => Fault::NotUnicode { variable: name.to_owned() },
            None => Fault::Missing { variable: name.to_owned() },
        };
        self.faults.push(fault);
        None
    }

    fn parsed<T>(&mut self, name: &str, expected: &'static str, parse: impl FnOnce(&str) -> Option<T>) -> Option<T> {
        let value = self.text(name)?;
        let parsed = parse(&value);
        self.faults.extend(parsed.is_none().then(|| Fault::Malformed { variable: name.to_owned(), value, expected }));
        parsed
    }
}

// --- [FAILURES]

#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Fault {
    Missing { variable: String },
    NotUnicode { variable: String },
    Malformed { variable: String, value: String, expected: &'static str },
}

impl fmt::Display for Fault {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Missing { variable } => write!(formatter, "{variable} is not set"),
            Self::NotUnicode { variable } => write!(formatter, "{variable} is not UTF-8 text"),
            Self::Malformed { variable, value, expected } => write!(formatter, "{variable} holds \"{}\", not {expected}", value.escape_debug()),
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct Unset {
    pub app: &'static str,
    pub faults: Vec<Fault>,
}

impl fmt::Display for Unset {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { app, faults } = self;
        write!(formatter, "app {app} cannot read its resources: ")?;
        faults.iter().enumerate().try_for_each(|(index, fault)| write!(formatter, "{}{fault}", if index == 0 { "" } else { ", " }))?;
        write!(formatter, ": start it with `zirbana exec app:{app} -- <command>`")
    }
}

impl fmt::Debug for Unset {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result { fmt::Display::fmt(self, formatter) }
}

impl error::Error for Unset {}

// --- [VALUES]

#[derive(Clone, PartialEq, Eq)]
pub struct Secret(String);

impl Deref for Secret {
    type Target = str;

    fn deref(&self) -> &str { &self.0 }
}

impl fmt::Debug for Secret {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result { formatter.write_str("<hidden>") }
}

impl Value for Secret {
    fn read(variables: &mut Variables<'_>, name: &str) -> Option<Self> { variables.text(name).map(Self) }
}

impl Value for String {
    fn read(variables: &mut Variables<'_>, name: &str) -> Option<Self> { variables.text(name) }
}

impl Value for NonZero<u16> {
    fn read(variables: &mut Variables<'_>, name: &str) -> Option<Self> { variables.parsed(name, "a port from 1 to 65535", |text| text.parse().ok().filter(|port: &Self| port.to_string() == text)) }
}

impl Value for i64 {
    fn read(variables: &mut Variables<'_>, name: &str) -> Option<Self> { variables.parsed(name, "a whole number", |text| text.parse().ok().filter(|integer: &Self| integer.to_string() == text)) }
}

impl Value for bool {
    fn read(variables: &mut Variables<'_>, name: &str) -> Option<Self> { variables.parsed(name, "true or false", |text| text.parse().ok()) }
}

// --- [CONNECTIONS]

macro_rules! connection {
    ($connection:ident { $($field:ident: $type:ty),+ $(,)? }) => {
        #[derive(Debug, Clone, PartialEq, Eq)]
        pub struct $connection {
            $(pub $field: $type,)+
        }

        impl Value for $connection {
            fn read(variables: &mut Variables<'_>, name: &str) -> Option<Self> {
                let ($($field,)+) = ($(variables.property(name, stringify!($field)),)+);
                Some(Self { $($field: $field?,)+ })
            }
        }
    };
}

macro_rules! connections {
    ($([$($connection:ident),+] $fields:tt)+) => {$($(connection! { $connection $fields })+)+};
}

connections! {
    [RelationalDatabase] {
        host: String,
        port: NonZero<u16>,
        user: String,
        password: Secret,
        database: String,
        url: Secret,
        pool_url: Secret,
        read_url: Secret,
        tls: bool,
    }
    [ObjectStorage] {
        endpoint: String,
        region: String,
        bucket: String,
        access_key_id: String,
        secret_access_key: Secret,
        tls: bool,
        force_path_style: bool,
        request_checksum_calculation: String,
    }
    [Cache, KeyValue] {
        host: String,
        port: NonZero<u16>,
        user: String,
        password: Secret,
        prefix: String,
        url: Secret,
        tls: bool,
    }
    [Queue, QueueSender, QueueReceiver] {
        store: String,
        url: Secret,
        pool_url: Secret,
        name: String,
        tls: bool,
    }
    [Stream] {
        store: String,
        url: Secret,
        pool_url: Secret,
        name: String,
        app: String,
        tls: bool,
    }
    [Identity] {
        issuer: String,
        discovery_url: String,
        jwks_url: String,
        audience: String,
        tls: bool,
    }
    [IdentityPublicClient] {
        issuer: String,
        discovery_url: String,
        jwks_url: String,
        audience: String,
        tls: bool,
        client_id: String,
        callback: String,
    }
    [IdentityConfidentialClient] {
        issuer: String,
        discovery_url: String,
        jwks_url: String,
        audience: String,
        tls: bool,
        client_id: String,
        client_secret: Secret,
        callback: String,
        scopes: String,
    }
    [Process] {
        host: String,
        port: NonZero<u16>,
        url: String,
    }
}
