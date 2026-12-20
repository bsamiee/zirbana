use std::ffi::{OsStr, OsString};
use std::fs::Permissions;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use crate::exec::Privilege;
use crate::connection::Connection;
use crate::error::SshError;

const STAGED: &str = concat!(
    r#"parent=$(dirname -- "$1") && mkdir -p -- "$parent" && staged=$(mktemp -- "$parent/.${1##*/}.XXXXXX") && trap 'rm -f -- "$staged"' EXIT && cat > "$staged" && "#,
    r#"test "$(wc -c < "$staged")" -eq "$3" && chmod "$2" "$staged" && system=$(uname -s) && "#,
    r#"case "$system" in Linux) sync "$staged" && mv -fT -- "$staged" "$1" && sync "$parent";; *) test ! -d "$1" && sync && mv -fh -- "$staged" "$1" && sync;; esac"#,
);

pub fn install_command(path: &Path, mode: &Permissions, size: usize) -> [OsString; 7] {
    let octal = format!("{:o}", mode.mode() & 0o7777);
    let size = size.to_string();
    [OsStr::new("sh"), OsStr::new("-c"), OsStr::new(STAGED), OsStr::new("sh"), path.as_os_str(), OsStr::new(&octal), OsStr::new(&size)].map(OsStr::to_owned)
}

impl Connection {
    pub async fn write_file(&self, path: &Path, mode: &Permissions, privilege: Privilege, bytes: &[u8]) -> Result<(), SshError> {
        self.exec(install_command(path, mode, bytes.len()), bytes, privilege).await.map(drop)
    }
}
