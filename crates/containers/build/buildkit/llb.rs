use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use bollard_buildkit_proto::pb::{
    self, Definition, DiffOp, ExecOp, FileAction, FileActionCopy, FileActionMkFile, FileOp, Input, LowerDiffInput, Op, OpMetadata, SourceOp, UpperDiffInput, file_action::Action, op,
};
use itertools::Itertools;
use prost::{DecodeError, Message};
use zirbana_registry::sha256;

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [ENCODING]

pub(super) fn file(path: String, data: Vec<u8>) -> Definition {
    let written = FileActionMkFile { path, mode: 0o644, data, ..FileActionMkFile::default() };
    let actions = vec![FileAction { input: -1, secondary_input: -1, output: 0, action: Some(Action::Mkfile(written)) }];
    definition(op::Op::File(FileOp { actions }), Vec::new(), Definition::default())
}

pub(super) fn local(name: &str, session: &str, shared_key: &str) -> Definition {
    let attributes = [("local.session", session), ("local.sharedkeyhint", shared_key)].map(|(key, value)| (key.to_owned(), value.to_owned()));
    definition(op::Op::Source(SourceOp { identifier: format!("local://{name}"), attrs: attributes.into() }), Vec::new(), Definition::default())
}

pub(super) fn difference(lower: Definition, upper: Definition) -> Result<Definition, DecodeError> {
    Ok(match (result(&lower)?, result(&upper)?) {
        (Some(below), Some(above)) => {
            let operation = DiffOp { lower: Some(LowerDiffInput { input: 0 }), upper: Some(UpperDiffInput { input: 1 }) };
            definition(op::Op::Diff(operation), vec![below, above], joined([lower, upper]))
        }
        (None, _) | (_, None) => upper,
    })
}

pub(super) fn joined(graphs: impl IntoIterator<Item = Definition>) -> Definition {
    let joining = |graph: Definition, next: Definition| Definition {
        def: graph.def.into_iter().chain(next.def).unique().collect(),
        metadata: graph.metadata.into_iter().chain(next.metadata).collect(),
        source: None,
    };
    graphs.into_iter().reduce(joining).unwrap_or_default()
}

fn definition(operation: op::Op, inputs: Vec<Input>, Definition { mut def, mut metadata, .. }: Definition) -> Definition {
    let encoded = Op { inputs, op: Some(operation), ..Op::default() }.encode_to_vec();
    let digest = sha256(&encoded).to_string();
    let last = Op { inputs: vec![Input { digest: digest.clone(), index: 0 }], ..Op::default() }.encode_to_vec();
    def.extend([encoded, last]);
    metadata.insert(digest, OpMetadata::default());
    Definition { def, metadata, source: None }
}

// --- [DECODING]

pub(super) fn sources(graph: &Definition) -> Result<Vec<(SourceOp, Option<pb::Platform>)>, DecodeError> {
    let read = |step: &Vec<u8>| match Op::decode(step.as_slice())? {
        Op { op: Some(op::Op::Source(source)), platform, .. } => Ok(Some((source, platform))),
        _ => Ok(None),
    };
    graph.def.iter().map(read).filter_map(Result::transpose).collect()
}

pub(super) fn paths(graph: &Definition, context: &str) -> Result<BTreeSet<String>, DecodeError> {
    let steps = graph.def.iter().map(|step| Ok((sha256(step).to_string(), Op::decode(step.as_slice())?))).collect::<Result<BTreeMap<_, _>, DecodeError>>()?;
    let is_context = |step: &Op, input: i64| {
        let read = usize::try_from(input).ok().and_then(|input| steps.get(&step.inputs.get(input)?.digest)).and_then(|read| read.op.as_ref());
        matches!(read, Some(op::Op::Source(source)) if source.identifier.strip_prefix("local://") == Some(context))
    };
    let read = steps.values().flat_map(|step| match &step.op {
        Some(op::Op::File(FileOp { actions })) => actions.iter().filter(|action| is_context(step, action.secondary_input)).flat_map(copied).collect(),
        Some(op::Op::Exec(ExecOp { mounts, .. })) => mounts.iter().filter(|mount| is_context(step, mount.input)).map(|mount| mount.selector.replace(['*', '[', ']', '\\'], "?")).collect(),
        _ => Vec::new(),
    });
    Ok(read.collect())
}

fn result(stage: &Definition) -> Result<Option<Input>, DecodeError> { stage.def.last().map_or(Ok(None), |last| Ok(Op::decode(last.as_slice())?.inputs.into_iter().next())) }

fn copied(step: &FileAction) -> Vec<String> {
    let Some(Action::Copy(FileActionCopy { src, include_patterns, .. })) = &step.action else { return Vec::new() };
    let within = include_patterns.iter().map(|pattern| Path::new(src).join(pattern).display().to_string());
    within.chain(include_patterns.is_empty().then(|| src.clone())).collect()
}
