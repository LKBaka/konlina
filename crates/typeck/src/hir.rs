//! Konlina 高级中间表示（HIR）。
//!
//! 与 AST 的区别：
//! - 每个绑定有唯一 `BindId`，变量引用已解析为 `Local(id)` 或 `Global(path)`；
//! - 语句块里的 `let` 被折叠成嵌套的 `Let` 表达式，便于算法 W 直接处理；
//! - `if let` / `while let` 等语法糖降级为 `Match` / `Loop + Match`；
//! - 类型注解转成 `HType`，泛型参数显式保留为 `HType::Var`。
//!
//! HIR 不做类型推导，只做「名字已解析、结构已规整」的语义骨架。

use std::collections::HashMap;

use konlina_syntax::ast::{BinOp, Literal, UnOp};
use konlina_syntax::token::Span;

use crate::type_::Ty;

/// 绑定的唯一编号，由 lowering 阶段的 `IdGen` 分配。
pub type BindId = u32;
/// 表达式的唯一编号，便于后续诊断与类型标注回填。
pub type ExprId = u32;

// ======================================================================
// HIR 类型（来自源码注解，尚未引入推导变量）
// ======================================================================

#[derive(Debug, Clone, PartialEq)]
pub enum HType {
    /// 具名类型：`i32`、`String`、`Vec<T>`、`std::json::Value`。
    Named { path: Vec<String>, args: Vec<HType> },
    Ref(Box<HType>),
    /// 原始指针：`*T` / `*mut T` / `*const T`（`mutable` 区分 const/mut）。
    Ptr { mutable: bool, inner: Box<HType> },
    Tuple(Vec<HType>),
    Slice(Box<HType>),
    Array(Box<HType>),
    Fn { params: Vec<HType>, ret: Box<HType> },
    Never,
    /// 类型推导占位 `_`。
    Infer,
    /// 泛型参数（如 `max<T>` 中的 `T`）。
    Var(String),
    /// `dyn Trait`：trait 对象（`trait_name` 为 trait 规范名；`bindings` 为关联类型绑定）。
    Dyn { trait_name: String, bindings: Vec<(String, HType)> },
}

impl HType {
    /// 把类型中出现的 `Self` 替换为目标类型名（用于 impl 方法签名）。
    pub fn substitute_self(&self, target: &[String]) -> HType {
        match self {
            HType::Named { path, args } => {
                if path.len() == 1 && path[0] == "Self" {
                    HType::Named { path: target.to_vec(), args: Vec::new() }
                } else {
                    HType::Named {
                        path: path.clone(),
                        args: args.iter().map(|a| a.substitute_self(target)).collect(),
                    }
                }
            }
            HType::Ref(inner) => HType::Ref(Box::new(inner.substitute_self(target))),
            HType::Ptr { mutable, inner } => HType::Ptr {
                mutable: *mutable,
                inner: Box::new(inner.substitute_self(target)),
            },
            HType::Tuple(elems) => {
                HType::Tuple(elems.iter().map(|e| e.substitute_self(target)).collect())
            }
            HType::Slice(inner) => HType::Slice(Box::new(inner.substitute_self(target))),
            HType::Array(inner) => HType::Array(Box::new(inner.substitute_self(target))),
            HType::Fn { params, ret } => HType::Fn {
                params: params.iter().map(|p| p.substitute_self(target)).collect(),
                ret: Box::new(ret.substitute_self(target)),
            },
            other => other.clone(),
        }
    }
}

/// 供后续按名字取泛型边界的占位（保留 HashMap 导入给外部类型映射扩展）。
pub type GenericMap = HashMap<String, HType>;

// ======================================================================
// 绑定与引用
// ======================================================================

#[derive(Debug, Clone, PartialEq)]
pub struct Bind {
    pub id: BindId,
    pub name: String,
    pub span: Span,
    /// 类型检查后回填的最终类型（推导阶段为 None）。
    pub ty: Option<Ty>,
}

impl Bind {
    pub fn new(id: BindId, name: String, span: Span) -> Self {
        Self { id, name, span, ty: None }
    }
}

/// 一个标识符引用解析后的结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Resolved {
    /// 局部变量 / 参数，指向唯一 `BindId`。
    Local(BindId),
    /// 顶层项 / 内建符号 / 已解析的规范路径（如 `geo::Point::new`）。
    Global(Vec<String>),
    /// 外部库路径（程序内无声明、非已知模块前缀，如 `std::fs::read`）。
    External(Vec<String>),
}

// ======================================================================
// 顶层项
// ======================================================================

#[derive(Debug, Clone, PartialEq)]
pub struct HirProgram {
    pub items: Vec<HirItem>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum HirItem {
    Function(HirFunction),
    Struct(HirStruct),
    Enum(HirEnum),
    Const(HirConst),
    /// trait 声明：超 trait、关联类型与方法签名。
    Trait(HirTrait),
    /// impl 块（方法已拆成独立 Function 项，名字为 `<Target>::<method>`）。
    Impl(HirImpl),
    /// `use` 在 HIR 中仅记录路径，供诊断/IDE 使用。
    Use(Vec<String>),
    /// `extern "C"` 外部函数声明：`name` 为语言侧规范名，`symbol` 为链接符号名。
    Extern(HirExternFn),
}

#[derive(Debug, Clone, PartialEq)]
pub struct HirExternFn {
    pub name: String,
    pub symbol: String,
    pub params: Vec<HType>,
    pub ret: Option<HType>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct HirTrait {
    /// 规范名（如 `geo::Show` 或根级 `Show`）。
    pub name: String,
    pub generics: Vec<String>,
    /// 超 trait 规范名（内建 trait 保留简单名，如 `Ord`）。
    pub supertraits: Vec<String>,
    /// 关联类型名、可选默认类型与 trait 约束名（规范名）。
    pub assoc_types: Vec<(String, Option<HType>, Vec<String>)>,
    pub methods: Vec<HirTraitMethod>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct HirTraitMethod {
    pub name: String,
    pub generics: Vec<String>,
    /// 含接收者 `self`（若声明了）；`Self` 保留为 `HType::Named { path: ["Self"] }`。
    pub param_types: Vec<HType>,
    pub ret: Option<HType>,
    /// 方法级 `where Self: ...` 约束（trait 名末段），如 `["Clone"]`。
    pub self_bounds: Vec<String>,
    /// 是否提供了默认实现体。
    pub has_default: bool,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct HirImpl {
    /// 实现的 trait 规范名；`impl Type` 为 None。
    pub trait_name: Option<String>,
    /// 目标类型规范名（如 `geo::Point`）。
    pub target: String,
    /// 目标类型的泛型实参模式（如 `impl<T> Foo for Wrap<T>` 的 `[T]`），用于 overlap 检测。
    pub target_args: Vec<HType>,
    pub generics: Vec<String>,
    /// impl 块泛型参数的 trait 约束（如 `impl<T: Eq> ...` 的 `[("T", ["Eq"])]`），
    /// 用于在 `satisfies` 中按实际类型实参校验约束是否满足。
    pub generic_bounds: Vec<(String, Vec<String>)>,
    /// 该 impl 是否定义在标准库 `std` 模块树内（orphan 规则用：std 自身的 impl 放行）。
    pub in_std: bool,
    /// 关联类型绑定 `type Item = ...;`。
    pub assoc_types: Vec<(String, HType)>,
    /// 方法函数规范名（对应 HirItem::Function 的 name）。
    pub methods: Vec<String>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct HirFunction {
    pub name: String,
    /// 泛型参数名，如 `["T"]`。
    pub generics: Vec<String>,
    /// 每个泛型参数的约束名（trait 路径末段），与 generics 一一对应。
    /// 如 `<T: Ord + Clone>` 对应 `["T"]` 与 `[["Ord", "Clone"]]`。
    pub bounds: Vec<Vec<String>>,
    /// 方法级 `where Self: ...` 约束（trait 默认方法合成时携带），如 `["Clone"]`。
    pub self_bounds: Vec<String>,
    pub params: Vec<Bind>,
    /// 参数类型注解（与 params 一一对应，`_` 为 `HType::Infer`）。
    pub param_types: Vec<HType>,
    pub ret: Option<HType>,
    pub body: HirExpr,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct HirStruct {
    pub name: String,
    pub generics: Vec<String>,
    pub fields: Vec<(String, HType)>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct HirEnum {
    pub name: String,
    pub generics: Vec<String>,
    pub variants: Vec<HirVariant>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct HirVariant {
    pub name: String,
    /// `Tuple` 变体的字段类型；`Unit`/`Struct` 分别为空 / 走 `fields`。
    pub fields: Vec<HType>,
    pub named_fields: Vec<(String, HType)>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct HirConst {
    pub name: String,
    pub ty: Option<HType>,
    pub value: HirExpr,
    pub span: Span,
}

// ======================================================================
// 表达式
// ======================================================================

#[derive(Debug, Clone, PartialEq)]
pub struct HirExpr {
    pub kind: HirExprKind,
    pub span: Span,
    pub id: ExprId,
    /// 类型检查后回填的最终类型（推导阶段为 None）。
    pub ty: Option<Ty>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum HirExprKind {
    Lit(Literal),
    Var(Resolved),
    /// 带显式类型实参的函数引用：`max::<i32>`。
    GenericFn { target: Resolved, type_args: Vec<HType> },
    /// 函数/闭包调用：callee(args...)。
    Call { callee: Box<HirExpr>, args: Vec<HirExpr> },
    /// 闭包，参数绑定分配了唯一 id。
    Closure { params: Vec<Bind>, body: Box<HirExpr> },
    /// 嵌套 let：`let x = value in body`。`ty` 为可选注解。
    Let { bind: Bind, ty: Option<HType>, value: Box<HirExpr>, body: Box<HirExpr> },
    If { cond: Box<HirExpr>, then: Box<HirExpr>, els: Option<Box<HirExpr>> },
    Match { scrutinee: Box<HirExpr>, arms: Vec<HirArm> },
    Binary { op: BinOp, lhs: Box<HirExpr>, rhs: Box<HirExpr> },
    Unary { op: UnOp, expr: Box<HirExpr> },
    Field { base: Box<HirExpr>, name: String, safe: bool },
    Index { base: Box<HirExpr>, index: Box<HirExpr> },
    /// 后缀 `?`：Result/Option 错误传播。
    Try(Box<HirExpr>),
    Tuple(Vec<HirExpr>),
    Array(Vec<HirExpr>),
    /// 结构体字面量，字段名 + 初始化表达式。
    StructLit { path: Vec<String>, fields: Vec<(String, HirExpr)> },
    /// 语句块折叠后的顺序表达式序列，最后一个为块值。
    Block(Vec<HirExpr>),
    Return(Option<Box<HirExpr>>),
    Break,
    Continue,
    /// `loop`；body 内可含 `break` 提前退出。
    Loop(Box<HirExpr>),
    Cast { expr: Box<HirExpr>, ty: HType },
    Await(Box<HirExpr>),
    /// 类型检查中无法继续，用 `!` 兜底。
    Error,
}

#[derive(Debug, Clone, PartialEq)]
pub struct HirArm {
    pub pat: HirPat,
    pub guard: Option<HirExpr>,
    pub body: HirExpr,
    pub span: Span,
}

// ======================================================================
// 模式
// ======================================================================

#[derive(Debug, Clone, PartialEq)]
pub struct HirPat {
    pub kind: HirPatKind,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub enum HirPatKind {
    Wildcard,
    /// 绑定模式中的局部变量，分配了唯一 id。
    Bind(Bind),
    Lit(Literal),
    Tuple(Vec<HirPat>),
    Variant { path: Vec<String>, args: Vec<HirPat> },
    Struct { path: Vec<String>, fields: Vec<(String, HirPat)> },
    Ref(Box<HirPat>),
    Or(Vec<HirPat>),
}

impl HirPat {
    /// 收集该模式引入的所有绑定（用于 arm 作用域）。
    pub fn binds(&self, out: &mut Vec<Bind>) {
        match &self.kind {
            HirPatKind::Bind(b) => out.push(b.clone()),
            HirPatKind::Tuple(ps) | HirPatKind::Or(ps) => {
                for p in ps {
                    p.binds(out);
                }
            }
            HirPatKind::Variant { args, .. } => {
                for p in args {
                    p.binds(out);
                }
            }
            HirPatKind::Struct { fields, .. } => {
                for (_, p) in fields {
                    p.binds(out);
                }
            }
            HirPatKind::Ref(p) => p.binds(out),
            HirPatKind::Wildcard | HirPatKind::Lit(_) => {}
        }
    }
}
