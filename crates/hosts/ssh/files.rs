use std::ffi::OsStr;
use std::path::Path;

use tokio::io::{AsyncRead, AsyncReadExt};

use crate::client::Client;
use crate::commands::{Privilege, describe};
use crate::errors::SshError;

// --- [VALUES] --------------------------------------------------------------------------

const ABSENT: u32 = 3;
const LENGTH: u32 = 65;

const READ: &str = r#"
    test -n "$1" || exec cat -- "$1"
    if test -e "$1" || test -L "$1"; then exec cat -- "$1"; fi
    case "$1" in /*) parent=$1;; *) parent=./$1;; esac
    while ! test -d "$parent"; do
        if test -e "$parent" || test -L "$parent"; then exec cat -- "$1"; fi
        parent=${parent%/*}
        parent=${parent:-/}
    done
    if test -x "$parent"; then exit "$2"; fi
    exec cat -- "$1"
"#;

const STAGE: &str = r#"
    set -e
    target=$1
    case "$target" in /*) :;; *) target=./$target;; esac
    name=${target##*/}
    case "$name" in ''|.|..) printf '%s: not a file path\n' "$1" >&2; exit 1;; esac
    parent=${target%/*}
    parent=${parent:-/}
    mkdir -p -- "$parent"
    staged=$(mktemp "$parent/.$name.XXXXXX")
    trap 'rm -f -- "$staged"' EXIT
    trap 'exit 1' HUP INT TERM
    cat > "$staged"
    actual=$(wc -c < "$staged")
    test "$actual" -eq "$3" || exit "$6"
    chmod "$2" "$staged"
    system=$(uname -s)
    case "$system" in
        Linux) sync "$staged";;
        *) sync;;
    esac
    case "$4:$system" in
        create:*)
            publish() {
                if command -v link >/dev/null 2>&1; then link "$staged" "$1"; else ln -T -- "$staged" "$1"; fi
            }
            publish "$target" || { if test -e "$target" || test -L "$target"; then exit "$5"; fi; exit 1; }
            rm -f -- "$staged"
            ;;
        replace:Linux) mv -fT -- "$staged" "$target";;
        replace:*) perl -e 'rename($ARGV[0], $ARGV[1]) or die "$ARGV[1]: $!\n"' "$staged" "$target";;
    esac
    case "$system" in
        Linux) sync "$parent";;
        *) sync;;
    esac
"#;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug)]
pub struct WriteOptions {
    pub mode: u32,
    pub privilege: Privilege,
    pub create_new: bool,
}

impl Default for WriteOptions {
    fn default() -> Self { Self { mode: 0o644, privilege: Privilege::User, create_new: false } }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Client {
    pub async fn read_file(&self, path: &Path, privilege: Privilege) -> Result<Option<Vec<u8>>, SshError> {
        let absent = ABSENT.to_string();
        let command = self.command(["sh", "-c", READ, "sh"].map(OsStr::new).into_iter().chain([path.as_os_str(), OsStr::new(&absent)]), privilege)?;
        let read = self.exchange(&command, async |_| Ok(())).await?;
        match read.status {
            ABSENT => Ok(None),
            _ => read.require_success(self.host(), || describe(&command)).map(|output| Some(output.stdout)),
        }
    }

    pub async fn write_file(&self, path: &Path, bytes: &[u8], options: WriteOptions) -> Result<(), SshError> { self.write_stream(path, bytes.len(), bytes, options).await }

    pub async fn write_stream(&self, path: &Path, size: usize, input: impl AsyncRead + Unpin, options: WriteOptions) -> Result<(), SshError> {
        let [mode, expected, collision, length] = [format!("{:o}", options.mode & 0o7777), size.to_string(), ABSENT.to_string(), LENGTH.to_string()];
        let effect = if options.create_new { "create" } else { "replace" };
        let stage = ["sh", "-c", STAGE, "sh"].map(OsStr::new).into_iter().chain([path.as_os_str()]).chain([mode.as_str(), &expected, effect, &collision, &length].map(OsStr::new));
        let command = self.command(stage, options.privilege)?;
        let maximum = u64::try_from(size).unwrap_or(u64::MAX).saturating_add(1);
        let transferred = self.exchange(&command, async |write| write.data(input.take(maximum)).await).await?;
        match transferred.status {
            LENGTH => Err(SshError::FileLength { host: self.host().to_owned(), path: path.to_owned(), expected: size }),
            ABSENT if options.create_new => Err(SshError::FileExists { host: self.host().to_owned(), path: path.to_owned() }),
            _ => transferred.require_success(self.host(), || describe(&command)).map(drop),
        }
    }
}
