use core::cmp::Reverse;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

use gix::bstr::ByteSlice;
use itertools::Itertools;
use secrecy::{ExposeSecret, SecretSlice};
use tonic::Status;

use crate::ecosystems::VariableName;
use crate::errors::BuildError;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Default)]
pub(crate) struct Redaction<'secret> {
    values: Vec<&'secret [u8]>,
    starts: Vec<u8>,
}

impl<'secret> Redaction<'secret> {
    pub(crate) fn new(secrets: impl IntoIterator<Item = (&'secret VariableName, &'secret [u8])>) -> Self {
        let values = secrets
            .into_iter()
            .flat_map(|(name, value)| core::iter::once(value).chain(nuget_credentials(name, value).into_iter().flatten().map(str::as_bytes)))
            .flat_map(|value| [value, value.trim_ascii()])
            .filter(|value| !value.is_empty())
            .sorted_unstable_by_key(|&value| (Reverse(value.len()), value))
            .dedup()
            .collect::<Vec<_>>();
        let starts = values.iter().filter_map(|value| value.first().copied()).unique().collect();
        Self { values, starts }
    }

    pub(crate) fn status(&self, status: Status) -> Status {
        let masked = match self.text(status.message().into()) {
            Cow::Borrowed(_) => None,
            Cow::Owned(message) => Some(message),
        };
        match masked {
            None => status,
            Some(message) => Status::new(status.code(), message),
        }
    }

    pub(crate) fn text<'text>(&self, text: Cow<'text, str>) -> Cow<'text, str> {
        match self.mask(text.as_bytes(), false).0 {
            Cow::Borrowed(_) => text,
            Cow::Owned(bytes) => Cow::Owned(String::from_utf8_lossy_owned(bytes)),
        }
    }

    pub(crate) fn bytes(&self, message: &mut Vec<u8>) {
        if let Cow::Owned(masked) = self.mask(message, false).0 {
            *message = masked;
        }
    }

    pub(crate) fn chunk(&self, message: &mut Vec<u8>) -> Vec<u8> {
        match self.mask(message, true) {
            (Cow::Borrowed(shown), _) => message.split_off(shown.len()),
            (Cow::Owned(shown), tail) => {
                let tail = tail.to_vec();
                *message = shown;
                tail
            }
        }
    }

    fn mask<'line>(&self, line: &'line [u8], streaming: bool) -> (Cow<'line, [u8]>, &'line [u8]) {
        let (mut rest, mut unflushed, mut masked) = (line, line, None);
        let tail: &[u8] = loop {
            let Some(offset) = rest.find_byteset(&self.starts) else { break &[] };
            rest = rest.split_at(offset).1;
            match self.values.iter().find(|value| rest.starts_with(value) || (streaming && value.starts_with(rest))) {
                Some(value) if value.len() > rest.len() => break rest,
                Some(value) => {
                    let output = masked.get_or_insert_with(|| Vec::with_capacity(line.len()));
                    output.extend_from_slice(unflushed.split_at(unflushed.len() - rest.len()).0);
                    output.extend_from_slice(b"[secret]");
                    rest = rest.split_at(value.len()).1;
                    unflushed = rest;
                }
                None => rest = rest.split_at(1).1,
            }
        };
        let shown = unflushed.split_at(unflushed.len() - tail.len()).0;
        let bytes = masked.map_or(Cow::Borrowed(shown), |mut output| {
            output.extend_from_slice(shown);
            Cow::Owned(output)
        });
        (bytes, tail)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn select<'secret>(names: &'secret BTreeSet<VariableName>, values: &'secret BTreeMap<String, SecretSlice<u8>>) -> Result<BTreeMap<&'secret VariableName, &'secret [u8]>, BuildError> {
    let selected = names.iter().map(|name| Ok((name, values.get::<str>(name.as_ref()).ok_or_else(|| BuildError::Secret { name: name.clone() })?.expose_secret())));
    selected.collect()
}

pub(crate) fn variables<'secret>(secrets: &BTreeMap<&'secret VariableName, &'secret [u8]>) -> Result<BTreeMap<&'secret VariableName, &'secret str>, BuildError> {
    let variables = secrets.iter().map(|(&name, &value)| Ok((name, str::from_utf8(value).map_err(|source| BuildError::SecretEncoding { name: name.clone(), source })?)));
    variables.collect()
}

fn nuget_credentials<'secret>(name: &VariableName, value: &'secret [u8]) -> Option<[&'secret str; 2]> {
    AsRef::<str>::as_ref(name).strip_prefix("NuGetPackageSourceCredentials_")?;
    let field = |text: &'secret str, key: &str| {
        let (prefix, rest) = text.split_at_checked(key.len())?;
        prefix.eq_ignore_ascii_case(key).then_some(rest)
    };
    let credentials = field(str::from_utf8(value).ok()?.trim(), "Username=")?;
    let (user, password) = credentials.match_indices(';').find_map(|(offset, _)| {
        let (user, rest) = credentials.split_at(offset);
        Some((user, field(rest.strip_prefix(';')?.trim_start(), "Password=")?))
    })?;
    let options = password.match_indices(';').find_map(|(offset, _)| {
        let (pass, rest) = password.split_at(offset);
        field(rest, ";ValidAuthenticationTypes=").map(|_| pass)
    });
    Some([user, options.unwrap_or(password)])
}
