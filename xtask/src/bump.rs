use core::ops::Range;
use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

use ignore::WalkBuilder;
use nonempty_collections::NEVec;
use oci_spec::distribution::{ParseError, Reference};
use proc_macro2::Literal;
use serde::Deserialize;
use syn::visit::{self, Visit};
use syn::{Expr, ExprLit, ExprStruct, ExprTuple, Lit, LitStr, Member};
use validated::Validated;

use crate::XtaskError;

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Deserialize)]
pub struct Platform<T = String> {
    pub os: T,
    pub architecture: T,
}

#[derive(Deserialize)]
struct Index {
    #[serde(default)]
    manifests: Vec<Entry>,
}

#[derive(Deserialize)]
struct Entry {
    digest: String,
    platform: Option<Platform>,
}

#[derive(Deserialize)]
struct Manifest {
    config: Descriptor,
}

#[derive(Deserialize)]
struct Descriptor {
    digest: String,
}

#[derive(Default)]
struct Built {
    repositories: Vec<Reference>,
    platforms: Vec<(Platform, Range<usize>, Range<usize>)>,
}

impl<'ast> Visit<'ast> for Built {
    fn visit_lit_str(&mut self, literal: &'ast LitStr) { self.repositories.extend(pinned(&literal.value()).filter(|reference| reference.digest().is_none())); }

    fn visit_expr_tuple(&mut self, tuple: &'ast ExprTuple) {
        const fn text(expr: &Expr) -> Option<&LitStr> {
            match expr {
                Expr::Lit(ExprLit { attrs: _, lit: Lit::Str(literal) }) => Some(literal),
                _ => None,
            }
        }
        let [stated, Expr::Struct(digests)] = tuple.elems.iter().collect::<Vec<_>>()[..] else { return };
        let written = text(stated).map(LitStr::value);
        let platform = written.as_deref().and_then(|written| written.split_once('/')).map(|(os, architecture)| Platform { os: os.to_owned(), architecture: architecture.to_owned() });
        let (manifest, config) = (field(digests, "manifest").and_then(text), field(digests, "config").and_then(text));
        if let (Some(platform), Some(manifest), Some(config)) = (platform, manifest, config) {
            self.platforms.push((platform, manifest.span().byte_range(), config.span().byte_range()));
        }
    }
}

#[derive(Default)]
struct Found {
    pins: Vec<(Reference, String, Range<usize>)>,
    built: Vec<Built>,
}

impl<'ast> Visit<'ast> for Found {
    fn visit_lit_str(&mut self, literal: &'ast LitStr) {
        if let Some(reference) = pinned(&literal.value())
            && let (Some(tag), Some(_)) = (reference.tag(), reference.digest())
        {
            let tagged = Reference::with_tag(reference.registry().to_owned(), reference.repository().to_owned(), tag.to_owned());
            self.pins.push((tagged, tag.to_owned(), literal.span().byte_range()));
        }
    }

    fn visit_expr_struct(&mut self, stated: &'ast ExprStruct) {
        let listed = stated.path.is_ident("ImageBuild").then(|| (field(stated, "repositories"), field(stated, "platforms")));
        if let Some((Some(repositories), Some(platforms))) = listed {
            let mut built = Built::default();
            built.visit_expr(repositories);
            built.visit_expr(platforms);
            self.built.push(built);
        }
        visit::visit_expr_struct(self, stated);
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
    #[error("`{reference}` holds no image of {os}/{architecture}", os = platform.os, architecture = platform.architecture)]
    Unplatformed { reference: String, platform: Platform },
    #[error("`{first}` and `{second}` hold different images of {os}/{architecture}", os = platform.os, architecture = platform.architecture)]
    Split { first: String, second: String, platform: Platform },
}

impl From<Unbumped> for NEVec<Unbumped> {
    fn from(value: Unbumped) -> Self { Self::new(value) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn field<'expr>(stated: &'expr ExprStruct, name: &str) -> Option<&'expr Expr> {
    stated.fields.iter().find(|field| matches!(&field.member, Member::Named(ident) if ident == name)).map(|field| &field.expr)
}

fn pinned(written: &str) -> Option<Reference> {
    match written.parse::<Reference>() {
        Ok(reference) if reference.tag().is_some() => Some(reference),
        Ok(_)
        | Err(
            ParseError::DigestInvalidFormat
            | ParseError::DigestInvalidLength
            | ParseError::DigestUnsupported
            | ParseError::NameContainsUppercase
            | ParseError::NameEmpty
            | ParseError::NameTooLong
            | ParseError::ReferenceInvalidFormat
            | ParseError::TagInvalidFormat,
        ) => None,
    }
}

pub(crate) fn bumped(root: &Path) -> Result<(), XtaskError> {
    fn decoded<T>(text: &str, reference: &str) -> Result<T, Unbumped>
    where T: for<'de> Deserialize<'de> {
        serde_path_to_error::deserialize(&mut serde_json::Deserializer::from_str(text)).map_err(|source| Unbumped::Undecoded { reference: reference.to_owned(), source })
    }
    const PLATFORMS: [Platform<&str>; 2] = [Platform { os: "linux", architecture: "amd64" }, Platform { os: "linux", architecture: "arm64" }];
    let regctl = |arguments: &[&str], reference: &str| -> Result<String, Unbumped> {
        let output = Command::new("regctl").args(arguments).arg(reference).output().map_err(|source| Unbumped::Started { reference: reference.to_owned(), source })?;
        let printed = |bytes: Vec<u8>| String::from_utf8_lossy(&bytes).trim().to_owned();
        if output.status.success() {
            return Ok(printed(output.stdout));
        }
        Err(Unbumped::Answered { reference: reference.to_owned(), printed: printed(output.stderr) })
    };
    let platforms = |tagged: &Reference| -> Result<BTreeMap<Platform, String>, Unbumped> {
        let whole = tagged.whole();
        let Index { manifests } = decoded(&regctl(&["manifest", "get", "--format", "raw-body"], &whole)?, &whole)?;
        Ok(manifests.into_iter().filter_map(|Entry { digest, platform }| platform.map(|platform| (platform, digest))).collect())
    };
    let published = |tagged: &Reference, tag: &str| -> Result<String, NEVec<Unbumped>> {
        let held = platforms(tagged)?;
        let wanted = PLATFORMS.iter().map(|Platform { os, architecture }| Platform { os: (*os).to_owned(), architecture: (*architecture).to_owned() });
        let absent = wanted.filter(|platform| !held.contains_key(platform)).map(|platform| Unbumped::Unplatformed { reference: tagged.whole(), platform });
        NEVec::try_from_vec(absent.collect()).map_or(Ok(()), Err)?;
        let digest = regctl(&["image", "digest"], &tagged.whole())?;
        Ok(Reference::with_tag_and_digest(tagged.registry().to_owned(), tagged.repository().to_owned(), tag.to_owned(), digest).whole())
    };
    let read = |built: &Built| -> Result<Vec<(Range<usize>, String)>, NEVec<Unbumped>> {
        let listed = |repository: &Reference| -> Result<BTreeMap<Platform, (String, String)>, Unbumped> {
            let held = platforms(repository)?;
            let wanted = built.platforms.iter().map(|(platform, _, _)| {
                let digest = held.get(platform).ok_or_else(|| Unbumped::Unplatformed { reference: repository.whole(), platform: platform.clone() })?;
                let at = repository.clone_with_digest(digest.clone()).whole();
                let Manifest { config: Descriptor { digest: config } } = decoded(&regctl(&["manifest", "get", "--format", "raw-body"], &at)?, &at)?;
                Ok((platform.clone(), (digest.clone(), config)))
            });
            wanted.collect()
        };
        let indexes = built.repositories.iter().map(|repository| listed(repository).map(|held| (repository.whole(), held))).collect::<Validated<Vec<_>, Unbumped>>().ok()?;
        let [(first, held), rest @ ..] = &indexes else { return Ok(Vec::new()) };
        let split = rest.iter().flat_map(|(second, other)| {
            let differing = held.iter().filter(move |(platform, digests)| other.get(*platform) != Some(*digests));
            differing.map(move |(platform, _)| Unbumped::Split { first: first.clone(), second: second.clone(), platform: platform.clone() })
        });
        NEVec::try_from_vec(split.collect()).map_or(Ok(()), Err)?;
        let written =
            built.platforms.iter().filter_map(|(platform, manifest, config)| held.get(platform).map(|(digest, configured)| [(manifest.clone(), digest.clone()), (config.clone(), configured.clone())]));
        Ok(written.flatten().collect())
    };
    let walked = WalkBuilder::new(root.join("crates")).standard_filters(false).filter_entry(|entry| entry.file_name() != "tests").build();
    let sources = walked.filter_map(|entry| match entry {
        Ok(entry) if entry.path().extension().is_some_and(|extension| extension == "rs") => Some(Ok(entry.into_path())),
        Ok(_) => None,
        Err(source) => Some(Err(source)),
    });
    let sources = sources.collect::<Result<Vec<_>, _>>()?;
    let files = sources.into_iter().map(|path| fs_err::read_to_string(&path).map(|text| (path, text))).collect::<io::Result<Vec<_>>>()?;
    let parsed = files.into_iter().map(|(path, text)| match syn::parse_file(&text) {
        Ok(file) => {
            let mut found = Found::default();
            found.visit_file(&file);
            Validated::Good((path, text, found))
        }
        Err(source) => Validated::Fail(NEVec::new(Unbumped::Source { path, source })),
    });
    let parsed = parsed.collect::<Validated<Vec<_>, _>>().ok().map_err(XtaskError::Unbumped)?;
    let edits = parsed.into_iter().map(|(path, text, Found { pins, built })| {
        let pins = pins.iter().map(|(tagged, tag, at)| published(tagged, tag).map(|written| vec![(at.clone(), written)]));
        let edits = pins.chain(built.iter().map(&read)).map(|edits| edits.map_or_else(Validated::Fail, Validated::Good)).collect::<Validated<Vec<_>, _>>();
        edits.map(|edits| (path, text, edits.into_iter().flatten().collect::<Vec<_>>()))
    });
    let edits = edits.collect::<Validated<Vec<_>, _>>().ok().map_err(XtaskError::Unbumped)?;
    edits.into_iter().filter(|(_, _, edits)| !edits.is_empty()).try_for_each(|(path, mut text, mut edits)| {
        edits.sort_by_key(|(at, _)| core::cmp::Reverse(at.start));
        for (at, written) in edits {
            text.replace_range(at, &Literal::string(&written).to_string());
        }
        fs_err::write(path, text).map_err(XtaskError::from)
    })
}
