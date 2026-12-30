use core::{iter, net::IpAddr, slice};
use std::collections::BTreeSet;
use std::ffi::OsString;
use std::os::unix::ffi::OsStringExt;
use std::path::{Path, PathBuf};

use zirbana_machine::commands::shell;
use zirbana_machine::{Machine, MachineError};

use super::record::{Directory, Record, Row, overlap};
use crate::errors::ServerError;

// --- [TYPES] ---------------------------------------------------------------------------

struct Entry {
    directory: PathBuf,
    client: Result<IpAddr, String>,
    rights: BTreeSet<String>,
    crosses_mounts: bool,
}

impl Entry {
    fn parse(line: &[u8]) -> Option<Self> {
        let (path, client) = line.split_at(line.iter().position(|byte| *byte == b'\t')?);
        let (client, options) = str::from_utf8(client).ok()?.trim_ascii().strip_suffix(')')?.split_once('(')?;
        let is_right = |option: &&str| matches!(*option, "rw" | "ro" | "root_squash" | "no_root_squash") || option.starts_with("fsid=") || option.starts_with("xprtsec=");
        Some(Self {
            directory: unescaped(path),
            client: client.parse().map_err(|_| client.to_owned()),
            rights: options.split(',').filter(is_right).map(str::to_owned).collect(),
            crosses_mounts: options.split(',').any(|option| option == "crossmnt"),
        })
    }

    fn is_for(&self, row: &Row<'_>) -> bool { self.directory == row.directory && self.client.as_ref() == Ok(&row.client) }

    fn is(&self, row: &Row<'_>) -> bool { self.is_for(row) && self.rights == row.rights() }

    fn reaches(&self, path: &Path, Directory { disk, .. }: &Directory) -> bool { overlap(&self.directory, path) && (self.crosses_mounts || self.directory.starts_with(&disk.mount)) }
}

pub(super) struct Table {
    entries: Vec<Entry>,
    messages: String,
}

impl Table {
    pub(super) async fn read(root: &Machine) -> Result<Self, MachineError> {
        let table = root.read(Path::new("/var/lib/nfs/etab")).await?.unwrap_or_default();
        let lines = table.split(|byte| *byte == b'\n').filter(|line| !line.is_empty());
        let entries = lines.map(|line| Entry::parse(line).ok_or_else(|| root.malformed("table of its NFS exports", None))).collect::<Result<_, _>>()?;
        Ok(Self { entries, messages: String::new() })
    }

    pub(super) async fn refresh(root: &Machine) -> Result<Self, MachineError> {
        let output = root.run(shell("! command -v exportfs >/dev/null || exec exportfs -r")).await?;
        Ok(Self { messages: String::from_utf8_lossy(output.stderr.trim_ascii()).into_owned(), ..Self::read(root).await? })
    }

    pub(super) fn missing<'record>(&self, record: &'record Record, mut is_asked: impl FnMut(&Path) -> bool) -> Option<Row<'record>> {
        record.rows().filter(|row| is_asked(row.directory)).find(|row| !self.entries.iter().any(|entry| entry.is(row)))
    }

    pub(super) fn require_open(&self, record: &Record, is_asked: impl FnMut(&Path) -> bool) -> Result<(), ServerError> {
        let closed = |row: Row<'_>| ServerError::Closed { directory: row.directory.to_owned(), client: row.client, messages: self.messages.clone() };
        self.missing(record, is_asked).map_or(Ok(()), |row| Err(closed(row)))
    }

    pub(super) fn require_withdrawn(&self, former: &Record, next: &Record) -> Result<(), ServerError> {
        let exported = next.rows().map(|row| (row.directory, row.client)).collect::<BTreeSet<_>>();
        let remaining = former.rows().filter(|row| !exported.contains(&(row.directory, row.client))).find(|row| self.entries.iter().any(|entry| entry.is_for(row)));
        remaining.map_or(Ok(()), |Row { directory, client, .. }| Err(self.open(directory, directory, client.to_string())))
    }

    pub(super) fn require_closed<'path>(&self, record: &Record, directories: impl IntoIterator<Item = (&'path PathBuf, &'path Directory)>) -> Result<(), ServerError> {
        let undeclared = self.entries.iter().filter(|entry| !record.rows().any(|row| entry.is(&row))).collect::<Vec<_>>();
        let open = directories.into_iter().find_map(|(path, directory)| Some((path, *undeclared.iter().find(|entry| entry.reaches(path, directory))?)));
        open.map_or(Ok(()), |(path, Entry { directory, client, .. })| Err(self.open(path, directory, client.as_ref().map_or_else(Clone::clone, IpAddr::to_string))))
    }

    fn open(&self, directory: &Path, export: &Path, client: String) -> ServerError {
        ServerError::Open { directory: directory.to_owned(), export: export.to_owned(), client, messages: self.messages.clone() }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn unescaped(path: &[u8]) -> PathBuf {
    let mut parts = path.split(|byte| *byte == b'\\');
    let plain = parts.next().unwrap_or_default().to_vec();
    let decoded = parts.flat_map(|part| {
        let byte = part.split_first_chunk::<3>().and_then(|(digits, rest)| Some((u8::from_str_radix(str::from_utf8(digits).ok()?, 8).ok()?, rest)));
        byte.map_or_else(|| [b"\\".as_slice(), part].concat(), |(byte, rest)| [slice::from_ref(&byte), rest].concat())
    });
    OsString::from_vec(iter::chain(plain, decoded).collect()).into()
}
