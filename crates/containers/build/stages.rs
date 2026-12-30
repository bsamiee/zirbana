// --- [MODULES] -------------------------------------------------------------------------

mod scope;

use std::collections::{BTreeMap, BTreeSet};

use parse_dockerfile::{Flag, Instruction, Keyword, Source, Stage};

use self::scope::{Scope, is_platform};
use crate::definition::{BuildDefinition, DeclaredDockerfile, familiar_name};
use crate::ecosystems::{EcosystemError, reachable_from};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Default)]
pub(crate) struct ExternalInputs {
    pub(crate) files: BTreeSet<Word>,
    pub(crate) images: BTreeSet<(usize, Word)>,
    pub(crate) remotes: BTreeSet<Word>,
}

impl ExternalInputs {
    pub(crate) fn read(BuildDefinition { dockerfile: text, variables, .. }: &BuildDefinition, declared: &DeclaredDockerfile) -> Result<Self, EcosystemError> {
        let DeclaredDockerfile { filename, target, contexts, .. } = declared;
        let dockerfile = parse_dockerfile::parse(text).map_err(EcosystemError::malformed(format!("`{filename}`")))?;
        let stages = dockerfile.stages().collect::<Vec<_>>();
        let named = |name: &str, before: usize| {
            let is_named = |stage: &Stage<'_, '_>| stage.from.as_.as_ref().is_some_and(|(_, alias)| alias.value.eq_ignore_ascii_case(name));
            stages.iter().take(before).rposition(is_named)
        };
        let is_context = |name: &str| familiar_name(name).is_ok_and(|name| contexts.contains_key(&name));
        let origin = |Keyword { span, .. }: &Keyword, image: Word, stage: Option<usize>| match stage {
            Some(stage) => Read::Stage(stage),
            None => Read::Image(text.bytes().take(span.start).filter(|byte| *byte == b'\n').count() + 1, image),
        };
        let given = |name: &str| variables.arguments.get(name).cloned().map(Word::text);
        let escape = dockerfile.parser_directives.escape.as_ref().map_or('\\', |escape| escape.value.value);
        let global =
            dockerfile.global_args().fold(Scope::new(escape, is_platform), |scope, argument| scope.declare(&argument.arguments.value, &|name: &str, default: Option<Word>| given(name).or(default)));
        let assigned = |name: &str, default: Option<Word>| given(name).or(default).or_else(|| global.value(name));

        let steps = stages.iter().fold(Vec::<(Vec<Read>, Scope)>::new(), |mut steps, stage| {
            let stated = &stage.from.image.value;
            let image = Some(global.expand(stated)).filter(|image| image.known() != Some("")).unwrap_or_else(|| Word::unknown(stated.to_string()));
            let is_replaced = stage.from.as_.as_ref().is_some_and(|(_, alias)| is_context(&alias.value));
            let earlier = image.known().filter(|_| !is_replaced).and_then(|name| named(name, steps.len()));
            let base = earlier.and_then(|index| Some((stages.get(index)?.instructions, &steps.get(index)?.1)));
            let scope = match base {
                Some((_, scope)) => scope.inherited(),
                None if !is_replaced && image.known() == Some("scratch") => Scope::new(escape, |_| false),
                None => Scope::new(escape, |_| true),
            };
            let triggers = base.into_iter().flat_map(|(instructions, _)| instructions).filter_map(|instruction| match instruction {
                Instruction::Onbuild(trigger) => Some(&*trigger.instruction),
                _ => None,
            });
            let read = (!is_replaced).then(|| origin(&stage.from.from, image, earlier));
            let step = triggers.chain(stage.instructions).fold((read.into_iter().collect::<Vec<_>>(), scope), |(mut reads, scope), instruction| {
                reads.extend(Read::of(instruction, &scope, |keyword, name, index| {
                    origin(keyword, Word::text(name.to_owned()), index.filter(|index| *index < stages.len()).or_else(|| named(name, stages.len())))
                }));
                let scope = match instruction {
                    Instruction::Arg(argument) => scope.declare(&argument.arguments.value, &assigned),
                    Instruction::Env(environment) => scope.export(&environment.arguments.value),
                    _ => scope,
                };
                (reads, scope)
            });
            steps.push(step);
            steps
        });
        let reads = |index: usize| steps.get(index).into_iter().flat_map(|(reads, _)| reads);
        let start = match target {
            Some(target) => Some(named(target, stages.len()).ok_or_else(|| format!("no stage has the name `{target}`")).map_err(EcosystemError::malformed(format!("`{filename}`")))?),
            None => stages.len().checked_sub(1),
        };
        let needed = reachable_from(start, |&index| Ok::<_, !>(reads(index).filter_map(|read| if let Read::Stage(stage) = read { Some(*stage) } else { None }).collect()));
        let is_external = |name: &str| name != "scratch" && !is_context(name);
        Ok(needed.into_ok().into_keys().flat_map(reads).fold(Self::default(), |mut inputs, read| {
            match read {
                Read::File(file) => _ = inputs.files.insert(file.clone()),
                Read::Image(line, image) => _ = image.known().is_none_or(is_external) && inputs.images.insert((*line, image.clone())),
                Read::Remote(remote) => _ = inputs.remotes.insert(remote.clone()),
                Read::Stage(_) => {}
            }
            inputs
        }))
    }
}

enum Read {
    File(Word),
    Image(usize, Word),
    Remote(Word),
    Stage(usize),
}

impl Read {
    fn of(instruction: &Instruction<'_>, scope: &Scope, origin: impl Fn(&Keyword, &str, Option<usize>) -> Self) -> Vec<Self> {
        match instruction {
            Instruction::Copy(copy) => match flags(&copy.options, "from").next() {
                Some(from) => vec![origin(&copy.copy, from, from.parse().ok())],
                None => paths(&copy.src).map(|path| Self::File(scope.expand(path))).collect(),
            },
            Instruction::Add(add) => {
                let read = |source: Word| match source.known().map(|address| address.contains("://") || address.starts_with("git@")) {
                    Some(true) => vec![Self::Remote(source)],
                    Some(false) => vec![Self::File(source)],
                    None => vec![Self::File(source.clone()), Self::Remote(source)],
                };
                paths(&add.src).flat_map(|path| read(scope.expand(path))).collect()
            }
            Instruction::Run(run) => flags(&run.options, "mount").filter_map(|mount| Self::mount(mount, scope, |from| origin(&run.run, from, None))).collect(),
            _ => Vec::new(),
        }
    }

    fn mount(options: &str, scope: &Scope, origin: impl FnOnce(&str) -> Self) -> Option<Self> {
        let settings = options.split(',').filter_map(|option| option.split_once('=')).map(|(name, value)| (name.to_ascii_lowercase(), value)).collect::<BTreeMap<_, _>>();
        let is_bind = settings.get("type").is_none_or(|kind| scope.expand(kind).known().is_none_or(|kind| kind.eq_ignore_ascii_case("bind")));
        let source = ["source", "src"].into_iter().find_map(|name| settings.get(name).copied()).unwrap_or(".");
        match settings.get("from") {
            Some(from) => Some(origin(from)),
            None if !is_bind => None,
            None if options.contains(['"', '\'']) => Some(Self::File(Word::unknown(options.to_owned()))),
            None => Some(Self::File(scope.expand(source))),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn flags<'text>(flags: &'text [Flag<'_>], name: &'static str) -> impl Iterator<Item = &'text str> {
    flags.iter().filter(move |flag| flag.name.value == name).filter_map(|flag| Some(&*flag.value.as_ref()?.value))
}

fn paths<'text>(sources: &'text [Source<'_>]) -> impl Iterator<Item = &'text str> { sources.iter().filter_map(|source| if let Source::Path(path) = source { Some(&*path.value) } else { None }) }

// --- [EXPORTS] -------------------------------------------------------------------------

pub(crate) use self::scope::Word;
