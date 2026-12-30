use core::str::FromStr;
use core::{fmt, iter};
use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::io::{self, BufRead, BufReader, ErrorKind, Read, Write};
use std::os::unix::ffi::OsStrExt;

use digest_io::HashWriter;
use hex::FromHexError;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_with::{DeserializeFromStr, SerializeDisplay};
use sha2::{Digest, Sha256};
use tar::{Archive, Entry, EntryType};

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

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let mut digest = [0; 32];
        hex::decode_to_slice(text, &mut digest).map(|()| Self(digest))
    }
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
        let (mut archive, mut manifest) = (Archive::new(archive), Manifest::default());
        let uncovered = archive.entries()?.try_fold(0, |uncovered, entry| Ok::<_, io::Error>(uncovered + usize::from(!manifest.cover(entry?)?)))?;
        Ok(Self { uncovered, ..manifest.summary() })
    }
}

// --- [MANIFESTS]

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Node {
    Folder { mode: u32 },
    File { mode: u32, bytes: u64 },
    Link { target: OsString },
}

impl Node {
    fn encode(&self) -> (String, &OsStr) {
        match self {
            Self::Folder { mode } => (format!("d {mode:o} 0"), OsStr::new("")),
            Self::File { mode, bytes } => (format!("f {mode:o} {bytes}"), OsStr::new("")),
            Self::Link { target } => ("l 0 0".to_owned(), target),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Manifest {
    pub(crate) nodes: BTreeMap<OsString, Node>,
    pub(crate) digests: BTreeMap<OsString, [u8; 32]>,
}

impl Manifest {
    // --- [ENCODING]

    pub(crate) fn encode(&self) -> [Vec<u8>; 2] {
        let nodes = self.nodes.iter().flat_map(|(path, node)| {
            let (kind, target) = node.encode();
            [kind.as_bytes(), path.as_bytes(), target.as_bytes()].map(|field| [field, b"\0"].concat())
        });
        let digests = self.digests.iter().map(|(path, digest)| [hex::encode(digest).as_bytes(), b"  ", path.as_bytes(), b"\0"].concat());
        [nodes.collect::<Vec<_>>().concat(), digests.collect::<Vec<_>>().concat()]
    }

    pub(crate) fn id(&self) -> VersionId { VersionId(Sha256::digest(self.encode().concat()).0) }

    pub(crate) fn summary(&self) -> Summary { Summary { id: self.id(), files: self.digests.len(), bytes: self.bytes(), uncovered: 0 } }

    // --- [ARCHIVES]

    fn cover(&mut self, mut entry: Entry<'_, impl Read>) -> io::Result<bool> {
        let sparse = Sparse::read(&mut entry)?;
        let path = relative(&sparse.as_ref().map_or_else(|| entry.path_bytes().into_owned(), |sparse| sparse.name.clone()));
        let mode = entry.header().mode()? & PERMISSIONS;
        let target = entry.link_name_bytes().unwrap_or_default().into_owned();
        let node = match entry.header().entry_type() {
            EntryType::XGlobalHeader => return Ok(true),
            _ if path.is_empty() => return Ok(true),
            EntryType::Directory => Node::Folder { mode },
            EntryType::Symlink => Node::Link { target: OsStr::from_bytes(&target).to_owned() },
            EntryType::Regular | EntryType::Continuous | EntryType::GNUSparse => {
                let mut digest = HashWriter::<Sha256, _>::new(io::sink());
                let bytes = match &sparse {
                    Some(sparse) => sparse.expand(entry, &mut digest)?,
                    None => io::copy(&mut entry, &mut digest)?,
                };
                self.digests.insert(path.clone(), digest.finalize().into());
                Node::File { mode, bytes }
            }
            EntryType::Link => {
                let first = relative(&target);
                let (node, digest) = self
                    .nodes
                    .get(&first)
                    .cloned()
                    .zip(self.digests.get(&first).copied())
                    .ok_or_else(|| io::Error::new(ErrorKind::InvalidData, format!("`{}` links a file that does not stand before it", path.display())))?;
                self.digests.insert(path.clone(), digest);
                node
            }
            _ => return Ok(false),
        };
        self.nodes.insert(path, node);
        Ok(true)
    }

    // --- [SELECTION]

    pub(crate) fn bytes(&self) -> u64 {
        let sizes = self.nodes.values().map(|node| match node {
            Node::File { bytes, .. } => *bytes,
            Node::Folder { .. } | Node::Link { .. } => 0,
        });
        sizes.sum()
    }
}

// --- [SPARSE_FILES]

struct Sparse {
    name: Vec<u8>,
    size: u64,
}

impl Sparse {
    const PREFIX: &str = "GNU.sparse.";

    fn read(entry: &mut Entry<'_, impl Read>) -> io::Result<Option<Self>> {
        let fields = entry.pax_extensions()?.into_iter().flatten().map(|field| field.map(|field| Some((field.key().ok()?.strip_prefix(Self::PREFIX)?.to_owned(), field.value_bytes().to_owned()))));
        let fields = fields.filter_map(Result::transpose).collect::<io::Result<BTreeMap<_, _>>>()?;
        let number = |key: &str| str::from_utf8(fields.get(key)?).ok()?.parse().ok();
        match (number("major"), fields.get("name"), number("realsize")) {
            (Some(1), Some(name), Some(size)) => Ok(Some(Self { name: name.clone(), size })),
            _ if fields.is_empty() => Ok(None),
            _ => Err(io::Error::new(ErrorKind::Unsupported, "the archive has sparse files in a format before 1.0")),
        }
    }

    fn expand(&self, entry: impl Read, output: &mut impl Write) -> io::Result<u64> {
        const BLOCK: u64 = 512;
        let mut contents = BufReader::new(entry);
        let mut read = 0;
        let mut number = || {
            let mut line = String::new();
            read += contents.read_line(&mut line)? as u64;
            line.trim_end().parse::<u64>().map_err(|source| io::Error::new(ErrorKind::InvalidData, source))
        };
        let count = usize::try_from(number()?).map_err(|source| io::Error::new(ErrorKind::InvalidData, source))?;
        let parts = iter::repeat_with(|| Ok((number()?, number()?))).take(count).collect::<io::Result<Vec<_>>>()?;
        io::copy(&mut contents.by_ref().take(read.next_multiple_of(BLOCK) - read), &mut io::sink())?;
        let end = parts.into_iter().try_fold(0, |position, (offset, length)| {
            fill(offset.checked_sub(position).ok_or(ErrorKind::InvalidData)?, output)?;
            let copied = io::copy(&mut contents.by_ref().take(length), output)?;
            (copied == length).ok_or_else(|| io::Error::from(ErrorKind::UnexpectedEof))?;
            Ok::<_, io::Error>(offset + length)
        })?;
        fill(self.size.checked_sub(end).ok_or(ErrorKind::InvalidData)?, output)?;
        Ok(self.size)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn fill(bytes: u64, output: &mut impl Write) -> io::Result<()> { io::copy(&mut io::repeat(0).take(bytes), output).map(drop) }

fn relative(path: &[u8]) -> OsString {
    match path.strip_suffix(b"/").unwrap_or(path) {
        b"." => OsString::new(),
        path => OsStr::from_bytes(path.strip_prefix(b"./").unwrap_or(path)).to_owned(),
    }
}
