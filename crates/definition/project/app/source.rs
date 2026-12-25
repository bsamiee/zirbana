use core::num::NonZero;
use core::str::FromStr;
use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::path::{Component, PathBuf};

use nonempty_collections::{NEVec, nev};
use oci_spec::distribution::Reference;
use oci_spec::image::{Digest, DigestAlgorithm};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_with::{DeserializeFromStr, SerializeDisplay};

use crate::decoding::variables;
use crate::errors::{InvalidValue, Refusal, Site};
use crate::names::{Folder, VariableName, text};
use crate::schema::{builder, record};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema, derive_more::From)]
#[schemars(!from, description = "Application source to build, static files to serve, or an existing container image.")]
#[serde(rename_all = "lowercase", from = "Tagged")]
pub enum Source {
    #[schemars(description = "Static files served directly or produced by an app build.", transform = builder(&["folder", "from"]))]
    Files(Files),
    #[schemars(description = "Existing container image pinned by digest.", transform = builder(&["reference"]))]
    Image(Image),
    #[schemars(description = "Source project built with a supported toolchain.")]
    #[serde(untagged)]
    Base(Base),
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum Tagged {
    Node(NodePackage),
    Python(Package),
    Dotnet(Package),
    Rust(Crate),
    Files(Files),
    Image(Image),
}

impl From<Tagged> for Source {
    fn from(value: Tagged) -> Self {
        match value {
            Tagged::Node(package) => Self::Base(Base::Node(package)),
            Tagged::Python(package) => Self::Base(Base::Python(package)),
            Tagged::Dotnet(package) => Self::Base(Base::Dotnet(package)),
            Tagged::Rust(package) => Self::Base(Base::Rust(package)),
            Tagged::Files(files) => Self::Files(files),
            Tagged::Image(image) => Self::Image(image),
        }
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

    pub(crate) const fn is_javascript(&self) -> bool { matches!(self, Self::Files(_) | Self::Base(Base::Node(_))) }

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

    pub(crate) fn check(&self, at: &Site) -> Vec<Refusal> {
        let at = if matches!(self, Self::Files(_)) { at.keys(&["files", "from"]) } else { at.clone() };
        self.base().map_or_default(|base| base.check(&at.key(<&str>::from(base))))
    }
}

// --- [PROJECTS]

#[record(strum::IntoStaticStr)]
#[schemars(description = "Source project built with its language toolchain and package manager.")]
#[strum(serialize_all = "lowercase")]
pub enum Base {
    #[schemars(description = "A package folder of a Node project locked by pnpm, npm, Yarn or Bun. A process without an `entry` runs `npm start`.", transform = builder(&["path"]))]
    Node(NodePackage),
    #[schemars(description = "A project folder of a uv workspace. Each process states its `entry`.", transform = builder(&["path"]))]
    Python(Package),
    #[schemars(description = "A .NET project file. A process without an `entry` runs the executable named after the file, unless `build` replaces the build.", transform = builder(&["path"]))]
    Dotnet(Package),
    #[schemars(description = "A crate folder of a Cargo workspace. A process without an `entry` runs `bin`, unless `build` replaces the build.", transform = builder(&["path"]))]
    Rust(Crate),
}

impl Base {
    #[must_use]
    pub fn default_entry(&self) -> Option<NEVec<String>> {
        match self {
            Self::Node(_) => Some(nev!["npm".to_owned(), "start".to_owned()]),
            Self::Dotnet(Package { path, build: None, .. }) => Some(nev![format!("./{}", path.file_stem()?.display())]),
            Self::Rust(Crate { bin: Some(bin), package: Package { build: None, .. } }) => Some(nev![bin.to_string()]),
            Self::Python(_) | Self::Dotnet(_) | Self::Rust(_) => None,
        }
    }

    #[must_use]
    pub const fn package(&self) -> &Package {
        match self {
            Self::Node(NodePackage { package, .. }) | Self::Python(package) | Self::Dotnet(package) | Self::Rust(Crate { package, .. }) => package,
        }
    }

    #[must_use]
    pub fn folder(&self) -> Folder {
        let Package { path, .. } = self.package();
        match self {
            Self::Dotnet(_) => path.parent().unwrap_or_else(|| path.clone()),
            Self::Node(_) | Self::Python(_) | Self::Rust(_) => path.clone(),
        }
    }

    fn check(&self, root: &Site) -> Vec<Refusal> {
        const ENGINE: [&str; 4] = ["BUILDPLATFORM", "SOURCE_DATE_EPOCH", "TARGETARCH", "TARGETPLATFORM"];
        let Package { path, cache, env, secrets, .. } = self.package();
        let source = plain(&self.folder());

        let is_project = path.extension().and_then(OsStr::to_str).is_some_and(|extension| extension.ends_with("proj"));
        let unbuildable = matches!(self, Self::Dotnet(_)) && !is_project;
        let unbuildable = unbuildable.then(|| root.key("path").refuse(format!("`{path}` is not a project file, such as `api/Api.csproj`")));
        let hiding = root.rows("cache", cache).filter(|(_, kept)| source.starts_with(plain(kept)));
        let hiding = hiding.map(|(at, kept)| at.refuse(format!("a cache at `{kept}` hides the source at `{path}`. Name a folder the build writes")));
        let owned = env.keys().map(|name| (root.key("env").key(name), name)).chain(root.rows("secrets", secrets)).filter(|(_, name)| ENGINE.contains(&name.as_ref()));
        let owned = owned.map(|(at, name)| at.refuse(format!("the engine sets `{name}` in every build")));
        let public = root.rows("secrets", secrets).filter(|(_, name)| env.contains_key(*name));
        let public = public.map(|(at, name)| at.refuse(format!("`env` gives `{name}` a value that every reader of the definition sees. Remove it there")));
        unbuildable.into_iter().chain(hiding).chain(owned).chain(public).collect()
    }
}

#[record]
#[schemars(description = "Build settings for a project of the repository.")]
pub struct Package {
    #[schemars(description = "Path of the project relative to the repository root.")]
    pub path: Folder,
    #[schemars(description = "Custom build command run after installing dependencies. Replaces the default build command.", with = "Option<Vec<String>>", length(min = 1))]
    pub build: Option<NEVec<String>> = None,
    #[schemars(description = "Cache directories relative to the repository root, preserved between builds.")]
    pub cache: Vec<Folder> = Vec::new(),
    #[schemars(description = "Build environment. Every environment deploys the same build, so state values that differ between them as app settings.")]
    #[serde(deserialize_with = "variables")]
    pub env: BTreeMap<VariableName, String> = BTreeMap::new(),
    #[schemars(description = "Names of variables that hold secrets, such as the token of a private package registry. Every build step reads them, and the engine takes their values from \
        where it reads app secrets.")]
    pub secrets: Vec<VariableName> = Vec::new(),
}

#[record]
#[schemars(description = "Build settings for a Node package.")]
pub struct NodePackage {
    #[serde(flatten)]
    pub package: Package,
    #[schemars(description = "Install the dependencies of a pnpm workspace's root too, for a build that runs tools declared there. npm, Yarn and Bun always install them.")]
    pub include_workspace_root: bool = false,
}

#[record]
#[schemars(description = "Build settings for a Rust crate and its executable.")]
pub struct Crate {
    #[serde(flatten)]
    pub package: Package,
    #[schemars(description = "Cargo binary to build, and to run in a process without an `entry`. Omit to build every binary of the crate.")]
    pub bin: Option<BinaryName> = None,
}

text! {
    BinaryName(named "a Cargo binary, such as `worker`: ASCII letters, digits, `_` and `-`, with no `-` first", "[A-Za-z0-9_][A-Za-z0-9_-]*");
}

#[record]
#[schemars(description = "Static files served from the repository or from a build output directory.")]
pub struct Files {
    #[schemars(description = "Directory to serve, relative to the repository root or the project built by `from`.")]
    pub folder: Folder,
    #[schemars(description = "Source project that builds the files to serve.")]
    pub from: Option<Base> = None,
}

macro_rules! located {
    ($($name:ident($field:ident)),+) => {$(
        impl FromStr for $name {
            type Err = InvalidValue;

            fn from_str(text: &str) -> Result<Self, Self::Err> { Ok(Self { $field: text.parse()?, .. }) }
        }
    )+};
}

located!(Package(path), NodePackage(package), Crate(package), Files(folder));

// --- [IMAGES]

#[record(derive_more::From, derive_more::FromStr)]
#[schemars(description = "Prebuilt container image.")]
pub struct Image {
    #[schemars(description = "Container image reference pinned by digest.", with = "String")]
    pub reference: ImageDigest,
}

#[derive(Debug, Clone, PartialEq, Eq, DeserializeFromStr, SerializeDisplay, derive_more::Display)]
#[display("{reference}")]
pub struct ImageDigest {
    pub reference: Reference,
    pub digest: Digest,
}

impl FromStr for ImageDigest {
    type Err = InvalidValue;

    fn from_str(image: &str) -> Result<Self, Self::Err> {
        let pinned = referenced(image).ok().and_then(|(reference, digest)| Some(Self { reference, digest: digest.filter(|digest| *digest.algorithm() == DigestAlgorithm::Sha256)? }));
        pinned.ok_or_else(|| InvalidValue::withheld("an image by digest: a name, then `@sha256:` and 64 lowercase hexadecimal digits"))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, DeserializeFromStr, SerializeDisplay, JsonSchema, derive_more::AsRef, derive_more::Display)]
#[schemars(with = "String", description = "Repository of an image registry without a tag or digest, such as `ghcr.io/acme/shop`.")]
#[display("{}/{}", _0.registry(), _0.repository())]
pub struct ImageRepository(Reference);

impl FromStr for ImageRepository {
    type Err = InvalidValue;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let is_bare = !text.contains('@') && text.rsplit_once('/').is_some_and(|(_, name)| !name.contains(':'));
        let named = referenced(text).ok().filter(|_| is_bare).map(|(reference, _)| Self(reference));
        named.ok_or_else(|| InvalidValue::withheld("an image repository, such as `ghcr.io/acme/shop`: a registry and a lowercase path, with no tag, digest or credential"))
    }
}

text! {
    RegistryHost(withheld "a registry host as an image names it, such as `registry.internal:5000`: in lowercase, with a dot or a port, and with no scheme, path or credential")
        where |host: &str| host == host.to_ascii_lowercase() && referenced(&format!("{host}/image")).is_ok_and(|(reference, _)| reference.registry() == host);
    RootCertificate(
        withheld "the content of a PEM file with certificates, which starts with `-----BEGIN CERTIFICATE-----`",
        r"(?:\s*-----BEGIN CERTIFICATE-----[A-Za-z0-9+/=\s]+-----END CERTIFICATE-----)+\s*"
    );
}

#[record]
#[schemars(description = "How the engine and the Docker of each machine connect to an image registry.")]
pub enum RegistryConnection {
    #[schemars(description = "Unencrypted HTTP, which also sends the registry's credential in the clear.")]
    Http,
    #[schemars(description = "HTTPS with a certificate of the authority in this PEM file, stated by its content.")]
    Authority(RootCertificate),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn plain(folder: &Folder) -> PathBuf { folder.components().filter(|&part| part != Component::CurDir).collect() }

pub(crate) fn referenced(text: &str) -> Result<(Reference, Option<Digest>), InvalidValue> {
    let read = || {
        let reference = text.parse::<Reference>().ok()?;
        let digest = reference.digest().map(str::parse::<Digest>).transpose().ok()?;
        let is_reachable = reference.registry().rsplit_once(':').is_none_or(|(_, port)| !port.starts_with('0') && port.parse::<NonZero<u16>>().is_ok());
        let is_lowercase = !reference.repository().bytes().any(|byte| byte.is_ascii_uppercase());
        (is_reachable && is_lowercase).then_some((reference, digest))
    };
    read().ok_or_else(|| InvalidValue::withheld("an image with its name in lowercase, such as `ghcr.io/acme/shop:1.2` or `nginx@sha256:<64 hexadecimal digits>`"))
}
