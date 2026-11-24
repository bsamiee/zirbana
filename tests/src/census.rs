//! Census: what each crate of the workspace holds, counted from its syntax tree and kept as one snapshot a review reads, and what each pure crate links.

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::PathBuf;

use cargo_metadata::{DependencyKind, MetadataCommand};
use ignore::WalkBuilder;
use ignore::types::TypesBuilder;
use rstest::rstest;
use serde::Serialize;
use syn::visit::{self, Visit};
use syn::{Item, Signature, Visibility};

#[derive(Debug, Default, PartialEq, Eq, Serialize)]
struct Counts {
    dependencies: usize,
    files: usize,
    lines: usize,
    structs: usize,
    enums: usize,
    variants: usize,
    traits: usize,
    aliases: usize,
    functions: usize,
    public: usize,
}

impl<'ast> Visit<'ast> for Counts {
    fn visit_item(&mut self, node: &'ast Item) {
        match node {
            Item::Enum(item) => {
                self.enums += 1;
                self.variants += item.variants.len();
            }
            Item::Struct(_) => self.structs += 1,
            Item::Trait(_) => self.traits += 1,
            Item::Type(_) | Item::TraitAlias(_) => self.aliases += 1,
            _ => {}
        }
        visit::visit_item(self, node);
    }

    fn visit_signature(&mut self, node: &'ast Signature) {
        self.functions += 1;
        visit::visit_signature(self, node);
    }

    fn visit_visibility(&mut self, node: &'ast Visibility) {
        self.public += match node {
            Visibility::Public(_) => 1,
            Visibility::Restricted(_) | Visibility::Inherited => 0,
        };
    }
}

#[derive(Debug, thiserror::Error)]
enum CensusError {
    #[error(transparent)]
    Workspace(#[from] cargo_metadata::Error),
    #[error(transparent)]
    Walk(#[from] ignore::Error),
    #[error(transparent)]
    Read(#[from] io::Error),
    #[error("unparsable: {}", path.display())]
    Parse { path: PathBuf, source: syn::Error },
}

fn counted(mut counts: Counts, source: &str) -> Result<Counts, syn::Error> {
    counts.visit_file(&syn::parse_file(source)?);
    Ok(Counts { files: counts.files + 1, lines: counts.lines + source.lines().count(), ..counts })
}

fn census() -> Result<BTreeMap<String, Counts>, CensusError> {
    let rust = TypesBuilder::new().add_defaults().select("rust").build()?;
    MetadataCommand::new()
        .no_deps()
        .exec()?
        .packages
        .into_iter()
        .map(|package| {
            WalkBuilder::new(package.manifest_path.with_file_name(""))
                .git_global(false)
                .git_exclude(false)
                .types(rust.clone())
                .build()
                .filter(|entry| entry.as_ref().map_or(true, |entry| entry.file_type().is_some_and(|kind| kind.is_file())))
                .try_fold(Counts { dependencies: package.dependencies.iter().map(|dependency| &dependency.name).collect::<BTreeSet<_>>().len(), ..Counts::default() }, |counts, entry| {
                    let path = entry?.into_path();
                    counted(counts, &fs_err::read_to_string(&path)?).map_err(|source| CensusError::Parse { path, source })
                })
                .map(|counts| (package.name.into_inner(), counts))
        })
        .collect()
}

#[test]
fn pure_crates_reach_no_crate_that_does_io() -> Result<(), cargo_metadata::Error> {
    const PURE: [&str; 6] = ["zirbana-types", "zirbana-resolver", "zirbana-planner", "zirbana-catalog", "zirbana-providers", "zirbana-codegen"];
    const EFFECTS: [&str; 4] = ["tokio", "fs-err", "ignore", "cargo_metadata"];
    let metadata = MetadataCommand::new().exec()?;
    let linked = metadata
        .resolve
        .iter()
        .flat_map(|resolve| &resolve.nodes)
        .map(|node| (&node.id, node.deps.iter().filter(|dep| dep.dep_kinds.iter().any(|info| info.kind != DependencyKind::Development)).map(|dep| &dep.pkg).collect::<Vec<_>>()))
        .collect::<BTreeMap<_, _>>();
    let reached = metadata
        .workspace_packages()
        .into_iter()
        .filter(|package| PURE.contains(&package.name.as_str()))
        .flat_map(|package| {
            let (mut seen, mut pending) = (BTreeSet::new(), vec![&package.id]);
            while let Some(id) = pending.pop() {
                if seen.insert(id) {
                    pending.extend(linked.get(id).into_iter().flatten());
                }
            }
            seen.into_iter().map(|id| metadata[id].name.as_str()).filter(|name| EFFECTS.contains(name)).map(|name| (package.name.as_str(), name))
        })
        .collect::<Vec<_>>();
    assert_eq!(reached, Vec::<(&str, &str)>::new(), "a pure crate links, through any normal or build edge, a crate whose work is I/O");
    Ok(())
}

#[rstest]
#[case::items(
    concat!(
        "pub use core::fmt::Debug;\n",
        "pub struct Held { pub name: u8 }\n",
        "enum Empty {}\n",
        "enum Kind { One, Two }\n",
        "enum Quarter { First, Second, Third, Fourth }\n",
        "trait Named { fn name(&self) -> u8; fn plain() {} }\n",
        "pub trait Labelled = Named;\n",
        "type Short = u8;\n",
        "pub fn stated() { let closure = |value: u8| value; let _ = closure(1); }\n",
        "impl Held { pub fn inner(&self) {} }\n",
        "mod nested { pub(crate) struct Deep; pub(super) type Narrow = u8; fn body() { enum Local { Only } } }\n",
    ),
    Counts { dependencies: 11, files: 3, lines: 41, structs: 5, enums: 8, variants: 12, traits: 7, aliases: 10, functions: 13, public: 15 },
)]
#[case::empty("", Counts { dependencies: 11, files: 3, lines: 30, structs: 3, enums: 4, variants: 5, traits: 6, aliases: 7, functions: 8, public: 9 })]
fn counted_file_adds_its_hand_count_to_what_its_crate_holds(#[case] source: &str, #[case] expected: Counts) -> Result<(), syn::Error> {
    let held = Counts { dependencies: 11, files: 2, lines: 30, structs: 3, enums: 4, variants: 5, traits: 6, aliases: 7, functions: 8, public: 9 };
    assert_eq!(counted(held, source)?, expected, "source:\n{source}");
    Ok(())
}

#[test]
fn unparsable_file_is_refused_in_place_of_counted() {
    assert_eq!(counted(Counts::default(), "struct {").ok(), None, "a file syn cannot parse fails the census");
}

#[test]
fn census_matches_its_snapshot() -> Result<(), CensusError> {
    let members = census()?;
    insta::with_settings!({ snapshot_path => "../fixtures", prepend_module_to_snapshot => false }, { insta::assert_json_snapshot!("census", members) });
    Ok(())
}
