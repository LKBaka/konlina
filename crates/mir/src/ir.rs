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

/// 后端支持的类型。复合类型在机器层统一表示为 GC 对象指针（`I64`）。
/// 小整数（I8/I16/U8/U16）与 I32/U32 在机器层都占 32 位槽（`I32`），
/// 但保留独立的类型标记以决定符号扩展、无符号除法/比较与打印方式。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MirTy {
    I8,
    I16,
    I32,
    I64,
    U8,
    U16,
    U32,
    U64,
    F64,
    Bool,
    Char,
    Unit,
    /// String 堆对象指针。
    Str,
    /// List<T> 堆对象指针（载荷为 8 字节元素槽；元素类型由读取指令给出）。
    List,
    /// 结构体堆对象指针（载荷为 8 字节字段槽，偏移 16 起）。
    Struct,
    /// 枚举堆对象指针（偏移 16 为 tag，偏移 24 起为字段槽）。
    Enum,
    /// 元组堆对象指针（载荷为 8 字节元素槽，偏移 16 起）。
    Tuple,
    /// 函数值 / 闭包对象指针（机器层为 8 字节；闭包对象槽 0 存代码地址）。
    Fn,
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
    /// 字符串常量：调用运行时分配 String 堆对象。
    StrLit { value: String },
    /// 分配堆对象：`kind` 1=String 2=Struct 3=Enum 4=List，`aux` 为长度/标签，
    /// 每个字段占一个 8 字节槽（从偏移 16 起）。
    Alloc {
        kind: i64,
        aux: i64,
        fields: Vec<(MirTy, MirOperand)>,
    },
    /// 读取堆对象槽位。
    FieldGet { base: MirOperand, ty: MirTy, offset: u32 },
    /// 读取 List 元素（无边界检查）。
    ListGet { base: MirOperand, index: MirOperand, elem_ty: MirTy },
    /// 读取枚举 tag（载荷偏移 16 处的 I64）。
    EnumTag { base: MirOperand },
    /// 标量类型转换（`as`）：整数/浮点之间。
    Cast {
        from: MirTy,
        to: MirTy,
        operand: MirOperand,
    },
    /// 函数地址：具名 Konlina 函数（含单态化实例）的入口地址。
    FuncAddr { func: String },
    /// vtable 地址：指向静态只读函数地址表（`MirVtable.name`）的指针。
    VtableAddr { vtable: String },
    /// 间接调用函数值：`func` 为闭包对象指针（槽 0 是代码地址），
    /// 调用约定为 `call(code, env, args...)`（`env` 由调用方放首参）。
    CallIndirect {
        func: MirOperand,
        args: Vec<MirOperand>,
        /// 被调签名（含首位的 env 指针参数）。
        params: Vec<MirTy>,
        ret: MirTy,
    },
    /// 通过原始指针读取一个值（`size` 为字节宽度 1/2/4/8，`signed` 决定符号扩展）。
    Load {
        ptr: MirOperand,
        size: u8,
        signed: bool,
    },
    /// 指针按元素个数偏移：`base + index * scale`（byte address）。
    PtrOffset {
        base: MirOperand,
        index: MirOperand,
        scale: i32,
    },
    /// 指针是否为 null。
    PtrIsNull { base: MirOperand },
}

/// 语句：赋值或不使用返回值的调用（如 `print`）。
#[derive(Debug, Clone, PartialEq)]
pub enum MirStmt {
    Assign { dest: LocalId, value: MirRvalue },
    Call { func: String, args: Vec<MirOperand> },
    /// 写时复制字段赋值：`slot.field = value`。
    /// 后端先调用 `konlina_rt_cow_clone(slot)` 得到可写对象，写回 `slot`，再存字段。
    CowFieldSet {
        slot: LocalId,
        offset: u32,
        ty: MirTy,
        value: MirOperand,
    },
    /// 直接字段赋值（不克隆）：用于通过 `&T` 共享引用写入。
    FieldSet {
        slot: LocalId,
        offset: u32,
        ty: MirTy,
        value: MirOperand,
    },
    /// 列表元素赋值：`slot[index] = value`。
    /// `cow = true` 时先克隆 `slot` 指向的对象并写回槽位（值语义写时复制），
    /// 否则直接写入共享对象（通过 `&T` 引用写入）。
    ListSet {
        slot: LocalId,
        index: MirOperand,
        elem_ty: MirTy,
        value: MirOperand,
        cow: bool,
    },
    /// 通过原始指针写入一个值：`*ptr = value`（`size` 为字节宽度）。
    PtrSet {
        ptr: MirOperand,
        size: u8,
        ty: MirTy,
        value: MirOperand,
    },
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

/// 外部符号声明（`extern "C"`）：后端按原始符号名导入调用。
#[derive(Debug, Clone, PartialEq)]
pub struct MirExtern {
    pub symbol: String,
    pub params: Vec<MirTy>,
    pub ret: MirTy,
}

/// 静态 vtable：`funcs` 按 trait 方法声明顺序（含超 trait）排列的函数名。
/// 后端为每张表发射只读数据（函数地址数组），首个方法位于偏移 0。
#[derive(Debug, Clone, PartialEq)]
pub struct MirVtable {
    /// 链接符号名（`konlina_vtable_<trait>__<concrete>`）。
    pub name: String,
    pub funcs: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct MirModule {
    pub functions: Vec<MirFunction>,
    pub externs: Vec<MirExtern>,
    pub vtables: Vec<MirVtable>,
}
