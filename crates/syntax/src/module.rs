//! 模块系统：外部模块文件定位与加载、模块表、可见性与 `use` 解析。
//!
//! 两件事：
//! 1. [`load_program`]：从入口文件加载源码，沿 `mod foo;` 定位 `foo.kon` / `foo/mod.kon`
//!    并递归展开为带 `Item::Mod` 的语法树；
//! 2. [`ModuleTable`]：为模块树建立规范路径、可见性（`pub`）、`use` 别名/分组/通配/重导出
//!    解析与查询接口。[`ModuleTable::resolve_path`] 区分「程序内已解析项」「类型/枚举前缀的
//!    成员路径」「外部库路径」与「私有/找不到」。

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

use crate::ast::*;
use crate::token::Span;
use crate::{Lexer, Parser};

#[derive(Debug, Clone, PartialEq)]
pub struct ModuleError {
    pub message: String,
    pub span: Span,
}

impl ModuleError {
    pub fn new(message: impl Into<String>, span: Span) -> Self {
        Self { message: message.into(), span }
    }
}

impl fmt::Display for ModuleError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} (at {})", self.message, self.span)
    }
}

impl std::error::Error for ModuleError {}

pub type ModResult<T> = Result<T, ModuleError>;

// ======================================================================
// 一、文件加载
// ======================================================================

/// 从入口文件加载程序：解析源码，并把所有 `mod name;` 展开为内联 `Item::Mod`。
///
/// 查找顺序：与当前文件同目录的 `name.kon`，其次 `name/mod.kon`。
pub fn load_program(path: &Path) -> ModResult<Program> {
    let mut visiting: HashSet<PathBuf> = HashSet::new();
    load_file(path, &mut visiting)
}

fn load_file(path: &Path, visiting: &mut HashSet<PathBuf>) -> ModResult<Program> {
    let canon = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    if !visiting.insert(canon.clone()) {
        return Err(ModuleError::new(
            format!("模块循环引用：{}", path.display()),
            Span::dummy(),
        ));
    }
    let src = fs::read_to_string(path).map_err(|e| {
        ModuleError::new(format!("无法读取模块文件 {}：{}", path.display(), e), Span::dummy())
    })?;
    let tokens = Lexer::new(&src).tokenize().map_err(|e| {
        ModuleError::new(format!("词法错误（{}）：{}", path.display(), e.message), e.span)
    })?;
    let mut program = Parser::new(tokens).parse_program().map_err(|e| {
        ModuleError::new(format!("语法错误（{}）：{}", path.display(), e.message), e.span)
    })?;
    let base_dir = path.parent().map(|p| p.to_path_buf()).unwrap_or_else(|| PathBuf::from("."));
    expand_modules(&mut program.items, &base_dir, visiting)?;
    visiting.remove(&canon);
    Ok(program)
}

fn expand_modules(items: &mut [Item], base_dir: &Path, visiting: &mut HashSet<PathBuf>) -> ModResult<()> {
    for item in items.iter_mut() {
        if let Item::Mod(m) = item {
            if m.external {
                let file = resolve_mod_file(base_dir, &m.name);
                let Some(file) = file else {
                    return Err(ModuleError::new(
                        format!(
                            "找不到模块 `{}`：已查找 {}/{}.kon 与 {}/{}/mod.kon",
                            m.name,
                            base_dir.display(),
                            m.name,
                            base_dir.display(),
                            m.name
                        ),
                        m.span,
                    ));
                };
                let sub = load_file(&file, visiting)?;
                m.items = sub.items;
                m.external = false;
            } else if !m.items.is_empty() {
                expand_modules(&mut m.items, base_dir, visiting)?;
            }
        }
    }
    Ok(())
}

fn resolve_mod_file(base_dir: &Path, name: &str) -> Option<PathBuf> {
    let direct = base_dir.join(format!("{}.kon", name));
    if direct.is_file() {
        return Some(direct);
    }
    let nested = base_dir.join(name).join("mod.kon");
    if nested.is_file() {
        return Some(nested);
    }
    None
}

// ======================================================================
// 二、模块表
// ======================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ItemKind {
    Function,
    Struct,
    Enum,
    Const,
    TypeAlias,
    Trait,
    Module,
}

/// 模块中对外可见（在可见性规则内）的项描述。
#[derive(Debug, Clone, PartialEq)]
pub struct Export {
    /// 规范路径（项名在末尾；模块则为模块路径本身）。
    pub canonical: Vec<String>,
    pub kind: ItemKind,
    pub is_pub: bool,
    /// 声明所在模块路径（可见性判定：`pub` 或调用方位于声明模块子树内）。
    pub declared_in: Vec<String>,
}

/// 导入项（`use` 产生）。外部导入 `external = true`，`canonical` 为外部路径。
#[derive(Debug, Clone, PartialEq)]
pub struct ImportEntry {
    pub canonical: Vec<String>,
    pub kind: Option<ItemKind>,
    pub external: bool,
    pub is_pub: bool,
    pub declared_in: Vec<String>,
}

#[derive(Debug, Clone, Default)]
pub struct ModuleScope {
    pub items: HashMap<String, Export>,
    pub imports: HashMap<String, ImportEntry>,
}

/// 路径解析结果。
#[derive(Debug, Clone, PartialEq)]
pub enum ResolveOutcome {
    /// 完整解析到某个项（已检查可见性）。
    Found(Export),
    /// 解析到类型/枚举/特质等前缀项，后面还有成员段（枚举变体、关联方法等）。
    Middle(Export, Vec<String>),
    /// 不是当前程序声明的前缀：视为外部库路径。
    External(Vec<String>),
    /// 找到了但当前模块无权访问。
    Private(Export),
    /// 找不到；`prefix_resolved` 为真表示前缀已在程序内解析但成员缺失。
    NotFound { prefix_resolved: bool },
}

impl ResolveOutcome {
    pub fn found(self) -> Option<Export> {
        match self {
            ResolveOutcome::Found(e) => Some(e),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct ModuleTable {
    scopes: HashMap<Vec<String>, ModuleScope>,
    use_decls: HashMap<Vec<String>, Vec<UseDecl>>,
}

impl ModuleTable {
    /// 从程序语法树构建模块表：收集项、注册模块、解析全部 `use`。
    pub fn build(program: &Program) -> ModResult<Self> {
        let mut t = ModuleTable::default();
        t.collect_items(&program.items, &[])?;
        t.resolve_imports()?;
        Ok(t)
    }

    fn collect_items(&mut self, items: &[Item], path: &[String]) -> ModResult<()> {
        self.scopes.entry(path.to_vec()).or_default();
        let mut children: Vec<(Vec<String>, Vec<Item>)> = Vec::new();
        for item in items {
            match item {
                Item::Function(f) => {
                    self.add_item(path, &f.name, ItemKind::Function, f.is_pub, f.span)?
                }
                Item::Struct(s) => {
                    self.add_item(path, &s.name, ItemKind::Struct, s.is_pub, s.span)?
                }
                Item::Enum(e) => self.add_item(path, &e.name, ItemKind::Enum, e.is_pub, e.span)?,
                Item::Const(c) => self.add_item(path, &c.name, ItemKind::Const, c.is_pub, c.span)?,
                Item::TypeAlias(a) => {
                    self.add_item(path, &a.name, ItemKind::TypeAlias, a.is_pub, a.span)?
                }
                Item::Trait(t) => self.add_item(path, &t.name, ItemKind::Trait, t.is_pub, t.span)?,
                Item::Extern(block) => {
                    for ef in &block.functions {
                        self.add_item(path, &ef.name, ItemKind::Function, block.is_pub, ef.span)?;
                    }
                }
                Item::Mod(m) => {
                    let mut child = path.to_vec();
                    child.push(m.name.clone());
                    self.add_item(path, &m.name, ItemKind::Module, m.is_pub, m.span)?;
                    children.push((child, m.items.clone()));
                }
                Item::Use(u) => {
                    self.use_decls.entry(path.to_vec()).or_default().push(u.clone());
                }
                Item::Impl(_) => {}
            }
        }
        for (child, items) in children {
            self.collect_items(&items, &child)?;
        }
        Ok(())
    }

    fn add_item(
        &mut self,
        path: &[String],
        name: &str,
        kind: ItemKind,
        is_pub: bool,
        span: Span,
    ) -> ModResult<()> {
        let scope = self.scopes.entry(path.to_vec()).or_default();
        if scope.items.contains_key(name) || scope.imports.contains_key(name) {
            return Err(ModuleError::new(
                format!("模块 `{}` 中重复定义 `{}`", display_path(path), name),
                span,
            ));
        }
        let mut canonical = path.to_vec();
        canonical.push(name.to_string());
        scope.items.insert(
            name.to_string(),
            Export { canonical, kind, is_pub, declared_in: path.to_vec() },
        );
        Ok(())
    }

    /// 解析 `use`；按模块路径深度优先、同模块按声明顺序处理（先前别名对后续可用）。
    fn resolve_imports(&mut self) -> ModResult<()> {
        let mut modules: Vec<Vec<String>> = self.use_decls.keys().cloned().collect();
        modules.sort_by(|a, b| a.len().cmp(&b.len()).then_with(|| a.cmp(b)));
        for module in modules {
            let decls = self.use_decls.get(&module).cloned().unwrap_or_default();
            for decl in decls {
                for item in &decl.items {
                    self.apply_import(&module, &decl, item)?;
                }
            }
        }
        Ok(())
    }

    fn apply_import(&mut self, module: &[String], decl: &UseDecl, item: &UseItem) -> ModResult<()> {
        if item.name == "*" {
            return self.apply_glob_import(module, decl, item);
        }
        let mut full = decl.path.clone();
        full.push(item.name.clone());
        let alias = item.alias.clone().unwrap_or_else(|| item.name.clone());
        match self.resolve_path(module, &full) {
            ResolveOutcome::Found(e) => {
                let entry = ImportEntry {
                    canonical: e.canonical,
                    kind: Some(e.kind),
                    external: false,
                    is_pub: decl.is_pub,
                    declared_in: module.to_vec(),
                };
                self.insert_import(module, &alias, entry, item.span, false)
            }
            ResolveOutcome::Middle(e, rest) => {
                let kind = Some(e.kind);
                let mut canonical = e.canonical;
                canonical.extend(rest);
                let entry = ImportEntry {
                    canonical,
                    kind,
                    external: false,
                    is_pub: decl.is_pub,
                    declared_in: module.to_vec(),
                };
                self.insert_import(module, &alias, entry, item.span, false)
            }
            ResolveOutcome::External(path) => {
                let entry = ImportEntry {
                    canonical: path,
                    kind: None,
                    external: true,
                    is_pub: decl.is_pub,
                    declared_in: module.to_vec(),
                };
                self.insert_import(module, &alias, entry, item.span, false)
            }
            ResolveOutcome::Private(e) => Err(ModuleError::new(
                format!("无法导入私有项 `{}`", e.canonical.join("::")),
                item.span,
            )),
            ResolveOutcome::NotFound { prefix_resolved: true } => Err(ModuleError::new(
                format!("无法解析 `use {}`：成员不存在", full.join("::")),
                item.span,
            )),
            ResolveOutcome::NotFound { prefix_resolved: false } => {
                // 根段未知（如 `use serde;`）：按外部库导入处理
                let entry = ImportEntry {
                    canonical: full,
                    kind: None,
                    external: true,
                    is_pub: decl.is_pub,
                    declared_in: module.to_vec(),
                };
                self.insert_import(module, &alias, entry, item.span, false)
            }
        }
    }

    fn apply_glob_import(&mut self, module: &[String], decl: &UseDecl, item: &UseItem) -> ModResult<()> {
        let target = match self.resolve_path(module, &decl.path) {
            ResolveOutcome::Found(e) if e.kind == ItemKind::Module => e,
            ResolveOutcome::External(_) => return Ok(()),
            ResolveOutcome::Found(e) => {
                return Err(ModuleError::new(
                    format!(
                        "`use {}::*` 只能作用于模块，而 `{}` 不是模块",
                        decl.path.join("::"),
                        e.canonical.join("::")
                    ),
                    item.span,
                ))
            }
            ResolveOutcome::Private(_) => {
                return Err(ModuleError::new(
                    format!("`use {}::*` 访问了私有模块", decl.path.join("::")),
                    item.span,
                ))
            }
            _ => {
                return Err(ModuleError::new(
                    format!("无法解析 `use {}::*`", decl.path.join("::")),
                    item.span,
                ))
            }
        };
        let scope = self.scopes.get(&target.canonical).cloned().unwrap_or_default();
        let mut entries: Vec<(String, ImportEntry)> = Vec::new();
        for (name, exp) in &scope.items {
            if visible(&exp.declared_in, exp.is_pub, module) {
                entries.push((
                    name.clone(),
                    ImportEntry {
                        canonical: exp.canonical.clone(),
                        kind: Some(exp.kind),
                        external: false,
                        is_pub: decl.is_pub,
                        declared_in: module.to_vec(),
                    },
                ));
            }
        }
        for (name, imp) in &scope.imports {
            if visible(&imp.declared_in, imp.is_pub, module) {
                entries.push((
                    name.clone(),
                    ImportEntry {
                        canonical: imp.canonical.clone(),
                        kind: imp.kind,
                        external: imp.external,
                        is_pub: decl.is_pub,
                        declared_in: module.to_vec(),
                    },
                ));
            }
        }
        for (name, entry) in entries {
            self.insert_import(module, &name, entry, item.span, true)?;
        }
        Ok(())
    }

    fn insert_import(
        &mut self,
        module: &[String],
        name: &str,
        entry: ImportEntry,
        span: Span,
        glob: bool,
    ) -> ModResult<()> {
        let scope = self.scopes.entry(module.to_vec()).or_default();
        if scope.items.contains_key(name) {
            if glob {
                return Ok(());
            }
            return Err(ModuleError::new(
                format!("导入名 `{}` 与模块 `{}` 中已有项冲突", name, display_path(module)),
                span,
            ));
        }
        if let Some(existing) = scope.imports.get(name) {
            if existing.canonical == entry.canonical || glob {
                return Ok(());
            }
            return Err(ModuleError::new(
                format!(
                    "导入名 `{}` 冲突：已导入 `{}`，又导入 `{}`",
                    name,
                    existing.canonical.join("::"),
                    entry.canonical.join("::")
                ),
                span,
            ));
        }
        scope.imports.insert(name.to_string(), entry);
        Ok(())
    }

    // ------------------------------------------------------------------
    // 查询
    // ------------------------------------------------------------------

    /// 查询模块中指定名字（本地项或导入）。
    pub fn resolve_in(&self, from: &[String], name: &str) -> ResolveOutcome {
        self.resolve_path(from, &[name.to_string()])
    }

    /// 从 `from` 模块解析路径。
    pub fn resolve_path(&self, from: &[String], segs: &[String]) -> ResolveOutcome {
        if segs.is_empty() {
            return ResolveOutcome::NotFound { prefix_resolved: false };
        }
        match segs[0].as_str() {
            "crate" => self.walk_from_module(&[], &segs[1..], from),
            "self" => self.walk_from_module(from, &segs[1..], from),
            "super" => {
                let parent = if from.is_empty() { Vec::new() } else { from[..from.len() - 1].to_vec() };
                self.walk_from_module(&parent, &segs[1..], from)
            }
            _ => match self.walk_from_module(from, segs, from) {
                ResolveOutcome::NotFound { prefix_resolved: false } => {
                    if from.is_empty() {
                        self.maybe_external(segs)
                    } else {
                        match self.walk_from_module(&[], segs, from) {
                            ResolveOutcome::NotFound { prefix_resolved: false } => self.maybe_external(segs),
                            other => other,
                        }
                    }
                }
                other => other,
            },
        }
    }

    fn maybe_external(&self, segs: &[String]) -> ResolveOutcome {
        if segs.len() > 1 {
            ResolveOutcome::External(segs.to_vec())
        } else {
            ResolveOutcome::NotFound { prefix_resolved: false }
        }
    }

    fn walk_from_module(&self, start: &[String], segs: &[String], from: &[String]) -> ResolveOutcome {
        if segs.is_empty() {
            return ResolveOutcome::NotFound { prefix_resolved: true };
        }
        let mut cur_mod = start.to_vec();
        let mut i = 0usize;
        loop {
            let seg = &segs[i];
            let Some(lookup) = self.lookup_in_scope(&cur_mod, seg) else {
                return ResolveOutcome::NotFound { prefix_resolved: i > 0 };
            };
            let exp = match lookup {
                Lookup::Import(imp) => {
                    if imp.external {
                        let mut path = imp.canonical;
                        path.extend_from_slice(&segs[i + 1..]);
                        return ResolveOutcome::External(path);
                    }
                    Export {
                        canonical: imp.canonical,
                        kind: imp.kind.unwrap_or(ItemKind::Function),
                        is_pub: imp.is_pub,
                        declared_in: imp.declared_in,
                    }
                }
                Lookup::Item(exp) => exp,
            };
            let is_last = i + 1 == segs.len();
            if is_last {
                if !visible(&exp.declared_in, exp.is_pub, from) {
                    return ResolveOutcome::Private(exp);
                }
                return ResolveOutcome::Found(exp);
            }
            if exp.kind == ItemKind::Module {
                if !visible(&exp.declared_in, exp.is_pub, from) {
                    return ResolveOutcome::Private(exp);
                }
                cur_mod = exp.canonical;
                i += 1;
                continue;
            }
            if matches!(
                exp.kind,
                ItemKind::Enum | ItemKind::Struct | ItemKind::Trait | ItemKind::TypeAlias
            ) {
                if !visible(&exp.declared_in, exp.is_pub, from) {
                    return ResolveOutcome::Private(exp);
                }
                return ResolveOutcome::Middle(exp, segs[i + 1..].to_vec());
            }
            return ResolveOutcome::NotFound { prefix_resolved: true };
        }
    }

    fn lookup_in_scope(&self, module: &[String], name: &str) -> Option<Lookup> {
        let scope = self.scopes.get(module)?;
        if let Some(e) = scope.items.get(name) {
            return Some(Lookup::Item(e.clone()));
        }
        if let Some(i) = scope.imports.get(name) {
            return Some(Lookup::Import(i.clone()));
        }
        None
    }

    /// 调试/工具：列出某模块的本地项与导入名。
    pub fn names_in(&self, module: &[String]) -> Vec<String> {
        let mut names: Vec<String> = self
            .scopes
            .get(module)
            .map(|s| s.items.keys().chain(s.imports.keys()).cloned().collect())
            .unwrap_or_default();
        names.sort();
        names
    }
}

#[derive(Debug, Clone)]
enum Lookup {
    Item(Export),
    Import(ImportEntry),
}

/// 可见性规则：`pub` 项全局可见；私有项仅在声明模块及其后代模块内可见。
pub fn visible(declared_in: &[String], is_pub: bool, from: &[String]) -> bool {
    is_pub || from.starts_with(declared_in)
}

fn display_path(path: &[String]) -> String {
    if path.is_empty() {
        "<crate>".to_string()
    } else {
        path.join("::")
    }
}
