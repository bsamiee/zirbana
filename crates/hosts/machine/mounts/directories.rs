use core::pin::pin;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{OsStr, OsString};
use std::os::unix::ffi::OsStringExt;
use std::path::{Component, Path};

use base64::{Engine, engine::general_purpose::STANDARD};
use futures::{TryStreamExt, future, stream};
use itertools::{Either, Itertools};
use serde::{Serialize, de::DeserializeOwned};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};

use super::{DirectoryChange, Mount};
use crate::commands::{Privilege, shell};
use crate::{Machine, MachineError};

// --- [VALUES] --------------------------------------------------------------------------

const DIRECTORIES: &str = r#"
    set -e
    export TZ=UTC
    mount=$1 uuid=$2 format=$3 catalog=$4
    refuse() { printf '%s: %s\n' "$mount" "$1" >&2; exit 1; }
    cd -P -- "$mount"
    test "$PWD" = "$mount" || refuse "the mount path is redirected"
    exec 9<.
    flock 9
    attached() {
        test . -ef "$mount" || refuse "the mount changed"
        device=$(blkid -c /dev/null -t "UUID=$uuid" -o device)
        source=$(findmnt --noheadings --output SOURCE --types "$format" --mountpoint "$mount")
        test "$device" -ef "$source" || refuse "the device differs from filesystem $uuid"
        expected_device=$(stat -Lc %r -- "$device")
        test "$expected_device" = "$(stat -c %d .)" || refuse "filesystem $uuid is covered by another mount"
    }
    isolated() {
        for child do
            directory=${mount%/}/$child/ awk '
                {
                    target = $5 "/"
                    gsub(/\\040/, " ", target)
                    gsub(/\\011/, "\t", target)
                    gsub(/\\012/, "\n", target)
                    gsub(/\\134/, "\\\\", target)
                }
                index(target, ENVIRON["directory"]) == 1 { exit 1 }
            ' /proc/self/mountinfo || refuse "cannot isolate $child from other mounts"
        done
    }
    directory() {
        test ! -L "$1" || refuse "$1 is a symbolic link"
        test ! -e "$1" || test -d "$1" || refuse "$1 is not a directory"
    }
    read_owner() {
        test ! -L "$1" || refuse "$1 is a symbolic link"
        test -f "$1" || refuse "$1 is not a regular file"
        { IFS= read -r original; IFS= read -r held; } <"$1"
        test -n "$original" && test -n "$held" || refuse "$1 has no directory identity"
    }
    attached
    directory "$catalog"
    isolated "$catalog"
    for entry in "$catalog"/*; do
        directory "$entry"
        receipt=$entry/owner
        test -e "$receipt" || test -L "$receipt" || continue
        read_owner "$receipt"
        printf '%s\0%s\n%s\0' "${entry##*/}" "$original" "$held"
    done
    for child in *; do
        test -e "$child" || test -L "$child" || continue
        test -e "$catalog/$child/owner" || printf '%s\0' "$child"
    done | xargs -0r stat --printf='%n\0%i %w\n\0' --
    printf '\0'
    IFS= read -r action
    case $action in inspect) exit 0;; esac
    IFS= read -r name
    IFS= read -r record
    IFS= read -r expected
    IFS= read -r previous
    attached
    entry=$catalog/$name
    receipt=$entry/owner next=$entry/next pending=$entry/pending retired=$entry/retired
    directory "$catalog"
    directory "$entry"
    isolated "$catalog" "$name"
    location=
    for path in "$name" "$pending" "$retired"; do
        directory "$path"
        test -d "$path" || continue
        test -z "$location" || refuse "conflicting directories for $name"
        location=$path
    done
    identity() {
        actual=$(stat -c '%i %w' -- "$1")
        case $actual in *' -') refuse "$1 has no creation time";; esac
        test -z "$original" || test "$actual" = "$original" || refuse "$1 replaced the recorded directory"
    }
    original= held=
    case $previous in
        "") test ! -e "$receipt" && test ! -L "$receipt" || refuse "$name acquired an owner";;
        *)
            read_owner "$receipt"
            test "$expected" = "$original" && test "$previous" = "$held" || refuse "$name changed ownership"
            test -z "$location" || identity "$location";;
    esac
    move() {
        mv -nT -- "$1" "$2"
        test ! -e "$1" || refuse "$2 is occupied"
        sync -- . "$entry"
    }
    case $action in
        read)
            test -n "$original" || refuse "$name has no owner"
            test "$location" = "$name" || refuse "$name is not available"
            exit 0;;
        remove|preview)
            test -n "$location$original" || exit 0
            test -n "$original" || refuse "$name has no owner"
            test "$action" = remove || exit 0
            case $location in
                "") ;;
                "$retired") sync -- . "$entry";;
                *) move "$location" "$retired"; identity "$retired";;
            esac
            test -z "$location" || rm -rf --one-file-system -- "$retired"
            sync -- "$entry"
            rm -f -- "$next"
            rm -- "$receipt"
            sync -- "$entry"
            rmdir -- "$entry"
            sync -- "$catalog"
            exit 0;;
        create)
            test -z "$expected" || refuse "$name was already occupied"
            case $location in
                "") ;;
                "$pending") rmdir -- "$pending";;
                *) refuse "$name is occupied";;
            esac
            mkdir -m 700 -p -- "$catalog" "$entry"
            mkdir -- "$pending"
            sync -- "$pending" "$entry" "$catalog" .
            location=$pending
            identity "$location";;
        keep)
            case $location in
                "$name") ;;
                "$pending") test -n "$original" || refuse "$name has no owner";;
                "$retired") refuse "$name is being removed";;
                *) refuse "$name is missing";;
            esac
            test -n "$original" || {
                identity "$location"
                test "$actual" = "$expected" || refuse "$name changed before enrollment"
                mkdir -m 700 -p -- "$catalog" "$entry"
                sync -- "$entry" "$catalog" .
            };;
        *) refuse "unknown directory operation";;
    esac
    test "$held" = "$record" || {
        rm -f -- "$next"
        printf '%s\n%s\n' "$actual" "$record" >"$next"
        sync -- "$next"
        mv -T -- "$next" "$receipt"
    }
    sync -- "$entry" .
    test "$location" != "$pending" || move "$pending" "$name""#;

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Mount {
    pub async fn directories<T, R, E>(
        &self,
        machine: &Machine,
        catalog: &Path,
        decide: impl AsyncFnOnce(&BTreeMap<String, T>, &BTreeSet<OsString>) -> Result<(R, DirectoryChange<T>), E>,
    ) -> Result<R, E>
    where
        T: Serialize + DeserializeOwned,
        E: From<MachineError>,
    {
        matches!(catalog.components().next(), Some(Component::Normal(part)) if part == catalog.as_os_str() && part.as_encoded_bytes().starts_with(b"."))
            .ok_or_else(|| machine.malformed("hidden directory catalog name", None))?;
        let command = shell(DIRECTORIES, [self.path.as_path(), Path::new(&self.uuid.to_string()), Path::new(&self.format.to_string()), catalog]);
        let mut process = machine.hold(command, Privilege::Root).await?.fail_on_exit_status();
        let decision = async {
            let missing = || machine.malformed("directory catalog", None);
            let receipts = stream::try_unfold(BufReader::new(&mut process).split(0), async |mut fields| {
                let key = fields.next_segment().await?.ok_or_else(missing)?;
                let [_, ..] = key.as_slice() else { return Ok::<_, MachineError>(None) };
                let raw = fields.next_segment().await?.ok_or_else(missing)?;
                let receipt = String::from_utf8(raw).map_err(|source| machine.malformed("directory receipt", Some(source.into())))?;
                Ok(Some(((OsString::from_vec(key), receipt), fields)))
            })
            .try_collect::<BTreeMap<_, _>>()
            .await?;
            let (untracked, records) = receipts
                .iter()
                .map(|(name, entry)| {
                    let (_, encoded) = entry.split_once('\n').ok_or_else(missing)?;
                    match encoded {
                        "" => Ok::<_, MachineError>(Either::Left(name.clone())),
                        _ => {
                            let name = name.to_str().ok_or_else(|| machine.malformed("directory name", None))?;
                            let bytes = STANDARD.decode(encoded).map_err(|source| machine.malformed(name, Some(source.into())))?;
                            Ok(Either::Right((name.to_owned(), machine.decode(name, &bytes)?)))
                        }
                    }
                })
                .process_results(|entries| entries.partition_map(core::convert::identity))?;
            let choosing = async { decide(&records, &untracked).await };
            let (result, change) = match future::select(pin!(process.read_u8()), pin!(choosing)).await {
                future::Either::Left((ended, _)) => return Err(ended.map_or_else(MachineError::from, |_| machine.malformed("directory lock", None)).into()),
                future::Either::Right((choice, _)) => choice?,
            };
            Ok::<_, E>((result, change.request(machine, &receipts)?))
        }
        .await;
        let request = decision.as_ref().map_or("", |(_, request)| request.as_str());
        let completed = process.success(request.as_bytes()).await;
        let (result, _) = decision?;
        completed?;
        Ok(result)
    }
}

impl<T: Serialize> DirectoryChange<T> {
    fn request(&self, machine: &Machine, receipts: &BTreeMap<OsString, String>) -> Result<String, MachineError> {
        let (action, name, record) = match self {
            Self::Inspect => return Ok("inspect\n".to_owned()),
            Self::Read { name } => ("read", name, None),
            Self::Create { name, record } => ("create", name, Some(record)),
            Self::Keep { name, record } => ("keep", name, Some(record)),
            Self::PreviewRemoval { name } => ("preview", name, None),
            Self::Remove { name } => ("remove", name, None),
        };
        (!name.is_empty() && !name.starts_with('.') && !name.contains(['/', '\0', '\n'])).ok_or_else(|| machine.malformed("managed directory name", None))?;
        let bytes = record.map(serde_json::to_vec).transpose().map_err(|source| machine.malformed(name, Some(source.into())))?.unwrap_or_default();
        let previous = receipts.get(OsStr::new(name)).map_or("\n", String::as_str);
        Ok(format!("{action}\n{name}\n{}\n{previous}\n", STANDARD.encode(bytes)))
    }
}
