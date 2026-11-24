//! Census: what each crate of the workspace holds, counted from its syntax tree and kept as one snapshot a review reads, and what each pure crate links.

use core::fmt;
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::{Path, PathBuf};

use cargo_metadata::{CargoOpt, DependencyKind, MetadataCommand, Package};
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
enum CensusError {
    #[error(transparent)]
    Workspace(#[from] cargo_metadata::Error),
    #[error(transparent)]
    Walk(#[from] ignore::Error),
    #[error("{}", fmt::from_fn(|formatter| entry.error().map_or(Ok(()), |error| write!(formatter, "{error}"))))]
    Ignore { entry: ignore::DirEntry },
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

fn walked(root: impl AsRef<Path>, held: Counts) -> Result<Counts, CensusError> {
    WalkBuilder::new(root).require_git(false).git_global(false).git_exclude(false).types(TypesBuilder::new().add_defaults().select("rust").build()?).build().try_fold(
        held,
        |counts, entry| match entry? {
            entry if entry.error().is_some() => Err(CensusError::Ignore { entry }),
            entry if !entry.file_type().is_some_and(|kind| kind.is_file()) => Ok(counts),
            entry => {
                let path = entry.into_path();
                counted(counts, &fs_err::read_to_string(&path)?).map_err(|source| CensusError::Parse { path, source })
            }
        },
    )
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
    // Each crate of the ledger whose work is I/O, beside every workspace crate the specs leave out of the pure ones.
    const EFFECTS: [&str; 21] = [
        "assert_cmd",
        "bollard",
        "cargo_metadata",
        "clap",
        "fs-err",
        "gix",
        "hyper",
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
        "tempfile",
        "tokio",
        "tokio-util",
    ];
    let metadata = MetadataCommand::new().features(CargoOpt::AllFeatures).exec()?;
    let linked = metadata
        .resolve
        .iter()
        .flat_map(|resolve| &resolve.nodes)
        .map(|node| (&node.id, node.deps.iter().filter(|dep| dep.dep_kinds.iter().any(|info| info.kind != DependencyKind::Development)).map(|dep| &dep.pkg).collect::<Vec<_>>()))
        .collect::<BTreeMap<_, _>>();
    let effecting = |package: &&Package| EFFECTS.contains(&package.name.as_str()) || (metadata.workspace_members.contains(&package.id) && !PURE.contains(&package.name.as_str()));
    let effects = metadata.packages.iter().filter(effecting).map(|package| (&package.id, package.name.as_str())).collect::<BTreeMap<_, _>>();
    let pure = metadata.workspace_packages().into_iter().filter(|package| PURE.contains(&package.name.as_str())).collect::<Vec<_>>();
    assert_eq!(pure.iter().map(|package| package.name.as_str()).collect::<BTreeSet<_>>(), BTreeSet::from(PURE), "each pure crate the specs name is a workspace member");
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

#[test]
fn counted_file_adds_its_lines_past_150_columns_and_its_functions_past_60_lines() -> Result<(), syn::Error> {
    let source = format!(
        concat!(
            "// {at_limit}\n",
            "// {past_limit}\n",
            "// {past_limit_wide}\n",
            "fn sixty() {{\n{fifty_eight}}}\n",
            "/// Two lines of attributes.\n#[inline]\nfn sixty_below_its_attributes() {{\n{fifty_eight}}}\n",
            "fn sixty_one() {{\n{fifty_nine}}}\n",
            "impl Held {{\n    fn sixty_one() {{\n{fifty_nine}    }}\n}}\n",
            "trait Named {{\n    fn sixty_one() {{\n{fifty_nine}    }}\n    fn declared();\n}}\n",
        ),
        at_limit = "é".repeat(147),
        past_limit = "e".repeat(148),
        past_limit_wide = "é".repeat(148),
        fifty_eight = "    step();\n".repeat(58),
        fifty_nine = "    step();\n".repeat(59),
    );
    let counts = counted(HELD, &source)?;
    assert_eq!((counts.wide_lines, counts.long_functions), (14, 16), "lines of 151 characters, and functions of 61 lines");
    Ok(())
}

#[test]
fn unparsable_file_is_refused_in_place_of_counted() {
    let refused = counted(Counts::default(), "struct {").map_err(|error| error.span().start().line);
    assert_eq!(refused, Err(1), "a file syn cannot parse fails the census at its line");
}

#[test]
fn walk_counts_the_rust_files_its_ignore_files_keep_with_no_git_folder() -> Result<(), CensusError> {
    let root = tempfile::tempdir()?;
    [
        (".gitignore", "ignored.rs\n"),
        (".ignore", "ahead.rs\n"),
        ("ignored.rs", "pub struct Ignored;\n"),
        ("ahead.rs", "pub struct Ahead;\n"),
        ("notes.txt", "pub struct Notes;\n"),
        ("kept.rs", "pub struct Kept;\n"),
    ]
    .into_iter()
    .try_for_each(|(name, text)| fs_err::write(root.path().join(name), text))?;
    assert_eq!(walked(root.path(), Counts::default())?, Counts { files: 1, lines: 1, structs: 1, public: 1, ..Counts::default() }, "kept.rs alone is counted");
    Ok(())
}

#[test]
fn walk_refuses_an_ignore_file_it_cannot_read() -> io::Result<()> {
    let root = tempfile::tempdir()?;
    fs_err::write(root.path().join(".gitignore"), "kept[z-a].rs\n")?;
    fs_err::write(root.path().join("kept.rs"), "pub struct Kept;\n")?;
    let refused = walked(root.path(), Counts::default()).map_err(|error| match error {
        CensusError::Ignore { entry } => Ok(entry.into_path()),
        other => Err(other.to_string()),
    });
    assert_eq!(refused, Err(Ok(root.path().to_owned())), "a reversed range in .gitignore fails the walk at the folder it governs");
    Ok(())
}

#[test]
fn walk_names_the_file_it_cannot_parse() -> io::Result<()> {
    let root = tempfile::tempdir()?;
    let broken = root.path().join("broken.rs");
    fs_err::write(&broken, "struct {\n")?;
    let refused = walked(root.path(), Counts::default()).map_err(|error| match error {
        CensusError::Parse { path, source: _ } => Ok(path),
        other => Err(other.to_string()),
    });
    assert_eq!(refused, Err(Ok(broken)), "the parse failure names broken.rs");
    Ok(())
}

#[test]
fn census_matches_its_snapshot() -> Result<(), CensusError> {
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
    insta::with_settings!({ snapshot_path => "../fixtures", prepend_module_to_snapshot => false }, { insta::assert_json_snapshot!("census", members) });
    Ok(())
}
