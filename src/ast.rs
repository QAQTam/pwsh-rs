#[derive(Debug, Clone, PartialEq)]
pub struct Script {
    pub statements: Vec<Statement>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Statement {
    Chain(Chain),
    If {
        branches: Vec<(Expr, Script)>,
        else_branch: Option<Script>,
    },
    ForEach {
        var_name: String,
        iterable: Expr,
        body: Script,
    },
    While {
        cond: Expr,
        body: Script,
    },
    Break,
    Continue,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Chain {
    pub first: Pipeline,
    pub rest: Vec<(ChainOp, Pipeline)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChainOp {
    And, // &&
    Or,  // ||
}

#[derive(Debug, Clone, PartialEq)]
pub struct Pipeline {
    pub elements: Vec<PipelineElement>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PipelineElement {
    pub kind: ElementKind,
    pub redirections: Vec<Redirection>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ElementKind {
    Assign {
        target: AssignTarget,
        op: AssignOp,
        value: AssignRhs,
    },
    Exit {
        code: Option<Expr>,
    },
    Expr(Expr),
    Command(CommandNode),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AssignOp {
    Set,    // =
    AddSet, // +=
    SubSet, // -=
}

#[derive(Debug, Clone, PartialEq)]
pub enum AssignTarget {
    Env(String),
    Var(String),
}

#[derive(Debug, Clone, PartialEq)]
pub enum AssignRhs {
    Expr(Expr),
    Pipeline(Pipeline),
}

#[derive(Debug, Clone, PartialEq)]
pub struct CommandNode {
    pub call_operator: bool,
    pub name: Word,
    pub args: Vec<CommandArg>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum CommandArg {
    Word(Word),
    Expr(Expr),
    ScriptBlock(Script),
    /// Comma-separated argument list such as `Select-Object Name, Length`
    List(Vec<CommandArg>),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Redirection {
    pub stream: RedirStream,
    pub target: RedirTarget,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RedirStream {
    Success, // 1> or >
    Error,   // 2>
    All,     // *>
}

#[derive(Debug, Clone, PartialEq)]
pub enum RedirTarget {
    File { path: Word, append: bool },
    Null,
    MergeToSuccess, // 2>&1 or *>&1
}

#[derive(Debug, Clone, PartialEq)]
pub enum Expr {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    String(Word),
    Var(String),
    EnvVar(String),
    ArrayLiteral(Vec<Expr>),
    ArraySubExpr(Script),
    Hashtable(Vec<(String, Expr)>),
    ScriptBlock(Script),
    SubExpr(Script),
    Paren(Box<Chain>),
    Cast {
        type_name: CastType,
        expr: Box<Expr>,
    },
    Unary {
        op: UnaryOp,
        expr: Box<Expr>,
    },
    Binary {
        op: BinaryOp,
        lhs: Box<Expr>,
        rhs: Box<Expr>,
    },
    Ternary {
        cond: Box<Expr>,
        then_expr: Box<Expr>,
        else_expr: Box<Expr>,
    },
    Member {
        target: Box<Expr>,
        property: String,
    },
    Index {
        target: Box<Expr>,
        index: Box<Expr>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CastType {
    Int,
    Double,
    String,
    Bool,
    PSCustomObject,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnaryOp {
    Not,
    Neg,
    Pos,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BinaryOp {
    // Arithmetic
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    Range, // ..
    // Logical
    And,
    Or,
    Xor,
    NullCoalesce, // ??
    // Comparison (bool = case_sensitive)
    Eq(bool),
    Ne(bool),
    Gt(bool),
    Ge(bool),
    Lt(bool),
    Le(bool),
    Like(bool),
    NotLike(bool),
    Match(bool),
    NotMatch(bool),
    Contains(bool),
    NotContains(bool),
    In(bool),
    NotIn(bool),
    // String / Array ops
    Replace(bool),
    Split(bool),
    Join,
}

/// A word composed of literal and expandable parts (used in both command arguments and interpolated strings).
#[derive(Debug, Clone, PartialEq)]
pub struct Word {
    pub parts: Vec<WordPart>,
    pub quoted: bool,
    pub single_quoted: bool,
}

impl Word {
    pub fn literal(s: impl Into<String>) -> Self {
        Self {
            parts: vec![WordPart::Literal(s.into())],
            quoted: false,
            single_quoted: false,
        }
    }

    pub fn is_null_var(&self) -> bool {
        !self.quoted
            && self.parts.len() == 1
            && matches!(&self.parts[0], WordPart::Var(v) if v.eq_ignore_ascii_case("null"))
    }

    pub fn as_simple_literal(&self) -> Option<&str> {
        if self.parts.len() == 1 {
            if let WordPart::Literal(s) = &self.parts[0] {
                return Some(s.as_str());
            }
        }
        None
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum WordPart {
    Literal(String),
    Var(String),
    EnvVar(String),
    SubExpr(Script),
}
