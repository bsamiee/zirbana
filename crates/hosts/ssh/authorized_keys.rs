use core::iter;
use std::collections::HashSet;

use russh::keys::{PublicKey, PublicKeyBase64, parse_public_key_base64};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone, Debug, Default, PartialEq, Eq, derive_more::From, derive_more::Into)]
pub struct AuthorizedKeys(Vec<u8>);

impl AuthorizedKeys {
    pub fn grants(&self, key: &PublicKey) -> impl Iterator<Item = Grant<'_>> { self.0.split(|&byte| byte == b'\n').filter_map(move |line| Grant::matching(line, key)) }

    #[must_use]
    pub fn with<'line>(&'line self, key: &PublicKey, grants: impl IntoIterator<Item = Grant<'line>>) -> Self {
        let public = format!("{} {}", key.algorithm(), key.public_key_base64());
        let mut existing = self.grants(key).collect::<HashSet<_>>();
        let lines = grants.into_iter().filter(|&grant| existing.insert(grant)).flat_map(|Grant { options, comment }| {
            let fields = [options, public.as_bytes(), comment].into_iter().filter(|field| !field.is_empty()).collect::<Vec<_>>();
            iter::chain(fields.join(&b' '), *b"\n")
        });
        let added = lines.collect::<Vec<_>>();
        let separator = self.0.last().filter(|&&last| last != b'\n' && !added.is_empty()).map(|_| b'\n');
        Self(iter::chain(self.0.iter().copied(), separator).chain(added).collect())
    }

    #[must_use]
    pub fn without(&self, key: &PublicKey) -> Self { Self(self.0.split_inclusive(|&byte| byte == b'\n').filter(|line| Grant::matching(line, key).is_none()).flatten().copied().collect()) }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Grant<'line> {
    pub options: &'line [u8],
    pub comment: &'line [u8],
}

impl<'line> Grant<'line> {
    fn matching(line: &'line [u8], key: &PublicKey) -> Option<Self> {
        let entry = line.trim_ascii();
        let read = |options: &'line [u8], fields: &'line [u8]| {
            let (algorithm, fields) = split_field(fields, u8::is_ascii_whitespace);
            let (encoded, comment) = split_field(fields, u8::is_ascii_whitespace);
            let public = parse_public_key_base64(str::from_utf8(encoded).ok()?).ok()?;
            (algorithm == key.algorithm().as_str().as_bytes() && public.key_data() == key.key_data()).then_some(Self { options, comment })
        };
        let restricted = || {
            let mut is_unquoted = outside_quotes();
            let (options, fields) = split_field(entry, |byte| is_unquoted(byte) && byte.is_ascii_whitespace());
            read(options, fields).filter(|_| !certifies(options))
        };
        (!entry.starts_with(b"#")).then(|| read(&[], entry).or_else(restricted)).flatten()
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn certifies(options: &[u8]) -> bool {
    let mut is_unquoted = outside_quotes();
    options.split(|byte| is_unquoted(byte) && *byte == b',').any(|option| option.eq_ignore_ascii_case(b"cert-authority"))
}

fn split_field(line: &[u8], ends: impl FnMut(&u8) -> bool) -> (&[u8], &[u8]) {
    let (field, rest) = line.split_at(line.iter().position(ends).unwrap_or(line.len()));
    (field, rest.trim_ascii_start())
}

fn outside_quotes() -> impl FnMut(&u8) -> bool {
    let (mut is_quoted, mut previous) = (false, 0);
    move |&byte| {
        is_quoted ^= byte == b'"' && previous != b'\\';
        previous = byte;
        !is_quoted
    }
}
