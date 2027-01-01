use std::collections::BTreeMap;
use std::sync::LazyLock;

use itertools::Either;
use parse_dockerfile::{Flag, Instruction, Source};
use regex::{Captures, Regex};

use crate::definition::{Definition, familiar_name};
use crate::ecosystems::{EcosystemError, closure};
use crate::errors::BuildError;
use crate::variables::Variable;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn images(Definition { dockerfile: text, target, contexts, variables, .. }: &Definition) -> Result<Vec<String>, BuildError> {
    let dockerfile = parse_dockerfile::parse(text).map_err(EcosystemError::malformed("the Dockerfile"))?;
    let known = dockerfile.global_args().fold(BTreeMap::new(), |mut known, argument| {
        let stated = argument.arguments.value.trim();
        let (name, default) = stated.split_once('=').map_or((stated, None), |(name, default)| (name, Some(default)));
        let value = variables.get(name).and_then(Variable::argument).map(str::to_owned).or_else(|| Some(expanded(&known, default?.trim_matches('"'))));
        let is_unset = !known.contains_key(name) && !["BUILD", "TARGET"].iter().any(|prefix| name.starts_with(prefix));
        known.extend(value.or_else(|| is_unset.then(String::new)).map(|value| (name.to_owned(), value)));
        known.extend(stated.split_whitespace().skip(1).filter_map(|word| word.split('=').next()).map(|other| (other.to_owned(), format!("${other}"))));
        known
    });

    let stages = dockerfile.stages().collect::<Vec<_>>();
    let is_context = |name: &str| familiar_name(name).is_ok_and(|name| contexts.contains_key(&name));
    let named = |name: &str, before: usize| stages.iter().take(before).rposition(|stage| stage.from.as_.as_ref().is_some_and(|(_, alias)| alias.value.eq_ignore_ascii_case(name)));
    let unresolved = |input: &str| BuildError::Unresolved { input: input.to_owned() };
    let is_literal = |name: &str| !name.contains(|character: char| character.is_whitespace() || "$\\`\"'".contains(character));
    let origin = |name: &str, before: usize| named(name, before).map_or_else(|| Either::Right(is_literal(name).then(|| name.to_owned()).ok_or_else(|| unresolved(name))), Either::Left);
    let read = |index: usize| {
        let stage = stages.get(index).filter(|stage| !stage.from.as_.as_ref().is_some_and(|(_, alias)| is_context(&alias.value)));
        let base = stage.map(|stage| origin(&expanded(&known, &stage.from.image.value), index));
        let steps = stage.into_iter().flat_map(|stage| stage.instructions).flat_map(|instruction| match instruction {
            Instruction::Add(add) => paths(&add.src).filter(|path| path.contains(['$', ':'])).map(|path| Either::Right(Err(unresolved(path)))).collect(),
            Instruction::Copy(copy) => flags(&copy.options, "from").map(|from| from.parse().map_or_else(|_| origin(from, stages.len()), Either::Left)).collect(),
            Instruction::Onbuild(_) => vec![Either::Right(Err(unresolved("ONBUILD")))],
            Instruction::Run(run) => {
                let options = flags(&run.options, "mount").flat_map(|mount| mount.split(',')).filter_map(|option| option.trim_matches('"').split_once('='));
                options.filter(|(name, _)| name.eq_ignore_ascii_case("from")).map(|(_, from)| origin(from, stages.len())).collect()
            }
            _ => Vec::new(),
        });
        base.into_iter().chain(steps).collect::<Vec<_>>()
    };
    let start = match target {
        Some(target) => Some(named(target, stages.len()).ok_or_else(|| format!("no stage has the name `{target}`")).map_err(EcosystemError::malformed("the Dockerfile"))?),
        None => stages.len().checked_sub(1),
    };
    let needed = closure(start, |&index| read(index), |reads| reads.iter().filter_map(|read| read.as_ref().left().copied()).collect::<Vec<_>>());
    needed.into_values().flatten().filter_map(Either::right).filter(|image| !image.as_ref().is_ok_and(|image| image == "scratch" || is_context(image))).collect()
}

fn expanded(known: &BTreeMap<String, String>, text: &str) -> String {
    #[expect(clippy::expect_used, reason = "The pattern is fixed")]
    static VARIABLE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\$(?:(\w+)|\{(\w+)(?::-([\w./:@-]+))?\})").expect("pattern of a variable"));
    let value = |found: &Captures<'_>| {
        let value = known.get(found.get(1).or_else(|| found.get(2))?.as_str())?;
        Some(value.as_str()).filter(|value| !value.is_empty()).or_else(|| Some(found.get(3)?.as_str())).map(str::to_owned)
    };
    VARIABLE.replace_all(text, |found: &Captures<'_>| value(found).unwrap_or_else(|| found[0].to_owned())).into_owned()
}

fn flags<'text>(flags: &'text [Flag<'_>], name: &'static str) -> impl Iterator<Item = &'text str> {
    flags.iter().filter(move |flag| flag.name.value == name).filter_map(|flag| Some(&*flag.value.as_ref()?.value))
}

fn paths<'text>(sources: &'text [Source<'_>]) -> impl Iterator<Item = &'text str> { sources.iter().filter_map(|source| if let Source::Path(path) = source { Some(&*path.value) } else { None }) }
