use core::{iter, ptr, str::FromStr};
use std::collections::HashMap;

use itertools::Itertools;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [TREE]

enum Node<'tree> {
    Token(&'tree str),
    List(Vec<Self>),
    Record { kind: &'tree str, fields: HashMap<&'tree str, Self> },
}

impl<'tree> Node<'tree> {
    fn parse(tokens: &mut iter::Peekable<impl Iterator<Item = &'tree str>>) -> Option<Self> {
        Some(match tokens.next()? {
            "(" => {
                let items = iter::from_fn(|| tokens.peek().is_some_and(|&token| token != ")").then(|| Self::parse(tokens))?).collect();
                tokens.next();
                Self::List(items)
            }
            "{" => {
                let kind = tokens.next()?;
                let field = || {
                    let name = tokens.find(|token| *token == "}" || token.starts_with(':'))?.strip_prefix(':')?;
                    let value = Self::parse(tokens)?;
                    let datum = tokens.next_if_eq(&"[").map(|_| Self::List(iter::from_fn(|| tokens.next_if(|token| *token != "]")).map(Self::Token).collect()));
                    Some((name, datum.unwrap_or(value)))
                };
                Self::Record { kind, fields: iter::from_fn(field).collect() }
            }
            token => Self::Token(token),
        })
    }

    fn field(&self, name: &str) -> Option<&Self> {
        match self {
            Self::Record { fields, .. } => fields.get(name),
            Self::Token(_) | Self::List(_) => None,
        }
    }

    fn items(&self, name: &str) -> &[Self] {
        match self.field(name) {
            Some(Self::List(items)) => items,
            Some(Self::Token(_) | Self::Record { .. }) | None => &[],
        }
    }

    fn text(&self, name: &str) -> Option<&'tree str> {
        match self.field(name)? {
            Self::Token(text) => Some(text),
            Self::List(_) | Self::Record { .. } => None,
        }
    }

    fn number<T: FromStr>(&self, name: &str) -> Option<T> { self.text(name)?.parse().ok() }

    fn columns(&self) -> impl Iterator<Item = &Self> {
        let targets = match self.items("returningList") {
            [] => self.items("targetList"),
            returned => returned,
        };
        targets.iter().filter(|target| target.text("resjunk") == Some("false"))
    }

    fn modifier(&self) -> Option<i32> { ["vartypmod", "resulttypmod"].into_iter().find_map(|name| self.number(name)).or_else(|| self.cast_modifier()).filter(|modifier| !modifier.is_negative()) }

    fn cast_modifier(&self) -> Option<i32> {
        const EXPLICIT: &str = "1";
        const IMPLICIT: &str = "2";
        const INT4: &str = "23";
        let (Some(EXPLICIT | IMPLICIT), [_, length] | [_, length, _]) = (self.text("funcformat"), self.items("args")) else { return None };
        let bytes = length.items("constvalue").iter().map(|byte| match byte {
            Self::Token(byte) => byte.parse::<i16>().ok().map(|signed| signed.to_le_bytes()[0]),
            Self::List(_) | Self::Record { .. } => None,
        });
        let bytes = bytes.collect::<Option<Vec<_>>>()?;
        bytes.first_chunk().filter(|_| length.text("consttype") == Some(INT4)).map(|modifier| i32::from_le_bytes(*modifier))
    }
}

// --- [PROOFS]

struct Assumption<'scope> {
    query: &'scope Node<'scope>,
    column: i16,
    prior: Option<&'scope Self>,
}

#[derive(Clone, Copy)]
struct Scope<'scope> {
    query: &'scope Node<'scope>,
    outer: Option<&'scope Self>,
    assumed: Option<&'scope Assumption<'scope>>,
    is_enforced: &'scope dyn Fn(u32, i16) -> bool,
    is_believed: &'scope dyn Fn(u32, i16) -> bool,
}

impl Scope<'_> {
    const fn nested<'scope>(&'scope self, query: &'scope Node<'scope>) -> Scope<'scope> { Scope { query, outer: Some(self), ..*self } }

    fn enclosing(&self, levels: usize) -> Option<&Self> { iter::successors(Some(self), |scope| scope.outer).nth(levels) }

    fn relation(&self, number: usize) -> Option<&Node<'_>> { self.query.items("rtable").get(number.checked_sub(1)?) }

    fn requires_column(&self, column: i16) -> bool {
        match self.query.field("setOperations") {
            Some(operation @ Node::Record { .. }) => self.requires_branch(operation, column),
            _ => self.query.columns().find(|target| target.number("resno") == Some(column)).is_some_and(|target| self.requires(target, "expr")),
        }
    }

    fn requires_branch(&self, branch: &Node<'_>, column: i16) -> bool {
        const INTERSECT: &str = "2";
        const EXCEPT: &str = "3";
        let is_required = |name| branch.field(name).is_some_and(|side| self.requires_branch(side, column));
        match branch.text("op") {
            Some(INTERSECT) => is_required("larg") || is_required("rarg"),
            Some(EXCEPT) => is_required("larg"),
            Some(_) => is_required("larg") && is_required("rarg"),
            None => branch.number("rtindex").and_then(|number| self.relation(number)).is_some_and(|relation| self.requires_column_of(relation, column)),
        }
    }

    fn requires(&self, parent: &Node<'_>, name: &str) -> bool { parent.field(name).is_some_and(|expression| self.requires_expression(expression)) }

    fn requires_expression(&self, expression: &Node<'_>) -> bool {
        const EXISTS: &str = "0";
        const ARRAY: &str = "6";
        const COUNTS: [&str; 2] = ["2147", "2803"];
        let Node::Record { kind, .. } = expression else { return false };
        match *kind {
            "VAR" => expression
                .number("varlevelsup")
                .and_then(|levels| self.enclosing(levels))
                .is_some_and(|scope| Scope { assumed: self.assumed, is_enforced: self.is_enforced, ..*scope }.requires_variable(expression)),
            "CONST" => expression.text("constisnull") == Some("false"),
            "RELABELTYPE" | "COERCEVIAIO" => self.requires(expression, "arg"),
            "COALESCEEXPR" => {
                let believing = Scope { is_enforced: self.is_believed, ..*self };
                expression.items("args").iter().find(|argument| believing.requires_expression(argument)).is_some_and(|last| self.requires_expression(last))
            }
            "MINMAXEXPR" => expression.items("args").iter().any(|argument| self.requires_expression(argument)),
            "CASEEXPR" => self.requires(expression, "defresult") && expression.items("args").iter().all(|branch| self.requires(branch, "result")),
            "ARRAYEXPR" | "BOOLEANTEST" | "NULLTEST" => true,
            "SUBLINK" => matches!(expression.text("subLinkType"), Some(EXISTS | ARRAY)),
            "AGGREF" => expression.text("aggfnoid").is_some_and(|function| COUNTS.contains(&function)),
            "WINDOWFUNC" => expression.text("winfnoid").is_some_and(|function| COUNTS.contains(&function)),
            _ => false,
        }
    }

    fn requires_variable(&self, variable: &Node<'_>) -> bool {
        const UPDATE: &str = "2";
        const NOT_MATCHED_BY_SOURCE: &str = "1";
        let (number, query) = (variable.number::<usize>("varno"), self.query);
        let is_unnulled = matches!(variable.items("varnullingrels"), [_]) && (query.items("groupingSets").is_empty() || query.text("hasGroupRTE") == Some("true"));
        let is_returned = variable.text("varreturningtype").is_none_or(|version| version == "0" || query.text("commandType") == Some(UPDATE));
        let is_matched = number == query.number("resultRelation") || query.items("mergeActionList").iter().all(|action| action.text("matchKind") != Some(NOT_MATCHED_BY_SOURCE));
        let relation = number.and_then(|number| self.relation(number)).zip(variable.number("varattno"));
        is_unnulled && is_returned && is_matched && relation.is_some_and(|(relation, column)| self.requires_column_of(relation, column))
    }

    fn requires_cte(&self, reference: &Node<'_>, column: i16) -> bool {
        let Some(scope) = reference.number("ctelevelsup").and_then(|levels| self.enclosing(levels)) else { return false };
        let mut expressions = scope.query.items("cteList").iter();
        let expression = expressions.find(|expression| expression.text("ctename") == reference.text("ctename"));
        let Some(query) = expression.and_then(|expression| expression.field("ctequery")) else { return false };
        let is_assumed = iter::successors(self.assumed, |assumption| assumption.prior).any(|assumption| ptr::eq(assumption.query, query) && assumption.column == column);
        is_assumed || Scope { assumed: Some(&Assumption { query, column, prior: self.assumed }), is_enforced: self.is_enforced, ..scope.nested(query) }.requires_column(column)
    }

    fn requires_column_of(&self, relation: &Node<'_>, column: i16) -> bool {
        const SOURCES: [&str; 4] = ["subquery", "ctename", "groupexprs", "relid"];
        match SOURCES.into_iter().find_map(|name| Some((name, relation.field(name)?))) {
            Some(("subquery", query)) => self.nested(query).requires_column(column),
            Some(("ctename", _)) => self.requires_cte(relation, column),
            Some(("groupexprs", Node::List(expressions))) => {
                let expression = usize::try_from(column).ok().and_then(|number| expressions.get(number.checked_sub(1)?));
                expression.is_some_and(|expression| self.requires_expression(expression))
            }
            Some(("relid", _)) => column < 0 || relation.number("relid").is_some_and(|table| (self.is_enforced)(table, column)),
            _ => false,
        }
    }
}

// --- [COLUMNS]

#[derive(Debug, Clone, Copy, Default)]
pub(super) struct Target {
    pub(super) modifier: Option<i32>,
    pub(super) is_required: bool,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn relations(tree: &str) -> impl Iterator<Item = u32> { tokens(tree).tuple_windows().filter(|(name, _)| *name == ":relid").filter_map(|(_, relation)| relation.parse().ok()) }

pub(super) fn targets(tree: &str, is_enforced: &dyn Fn(u32, i16) -> bool, is_believed: &dyn Fn(u32, i16) -> bool) -> Vec<Target> {
    let body = Node::parse(&mut tokens(tree).peekable());
    let nested = iter::successors(body.as_ref(), |node| match node {
        Node::List(nodes) => nodes.first(),
        Node::Record { .. } | Node::Token(_) => None,
    });
    let Some(query) = nested.last() else { return Vec::new() };
    let scope = Scope { query, outer: None, assumed: None, is_enforced, is_believed };
    let described = |target: &Node<'_>| Target { modifier: target.field("expr").and_then(Node::modifier), is_required: target.number("resno").is_some_and(|column| scope.requires_column(column)) };
    query.columns().map(described).collect()
}

fn tokens(tree: &str) -> impl Iterator<Item = &str> {
    let mut rest = tree;
    iter::from_fn(move || {
        rest = rest.trim_start_matches([' ', '\n', '\t']);
        let mut is_escaped = false;
        let ends = |character: char| {
            let is_delimiter = !is_escaped && matches!(character, ' ' | '\n' | '\t' | '(' | ')' | '{' | '}');
            is_escaped = !is_escaped && character == '\\';
            is_delimiter
        };
        let length = match rest.chars().next()? {
            '(' | ')' | '{' | '}' => 1,
            _ => rest.find(ends).unwrap_or(rest.len()),
        };
        let (token, following) = rest.split_at(length);
        rest = following;
        Some(token)
    })
}
