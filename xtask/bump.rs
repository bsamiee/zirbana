use core::ops::Range;
use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

use ignore::WalkBuilder;
use nonempty_collections::NEVec;
use oci_spec::distribution::Reference;
use oci_spec::image::{Arch, Digest, ImageIndex, ImageManifest, Os};
use proc_macro2::Literal;
use serde::{Deserialize, Serialize};
use syn::visit::{self, Visit};
use syn::{Expr, ExprLit, ExprStruct, ExprTuple, Lit, LitStr};
use validated::Validated;
use zirbana_document::{Digests, ImageBuild, Member, Pin, pin};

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
    fn index(reference: &Reference) -> Result<BTreeMap<Self, Digest>, Unbumped> {
        let whole = reference.whole();
        let index: ImageIndex = manifest(&whole)?;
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
                return Err(Unbumped::Platform { reference: whole, platform, matched: PlatformMatch::Ambiguous });
            }
        }
        Ok(indexed)
    }
}

#[derive(Serialize)]
pub(crate) struct MemberImage {
    base: &'static str,
    toolchain: &'static str,
    epoch: u64,
    names: Vec<String>,
    references: Vec<String>,
}

#[derive(Default)]
struct Built {
    repositories: Vec<Reference>,
    platforms: Vec<(Platform, Digests<Range<usize>>)>,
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
        let mut elements = tuple.elems.iter();
        let (Some(stated), Some(Expr::Struct(digests)), None) = (elements.next(), elements.next(), elements.next()) else { return };
        let written = text(stated).map(LitStr::value);
        let platform = written.as_deref().and_then(|written| written.split_once('/')).map(|(os, architecture)| Platform { os: os.to_owned(), architecture: architecture.to_owned() });
        let (manifest, config) = (field(digests, "manifest").and_then(text), field(digests, "config").and_then(text));
        if let (Some(platform), Some(manifest), Some(config)) = (platform, manifest, config) {
            self.platforms.push((platform, Digests { manifest: manifest.span().byte_range(), config: config.span().byte_range() }));
        }
    }
}

#[derive(Default)]
struct Found {
    published: bool,
    pins: Vec<(Reference, Range<usize>)>,
    built: Vec<Built>,
}

impl<'ast> Visit<'ast> for Found {
    fn visit_lit_str(&mut self, literal: &'ast LitStr) {
        if self.published
            && let Some(reference) = pinned(&literal.value())
            && let (Some(tag), Some(_)) = (reference.tag(), reference.digest())
        {
            let tagged = Reference::with_tag(reference.registry().to_owned(), reference.repository().to_owned(), tag.to_owned());
            self.pins.push((tagged, literal.span().byte_range()));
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
    #[error("`{reference}` is no tagged image reference")]
    Untagged { reference: String },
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
    #[error("`{first}` and `{second}` hold different images of {os}/{architecture}", os = platform.os, architecture = platform.architecture)]
    Split { first: String, second: String, platform: Platform },
}

impl From<Unbumped> for NEVec<Unbumped> {
    fn from(value: Unbumped) -> Self { Self::new(value) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn field<'expr>(stated: &'expr ExprStruct, name: &str) -> Option<&'expr Expr> {
    stated.fields.iter().find(|field| matches!(&field.member, syn::Member::Named(ident) if ident == name)).map(|field| &field.expr)
}

fn pinned(written: &str) -> Option<Reference> { written.parse::<Reference>().ok().filter(|reference| reference.tag().is_some()) }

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

pub(crate) fn member_image() -> Result<MemberImage, XtaskError> {
    let Pin::Built(ImageBuild { repositories, base, toolchain, epoch, platforms: _, dockerfile: _ }) = pin(Member::Postgres) else {
        return Err(io::Error::other("PostgreSQL has no member image build").into());
    };
    let registries = repositories.iter().map(|&text| pinned(text).ok_or_else(|| Unbumped::Untagged { reference: text.to_owned() }));
    let registries = registries.collect::<Validated<Vec<_>, _>>().ok().map_err(XtaskError::Unbumped)?;
    let (names, references) = registries.iter().map(|parsed| (format!("{}/{}", parsed.registry(), parsed.repository()), parsed.whole())).unzip();
    Ok(MemberImage { base, toolchain, epoch, names, references })
}

pub(crate) fn bumped(root: &Path, image_index: Option<&Reference>) -> Result<(), XtaskError> {
    if let Some(index) = image_index
        && index.digest().is_none()
    {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "--image-index requires a digest").into());
    }
    let matches_index = |built: &Built, index: &Reference| built.repositories.iter().any(|repository| (repository.registry(), repository.repository()) == (index.registry(), index.repository()));
    let read = |built: &Built| -> Result<Vec<(Range<usize>, String)>, NEVec<Unbumped>> {
        let candidate = image_index.and_then(Reference::digest);
        let listed = |repository: &Reference| -> Result<BTreeMap<Platform, Digests<Digest>>, Unbumped> {
            let indexed = candidate.map(|digest| repository.clone_with_digest(digest.to_owned()));
            let held = Platform::index(indexed.as_ref().unwrap_or(repository))?;
            let wanted = built.platforms.iter().map(|(platform, _)| {
                let digest = held.get(platform).ok_or_else(|| Unbumped::Platform { reference: repository.whole(), platform: platform.clone(), matched: PlatformMatch::Missing })?;
                let at = repository.clone_with_digest(digest.to_string()).whole();
                let image: ImageManifest = manifest(&at)?;
                Ok((platform.clone(), Digests { manifest: digest.clone(), config: image.config().digest().clone() }))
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
        let written = built
            .platforms
            .iter()
            .filter_map(|(platform, spans)| held.get(platform).map(|digests| [(spans.manifest.clone(), digests.manifest.to_string()), (spans.config.clone(), digests.config.to_string())]));
        Ok(written.flatten().collect())
    };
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
            let mut found = Found { published: image_index.is_none(), ..Found::default() };
            found.visit_file(&file);
            (path, text, found)
        })
    });
    let parsed = parsed.collect::<Validated<Vec<_>, _>>().ok().map_err(XtaskError::Unbumped)?;
    if let Some(index) = image_index
        && !parsed.iter().flat_map(|(_, _, found)| &found.built).any(|built| matches_index(built, index))
    {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, format!("no member image uses {}", index.whole())).into());
    }
    let published = |tagged: &Reference| -> Result<String, NEVec<Unbumped>> {
        let tag = tagged.tag().ok_or_else(|| Unbumped::Untagged { reference: tagged.whole() })?;
        let digest = regctl(&["image", "digest"], &tagged.whole())?;
        let locked = Reference::with_tag_and_digest(tagged.registry().to_owned(), tagged.repository().to_owned(), tag.to_owned(), digest);
        let held = Platform::index(&locked)?;
        let absent = [Arch::Amd64, Arch::ARM64]
            .map(|architecture| Platform { os: Os::Linux.to_string(), architecture: architecture.to_string() })
            .into_iter()
            .filter(|platform| !held.contains_key(platform))
            .map(|platform| Unbumped::Platform { reference: locked.whole(), platform, matched: PlatformMatch::Missing });
        NEVec::try_from_vec(absent.collect()).map_or_else(|| Ok(locked.whole()), Err)
    };
    let edits = parsed.into_iter().map(|(path, text, Found { pins, built, published: _ })| {
        let pins = pins.into_iter().map(|(tagged, at)| published(&tagged).map(|written| vec![(at, written)]));
        let builds = built.iter().filter(|built| image_index.is_none_or(|index| matches_index(built, index))).map(&read);
        let edits = pins.chain(builds).map(|edits| edits.map_or_else(Validated::Fail, Validated::Good)).collect::<Validated<Vec<_>, _>>();
        edits.map(|edits| (path, text, edits.into_iter().flatten().collect::<Vec<_>>()))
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
