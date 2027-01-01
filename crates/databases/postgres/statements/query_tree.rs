use core::{iter, ptr};
use std::collections::{HashMap, HashSet};

use serde::{Deserialize, de::IgnoredAny};
use serde_json::Value;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [DEFINITIONS]

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum Nullability {
    #[default]
    Nullable,
    Assumed,
    Nonnullable,
}

#[derive(Debug, Clone, Copy, Default, Deserialize)]
pub(super) struct Attribute {
    pub(super) modifier: Option<i32>,
    pub(super) nullability: Nullability,
}

#[derive(Deserialize)]
pub(super) struct Definitions {
    attributes: HashMap<u32, HashMap<i16, Attribute>>,
    nonnullable_functions: HashSet<u32>,
}

impl Definitions {
    pub(super) fn attribute(&self, table: u32, number: i16) -> Option<&Attribute> { self.attributes.get(&table)?.get(&number) }
}

// --- [CODES]

macro_rules! codes {
    ($($name:ident { $($variant:ident),+ })+) => {$(
        #[derive(Clone, Copy, PartialEq, Eq, Deserialize)]
        #[serde(try_from = "usize")]
        enum $name {
            $($variant),+
        }

        impl TryFrom<usize> for $name {
            type Error = String;

            fn try_from(code: usize) -> Result<Self, String> { [$(Self::$variant),+].get(code).copied().ok_or_else(|| format!("PostgreSQL has no {} {code}", stringify!($name))) }
        }
    )+};
}

codes! {
    CmdType { Unknown, Select, Update, Insert, Delete, Merge, Utility, Nothing }
    CoercionForm { ExplicitCall, ExplicitCast, ImplicitCast, SqlSyntax }
    MergeMatchKind { Matched, NotMatchedBySource, NotMatchedByTarget }
    SetOperation { None, Union, Intersect, Except }
    SubLinkType { Exists, All, Any, RowCompare, Expr, MultiExpr, Array, Cte }
    VarReturningType { Default, Old, New }
}

// --- [QUERIES]

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Query {
    command_type: CmdType,
    result_relation: usize,
    cte_list: Option<Vec<CommonTableExpr>>,
    rtable: Option<Vec<RangeTableEntry>>,
    merge_action_list: Option<Vec<MergeAction>>,
    target_list: Option<Vec<TargetEntry>>,
    returning_list: Option<Vec<TargetEntry>>,
    set_operations: Option<SetOperand>,
}

impl Query {
    pub(super) fn parse(tree: &str) -> Result<Self, serde_path_to_error::Error<serde_json::Error>> {
        let [[query]] = serde_path_to_error::deserialize(node(&mut tokens(tree).peekable()).unwrap_or_default())?;
        Ok(query)
    }

    pub(super) fn described<'query>(&'query self, definitions: &'query Definitions) -> impl Iterator<Item = Attribute> {
        let scope = Scope { query: self, outer: None, visit: None, definitions };
        self.targets().map(move |target| Attribute { nullability: scope.column(target.resno), ..scope.expression(&target.expr) })
    }

    fn targets(&self) -> impl Iterator<Item = &TargetEntry> { self.returning_list.as_ref().or(self.target_list.as_ref()).into_iter().flatten().filter(|target| !target.resjunk) }
}

#[derive(Deserialize)]
struct CommonTableExpr {
    ctename: Value,
    ctequery: Query,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum RangeTableEntry {
    Subquery { subquery: Box<Query> },
    CommonTable { ctename: Value, ctelevelsup: usize },
    Group { groupexprs: Vec<Expression> },
    Relation { relid: u32 },
    Other(IgnoredAny),
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct MergeAction {
    match_kind: MergeMatchKind,
}

#[derive(Deserialize)]
struct TargetEntry {
    expr: Expression,
    resno: i16,
    resjunk: bool,
}

#[derive(Deserialize)]
#[serde(tag = "node", rename_all = "UPPERCASE")]
enum SetOperand {
    RangeTblRef { rtindex: usize },
    SetOperationStmt { op: SetOperation, larg: Box<Self>, rarg: Box<Self> },
}

// --- [EXPRESSIONS]

#[derive(Deserialize)]
#[serde(tag = "node", rename_all = "UPPERCASE", rename_all_fields = "camelCase")]
enum Expression {
    Var(Var),
    Const {
        constisnull: bool,
        constvalue: Option<Vec<i16>>,
    },
    SubLink {
        sub_link_type: SubLinkType,
    },
    FuncExpr {
        funcformat: CoercionForm,
        args: Option<Vec<Self>>,
    },
    #[serde(alias = "WINDOWFUNC")]
    Aggref {
        #[serde(alias = "winfnoid")]
        aggfnoid: u32,
    },
    CoalesceExpr {
        args: Vec<Self>,
    },
    MinMaxExpr {
        args: Vec<Self>,
    },
    CaseExpr {
        args: Vec<CaseWhen>,
        defresult: Box<Self>,
    },
    #[serde(alias = "ARRAYCOERCEEXPR", alias = "COERCETODOMAIN", alias = "COERCEVIAIO", alias = "COLLATEEXPR")]
    RelabelType {
        arg: Box<Self>,
        resulttypmod: Option<i32>,
    },
    #[serde(alias = "ARRAYEXPR", alias = "BOOLEANTEST", alias = "DISTINCTEXPR", alias = "GROUPINGFUNC", alias = "MERGESUPPORTFUNC", alias = "ROWEXPR")]
    NullTest,
    #[serde(other)]
    Other,
}

#[derive(Deserialize)]
struct Var {
    varno: usize,
    varattno: i16,
    vartypmod: i32,
    varnullingrels: Vec<usize>,
    varlevelsup: usize,
    varreturningtype: VarReturningType,
}

#[derive(Deserialize)]
struct CaseWhen {
    result: Expression,
}

// --- [SCOPES]

struct Visit<'scope> {
    table: &'scope CommonTableExpr,
    column: i16,
    previous: Option<&'scope Self>,
}

#[derive(Clone, Copy)]
struct Scope<'scope> {
    query: &'scope Query,
    outer: Option<&'scope Self>,
    visit: Option<&'scope Visit<'scope>>,
    definitions: &'scope Definitions,
}

impl Scope<'_> {
    const fn nested<'scope>(&'scope self, query: &'scope Query) -> Scope<'scope> { Scope { query, outer: Some(self), ..*self } }
    fn enclosing(&self, levels: usize) -> Option<&Self> { iter::successors(Some(self), |scope| scope.outer).nth(levels) }

    fn column(&self, number: i16) -> Nullability {
        match &self.query.set_operations {
            Some(operation) => self.set_operation(operation, number),
            None => self.query.targets().find(|target| target.resno == number).map_or_default(|target| self.expression(&target.expr).nullability),
        }
    }

    fn set_operation(&self, operand: &SetOperand, column: i16) -> Nullability {
        match operand {
            SetOperand::RangeTblRef { rtindex } => self.relation(*rtindex, column),
            SetOperand::SetOperationStmt { op, larg, rarg } => {
                let [left, right] = [larg, rarg].map(|side| self.set_operation(side, column));
                match op {
                    SetOperation::Except => left,
                    SetOperation::Intersect => left.max(right),
                    SetOperation::None | SetOperation::Union => left.min(right),
                }
            }
        }
    }

    fn relation(&self, number: usize, column: i16) -> Nullability {
        match self.query.rtable.as_ref().and_then(|entries| entries.get(number.checked_sub(1)?)) {
            Some(RangeTableEntry::Subquery { subquery }) => self.nested(subquery).column(column),
            Some(RangeTableEntry::CommonTable { ctename, ctelevelsup }) => self.common_table(ctename, *ctelevelsup, column).unwrap_or_default(),
            Some(RangeTableEntry::Group { groupexprs }) => iter::zip(1.., groupexprs).find(|(number, _)| *number == column).map_or_default(|(_, expression)| self.expression(expression).nullability),
            Some(RangeTableEntry::Relation { .. }) if column < 0 => Nullability::Nonnullable,
            Some(RangeTableEntry::Relation { relid }) => self.definitions.attribute(*relid, column).map_or_default(|attribute| attribute.nullability),
            Some(RangeTableEntry::Other(_)) | None => Nullability::Nullable,
        }
    }

    fn common_table(&self, name: &Value, levels: usize, column: i16) -> Option<Nullability> {
        let scope = self.enclosing(levels)?;
        let table = scope.query.cte_list.iter().flatten().find(|table| table.ctename == *name)?;
        let recursion = iter::successors(self.visit, |visit| visit.previous).find(|visit| ptr::eq(visit.table, table) && visit.column == column);
        let visit = Visit { table, column, previous: self.visit };
        Some(recursion.map_or_else(|| Scope { visit: Some(&visit), ..scope.nested(&table.ctequery) }.column(column), |_| Nullability::Nonnullable))
    }

    fn expression(&self, expression: &Expression) -> Attribute {
        let of = |part: &Expression| self.expression(part).nullability;
        let (nullability, modifier) = match expression {
            Expression::Const { constisnull: false, .. } | Expression::SubLink { sub_link_type: SubLinkType::Exists | SubLinkType::Array } | Expression::NullTest => (Nullability::Nonnullable, None),
            Expression::Aggref { aggfnoid } if self.definitions.nonnullable_functions.contains(aggfnoid) => (Nullability::Nonnullable, None),
            Expression::Var(variable) => (self.variable(variable).unwrap_or_default(), Some(variable.vartypmod)),
            Expression::RelabelType { arg, resulttypmod } => (of(arg), *resulttypmod),
            Expression::CoalesceExpr { args } => (args.iter().map(of).find(|nullability| *nullability != Nullability::Nullable).unwrap_or_default(), None),
            Expression::MinMaxExpr { args } => (args.iter().map(of).max().unwrap_or_default(), None),
            Expression::CaseExpr { args, defresult } => (args.iter().map(|branch| of(&branch.result)).fold(of(defresult), Nullability::min), None),
            Expression::FuncExpr { funcformat: CoercionForm::ExplicitCast | CoercionForm::ImplicitCast, args: Some(args) } => {
                let datum = args.get(1).and_then(|argument| if let Expression::Const { constvalue, .. } = argument { constvalue.as_ref()?.first_chunk() } else { None });
                (Nullability::Nullable, datum.map(|bytes| i32::from_le_bytes(bytes.map(|byte: i16| byte.to_le_bytes()[0]))))
            }
            Expression::Const { .. } | Expression::SubLink { .. } | Expression::FuncExpr { .. } | Expression::Aggref { .. } | Expression::Other => (Nullability::Nullable, None),
        };
        Attribute { modifier: modifier.filter(|modifier| !modifier.is_negative()), nullability }
    }

    fn variable(&self, variable: &Var) -> Option<Nullability> {
        let scope = Scope { visit: self.visit, ..*self.enclosing(variable.varlevelsup)? };
        let Query { command_type, result_relation, merge_action_list, .. } = scope.query;
        let has_version = variable.varreturningtype == VarReturningType::Default || *command_type == CmdType::Update;
        let has_source = *result_relation == variable.varno || merge_action_list.iter().flatten().all(|action| action.match_kind != MergeMatchKind::NotMatchedBySource);
        (variable.varnullingrels.is_empty() && has_version && has_source).then(|| scope.relation(variable.varno, variable.varattno))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn node<'tree>(tokens: &mut iter::Peekable<impl Iterator<Item = &'tree str>>) -> Option<Value> {
    Some(match tokens.next()? {
        "<>" => Value::Null,
        "(" => {
            tokens.next_if(|token| matches!(*token, "b" | "i" | "o" | "x"));
            Value::Array(iter::from_fn(|| tokens.next_if_eq(&")").is_none().then(|| node(tokens))?).collect())
        }
        "{" => {
            let kind = ("node".to_owned(), Value::from(tokens.next()?));
            let field = || {
                let name = tokens.next()?.strip_prefix(':')?;
                let value = node(tokens)?;
                let datum = tokens.next_if_eq(&"[").map(|_| tokens.by_ref().map_while(|token| token.parse::<i16>().ok()).collect());
                Some((name.to_owned(), datum.unwrap_or(value)))
            };
            Value::Object(iter::once(kind).chain(iter::from_fn(field)).collect())
        }
        token => token.parse().unwrap_or_else(|_| Value::from(token)),
    })
}

fn tokens(tree: &str) -> impl Iterator<Item = &str> {
    let mut rest = tree;
    iter::from_fn(move || {
        let unread = rest.trim_start_matches([' ', '\n', '\t']);
        let ends = unread.match_indices([' ', '\n', '\t', '(', ')', '{', '}']).map(|(at, _)| unread.split_at(at).0);
        let end = ends.map(|token| (token.len(), token.trim_end_matches('\\').len())).find(|(length, unescaped)| (length - unescaped).is_multiple_of(2));
        let (token, following) = unread.split_at_checked(end.map_or(unread.len(), |(length, _)| length).max(1))?;
        rest = following;
        Some(token)
    })
}
