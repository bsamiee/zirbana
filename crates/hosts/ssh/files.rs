use std::ffi::{OsStr, OsString};
use std::path::Path;

use tokio::io::{AsyncRead, AsyncReadExt};

use crate::client::Client;
use crate::commands::{Privilege, describe};
use crate::errors::SshError;

// --- [VALUES] --------------------------------------------------------------------------

const ABSENT: u32 = 3;
const LENGTH: u32 = 65;
const SYNC: u32 = 74;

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
            rm -f -- "$staged" || exit "$7"
            ;;
        replace:Linux) mv -fT -- "$staged" "$target";;
        replace:*) perl -e 'rename($ARGV[0], $ARGV[1]) or die "$ARGV[1]: $!\n"' "$staged" "$target";;
    esac
    case "$system" in
        Linux) sync "$parent" || exit "$7";;
        *) sync || exit "$7";;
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

impl WriteOptions {
    #[must_use]
    pub fn command(self, path: &Path, size: usize) -> [OsString; 11] {
        let mode = format!("{:o}", self.mode & 0o7777);
        let size = size.to_string();
        let collision = ABSENT.to_string();
        let length = LENGTH.to_string();
        let sync = SYNC.to_string();
        let effect = if self.create_new { "create" } else { "replace" };
        [
            OsStr::new("sh"),
            OsStr::new("-c"),
            OsStr::new(STAGE),
            OsStr::new("sh"),
            path.as_os_str(),
            OsStr::new(&mode),
            OsStr::new(&size),
            OsStr::new(effect),
            OsStr::new(&collision),
            OsStr::new(&length),
            OsStr::new(&sync),
        ]
        .map(OsStr::to_owned)
    }

    #[must_use]
    pub const fn is_conflict(status: u32) -> bool { status == ABSENT }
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
        let command = self.command(options.command(path, size), options.privilege)?;
        let maximum = u64::try_from(size).unwrap_or(u64::MAX).saturating_add(1);
        let transferred = self.exchange(&command, async |write| write.data(input.take(maximum)).await).await?;
        match transferred.status {
            LENGTH => Err(SshError::FileLength { host: self.host().to_owned(), path: path.to_owned(), expected: size }),
            SYNC => Err(SshError::FileSync { host: self.host().to_owned(), path: path.to_owned(), stderr: String::from_utf8_lossy_owned(transferred.stderr) }),
            status if options.create_new && WriteOptions::is_conflict(status) => Err(SshError::FileExists { host: self.host().to_owned(), path: path.to_owned() }),
            _ => transferred.require_success(self.host(), || describe(&command)).map(drop),
        }
    }
}
