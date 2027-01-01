use core::net::{IpAddr, SocketAddr};
use core::{error::Error, fmt, marker::PhantomData, num::NonZero, ops::Deref, str::FromStr};
use std::{env, ffi::OsString, path::PathBuf};

// --- [TYPES] ---------------------------------------------------------------------------

pub trait Value: Sized {
    fn read(
        source: &mut dyn FnMut(&str) -> Option<OsString>,
        name: &str,
    ) -> Result<Self, Vec<Fault>>;
}

pub trait Scalar: Sized {
    const EXPECTED: &'static str;

    fn parse(text: &str) -> Option<Self>;
}

impl<T: Scalar> Value for T {
    fn read(
        source: &mut dyn FnMut(&str) -> Option<OsString>,
        name: &str,
    ) -> Result<Self, Vec<Fault>> {
        let missing = || {
            vec![Fault {
                variable: name.to_owned(),
                reason: Reason::Missing,
            }]
        };
        Option::<T>::read(source, name)?.ok_or_else(missing)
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
                source: &mut dyn FnMut(&str) -> ::core::option::Option<::std::ffi::OsString>,
                name: &str,
            ) -> ::core::result::Result<Self, ::std::vec::Vec<$crate::Fault>> {
                let mut faults = ::std::vec::Vec::new();
                $(let $field = <$ty as $crate::Value>::read(
                    source,
                    &::std::format!("{name}_{}", $suffix),
                )
                .map_err(|found| faults.extend(found));)*
                let read = || ::core::result::Result::Ok(Self { $($field: $field?,)* });
                read().map_err(|()| faults)
            }
        }
    )*};
}

#[derive(Debug)]
pub struct Resource<T, R = ()> {
    pub app: &'static str,
    pub variable: &'static str,
    pub request: R,
    pub(crate) value: PhantomData<fn() -> T>,
}

impl<T> Resource<T> {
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
        T::read(
            &mut |name: &str| source(name).map(Into::into),
            self.variable,
        )
        .map_err(|faults| Unset {
            app: self.app,
            faults,
            is_environment: false,
        })
    }
}

impl<T, R: Copy> Clone for Resource<T, R> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<T, R: Copy> Copy for Resource<T, R> {}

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

impl Scalar for Secret {
    const EXPECTED: &'static str = "text";

    fn parse(text: &str) -> Option<Self> {
        Some(text.into())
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
        let url = url.into();
        let (address, query) = url.split_once('?').unwrap_or_default();
        let (roots, options) = query
            .split('&')
            .partition::<Vec<_>, _>(|option| *option == "sslrootcert=system");
        let verified = roots.first().map(|_| {
            let kept = options
                .iter()
                .filter(|option| !option.starts_with("sslmode="));
            let options = kept.copied().chain(["sslmode=verify-full"]);
            format!("{address}?{}", options.collect::<Vec<_>>().join("&"))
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

impl Scalar for DatabaseUrl {
    const EXPECTED: &'static str = "a URL";

    fn parse(text: &str) -> Option<Self> {
        Some(text.into())
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<T: Scalar> Value for Option<T> {
    fn read(
        source: &mut dyn FnMut(&str) -> Option<OsString>,
        name: &str,
    ) -> Result<Self, Vec<Fault>> {
        let value = source(name).map(|text| {
            let value = text.into_string().map_err(|_| Reason::NotUnicode)?;
            T::parse(&value).ok_or(Reason::Malformed {
                value,
                expected: T::EXPECTED,
            })
        });
        value.transpose().map_err(|reason| {
            vec![Fault {
                variable: name.to_owned(),
                reason,
            }]
        })
    }
}

macro_rules! scalars {
    ($($ty:ty: $expected:expr, |$text:ident| $value:expr;)+) => {$(
        impl Scalar for $ty {
            const EXPECTED: &'static str = $expected;

            fn parse($text: &str) -> Option<Self> { $value }
        }
    )+};
}

scalars! {
    String: "text", |text| Some(text.to_owned());
    PathBuf: "a path", |text| Some(text.into());
    IpAddr: "an IP address", |text| text.parse().ok();
    SocketAddr: "an IP address with a port", |text| text.parse().ok();
    bool: "true or false", |text| text.parse().ok();
    i64: "a whole number", |text| parse_integer(text);
    NonZero<u16>: "a port from 1 to 65535", |text| parse_integer(text);
}

macro_rules! integers {
    ($($integer:ty,)+) => {
        scalars! {$(
            $integer: concat!("a whole number in the range of `", stringify!($integer), "`"),
                |text| parse_integer(text);
        )+}
    };
}

integers! {
    i8, i16, i32, i128, isize, u8, u16, u32, u64, u128, usize,
    NonZero<i8>, NonZero<i16>, NonZero<i32>, NonZero<i64>, NonZero<i128>, NonZero<isize>,
    NonZero<u8>, NonZero<u32>, NonZero<u64>, NonZero<u128>, NonZero<usize>,
}

fn parse_integer<T: FromStr>(text: &str) -> Option<T> {
    match text.as_bytes() {
        [b'0'] | [b'1'..=b'9', ..] | [b'-', b'1'..=b'9', ..] => text.parse().ok(),
        _ => None,
    }
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub(crate) use record;
