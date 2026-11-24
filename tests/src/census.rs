//! Census: what each crate of the workspace holds, counted from its syntax tree and kept as one snapshot a review reads.

use std::collections::BTreeMap;
use std::io;
use std::path::PathBuf;

use cargo_metadata::{DependencyKind, MetadataCommand};
use ignore::WalkBuilder;
use ignore::types::TypesBuilder;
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
            Item::Type(_) => self.aliases += 1,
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
        .workspace_packages()
        .into_iter()
        .map(|package| {
            WalkBuilder::new(package.manifest_path.with_file_name(""))
                .types(rust.clone())
                .build()
                .filter(|entry| entry.as_ref().map_or(true, |entry| entry.file_type().is_some_and(|kind| kind.is_file())))
                .try_fold(Counts { dependencies: package.dependencies.iter().filter(|dependency| dependency.kind == DependencyKind::Normal).count(), ..Counts::default() }, |counts, entry| {
                    let path = entry?.into_path();
                    counted(counts, &fs_err::read_to_string(&path)?).map_err(|source| CensusError::Parse { path, source })
                })
                .map(|counts| (package.name.to_string(), counts))
        })
        .collect()
}

#[test]
fn counted_file_adds_its_hand_count_to_what_its_crate_holds() -> Result<(), syn::Error> {
    let held = Counts { dependencies: 4, files: 2, lines: 30, functions: 9, ..Counts::default() };
    let source = concat!(
        "pub struct Held { pub name: u8 }\n",
        "enum Kind { One, Two }\n",
        "trait Named { fn name(&self) -> u8; }\n",
        "type Short = u8;\n",
        "pub fn stated() {}\n",
        "impl Held { fn inner(&self) {} }\n",
        "mod nested { pub(crate) struct Deep; fn body() { enum Local { Only } } }\n",
    );
    let expected = Counts { dependencies: 4, files: 3, lines: 37, structs: 2, enums: 2, variants: 3, traits: 1, aliases: 1, functions: 13, public: 3 };
    assert_eq!(counted(held, source)?, expected, "items at the top, in an inline module, and in a function body, and `pub(crate)` is no `pub` marker");
    Ok(())
}

#[test]
fn census_matches_its_snapshot() -> Result<(), CensusError> {
    let members = census()?;
    insta::with_settings!({ snapshot_path => "../fixtures", prepend_module_to_snapshot => false }, { insta::assert_json_snapshot!("census", members) });
    Ok(())
}
