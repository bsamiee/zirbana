use core::iter;
use std::ffi::{OsStr, OsString};
use std::os::unix::ffi::{OsStrExt as _, OsStringExt as _};
use std::path::Path;

use nonempty_collections::{NEVec, nev};
use semver::Version;
use zirbana_document::UserName;

use crate::PlanError;

// --- [CONSTANTS] -----------------------------------------------------------------------

pub const SCRIPT: &str = "https://raw.githubusercontent.com/docker/docker-install/8ad27bd3ac871feabe62f1d926c4067800c1732f/install.sh";

pub const SCRIPT_SHA256: &str = "77f623a9f23857ebc45a50e37696fc406e3a60bda4ef17399444f792ecf8895d";

pub const RELEASE: Version = Version::new(29, 10, 1);

pub const GROUP: &str = "docker";

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Login {
    pub name: UserName,
    pub uid: u32,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn login(passwd: &str, uid: u32) -> Option<Login> {
    passwd.lines().find_map(|line| match line.split(':').next_chunk().ok()? {
        #[cfg_attr(dylint_lib = "rasm_lints", expect(discarded_error, reason = "A name `UserName` refuses is no login `usermod` can be handed, so it answers as a user id with no entry"))]
        [name, _, id] if id.parse() == Ok(uid) => name.parse::<UserName>().ok().map(|name| Login { name, uid }),
        [_, _, _] => None,
    })
}

#[must_use]
pub fn installing(script: &Path, login: &Login, terminal: bool) -> NEVec<NEVec<OsString>> {
    let install = nev![OsString::from("sh"), script.as_os_str().to_owned(), OsString::from("--version"), OsString::from(RELEASE.to_string())];
    let join = nev![OsString::from("usermod"), OsString::from("-aG"), OsString::from(GROUP), OsString::from(login.name.as_ref())];
    let prompt = (!terminal).then_some(OsStr::new("-n"));
    let escalated = |step: NEVec<OsString>| NEVec::from((OsString::from("sudo"), iter::chain(prompt.map(OsStr::to_owned), step).collect()));
    if login.uid == 0 { nev![install] } else { nev![escalated(install), escalated(join)] }
}

pub fn regrouped(groups: &str, login: &Login, held: &[u32], invocation: impl IntoIterator<Item: AsRef<OsStr>>) -> Result<[OsString; 4], PlanError> {
    let listed = groups.lines().find_map(|line| match line.split(':').next_chunk().ok()? {
        [GROUP, _, id, members] if members.split(',').any(|member| member == login.name.as_ref()) => Some(id.parse::<u32>()),
        [_, _, _, _] => None,
    });
    match listed.transpose()? {
        None => Err(PlanError::Unlisted { user: login.name.as_ref().to_owned() }),
        Some(id) if held.contains(&id) => Err(PlanError::Grouped),
        Some(_) => {
            let words = invocation.into_iter().collect::<Vec<_>>();
            let line = shlex::bytes::try_join(iter::chain([b"exec".as_slice()], words.iter().map(|word| word.as_ref().as_bytes())))?;
            Ok([OsString::from("sg"), OsString::from(GROUP), OsString::from("-c"), OsString::from_vec(line)])
        }
    }
}
