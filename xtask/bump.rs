use core::ops::Range;
use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

use ignore::WalkBuilder;
use nonempty_collections::NEVec;
use oci_spec::distribution::{ParseError, Reference};
use oci_spec::image::{Arch, Digest, ImageIndex, Os};
use proc_macro2::Literal;
use serde::Deserialize;
use syn::LitStr;
use syn::visit::Visit;
use validated::Validated;

use crate::XtaskError;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub enum PlatformMatch {
    Missing,
    Ambiguous,
}

impl PlatformMatch {
    const fn description(self) -> &'static str {
        match self {
            Self::Missing => "no image",
            Self::Ambiguous => "multiple images",
        }
    }
}

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Platform {
    os: String,
    architecture: String,
}

impl Platform {
    fn index(reference: &str) -> Result<BTreeMap<Self, Digest>, Unbumped> {
        let index: ImageIndex = manifest(reference)?;
        let entries = index.manifests().iter().filter_map(|entry| {
            let platform = entry.platform().as_ref()?;
            let (os, architecture) = (platform.os(), platform.architecture());
            match (os, architecture) {
                (Os::Other(name), _) | (_, Arch::Other(name)) if name == "unknown" => None,
                (os, architecture) => Some((Self { os: os.to_string(), architecture: architecture.to_string() }, entry.digest())),
            }
        });
        let mut indexed = BTreeMap::new();
        for (platform, digest) in entries {
            if indexed.insert(platform.clone(), digest.clone()).is_some_and(|other| &other != digest) {
                return Err(Unbumped::Platform { reference: reference.to_owned(), platform, matched: PlatformMatch::Ambiguous });
            }
        }
        Ok(indexed)
    }
}

#[derive(Default)]
struct Found {
    pins: Vec<(Reference, Range<usize>)>,
}

impl<'ast> Visit<'ast> for Found {
    fn visit_lit_str(&mut self, literal: &'ast LitStr) {
        match literal.value().parse::<Reference>() {
            Ok(reference) => self.pins.extend(reference.tag().filter(|_| reference.digest().is_some()).map(|tag| {
                let tagged = Reference::with_tag(reference.registry().to_owned(), reference.repository().to_owned(), tag.to_owned());
                (tagged, literal.span().byte_range())
            })),
            Err(
                ParseError::DigestInvalidFormat
                | ParseError::DigestInvalidLength
                | ParseError::DigestUnsupported
                | ParseError::NameContainsUppercase
                | ParseError::NameEmpty
                | ParseError::NameTooLong
                | ParseError::ReferenceInvalidFormat
                | ParseError::TagInvalidFormat,
            ) => (),
        }
    }
}

// --- [ERRORS] --------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
pub enum Unbumped {
    #[error("`{path}` is no Rust source `syn` reads", path = path.display())]
    Source { path: PathBuf, source: syn::Error },
    #[error("`regctl` could not start to read `{reference}`")]
    Started { reference: String, source: io::Error },
    #[error("`regctl` read no `{reference}`: {printed}")]
    Answered { reference: String, printed: String },
    #[error("`{reference}` is no image index or manifest as `regctl` printed it")]
    Undecoded { reference: String, source: serde_path_to_error::Error<serde_json::Error> },
    #[error("`{reference}` holds {images} of {os}/{architecture}", images = matched.description(), os = platform.os, architecture = platform.architecture)]
    Platform { reference: String, platform: Platform, matched: PlatformMatch },
}

impl From<Unbumped> for NEVec<Unbumped> {
    fn from(value: Unbumped) -> Self { Self::new(value) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn manifest<T>(reference: &str) -> Result<T, Unbumped>
where T: for<'de> Deserialize<'de> {
    let text = regctl(&["manifest", "get", "--format", "raw-body"], reference)?;
    serde_path_to_error::deserialize(&mut serde_json::Deserializer::from_str(&text)).map_err(|source| Unbumped::Undecoded { reference: reference.to_owned(), source })
}

fn regctl(arguments: &[&str], reference: &str) -> Result<String, Unbumped> {
    let output = Command::new("regctl").args(arguments).arg(reference).output().map_err(|source| Unbumped::Started { reference: reference.to_owned(), source })?;
    let printed = |bytes: Vec<u8>| String::from_utf8_lossy(&bytes).trim().to_owned();
    if output.status.success() {
        return Ok(printed(output.stdout));
    }
    Err(Unbumped::Answered { reference: reference.to_owned(), printed: printed(output.stderr) })
}

pub(crate) fn bumped(root: &Path) -> Result<(), XtaskError> {
    let walked = WalkBuilder::new(root.join("crates")).standard_filters(false).filter_entry(|entry| entry.file_name() != "tests").build();
    let sources = walked.filter_map(|entry| match entry {
        Ok(entry) if entry.path().extension().is_some_and(|extension| extension == "rs") => Some(Ok(entry.into_path())),
        Ok(_) => None,
        Err(source) => Some(Err(source)),
    });
    let files = sources
        .map(|source| {
            let path = source?;
            Ok((fs_err::read_to_string(&path)?, path))
        })
        .collect::<Result<Vec<_>, XtaskError>>()?;
    let parsed = files.into_iter().map(|(text, path)| {
        syn::parse_file(&text).map_err(|source| Unbumped::Source { path: path.clone(), source }).map(|file| {
            let mut found = Found::default();
            found.visit_file(&file);
            (path, text, found)
        })
    });
    let parsed = parsed.collect::<Validated<Vec<_>, _>>().ok().map_err(XtaskError::Unbumped)?;
    let published = |tagged: &Reference| -> Result<String, NEVec<Unbumped>> {
        let tag = tagged.whole();
        let locked = format!("{tag}@{}", regctl(&["image", "digest"], &tag)?);
        let held = Platform::index(&locked)?;
        let absent = [Arch::Amd64, Arch::ARM64]
            .map(|architecture| Platform { os: Os::Linux.to_string(), architecture: architecture.to_string() })
            .into_iter()
            .filter(|platform| !held.contains_key(platform))
            .map(|platform| Unbumped::Platform { reference: locked.clone(), platform, matched: PlatformMatch::Missing });
        NEVec::try_from_vec(absent.collect()).map_or_else(|| Ok(locked.clone()), Err)
    };
    let edits = parsed.into_iter().map(|(path, text, Found { pins })| {
        let edits = pins.into_iter().map(|(tagged, at)| published(&tagged).map_or_else(Validated::Fail, |written| Validated::Good((at, written)))).collect::<Validated<Vec<_>, _>>();
        edits.map(|edits| (path, text, edits))
    });
    let edits = edits.collect::<Validated<Vec<_>, _>>().ok().map_err(XtaskError::Unbumped)?;
    edits.into_iter().try_for_each(|(path, mut text, mut edits)| {
        edits.retain_mut(|(at, written)| {
            *written = Literal::string(written).to_string();
            text.get(at.clone()) != Some(written.as_str())
        });
        if edits.is_empty() {
            return Ok(());
        }
        edits.sort_by_key(|(at, _)| core::cmp::Reverse(at.start));
        for (at, replacement) in edits {
            text.replace_range(at, &replacement);
        }
        fs_err::write(path, text).map_err(XtaskError::from)
    })
}
