#[derive(Debug, Clone, PartialEq)]
pub struct Script {
    pub statements: Vec<Statement>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ParamDef {
    pub name: String,
    pub cast: Option<CastType>,
    pub is_switch: bool,
    pub default: Option<Expr>,
    pub mandatory: bool,
    pub position: Option<usize>,
    pub value_from_pipeline: bool,
    pub value_from_pipeline_by_property_name: bool,
    pub value_from_remaining_args: bool,
    pub allow_null: bool,
    pub allow_empty_string: bool,
    pub allow_empty_collection: bool,
    pub parameter_set_name: Option<String>,
    pub aliases: Vec<String>,
    pub validate_set: Option<Vec<String>>,
    pub validate_set_ignore_case: bool,
    pub validate_set_error_message: Option<String>,
    pub validate_not_null_or_empty: bool,
    pub validate_range: Option<(f64, f64)>,
    pub validate_pattern: Option<(String, Option<String>)>,
    pub validate_script: Option<(Script, String, Option<String>)>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct FunctionDef {
    pub name: String,
    pub cmdlet_binding: bool,
    pub default_parameter_set_name: Option<String>,
    pub params: Vec<ParamDef>,
    pub begin: Option<Script>,
    pub process: Option<Script>,
    pub end: Option<Script>,
    pub clean: Option<Script>,
    pub body: Option<Script>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum SwitchPattern {
    Value(Expr),
    Default,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CatchClause {
    pub types: Vec<String>,
    pub body: Script,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Statement {
    Chain(Chain),
    Param(Vec<ParamDef>),
    NamedBlocks {
        begin: Option<Script>,
        process: Option<Script>,
        end: Option<Script>,
        clean: Option<Script>,
    },
    Function(FunctionDef),
    If {
        branches: Vec<(Expr, Script)>,
        else_branch: Option<Script>,
    },
    ForEach {
        var_name: String,
        iterable: Expr,
        body: Script,
    },
    For {
        init: Option<Box<Statement>>,
        cond: Option<Expr>,
        step: Option<Box<Statement>>,
        body: Script,
    },
    While {
        cond: Expr,
        body: Script,
    },
    Do {
        body: Script,
        cond: Expr,
        is_until: bool,
    },
    Switch {
        regex: bool,
        wildcard: bool,
        case_sensitive: bool,
        file: bool,
        expr: Expr,
        clauses: Vec<(SwitchPattern, Script)>,
    },
    Try {
        try_body: Script,
        catches: Vec<CatchClause>,
        finally_body: Option<Script>,
    },
    Trap {
        types: Vec<String>,
        body: Script,
    },
    Throw(Option<Expr>),
    Return(Option<Expr>),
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
    Set,             // =
    AddSet,          // +=
    SubSet,          // -=
    NullCoalesceSet, // ??=
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum VarScope {
    #[default]
    Unqualified,
    Global,
    Script,
    Local,
    Private,
}

#[derive(Debug, Clone, PartialEq)]
pub enum AssignTarget {
    Env(String),
    Var(String),
    ScopedVar {
        scope: VarScope,
        name: String,
    },
    TypedVar {
        cast: CastType,
        scope: VarScope,
        name: String,
    },
    Member {
        scope: VarScope,
        var_name: String,
        property: String,
    },
    Index {
        scope: VarScope,
        var_name: String,
        index: Expr,
    },
    StaticMember {
        target: Expr,
        property: String,
    },
    /// `[SomeType] $var = ...` where `SomeType` is not a built-in `CastType`.
    DynamicTypedVar {
        type_name: String,
        scope: VarScope,
        name: String,
    },
    /// `$null = ...` evaluates the right-hand side and discards it.
    Discard,
    Multi(Vec<AssignTarget>),
}

#[derive(Debug, Clone, PartialEq)]
pub enum AssignRhs {
    Expr(Expr),
    Pipeline(Pipeline),
    Statement(Box<Statement>),
    NestedAssign {
        target: Box<AssignTarget>,
        op: AssignOp,
        value: Box<AssignRhs>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InvokeMode {
    Normal,
    Call,      // &
    DotSource, // .
}

#[derive(Debug, Clone, PartialEq)]
pub enum CommandTarget {
    Word(Word),
    ScriptBlock(Script),
    Expr(Expr),
}

#[derive(Debug, Clone, PartialEq)]
pub struct CommandNode {
    pub invoke_mode: InvokeMode,
    pub target: CommandTarget,
    pub args: Vec<CommandArg>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum CommandArg {
    Word(Word),
    Expr(Expr),
    ScriptBlock(Script),
    /// Parameter splatting: `@params` (expands Hashtable into `-Key Val` pairs or Array into positional args)
    Splat(String),
    /// Verbatim stop-parsing remainder introduced by `--%` (expands `%ENV%` only).
    Verbatim(String),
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
    ScopedVar(VarScope, String),
    EnvVar(String),
    UsingVar(String),
    ArrayLiteral(Vec<Expr>),
    ArraySubExpr(Script),
    Hashtable(Vec<(String, Expr)>),
    ScriptBlock(Script),
    TypeLiteral(String),
    SubExpr(Script),
    Paren(Box<Chain>),
    Cast {
        type_name: CastType,
        expr: Box<Expr>,
    },
    /// Deferred/dynamic cast (e.g. `[IntPtr]`, `[UIntPtr]`, `[ref]`, or rare types) resolved at runtime.
    DynamicCast {
        type_name: String,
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
    NullMember {
        target: Box<Expr>,
        property: String,
    },
    DynamicMember {
        target: Box<Expr>,
        property: Box<Expr>,
        null_conditional: bool,
    },
    Index {
        target: Box<Expr>,
        index: Box<Expr>,
    },
    NullIndex {
        target: Box<Expr>,
        index: Box<Expr>,
    },
    MethodCall {
        target: Box<Expr>,
        method: String,
        args: Vec<Expr>,
        null_conditional: bool,
    },
    DynamicMethodCall {
        target: Box<Expr>,
        method: Box<Expr>,
        args: Vec<Expr>,
        null_conditional: bool,
    },
    StaticMember {
        target: Box<Expr>,
        property: String,
    },
    StaticMethodCall {
        target: Box<Expr>,
        method: String,
        args: Vec<Expr>,
    },
    PostfixStep {
        scope: VarScope,
        var_name: String,
        delta: i64,
    },
    PrefixStep {
        scope: VarScope,
        var_name: String,
        delta: i64,
    },
    MemberStep {
        scope: VarScope,
        var_name: String,
        property: String,
        delta: i64,
        prefix: bool,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CastType {
    Int,
    Byte,
    Double,
    String,
    Bool,
    Char,
    Void,
    PSCustomObject,
    Ordered,
    Hashtable,
    Array,
    ObjectArray,
    IntArray,
    StringArray,
    BoolArray,
    Object,
    Version,
    Xml,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnaryOp {
    Not,
    Neg,
    Pos,
    BitNot, // -bnot
    Split,  // unary -split
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BinaryOp {
    // Arithmetic & Bitwise
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    Range, // ..
    BitAnd,
    BitOr,
    BitXor,
    Shl,
    Shr,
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
    // String / Array / Type ops
    Replace(bool),
    Split(bool),
    Join,
    Format, // -f
    Is,
    IsNot,
    As,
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
    ScopedVar(VarScope, String),
    EnvVar(String),
    UsingVar(String),
    SubExpr(Script),
}
