//! Konlina MIR（中层中间表示）。
//!
//! 与 HIR 的区别：
//! - 控制流显式化：函数由基本块组成，每块以终止符（跳转/分支/返回/不可达）结束；
//! - `let` / 块嵌套展平为「局部变量 + 赋值语句」；
//! - `if` / `match` / `loop` 降级为基本块之间的跳转；
//! - 每个局部变量都带机器层面的标量类型（`MirTy`），不再有类型变量。

/// 基本块编号（即 `MirFunction::blocks` 的下标）。
pub type BlockId = u32;
/// 局部变量编号（即 `MirFunction::locals` 的下标）。
pub type LocalId = u32;

/// 后端支持的标量机器类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MirTy {
    I32,
    I64,
    F64,
    Bool,
    Char,
    Unit,
}

/// 常量操作数。
#[derive(Debug, Clone, PartialEq)]
pub enum MirConst {
    Int(i64),
    Float(f64),
    Bool(bool),
    Char(char),
    /// 目前只允许直接作为 `print` 的实参（运行时按指针 + 长度读取）。
    Str(String),
    Unit,
}

/// 操作数：局部变量或常量。
#[derive(Debug, Clone, PartialEq)]
pub enum MirOperand {
    Copy(LocalId),
    Const(MirConst),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MirBinOp {
    Add,
    Sub,
    Mul,
    Div,
    Rem,
    BitAnd,
    BitOr,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MirUnOp {
    Neg,
    Not,
}

/// 右值：产生一个值。
#[derive(Debug, Clone, PartialEq)]
pub enum MirRvalue {
    Use(MirOperand),
    Binary {
        op: MirBinOp,
        /// 运算数类型（比较运算的结果类型始终是 `Bool`）。
        ty: MirTy,
        lhs: MirOperand,
        rhs: MirOperand,
    },
    Unary {
        op: MirUnOp,
        ty: MirTy,
        operand: MirOperand,
    },
    Call {
        /// 普通函数名，或 `konlina_rt_*` 运行时函数名。
        func: String,
        args: Vec<MirOperand>,
    },
}

/// 语句：赋值或不使用返回值的调用（如 `print`）。
#[derive(Debug, Clone, PartialEq)]
pub enum MirStmt {
    Assign { dest: LocalId, value: MirRvalue },
    Call { func: String, args: Vec<MirOperand> },
}

/// 基本块终止符。
#[derive(Debug, Clone, PartialEq)]
pub enum MirTerminator {
    Goto(BlockId),
    Branch {
        cond: MirOperand,
        then_block: BlockId,
        else_block: BlockId,
    },
    /// 多路整数分支：`scrutinee == case` 跳对应块，否则跳 `default`。
    Switch {
        scrutinee: MirOperand,
        cases: Vec<(i64, BlockId)>,
        default: BlockId,
    },
    Return(Option<MirOperand>),
    /// 不可达（如 match 失败兜底），后端生成 trap。
    Unreachable,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MirBlock {
    pub stmts: Vec<MirStmt>,
    pub term: MirTerminator,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MirLocal {
    pub name: String,
    pub ty: MirTy,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MirFunction {
    pub name: String,
    /// 参数局部变量编号（与 HIR 参数一一对应；`Unit` 参数在后端签名里被省略）。
    pub params: Vec<LocalId>,
    pub locals: Vec<MirLocal>,
    pub ret: MirTy,
    pub blocks: Vec<MirBlock>,
    pub entry: BlockId,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct MirModule {
    pub functions: Vec<MirFunction>,
}
