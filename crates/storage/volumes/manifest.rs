use core::fmt;
use core::str::FromStr;
use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::io::{self, ErrorKind, Read};
use std::os::unix::ffi::OsStrExt;

use digest_io::HashWriter;
use hex::{FromHex, FromHexError};
use jdx_tar::{Archive, Entry, EntryType};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_with::{DeserializeFromStr, SerializeDisplay};
use sha2::{Digest, Sha256};

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const PERMISSIONS: u32 = 0o777;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [VERSIONS]

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, SerializeDisplay, DeserializeFromStr, JsonSchema)]
#[schemars(with = "String")]
pub struct VersionId([u8; 32]);

impl fmt::Display for VersionId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result { formatter.write_str(&hex::encode(self.0)) }
}

impl FromStr for VersionId {
    type Err = FromHexError;

    fn from_str(text: &str) -> Result<Self, Self::Err> { <[u8; 32]>::from_hex(text).map(Self) }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Summary {
    pub id: VersionId,
    pub files: usize,
    pub bytes: u64,
    pub uncovered: usize,
}

impl Summary {
    pub fn read(archive: impl Read) -> io::Result<Self> {
        let mut archive = Archive::new(archive);
        let manifest = archive.entries()?.try_fold(Manifest::default(), |manifest, entry| manifest.cover(entry?))?;
        Ok(manifest.summary())
    }
}

// --- [MANIFESTS]

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Node {
    Folder { mode: u32 },
    File { mode: u32, bytes: u64, digest: [u8; 32] },
    Link { target: OsString },
    Other,
}

impl Node {
    pub(crate) fn file(mode: u32, read: impl FnOnce(&mut HashWriter<Sha256, io::Sink>) -> io::Result<u64>) -> io::Result<Self> {
        let mut digest = HashWriter::new(io::sink());
        let bytes = read(&mut digest)?;
        Ok(Self::File { mode, bytes, digest: digest.finalize().into() })
    }

    fn encode(&self, path: &OsStr) -> Option<Vec<u8>> {
        let (node, target) = match self {
            Self::Folder { mode } => (format!("d {mode:o} 0 "), OsStr::new("")),
            Self::File { mode, bytes, digest } => (format!("f {mode:o} {bytes} {}", hex::encode(digest)), OsStr::new("")),
            Self::Link { target } => ("l 0 0 ".to_owned(), target.as_os_str()),
            Self::Other => return None,
        };
        Some([node.as_bytes(), b"\0", path.as_bytes(), b"\0", target.as_bytes(), b"\0"].concat())
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Manifest(pub(crate) BTreeMap<OsString, Node>);

impl Manifest {
    pub(crate) fn encode(&self) -> Vec<u8> { self.0.iter().filter_map(|(path, node)| node.encode(path)).flatten().collect() }

    pub(crate) fn summary(&self) -> Summary {
        let sizes = self.0.values().filter_map(|node| if let Node::File { bytes, .. } = node { Some(*bytes) } else { None });
        let uncovered = self.0.values().filter(|node| **node == Node::Other).count();
        Summary { id: VersionId(Sha256::digest(self.encode()).0), files: sizes.clone().count(), bytes: sizes.sum(), uncovered }
    }

    // --- [ARCHIVES]

    fn cover(mut self, mut entry: Entry<impl Read>) -> io::Result<Self> {
        let (path, mode) = (relative(entry.metadata().path_bytes()), entry.header().mode() & PERMISSIONS);
        let target = entry.header().link_name().unwrap_or_default().into_owned().into_os_string();
        let node = match entry.entry_type() {
            _ if path.is_empty() => return Ok(self),
            EntryType::Directory => Node::Folder { mode },
            EntryType::Symlink => Node::Link { target },
            EntryType::File => Node::file(mode, |output| io::copy(&mut entry, output))?,
            EntryType::Hardlink => {
                let first = self.0.get(&relative(target.as_bytes())).filter(|node| matches!(node, Node::File { .. }));
                first.cloned().ok_or_else(|| io::Error::new(ErrorKind::InvalidData, format!("`{}` links a file that does not stand before it", path.display())))?
            }
            _ => Node::Other,
        };
        self.0.insert(path, node);
        Ok(self)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn relative(path: &[u8]) -> OsString {
    match path.strip_suffix(b"/").unwrap_or(path) {
        b"." => OsString::new(),
        path => OsStr::from_bytes(path.strip_prefix(b"./").unwrap_or(path)).to_owned(),
    }
}
