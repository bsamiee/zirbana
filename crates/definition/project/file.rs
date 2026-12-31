use core::str::FromStr;
use std::collections::BTreeMap;
use std::path::Path;

use itertools::Itertools;
use schemars::JsonSchema;
use serde::de::value::MapAccessDeserializer;
use serde::de::{IgnoredAny, MapAccess};
use serde::{Deserialize, Deserializer};
use serde_untagged::UntaggedEnumVisitor;
use serde_with::{DeserializeFromStr, SerializeDisplay};
use strum::VariantNames;
use zirbana_service_manager::supervision::OnChange;

use crate::decoding::Peeked;
use crate::errors::{InvalidValue, Refusal};
use crate::names::text;
use crate::program::{Destination, Input};
use crate::reference::{Id, Kind};
use crate::schema::record;
use crate::values::{Derived, Expression};

// --- [VALUES] --------------------------------------------------------------------------

const ABSOLUTE: &str = r"(?:/[^/\x00]+)+";

// --- [TYPES] ---------------------------------------------------------------------------

#[record]
#[schemars(description = "File a program reads, with its owner, its mode and what the program needs when it changes.")]
pub struct ProgramFile {
    #[schemars(description = "Contents of the file. One private part makes all of it private.")]
    pub content: Expression,
    #[schemars(description = "Owner as `user` or `user:group`, each by name or number. Defaults to the user the program runs as.")]
    pub owner: Option<FileOwner> = None,
    #[schemars(description = "Permissions. Defaults to `0600` for private contents and `0644` for public ones.")]
    pub mode: Option<FileMode> = None,
    #[schemars(description = "What the program needs when the contents change while it runs. Another path, owner or mode restarts it.")]
    pub change: OnChange = OnChange::Restart,
}

impl From<FileContent> for ProgramFile {
    fn from(stated: FileContent) -> Self {
        match stated {
            FileContent::Content(content) => Self { content, .. },
            FileContent::File(file) => file,
        }
    }
}

#[derive(JsonSchema)]
#[schemars(untagged, description = "Contents of a file a program reads, alone or beside its owner, its mode and what the program needs when they change.")]
pub(crate) enum FileContent {
    Content(Expression),
    File(ProgramFile),
}

impl<'de> Deserialize<'de> for FileContent {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        UntaggedEnumVisitor::new()
            .expecting("contents, such as text or `secret`, or an object with `content`")
            .string(|text| Ok(Self::Content(text.into())))
            .i64(|number| Ok(Self::Content(number.into())))
            .bool(|flag| Ok(Self::Content(flag.into())))
            .map(|mut rest| {
                let first = rest.next_key::<String>()?;
                let form = first.clone().filter(|key| Derived::VARIANTS.contains(&key.as_str()));
                let value = form.map(|form| Expression::deserialize(MapAccessDeserializer::new(Peeked { first: Some(form), rest: &mut rest }))).transpose()?;
                let content = value.map(|value| rest.next_key::<IgnoredAny>().map(|more| more.is_none().then_some(value))).transpose()?.flatten();
                content.map_or_else(|| ProgramFile::deserialize(MapAccessDeserializer::new(Peeked { first, rest })).map(Self::File), |content| Ok(Self::Content(content)))
            })
            .deserialize(deserializer)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, DeserializeFromStr, SerializeDisplay, JsonSchema, derive_more::Display, crate::Rewrite)]
#[display("{_0:04o}")]
#[schemars(with = "String", description = "POSIX permission bits in octal, such as `0640`.", extend("pattern" = "^0?[0-7]{3}$"))]
#[expect(clippy::module_name_repetitions, reason = "`Mode` alone names no file permission where readers import it")]
pub struct FileMode(u16);

impl FileMode {
    pub const PRIVATE: Self = Self(0o600);
    pub const PUBLIC: Self = Self(0o644);

    pub fn bits(self) -> u32 { self.0.into() }
}

impl FromStr for FileMode {
    type Err = InvalidValue;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let digits = text.strip_prefix('0').filter(|rest| rest.len() == 3).unwrap_or(text);
        let is_octal = digits.len() == 3 && digits.bytes().all(|digit| matches!(digit, b'0'..=b'7'));
        u16::from_str_radix(digits, 8).ok().filter(|_| is_octal).map(Self).ok_or_else(|| InvalidValue::new("a file mode in octal such as `0640`", text))
    }
}

text! {
    FilePath(named "an absolute file path such as `/etc/shop.toml`, without empty components, dot components or NUL", ABSOLUTE)
        where |text: &str| text.split('/').all(|part| !matches!(part, "." | ".."));
    DaemonPath(named "an absolute file path, or one below the home folder such as `~/.config/shop.toml`", &format!("~?{ABSOLUTE}"))
        where |text: &str| FilePath::check(text.strip_prefix('~').unwrap_or(text)).is_ok();
    FileOwner(withheld "an owner such as `mosquitto` or `mosquitto:tls`: a user and an optional group, each by name or number", r"[^\x00-\x20\x7F:/]+(?::[^\x00-\x20\x7F:/]+)?");
    MountPath(named "an absolute directory other than the container's root, such as `/data`", ABSOLUTE) where |path: &str| path.parse::<FilePath>().is_ok();
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn check<'program, Value>(inputs: impl IntoIterator<Item = Input<'program, Value>>, mounts: &BTreeMap<MountPath, Id<{ Kind::Volume }>>) -> Vec<Refusal> {
    let files = inputs.into_iter().filter_map(|Input { at, destination, .. }| if let Destination::File(path, _) = destination { Some((Path::new(path), at)) } else { None });
    let files = files.sorted_by_key(|(path, _)| *path).collect_vec();
    let mounted = files.iter().filter_map(|(path, at)| {
        let mount = mounts.keys().map(|mount| Path::new::<str>(mount.as_ref())).find(|mount| path.starts_with(mount) || mount.starts_with(path))?;
        Some(at.clone().refuse(format!("a volume is mounted at `{}`. Place the file outside it", mount.display())))
    });
    let nested = files.iter().tuple_windows().filter(|((folder, _), (path, _))| path.starts_with(folder));
    let nested = nested.map(|((_, at), (path, inner))| at.clone().refuse(format!("`{}` lies below this path, which makes it a folder", path.display())).beside(inner.clone()));
    mounted.chain(nested).collect()
}
