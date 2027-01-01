use core::iter;
use std::collections::HashSet;

use russh::keys::{PublicKey, PublicKeyBase64};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone, Debug, Default, PartialEq, Eq, derive_more::From, derive_more::Into)]
pub struct AuthorizedKeys(Vec<u8>);

impl AuthorizedKeys {
    pub fn grants(&self, key: &PublicKey) -> impl Iterator<Item = Grant<'_>> { self.0.split(|&byte| byte == b'\n').filter_map(move |line| Grant::matching(line, key)) }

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

    pub fn without(&self, key: &PublicKey) -> Self { Self(self.0.split_inclusive(|&byte| byte == b'\n').filter(|line| Grant::matching(line, key).is_none()).flatten().copied().collect()) }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Grant<'line> {
    pub options: &'line [u8],
    pub comment: &'line [u8],
}

impl<'line> Grant<'line> {
    fn matching(line: &'line [u8], key: &PublicKey) -> Option<Self> {
        let (algorithm, encoded) = (key.algorithm(), key.public_key_base64());
        let (head, rest) = line.split_at(line.windows(encoded.len()).position(|field| field == encoded.as_bytes())?);
        let options = head.trim_ascii().strip_suffix(algorithm.as_str().as_bytes())?.trim_ascii_end();
        let comment = rest.strip_prefix(encoded.as_bytes())?.trim_ascii();
        let (mut is_quoted, mut previous) = (false, 0);
        let is_unquoted = |&byte: &u8| {
            is_quoted ^= byte == b'"' && previous != b'\\';
            previous = byte;
            !is_quoted
        };
        let names = options.iter().copied().filter(is_unquoted).collect::<Vec<_>>();
        let certifies = names.split(|&byte| byte == b',').any(|name| name.eq_ignore_ascii_case(b"cert-authority"));
        (!certifies && !names.starts_with(b"#") && !names.iter().any(u8::is_ascii_whitespace)).then_some(Self { options, comment })
    }
}
