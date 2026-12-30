use core::{fmt, str::FromStr};
use std::io::{self, ErrorKind};
use std::path::Path;

use fs_err::os::unix::fs::chown;
use nix::unistd::{Group, Uid, User};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum Account {
    Id(u32),
    Name(String),
}

impl Account {
    fn parse(text: &str) -> Option<Self> {
        if text.bytes().all(|byte| byte.is_ascii_digit()) {
            text.parse().ok().filter(|&id| id != u32::MAX).map(Self::Id)
        } else {
            let is_name = !text.contains(|sign: char| sign.is_ascii_control() || matches!(sign, ' ' | ':' | '/'));
            is_name.then(|| Self::Name(text.to_owned()))
        }
    }
}

impl fmt::Display for Account {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Id(id) => write!(formatter, "{id}"),
            Self::Name(name) => formatter.write_str(name),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Owner {
    user: Account,
    group: Option<Account>,
}

impl Owner {
    pub fn give(&self, path: &Path) -> io::Result<()> {
        let unknown = || io::Error::new(ErrorKind::InvalidInput, format!("this computer does not know the owner `{self}`"));
        let group = self.group.as_ref().map(|group| match group {
            Account::Id(id) => Ok(*id),
            Account::Name(name) => Group::from_name(name)?.map(|entry| entry.gid.as_raw()).ok_or_else(unknown),
        });
        let (user, group) = match (&self.user, group.transpose()?) {
            (Account::Id(user), Some(group)) => (*user, group),
            (Account::Id(user), None) => (*user, User::from_uid(Uid::from_raw(*user))?.map_or(0, |entry| entry.gid.as_raw())),
            (Account::Name(name), group) => {
                let entry = User::from_name(name)?.ok_or_else(unknown)?;
                (entry.uid.as_raw(), group.unwrap_or(entry.gid.as_raw()))
            }
        };
        chown(path, Some(user), Some(group))
    }
}

impl FromStr for Owner {
    type Err = io::Error;

    fn from_str(text: &str) -> io::Result<Self> {
        let owner = match text.split_once(':') {
            Some((user, group)) => Account::parse(user).zip(Account::parse(group)).map(|(user, group)| Self { user, group: Some(group) }),
            None => Account::parse(text).map(|user| Self { user, group: None }),
        };
        owner.ok_or_else(|| io::Error::new(ErrorKind::InvalidInput, "expected an owner such as `mosquitto` or `mosquitto:tls`: a user and an optional group, each by name or number"))
    }
}

impl fmt::Display for Owner {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}", self.user)?;
        self.group.iter().try_for_each(|group| write!(formatter, ":{group}"))
    }
}
