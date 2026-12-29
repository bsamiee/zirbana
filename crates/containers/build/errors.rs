use core::cmp::Reverse;
use core::error::Error;
use core::fmt;
use core::time::Duration;
use std::borrow::Cow;
use std::error::Report;
use std::io;

use gix::bstr::ByteSlice;
use itertools::Itertools;
use nonempty_collections::NEVec;
use tonic::Status;
use zirbana_docker::DockerError;
use zirbana_registry::RegistryError;

use crate::ecosystems::{EcosystemError, VariableName};
use crate::source::SourceError;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum BuildError {
    #[error(transparent)]
    Source(#[from] SourceError),
    #[error(transparent)]
    Ecosystem(#[from] EcosystemError),
    #[error(
        "BuildKit failed to build `{name}`{}: {}{}",
        fmt::from_fn(|out| step.iter().try_for_each(|step| write!(out, " at {step}"))),
        reason(status),
        printed(output)
    )]
    Solve { name: String, step: Option<String>, output: Box<str>, status: Box<Status> },
    #[error("the build of `{name}` exited with status {code} at {step}{}", printed(output))]
    Command { name: String, step: String, code: i32, output: Box<str> },
    #[error("the project's own tool in `{image}` did not finish reading it within {within:?}")]
    Unread { image: String, within: Duration },
    #[error("could not connect to BuildKit: {}", reason(_0))]
    Connection(Box<Status>),
    #[error("no builder runs {platform}, and no build of it exists")]
    Unoffered { platform: String },
    #[error("the build needs the secret `{name}`, which is not set")]
    Secret { name: VariableName },
    #[error(transparent)]
    Registry(#[from] RegistryError),
    #[error(transparent)]
    Docker(#[from] DockerError),
    #[error(transparent)]
    Io(#[from] io::Error),
}

impl From<BuildError> for NEVec<BuildError> {
    fn from(failure: BuildError) -> Self { Self::new(failure) }
}

#[derive(Default)]
pub(crate) struct Redaction<'held> {
    values: Vec<&'held str>,
    starts: Vec<u8>,
}

impl<'held> Redaction<'held> {
    pub(crate) fn new(secrets: impl Iterator<Item = (&'held str, &'held str)>) -> Self {
        let values = secrets
            .flat_map(|(name, value)| core::iter::once(value).chain(nuget_credentials(name, value).into_iter().flatten()))
            .flat_map(|value| [value, value.trim()])
            .filter(|value| !value.is_empty())
            .sorted_unstable_by_key(|&value| (Reverse(value.len()), value))
            .dedup()
            .collect::<Vec<_>>();
        let starts = values.iter().filter_map(|value| value.bytes().next()).unique().collect();
        Self { values, starts }
    }

    pub(crate) const fn is_empty(&self) -> bool { self.values.is_empty() }

    pub(crate) fn status(&self, status: Status) -> Status { if self.is_empty() { status } else { Status::new(status.code(), self.text(status.message().into()).into_owned()) } }

    pub(crate) fn text<'text>(&self, text: Cow<'text, str>) -> Cow<'text, str> {
        if self.is_empty() {
            return text;
        }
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
            match self.values.iter().map(|value| value.as_bytes()).find(|value| rest.starts_with(value) || (streaming && value.starts_with(rest))) {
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

fn nuget_credentials<'held>(name: &str, value: &'held str) -> Option<[&'held str; 2]> {
    name.strip_prefix("NuGetPackageSourceCredentials_")?;
    let field = |text: &'held str, key: &str| {
        let (prefix, rest) = text.split_at_checked(key.len())?;
        prefix.eq_ignore_ascii_case(key).then_some(rest)
    };
    let credentials = field(value.trim(), "Username=")?;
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

fn printed(output: &str) -> impl fmt::Display { fmt::from_fn(move |out| if output.is_empty() { Ok(()) } else { write!(out, "\n{output}") }) }

fn reason(status: &Status) -> impl fmt::Display {
    fmt::from_fn(|out| match (status.source(), status.message()) {
        (Some(cause), _) => write!(out, "{}", Report::new(cause)),
        (None, "") => write!(out, "{}", status.code()),
        (None, message) => out.write_str(message),
    })
}
