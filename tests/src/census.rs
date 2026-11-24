//! Census: what each crate of the workspace holds, counted from its syntax tree and kept as one snapshot a review reads.

use std::collections::BTreeMap;
use std::io;
use std::path::PathBuf;

use cargo_metadata::{DependencyKind, MetadataCommand};
use derive_more::Add;
use ignore::WalkBuilder;
use ignore::types::TypesBuilder;
use serde::Serialize;
use syn::visit::{self, Visit};
use syn::{ItemEnum, ItemStruct, ItemTrait, ItemType, Signature, Variant, Visibility};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Add, Serialize)]
struct Counts {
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
    fn visit_item_enum(&mut self, node: &'ast ItemEnum) {
        self.enums += 1;
        visit::visit_item_enum(self, node);
    }

    fn visit_item_struct(&mut self, node: &'ast ItemStruct) {
        self.structs += 1;
        visit::visit_item_struct(self, node);
    }

    fn visit_item_trait(&mut self, node: &'ast ItemTrait) {
        self.traits += 1;
        visit::visit_item_trait(self, node);
    }

    fn visit_item_type(&mut self, node: &'ast ItemType) {
        self.aliases += 1;
        visit::visit_item_type(self, node);
    }

    fn visit_signature(&mut self, node: &'ast Signature) {
        self.functions += 1;
        visit::visit_signature(self, node);
    }

    fn visit_variant(&mut self, node: &'ast Variant) {
        self.variants += 1;
        visit::visit_variant(self, node);
    }

    fn visit_visibility(&mut self, node: &'ast Visibility) {
        self.public += match node {
            Visibility::Public(_) => 1,
            Visibility::Restricted(_) | Visibility::Inherited => 0,
        };
    }
}

#[derive(Debug, Serialize)]
struct Member {
    dependencies: usize,
    #[serde(flatten)]
    counts: Counts,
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

fn counted(source: &str) -> Result<Counts, syn::Error> {
    syn::parse_file(source).map(|file| {
        let mut counts = Counts { files: 1, lines: source.lines().count(), ..Counts::default() };
        counts.visit_file(&file);
        counts
    })
}

fn census() -> Result<BTreeMap<String, Member>, CensusError> {
    let rust = TypesBuilder::new().add_defaults().select("rust").build()?;
    MetadataCommand::new()
        .no_deps()
        .exec()?
        .workspace_packages()
        .into_iter()
        .map(|package| {
            let dependencies = package.dependencies.iter().filter(|dependency| dependency.kind == DependencyKind::Normal).count();
            WalkBuilder::new(package.manifest_path.with_file_name(""))
                .types(rust.clone())
                .build()
                .filter(|entry| entry.as_ref().map_or(true, |entry| entry.file_type().is_some_and(|kind| kind.is_file())))
                .try_fold(Counts::default(), |total, entry| {
                    let path = entry?.into_path();
                    let file = counted(&fs_err::read_to_string(&path)?).map_err(|source| CensusError::Parse { path, source })?;
                    Ok(total + file)
                })
                .map(|counts| (package.name.to_string(), Member { dependencies, counts }))
        })
        .collect()
}

#[test]
fn counted_items_match_a_hand_count() -> Result<(), syn::Error> {
    let source = "pub struct Held { pub name: u8 }\nenum Kind { One, Two }\ntrait Named { fn name(&self) -> u8; }\ntype Short = u8;\npub fn stated() {}\nimpl Held { fn inner(&self) {} }\n";
    let expected = Counts { files: 1, lines: 6, structs: 1, enums: 1, variants: 2, traits: 1, aliases: 1, functions: 3, public: 3 };
    assert_eq!(counted(source)?, expected, "one file of six lines holding one of each item kind, three functions, and three `pub` markers");
    Ok(())
}

#[test]
fn census_matches_its_snapshot() -> Result<(), CensusError> {
    let members = census()?;
    insta::with_settings!({ snapshot_path => "../fixtures", prepend_module_to_snapshot => false }, { insta::assert_json_snapshot!("census", members) });
    Ok(())
}
