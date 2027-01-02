//! Konlina 抽象语法树（AST）。
//!
//! AST 忠实保留源码结构，不做语义折叠；后续语义分析与代码生成可直接消费。

use crate::token::Span;

// ======================================================================
// 程序与顶层项
// ======================================================================

#[derive(Debug, Clone, PartialEq)]
pub struct Program {
    pub items: Vec<Item>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Item {
    Function(Function),
    Struct(StructDef),
    Enum(EnumDef),
    Impl(ImplDef),
    Use(UseDecl),
    TypeAlias(TypeAlias),
    Const(ConstDef),
    /// `mod foo { ... }`（内联）或 `mod foo;`（由模块加载器定位到文件后填入 `items`）。
    Mod(ModDecl),
    Trait(TraitDef),
    /// `extern "C" { fn ...; }` 或 `extern "C" fn ...;`
    Extern(ExternBlock),
}

/// 外部语言函数声明块。
#[derive(Debug, Clone, PartialEq)]
pub struct ExternBlock {
    /// ABI 字符串（当前只支持 `"C"`）。
    pub abi: String,
    pub functions: Vec<ExternFn>,
    pub is_pub: bool,
    pub span: Span,
}

/// 一条外部函数声明（无函数体，由链接器解析符号）。
#[derive(Debug, Clone, PartialEq)]
pub struct ExternFn {
    pub name: String,
    pub params: Vec<Param>,
    pub ret: Option<Type>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ModDecl {
    pub name: String,
    /// 内联模块体；外部模块声明在加载前为空、`external = true`。
    pub items: Vec<Item>,
    pub is_pub: bool,
    pub external: bool,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TraitDef {
    pub name: String,
    pub generics: Vec<GenericParam>,
    /// `trait A: B + C` 中的超 trait。
    pub supertraits: Vec<Type>,
    pub assoc_types: Vec<AssocTypeDecl>,
    pub methods: Vec<TraitMethod>,
    pub is_pub: bool,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct AssocTypeDecl {
    pub name: String,
    /// `type Iter: Iterator;` 中的 trait 约束。
    pub bounds: Vec<Type>,
    /// `type Item = i32;` 的默认值。
    pub default: Option<Type>,
    pub span: Span,
}

/// trait 中的方法声明：可带默认实现体（`body = Some`），也可只有签名（以 `;` 结束）。
#[derive(Debug, Clone, PartialEq)]
pub struct TraitMethod {
    pub name: String,
    pub generics: Vec<GenericParam>,
    pub params: Vec<Param>,
    pub ret: Option<Type>,
    /// 方法级 `where Self: ...` 约束（如 `where Self: Clone`）。
    pub self_bounds: Vec<Type>,
    pub body: Option<Block>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Function {
    pub name: String,
    pub generics: Vec<GenericParam>,
    pub params: Vec<Param>,
    pub ret: Option<Type>,
    pub body: Block,
    pub is_pub: bool,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct StructDef {
    pub name: String,
    pub generics: Vec<GenericParam>,
    pub fields: Vec<Field>,
    pub is_pub: bool,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct EnumDef {
    pub name: String,
    pub generics: Vec<GenericParam>,
    pub variants: Vec<Variant>,
    pub is_pub: bool,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Variant {
    Unit { name: String, span: Span },
    /// `Some(T)` / `Ok(T, E)`
    Tuple { name: String, fields: Vec<Type>, span: Span },
    /// `Variant { x: T, y: T }`
    Struct { name: String, fields: Vec<Field>, span: Span },
}

#[derive(Debug, Clone, PartialEq)]
pub struct ImplDef {
    pub generics: Vec<GenericParam>,
    /// `impl Trait for Type` 中的 Trait；`impl Type` 则为 None。
    pub trait_path: Option<Type>,
    pub target: Type,
    /// 关联类型绑定：`type Item = i32;`。
    pub assoc_types: Vec<(String, Type, Span)>,
    pub methods: Vec<Function>,
    pub is_pub: bool,
    pub span: Span,
}

/// `use` 声明：`path` 是导入前缀，`items` 列出具体导入项。
///
/// - `use a::b::c;` → path `[a, b]`, items `[c]`
/// - `use a::b as x;` → path `[a]`, items `[b as x]`
/// - `use a::b::{c, d as e};` → path `[a, b]`, items `[c, d as e]`
/// - `use a::b::*;` → path `[a, b]`, items `[*]`
#[derive(Debug, Clone, PartialEq)]
pub struct UseDecl {
    pub path: Vec<String>,
    pub items: Vec<UseItem>,
    pub is_pub: bool,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct UseItem {
    pub name: String,
    pub alias: Option<String>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TypeAlias {
    pub name: String,
    pub generics: Vec<GenericParam>,
    pub ty: Type,
    pub is_pub: bool,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ConstDef {
    pub name: String,
    pub ty: Option<Type>,
    pub value: Expr,
    pub is_pub: bool,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct GenericParam {
    pub name: String,
    /// 约束，如 `T: Ord + Clone`。
    pub bounds: Vec<Type>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Param {
    pub name: String,
    /// `T` 为 clone/CoW 语义，`&T` 为共享可变引用。
    pub ty: Type,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Field {
    pub name: String,
    pub ty: Type,
    pub span: Span,
}

// ======================================================================
// 类型
// ======================================================================

#[derive(Debug, Clone, PartialEq)]
pub enum Type {
    /// 具名类型 / 路径，可带泛型实参：`Vec<T>`、`std::json::Value`。
    Named { path: Vec<String>, args: Vec<Type>, span: Span },
    /// `&T`：共享可变引用，无生命周期标注。
    Ref { inner: Box<Type>, span: Span },
    /// `*T` / `*mut T` / `*const T`：原始指针类型。
    Ptr { mutable: bool, inner: Box<Type>, span: Span },
    /// `T?`：可空类型，配合 `?.` / `??`。
    Nullable { inner: Box<Type>, span: Span },
    /// `(A, B)`
    Tuple { elems: Vec<Type>, span: Span },
    /// `[T]`
    Slice { inner: Box<Type>, span: Span },
    /// `[T; N]`
    Array { inner: Box<Type>, len: Box<Expr>, span: Span },
    /// `fn(A, B) -> R`
    Fn { params: Vec<Type>, ret: Box<Type>, span: Span },
    /// `!`
    Never { span: Span },
    /// `_`，类型推导占位
    Infer { span: Span },
    /// `dyn Trait` / `dyn Trait<Item = i32>`：trait 对象类型（首版仅允许出现在 `&dyn Trait` 位置）。
    /// `bindings` 为关联类型绑定（`Item = i32`）。
    DynTrait { path: Vec<String>, bindings: Vec<(String, Type)>, span: Span },
}

impl Type {
    pub fn span(&self) -> Span {
        match self {
            Type::Named { span, .. }
            | Type::Ref { span, .. }
            | Type::Ptr { span, .. }
            | Type::Nullable { span, .. }
            | Type::Tuple { span, .. }
            | Type::Slice { span, .. }
            | Type::Array { span, .. }
            | Type::Fn { span, .. }
            | Type::Never { span }
            | Type::Infer { span }
            | Type::DynTrait { span, .. } => *span,
        }
    }
}

// ======================================================================
// 语句与语句块
// ======================================================================

#[derive(Debug, Clone, PartialEq)]
pub struct Block {
    pub stmts: Vec<Stmt>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Stmt {
    Let {
        name: String,
        ty: Option<Type>,
        value: Option<Expr>,
        span: Span,
    },
    Item(Item),
    /// `terminated` 表示是否存在分号，影响块尾表达式语义。
    Expr {
        expr: Expr,
        terminated: bool,
        span: Span,
    },
}

// ======================================================================
// 表达式
// ======================================================================

#[derive(Debug, Clone, PartialEq)]
pub struct Expr {
    pub kind: ExprKind,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ExprKind {
    Literal(Literal),
    Ident(String),
    Path(Vec<String>),
    /// 带显式类型实参的路径：`max::<i32>`、`std::math::abs::<f64>`。
    GenericPath { path: Vec<String>, args: Vec<Type> },
    Unary { op: UnOp, expr: Box<Expr> },
    Binary { op: BinOp, lhs: Box<Expr>, rhs: Box<Expr> },
    Call { callee: Box<Expr>, args: Vec<Expr> },
    /// `base.name` 或 `base?.name`（safe = true）
    Field { base: Box<Expr>, name: String, safe: bool },
    Index { base: Box<Expr>, index: Box<Expr> },
    /// 后缀 `expr?`：Result/Option 错误传播
    Try(Box<Expr>),
    If {
        cond: Box<Expr>,
        then_branch: Block,
        else_branch: Option<Box<ElseBranch>>,
    },
    IfLet {
        pat: Pattern,
        expr: Box<Expr>,
        then_branch: Block,
        else_branch: Option<Box<ElseBranch>>,
    },
    Match { scrutinee: Box<Expr>, arms: Vec<MatchArm> },
    Block(Block),
    Return(Option<Box<Expr>>),
    Break,
    Continue,
    Loop(Block),
    While { cond: Box<Expr>, body: Block },
    WhileLet { pat: Pattern, expr: Box<Expr>, body: Block },
    For { pat: Pattern, iter: Box<Expr>, body: Block },
    StructLit {
        path: Vec<String>,
        fields: Vec<FieldInit>,
        spread: Option<Box<Expr>>,
    },
    Tuple(Vec<Expr>),
    Array(Vec<Expr>),
    Closure { params: Vec<Param>, body: Box<Expr> },
    Cast { expr: Box<Expr>, ty: Type },
    Await(Box<Expr>),
}

impl Expr {
    pub fn span(&self) -> Span {
        self.span
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Literal {
    Int(i64),
    Float(f64),
    Str(String),
    Char(char),
    Bool(bool),
}

#[derive(Debug, Clone, PartialEq)]
pub enum ElseBranch {
    Block(Block),
    If(Box<Expr>),
}

#[derive(Debug, Clone, PartialEq)]
pub struct FieldInit {
    pub name: String,
    pub value: Expr,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BinOp {
    Assign,
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    And,
    Or,
    BitAnd,
    BitOr,
    Coalesce,
    Range,
    RangeInclusive,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UnOp {
    Neg,
    Not,
    Ref,
    Deref,
    Try,
}

// ======================================================================
// 模式匹配
// ======================================================================

#[derive(Debug, Clone, PartialEq)]
pub struct Pattern {
    pub kind: PatternKind,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub enum PatternKind {
    Wildcard,
    Binding(String),
    Literal(Literal),
    Tuple(Vec<Pattern>),
    /// `Some(x)`、`Ok(v)`、`module::Variant(_)`
    Variant { path: Vec<String>, args: Vec<Pattern> },
    /// `Point { x, y: 0 }`
    Struct { path: Vec<String>, fields: Vec<(String, Pattern)> },
    Ref(Box<Pattern>),
    /// `A | B`
    Or(Vec<Pattern>),
}

#[derive(Debug, Clone, PartialEq)]
pub struct MatchArm {
    pub pattern: Pattern,
    pub guard: Option<Expr>,
    pub body: ArmBody,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ArmBody {
    Expr(Expr),
    Block(Block),
}
