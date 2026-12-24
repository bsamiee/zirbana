use core::num::NonZero;
use std::collections::BTreeMap;
use std::path::PathBuf;

use nonempty_collections::NEVec;
use oci_spec::distribution::Reference;
use oci_spec::image::{Digest, DigestAlgorithm};
use schemars::JsonSchema;
use serde::de::{Error, MapAccess};
use serde::{Deserialize, Deserializer, Serialize};
use serde_with::{DeserializeAs, DeserializeFromStr, MapPreventDuplicates, SerializeDisplay, TryFromInto, serde_as};

use crate::decoding::{ExternallyTagged, Tagged, Text};
use crate::errors::InvalidValue;
use crate::names::{Folder, Key, VariableName};
use crate::schema::Annotation;

// --- [VALUES] --------------------------------------------------------------------------

pub const SOURCE: &str = "SOURCE";

const IMAGE_DIGEST: &str = "an image by digest: a name, then `@sha256:` and 64 lowercase hexadecimal digits";

pub const SOURCE_DATE_EPOCH: &str = "SOURCE_DATE_EPOCH";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
#[schemars(description = "Application source to build, static files to serve, or an existing container image.")]
#[serde(rename_all = "lowercase")]
pub enum Source {
    #[schemars(description = "Static files served directly or produced by an app build.")]
    #[schemars(transform = Annotation::Builder { name: "files", module: "zirbana", positional: vec!["folder", "from"] })]
    Files(Files),
    #[schemars(description = "Existing container image pinned by digest.")]
    #[schemars(transform = Annotation::Builder { name: "image", module: "zirbana", positional: vec!["reference"] })]
    Image(Image),
    #[schemars(description = "Source project built with a supported toolchain.")]
    #[serde(untagged)]
    Base(Base),
}

impl<'de> Tagged<'de> for Source {
    const EXPECTED: &'static str = "a source: one key of `node`, `python`, `dotnet`, `rust`, `files`, or `image`";

    fn entries<A>(mut map: A) -> Result<Self, A::Error>
    where A: MapAccess<'de> {
        match map.next_key::<SourceTag>()?.ok_or_else(|| A::Error::invalid_length(0, &Self::EXPECTED))? {
            SourceTag::Node => map.next_value().map(Base::Node).map(Self::Base),
            SourceTag::Python => map.next_value().map(Base::Python).map(Self::Base),
            SourceTag::Dotnet => map.next_value().map(Base::Dotnet).map(Self::Base),
            SourceTag::Rust => map.next_value().map(Base::Rust).map(Self::Base),
            SourceTag::Files => map.next_value().map(Self::Files),
            SourceTag::Image => map.next_value().map(Self::Image),
        }
    }
}

impl<'de> Deserialize<'de> for Source {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> { ExternallyTagged::<Self>::deserialize_as(deserializer) }
}

impl Source {
    #[must_use]
    pub const fn default_port(&self) -> Option<NonZero<u16>> {
        match self {
            Self::Files(_) => NonZero::new(8787),
            Self::Base(_) | Self::Image(_) => None,
        }
    }

    #[must_use]
    pub const fn base(&self) -> Option<&Base> {
        match self {
            Self::Base(base) | Self::Files(Files { from: Some(base), .. }) => Some(base),
            Self::Files(Files { from: None, .. }) | Self::Image(_) => None,
        }
    }

    #[must_use]
    pub fn folder(&self) -> Option<Folder> {
        match self {
            Self::Files(Files { folder, from: None }) => Some(folder.clone()),
            Self::Base(base) | Self::Files(Files { from: Some(base), .. }) => Some(base.folder()),
            Self::Image(_) => None,
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase", variant_identifier)]
enum SourceTag {
    Node,
    Python,
    Dotnet,
    Rust,
    Files,
    Image,
}

// --- [PROJECTS]

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema, strum::IntoStaticStr)]
#[schemars(description = "Source project built with its language toolchain and package manager.")]
#[serde(rename_all = "lowercase")]
#[strum(serialize_all = "lowercase")]
pub enum Base {
    #[schemars(description = "A package folder of a pnpm workspace.")]
    #[schemars(transform = Annotation::Builder { name: "node", module: "zirbana", positional: vec!["folder"] })]
    Node(Package),
    #[schemars(description = "A project folder of a uv workspace.")]
    #[schemars(transform = Annotation::Builder { name: "python", module: "zirbana", positional: vec!["folder"] })]
    Python(Package),
    #[schemars(description = "A .NET project file.")]
    #[schemars(transform = Annotation::Builder { name: "dotnet", module: "zirbana", positional: vec!["project"] })]
    Dotnet(Dotnet),
    #[schemars(description = "A crate folder of a Cargo workspace.")]
    #[schemars(transform = Annotation::Builder { name: "rust", module: "zirbana", positional: vec!["folder"] })]
    Rust(Crate),
}

impl Base {
    #[must_use]
    pub fn default_entry(&self) -> Option<NEVec<String>> {
        match self {
            Self::Node(_) => Some(NEVec::from(("npm".to_owned(), vec!["start".to_owned()]))),
            Self::Rust(source) => source.bin.as_deref().filter(|binary| !binary.is_empty()).map(|binary| NEVec::new(binary.to_owned())),
            Self::Python(_) | Self::Dotnet(_) => None,
        }
    }

    #[must_use]
    pub const fn environment(&self) -> &BTreeMap<VariableName, Key> {
        match self {
            Self::Node(Package { env, .. }) | Self::Python(Package { env, .. }) | Self::Dotnet(Dotnet { env, .. }) | Self::Rust(Crate { env, .. }) => env,
        }
    }

    #[must_use]
    #[expect(clippy::expect_used, reason = "A folder's parent holds a subset of its normal components, all a folder admits")]
    pub fn folder(&self) -> Folder {
        match self {
            Self::Node(Package { folder, .. }) | Self::Python(Package { folder, .. }) | Self::Rust(Crate { folder, .. }) => folder.clone(),
            Self::Dotnet(Dotnet { project, .. }) => match project.parent() {
                Some(parent) => Folder::try_new(parent.to_path_buf()).expect("a project file's folder"),
                None => project.clone(),
            },
        }
    }
}

#[serde_as]
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[schemars(description = "Build settings for a package in a Node.js or Python workspace.")]
#[serde(deny_unknown_fields)]
pub struct Package {
    #[schemars(description = "Package directory relative to the repository root.")]
    #[serde_as(deserialize_as = "TryFromInto<PathBuf>")]
    pub folder: Folder,
    #[schemars(description = "Custom build command run after installing workspace dependencies. Replaces the default build command.")]
    #[schemars(with = "Option<Vec<String>>", length(min = 1))]
    #[serde_as(deserialize_as = "Option<Text>")]
    pub build: Option<NEVec<String>>,
    #[schemars(description = "Cache directories relative to the repository root, preserved between builds.")]
    #[serde_as(deserialize_as = "Vec<TryFromInto<PathBuf>>")]
    #[serde(default)]
    pub cache: Vec<Folder>,
    #[schemars(description = "Build environment variables mapped to plain app settings by setting key.")]
    #[serde_as(deserialize_as = "MapPreventDuplicates<_, _>")]
    #[serde(default)]
    #[schemars(with = "BTreeMap<String, String>", transform = Annotation::Key { field: "settings", tag: None })]
    pub env: BTreeMap<VariableName, Key>,
}

#[serde_as]
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[schemars(description = "Build settings for a .NET project.")]
#[serde(deny_unknown_fields)]
pub struct Dotnet {
    #[schemars(description = "Project file path relative to the repository root.")]
    #[serde_as(deserialize_as = "TryFromInto<PathBuf>")]
    pub project: Folder,
    #[schemars(description = "Custom build command run after restore. Replaces `dotnet publish`.")]
    #[schemars(with = "Option<Vec<String>>", length(min = 1))]
    #[serde_as(deserialize_as = "Option<Text>")]
    pub build: Option<NEVec<String>>,
    #[schemars(description = "Cache directories relative to the repository root, preserved between builds.")]
    #[serde_as(deserialize_as = "Vec<TryFromInto<PathBuf>>")]
    #[serde(default)]
    pub cache: Vec<Folder>,
    #[schemars(description = "Build environment variables mapped to plain app settings by setting key.")]
    #[serde_as(deserialize_as = "MapPreventDuplicates<_, _>")]
    #[serde(default)]
    #[schemars(with = "BTreeMap<String, String>", transform = Annotation::Key { field: "settings", tag: None })]
    pub env: BTreeMap<VariableName, Key>,
}

#[serde_as]
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[schemars(description = "Build settings for a Rust crate and its executable.")]
#[serde(deny_unknown_fields)]
pub struct Crate {
    #[schemars(description = "Crate directory relative to the repository root.")]
    #[serde_as(deserialize_as = "TryFromInto<PathBuf>")]
    pub folder: Folder,
    #[schemars(description = "Name of the executable to run in the image.")]
    #[serde_as(deserialize_as = "Option<Text>")]
    pub bin: Option<String>,
    #[schemars(description = "Custom build command run after fetching dependencies. Replaces the default binary build.")]
    #[schemars(with = "Option<Vec<String>>", length(min = 1))]
    #[serde_as(deserialize_as = "Option<Text>")]
    pub build: Option<NEVec<String>>,
    #[schemars(description = "Cache directories relative to the repository root, preserved between builds.")]
    #[serde_as(deserialize_as = "Vec<TryFromInto<PathBuf>>")]
    #[serde(default)]
    pub cache: Vec<Folder>,
    #[schemars(description = "Build environment variables mapped to plain app settings by setting key.")]
    #[serde_as(deserialize_as = "MapPreventDuplicates<_, _>")]
    #[serde(default)]
    #[schemars(with = "BTreeMap<String, String>", transform = Annotation::Key { field: "settings", tag: None })]
    pub env: BTreeMap<VariableName, Key>,
}

#[serde_as]
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[schemars(description = "Static files served from the repository or from a build output directory.")]
#[serde(deny_unknown_fields)]
pub struct Files {
    #[schemars(description = "Directory to serve, relative to the repository root or the project built by `from`.")]
    #[serde_as(deserialize_as = "TryFromInto<PathBuf>")]
    pub folder: Folder,
    #[schemars(description = "Source project that builds the files to serve.")]
    pub from: Option<Base>,
}

// --- [IMAGES]

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[schemars(description = "Prebuilt container image.")]
#[serde(deny_unknown_fields)]
pub struct Image {
    #[schemars(description = "Container image reference pinned by digest.")]
    #[schemars(with = "String")]
    #[serde(rename = "reference")]
    pin: ImageDigest,
}

impl Image {
    #[must_use]
    pub const fn reference(&self) -> &Reference { &self.pin.reference }
}

impl core::str::FromStr for Image {
    type Err = InvalidValue;

    fn from_str(text: &str) -> Result<Self, Self::Err> { text.parse().map(|pin| Self { pin }) }
}

impl TryFrom<Reference> for Image {
    type Error = InvalidValue;

    fn try_from(reference: Reference) -> Result<Self, Self::Error> {
        let found = reference.whole();
        found.parse().map_err(|_| InvalidValue::new(IMAGE_DIGEST, found))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, DeserializeFromStr, SerializeDisplay, derive_more::Display)]
#[display("{reference}")]
pub struct ImageDigest {
    pub reference: Reference,
    pub digest: Digest,
}

impl core::str::FromStr for ImageDigest {
    type Err = InvalidValue;

    fn from_str(image: &str) -> Result<Self, Self::Err> {
        let (reference, digest) = referenced(image)?;
        let digest = digest.filter(|digest| *digest.algorithm() == DigestAlgorithm::Sha256).ok_or_else(|| InvalidValue::new(IMAGE_DIGEST, image))?;
        Ok(Self { reference, digest })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn referenced(text: &str) -> Result<(Reference, Option<Digest>), InvalidValue> {
    let invalid = || {
        InvalidValue::new(
            "an image reference: an optional registry host, then a repository of lowercase components joined by `/`, then an optional `:<tag>` and an optional `@<algorithm>:<digest>`",
            text,
        )
    };
    let reference = text.parse::<Reference>().ok().filter(|reference| valid_port(reference.registry()) && !reference.repository().bytes().any(|byte| byte.is_ascii_uppercase())).ok_or_else(invalid)?;
    let digest = reference.digest().map(str::parse).transpose().map_err(|_| invalid())?;
    Ok((reference, digest))
}

pub(crate) fn valid_port(host: &str) -> bool { host.ends_with(']') || host.rsplit_once(':').is_none_or(|(_, port)| !port.starts_with('0') && port.parse::<NonZero<u16>>().is_ok()) }
