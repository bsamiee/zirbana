use core::{iter, num::NonZero, str::FromStr};
use std::{collections::BTreeMap, ffi::OsStr, path::Path};

use nonempty_collections::{NEVec, nev};
use oci_spec::distribution::Reference;
use oci_spec::image::{Digest, DigestAlgorithm};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_with::{DeserializeFromStr, SerializeDisplay};

use crate::decoding::variables;
use crate::errors::{InvalidValue, Refusal, Site};
use crate::names::{Folder, text};
use crate::schema::{Annotation, builder, record};
use crate::values::ProgramEnvironment;
use crate::volume::MountPath;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema, derive_more::From)]
#[schemars(!from, description = "Application source to build, static files to serve, or an existing container image.")]
#[serde(rename_all = "lowercase", from = "Tagged")]
pub enum Source {
    #[schemars(description = "Static files served directly or produced by an app build.", transform = builder(&["folder", "from"]))]
    Files(Files),
    #[schemars(description = "Build an existing Dockerfile. A process without an `entry` runs the image command.", transform = builder(&["path"]))]
    Dockerfile(Dockerfile),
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
    Dockerfile(Dockerfile),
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
            Tagged::Dockerfile(dockerfile) => Self::Dockerfile(dockerfile),
            Tagged::Image(image) => Self::Image(image),
        }
    }
}

impl Source {
    #[must_use]
    pub const fn default_port(&self) -> Option<NonZero<u16>> {
        match self {
            Self::Files(_) => NonZero::new(8787),
            Self::Base(_) | Self::Dockerfile(_) | Self::Image(_) => None,
        }
    }

    pub(crate) const fn is_javascript(&self) -> bool { matches!(self, Self::Files(_) | Self::Base(Base::Node(_))) }

    #[must_use]
    pub const fn base(&self) -> Option<&Base> {
        match self {
            Self::Base(base) | Self::Files(Files { from: Some(base), .. }) => Some(base),
            Self::Files(Files { from: None, .. }) | Self::Dockerfile(_) | Self::Image(_) => None,
        }
    }

    #[must_use]
    pub fn folder(&self) -> Option<Folder> {
        match self {
            Self::Files(Files { folder, from: None }) => Some(folder.clone()),
            Self::Base(base) | Self::Files(Files { from: Some(base), .. }) => Some(base.folder()),
            Self::Dockerfile(source) => source.context.clone().or_else(|| source.path.parent()),
            Self::Image(_) => None,
        }
    }

    fn project(&self, at: &Site) -> Option<(Site, &Base)> {
        let at = if matches!(self, Self::Files(_)) { at.keys(&["files", "from"]) } else { at.clone() };
        self.base().map(|base| (at.key(<&str>::from(base)), base))
    }

    pub(crate) fn build_values(&self, at: &Site) -> Option<(Site, &ProgramEnvironment, &ProgramEnvironment)> {
        match self {
            Self::Dockerfile(Dockerfile { env, secrets, .. }) => Some((at.key("dockerfile"), env, secrets)),
            source => source.project(at).map(|(at, base)| (at, &base.package().env, &base.package().secrets)),
        }
    }

    pub(crate) fn check(&self, at: &Site) -> Vec<Refusal> {
        let own = match self {
            Self::Dockerfile(source) => source.check(&at.key("dockerfile")),
            source => source.project(at).map_or_default(|(at, base)| base.check(&at)),
        };
        own.into_iter().chain(self.build_values(at).map_or_default(|(at, env, secrets)| check_build_values(&at, env, secrets))).collect()
    }
}

// --- [PROJECTS]

#[record(strum::IntoStaticStr)]
#[schemars(description = "Source project built with its language toolchain and package manager.")]
#[strum(serialize_all = "lowercase")]
pub enum Base {
    #[schemars(description = "A package folder of a Node project locked by pnpm, npm, Yarn or Bun. A process without an `entry` runs `npm start`.", transform = builder(&["path"]))]
    Node(NodePackage),
    #[schemars(description = "A Python project folder locked by uv, Poetry or pip. Each process states its `entry`.", transform = builder(&["path"]))]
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
        let Package { path, cache, .. } = self.package();
        let source = self.folder().normalized_path();

        let is_project = path.extension().and_then(OsStr::to_str).is_some_and(|extension| extension.ends_with("proj"));
        let unbuildable = matches!(self, Self::Dotnet(_)) && !is_project;
        let unbuildable = unbuildable.then(|| root.key("path").refuse(format!("`{path}` is not a project file, such as `api/Api.csproj`")));
        let hiding = root.rows("cache", cache).filter(|(_, kept)| source.starts_with(kept.normalized_path()));
        let hiding = hiding.map(|(at, kept)| at.refuse(format!("a cache at `{kept}` hides the source at `{path}`. Name a folder the build writes")));
        unbuildable.into_iter().chain(hiding).collect()
    }
}

macro_rules! package {
    (@input $input:ident for $output:ident, $extra:ident: $extension:ty, $($field:ident: $type:ty $(= $default:expr)? $(=> $decode:literal)?),+) => {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase", deny_unknown_fields)]
        struct $input {
            $($(#[serde(default)] ${ignore($default)})? $(#[serde(deserialize_with = $decode)])? $field: $type,)+
            #[serde(default)]
            $extra: $extension,
        }

        impl From<$input> for $output {
            fn from($input { $($field,)+ $extra }: $input) -> Self { Self { package: Package { $($field),+ }, $extra } }
        }
    };
    ($($(#[$schema:meta])* $field:ident: $type:ty $(= $default:expr)? $(=> $decode:literal)?),+ $(,)?) => {
        #[record]
        #[schemars(description = "Build settings for a project of the repository.")]
        pub struct Package {
            $($(#[$schema])* $(#[serde(deserialize_with = $decode)])? pub $field: $type $(= $default)?,)+
        }

        package!(@input NodeOptions for NodePackage, include_workspace_root: bool, $($field: $type $(= $default)? $(=> $decode)?),+);
        package!(@input RustOptions for Crate, bin: Option<BinaryName>, $($field: $type $(= $default)? $(=> $decode)?),+);
    };
}

package! {
    #[schemars(description = "Path of the project relative to the repository root.")]
    path: Folder,
    #[schemars(description = "Custom build command run after installing dependencies. Replaces the default build command.", with = "Option<Vec<String>>", length(min = 1))]
    build: Option<NEVec<String>> = None,
    #[schemars(description = "Cache directories relative to the repository root, preserved between builds.")]
    cache: Vec<Folder> = Vec::new(),
    #[schemars(transform = Annotation::Public)]
    #[schemars(description = "Build arguments, read by every step after the dependencies. They take what is known before anything starts, such as settings and public URLs. Environments whose \
        arguments are equal share an image. Everyone who can read the image can read them, so mount a private value in `secrets`.")]
    env: ProgramEnvironment = BTreeMap::new() => "variables",
    #[schemars(transform = Annotation::Unnamed)]
    #[schemars(description = "Private values that every build step reads, by variable, such as the token of a package registry. The image keeps none of them. A `secret` without a name reads the \
        entry with the name of the variable.")]
    secrets: ProgramEnvironment = BTreeMap::new() => "variables",
    #[schemars(description = "Builder and runtime base images pinned by digest. The builder provides the project's tools.")]
    images: Option<BuildImages> = None,
    #[schemars(description = "Debian packages installed in the builder or runtime image.")]
    packages: Option<SystemPackages> = None,
}

#[record]
pub struct BuildImages {
    #[schemars(with = "String")]
    pub builder: ImageDigest,
    #[schemars(with = "String")]
    pub runtime: ImageDigest,
}

#[record]
pub struct SystemPackages {
    pub builder: Vec<String> = Vec::new(),
    pub runtime: Vec<String> = Vec::new(),
}

#[record]
#[serde(from = "NodeOptions")]
#[schemars(!from, description = "Build settings for a Node package.")]
pub struct NodePackage {
    #[serde(flatten)]
    pub package: Package,
    #[schemars(description = "Install the dependencies of a pnpm workspace's root too, for a build that runs tools declared there. npm, Yarn and Bun always install them.")]
    pub include_workspace_root: bool = false,
}

#[record]
#[serde(from = "RustOptions")]
#[schemars(!from, description = "Build settings for a Rust crate and its executable.")]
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

located!(Package(path), NodePackage(package), Crate(package), Files(folder), Dockerfile(path));

// --- [IMAGES]

#[record]
#[schemars(description = "A Dockerfile and its context, build arguments and secrets.")]
pub struct Dockerfile {
    #[schemars(description = "Path of the Dockerfile relative to the repository root.")]
    pub path: Folder,
    #[schemars(description = "Build context relative to the repository root. Defaults to the Dockerfile's folder.")]
    pub context: Option<Folder> = None,
    #[schemars(description = "Dockerfile stage to export. Defaults to the final stage.")]
    pub target: Option<String> = None,
    #[schemars(transform = Annotation::Public)]
    #[schemars(description = "Build arguments read by `ARG` instructions. They take what is known before anything starts, such as settings and public URLs. Everyone who can read the image can \
        read them, so mount a private value in `secrets`.")]
    #[serde(deserialize_with = "variables")]
    pub env: ProgramEnvironment = BTreeMap::new(),
    #[schemars(transform = Annotation::Unnamed)]
    #[schemars(description = "Private values by the ID that `RUN --mount=type=secret` reads. The image keeps none of them. A `secret` without a name reads the entry with the name of the ID.")]
    #[serde(deserialize_with = "variables")]
    pub secrets: ProgramEnvironment = BTreeMap::new(),
    #[schemars(description = "What `up` builds and which source it keeps outside the image. By default each edit builds the image.")]
    pub develop: Option<Development> = None,
}

#[record]
#[schemars(description = "Dockerfile stage for development and the source `up` copies into its containers.", rename = "DockerfileDevelopment")]
pub struct Development {
    #[schemars(description = "Stage with the dependencies and tools of development. Defaults to `target` of the Dockerfile.")]
    pub target: Option<String> = None,
    #[schemars(
        description = "Absolute path in the container by folder or file of the build context, relative to the repository root. The image is built without them, so an edit there leaves it alone. \
            Manifests and lockfiles stay in the build, and an edit of one builds it again, as every other edit in the context does."
    )]
    pub sync: BTreeMap<Folder, MountPath>,
}

impl Dockerfile {
    fn check(&self, at: &Site) -> Vec<Refusal> {
        let Self { path, context, develop, .. } = self;
        let context = context.as_ref().map(Folder::normalized_path).or_else(|| path.normalized_path().parent().map(Path::to_owned)).unwrap_or_default();
        let sync = develop.iter().flat_map(|develop| &develop.sync);
        let outside = sync.filter(|(source, _)| !source.normalized_path().starts_with(&context));
        outside.map(|(source, _)| at.keys(&["develop", "sync"]).key(&source.to_string()).refuse(format!("is outside the build context `{}`", context.display()))).collect()
    }
}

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
        let pinned = parse_image_reference(image).ok().and_then(|(reference, digest)| Some(Self { reference, digest: digest.filter(|digest| *digest.algorithm() == DigestAlgorithm::Sha256)? }));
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
        let named = parse_image_reference(text).ok().filter(|_| is_bare).map(|(reference, _)| Self(reference));
        named.ok_or_else(|| InvalidValue::withheld("an image repository, such as `ghcr.io/acme/shop`: a registry and a lowercase path, with no tag, digest or credential"))
    }
}

text! {
    RegistryHost(withheld "a registry host as an image names it, such as `registry.internal:5000`: in lowercase, with a dot or a port, and with no scheme, path or credential")
        where |host: &str| host == host.to_ascii_lowercase() && parse_image_reference(&format!("{host}/image")).is_ok_and(|(reference, _)| reference.registry() == host);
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

fn check_build_values(root: &Site, env: &ProgramEnvironment, secrets: &ProgramEnvironment) -> Vec<Refusal> {
    const ENGINE: [&str; 4] = ["BUILDPLATFORM", "SOURCE_DATE_EPOCH", "TARGETARCH", "TARGETPLATFORM"];
    let names = iter::chain(env.keys().map(|name| ("env", name)), secrets.keys().map(|name| ("secrets", name)));
    let owned = names.filter(|(_, name)| ENGINE.contains(&name.as_ref())).map(|(field, name)| root.key(field).key(name).refuse(format!("the engine sets `{name}` in every build")));
    let public = secrets.keys().filter(|name| env.contains_key(*name));
    owned.chain(public.map(|name| root.key("secrets").key(name).refuse(format!("`env` gives `{name}` a value that everyone who can read the image sees. Remove it there")))).collect()
}

pub(crate) fn parse_image_reference(text: &str) -> Result<(Reference, Option<Digest>), InvalidValue> {
    let read = || {
        let reference = text.parse::<Reference>().ok()?;
        let digest = reference.digest().map(str::parse::<Digest>).transpose().ok()?;
        let is_reachable = reference.registry().rsplit_once(':').is_none_or(|(_, port)| !port.starts_with('0') && port.parse::<NonZero<u16>>().is_ok());
        let is_lowercase = !reference.repository().bytes().any(|byte| byte.is_ascii_uppercase());
        (is_reachable && is_lowercase).then_some((reference, digest))
    };
    read().ok_or_else(|| InvalidValue::withheld("an image with its name in lowercase, such as `ghcr.io/acme/shop:1.2` or `nginx@sha256:<64 hexadecimal digits>`"))
}
