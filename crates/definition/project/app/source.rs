use core::num::NonZero;
use std::collections::BTreeMap;

use nonempty_collections::NEVec;
use oci_spec::distribution::Reference;
use oci_spec::image::{Digest, DigestAlgorithm};
use schemars::JsonSchema;
use serde::de::{Error, IgnoredAny, MapAccess};
use serde::{Deserialize, Deserializer, Serialize};
use serde_untagged::UntaggedEnumVisitor;
use serde_untagged::de::Map;
use serde_with::{DeserializeFromStr, MapPreventDuplicates, SerializeDisplay, serde_as};

use crate::decoding::Text;
use crate::errors::InvalidValue;
use crate::names::{Folder, VariableName};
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

impl<'de> Deserialize<'de> for Source {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        const EXPECTED: &str = "a source: one key of `node`, `python`, `dotnet`, `rust`, `files`, or `image`";
        let one = |mut source: Map<'_, '_>| {
            let held = match source.next_key::<SourceTag>()?.ok_or_else(|| Error::invalid_length(0, &EXPECTED))? {
                SourceTag::Node => source.next_value().map(Base::Node).map(Self::Base),
                SourceTag::Python => source.next_value().map(Base::Python).map(Self::Base),
                SourceTag::Dotnet => source.next_value().map(Base::Dotnet).map(Self::Base),
                SourceTag::Rust => source.next_value().map(Base::Rust).map(Self::Base),
                SourceTag::Files => source.next_value().map(Self::Files),
                SourceTag::Image => source.next_value().map(Self::Image),
            }?;
            source.next_key::<IgnoredAny>()?.map_or(Ok(held), |IgnoredAny| Err(Error::invalid_length(2, &EXPECTED)))
        };
        UntaggedEnumVisitor::new().expecting(EXPECTED).map(one).deserialize(deserializer)
    }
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

// --- [PROJECTS]

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema, strum::IntoStaticStr)]
#[schemars(description = "Source project built with its language toolchain and package manager.")]
#[serde(rename_all = "lowercase")]
#[strum(serialize_all = "lowercase")]
pub enum Base {
    #[schemars(description = "A package folder of a pnpm workspace.")]
    #[schemars(transform = Annotation::Builder { name: "node", module: "zirbana", positional: vec!["path"] })]
    Node(Package),
    #[schemars(description = "A project folder of a uv workspace.")]
    #[schemars(transform = Annotation::Builder { name: "python", module: "zirbana", positional: vec!["path"] })]
    Python(Package),
    #[schemars(description = "A .NET project file.")]
    #[schemars(transform = Annotation::Builder { name: "dotnet", module: "zirbana", positional: vec!["path"] })]
    Dotnet(Package),
    #[schemars(description = "A crate folder of a Cargo workspace.")]
    #[schemars(transform = Annotation::Builder { name: "rust", module: "zirbana", positional: vec!["path"] })]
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
    pub const fn package(&self) -> &Package {
        match self {
            Self::Node(package) | Self::Python(package) | Self::Dotnet(package) | Self::Rust(Crate { package, .. }) => package,
        }
    }

    #[must_use]
    #[expect(clippy::expect_used, reason = "A folder's parent holds a subset of its normal components, all a folder admits")]
    pub fn folder(&self) -> Folder {
        let Package { path, .. } = self.package();
        match (self, path.parent()) {
            (Self::Dotnet(_), Some(parent)) => Folder::try_new(parent.to_path_buf()).expect("a project file's folder"),
            _ => path.clone(),
        }
    }
}

#[serde_as]
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[schemars(description = "Build settings for a project of the repository.")]
#[serde(deny_unknown_fields)]
pub struct Package {
    #[schemars(description = "Package folder, or a .NET project file, relative to the repository root.")]
    pub path: Folder,
    #[schemars(description = "Custom build command run after installing dependencies. Replaces the default build command.")]
    #[serde_as(as = "Option<Text>")]
    #[serde(default)]
    pub build: Option<NEVec<String>>,
    #[schemars(description = "Cache directories relative to the repository root, preserved between builds.")]
    #[serde(default)]
    pub cache: Vec<Folder>,
    #[schemars(description = "Build environment. Every environment deploys the same build, so state values that differ between them as app settings.")]
    #[serde_as(as = "MapPreventDuplicates<_, Text>")]
    #[serde(default)]
    pub env: BTreeMap<VariableName, String>,
}

#[serde_as]
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[schemars(description = "Build settings for a Rust crate and its executable.")]
#[serde(deny_unknown_fields)]
pub struct Crate {
    #[serde(flatten)]
    pub package: Package,
    #[schemars(description = "Name of the executable to run in the image.")]
    #[serde_as(as = "Option<Text>")]
    #[serde(default)]
    pub bin: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[schemars(description = "Static files served from the repository or from a build output directory.")]
#[serde(deny_unknown_fields)]
pub struct Files {
    #[schemars(description = "Directory to serve, relative to the repository root or the project built by `from`.")]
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

#[derive(Debug, Clone, PartialEq, Eq, DeserializeFromStr, SerializeDisplay, JsonSchema, derive_more::Display)]
#[schemars(with = "String", description = "Repository of an image registry without a tag or digest, such as `ghcr.io/acme/shop`.")]
#[display("{}/{}", _0.registry(), _0.repository())]
pub struct ImageRepository(Reference);

impl AsRef<Reference> for ImageRepository {
    fn as_ref(&self) -> &Reference { &self.0 }
}

impl core::str::FromStr for ImageRepository {
    type Err = InvalidValue;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let bare = !text.contains('@') && text.rsplit('/').next().is_some_and(|name| !name.contains(':'));
        bare.ok_or_else(|| InvalidValue::new("an image repository without a tag, a digest or a credential", text))?;
        referenced(text).map(|(reference, _)| Self(reference))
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
