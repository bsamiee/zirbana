//! Per language: builders of a declaring package, and the file each app reads its resources through.
#![feature(deref_patterns, iterator_try_collect, normalize_lexically)]

use std::collections::BTreeMap;

use serde_json::Value;
use zirbana_catalog::{Category, Member, Property};
use zirbana_types::{Key, Name};

pub mod csharp;
mod description;
pub mod python;
mod refusal;
pub mod rust;
mod schema;
pub mod typescript;

pub use refusal::{CodegenError, Fault, Named, Unbuilt, Unmade};

/// One app as each language's writer of its file reads it (decision 471).
///
/// It holds each key of its `needs` and of its settings once, in the order of the keys, which its file lists them in, each with the variable of
/// each value, whose name the document computes.
#[derive(Debug)]
pub struct App {
    /// The app's name, which a refusal of its file names in the `exec` command that starts it.
    pub name: Name,
    pub needs: BTreeMap<Key, Need>,
    pub settings: BTreeMap<Key, Setting>,
}

/// What a key of `needs` names, and each property it gives with the variable holding it.
#[derive(Debug)]
pub struct Need {
    pub needed: Needed,
    pub variables: Vec<(Property, String)>,
}

/// What a key of `needs` names: a share of a part, or another app's process (decision 533).
#[derive(Debug)]
pub enum Needed {
    /// A share of a part of `category`, on the member its request resolved to, with that request in its document form, which a fixture takes.
    Share {
        category: Category,
        member: Member,
        request: Value,
    },
    Process,
}

/// The variable holding a setting, and whether it is a secret, which a printed record hides (decision 500).
#[derive(Debug)]
pub struct Setting {
    pub variable: String,
    pub secret: bool,
}
