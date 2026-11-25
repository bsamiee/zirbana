//! Census: what each crate of the workspace holds, counted from its syntax tree and kept as one snapshot a review reads, and what each pure crate links.

use core::assert_matches;
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::{Path, PathBuf};

use cargo_metadata::{DependencyKind, MetadataCommand, Package};
use ignore::WalkBuilder;
use ignore::types::TypesBuilder;
use rstest::rstest;
use serde::Serialize;
use syn::visit::{self, Visit};
use syn::{Block, ImplItemFn, Item, Signature, TraitItemFn, Visibility};

#[derive(Debug, Default, PartialEq, Eq, Serialize)]
struct Counts {
    dependencies: usize,
    files: usize,
    lines: usize,
    wide_lines: usize,
    structs: usize,
    enums: usize,
    variants: usize,
    traits: usize,
    aliases: usize,
    functions: usize,
    long_functions: usize,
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
            Item::Fn(item) => self.long_functions += long(&item.sig, &item.block),
            _ => {}
        }
        visit::visit_item(self, node);
    }

    fn visit_impl_item_fn(&mut self, node: &'ast ImplItemFn) {
        self.long_functions += long(&node.sig, &node.block);
        visit::visit_impl_item_fn(self, node);
    }

    fn visit_trait_item_fn(&mut self, node: &'ast TraitItemFn) {
        self.long_functions += node.default.as_ref().map_or(0, |block| long(&node.sig, block));
        visit::visit_trait_item_fn(self, node);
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
enum MetricsError {
    #[error(transparent)]
    Workspace(#[from] cargo_metadata::Error),
    #[error(transparent)]
    Walk(#[from] ignore::Error),
    #[error(transparent)]
    Read(#[from] io::Error),
    #[error("unparsable: {}", path.display())]
    Parse { path: PathBuf, source: syn::Error },
}

fn long(sig: &Signature, block: &Block) -> usize { usize::from(block.brace_token.span.close().end().line - sig.fn_token.span.start().line >= 60) }

fn counted(mut counts: Counts, source: &str) -> Result<Counts, syn::Error> {
    counts.visit_file(&syn::parse_file(source)?);
    let wide = source.lines().filter(|line| line.chars().count() > 150).count();
    Ok(Counts { files: counts.files + 1, lines: counts.lines + source.lines().count(), wide_lines: counts.wide_lines + wide, ..counts })
}

/// Counts of each Rust file under `root` that no ignore file under `root` names, added to `held`, as `xtask` walks the generated files.
fn walked(root: impl AsRef<Path>, held: Counts) -> Result<Counts, MetricsError> {
    let types = TypesBuilder::new().add_defaults().select("rust").build()?;
    let mut walk = WalkBuilder::new(root);
    walk.standard_filters(false).add_custom_ignore_filename(".gitignore").add_custom_ignore_filename(".ignore").types(types);
    walk.build().try_fold(held, |counts, entry| {
        let entry = entry?;
        match (entry.error(), entry.file_type().is_some_and(|kind| kind.is_file())) {
            (Some(source), _) => Err(MetricsError::Walk(source.clone())),
            (None, false) => Ok(counts),
            (None, true) => {
                let text = fs_err::read_to_string(entry.path())?;
                counted(counts, &text).map_err(|source| MetricsError::Parse { path: entry.into_path(), source })
            }
        }
    })
}

fn reached<Id>(linked: &BTreeMap<Id, Vec<Id>>, root: Id) -> BTreeSet<Id>
where Id: Ord + Copy {
    let (mut seen, mut pending) = (BTreeSet::new(), vec![root]);
    while let Some(id) = pending.pop() {
        if seen.insert(id) {
            pending.extend(linked.get(&id).into_iter().flatten().copied());
        }
    }
    seen
}

#[test]
fn pure_crates_reach_no_crate_that_does_io() -> Result<(), cargo_metadata::Error> {
    const PURE: [&str; 7] = ["zirbana-types", "zirbana-document", "zirbana-resolver", "zirbana-planner", "zirbana-catalog", "zirbana-providers", "zirbana-codegen"];
    // Each crate of the ledger whose work is I/O, beside every workspace crate the specs leave out of the pure ones: `getrandom` in place of `rand`,
    // whose generators draw from a source the caller passes (`docs/STANDARD.md` section 03).
    const EFFECTS: [&str; 25] = [
        "assert_cmd",
        "bollard",
        "cargo_metadata",
        "clap",
        "fs-err",
        "getrandom",
        "gix",
        "hyper",
        "hyper-rustls",
        "hyper-util",
        "ignore",
        "kube",
        "object_store",
        "redis",
        "rmcp",
        "russh",
        "russh-sftp",
        "rustix",
        "sqlx",
        "sysinfo",
        "tar",
        "tempfile",
        "tokio",
        "tokio-util",
        "tracing-subscriber",
    ];
    let metadata = MetadataCommand::new().exec()?;
    let linked = metadata
        .resolve
        .iter()
        .flat_map(|resolve| &resolve.nodes)
        .map(|node| (&node.id, node.deps.iter().filter(|dep| dep.dep_kinds.iter().any(|info| info.kind != DependencyKind::Development)).map(|dep| &dep.pkg).collect::<Vec<_>>()))
        .collect::<BTreeMap<_, _>>();
    let effecting = |package: &&Package| EFFECTS.contains(&package.name.as_str()) || (metadata.workspace_members.contains(&package.id) && !PURE.contains(&package.name.as_str()));
    let effects = metadata.packages.iter().filter(effecting).map(|package| (&package.id, package.name.as_str())).collect::<BTreeMap<_, _>>();
    let pure = metadata.workspace_packages().into_iter().filter(|package| PURE.contains(&package.name.as_str())).collect::<Vec<_>>();
    // A metadata with no resolve links nothing, so each pure crate is a node of the resolve as well as a member.
    assert_eq!(
        pure.iter().filter(|package| linked.contains_key(&package.id)).map(|package| package.name.as_str()).collect::<BTreeSet<_>>(),
        BTreeSet::from(PURE),
        "each pure crate the specs name is a member Cargo resolved"
    );
    let leaks = pure.iter().flat_map(|package| reached(&linked, &package.id).into_iter().filter_map(|id| effects.get(id)).map(|effect| (package.name.as_str(), *effect))).collect::<Vec<_>>();
    assert_eq!(leaks, Vec::<(&str, &str)>::new(), "a pure crate links, through any normal or build edge, a crate whose work is I/O");
    Ok(())
}

#[rstest]
#[case::transitive(&[("types", &["serde"][..]), ("serde", &["serde_core"][..])], &["serde", "serde_core", "types"])]
#[case::cycle(&[("types", &["catalog"][..]), ("catalog", &["types", "tokio"][..])], &["catalog", "tokio", "types"])]
#[case::lone(&[], &["types"])]
fn walk_reaches_each_crate_linked_from_its_root(#[case] edges: &[(&str, &[&str])], #[case] expected: &[&str]) {
    let linked = edges.iter().map(|&(from, to)| (from, to.to_vec())).collect::<BTreeMap<_, _>>();
    assert_eq!(reached(&linked, "types"), expected.iter().copied().collect::<BTreeSet<_>>(), "crates reached from `types`");
}

const HELD: Counts = Counts { dependencies: 11, files: 2, lines: 30, wide_lines: 12, structs: 3, enums: 4, variants: 5, traits: 6, aliases: 7, functions: 8, long_functions: 13, public: 9 };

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
    Counts { files: 3, lines: 41, structs: 5, enums: 8, variants: 12, traits: 7, aliases: 10, functions: 13, public: 15, ..HELD },
)]
#[case::tuple_trait_impl_and_foreign(
    concat!(
        "pub struct Pair(pub u8, u8);\n",
        "trait Named { fn name(&self) -> u8; }\n",
        "impl Named for Pair { fn name(&self) -> u8 { self.0 } }\n",
        "unsafe extern \"C\" { pub fn ffi_call(); }\n",
    ),
    Counts { files: 3, lines: 34, structs: 4, traits: 7, functions: 11, public: 12, ..HELD },
)]
#[case::empty("", Counts { files: 3, ..HELD })]
fn counted_file_adds_its_hand_count_to_what_its_crate_holds(#[case] source: &str, #[case] expected: Counts) -> Result<(), syn::Error> {
    assert_eq!(counted(HELD, source)?, expected, "source:\n{source}");
    Ok(())
}

#[rstest]
// Gate row [11] of `docs/STANDARD.md`: a line past 150 columns, counted in characters, and a function past 60 lines from `fn` to its brace.
#[case::a_line_of_150_characters(format!("// {}\n", "é".repeat(147)), (0, 0))]
#[case::a_line_of_151_characters(format!("// {}\n", "é".repeat(148)), (1, 0))]
#[case::a_function_of_60_lines(format!("fn short() {{\n{}}}\n", "    step();\n".repeat(58)), (0, 0))]
#[case::a_function_of_60_lines_below_its_attributes(format!("/// Attributes.\n#[inline]\nfn short() {{\n{}}}\n", "    step();\n".repeat(58)), (0, 0))]
#[case::a_function_of_61_lines(format!("fn long() {{\n{}}}\n", "    step();\n".repeat(59)), (0, 1))]
#[case::a_method_of_61_lines(format!("impl Held {{\n    fn long() {{\n{}    }}\n}}\n", "    step();\n".repeat(59)), (0, 1))]
#[case::a_trait_default_of_61_lines(format!("trait Named {{\n    fn long() {{\n{}    }}\n    fn bare();\n}}\n", "    step();\n".repeat(59)), (0, 1))]
fn counted_file_adds_its_wide_lines_and_its_long_functions(#[case] source: String, #[case] want: (usize, usize)) -> Result<(), syn::Error> {
    let counts = counted(Counts::default(), &source)?;
    assert_eq!((counts.wide_lines, counts.long_functions), want, "lines past 150 characters, and functions past 60 lines, of:\n{source}");
    Ok(())
}

#[test]
fn walk_counts_the_rust_files_the_ignore_files_under_its_folder_keep_with_no_git_folder() -> Result<(), MetricsError> {
    let folder = tempfile::tempdir()?;
    let root = folder.path().join("crate");
    fs_err::create_dir(&root)?;
    // An ignore file above the folder, as one above a checkout, keeps every file it names in the count.
    fs_err::write(folder.path().join(".gitignore"), "kept.rs\n")?;
    [
        (".gitignore", "ignored.rs\n"),
        (".ignore", "ahead.rs\n"),
        ("ignored.rs", "pub struct Ignored;\n"),
        ("ahead.rs", "pub struct Ahead;\n"),
        ("notes.txt", "pub struct Notes;\n"),
        ("kept.rs", "pub struct Kept;\n"),
    ]
    .into_iter()
    .try_for_each(|(name, text)| fs_err::write(root.join(name), text))?;
    assert_eq!(walked(&root, Counts::default())?, Counts { files: 1, lines: 1, structs: 1, public: 1, ..Counts::default() }, "kept.rs alone is counted");
    Ok(())
}

#[test]
fn walk_refuses_an_ignore_file_it_cannot_read() -> io::Result<()> {
    let root = tempfile::tempdir()?;
    fs_err::write(root.path().join(".gitignore"), "kept[z-a].rs\n")?;
    fs_err::write(root.path().join("kept.rs"), "pub struct Kept;\n")?;
    let refused = walked(root.path(), Counts::default());
    assert_matches!(refused, Err(MetricsError::Walk(ignore::Error::WithPath { path, err: _ })) if path == root.path().join(".gitignore"), "a reversed range fails the walk at its ignore file");
    Ok(())
}

#[test]
fn walk_names_the_file_it_cannot_parse() -> io::Result<()> {
    let root = tempfile::tempdir()?;
    let broken = root.path().join("broken.rs");
    fs_err::write(&broken, "struct {\n")?;
    let refused = walked(root.path(), Counts::default());
    assert_matches!(refused, Err(MetricsError::Parse { path, source: _ }) if path == broken, "the parse failure names broken.rs");
    Ok(())
}

#[test]
fn metrics_match_their_snapshot() -> Result<(), MetricsError> {
    let members = MetadataCommand::new()
        .no_deps()
        .exec()?
        .packages
        .into_iter()
        .map(|package| {
            let dependencies = package.dependencies.iter().map(|dependency| &dependency.name).collect::<BTreeSet<_>>().len();
            walked(package.manifest_path.with_file_name(""), Counts { dependencies, ..Counts::default() }).map(|counts| (package.name.into_inner(), counts))
        })
        .collect::<Result<BTreeMap<_, _>, _>>()?;
    insta::with_settings!({ prepend_module_to_snapshot => false }, { insta::assert_json_snapshot!("metrics", members) });
    Ok(())
}
