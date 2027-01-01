use core::{fmt, iter, net::IpAddr, slice};
use std::collections::BTreeSet;
use std::ffi::{OsStr, OsString};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};

use itertools::Itertools;
use zirbana_machine::commands::shell;
use zirbana_machine::{Machine, MachineError};

use super::record::{Directory, Disk, Record, overlap};
use crate::errors::VolumeError;

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) struct Table {
    entries: Vec<Entry>,
    messages: String,
}

impl Table {
    pub(crate) async fn read(root: &Machine) -> Result<Self, MachineError> {
        let table = root.read("/var/lib/nfs/etab").await?.unwrap_or_default();
        let lines = table.split(|byte| *byte == b'\n').filter(|line| !line.is_empty());
        let entries = lines.map(|line| Entry::parse(line).ok_or_else(|| root.malformed("table of its NFS exports", None))).collect::<Result<_, _>>()?;
        Ok(Self { entries, messages: String::new() })
    }

    pub(crate) fn serves(&self, path: &Path) -> bool { self.entries.iter().any(|entry| path.starts_with(&entry.directory)) }

    pub(super) async fn refresh(root: &Machine) -> Result<Self, MachineError> {
        let output = root.run(shell("! command -v exportfs >/dev/null || exec exportfs -r")).await?;
        Ok(Self { messages: String::from_utf8_lossy(output.stderr.trim_ascii()).into_owned(), ..Self::read(root).await? })
    }

    pub(super) fn require(&self, record: &Record, former: Option<&Record>, is_own: impl Fn(&Directory) -> bool) -> Result<(), VolumeError> {
        self.require_closed(record, former, &is_own).and_then(|()| self.require_admitted(record, is_own))
    }

    pub(super) fn require_admitted(&self, record: &Record, is_own: impl Fn(&Directory) -> bool) -> Result<(), VolumeError> {
        let missing = record.entries().find(|(directory, entry)| is_own(directory) && !self.entries.contains(entry));
        missing.map_or(Ok(()), |(_, Entry { directory, client, .. })| Err(VolumeError::Closed { directory, client, messages: self.messages.clone() }))
    }

    pub(super) fn require_closed(&self, record: &Record, former: Option<&Record>, is_own: impl Fn(&Directory) -> bool) -> Result<(), VolumeError> {
        let admitted = record.entries().map(|(_, entry)| entry).collect::<Vec<_>>();
        let withdrawn = former.into_iter().flat_map(Record::entries).filter(|(directory, _)| is_own(directory)).map(|(_, entry)| (entry.directory, entry.client)).collect::<BTreeSet<_>>();
        let open = self.entries.iter().filter(|entry| !admitted.contains(entry)).cloned().find_map(|Entry { directory: export, client, options }| {
            let is_reached = |path: &Path, disk: &Disk| overlap(&export, path) && (options.contains("crossmnt") || export.starts_with(&disk.mount));
            let reached = record.directories.iter().find(|(path, directory)| is_own(directory) && is_reached(path, &directory.disk)).map(|(path, _)| path.clone());
            let directory = reached.or_else(|| withdrawn.contains(&(export.clone(), client.clone())).then(|| export.clone()))?;
            Some(VolumeError::Open { directory, export, client, messages: self.messages.clone() })
        });
        open.map_or(Ok(()), Err)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Entry {
    pub(super) directory: PathBuf,
    pub(super) client: String,
    pub(super) options: BTreeSet<String>,
}

impl Entry {
    fn parse(line: &[u8]) -> Option<Self> {
        let (path, client) = line.split_at(line.iter().position(|byte| *byte == b'\t')?);
        let (client, options) = str::from_utf8(client).ok()?.trim_ascii().strip_suffix(')')?.split_once('(')?;
        let is_compared =
            |option: &&str| matches!(option.split('=').next(), Some("rw" | "ro" | "root_squash" | "no_root_squash" | "no_subtree_check" | "crossmnt" | "fsid" | "mountpoint" | "xprtsec"));
        let client = client.parse::<IpAddr>().map_or_else(|_| client.to_owned(), |address| address.to_string());
        Some(Self { directory: unescaped(path), client, options: options.split(',').filter(is_compared).map(str::to_owned).collect() })
    }
}

impl fmt::Display for Entry {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{} {}({})", escaped(self.directory.as_os_str()), self.client, self.options.iter().map(|option| escaped(OsStr::new(option))).format(","))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn escaped(text: &OsStr) -> impl fmt::Display {
    fmt::from_fn(move |formatter| {
        text.as_bytes().iter().try_for_each(|byte| match byte {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'/' | b'.' | b'-' | b'_' | b'=' => write!(formatter, "{}", char::from(*byte)),
            _ => write!(formatter, "\\{byte:03o}"),
        })
    })
}

fn unescaped(path: &[u8]) -> PathBuf {
    let mut parts = path.split(|byte| *byte == b'\\');
    let plain = parts.next().unwrap_or_default().to_vec();
    let decoded = parts.flat_map(|part| {
        let byte = part.split_first_chunk::<3>().and_then(|(digits, rest)| Some((u8::from_str_radix(str::from_utf8(digits).ok()?, 8).ok()?, rest)));
        byte.map_or_else(|| [b"\\".as_slice(), part].concat(), |(byte, rest)| [slice::from_ref(&byte), rest].concat())
    });
    OsString::from_vec(iter::chain(plain, decoded).collect()).into()
}
