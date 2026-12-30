use std::collections::BTreeSet;
use std::ffi::OsString;
use std::os::unix::ffi::OsStringExt;
use std::path::{Path, PathBuf};

use serde::Serialize;
use serde::de::DeserializeOwned;
use uuid::Uuid;
use zirbana_machine::commands::shell;
use zirbana_machine::{Machine, MachineError, ShellSession};

use crate::errors::{VolumeError, VolumeRefusal};

// --- [VALUES] --------------------------------------------------------------------------

const LOCK: &str = "lock";

const NAME: &str = r#"name() { tr -cs '0-9a-f-' '\n' <"$1/lock" | cut -c 1-36 | grep -m 1 .; }"#;

const READ: &str = r#"
    for folder do
        name= record= former=.
        while test "$name" != "$former"; do
            test -s "$folder/lock" || { name=; break; }
            former=$name name=$(name "$folder" || echo '?')
            record=$(cat -- "$folder/$name.json" 2>/dev/null) && break
        done
        test -n "$record" || test ! -e "$folder/$name.json" || cat -- "$folder/$name.json" >/dev/null || exit
        printf '%s\n' "${folder##*/}" "$name" "$record"
        (cd -- "$folder" 2>/dev/null && printf '%s ' *-*-*-*-*)
        echo
    done"#;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub(crate) enum Access {
    Read,
    Change,
    Create,
}

impl Access {
    const fn words(self) -> [&'static str; 2] {
        match self {
            Self::Read => ["-s", ""],
            Self::Change => ["-x", ""],
            Self::Create => ["-x", "create"],
        }
    }
}

#[derive(Debug)]
pub(crate) struct Page<'reply> {
    pub(crate) id: Option<Uuid>,
    folders: BTreeSet<Uuid>,
    name: Option<Uuid>,
    record: Result<&'reply [u8], VolumeRefusal>,
}

impl<'reply> Page<'reply> {
    pub(crate) fn read_all(reply: &'reply [u8]) -> Vec<Self> {
        let lines = reply.split(|&byte| byte == b'\n').collect::<Vec<_>>();
        let pages = lines.as_chunks::<4>().0.iter().map(|&[folder, name, record, folders]| Self {
            id: identity(folder),
            folders: folders.split(|&byte| byte == b' ').filter_map(identity).collect(),
            name: identity(name),
            record: match (name, record) {
                ([], _) => Err(VolumeRefusal::Missing),
                (_, []) => Err(VolumeRefusal::Unreadable),
                (_, record) => Ok(record),
            },
        });
        pages.collect()
    }

    pub(crate) fn decode<R: DeserializeOwned>(self, machine: &Machine) -> Result<Result<R, VolumeRefusal>, MachineError> {
        match self.record {
            Ok(record) => machine.decode("record of a volume", record).map(Ok),
            Err(refusal) => Ok(Err(refusal)),
        }
    }
}

#[derive(Debug)]
pub(crate) struct Ledger {
    pub(crate) folders: BTreeSet<Uuid>,
    machine: Machine,
    folder: PathBuf,
    name: Option<Uuid>,
    written: Vec<u8>,
    session: ShellSession,
}

impl Ledger {
    pub(crate) async fn while_locked<R: DeserializeOwned, T, E: From<VolumeError>>(
        machine: &Machine,
        folder: &Path,
        access: Access,
        work: impl AsyncFnOnce(Result<R, VolumeRefusal>, Self) -> Result<T, E>,
    ) -> Result<T, E> {
        const HOLD: &str = r#"
            folder=$1 access=$2 create=$3
            shift 3
            test -z "$create" || { mkdir -p -- "$folder" && : >>"$folder/lock"; } || exit
            if test -e "$folder/lock" && { true <>"$folder/lock" || test -e "$folder/lock"; } 2>/dev/null; then
                exec 9<>"$folder/lock"
                flock "$access" 9 || exit
            fi
            exec "$@""#;
        let wrapper = shell(HOLD).args([folder]).args(access.words());
        let working = async |session: ShellSession| {
            let (record, ledger) = Self::open(machine, folder, session).await?;
            work(record, ledger).await
        };
        machine.with_shell(&wrapper, working, |failure| VolumeError::from(failure).into()).await
    }

    async fn open<R: DeserializeOwned>(machine: &Machine, folder: &Path, session: ShellSession) -> Result<(Result<R, VolumeRefusal>, Self), VolumeError> {
        const HELD: &str = r#"test "$1/lock" -ef /dev/fd/9 || exit 0"#;
        let reply = session.exec(shell(&[HELD, NAME, READ].join("\n")).args([folder])).await?;
        let page = Page::read_all(&reply).into_iter().next().unwrap_or(Page { id: None, folders: BTreeSet::new(), name: None, record: Err(VolumeRefusal::Missing) });
        let written = page.record.as_ref().map_or_default(|record| record.to_vec());
        let ledger = Self { folders: page.folders.clone(), machine: machine.clone(), folder: folder.to_owned(), name: page.name, written, session };
        Ok((page.decode(machine)?, ledger))
    }

    pub(crate) async fn save(self, record: &impl Serialize, is_forced: bool) -> Result<(), VolumeError> {
        const SAVE: &str = r#"
            umask 077
            cd -- "$1" || exit
            next=$2 record=$3
            set -- *.json
            printf %s "$record" >"$next.json" && sync -- "$next.json" . || exit
            failure=$(printf %s "$next" | dd conv=notrunc,fsync status=none 2>&1 >&9) || { printf '%s\n%s' "$(name .)" "$failure"; exit 0; }
            rm -f -- "$@" 2>/dev/null || :"#;
        let Self { machine, folder, name, written, session, .. } = self;
        let bytes = serde_json::to_vec(record).map_err(|source| machine.failed("encode the record of a volume", Some(source.into())))?;
        if bytes == written && !is_forced {
            return Ok(());
        }
        let next = Uuid::new_v4();
        let words = [folder.clone().into_os_string(), next.to_string().into(), OsString::from_vec(bytes)];
        let refused = session.exec(shell(&[NAME, SAVE].join("\n")).args(words)).await?;
        let (host, lock) = (machine.host().into_owned(), folder.join(LOCK));
        match refused.split_once(|&byte| byte == b'\n') {
            None => Ok(()),
            Some((present, _)) if identity(present) != name && identity(present) != Some(next) => Err(VolumeError::Superseded { host, lock }),
            Some((_, reason)) => Err(VolumeError::Unwritten { host, lock, reason: String::from_utf8_lossy(reason).into_owned() }),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn look(machine: &Machine, folder: &Path) -> Result<Vec<u8>, MachineError> {
    const EACH: &str = r#"set -- "$1" "$1"/*-*-*-*-*"#;
    machine.exec(shell(&[NAME, EACH, READ].join("\n")).args([folder])).await
}

fn identity(name: &[u8]) -> Option<Uuid> { Uuid::try_parse_ascii(name).ok() }
