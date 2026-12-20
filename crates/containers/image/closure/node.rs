use core::iter;
use core::marker::PhantomData;
use core::mem;
use core::ops::ControlFlow;
use core::str;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use jsonc_parser::tokens::Token;
use jsonc_parser::{Scanner, ScannerOptions};
use nodejs_semver::{Range, SemverError, Version, VersionParts};
use oci_spec::distribution::Reference;
use serde::de::value::MapAccessDeserializer;
use serde::de::{IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer};
use serde_saphyr::granit_parser::{Event, Parser, ScalarStyle};

use crate::ImageError;
use crate::closure::{Closure, Images, Input, PackageManagerField, Tool, find_present, find_root, join, join_within};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
enum OnFail {
    Ignore,
    Warn,
    Error,
    Download,
}

#[derive(Clone, Copy)]
enum Unique<T> {
    One(T),
    Many,
}

#[derive(Clone, Copy)]
enum Visit {
    Project(usize),
    Directory(usize),
}

#[derive(Clone, Copy)]
enum Frame {
    MapFirst,
    MapRest,
    SeqFirst,
    SeqRest,
}

struct Fallback;

trait Reader<'lock> {
    fn next_key(&mut self) -> Result<Option<Cow<'lock, str>>, Fallback>;
    fn next_item(&mut self) -> Result<Option<Value<'lock>>, Fallback>;
    fn next_value(&mut self) -> Result<Value<'lock>, Fallback>;
    fn skip(&mut self) -> Result<(), Fallback>;
}

// --- [CONSTANTS] -----------------------------------------------------------------------

const NODE: [&str; 3] = [
    "public.ecr.aws/docker/library/node:26.13.1-slim@sha256:abe7e5a82b61a8ef67b315b85497c9e65173387ccf2f4a029248184b8e020be5",
    "public.ecr.aws/docker/library/node:24.22.3-slim@sha256:873f586f3794f52281bd039bf02c048a0be08fde619338f9941bad1eb6b34530",
    "public.ecr.aws/docker/library/node:22.23.5-slim@sha256:be979e5523c76fa4d5ca4ebd3099078f220aa47ec39c48ad5b5df9314debd6eb",
];

const JSON: ScannerOptions = ScannerOptions {
    allow_single_quoted_strings: false,
    allow_hexadecimal_numbers: false,
    allow_unary_plus_numbers: false,
    allow_bare_decimal_point_numbers: false,
    allow_non_finite_numbers: false,
    allow_extended_string_escapes: false,
};

static RELEASES: LazyLock<[(&'static str, Version); 3]> = LazyLock::new(|| {
    NODE.map(|image| {
        #[expect(clippy::expect_used, reason = "Each pinned Node image is a reference whose tag opens with its release's `major.minor.patch`")]
        let reference = image.parse::<Reference>().expect("a pinned image's reference");
        #[expect(clippy::expect_used, reason = "Each pinned Node image is a reference whose tag opens with its release's `major.minor.patch`")]
        let release = reference.tag().map(Version::parse).expect("a pinned image's tag").expect("a pinned image's release");
        (image, Version::from((release.major(), release.minor(), release.patch())))
    })
});

// --- [MODELS] --------------------------------------------------------------------------

// --- [READERS]

enum Value<'lock> {
    Map,
    Seq,
    Text(Cow<'lock, str>, bool),
    Null,
    Other,
}

struct Yaml<'lock>(Parser<'lock, serde_saphyr::granit_parser::StrInput<'lock>>);

impl<'lock> Yaml<'lock> {
    fn next_event(&mut self) -> Result<Event<'lock>, Fallback> { self.0.next().transpose().map_err(|_| Fallback)?.map(|(event, _)| event).ok_or(Fallback) }

    fn is_plain(style: ScalarStyle) -> bool { matches!(style, ScalarStyle::Plain { .. }) }

    fn is_plain_null(style: ScalarStyle, value: &str) -> bool { Self::is_plain(style) && matches!(value, "" | "~" | "null" | "Null" | "NULL") }

    fn value_of(event: Event<'lock>) -> Result<Value<'lock>, Fallback> {
        match event {
            Event::MappingStart { style: _, anchor_id: 0, tag: None, .. } => Ok(Value::Map),
            Event::SequenceStart { style: _, anchor_id: 0, tag: None, .. } => Ok(Value::Seq),
            Event::Scalar { value, style, anchor_id: 0, tag: None, .. } => match Self::is_plain_null(style, &value) {
                true => Ok(Value::Null),
                false => Ok(Value::Text(value, Self::is_plain(style))),
            },
            _ => Err(Fallback),
        }
    }
}

impl<'lock> Reader<'lock> for Yaml<'lock> {
    fn next_key(&mut self) -> Result<Option<Cow<'lock, str>>, Fallback> {
        match self.next_event()? {
            Event::MappingEnd { .. } => Ok(None),
            Event::Scalar { value, style, anchor_id: 0, tag: None, .. } if !Self::is_plain_null(style, &value) && !(Self::is_plain(style) && value == "<<") => Ok(Some(value)),
            _ => Err(Fallback),
        }
    }

    fn next_item(&mut self) -> Result<Option<Value<'lock>>, Fallback> {
        match self.next_event()? {
            Event::SequenceEnd { .. } => Ok(None),
            event => Self::value_of(event).map(Some),
        }
    }

    fn next_value(&mut self) -> Result<Value<'lock>, Fallback> { Self::value_of(self.next_event()?) }

    fn skip(&mut self) -> Result<(), Fallback> {
        match self.next_event()? {
            Event::Scalar { value: _, style: _, anchor_id: 0, tag: None, .. } => Ok(()),
            Event::MappingStart { style: _, anchor_id: 0, tag: None, .. } | Event::SequenceStart { style: _, anchor_id: 0, tag: None, .. } => iter::repeat(()).try_fold(1_usize, |depth, ()| {
                let next = match self.next_event() {
                    Ok(Event::MappingStart { style: _, anchor_id: 0, tag: None, .. } | Event::SequenceStart { style: _, anchor_id: 0, tag: None, .. }) => Ok(depth + 1),
                    Ok(Event::MappingEnd { .. } | Event::SequenceEnd { .. }) => Ok(depth - 1),
                    Ok(Event::Scalar { value: _, style: _, anchor_id: 0, tag: None, .. }) => Ok(depth),
                    _ => Err(Fallback),
                };
                match next {
                    Ok(0) => ControlFlow::Break(Ok(())),
                    Ok(level) => ControlFlow::Continue(level),
                    Err(error) => ControlFlow::Break(Err(error)),
                }
            })
            .break_value()
            .unwrap_or(Ok(())),
            _ => Err(Fallback),
        }
    }
}

struct Json<'lock> {
    scanner: Scanner<'lock>,
    frames: Vec<Frame>,
}

impl<'lock> Json<'lock> {
    fn new(text: &'lock str) -> Self { Self { scanner: Scanner::new(text, &JSON), frames: Vec::with_capacity(8) } }

    fn scan(&mut self) -> Result<Token<'lock>, Fallback> { self.scanner.scan().map_err(|_| Fallback)?.ok_or(Fallback) }

    fn value_of(&mut self, token: Token<'lock>) -> Result<Value<'lock>, Fallback> {
        match token {
            Token::OpenBrace => {
                self.frames.push(Frame::MapFirst);
                Ok(Value::Map)
            }
            Token::OpenBracket => {
                self.frames.push(Frame::SeqFirst);
                Ok(Value::Seq)
            }
            Token::String(text) => Ok(Value::Text(text, false)),
            Token::Null => Ok(Value::Null),
            Token::Boolean(_) | Token::Number(_) => Ok(Value::Other),
            Token::CloseBrace | Token::CloseBracket | Token::Comma | Token::Colon | Token::Word(_) | Token::CommentLine(_) | Token::CommentBlock(_) => Err(Fallback),
        }
    }

    fn expect_colon(&mut self) -> Result<(), Fallback> {
        match self.scan()? {
            Token::Colon => Ok(()),
            _ => Err(Fallback),
        }
    }
}

impl<'lock> Reader<'lock> for Json<'lock> {
    fn next_key(&mut self) -> Result<Option<Cow<'lock, str>>, Fallback> {
        match self.frames.last().copied() {
            Some(Frame::MapFirst) => match self.scan()? {
                Token::CloseBrace => {
                    self.frames.pop();
                    Ok(None)
                }
                Token::String(key) => {
                    self.expect_colon()?;
                    if let Some(frame) = self.frames.last_mut() {
                        *frame = Frame::MapRest;
                    }
                    Ok(Some(key))
                }
                _ => Err(Fallback),
            },
            Some(Frame::MapRest) => match self.scan()? {
                Token::CloseBrace => {
                    self.frames.pop();
                    Ok(None)
                }
                Token::Comma => match self.scan()? {
                    Token::CloseBrace => {
                        self.frames.pop();
                        Ok(None)
                    }
                    Token::String(key) => {
                        self.expect_colon()?;
                        Ok(Some(key))
                    }
                    _ => Err(Fallback),
                },
                _ => Err(Fallback),
            },
            _ => Err(Fallback),
        }
    }

    fn next_item(&mut self) -> Result<Option<Value<'lock>>, Fallback> {
        match self.frames.last().copied() {
            Some(Frame::SeqFirst) => match self.scan()? {
                Token::CloseBracket => {
                    self.frames.pop();
                    Ok(None)
                }
                token => {
                    if let Some(frame) = self.frames.last_mut() {
                        *frame = Frame::SeqRest;
                    }
                    self.value_of(token).map(Some)
                }
            },
            Some(Frame::SeqRest) => match self.scan()? {
                Token::CloseBracket => {
                    self.frames.pop();
                    Ok(None)
                }
                Token::Comma => match self.scan()? {
                    Token::CloseBracket => {
                        self.frames.pop();
                        Ok(None)
                    }
                    token => self.value_of(token).map(Some),
                },
                _ => Err(Fallback),
            },
            _ => Err(Fallback),
        }
    }

    fn next_value(&mut self) -> Result<Value<'lock>, Fallback> {
        let token = self.scan()?;
        self.value_of(token)
    }

    fn skip(&mut self) -> Result<(), Fallback> {
        let target = self.frames.len();
        match self.next_value()? {
            Value::Text(_, _) | Value::Null | Value::Other => Ok(()),
            Value::Map | Value::Seq => iter::repeat(()).try_fold((), |(), ()| {
                match self.frames.get(target..) {
                    Some([]) | None => ControlFlow::Break(Ok(())),
                    Some([.., Frame::MapFirst | Frame::MapRest]) => match self.next_key() {
                        Ok(Some(_)) => match self.next_value() {
                            Ok(_) => ControlFlow::Continue(()),
                            Err(error) => ControlFlow::Break(Err(error)),
                        },
                        Ok(None) => ControlFlow::Continue(()),
                        Err(error) => ControlFlow::Break(Err(error)),
                    },
                    Some([.., Frame::SeqFirst | Frame::SeqRest]) => match self.next_item() {
                        Ok(_) => ControlFlow::Continue(()),
                        Err(error) => ControlFlow::Break(Err(error)),
                    },
                }
            })
            .break_value()
            .unwrap_or(Ok(())),
        }
    }
}

// --- [WORKSPACE]

enum Dependency<'lock> {
    Text(Cow<'lock, str>),
    Fields { version: Option<Cow<'lock, str>>, specifier: Option<Cow<'lock, str>> },
}

impl<'lock> Dependency<'lock> {
    fn version(&self) -> Option<&str> {
        match self {
            Self::Text(version) => Some(version),
            Self::Fields { version, specifier: _ } => version.as_deref(),
        }
    }

    fn specifier(&self) -> Option<&str> {
        match self {
            Self::Text(specifier) => Some(specifier),
            Self::Fields { version: _, specifier } => specifier.as_deref(),
        }
    }

    fn into_version(self) -> Option<Cow<'lock, str>> {
        match self {
            Self::Text(version) => Some(version),
            Self::Fields { version, specifier: _ } => version,
        }
    }

    fn into_target(self) -> Option<Cow<'lock, str>> {
        match self {
            Self::Text(value) => Some(value),
            Self::Fields { version, specifier } => version.or(specifier),
        }
    }
}

enum PackageResolution<'lock> {
    Directory(Cow<'lock, str>),
    Tarball(Cow<'lock, str>),
    Registry,
}

enum LocalKind<'lock> {
    Directory { directory: Cow<'lock, str>, deps: Vec<(Cow<'lock, str>, Cow<'lock, str>)> },
    Tarball(Cow<'lock, str>),
}

#[derive(Default)]
struct LocalPackages<'lock> {
    entries: Vec<LocalKind<'lock>>,
    by_key: HashMap<Cow<'lock, str>, Option<usize>>,
    by_parts: HashMap<(bool, Cow<'lock, str>, Cow<'lock, str>), Option<usize>>,
    file_packages: HashMap<Cow<'lock, str>, Unique<Option<usize>>>,
    has_directory: bool,
}

impl<'lock> LocalPackages<'lock> {
    fn index_key(&mut self, key: Cow<'lock, str>, slot: Option<usize>) {
        if let Some(parts) = split_key_parts(&key) {
            self.by_parts.insert(parts, slot);
        }
        self.by_key.insert(key, slot);
    }

    fn insert_package(&mut self, key: Cow<'lock, str>, kind: Option<LocalKind<'lock>>) {
        let slot = kind.map(|local| {
            let index = self.entries.len();
            self.has_directory |= matches!(local, LocalKind::Directory { .. });
            self.entries.push(local);
            index
        });
        if let Some((name, _)) = split_cow(&key, "@file:") {
            self.file_packages
                .entry(name)
                .and_modify(|existing| *existing = Unique::Many)
                .or_insert(Unique::One(slot));
        }
        if slot.is_some() || key.contains('(') {
            self.index_key(key, slot);
        }
    }

    fn directory_slot(&self, key: &str) -> Option<usize> {
        let slot = self.by_key.get(key).or_else(|| key.split_once('(').and_then(|(base, _)| self.by_key.get(base)))?;
        (*slot).filter(|&index| matches!(self.entries.get(index), Some(LocalKind::Directory { .. })))
    }

    fn wants_snapshot(&self, key: &str) -> bool { self.has_directory && self.directory_slot(key).is_some() }

    fn apply_snapshot(&mut self, key: Cow<'lock, str>, deps: Vec<(Cow<'lock, str>, Cow<'lock, str>)>) {
        match self.by_key.get(key.as_ref()).copied() {
            Some(Some(index)) => {
                if let Some(LocalKind::Directory { directory: _, deps: held }) = self.entries.get_mut(index) {
                    *held = deps;
                }
            }
            Some(None) => {}
            None => {
                if let Some(directory) = key.split_once('(').and_then(|(base, _)| self.by_key.get(base).copied().flatten()).and_then(|base| match self.entries.get(base) {
                    Some(LocalKind::Directory { directory, deps: _ }) => Some(directory.clone()),
                    Some(LocalKind::Tarball(_)) | None => None,
                }) {
                    let index = self.entries.len();
                    self.entries.push(LocalKind::Directory { directory, deps });
                    self.index_key(key, Some(index));
                }
            }
        }
    }

    fn target_by_slot(&self, slot: Option<usize>, exact: bool) -> Target {
        match slot.and_then(|index| self.entries.get(index).map(|kind| (index, kind))) {
            Some((index, LocalKind::Directory { .. })) if exact => Target::Directory(index),
            Some((index, LocalKind::Directory { .. } | LocalKind::Tarball(_))) => Target::Leaf(index),
            None => Target::None,
        }
    }

    fn resolve_key(&self, key: &str) -> Target {
        match self.by_key.get(key).copied() {
            Some(slot) => self.target_by_slot(slot, true),
            None => key.split_once('(').and_then(|(base, _)| self.by_key.get(base).copied()).map_or(Target::None, |slot| self.target_by_slot(slot, false)),
        }
    }

    fn resolve_parts(&self, name: &str, version: &str) -> Target {
        if self.by_key.is_empty() {
            return Target::None;
        }
        let (scoped, bare) = name.strip_prefix('@').map_or((false, name), |rest| (true, rest));
        if bare.contains(['@', '(']) {
            return self.resolve_key(&format!("{name}@{version}"));
        }
        match self.by_parts.get(&(scoped, Cow::Borrowed(bare), Cow::Borrowed(version))).copied() {
            Some(slot) => self.target_by_slot(slot, true),
            None => version
                .split_once('(')
                .and_then(|(base, _)| self.by_parts.get(&(scoped, Cow::Borrowed(bare), Cow::Borrowed(base))).copied())
                .map_or(Target::None, |slot| self.target_by_slot(slot, false)),
        }
    }
}

struct Project<'lock> {
    path: Cow<'lock, str>,
    name: Option<Cow<'lock, str>>,
    targets: Vec<(Cow<'lock, str>, Cow<'lock, str>)>,
}

#[derive(Default)]
struct Lock<'lock> {
    recorded: Option<Cow<'lock, str>>,
    projects: Vec<Project<'lock>>,
    packages: LocalPackages<'lock>,
    catalogs: HashMap<Cow<'lock, str>, HashMap<Cow<'lock, str>, Dependency<'lock>>>,
}

#[derive(Default)]
struct Documents<'lock> {
    recorded: Option<Option<Cow<'lock, str>>>,
    lock: Lock<'lock>,
}

impl<'lock> Documents<'lock> {
    fn push(&mut self, mut lock: Lock<'lock>) {
        self.recorded.get_or_insert_with(|| lock.recorded.take());
        self.lock = lock;
    }
}

enum Target {
    None,
    Project(usize),
    Directory(usize),
    Leaf(usize),
    External(String),
}

// --- [FALLBACK]

#[derive(Default, Deserialize)]
#[serde(default)]
struct FallbackLock {
    #[serde(alias = "importers")]
    projects: BTreeMap<String, FallbackProject>,
    packages: BTreeMap<String, FallbackLocked>,
    snapshots: BTreeMap<String, FallbackSnapshot>,
    settings: FallbackSettings,
}

#[derive(Default, Deserialize)]
struct FallbackSettings {
    #[serde(default)]
    catalogs: BTreeMap<String, BTreeMap<String, FallbackDependency>>,
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct FallbackProject {
    name: Option<String>,
    dependencies: BTreeMap<String, FallbackDependency>,
    dev_dependencies: BTreeMap<String, FallbackDependency>,
    optional_dependencies: BTreeMap<String, FallbackDependency>,
    package_manager_dependencies: BTreeMap<String, FallbackDependency>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum FallbackDependency {
    Text(String),
    Fields { version: Option<String>, specifier: Option<String> },
}

impl From<FallbackDependency> for Dependency<'static> {
    fn from(value: FallbackDependency) -> Self {
        match value {
            FallbackDependency::Text(text) => Self::Text(Cow::Owned(text)),
            FallbackDependency::Fields { version, specifier } => Self::Fields { version: version.map(Cow::Owned), specifier: specifier.map(Cow::Owned) },
        }
    }
}

#[derive(Deserialize)]
struct FallbackLocked {
    resolution: Option<FallbackResolution>,
    integrity: Option<IgnoredAny>,
    #[serde(flatten)]
    shared: FallbackSnapshot,
    #[serde(default)]
    snapshots: Vec<FallbackSnapshot>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum FallbackResolution {
    Directory { directory: String },
    Tarball { tarball: String },
    Registry(IgnoredAny),
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct FallbackSnapshot {
    dependencies: BTreeMap<String, FallbackDependency>,
    optional_dependencies: BTreeMap<String, FallbackDependency>,
}

impl From<FallbackLock> for Lock<'static> {
    fn from(fallback: FallbackLock) -> Self {
        let FallbackLock { projects, packages, snapshots, settings: FallbackSettings { catalogs } } = fallback;
        let mut recorded = None;
        let projects = projects
            .into_iter()
            .map(|(path, FallbackProject { name, dependencies, dev_dependencies, optional_dependencies, mut package_manager_dependencies })| {
                if path == "." {
                    recorded = package_manager_dependencies.remove("pnpm").and_then(|dep| Dependency::from(dep).into_version());
                }
                let targets = [dependencies, dev_dependencies, optional_dependencies]
                    .into_iter()
                    .flatten()
                    .filter_map(|(dep_name, dep)| Some((Cow::Owned(dep_name), Dependency::from(dep).into_target()?)))
                    .collect();
                Project { path: Cow::Owned(path), name: name.map(Cow::Owned), targets }
            })
            .collect();
        let mut local = LocalPackages::default();
        packages.into_iter().for_each(|(key, FallbackLocked { resolution, integrity, shared, snapshots: variants })| {
            let deps = || {
                iter::chain([shared], variants)
                    .flat_map(|FallbackSnapshot { dependencies, optional_dependencies }| iter::chain(dependencies, optional_dependencies))
                    .filter_map(|(dep_name, dep)| Some((Cow::Owned(dep_name), Dependency::from(dep).into_version()?)))
                    .collect()
            };
            let key = Cow::Owned(key);
            let kind = match resolution {
                Some(FallbackResolution::Directory { directory }) => Some(LocalKind::Directory { directory: Cow::Owned(directory), deps: deps() }),
                Some(FallbackResolution::Tarball { tarball }) => Some(LocalKind::Tarball(Cow::Owned(tarball))),
                None if integrity.is_none() => split_cow(&key, "@file:").map(|(_, directory)| LocalKind::Directory { directory, deps: deps() }),
                Some(FallbackResolution::Registry(IgnoredAny)) | None => None,
            };
            local.insert_package(key, kind);
        });
        snapshots.into_iter().for_each(|(key, FallbackSnapshot { dependencies, optional_dependencies })| {
            if local.wants_snapshot(&key) {
                let deps = iter::chain(dependencies, optional_dependencies)
                    .filter_map(|(dep_name, dep)| Some((Cow::Owned(dep_name), Dependency::from(dep).into_version()?)))
                    .collect();
                local.apply_snapshot(Cow::Owned(key), deps);
            }
        });
        let catalogs = catalogs
            .into_iter()
            .map(|(catalog_name, entries)| (Cow::Owned(catalog_name), entries.into_iter().map(|(dep_name, dep)| (Cow::Owned(dep_name), Dependency::from(dep))).collect()))
            .collect();
        Self { recorded, projects, packages: local, catalogs }
    }
}

// --- [MANIFEST]

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Manifest<'text> {
    #[serde(default)]
    engines: Engines,
    #[serde(default, borrow)]
    dev_engines: DevEngines<'text>,
    #[serde(borrow)]
    package_manager: Option<Cow<'text, str>>,
}

#[derive(Default, Deserialize)]
struct Engines {
    node: Option<Range>,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct DevEngines<'text> {
    #[serde(borrow)]
    package_manager: Option<DeclaredEngine<'text>>,
}

struct DeclaredEngine<'text>(Option<(Cow<'text, str>, Option<Cow<'text, str>>, OnFail)>);

impl<'de: 'text, 'text> Deserialize<'de> for DeclaredEngine<'text> {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where D: Deserializer<'de> {
        struct Read<'text>(PhantomData<&'text str>);

        impl<'de: 'text, 'text> Visitor<'de> for Read<'text> {
            type Value = DeclaredEngine<'text>;

            fn expecting(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result { formatter.write_str("a packageManager engine or list of engines") }

            fn visit_map<A>(self, map: A) -> Result<Self::Value, A::Error>
            where A: MapAccess<'de> {
                let Engine { name, version, on_fail } = Engine::deserialize(MapAccessDeserializer::new(map))?;
                Ok(DeclaredEngine(Some((name, version, on_fail.unwrap_or(OnFail::Download)))))
            }

            fn visit_seq<A>(self, mut seq: A) -> Result<Self::Value, A::Error>
            where A: SeqAccess<'de> {
                let picked = iter::from_fn(|| seq.next_element::<Engine<'text>>().transpose()).try_fold(None::<(Engine<'text>, bool)>, |chosen, next| {
                    let entry = next?;
                    Ok(match chosen {
                        None => Some((entry, true)),
                        Some((held, _)) if held.name != "pnpm" && entry.name == "pnpm" => Some((entry, true)),
                        Some((held, _)) => Some((held, false)),
                    })
                })?;
                Ok(DeclaredEngine(picked.map(|(Engine { name, version, on_fail }, is_last)| {
                    let defaulted = if is_last { OnFail::Error } else { OnFail::Ignore };
                    (name, version, on_fail.unwrap_or(defaulted))
                })))
            }
        }

        deserializer.deserialize_any(Read(PhantomData))
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Engine<'text> {
    #[serde(borrow)]
    name: Cow<'text, str>,
    #[serde(borrow)]
    version: Option<Cow<'text, str>>,
    on_fail: Option<OnFail>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn split_cow<'lock>(text: &Cow<'lock, str>, separator: &str) -> Option<(Cow<'lock, str>, Cow<'lock, str>)> {
    match text {
        Cow::Borrowed(borrowed) => borrowed.split_once(separator).map(|(left, right)| (Cow::Borrowed(left), Cow::Borrowed(right))),
        Cow::Owned(owned) => owned.split_once(separator).map(|(left, right)| (Cow::Owned(left.to_owned()), Cow::Owned(right.to_owned()))),
    }
}

fn split_key_parts<'lock>(key: &Cow<'lock, str>) -> Option<(bool, Cow<'lock, str>, Cow<'lock, str>)> {
    match key {
        Cow::Borrowed(borrowed) => {
            let (scoped, rest) = borrowed.strip_prefix('@').map_or((false, *borrowed), |tail| (true, tail));
            rest.split_once('@').map(|(name, version)| (scoped, Cow::Borrowed(name), Cow::Borrowed(version)))
        }
        Cow::Owned(owned) => {
            let (scoped, rest) = owned.strip_prefix('@').map_or((false, owned.as_str()), |tail| (true, tail));
            rest.split_once('@').map(|(name, version)| (scoped, Cow::Owned(name.to_owned()), Cow::Owned(version.to_owned())))
        }
    }
}

fn fold_entries<'lock, R, T>(reader: &mut R, init: T, mut step: impl FnMut(T, Cow<'lock, str>, &mut R) -> Result<T, Fallback>) -> Result<T, Fallback>
where R: Reader<'lock> {
    iter::repeat(())
        .try_fold(init, |state, ()| match reader.next_key() {
            Ok(Some(key)) => match step(state, key, reader) {
                Ok(next) => ControlFlow::Continue(next),
                Err(error) => ControlFlow::Break(Err(error)),
            },
            Ok(None) => ControlFlow::Break(Ok(state)),
            Err(error) => ControlFlow::Break(Err(error)),
        })
        .break_value()
        .unwrap_or(Err(Fallback))
}

fn is_yaml_non_string(text: &str) -> bool {
    matches!(text, "true" | "True" | "TRUE" | "false" | "False" | "FALSE" | "yes" | "Yes" | "YES" | "no" | "No" | "NO" | "on" | "On" | "ON" | "off" | "Off" | "OFF" | "y" | "Y" | "n" | "N" | ".inf" | ".Inf" | ".INF" | "+.inf" | "-.inf" | ".nan" | ".NaN" | ".NAN")
        || text.as_bytes().first().is_some_and(|byte| matches!(byte, b'0'..=b'9' | b'+' | b'-' | b'.')) && (text.parse::<i64>().is_ok() || text.parse::<f64>().is_ok())
}

fn read_opt_text<'lock, R>(reader: &mut R) -> Result<Option<Cow<'lock, str>>, Fallback>
where R: Reader<'lock> {
    match reader.next_value()? {
        Value::Null => Ok(None),
        Value::Text(text, _) => Ok(Some(text)),
        Value::Map | Value::Seq | Value::Other => Err(Fallback),
    }
}

fn read_dependency<'lock, R>(reader: &mut R) -> Result<Dependency<'lock>, Fallback>
where R: Reader<'lock> {
    match reader.next_value()? {
        Value::Text(text, plain) if !plain || !is_yaml_non_string(&text) => Ok(Dependency::Text(text)),
        Value::Map => {
            let (version, specifier) = fold_entries(reader, (None, None), |(version, specifier), key, inner| match key.as_ref() {
                "version" => read_opt_text(inner).map(|value| (value, specifier)),
                "specifier" => read_opt_text(inner).map(|value| (version, value)),
                _ => inner.skip().map(|()| (version, specifier)),
            })?;
            Ok(Dependency::Fields { version, specifier })
        }
        Value::Text(_, _) | Value::Seq | Value::Null | Value::Other => Err(Fallback),
    }
}

fn read_resolution<'lock, R>(reader: &mut R) -> Result<Option<PackageResolution<'lock>>, Fallback>
where R: Reader<'lock> {
    match reader.next_value()? {
        Value::Null => Ok(None),
        Value::Map => {
            let (directory, tarball) = fold_entries(reader, (None, None), |(directory, tarball), key, inner| match key.as_ref() {
                "directory" => read_opt_text(inner).map(|value| (value, tarball)),
                "tarball" => read_opt_text(inner).map(|value| (directory, value)),
                _ => inner.skip().map(|()| (directory, tarball)),
            })?;
            Ok(Some(match (directory, tarball) {
                (Some(directory), _) => PackageResolution::Directory(directory),
                (None, Some(tarball)) => PackageResolution::Tarball(tarball),
                (None, None) => PackageResolution::Registry,
            }))
        }
        Value::Seq => {
            iter::repeat(()).try_fold((), |(), ()| match reader.next_item() {
                Ok(Some(Value::Map | Value::Seq)) => {
                    let _ = reader;
                    ControlFlow::Break(Err(Fallback))
                }
                Ok(Some(_)) => ControlFlow::Continue(()),
                Ok(None) => ControlFlow::Break(Ok(())),
                Err(error) => ControlFlow::Break(Err(error)),
            }).break_value().unwrap_or(Ok(()))?;
            Ok(Some(PackageResolution::Registry))
        }
        Value::Text(_, _) | Value::Other => Ok(Some(PackageResolution::Registry)),
    }
}

fn read_dep_list<'lock, R>(reader: &mut R, target: &mut Vec<(Cow<'lock, str>, Cow<'lock, str>)>, version_only: bool) -> Result<(), Fallback>
where R: Reader<'lock> {
    match reader.next_value()? {
        Value::Map => fold_entries(reader, target, |out, name, inner| {
            let dep = read_dependency(inner)?;
            let value = if version_only { dep.into_version() } else { dep.into_target() };
            if let Some(resolved) = value {
                out.push((name, resolved));
            }
            Ok(out)
        })
        .map(|_| ()),
        _ => Err(Fallback),
    }
}

fn read_snapshot_map<'lock, R>(reader: &mut R, deps: &mut Vec<(Cow<'lock, str>, Cow<'lock, str>)>) -> Result<(), Fallback>
where R: Reader<'lock> {
    fold_entries(reader, deps, |out, key, inner| match key.as_ref() {
        "dependencies" | "optionalDependencies" => read_dep_list(inner, out, true).map(|()| out),
        _ => inner.skip().map(|()| out),
    })
    .map(|_| ())
}

fn read_lock<'lock, R>(reader: &mut R, capture_recorded: bool) -> Result<Lock<'lock>, Fallback>
where R: Reader<'lock> {
    let (mut lock, _, _, _, _, deferred) = fold_entries(
        reader,
        (Lock::default(), false, false, false, false, Vec::new()),
        |(mut lock, seen_projects, seen_packages, seen_snapshots, seen_settings, mut deferred), key, inner| match key.as_ref() {
            "projects" | "importers" => {
                (!seen_projects).ok_or(Fallback)?;
                match inner.next_value()? {
                    Value::Map => fold_entries(inner, (), |(), path, proj_reader| {
                        let wants_pnpm = capture_recorded && path == ".";
                        match proj_reader.next_value()? {
                            Value::Map => {
                                let (name, targets, pnpm) = fold_entries(proj_reader, (None, Vec::new(), None), |(name, mut targets, pnpm), field, field_reader| match field.as_ref() {
                                    "name" => read_opt_text(field_reader).map(|value| (value, targets, pnpm)),
                                    "dependencies" | "devDependencies" | "optionalDependencies" => read_dep_list(field_reader, &mut targets, false).map(|()| (name, targets, pnpm)),
                                    "packageManagerDependencies" if wants_pnpm => match field_reader.next_value()? {
                                        Value::Map => fold_entries(field_reader, None, |held, dep_name, dep_reader| match dep_name.as_ref() {
                                            "pnpm" => read_dependency(dep_reader).map(Dependency::into_version),
                                            _ => dep_reader.skip().map(|()| held),
                                        })
                                        .map(|found| (name, targets, found)),
                                        _ => Err(Fallback),
                                    },
                                    _ => field_reader.skip().map(|()| (name, targets, pnpm)),
                                })?;
                                if wants_pnpm {
                                    lock.recorded = pnpm;
                                }
                                lock.projects.push(Project { path, name, targets });
                                Ok(())
                            }
                            _ => Err(Fallback),
                        }
                    })?,
                    _ => return Err(Fallback),
                }
                Ok((lock, true, seen_packages, seen_snapshots, seen_settings, deferred))
            }
            "packages" => {
                (!seen_packages).ok_or(Fallback)?;
                match inner.next_value()? {
                    Value::Map => fold_entries(inner, (), |(), pkg_key, pkg_reader| {
                        let is_file = pkg_key.contains("@file:");
                        match pkg_reader.next_value()? {
                            Value::Map => {
                                let (resolution, has_integrity, deps) = fold_entries(
                                    pkg_reader,
                                    (None, false, Vec::new()),
                                    |(resolution, has_integrity, mut deps), field, field_reader| {
                                        let skip_deps = matches!(resolution, Some(PackageResolution::Tarball(_) | PackageResolution::Registry))
                                            || (has_integrity && resolution.is_none() && !is_file);
                                        match field.as_ref() {
                                            "resolution" => {
                                                let found = read_resolution(field_reader)?;
                                                if matches!(found, Some(PackageResolution::Tarball(_) | PackageResolution::Registry)) {
                                                    deps.clear();
                                                }
                                                Ok((found, has_integrity, deps))
                                            }
                                            "integrity" => match field_reader.next_value()? {
                                                Value::Null => Ok((resolution, has_integrity, deps)),
                                                Value::Text(_, _) | Value::Other => {
                                                    if resolution.is_none() && !is_file {
                                                        deps.clear();
                                                    }
                                                    Ok((resolution, true, deps))
                                                }
                                                Value::Map | Value::Seq => Err(Fallback),
                                            },
                                            "dependencies" | "optionalDependencies" if !skip_deps => read_dep_list(field_reader, &mut deps, true).map(|()| (resolution, has_integrity, deps)),
                                            "snapshots" if !skip_deps => match field_reader.next_value()? {
                                                Value::Seq => iter::repeat(())
                                                    .try_fold(&mut deps, |out, ()| match field_reader.next_item() {
                                                        Ok(Some(Value::Map)) => match read_snapshot_map(field_reader, out) {
                                                            Ok(()) => ControlFlow::Continue(out),
                                                            Err(error) => ControlFlow::Break(Err(error)),
                                                        },
                                                        Ok(None) => ControlFlow::Break(Ok(())),
                                                        Ok(Some(_)) | Err(_) => ControlFlow::Break(Err(Fallback)),
                                                    })
                                                    .break_value()
                                                    .unwrap_or(Ok(()))
                                                    .map(|()| (resolution, has_integrity, deps)),
                                                _ => Err(Fallback),
                                            },
                                            _ => field_reader.skip().map(|()| (resolution, has_integrity, deps)),
                                        }
                                    },
                                )?;
                                let kind = match resolution {
                                    Some(PackageResolution::Directory(directory)) => Some(LocalKind::Directory { directory, deps }),
                                    Some(PackageResolution::Tarball(tarball)) => Some(LocalKind::Tarball(tarball)),
                                    None if !has_integrity => split_cow(&pkg_key, "@file:").map(|(_, directory)| LocalKind::Directory { directory, deps }),
                                    Some(PackageResolution::Registry) | None => None,
                                };
                                lock.packages.insert_package(pkg_key, kind);
                                Ok(())
                            }
                            _ => Err(Fallback),
                        }
                    })?,
                    _ => return Err(Fallback),
                }
                Ok((lock, seen_projects, true, seen_snapshots, seen_settings, deferred))
            }
            "snapshots" => {
                (!seen_snapshots).ok_or(Fallback)?;
                if seen_packages && !lock.packages.has_directory {
                    inner.skip()?;
                } else {
                    match inner.next_value()? {
                        Value::Map => fold_entries(inner, (), |(), snap_key, snap_reader| match (seen_packages, lock.packages.wants_snapshot(&snap_key)) {
                            (true, false) => snap_reader.skip(),
                            (true, true) => match snap_reader.next_value()? {
                                Value::Map => {
                                    let mut deps = Vec::new();
                                    read_snapshot_map(snap_reader, &mut deps)?;
                                    lock.packages.apply_snapshot(snap_key, deps);
                                    Ok(())
                                }
                                _ => Err(Fallback),
                            },
                            (false, _) => match snap_reader.next_value()? {
                                Value::Map => {
                                    let mut deps = Vec::new();
                                    read_snapshot_map(snap_reader, &mut deps)?;
                                    deferred.push((snap_key, deps));
                                    Ok(())
                                }
                                _ => Err(Fallback),
                            },
                        })?,
                        _ => return Err(Fallback),
                    }
                }
                Ok((lock, seen_projects, seen_packages, true, seen_settings, deferred))
            }
            "settings" => {
                (!seen_settings).ok_or(Fallback)?;
                match inner.next_value()? {
                    Value::Map => fold_entries(inner, (), |(), setting_key, setting_reader| match setting_key.as_ref() {
                        "catalogs" => match setting_reader.next_value()? {
                            Value::Map => fold_entries(setting_reader, (), |(), catalog_name, catalog_reader| match catalog_reader.next_value()? {
                                Value::Map => {
                                    let entries = fold_entries(catalog_reader, HashMap::new(), |mut items, dep_name, dep_reader| {
                                        items.insert(dep_name, read_dependency(dep_reader)?);
                                        Ok(items)
                                    })?;
                                    lock.catalogs.insert(catalog_name, entries);
                                    Ok(())
                                }
                                _ => Err(Fallback),
                            }),
                            _ => Err(Fallback),
                        },
                        _ => setting_reader.skip(),
                    })?,
                    _ => return Err(Fallback),
                }
                Ok((lock, seen_projects, seen_packages, seen_snapshots, true, deferred))
            }
            _ => inner.skip().map(|()| (lock, seen_projects, seen_packages, seen_snapshots, seen_settings, deferred)),
        },
    )?;
    deferred.into_iter().for_each(|(key, deps)| lock.packages.apply_snapshot(key, deps));
    Ok(lock)
}

fn read_json_document(text: &str, capture_recorded: bool) -> Result<Lock<'_>, Fallback> {
    let mut json = Json::new(text);
    match json.next_value()? {
        Value::Map => {
            let lock = read_lock(&mut json, capture_recorded)?;
            let tail = text.get(json.scanner.token_end()..).ok_or(Fallback)?;
            tail.trim_ascii().is_empty().ok_or(Fallback)?;
            Ok(lock)
        }
        _ => Err(Fallback),
    }
}

fn read_documents(bytes: &[u8]) -> Result<Documents<'_>, Fallback> {
    let text = str::from_utf8(bytes).map_err(|_| Fallback)?;
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    if text.trim_ascii_start().starts_with('{') {
        let mut documents = Documents::default();
        documents.push(read_json_document(text, true)?);
        return Ok(documents);
    }
    let mut yaml = Yaml(Parser::new_from_str(text));
    match yaml.next_event()? {
        Event::StreamStart { .. } => {}
        _ => return Err(Fallback),
    }
    iter::repeat(())
        .try_fold(Documents::default(), |mut documents, ()| match yaml.0.next() {
            Some(Ok((Event::StreamEnd { .. }, _))) => ControlFlow::Break(Ok(documents)),
            Some(Ok((Event::DocumentStart { explicit: _, version: _, .. }, span))) => {
                if let Some(rest) = span.end.byte_offset().and_then(|offset| text.get(offset..))
                    && rest.trim_ascii_start().starts_with('{')
                {
                    return match read_json_document(rest, documents.recorded.is_none()) {
                        Ok(lock) => {
                            documents.push(lock);
                            ControlFlow::Break(Ok(documents))
                        }
                        Err(error) => ControlFlow::Break(Err(error)),
                    };
                }
                match yaml.next_event() {
                    Ok(Event::DocumentEnd { .. }) => ControlFlow::Continue(documents),
                    Ok(Event::Scalar { value, style, anchor_id: 0, tag: None, .. }) if Yaml::is_plain_null(style, &value) => match yaml.next_event() {
                        Ok(Event::DocumentEnd { .. }) => ControlFlow::Continue(documents),
                        _ => ControlFlow::Break(Err(Fallback)),
                    },
                    Ok(Event::MappingStart { style: _, anchor_id: 0, tag: None, .. }) => match read_lock(&mut yaml, documents.recorded.is_none()) {
                        Ok(lock) => match yaml.next_event() {
                            Ok(Event::DocumentEnd { .. }) => {
                                documents.push(lock);
                                ControlFlow::Continue(documents)
                            }
                            _ => ControlFlow::Break(Err(Fallback)),
                        },
                        Err(error) => ControlFlow::Break(Err(error)),
                    },
                    _ => ControlFlow::Break(Err(Fallback)),
                }
            }
            _ => ControlFlow::Break(Err(Fallback)),
        })
        .break_value()
        .unwrap_or(Err(Fallback))
}

pub(crate) fn read(folder: &Path, snapshot: &BTreeMap<String, Vec<u8>>) -> Result<Closure, ImageError> {
    const FILES: [&str; 9] = ["package.json", "pnpm-lock.yaml", "pnpm-workspace.yaml", ".npmrc", ".pnpmfile.cjs", ".pnpmfile.mjs", "patches", "tsconfig.json", "tsconfig.base.json"];
    fn manifest<'snapshot>(path: String, snapshot: &'snapshot BTreeMap<String, Vec<u8>>) -> Result<Option<(String, Manifest<'snapshot>)>, ImageError> {
        match snapshot.get(&path).map(|bytes| zirbana_document::read(bytes)) {
            Some(Ok(decoded)) => Ok(Some((path, decoded))),
            Some(Err(source)) => Err(ImageError::Json { input: Input::File(PathBuf::from(path)), source }),
            None => Ok(None),
        }
    }
    fn exact(text: &str) -> Option<Version> {
        let version = Version::parse(text).ok()?;
        match version.build() {
            [] => Some(version),
            [_, ..] => {
                let VersionParts { major, minor, patch, pre_release, build: _ } = version.into_parts();
                Some(Version::new(major, minor, patch, pre_release, Vec::new()))
            }
        }
    }
    fn package_name(stated: &str) -> Option<&str> { stated.rsplit_once('@').and_then(|(name, _)| (!name.is_empty()).then_some(name)) }

    let (root, folder) = find_root(folder, "pnpm-lock.yaml", snapshot)?;
    let lockfile = join(&root, "pnpm-lock.yaml");
    let invalid = |source| ImageError::Yaml { path: PathBuf::from(&lockfile), source: Box::new(source) };
    let Documents { recorded, lock } = match read_documents(&snapshot[&lockfile]) {
        Ok(documents) => documents,
        Err(Fallback) => {
            let parsed = serde_saphyr::from_slice_multiple::<FallbackLock>(&snapshot[&lockfile]).map_err(invalid)?;
            parsed.into_iter().fold(Documents::default(), |mut documents, entry| {
                documents.push(Lock::from(entry));
                documents
            })
        }
    };
    let recorded = recorded.flatten();
    let Lock { recorded: _, projects, packages, catalogs } = lock;

    let mut project_paths = Vec::with_capacity(projects.len());
    let mut project_by_path = HashMap::with_capacity(projects.len());
    let mut named = HashMap::with_capacity(projects.len());
    projects.iter().enumerate().try_for_each(|(index, Project { path, name, targets: _ })| {
        let resolved = join_within(&root, path)?;
        project_paths.push(resolved);
        if let Some(package) = name.as_deref() {
            named.entry(package).and_modify(|existing| *existing = Unique::Many).or_insert(Unique::One(index));
        }
        Ok::<(), ImageError>(())
    })?;
    project_paths.iter().enumerate().for_each(|(index, resolved)| {
        project_by_path.insert(resolved.as_str(), index);
    });

    let resolve_folder = |base: &str, relative: &str| {
        let resolved = join_within(base, relative)?;
        Ok::<Target, ImageError>(project_by_path.get(resolved.as_str()).copied().map_or(Target::External(resolved), Target::Project))
    };
    let keyed = |name: &str, version: &str, base: &str| match version.strip_prefix("link:") {
        Some(link) => resolve_folder(base, link),
        None => {
            let at = version.find('@');
            let before = |stop: char| at.is_some_and(|pos| version.find(stop).is_none_or(|stop| pos < stop));
            if version.starts_with('@') || (before('(') && before(':')) {
                Ok(packages.resolve_key(version))
            } else {
                Ok(packages.resolve_parts(name, version))
            }
        }
    };
    let project_target = |name: &str, value: &str, base: &str| {
        let catalog = value.strip_prefix("catalog:").and_then(|catalog| catalogs.get(if catalog.is_empty() { "default" } else { catalog })?.get(name));
        let alias = catalog.and_then(Dependency::specifier).and_then(|specifier| specifier.strip_prefix("npm:")).and_then(package_name);
        let name = alias.unwrap_or(name);
        let value = catalog.and_then(Dependency::version).unwrap_or(value);
        match value.strip_prefix("workspace:") {
            Some(target) => {
                let package = package_name(target).unwrap_or(name);
                match (named.get(package).copied(), packages.file_packages.get(package).copied()) {
                    (Some(Unique::One(index)), None | Some(Unique::Many)) => Ok(Target::Project(index)),
                    (None | Some(Unique::Many), Some(Unique::One(slot))) => Ok(packages.target_by_slot(slot, true)),
                    _ => Err(invalid(serde::de::Error::custom(format_args!("cannot derive the workspace dependency {name} from {value}")))),
                }
            }
            None => keyed(name, value.strip_prefix("npm:").unwrap_or(value), base),
        }
    };

    let mut project_edges = iter::zip(&projects, &project_paths)
        .map(|(Project { path: _, name: _, targets }, at)| {
            targets
                .iter()
                .map(|(name, value)| project_target(name, value, at))
                .filter(|outcome| !matches!(outcome, Ok(Target::None)))
                .collect::<Result<Vec<_>, _>>()
        })
        .collect::<Result<Vec<_>, _>>()?;
    let mut local_edges = packages
        .entries
        .iter()
        .map(|kind| match kind {
            LocalKind::Directory { directory: _, deps } => deps
                .iter()
                .map(|(name, version)| keyed(name, version, &root))
                .filter(|outcome| !matches!(outcome, Ok(Target::None)))
                .collect::<Result<Vec<_>, _>>(),
            LocalKind::Tarball(_) => Ok(Vec::new()),
        })
        .collect::<Result<Vec<_>, _>>()?;

    let app = project_by_path.get(folder.as_str()).copied().ok_or_else(|| ImageError::Unlisted { folder: PathBuf::from(&folder), root: PathBuf::from(&root) })?;
    let mut seen_projects = vec![false; projects.len()];
    let mut seen_locals = vec![false; packages.entries.len()];
    if let Some(mark) = seen_projects.get_mut(app) {
        *mark = true;
    }
    let mut pending = vec![Visit::Project(app)];
    let mut externals = BTreeSet::new();
    iter::from_fn(|| {
        let visit = pending.pop()?;
        let edges = match visit {
            Visit::Project(index) => project_edges.get_mut(index).map(mem::take),
            Visit::Directory(index) => local_edges.get_mut(index).map(mem::take),
        };
        edges.into_iter().flatten().for_each(|target| match target {
            Target::Project(index) => {
                if let Some(mark @ false) = seen_projects.get_mut(index) {
                    *mark = true;
                    pending.push(Visit::Project(index));
                }
            }
            Target::Directory(index) => {
                if let Some(mark @ false) = seen_locals.get_mut(index) {
                    *mark = true;
                    pending.push(Visit::Directory(index));
                }
            }
            Target::Leaf(index) => {
                if let Some(mark) = seen_locals.get_mut(index) {
                    *mark = true;
                }
            }
            Target::External(path) => {
                externals.insert(path);
            }
            Target::None => {}
        });
        Some(())
    })
    .for_each(|()| {});

    let (folders, tarballs) = iter::zip(&seen_locals, &packages.entries).filter_map(|(&reached, kind)| reached.then_some(kind)).try_fold(
        (BTreeSet::new(), BTreeSet::new()),
        |(mut folders, mut tarballs), kind| match kind {
            LocalKind::Directory { directory, deps: _ } => {
                folders.insert(join_within(&root, directory)?);
                Ok((folders, tarballs))
            }
            LocalKind::Tarball(tarball) => {
                if let Some(file) = tarball.strip_prefix("file:") {
                    tarballs.insert(join_within(&root, file)?);
                }
                Ok((folders, tarballs))
            }
        },
    )?;

    let own = (folder != root).then(|| manifest(join(&folder, "package.json"), snapshot)).transpose()?.flatten();
    let (stated, pin) = match manifest(join(&root, "package.json"), snapshot)? {
        Some((path, Manifest { engines: Engines { node }, dev_engines: DevEngines { package_manager: declared }, package_manager })) =>
            (node.map(|range| (path.clone(), range)), Some((path, declared, package_manager))),
        None => (None, None),
    };
    let stated = own.and_then(|(path, Manifest { engines: Engines { node }, dev_engines: _, package_manager: _ })| node.map(|range| (path, range))).or(stated);
    let [newest, ..] = NODE;
    let image = match stated {
        Some((stating, range)) => RELEASES
            .iter()
            .filter(|(_, release)| range.satisfies(release))
            .max_by_key(|(_, release)| release)
            .map(|&(pin, _)| pin)
            .ok_or(ImageError::Unsatisfied { path: PathBuf::from(stating), tool: Tool::Node, range: Box::new(range) })?,
        None => newest,
    };
    let (path, declared, written) = pin.unwrap_or_else(|| (join(&root, "package.json"), None, None));
    let unmanaged = |field: PackageManagerField| ImageError::Unmanaged { path: PathBuf::from(&path), field };
    let manager = match (declared.and_then(|DeclaredEngine(engine)| engine), written) {
        (Some((name, Some(version), OnFail::Warn | OnFail::Error | OnFail::Download)), _) if name == "pnpm" => {
            let range = Range::parse(version.as_ref()).map_err(|SemverError| unmanaged(PackageManagerField::DevEngines))?;
            let held = recorded.as_deref().and_then(exact).filter(|locked| range.satisfies(locked)).or_else(|| exact(&version));
            held.ok_or_else(|| ImageError::Unsatisfied { path: PathBuf::from(&path), tool: Tool::Pnpm, range: Box::new(range) })
        }
        (Some((_, _, OnFail::Ignore | OnFail::Warn | OnFail::Error | OnFail::Download)), _) => Err(unmanaged(PackageManagerField::DevEngines)),
        (None, Some(written)) => written.strip_prefix("pnpm@").and_then(exact).ok_or_else(|| unmanaged(PackageManagerField::PackageManager)),
        (None, None) => Err(unmanaged(PackageManagerField::PackageManager)),
    }?;
    let images = Images { build: image, run: image, manager: Some(manager) };
    let files = iter::chain(find_present(&root, &FILES, snapshot), tarballs).chain(folders.iter().map(|at| join(at, "package.json"))).collect();
    let mut manifests = project_paths
        .iter()
        .filter(|&at| *at != root && !folders.contains(at))
        .map(|at| join(at, "package.json"))
        .collect::<BTreeSet<_>>();
    manifests.extend(folders);
    let sources = iter::zip(seen_projects, project_paths).filter_map(|(reached, at)| reached.then_some(at)).chain(externals).collect();
    Ok(Closure { root, files, manifests, sources, stubs: BTreeSet::new(), installed: true, images })
}
