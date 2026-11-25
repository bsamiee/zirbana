//! Census: what each crate of the workspace holds, counted from its syntax tree and kept as one snapshot a review reads, what each crate links
//! against the directions of `docs/ARCHITECTURE.md` section 06.3, what each pure crate's source calls, and what each manifest states.

use core::{assert_matches, mem};
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::{Path, PathBuf};

use cargo_metadata::{DependencyKind, MetadataCommand, Package, PackageId};
use ignore::WalkBuilder;
use ignore::types::TypesBuilder;
use rstest::rstest;
use serde::Serialize;
use syn::visit::{self, Visit};
use syn::{Block, ImplItemFn, Item, ItemUse, Signature, TraitItemFn, UseTree, Visibility};

/// The crates that read no clock, file, socket, or variable (`docs/STANDARD.md` section 02 rule [07]).
const PURE: [&str; 7] = ["zirbana-types", "zirbana-document", "zirbana-resolver", "zirbana-planner", "zirbana-catalog", "zirbana-providers", "zirbana-codegen"];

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
    long_files: usize,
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
    let lines = source.lines().count();
    Ok(Counts { files: counts.files + 1, lines: counts.lines + lines, wide_lines: counts.wide_lines + wide, long_files: counts.long_files + usize::from(lines > 400), ..counts })
}

/// Paths a source names that reach a clock, a file, a socket, a process, or a variable, each written as its words joined by `::`.
#[derive(Debug, Default)]
struct Reaches(Vec<String>);

impl Reaches {
    fn reach(&mut self, words: &[String]) {
        if matches!(words, ["std", "fs" | "env" | "net" | "process", ..] | ["std", "os", "unix", "fs" | "net" | "process", ..] | ["std", "io", "stdin" | "stdout" | "stderr", ..] | [_, .., "now"]) {
            self.0.push(words.join("::"));
        }
    }

    fn used(&mut self, tree: &UseTree, mut words: Vec<String>) {
        match tree {
            UseTree::Path(path) => {
                words.push(path.ident.to_string());
                self.used(&path.tree, words);
            }
            UseTree::Name(name) => self.reach(&[words, vec![name.ident.to_string()]].concat()),
            UseTree::Rename(rename) => self.reach(&[words, vec![rename.ident.to_string()]].concat()),
            UseTree::Glob(_) => self.reach(&words),
            UseTree::Group(group) => group.items.iter().for_each(|item| self.used(item, words.clone())),
        }
    }
}

impl<'ast> Visit<'ast> for Reaches {
    fn visit_path(&mut self, node: &'ast syn::Path) {
        self.reach(&node.segments.iter().map(|segment| segment.ident.to_string()).collect::<Vec<_>>());
        visit::visit_path(self, node);
    }

    fn visit_item_use(&mut self, node: &'ast ItemUse) { self.used(&node.tree, Vec::new()); }
}

fn reaching(mut reaches: Reaches, source: &str) -> Result<Reaches, syn::Error> {
    reaches.visit_file(&syn::parse_file(source)?);
    Ok(reaches)
}

/// Each Rust file under `root` that no ignore file under `root` names, folded into `held` by `step`, as `xtask` walks the generated files.
fn walked<T>(root: impl AsRef<Path>, held: T, step: impl Fn(T, &str) -> Result<T, syn::Error>) -> Result<T, MetricsError> {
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
                step(counts, &text).map_err(|source| MetricsError::Parse { path: entry.into_path(), source })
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

/// Crates a direction names: these, or every member of the workspace but these.
#[derive(Debug, Clone, Copy)]
enum Crates {
    Named(&'static [&'static str]),
    MembersBut(&'static [&'static str]),
}

#[rstest]
// Each crate of the ledger whose work is I/O: `getrandom` in place of `rand`, whose generators draw from a source the caller passes (`docs/STANDARD.md` section 03).
#[case::pure_crates_reach_no_crate_that_does_io(Crates::Named(&PURE), Crates::MembersBut(&PURE), &[
    "bollard", "cargo_metadata", "clap", "clap-verbosity-flag", "fs-err", "getrandom", "gix", "hyper", "hyper-rustls", "hyper-util", "ignore", "kube", "redis",
    "rmcp", "russh", "russh-sftp", "rustix", "sqlx", "sysinfo", "tar", "tempfile", "tokio", "tokio-util", "tracing-subscriber",
], &[DependencyKind::Normal, DependencyKind::Build])]
// No worker crate uses an engine crate and the reverse, and the `tests` package and `live-tests` may use both (rule [05] of section 06.4).
#[case::worker_reaches_no_engine_crate(Crates::Named(&["zirbana-worker"]), Crates::MembersBut(&["zirbana-worker"]), &[], &[DependencyKind::Normal, DependencyKind::Build, DependencyKind::Development])]
#[case::engine_reaches_no_worker_crate(
    Crates::MembersBut(&["zirbana-worker", "zirbana-tests", "zirbana-live-tests"]),
    Crates::Named(&["zirbana-worker"]),
    &[],
    &[DependencyKind::Normal, DependencyKind::Build, DependencyKind::Development]
)]
// `xtask`'s library reaches engine crates, so no crate names it, a test of either kind included.
#[case::no_crate_reaches_xtask(Crates::MembersBut(&["xtask"]), Crates::Named(&["xtask"]), &[], &[DependencyKind::Normal, DependencyKind::Build, DependencyKind::Development])]
fn crates_reach_no_crate_their_direction_refuses(#[case] roots: Crates, #[case] refused: Crates, #[case] effects: &[&str], #[case] kinds: &[DependencyKind]) -> Result<(), cargo_metadata::Error> {
    // The engine builds for the targets of `rust-toolchain.toml` alone, as `[graph] targets` of `deny.toml` names them, so a crate of another
    // platform alone (`russh-util`'s wasm32 `chrono`) links nothing, where every feature a member turns on still unifies across the workspace.
    const TARGETS: [&str; 3] = ["aarch64-apple-darwin", "x86_64-unknown-linux-musl", "aarch64-unknown-linux-musl"];
    let metadata = MetadataCommand::new().other_options(TARGETS.into_iter().flat_map(|target| ["--filter-platform", target]).map(str::to_owned).collect::<Vec<_>>()).exec()?;
    let named = |crates: Crates, package: &Package| match crates {
        Crates::Named(names) => names.contains(&package.name.as_str()),
        Crates::MembersBut(names) => metadata.workspace_members.contains(&package.id) && !names.contains(&package.name.as_str()),
    };
    let linked = metadata
        .resolve
        .iter()
        .flat_map(|resolve| &resolve.nodes)
        .map(|node| (&node.id, node.deps.iter().filter(|dep| dep.dep_kinds.iter().any(|info| kinds.contains(&info.kind))).map(|dep| &dep.pkg).collect::<Vec<_>>()))
        .collect::<BTreeMap<&PackageId, _>>();
    let refusing =
        metadata.packages.iter().filter(|package| effects.contains(&package.name.as_str()) || named(refused, package)).map(|package| (&package.id, package.name.as_str())).collect::<BTreeMap<_, _>>();
    let from = metadata.packages.iter().filter(|package| named(roots, package)).collect::<Vec<_>>();
    // A metadata with no resolve links nothing, so each root is a node of the resolve, and each root the specs name is a member.
    let found = from.iter().filter(|package| linked.contains_key(&package.id)).map(|package| package.name.as_str()).collect::<BTreeSet<_>>();
    let whole = match roots {
        Crates::Named(names) => found == names.iter().copied().collect(),
        Crates::MembersBut(_) => !found.is_empty() && found.len() == from.len(),
    };
    assert!(whole, "each root of {roots:?} is a member Cargo resolved: {found:?}");
    let leaks = from.iter().flat_map(|package| reached(&linked, &package.id).into_iter().filter_map(|id| refusing.get(id)).map(|leak| (package.name.as_str(), *leak))).collect::<Vec<_>>();
    assert_eq!(leaks, Vec::<(&str, &str)>::new(), "a root of {roots:?} links, through an edge of {kinds:?}, a crate of {refused:?} or {effects:?}");
    Ok(())
}

#[test]
fn pure_crates_name_no_clock_file_socket_process_or_variable_in_their_source() -> Result<(), MetricsError> {
    let metadata = MetadataCommand::new().no_deps().exec()?;
    let pure = metadata.packages.iter().filter(|package| PURE.contains(&package.name.as_str())).collect::<Vec<_>>();
    assert_eq!(pure.len(), PURE.len(), "each pure crate the specs name is a member");
    let reached = pure
        .into_iter()
        .map(|package| walked(package.manifest_path.with_file_name("src"), Reaches::default(), reaching).map(|Reaches(paths)| (package.name.as_str(), paths)))
        .collect::<Result<Vec<_>, _>>()?;
    assert_eq!(reached.into_iter().filter(|(_, paths)| !paths.is_empty()).collect::<Vec<_>>(), Vec::new(), "a pure crate's source names a clock, a file, a socket, a process, or a variable");
    Ok(())
}

#[rstest]
#[case::module_of_the_file_system("use std::{collections::BTreeMap, fs};\n", &["std::fs"])]
#[case::glob_of_the_environment("use std::env::*;\n", &["std::env"])]
#[case::renamed_socket("use std::os::unix::net::UnixStream as Stream;\n", &["std::os::unix::net::UnixStream"])]
#[case::clock_of_another_crate("fn stamped() -> jiff::Timestamp { jiff::Timestamp::now() }\n", &["jiff::Timestamp::now"])]
#[case::process_in_a_body("fn ended() { std::process::exit(1) }\n", &["std::process::exit"])]
#[case::stream_of_this_process("fn printed() { let _ = std::io::stderr(); }\n", &["std::io::stderr"])]
#[case::bytes_of_a_unix_text("use std::os::unix::ffi::OsStrExt as _;\nuse std::io::Error;\n", &[])]
fn reaches_names_each_path_to_a_clock_file_socket_process_or_variable(#[case] source: &str, #[case] expected: &[&str]) -> Result<(), syn::Error> {
    assert_eq!(reaching(Reaches::default(), source)?.0, expected, "paths of:\n{source}");
    Ok(())
}

#[test]
fn registry_crates_are_named_without_their_default_features() -> Result<(), cargo_metadata::Error> {
    let metadata = MetadataCommand::new().no_deps().exec()?;
    let defaulted = metadata
        .packages
        .iter()
        .flat_map(|package| {
            package.dependencies.iter().filter(|dependency| dependency.source.is_some() && dependency.uses_default_features).map(|dependency| (package.name.as_str(), dependency.name.as_str()))
        })
        .collect::<Vec<_>>();
    assert_eq!(defaulted, Vec::<(&str, &str)>::new(), "each row of `[workspace.dependencies]` states `default-features = false` (`docs/STANDARD.md` section 03)");
    Ok(())
}

#[test]
fn no_member_holds_a_build_script() -> Result<(), cargo_metadata::Error> {
    let metadata = MetadataCommand::new().no_deps().exec()?;
    let built = metadata.packages.iter().filter(|package| package.targets.iter().any(cargo_metadata::Target::is_custom_build)).map(|package| package.name.as_str()).collect::<Vec<_>>();
    assert_eq!(built, Vec::<&str>::new(), "`build.rs` exists only for napi-build and the C header, which no member holds yet (`docs/ARCHITECTURE.md` section 06.4)");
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

const HELD: Counts =
    Counts { dependencies: 11, files: 2, lines: 30, wide_lines: 12, structs: 3, enums: 4, variants: 5, traits: 6, aliases: 7, functions: 8, long_functions: 13, long_files: 14, public: 9 };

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
// Gate row [11] of `docs/STANDARD.md`: a line past 150 columns, counted in characters, a function past 60 lines from `fn` to its brace, and a file
// past 400 lines (rule [12] of section 02).
#[case::a_line_of_150_characters(format!("// {}\n", "é".repeat(147)), (0, 0, 0))]
#[case::a_line_of_151_characters(format!("// {}\n", "é".repeat(148)), (1, 0, 0))]
#[case::a_function_of_60_lines(format!("fn short() {{\n{}}}\n", "    step();\n".repeat(58)), (0, 0, 0))]
#[case::a_function_of_60_lines_below_its_attributes(format!("/// Attributes.\n#[inline]\nfn short() {{\n{}}}\n", "    step();\n".repeat(58)), (0, 0, 0))]
#[case::a_function_of_61_lines(format!("fn long() {{\n{}}}\n", "    step();\n".repeat(59)), (0, 1, 0))]
#[case::a_method_of_61_lines(format!("impl Held {{\n    fn long() {{\n{}    }}\n}}\n", "    step();\n".repeat(59)), (0, 1, 0))]
#[case::a_trait_default_of_61_lines(format!("trait Named {{\n    fn long() {{\n{}    }}\n    fn bare();\n}}\n", "    step();\n".repeat(59)), (0, 1, 0))]
#[case::a_file_of_400_lines("// line\n".repeat(400), (0, 0, 0))]
#[case::a_file_of_401_lines("// line\n".repeat(401), (0, 0, 1))]
fn counted_file_adds_its_wide_lines_its_long_functions_and_its_length(#[case] source: String, #[case] want: (usize, usize, usize)) -> Result<(), syn::Error> {
    let counts = counted(Counts::default(), &source)?;
    assert_eq!((counts.wide_lines, counts.long_functions, counts.long_files), want, "lines past 150 characters, functions past 60 lines, and a file past 400 lines, of:\n{source}");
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
    assert_eq!(walked(&root, Counts::default(), counted)?, Counts { files: 1, lines: 1, structs: 1, public: 1, ..Counts::default() }, "kept.rs alone is counted");
    Ok(())
}

#[test]
fn walk_refuses_an_ignore_file_it_cannot_read() -> io::Result<()> {
    let root = tempfile::tempdir()?;
    fs_err::write(root.path().join(".gitignore"), "kept[z-a].rs\n")?;
    fs_err::write(root.path().join("kept.rs"), "pub struct Kept;\n")?;
    let refused = walked(root.path(), Counts::default(), counted);
    assert_matches!(refused, Err(MetricsError::Walk(ignore::Error::WithPath { path, err: _ })) if path == root.path().join(".gitignore"), "a reversed range fails the walk at its ignore file");
    Ok(())
}

#[test]
fn metrics_match_their_snapshot() -> Result<(), MetricsError> {
    let mut members = BTreeMap::new();
    for package in MetadataCommand::new().no_deps().exec()?.packages {
        // A package's own code under `src` and its integration tests under `tests`, counted apart, so no test target counts as a crate's code and
        // `tests/ahead` counts in no folder: the first folder present takes the package's name and its dependencies.
        let mut named = (package.name.to_string(), package.dependencies.iter().map(|dependency| &dependency.name).collect::<BTreeSet<_>>().len());
        for folder in ["src", "tests"].map(|folder| package.manifest_path.with_file_name(folder)) {
            if fs_err::exists(&folder)? {
                let (name, dependencies) = mem::replace(&mut named, (format!("{}::tests", package.name), 0));
                members.insert(name, walked(folder, Counts { dependencies, ..Counts::default() }, counted)?);
            }
        }
    }
    insta::with_settings!({ prepend_module_to_snapshot => false }, { insta::assert_json_snapshot!("metrics", members) });
    Ok(())
}
