use core::net::{IpAddr, SocketAddr};
use core::num::NonZero;
use std::path::PathBuf;

use crate::reading::{Scalar, parse_integer};

// --- [OPERATIONS] ----------------------------------------------------------------------

macro_rules! integers {
    ($($integer:ty),+) => {$(
        impl Scalar for $integer {
            const EXPECTED: &'static str =
                concat!("a whole number in the range of `", stringify!($integer), "`");

            fn parse(text: &str) -> Option<Self> {
                parse_integer(text)
            }
        }
    )+};
}

integers!(i8, i16, i32, i128, isize, u8, u16, u32, u64, u128, usize);
integers!(
    NonZero<i8>,
    NonZero<i16>,
    NonZero<i32>,
    NonZero<i64>,
    NonZero<i128>,
    NonZero<isize>
);
integers!(
    NonZero<u8>,
    NonZero<u32>,
    NonZero<u64>,
    NonZero<u128>,
    NonZero<usize>
);

impl Scalar for IpAddr {
    const EXPECTED: &'static str = "an IP address";

    fn parse(text: &str) -> Option<Self> {
        text.parse().ok()
    }
}

impl Scalar for SocketAddr {
    const EXPECTED: &'static str = "an IP address with a port";

    fn parse(text: &str) -> Option<Self> {
        text.parse().ok()
    }
}

impl Scalar for PathBuf {
    const EXPECTED: &'static str = "a path";

    fn parse(text: &str) -> Option<Self> {
        Some(text.into())
    }
}
