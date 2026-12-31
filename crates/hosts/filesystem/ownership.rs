use core::str::FromStr;
use std::io::{self, ErrorKind};
use std::{fs::Metadata, os::unix::fs::MetadataExt, path::Path};

use fs_err::os::unix::fs::chown;
use nix::unistd::{Gid, Group, Uid, User};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, derive_more::Display)]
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

    fn is(&self, id: u32, name: &str) -> bool {
        match self {
            Self::Id(stated) => *stated == id,
            Self::Name(stated) => stated == name,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, derive_more::Display)]
#[display("{user}{}", group.as_ref().map_or_default(|group| format!(":{group}")))]
pub struct Owner {
    user: Account,
    group: Option<Account>,
}

impl Owner {
    pub fn give(&self, path: &Path) -> io::Result<()> {
        let unknown = || io::Error::new(ErrorKind::InvalidInput, format!("this computer does not know the owner `{self}`"));
        let (user, login_group) = match &self.user {
            Account::Id(id) => (*id, User::from_uid(Uid::from_raw(*id))?.map_or(0, |entry| entry.gid.as_raw())),
            Account::Name(name) => User::from_name(name)?.map(|entry| (entry.uid.as_raw(), entry.gid.as_raw())).ok_or_else(unknown)?,
        };
        let group = match &self.group {
            None => login_group,
            Some(Account::Id(id)) => *id,
            Some(Account::Name(name)) => Group::from_name(name)?.ok_or_else(unknown)?.gid.as_raw(),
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ownership {
    pub user: u32,
    pub user_name: String,
    pub group: u32,
    pub group_name: String,
    pub login_group: u32,
    pub is_own: bool,
}

impl Ownership {
    pub fn read(metadata: &Metadata, own: u32) -> io::Result<Self> {
        let (user, group) = (User::from_uid(Uid::from_raw(metadata.uid()))?, Group::from_gid(Gid::from_raw(metadata.gid()))?);
        let login_group = user.as_ref().map_or(0, |entry| entry.gid.as_raw());
        let [user_name, group_name] = [user.map(|entry| entry.name), group.map(|entry| entry.name)].map(Option::unwrap_or_default);
        Ok(Self { user: metadata.uid(), user_name, group: metadata.gid(), group_name, login_group, is_own: metadata.uid() == own })
    }

    pub fn is(&self, owner: Option<&Owner>) -> bool {
        let Some(owner) = owner else { return self.is_own };
        let is_in_group = owner.group.as_ref().map_or(self.group == self.login_group, |group| group.is(self.group, &self.group_name));
        is_in_group && owner.user.is(self.user, &self.user_name)
    }
}

impl From<Ownership> for Owner {
    fn from(Ownership { user, group, .. }: Ownership) -> Self { Self { user: Account::Id(user), group: Some(Account::Id(group)) } }
}
