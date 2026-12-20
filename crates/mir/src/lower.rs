//! HIR → MIR 降级。
//!
//! 输入是 HIR（名字已解析）与类型检查产物（`CheckedProgram`，含每个表达式/绑定的最终类型）。
//! 输出是标量 MIR：复合类型（struct/enum/String 值/集合/闭包）当前会给出带 span 的诊断。

use std::collections::{HashMap, HashSet};
use std::fmt;

use konlina_syntax::ast::{BinOp, Literal, UnOp};
use konlina_syntax::token::Span;
use konlina_typeck::{
    Bind, CheckedFunction, CheckedProgram, HirExpr, HirExprKind, HirFunction, HirItem, HirPat,
    HirPatKind, HirProgram, Resolved, Ty,
};

use crate::ir::*;

#[derive(Debug, Clone, PartialEq)]
pub struct MirError {
    pub message: String,
    pub span: Span,
}

impl fmt::Display for MirError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} (at {})", self.message, self.span)
    }
}

impl std::error::Error for MirError {}

pub type MResult<T> = Result<T, MirError>;

fn err(message: impl Into<String>, span: Span) -> MirError {
    MirError { message: message.into(), span }
}

#[derive(Debug, Clone)]
struct FnSig {
    params: Vec<MirTy>,
    ret: MirTy,
}

/// 把 `Ty` 映射到后端支持的标量机器类型。
fn mir_ty(ty: &Ty, span: Span) -> MResult<MirTy> {
    match ty {
        Ty::Con(name) => match name.as_str() {
            "i8" | "i16" | "i32" | "u8" | "u16" | "u32" => Ok(MirTy::I32),
            "i64" | "u64" => Ok(MirTy::I64),
            "f32" | "f64" => Ok(MirTy::F64),
            "bool" => Ok(MirTy::Bool),
            "char" => Ok(MirTy::Char),
            "Unit" | "Never" => Ok(MirTy::Unit),
            "String" => Ok(MirTy::Str),
            other => Err(err(
                format!("代码生成尚不支持类型 `{}`（当前只支持标量类型）", other),
                span,
            )),
        },
        Ty::Tuple(elems) if elems.is_empty() => Ok(MirTy::Unit),
        Ty::Never => Ok(MirTy::Unit),
        Ty::Constrained(inner, _) => mir_ty(inner, span),
        Ty::Var(v) => Err(err(
            format!("无法确定表达式类型（未求解的类型变量 ?{}）", v),
            span,
        )),
        other => Err(err(
            format!("代码生成尚不支持类型 {:?}（当前只支持标量类型）", other),
            span,
        )),
    }
}

/// 把整个程序降级为 MIR；泛型函数暂不生成代码（调用处会报错）。
pub fn lower_module(hir: &HirProgram, checked: &CheckedProgram) -> MResult<MirModule> {
    let mut checked_by_name: HashMap<&str, &CheckedFunction> = HashMap::new();
    for cf in &checked.functions {
        checked_by_name.insert(cf.name.as_str(), cf);
    }

    let mut ctx = ModuleCtx {
        checked,
        sigs: HashMap::new(),
        generic_fns: HashSet::new(),
        fn_spans: HashMap::new(),
    };

    for item in &hir.items {
        if let HirItem::Function(f) = item {
            ctx.fn_spans.insert(f.name.clone(), f.span);
            if !f.generics.is_empty() {
                ctx.generic_fns.insert(f.name.clone());
                continue;
            }
            let cf = checked_by_name.get(f.name.as_str()).ok_or_else(|| {
                err(format!("内部错误：函数 `{}` 缺少类型检查结果", f.name), f.span)
            })?;
            let params = cf
                .params
                .iter()
                .map(|t| mir_ty(t, f.span))
                .collect::<MResult<Vec<_>>>()?;
            let ret = mir_ty(&cf.ret, f.span)?;
            ctx.sigs.insert(f.name.clone(), FnSig { params, ret });
        }
    }

    let mut functions = Vec::new();
    for item in &hir.items {
        if let HirItem::Function(f) = item {
            if !f.generics.is_empty() {
                continue;
            }
            let cf = checked_by_name.get(f.name.as_str()).ok_or_else(|| {
                err(format!("内部错误：函数 `{}` 缺少类型检查结果", f.name), f.span)
            })?;
            functions.push(lower_function(f, cf, &ctx)?);
        }
    }

    Ok(MirModule { functions })
}

struct ModuleCtx<'a> {
    checked: &'a CheckedProgram,
    sigs: HashMap<String, FnSig>,
    generic_fns: HashSet<String>,
    fn_spans: HashMap<String, Span>,
}

struct LoopCtx {
    break_block: BlockId,
    continue_block: BlockId,
    used_break: bool,
}

struct FnLower<'a> {
    ctx: &'a ModuleCtx<'a>,
    locals: Vec<MirLocal>,
    blocks: Vec<MirBlock>,
    cur: Option<BlockId>,
    bind_map: HashMap<u32, LocalId>,
    loops: Vec<LoopCtx>,
}

impl<'a> FnLower<'a> {
    // ------------------------------------------------------------------
    // 结构体辅助
    // ------------------------------------------------------------------

    fn new_block(&mut self) -> BlockId {
        let id = self.blocks.len() as BlockId;
        self.blocks.push(MirBlock { stmts: Vec::new(), term: MirTerminator::Unreachable });
        id
    }

    fn new_local(&mut self, name: &str, ty: MirTy) -> LocalId {
        let id = self.locals.len() as LocalId;
        self.locals.push(MirLocal { name: name.to_string(), ty });
        id
    }

    fn temp(&mut self, ty: MirTy) -> LocalId {
        self.new_local("_tmp", ty)
    }

    fn emit_stmt(&mut self, stmt: MirStmt) {
        if let Some(b) = self.cur {
            self.blocks[b as usize].stmts.push(stmt);
        }
    }

    fn emit_term(&mut self, term: MirTerminator) {
        if let Some(b) = self.cur.take() {
            self.blocks[b as usize].term = term;
        }
    }

    fn expr_ty(&self, e: &HirExpr) -> MResult<Ty> {
        self.ctx.checked.expr_types.get(&e.id).cloned().ok_or_else(|| {
            err("内部错误：表达式缺少类型标注", e.span)
        })
    }

    fn bind_ty(&self, id: u32, span: Span) -> MResult<Ty> {
        self.ctx
            .checked
            .bind_types
            .get(&id)
            .cloned()
            .ok_or_else(|| err("内部错误：绑定缺少类型标注", span))
    }

    fn lookup_local(&self, id: u32, span: Span) -> MResult<LocalId> {
        self.bind_map
            .get(&id)
            .copied()
            .ok_or_else(|| err("内部错误：局部变量未分配 MIR 槽位", span))
    }

    // ------------------------------------------------------------------
    // 表达式降级
    // ------------------------------------------------------------------

    fn lower_expr(&mut self, e: &HirExpr) -> MResult<MirOperand> {
        // 已终止块之后的代码不可达，直接跳过（也避免为死代码报不支持）。
        if self.cur.is_none() {
            return Ok(MirOperand::Const(MirConst::Unit));
        }
        let span = e.span;
        match &e.kind {
            HirExprKind::Error => Err(err("内部错误：类型检查失败的表达式进入代码生成", span)),

            HirExprKind::Lit(lit) => {
                if let Literal::Str(s) = lit {
                    // 字符串字面量在运行时分配为堆对象（GC 管理）
                    let dest = self.temp(MirTy::Str);
                    self.emit_stmt(MirStmt::Assign {
                        dest,
                        value: MirRvalue::StrLit { value: s.clone() },
                    });
                    return Ok(MirOperand::Copy(dest));
                }
                Ok(MirOperand::Const(match lit {
                    Literal::Int(v) => MirConst::Int(*v),
                    Literal::Float(v) => MirConst::Float(*v),
                    Literal::Bool(b) => MirConst::Bool(*b),
                    Literal::Char(c) => MirConst::Char(*c),
                    Literal::Str(_) => unreachable!("handled above"),
                }))
            }

            HirExprKind::Var(Resolved::Local(id)) => {
                Ok(MirOperand::Copy(self.lookup_local(*id, span)?))
            }

            HirExprKind::Var(Resolved::Global(path)) => Err(err(
                format!(
                    "代码生成暂不支持把全局符号 `{}` 当作值使用",
                    path.join("::")
                ),
                span,
            )),

            HirExprKind::Var(Resolved::External(path)) => Err(err(
                format!("代码生成暂不支持外部库符号 `{}`", path.join("::")),
                span,
            )),

            HirExprKind::Block(exprs) => {
                let mut last = MirOperand::Const(MirConst::Unit);
                for ex in exprs {
                    last = self.lower_expr(ex)?;
                }
                Ok(last)
            }

            HirExprKind::Let { bind, value, body, .. } => {
                let bty = self.bind_ty(bind.id, span)?;
                let local_ty = mir_ty(&bty, bind.span)?;
                let op = self.lower_expr(value)?;
                if local_ty == MirTy::Unit {
                    // 无值绑定（如被丢弃的语句）：只保留求值副作用。
                    return self.lower_expr(body);
                }
                let lid = self.new_local(&bind.name, local_ty);
                self.emit_stmt(MirStmt::Assign { dest: lid, value: MirRvalue::Use(op) });
                self.bind_map.insert(bind.id, lid);
                self.lower_expr(body)
            }

            HirExprKind::If { cond, then, els } => self.lower_if(e, cond, then, els.as_deref()),

            HirExprKind::Match { scrutinee, arms } => self.lower_match(e, scrutinee, arms),

            HirExprKind::Binary { op, lhs, rhs } => self.lower_binary(e, op, lhs, rhs),

            HirExprKind::Unary { op, expr: inner } => self.lower_unary(e, op, inner),

            HirExprKind::Call { callee, args } => self.lower_call(e, callee, args),

            HirExprKind::Return(value) => {
                match value {
                    Some(v) => {
                        let op = self.lower_expr(v)?;
                        self.emit_term(MirTerminator::Return(Some(op)));
                    }
                    None => self.emit_term(MirTerminator::Return(None)),
                }
                Ok(MirOperand::Const(MirConst::Unit))
            }

            HirExprKind::Break => self.emit_loop_jump(true, span),
            HirExprKind::Continue => self.emit_loop_jump(false, span),

            HirExprKind::Loop(body) => self.lower_loop(body),

            HirExprKind::Tuple(items) if items.is_empty() => Ok(MirOperand::Const(MirConst::Unit)),

            HirExprKind::Closure { .. } => Err(err("代码生成暂不支持闭包", span)),
            HirExprKind::Tuple(_) => Err(err("代码生成暂不支持元组值（Unit 除外）", span)),
            HirExprKind::Array(_) => Err(err("代码生成暂不支持数组/List", span)),
            HirExprKind::StructLit { path, .. } => Err(err(
                format!("代码生成暂不支持结构体字面量 `{}`", path.join("::")),
                span,
            )),
            HirExprKind::Field { name, .. } => Err(err(
                format!("代码生成暂不支持字段/方法访问 `.{}`", name),
                span,
            )),
            HirExprKind::Index { .. } => Err(err("代码生成暂不支持下标访问", span)),
            HirExprKind::Try(_) => Err(err("代码生成暂不支持 `?` 错误传播", span)),
            HirExprKind::Cast { .. } => Err(err("代码生成暂不支持 `as` 类型转换", span)),
            HirExprKind::Await(_) => Err(err("代码生成暂不支持 `await`", span)),
        }
    }

    fn lower_if(
        &mut self,
        e: &HirExpr,
        cond: &HirExpr,
        then: &HirExpr,
        els: Option<&HirExpr>,
    ) -> MResult<MirOperand> {
        let cv = self.lower_expr(cond)?;
        let then_bb = self.new_block();
        let else_bb = self.new_block();
        let join_bb = self.new_block();
        self.emit_term(MirTerminator::Branch {
            cond: cv,
            then_block: then_bb,
            else_block: else_bb,
        });

        let ty = self.expr_ty(e)?;
        let result = if is_unit_ty(&ty) {
            None
        } else {
            Some((self.temp(mir_ty(&ty, e.span)?), ty))
        };

        // then 分支
        self.cur = Some(then_bb);
        let tv = self.lower_expr(then)?;
        if let Some((res, _)) = &result {
            self.emit_stmt(MirStmt::Assign {
                dest: *res,
                value: MirRvalue::Use(tv),
            });
        }
        let then_falls = self.cur.is_some();
        if then_falls {
            self.emit_term(MirTerminator::Goto(join_bb));
        }

        // else 分支
        self.cur = Some(else_bb);
        if let Some(els) = els {
            let ev = self.lower_expr(els)?;
            if let Some((res, _)) = &result {
                self.emit_stmt(MirStmt::Assign {
                    dest: *res,
                    value: MirRvalue::Use(ev),
                });
            }
        }
        let else_falls = self.cur.is_some();
        if else_falls {
            self.emit_term(MirTerminator::Goto(join_bb));
        }

        if then_falls || else_falls {
            self.cur = Some(join_bb);
        } else {
            self.cur = None;
        }

        Ok(match result {
            Some((res, _)) => MirOperand::Copy(res),
            None => MirOperand::Const(MirConst::Unit),
        })
    }

    fn lower_loop(&mut self, body: &HirExpr) -> MResult<MirOperand> {
        let header = self.new_block();
        let after = self.new_block();
        if self.cur.is_some() {
            self.emit_term(MirTerminator::Goto(header));
        }
        self.cur = Some(header);
        self.loops.push(LoopCtx {
            break_block: after,
            continue_block: header,
            used_break: false,
        });
        let _ = self.lower_expr(body)?;
        let frame = self.loops.pop().expect("loop stack is pushed above");
        if self.cur.is_some() {
            self.emit_term(MirTerminator::Goto(header));
        }
        if frame.used_break {
            self.cur = Some(after);
        } else {
            self.cur = None;
        }
        Ok(MirOperand::Const(MirConst::Unit))
    }

    fn emit_loop_jump(&mut self, is_break: bool, span: Span) -> MResult<MirOperand> {
        let Some(frame) = self.loops.last_mut() else {
            return Err(err(
                if is_break { "`break` 不在循环内" } else { "`continue` 不在循环内" },
                span,
            ));
        };
        let target = if is_break {
            frame.used_break = true;
            frame.break_block
        } else {
            frame.continue_block
        };
        self.emit_term(MirTerminator::Goto(target));
        Ok(MirOperand::Const(MirConst::Unit))
    }

    fn lower_binary(
        &mut self,
        e: &HirExpr,
        op: &BinOp,
        lhs: &HirExpr,
        rhs: &HirExpr,
    ) -> MResult<MirOperand> {
        let span = e.span;
        if matches!(op, BinOp::Assign) {
            let dest = match &lhs.kind {
                HirExprKind::Var(Resolved::Local(id)) => self.lookup_local(*id, lhs.span)?,
                _ => return Err(err("赋值目标暂只支持局部变量", span)),
            };
            let rv = self.lower_expr(rhs)?;
            self.emit_stmt(MirStmt::Assign { dest, value: MirRvalue::Use(rv) });
            return Ok(MirOperand::Const(MirConst::Unit));
        }

        let l = self.lower_expr(lhs)?;

        // 短路逻辑：右侧只在需要时求值
        if matches!(op, BinOp::And | BinOp::Or) {
            let is_and = matches!(op, BinOp::And);
            let res = self.temp(MirTy::Bool);
            let rhs_bb = self.new_block();
            let short_bb = self.new_block();
            let join_bb = self.new_block();
            let (then_bb, else_bb) = if is_and { (rhs_bb, short_bb) } else { (short_bb, rhs_bb) };
            self.emit_term(MirTerminator::Branch { cond: l, then_block: then_bb, else_block: else_bb });
            self.cur = Some(short_bb);
            self.emit_stmt(MirStmt::Assign {
                dest: res,
                value: MirRvalue::Use(MirOperand::Const(MirConst::Bool(!is_and))),
            });
            self.emit_term(MirTerminator::Goto(join_bb));
            self.cur = Some(rhs_bb);
            let r = self.lower_expr(rhs)?;
            self.emit_stmt(MirStmt::Assign { dest: res, value: MirRvalue::Use(r) });
            if self.cur.is_some() {
                self.emit_term(MirTerminator::Goto(join_bb));
            }
            self.cur = Some(join_bb);
            return Ok(MirOperand::Copy(res));
        }

        let r = self.lower_expr(rhs)?;
        let operand_ty = mir_ty(&self.expr_ty(lhs)?, lhs.span)?;

        // String 运算走运行时内容操作
        if operand_ty == MirTy::Str {
            return match op {
                BinOp::Add => {
                    let res = self.temp(MirTy::Str);
                    self.emit_stmt(MirStmt::Assign {
                        dest: res,
                        value: MirRvalue::Call {
                            func: "konlina_rt_str_concat".into(),
                            args: vec![l, r],
                        },
                    });
                    Ok(MirOperand::Copy(res))
                }
                BinOp::Eq | BinOp::Ne => {
                    let eq = self.temp(MirTy::Bool);
                    self.emit_stmt(MirStmt::Assign {
                        dest: eq,
                        value: MirRvalue::Call {
                            func: "konlina_rt_str_eq".into(),
                            args: vec![l, r],
                        },
                    });
                    if matches!(op, BinOp::Ne) {
                        let ne = self.temp(MirTy::Bool);
                        self.emit_stmt(MirStmt::Assign {
                            dest: ne,
                            value: MirRvalue::Unary {
                                op: MirUnOp::Not,
                                ty: MirTy::Bool,
                                operand: MirOperand::Copy(eq),
                            },
                        });
                        Ok(MirOperand::Copy(ne))
                    } else {
                        Ok(MirOperand::Copy(eq))
                    }
                }
                _ => Err(err("String 只支持 `+` 拼接与 `==`/`!=` 比较", span)),
            };
        }

        let (mop, is_cmp) = match op {
            BinOp::Add => (MirBinOp::Add, false),
            BinOp::Sub => (MirBinOp::Sub, false),
            BinOp::Mul => (MirBinOp::Mul, false),
            BinOp::Div => (MirBinOp::Div, false),
            BinOp::Mod => (MirBinOp::Rem, false),
            BinOp::BitAnd => (MirBinOp::BitAnd, false),
            BinOp::BitOr => (MirBinOp::BitOr, false),
            BinOp::Eq => (MirBinOp::Eq, true),
            BinOp::Ne => (MirBinOp::Ne, true),
            BinOp::Lt => (MirBinOp::Lt, true),
            BinOp::Le => (MirBinOp::Le, true),
            BinOp::Gt => (MirBinOp::Gt, true),
            BinOp::Ge => (MirBinOp::Ge, true),
            BinOp::Coalesce => return Err(err("代码生成暂不支持 `??`", span)),
            BinOp::Range | BinOp::RangeInclusive => {
                return Err(err("代码生成暂不支持区间表达式", span))
            }
            BinOp::And | BinOp::Or | BinOp::Assign => unreachable!("handled above"),
        };

        let res_ty = if is_cmp { MirTy::Bool } else { operand_ty };
        let res = self.temp(res_ty);
        self.emit_stmt(MirStmt::Assign {
            dest: res,
            value: MirRvalue::Binary { op: mop, ty: operand_ty, lhs: l, rhs: r },
        });
        Ok(MirOperand::Copy(res))
    }

    fn lower_unary(&mut self, e: &HirExpr, op: &UnOp, inner: &HirExpr) -> MResult<MirOperand> {
        let span = e.span;
        match op {
            UnOp::Neg | UnOp::Not => {
                let v = self.lower_expr(inner)?;
                let operand_ty = mir_ty(&self.expr_ty(inner)?, inner.span)?;
                let mop = if matches!(op, UnOp::Neg) { MirUnOp::Neg } else { MirUnOp::Not };
                let res = self.temp(operand_ty);
                self.emit_stmt(MirStmt::Assign {
                    dest: res,
                    value: MirRvalue::Unary { op: mop, ty: operand_ty, operand: v },
                });
                Ok(MirOperand::Copy(res))
            }
            UnOp::Ref => Err(err("代码生成暂不支持借用 `&`", span)),
            UnOp::Deref => Err(err("代码生成暂不支持解引用 `*`", span)),
            UnOp::Try => Err(err("代码生成暂不支持 `?` 错误传播", span)),
        }
    }

    fn lower_call(
        &mut self,
        e: &HirExpr,
        callee: &HirExpr,
        args: &[HirExpr],
    ) -> MResult<MirOperand> {
        let span = e.span;
        let path = match &callee.kind {
            HirExprKind::Var(Resolved::Global(path)) => path.clone(),
            HirExprKind::Var(Resolved::External(path)) => {
                return Err(err(
                    format!("代码生成暂不支持外部库函数 `{}`", path.join("::")),
                    span,
                ))
            }
            _ => return Err(err("代码生成暂只支持直接函数调用", span)),
        };
        let name = path.join("::");

        if path.len() == 1 && name == "print" {
            if args.len() != 1 {
                return Err(err("`print` 期待 1 个参数", span));
            }
            return self.lower_print(&args[0]);
        }
        if path.len() == 1 && name == "sqrt" {
            if args.len() != 1 {
                return Err(err("`sqrt` 期待 1 个参数", span));
            }
            let v = self.lower_expr(&args[0])?;
            let res = self.temp(MirTy::F64);
            self.emit_stmt(MirStmt::Assign {
                dest: res,
                value: MirRvalue::Call { func: "konlina_rt_sqrt".into(), args: vec![v] },
            });
            return Ok(MirOperand::Copy(res));
        }
        if path.len() == 1 && name == "gc_collect" {
            self.emit_stmt(MirStmt::Call { func: "konlina_rt_gc_collect".into(), args: vec![] });
            return Ok(MirOperand::Const(MirConst::Unit));
        }
        if path.len() == 1 && name == "gc_live" {
            let res = self.temp(MirTy::I32);
            self.emit_stmt(MirStmt::Assign {
                dest: res,
                value: MirRvalue::Call { func: "konlina_rt_gc_live".into(), args: vec![] },
            });
            return Ok(MirOperand::Copy(res));
        }
        if self.ctx.generic_fns.contains(&name) {
            return Err(err(
                format!("代码生成暂不支持泛型函数 `{}`（单态化尚未实现）", name),
                span,
            ));
        }
        let Some(sig) = self.ctx.sigs.get(&name).cloned() else {
            return Err(err(format!("未定义的函数 `{}`", name), span));
        };
        if args.len() != sig.params.len() {
            return Err(err(
                format!(
                    "调用 `{}` 参数个数不匹配：期待 {}，实际 {}",
                    name,
                    sig.params.len(),
                    args.len()
                ),
                span,
            ));
        }

        // 按签名求值实参；Unit 形参不进入机器调用。
        let mut arg_ops = Vec::new();
        for (i, a) in args.iter().enumerate() {
            let op = self.lower_expr(a)?;
            if sig.params[i] != MirTy::Unit {
                arg_ops.push(op);
            }
        }

        if sig.ret == MirTy::Unit {
            self.emit_stmt(MirStmt::Call { func: name, args: arg_ops });
            Ok(MirOperand::Const(MirConst::Unit))
        } else {
            let res = self.temp(sig.ret);
            self.emit_stmt(MirStmt::Assign {
                dest: res,
                value: MirRvalue::Call { func: name, args: arg_ops },
            });
            Ok(MirOperand::Copy(res))
        }
    }

    fn lower_print(&mut self, arg: &HirExpr) -> MResult<MirOperand> {
        let span = arg.span;
        let aty = self.expr_ty(arg)?;
        let op = self.lower_expr(arg)?;
        let mty = mir_ty(&aty, span)?;
        let func = match mty {
            MirTy::I32 => "konlina_rt_print_i32",
            MirTy::I64 => "konlina_rt_print_i64",
            MirTy::F64 => "konlina_rt_print_f64",
            MirTy::Bool => "konlina_rt_print_bool",
            MirTy::Char => "konlina_rt_print_char",
            MirTy::Unit => "konlina_rt_print_unit",
            MirTy::Str => "konlina_rt_str_print",
            _ => return Err(err("代码生成暂不支持打印该复合类型", span)),
        };
        let args = if mty == MirTy::Unit { Vec::new() } else { vec![op] };
        self.emit_stmt(MirStmt::Call { func: func.into(), args });
        Ok(MirOperand::Const(MirConst::Unit))
    }

    // ------------------------------------------------------------------
    // 模式匹配
    // ------------------------------------------------------------------

    /// 分类模式：是否不可反驳、可选的顶层绑定、以及需要测试的字面量集合。
    fn classify_pattern(&self, pat: &HirPat) -> MResult<(bool, Option<Bind>, Vec<MirConst>)> {
        match &pat.kind {
            HirPatKind::Wildcard => Ok((true, None, Vec::new())),
            HirPatKind::Bind(b) => Ok((true, Some(b.clone()), Vec::new())),
            HirPatKind::Lit(lit) => Ok((false, None, vec![lit_to_const(lit)])),
            HirPatKind::Or(ps) => {
                let mut lits = Vec::new();
                for p in ps {
                    match &p.kind {
                        HirPatKind::Lit(l) => lits.push(lit_to_const(l)),
                        HirPatKind::Wildcard => return Ok((true, None, Vec::new())),
                        _ => return Err(self.unsupported_pattern(p)),
                    }
                }
                Ok((false, None, lits))
            }
            _ => Err(self.unsupported_pattern(pat)),
        }
    }

    fn unsupported_pattern(&self, pat: &HirPat) -> MirError {
        let what = match &pat.kind {
            HirPatKind::Tuple(_) => "元组模式",
            HirPatKind::Variant { .. } => "枚举变体模式",
            HirPatKind::Struct { .. } => "结构体模式",
            HirPatKind::Ref(_) => "引用模式",
            HirPatKind::Or(_) => "含绑定的 or 模式",
            _ => "该模式",
        };
        err(format!("代码生成暂不支持{}", what), pat.span)
    }

    fn lower_match(
        &mut self,
        e: &HirExpr,
        scrutinee: &HirExpr,
        arms: &[konlina_typeck::HirArm],
    ) -> MResult<MirOperand> {
        let scrut = self.lower_expr(scrutinee)?;
        let sty = mir_ty(&self.expr_ty(scrutinee)?, scrutinee.span)?;
        let ty = self.expr_ty(e)?;
        let result = if is_unit_ty(&ty) {
            None
        } else {
            Some((self.temp(mir_ty(&ty, e.span)?), ty))
        };

        let end_bb = self.new_block();
        let mut end_reached = false;
        let mut still_searching = true;

        for arm in arms {
            if !still_searching || self.cur.is_none() {
                break;
            }
            let body_bb = self.new_block();
            let next_bb = self.new_block();
            let (irrefutable, bind, lits) = self.classify_pattern(&arm.pat)?;

            if irrefutable {
                self.emit_term(MirTerminator::Goto(body_bb));
            } else {
                for (i, lit) in lits.iter().enumerate() {
                    let cmp = self.temp(MirTy::Bool);
                    self.emit_stmt(MirStmt::Assign {
                        dest: cmp,
                        value: MirRvalue::Binary {
                            op: MirBinOp::Eq,
                            ty: sty,
                            lhs: scrut.clone(),
                            rhs: MirOperand::Const(lit.clone()),
                        },
                    });
                    let is_last = i + 1 == lits.len();
                    let else_target = if is_last { next_bb } else { self.new_block() };
                    self.emit_term(MirTerminator::Branch {
                        cond: MirOperand::Copy(cmp),
                        then_block: body_bb,
                        else_block: else_target,
                    });
                    if !is_last {
                        self.cur = Some(else_target);
                    }
                }
            }

            // 命中分支
            self.cur = Some(body_bb);
            if let Some(b) = bind {
                let bty = self.bind_ty(b.id, b.span)?;
                let local_ty = mir_ty(&bty, b.span)?;
                let lid = self.new_local(&b.name, local_ty);
                self.emit_stmt(MirStmt::Assign {
                    dest: lid,
                    value: MirRvalue::Use(scrut.clone()),
                });
                self.bind_map.insert(b.id, lid);
            }
            if let Some(g) = &arm.guard {
                let gv = self.lower_expr(g)?;
                let pass_bb = self.new_block();
                self.emit_term(MirTerminator::Branch {
                    cond: gv,
                    then_block: pass_bb,
                    else_block: next_bb,
                });
                self.cur = Some(pass_bb);
            }

            let body_val = self.lower_expr(&arm.body)?;
            if let Some((res, _)) = &result {
                self.emit_stmt(MirStmt::Assign {
                    dest: *res,
                    value: MirRvalue::Use(body_val),
                });
            }
            if self.cur.is_some() {
                self.emit_term(MirTerminator::Goto(end_bb));
                end_reached = true;
            }

            if irrefutable && arm.guard.is_none() {
                // 后续分支不可达
                still_searching = false;
                self.cur = None;
            } else {
                self.cur = Some(next_bb);
            }
        }

        if still_searching {
            if let Some(b) = self.cur {
                // 所有分支都未命中：明确写不可达终止符
                self.blocks[b as usize].term = MirTerminator::Unreachable;
                self.cur = None;
            }
        }

        if end_reached {
            self.cur = Some(end_bb);
        } else {
            self.cur = None;
        }

        Ok(match result {
            Some((res, _)) => MirOperand::Copy(res),
            None => MirOperand::Const(MirConst::Unit),
        })
    }
}

fn is_unit_ty(ty: &Ty) -> bool {
    match ty {
        Ty::Never => true,
        Ty::Con(n) => n == "Unit" || n == "Never",
        Ty::Tuple(v) => v.is_empty(),
        Ty::Constrained(inner, _) => is_unit_ty(inner),
        _ => false,
    }
}

fn lit_to_const(lit: &Literal) -> MirConst {
    match lit {
        Literal::Int(v) => MirConst::Int(*v),
        Literal::Float(v) => MirConst::Float(*v),
        Literal::Bool(b) => MirConst::Bool(*b),
        Literal::Char(c) => MirConst::Char(*c),
        Literal::Str(s) => MirConst::Str(s.clone()),
    }
}

fn lower_function(f: &HirFunction, cf: &CheckedFunction, ctx: &ModuleCtx) -> MResult<MirFunction> {
    let mut lw = FnLower {
        ctx,
        locals: Vec::new(),
        blocks: Vec::new(),
        cur: None,
        bind_map: HashMap::new(),
        loops: Vec::new(),
    };

    let mut params = Vec::new();
    for (i, bind) in f.params.iter().enumerate() {
        let ty = cf.params.get(i).cloned().unwrap_or_else(Ty::unit);
        let mt = mir_ty(&ty, bind.span)?;
        let lid = lw.new_local(&bind.name, mt);
        lw.bind_map.insert(bind.id, lid);
        params.push(lid);
    }
    let ret = mir_ty(&cf.ret, f.span)?;

    let entry = lw.new_block();
    lw.cur = Some(entry);
    let body = lw.lower_expr(&f.body)?;
    if lw.cur.is_some() {
        if ret == MirTy::Unit {
            lw.emit_term(MirTerminator::Return(None));
        } else {
            lw.emit_term(MirTerminator::Return(Some(body)));
        }
    }

    Ok(MirFunction {
        name: f.name.clone(),
        params,
        locals: lw.locals,
        ret,
        blocks: lw.blocks,
        entry,
    })
}
