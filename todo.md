# Konlina 开发路线图

> 语言：Konlina（`.kon`）　编译器：konlinac　包管理：kongo  
> 目标：语法现代（Rust 系）、轻 GC（Go 风格）、工具链精简、单文件自包含 exe（≤5MB）  
> 更新：2026-12-20

## 当前状态

Workspace 已拆分为 6 个 crate，闭环到「`.kon` → 原生可执行文件」：

| crate             | 包                 | 职责                                                          |
| ----------------- | ----------------- | ----------------------------------------------------------- |
| `crates/syntax`   | `konlina-syntax`  | token / lexer / ast / parser（多错误恢复） / 模块系统（文件加载、标准库搜索路径、可见性、use 解析） |
| `crates/typeck`   | `konlina-typeck`  | HIR / 严格名字解析 / HM 推导（刚性泛型）/ trait/impl / 穷尽性 / 类型回填         |
| `crates/mir`      | `konlina-mir`     | 显式控制流 MIR（基本块 + 局部变量 + 标量类型）与 HIR 降级                        |
| `crates/codegen`  | `konlina-codegen` | Cranelift 0.110 后端：MIR → 目标文件（COFF/ELF）                     |
| `crates/runtime`  | `konlina-runtime` | 静态内嵌运行时（首版：标量打印、sqrt）                                       |
| `crates/konlinac` | `konlinac`        | 编译器驱动 + 流水线库：默认编译链接为 exe                                    |

当前可编译的语言子集：`i32/i64/f64/bool/char/Unit`、String、struct、enum（含 Option/Result）、List、元组、`&T`（堆对象引用；标量 `&T` 装箱成 GC cell）；函数/方法（含递归、泛型函数按调用点单态化）、`let`/赋值、算术/比较/逻辑（含短路）、`if/else`、`while`/`loop`/`break`/`continue`、结构体/枚举/元组/List/字符串字面量模式 `match`（含嵌套模式、守卫、or-pattern）、`print(...)`（标量与 String）、`sqrt`、`len(List/String)`、`gc_collect`/`gc_live`、`extern "C"` 外部函数声明与调用、`return`。  
`konlinac examples/demo.kon -o demo.exe` 产出可运行原生 exe（约 170KB，链接 Rust 运行时后单文件）。

测试基线：`cargo test --workspace` 129 项全过（9 lexer + 16 parser + 8 module + 20 infer + 20 semantic + 16 mir + 31 e2e + 8 runtime + 1 doc），`cargo check --workspace --all-targets` 无警告。

标准库目录 `std/` 已建立骨架（`std/mod.kon` + math/string/fs/json/config），通过 `use std::...` 自动加载；`--std <dir>` 或 `KONLINA_STD` 可显式指定标准库根。

---

## 一、语法前端（konlina-syntax）

- [x] 扁平 `TokenKind` + `Token.lexeme`，span 定位（字符偏移 + 行列）
- [x] 词法：关键字、多进制数字、字符串/字符转义、可嵌套块注释、最长匹配运算符
- [x] 递归下降 + Pratt 表达式；HashMap 分派表、独立小解析函数；优先级表独立成 `precedence.rs`
- [x] 类型语法：`&T`、`T?`、`Result<T,E>`、`[T;N]`、函数类型、泛型约束
- [x] 表达式：`match` + 守卫 + or-pattern、`if let`/`while let`、`?`/`??`/`?.`、闭包、结构体字面量  
  |  |  |  
  | --- | --- |
- [x] 砍掉 `|>`（已定案，不再加回）
- [x] `mod` 从占位升级为真正的模块解析（文件定位 `name.kon`/`name/mod.kon`、`pub` 可见性、`use` 别名/分组/通配/`pub use` 重导出）
- [x] 错误恢复：顶层项 / 语句块 / 内联模块内同步恢复，单文件收集多个语法错误；驱动一次性输出全部错误
- [ ] `async`/`await`、`background`、`Thread` 等并发语法（后续版本，先留设计）

## 二、语义层（konlina-typeck）

- [x] AST → HIR：唯一 BindId/ExprId、名字解析、let 折叠、if-let/while-let 降级；`for` 降级为基于 `ToIter::to_iter` + `Iterator::next` 的 `let __iter_n_it` 折叠绑定 + `loop { match ... }`；`a..b`/`a..=b` 降级为 `std::iter::range`/`range_inclusive`
- [x] 算法 W：字面量、变量实例化、let 泛化、闭包、调用、if/match、二元/一元、字段/方法链
- [x] `Never` 底部类型；return/break/continue 建模；分支 join
- [x] 模式类型检查：按 scrutinee 校验变体/字段/元数，绑定赋真实类型
- [x] struct 字面量与 const 校验
- [x] 泛型 trait 约束求解（内建类型表 + 容器传递 + 用户 impl）
- [x] 诊断 Display（含 Span）
- [x] 未绑定全局符号由宽容改严格：降级期用 `ModuleTable` 解析；单段未绑定报错、已知模块成员缺失报错、未知根多段路径归为 `Resolved::External`
- [x] 模式穷尽性检查（exhaustiveness）与不可达臂警告（Maranget 矩阵算法；缺失模式见证、守卫不覆盖、警告随 `CheckedProgram.warnings` 输出）
- [x] trait 进阶：supertrait 校验与边界蕴含、关联类型声明/绑定/投影、where 子句、方法签名一致性、默认方法、impl/默认方法派发（含泛型边界方法）
- [x] trait 一致性补齐（P2）：
  - [x] overlap 规则：泛型 impl 重叠检测（目标类型实参模式可合一即报「泛型 impl 重叠」；同目标多个 impl 暂不支持特化，报「重复实现 trait」；blanket impl `impl<T> Trait for T` 明确拒绝；关联类型绑定重复报错）
  - [x] orphan 规则：禁止用户代码为外部类型（内建/std）实现外部 trait（std/内建 trait），std 自身 impl 放行
  - [x] 关联类型默认值：trait 侧 `type Item = ...;` 默认绑定（可引用 `Self`），impl 可省略 `type Item`；typeck 归一与 MIR 投影归约均回退默认值
  - [x] 标量类型的 `&Self` 接收者：标量取引用装箱成 GC cell，`&i32` 参数与 `impl Show for i32 { fn show(self: &Self) }` 可编译运行
  - [x] trait object：`dyn Trait` P0（`&dyn Trait` 单 trait / 无关联类型 / 无泛型方法 / `self: &Self`；`&Concrete → &dyn Trait` 隐式强制与 `as`；16 字节 GC cell `(data, vtable)`；静态只读 vtable + `CallIndirect`；对象安全校验）
  - [x] `dyn Trait` P1 部分：关联类型绑定（`dyn Iterator<Item = i32>`，含超 trait 关联类型、trait 默认绑定与一致性校验）、`where Self: Sized` 方法排除出 vtable（与 Rust 一致）
- [x] 数值运算约束：算术要求 `Num`、排序比较要求可比较（数值/char 或 `Ord/Num` 边界）、相等要求 `Eq`；未约束泛型运算报错
- [x] 类型注解回填到 HIR/ExprId：`check_annotated` 写入 `HirExpr.ty` / `Bind.ty`；`CheckedProgram` 保留 `expr_types`/`bind_types` 映射
- [x] 泛型函数体的签名推导校验：`Ty::Rigid`（skolem）检查泛型体，禁止把类型参数特化为具体类型

## 三、MIR 与后端

- [x] 设计 MIR：从 HIR 降级，显式化控制流（BasicBlock + terminator）、局部变量；CoW 写时复制点留待堆对象接入
- [x] 值表示（标量子集）：基本类型走 SSA 变量；`&T` 与 `T` 的机器表示统一留待堆对象阶段
- [x] Cranelift 后端：函数签名、调用约定、字面量/算术/分支/循环/match 分支、函数调用、`print` 运行时调用、字符串只读数据
- [x] 从 `konlinac` 产出可执行文件（rustc 入口 shim + `konlina-runtime` rlib 链接，单文件 exe）
- [x] String 堆对象代码生成：字面量经运行时分配、`+` 拼接、`==`/`!=` 内容比较、打印（对象由 GC 托管）
- [x] 复合类型后端布局与指令：`MirTy::{Str,List,Struct,Enum}` 统一指针；Alloc（16 字节头 + 8 字节槽）/ FieldGet / ListGet / EnumTag / CowFieldSet 的 Cranelift 代码生成
- [x] struct/enum/List/元组与 `&T` 引用语义的 MIR 降级：结构体/具名变体/元组/List 字面量构造、字段读、字段写（值语义 CoW / 引用直写、含嵌套字段逐级 CoW）、List 下标读写、枚举 tag 与嵌套模式解构、泛型结构体/枚举字段按表达式具体类型解析、元组模式解析
- [x] 泛型函数单态化：调用点按实参/返回类型反推类型实参，按需生成 `name__mono__<类型>` 实例（签名 + 体递归降级，缓存签名防递归/互递归死循环）；泛型体类型标注按 `Rigid(i)` 替换具体类型；支持泛型结构体字段、泛型方法、跨实例调用（`twice<T>` 内部 `id(id(x))`）
- [x] 闭包与函数值：闭包降级为 `{owner}__closure__{exprId}`，env 走 `konlina_rt_raw_alloc_traced`；`MirTy::Fn` / `FuncAddr` / `CallIndirect`；支持按值捕获、按引用/可变捕获（GC 单槽 cell 共享）、闭包作参数/结构体字段/泛型闭包
- [x] 泛型函数直接作为值引用与 turbofish：`let f = max::<i32>;`、`m::pick2::<i32>`、`id::<fn(i32,i32)->i32>(max::<i32>)`。parser 表达式路径支持 `::<T, ...>`；HIR `GenericFn`；typeck 按显式实参实例化并校验数量/约束；MIR 走 `ensure_instance` + 命名函数值 thunk；`mangle_ty` 支持 `Ty::Fun`
- [x] `?` / `??` / `?.` 与 `Result`/`Option` 的代码生成：`T?` 归一为 `std::option::Option<T>`（移除 `Ty::Nullable`）；`?.` 为 Option 可选链（字段/方法，结果包 `Option`）；`??` 仅接受 `Option<T>`；`infer_try` 校验外层返回类型与 Result 错误类型（`fn f() -> i32 { get()? }` 已拒绝）；类型检查后 HIR 脱糖为 `match`/`return`/枚举构造
- [ ] 调用约定与 GC 根报告：栈映射（stack map）让 GC 能找到活跃指针
- [ ] 性能敏感模块预留 LLVM 后端接口（后续）

## 四、运行时与 GC

- [x] 运行时骨架：`konlina-runtime` 静态链接进 exe，无独立 DLL（首版：标量打印、sqrt）
- [x] 非移动标记-清除 GC 首版：16 字节对象头 + 8 字节槽；阈值触发 + 显式 `gc_collect`；根扫描为保守式（线程栈 `[rsp, StackBase)`、callee-saved 寄存器快照、运行时根栈），堆内槽位保守追踪，对象地址终生不变（满足 FFI 前提）
- [ ] 分代策略与精确栈映射安全点（当前单代 + 保守扫描）
- [x] 写时复制运行时与指令原语：`konlina_rt_cow_clone`（对象字节克隆）、MIR `CowFieldSet`、codegen 写前克隆并写回变量槽
- [ ] 引用计数 + 共享判定：当前写点保守地一律克隆（语义正确，未省拷贝）；需精确引用计数/栈映射后只对共享对象复制，并在 MIR 暴露字段/集合写点
- [x] 堆对象运行时（首版）：`konlina_rt_alloc`、String（字面量/拼接/相等/长度/打印）、`gc_collect` / `gc_live` 内建
- [x] struct/enum/List 语言层构造/字段/索引/模式解构（复用通用堆分配；String 拼接/相等/长度/打印已有）
- [ ] 复合类型运行时增强：复合值打印、`List.map/sum`、列表边界检查与更多运行时辅助
- [ ] 体积目标：总 exe ≤5MB，核心运行时 1–3MB（当前 demo exe ≈170KB，Release 构建可进一步压缩）
- [x] `extern "C"` 外部函数声明与调用首版：块声明/单项声明、模块内 `pub extern` 与 `use` 别名、C ABI 签名（标量/堆对象指针映射）、MIR `MirExtern`（只导入实际调用到的符号）、Cranelift 原始符号 Import 与运行时导出符号去重复用；默认链接系统 C 运行时（Linux GNU 显式追加 `-lm -lc -lpthread -ldl -lrt` 走 glibc/libm，Windows 走 rustc 默认 UCRT）；`String.as_str_ptr()` 返回 NUL 结尾 C 字节指针（String 载荷尾部保留 `\0`，供 `extern "C"` 的 i64 指针形参直接使用）；标量 `as` 转换（i32/i64/f64/bool/char）；内建 `error(String) -> Error`（堆对象承载消息，供 `Result Err`）；`konlina_rt_str_from_buf(ptr,len)->String`；非移动 GC 保证跨 FFI 指针稳定
- [ ] FFI 进阶：`#[link]`/系统库链接、C 字符串与裸指针类型、结构体按 C 布局传参、回调函数指针
- [x] 独立分发：`konlinac` 不再依赖宿主 `rustc` 做最终链接（直接调 `rust-lld`/`link.exe` + 系统 CRT）

## 五、标准库与包管理

- [x] `std/` 目录骨架与编译器标准库搜索路径：`std/mod.kon` 根与各子模块（`math/string/fs/json/bytes/vec/iter/hash/hashmap/ordmap/ord/option/result/error/gc/io`；`std::config` 已移除）；搜索顺序 `--std` > `KONLINA_STD` > 入口文件祖先 `std/` > 当前目录 `std/` > 编译器可执行文件祖先 `std/`；源码出现 `std::` 路径时自动注入 `std` 模块树（未引用不注入），显式 `mod std;` 也可从搜索根定位；未找到时给明确诊断
- [x] `std::math`（abs/min/max/clamp）、`std::string`（length/is_empty/concat/concat3）纯 Konlina 实现并可用于原生 exe
- [x] `std::fs::read/write` 真实实现：通过 `extern "C"` 调 libc/CRT 的 `fopen/fseek/ftell/fread/fwrite/fclose/malloc/free` + `String.as_str_ptr()` + `konlina_rt_str_from_buf`；失败路径返回 `Err(error(msg))`
- [x] 控制台输入：内建 `input() -> String`（读一行，去掉行尾 `\\n`/`\\r\\n`，EOF 返回空串）与 `read_all() -> String`（读到 EOF）；运行时 `konlina_rt_input_line` / `konlina_rt_read_all`；`std::io` 模块封装 `read_line/read_rest/prompt`\n- [ ] 标准库核心真实实现：网络、时间、正则尚未实现；`std::json` 已真实实现（解析/序列化/访问器），`std::fs`/`std::io`/`std::bytes`/`std::vec`/`std::iter`/`std::hash`/`std::hashmap`/`std::ordmap`/`std::ord`/`std::bigint` 均已真实实现（`std::config` 已移除，无占位模块）
- [ ] 包仓库：SQLite、HTTP server 等扩展包
- [ ] `kongo`：类 cargo 的包管理器（`kongo.toml`、依赖解析、锁文件、中心仓库）

## 六、工具链与工程化

- [ ] `konlinac` CLI 完善：多文件输入、日志级别、诊断着色（已有 `-o` / `--emit-obj` / `--check` / `--tokens`）
- [ ] LSP：补全（标注 CoW/就地修改语义）、跳转、悬停类型、实时诊断
- [ ] 格式化工具 `konfmt`
- [ ] CI：workspace 全量测试、clippy、fmt 检查
- [ ] 文档：语言参考手册、示例集、迁移/设计说明

---

## 近期优先级建议

> 2026-12-22 更新：闭包/函数值、独立链接、裸指针/Bytes/Vec/String、Option/Result 迁 std 均已完成（见文末进度记录与 git log）。

> 2026-12-24 更新：`for-in` + 区间表达式、`?`/`??`/`?.` 接通 std Option/Result、泛型函数值/turbofish 均已完成并提交（见文末进度记录）。

> 2026-12-25 更新：`std::iter` 适配器（map/filter/take/skip/enumerate/zip）与 Option/Result 便捷方法、trait 一致性 P2（overlap/orphan/关联类型默认值/标量 `&Self`）、`std::json`、`std::hash`/`std::hashmap`、`std::ord`/`std::ordmap`（插入顺序，IndexMap 语义）、整数字面量按期望类型定型、`std::bigint`（任意精度整数）已完成；`std::config` 已移除；`dyn Trait` 仅保留设计草案（见文末）。

1. **`dyn Trait` P1 续**：多 trait object（`dyn A + B`）、vtable 去重（关联类型绑定与 `where Self: Sized` 排除已完成；引用默认可变，`&dyn Trait` 上 `self: &Self` 可直接改写对象）
2. **std 模块补全**：`std::iter` 继续补 `flat_map/chain/rev/filter_map/sum`（`sum` 需关联类型约束）；`std::string` 补 `split/trim/contains/starts_with/parse_i32`；`HashSet`（薄封装 `HashMap`）；`std::math` 浮点/取整辅助
3. **精确 GC**：把保守栈扫描换成精确栈映射 + 分代 + 引用计数型 CoW（当前写点一律克隆）——大工程，建议语言特性稳定后再动
4. **运行时/std 补全**：复合类型打印、`List.map/sum`（按分层原则应在 std 实现）、边界检查、格式化输出
5. 工具链：`konfmt`、LSP、CI

## 2026-12-22 状态同步

- 已完成并提交：裸指针 + `std::bytes::Bytes`（`9986556`）、`std::vec::Vec<T>`（`476989f`）、`std::string`（`3a64b09`，String 变为 GC 托管 NUL 结尾字节块，编译器只留字面量/`+`/`==`/`print` 最小特判）、独立链接（`10a2e42`）、Option/Result 迁 std（`b8ef32a`）、闭包（`3275983`）、按引用/可变捕获（`0672512`）。
- 全量测试基线：e2e 31 项通过（总计见 `cargo test --workspace`）。
- 已知缺口（实测确认）：
  - `for-in` 占位降级，通配形式死循环、带绑定形式 `unbound local`；`..` 区间表达式未落地。
  - `?` 在 `fn f() -> i32 { get()? }` 中未被类型检查拒绝；`??`/`?.`/`T?` 在 MIR/codegen 未落地，`Ty::Nullable` 是独立类型而非 `Option<T>`。
  - 表达式层无 turbofish，泛型函数不能作为值；`Ty::Fun` 作为泛型实参在 MIR mangle 阶段被拒。
  - 复合类型 `print` 报不支持；`std::json`/`std::config` 仍为占位。

## 实现要点（已落地，避免返工）

- **编译工作线程**：嵌套 `let` 链使类型推导/降级递归深度随语句数增长，调试构建默认栈会溢出；`konlinac::compile_object` 在 64MB 栈线程中执行编译（与 rustc 做法一致）。
- **链接方式**：生成 `konlina_main` 导出符号 + 只读字符串数据段；链接阶段由 rustc 编译一个极小 shim（调用 `konlina_runtime::force_link()` 与 `konlina_main`），通过 `--extern konlina_runtime=<rlib>` 与 `-C link-arg=<obj>` 生成单文件 exe。链接临时目录需按进程 + 时间 + 序号唯一（并发测试会同时链接）。
- **类型标注**：`check_detailed` 返回 `CheckedProgram`（函数签名具体化后的 `params`/`ret` + `expr_types`/`bind_types`），最终类型用 `apply_deep` 深度展开替换链；`check()` 保持原接口。  
  |  |  |  |  
  | --- | --- | --- |
- **短路逻辑**：`&&`/`||` 在 MIR 中展开为分支（右侧按需求值），不能降成单条指令。
- **块尾语句**：未加分号的块状表达式（`if ... { }` 等）若后面还有语句，`lower_block` 会把它降级为丢弃语句，而不是覆盖块尾。

## 已定案决策（勿反复）

- 不做 class：统一 struct + `&T` 表达引用语义
- 不做 `&mut T`：`&T` 默认可变
- 无生命周期标注：GC 保活，`&T` 可自由返回
- 不做逃逸分析：复合类型一律 GC 堆，基本类型留栈  
  |  |  |  
  | --- | --- |
- 不做 `|>`：管道已删，用方法链
- 首版不做并发：`async/await`/Thread 留后续版本
- 维护优先于微观性能：parser 分派表用 HashMap，不为查表开销上数组索引

---

## 语义层这批改动的实现要点（2026-12-20）

- **模块**：`Item::Mod(ModDecl)` 同时承载内联与外部模块；`syntax::load_program(path)` 按 `name.kon` → `name/mod.kon` 定位并递归展开（含循环引用检测）。`ModuleTable::build` 收集项/模块、解析 `use`（按模块深度+字典序，先声明别名可供后续使用）；可见性规则：`pub` 全局可见，私有项仅在声明模块及其后代模块内可见；未知根段的多段路径归为外部库路径。
- **规范名**：降级后项名统一为 `mod::...::name`，方法为 `<Target>::<method>`，类型名带模块前缀；MIR/代码生成沿用规范名，链接符号把 `::` 转为 `__`（`main` 仍导出 `konlina_main`）。  
  |  |  |  
  | --- | --- |
- **穷尽性**：`exhaust.rs` 将模式转为矩阵，支持枚举/内建 Option/Result/bool/元组/结构体/字面量/`|` 展开；守卫臂不参与覆盖，但参与可达性判断；缺失模式作为 `InferError::NonExhaustive` 错误，不可达臂写入 `CheckedProgram.warnings`（`--check` 在 stderr 输出）。
- **trait**：`HirTrait`/`HirImpl` 保留声明信息；`validate_declarations` 校验未知 trait、supertrait 显式实现、方法集合/签名（关联类型投影 `Self::Item` 参与签名替换）、关联类型绑定；内建 trait 蕴含（`Ord: PartialOrd + Eq`、`Num: Ord + Copy` 等）；`where` 并入泛型 `bounds`。
- **运算符**：算术 `Num`、排序比较专用 `Cmp`（具体类型仅数值/char 或用户 `Ord`/`Num` impl；泛型要求 `Ord`/`Num` 边界）、相等 `Eq`，在函数末尾按最终替换求解。
- **刚性泛型**：泛型参数在函数体内实例化为 `Ty::Rigid(i)`，只与自身合一；`_`/缺省推断仍用 fresh 推导变量；`current_generics` 保存各泛型边界闭包用于约束判定。
- **测试入口**：单段未绑定/私有/成员缺失在 typeck 降级测试；穷尽性/警告/约束/trait/回填在 `semantic_tests.rs`；多文件模块与多语法错误、CLI 警告输出在 `konlinac/tests/e2e_tests.rs`。

---

## 堆对象 / GC 首轮进度（2026-12-20 晚）

- 运行时 `crates/runtime/src/gc.rs`：对象 = 16 字节头（kind/aux）+ 8 字节槽载荷；HashMap<addr,size> 管理，`alloc_zeroed`/`dealloc`；阈值（64KB 起、按存活字节翻倍）触发回收，`konlina_rt_gc_collect` 显式触发，`konlina_rt_gc_live` 返回存活对象数。
- 根报告（保守）：Windows x64 下用 `GetCurrentThreadStackLimits` + 内联汇编保存/读取 rsp 与 callee-saved 寄存器（rbx/rbp/rsi/rdi/r12-r15），扫描 `[rsp, StackBase)` 与寄存器快照；字值只有命中已知对象起始地址才算根，随机数不会误解引用；堆内载荷槽位递归保守追踪；另有运行时显式根栈 `push_root/pop_roots` 保护运行时内部临时（如 concat 输入）。
- 对象操作：`konlina_rt_alloc`、`str_from_lit`、`str_print`、`str_concat`、`str_eq`、`str_len`、`cow_clone`。
- 语言/后端：`String + String` 拼接、`==`/`!=` 内容比较（类型层放宽 `Num` 约束仅对 String）、字符串字面量走 `MirRvalue::StrLit` → 运行时分配；`gc_collect()` / `gc_live()` 内建；`MirTy::{Str,List,Struct,Enum}` 均为 I64 指针；codegen 已实现 Alloc/FieldGet/ListGet/EnumTag/CowFieldSet/StrLit 及新运行时调用表。
- 验证：runtime 3 项 GC/字符串/CoW 单测（不可达回收、栈引用保活、concat/eq/clone）；mir 11 项（新增 String/GC 降级测试）；e2e 新增原生 exe 测试：`hello world` 拼接、内容比较、循环分配 300 次后 `gc_collect` 对象存活完好、输出 `live<1000=true`。
- 尚未接线（首轮时）：struct/enum/List 的 MIR 降级与字段赋值 CoW 写点——已由下方「复合类型 MIR / 值语义」补齐；精确栈映射/分代/引用计数优化仍留待后续。

---

## 复合类型 MIR / 值语义（2026-12-20 晚续）

- **对象布局**：struct = 头 16 字节 + 字段槽（16 + i*8）；enum = tag（偏移 16，第一个槽）+ 字段槽（24 + i*8）；List = 头 16 字节 + 元素槽（16 + i*8，aux 存长度）；元组 = 头 16 + 元素槽（16 + i*8，Alloc kind=5）。
- **MIR/后端新增**：`MirTy::Tuple`；`MirStmt::FieldSet`（无克隆写，用于 `&T`）；`MirStmt::ListSet { cow }`（List 元素写，`cow=true` 先克隆对象并回写槽）；codegen 均已实现。
- **HIR→MIR**：ModuleCtx 从 HIR 建立 struct/enum/变体布局（含内建 Option/Result，变体 tag 顺序与 typeck 一致）与 `HType→Ty` 具体化（支持泛型字段按表达式类型实参替换）；结构体/元组/List/枚举变体字面量降级为 `Alloc`；字段读 `FieldGet`、List 下标读 `ListGet`、枚举 `EnumTag`。
- **模式匹配**：`lower_pattern_test` 统一处理 wildcard/bind/字面量（含 String 内容比较经 `str_eq`）/元组/枚举变体（tag 测试 + 字段递归）/具名变体/结构体/Ref/or-pattern（无绑定的字面量、单元变体等可组合），守卫在绑定后的成功块判断；`pat_is_irrefutable` 会区分结构体与具名枚举变体（避免具名变体被误判不可反驳而吞掉后续分支）。为此在 `syntax::parser` 补了 `(a, b)` 元组模式解析（typeck 早先已有 Tuple 模式检查与穷尽性支持）。
- **赋值**：`Var = expr`、单层字段（值语义 `CowFieldSet`，被引用/别名局部 `FieldSet`）、嵌套字段 `a.b.c = v` 沿路径逐级 `cow_clone` 并回写指针（引用根本身不克隆、直接写共享对象）、List 下标赋值 `ListSet`。通过 `&T` 的字段写为共享原地修改；`&x` 预扫描标记别名局部，别名局部按值复制时（let/传参/写字段）会主动 `cow_clone` 以避免别名原地写入影响值副本。
- **方法**：`p.method(args)` 解析为 `Target::method` 函数调用（接收者作为首参）；内建 `String.len()`、`List.len()`、`f64.sqrt()` 与自由函数 `len(List/String)` 已接线（List.len 读头 aux 偏移 8）。
- **边界**：泛型函数仍跳过生成；闭包/`?`/`??`/`?.`/cast/await 仍给带 span 诊断；复合值 `print` 暂报不支持；含绑定的 or-pattern 暂不支持；标量引用 `&i32` 不支持（仅堆对象引用）。
- **验证**：全 workspace 97 项测试通过、无警告；e2e 原生 exe 综合测试覆盖 struct CoW 隔离、嵌套字段写、`&Point` 原地修改、enum 匹配/嵌套模式、Option、List 读写与 CoW、元组匹配、String 字段、200 次循环分配后 GC 存活正常。


---

## 泛型单态化（2026-12-20 晚续 2）

- **调用点类型实参推导**：从 `HirFunction.param_types` / `ret` 的 HType 与实参 `Ty`、调用表达式返回 `Ty` 结构匹配，绑定泛型参数（支持 `T`、`&T`、`Option<T>`、`List<T>`、元组等；接收者参数 `&Self` 对 `Self` 值也兼容匹配）。
- **实例生成**：`ModuleCtx` 增加 `RefCell` 缓存 `sigs` 与 `bodies`；`ensure_instance` 先登记实例签名（`原规范名__mono__<类型mangle>`，只含字母数字下划线）再递归降级函数体，因此自递归/互递归调用同一实例直接命中缓存不会死循环；实例体在 non-generic 函数降级期间按需追加到模块。
- **泛型体类型替换**：`FnLower.generic_args` 保存当前实例的 `Vec<Ty>`；`expr_ty` / `bind_ty` 对 typeck 产物里的 `Ty::Rigid(i)` 做替换，因此字段访问、模式绑定、结构体/枚举构造、内建方法都自动拿到具体类型；泛型结构体 `Wrap<T>` 字段类型由既有表达式具体类型机制解析。
- **方法**：`p.method(args)` 同样可触发泛型方法实例化（接收者作为实参 0 参与推导）；关联函数 `Type::func(args)` 走普通泛型调用路径。
- **Mangle 限制**：类型实参 → 安全符号后缀（`i32`、`String`、`List_i32`、`ref_Point` 等，非字母数字替换 `_`）；函数类型/未具体化类型变量作为实参会报诊断。
- **验证**：全 workspace 98 项测试通过、无警告；新增 MIR 测试检查实例名/签名/内部调用指向，e2e 原生 exe 测试覆盖 `id`（i32/String）、`max`（i32/f64）、`pick`、`twice` 嵌套泛型、`Wrap<T>` + `unwrap_id`、泛型递归 `count_down<T:Num>`、泛型方法 `Box2::same<T>`。
- **剩余边界**：泛型函数/方法模板不直接生成代码；`impl<T>` 级泛型方法、泛型约束运行期检查（已在 typeck）不影响单态化；函数值/闭包仍不支持。


---

## extern "C" FFI 首版（2026-12-20 晚续 3）

- **语法**：新增关键字 `extern`；`extern "C" { fn name(params) -> ret; ... }`（块）与 `extern "C" fn name(...) -> ret;`（单项），支持 `pub extern "C"`、模块内声明、`use alias`。参数需具名（`name: Type`），返回省略为 `Unit`/C void；非 `"C"` ABI 在 HIR 降级报错。
- **模块/HIR/typeck**：`ModuleTable` 把每个 extern 函数按普通 `Function` 项注册（canonical 为模块限定名，`symbol` 保留源码短名）；`HirItem::Extern(HirExternFn { name, symbol, params, ret, span })`；infer 注册为 `Scheme::mono(Ty::Fun(params, ret))`，因此参数个数/类型检查完整生效，未声明符号仍按外部库路径/严格名字规则处理。
- **MIR**：`MirModule.externs: Vec<MirExtern>`；`ModuleCtx.extern_fns` 用 `resolve_htype` + `mir_ty` 映射签名（支持标量、String/List/struct/enum/元组指针为 I64），仅记录实际调用到的 extern 符号，按符号名去重排序输出；调用处直接以原符号名生成 `Call`（参数类型触发 `lower_one_arg` 值复制/CoW 规则）。
- **Codegen**：每个 `MirExtern` 以 `Linkage::Import` 声明并用原始符号名调用；若符号已在内建 `RUNTIME_FNS` 表中则校验签名一致后复用（避免重复导入）；签名冲突报错。运行时新增 `konlina_rt_abs_i32`、`konlina_rt_lerp` 供 FFI 实测，并加入 `force_link`。
- **验证**：workspace 102 项测试全过、无警告；parser 测试覆盖块/单项声明；MIR 测试检查 externs 表、签名与“未调用 extern 不导入”；e2e 原生 exe 测试覆盖模块内 `pub extern` + `use` 别名、单项 `extern "C" fn`、void 调用、运行时同名符号复用、i32/f64 参数返回，输出 `7 / 12 / 12.5 / 9`；ABI/参数个数错误诊断测试通过；`examples/showcase.kon` 加入 extern 调用并输出 `ffi=42`。
- **边界**：当前外部符号依赖最终链接可见的符号（运行时 rlib + 系统 CRT）；尚无 `#[link]`/库名指定、C 字符串/裸指针、C 结构体布局、回调函数指针。


### 默认系统 C 库链接（2026-12-20 晚续 4）

- `crates/konlinac/src/link.rs` 新增 `default_system_link_args()`：`cfg(all(target_os="linux", target_env="gnu"))` 时给 rustc 追加 `-C link-arg=-lm/-lc/-lpthread/-ldl/-lrt`（glibc 系统显式默认链接）；Windows 沿用 rustc 默认 MSVC/UCRT（`abs`/`floor`/`pow` 等直接可用），其他平台沿用目标默认 libc（如 macOS libSystem）。
- e2e 新增 `extern_c_can_call_default_system_c_library`：`extern "C"` 声明直接调用 `abs`/`floor`/`pow`，输出 `13 / 3 / 1024`；当前宿主机 Windows 实测通过，Linux glibc 分支为条件编译路径、未在 Linux 宿主实测。


---

## `std` 骨架与标准库搜索路径（2026-12-20 晚续 5）

- **目录**：仓库根 `std/`：`mod.kon` 导出 `math/string/fs/json/config`；`math.kon` 实现 abs_i32/min_i32/max_i32/clamp_i32，`string.kon` 实现 length/is_empty/concat/concat3；`fs.kon`（read -> Result<String,Error>）、`json.kon`（`Json { raw }` + `Json::parse`）、`config.kon`（`Config { server: Option<Server> }` + `load`）为占位实现，接口形态对齐 `examples/tour.kon` 用法。
- **加载器**：`syntax::module` 新增 `LoaderConfig { std_dir }` 与 `load_program_with_config`；`resolve_std_dir` 按 `--std` → `KONLINA_STD` → 入口文件祖先 `std/` → cwd `std/` → 可执行文件祖先 `std/` 查找含 `mod.kon` 的目录（显式/环境变量目录缺失 `mod.kon` 报错）。`Loader.load_file` 扫描 token 序列中 `Ident("std") + ::` 设置 `wants_std`；入口完成后若引用了 std 且根无 `mod std` 才加载并注入 `Item::Mod { name:"std", is_pub:true }`；未引用不注入（不影响原有模块计数测试）。显式 `mod std;` 找不到本地文件时回退 `std_root/mod.kon`。
- **CLI/流水线**：`konlinac` lib 增加 `*_with_config`（compile_file_object/check_file/build_executable_file）；旧接口用默认配置。CLI 新增 `--std <dir>`，usage 更新。
- **MIR 模式修复**：`lower_pattern_test` 遇到通配子模式 `_` 直接跳过字段加载/类型检查，这样 `match result { Err(_) => ... }` 中 `Error` 类型（无机器布局）不再触发 `mir_ty` 报错。
- **验证**：全 workspace 106 项全过、无警告；新增 `module_tests::std_tree_loads_from_search_root_and_only_when_referenced`、e2e `stdlib_modules_compile_and_run`（输出 42/10/konlina/|/raw）、`cli_std_flag_checks_program_using_stdlib`；`examples/std_demo.kon` 实测可编译运行并输出预期（含 `std::fs::read` 占位 Ok("")、`Json::parse`、`config::load`）；`--check examples/tour.kon` 仍通过且现在解析到真实 `std` 模块。
- **边界**：`std::fs/json/config` 仅占位；std 所有模块会在引用 std 时一并编译进模块树（后续可做按需子模块加载）；std 函数目前全部进入 exe（未做 dead code 裁剪）。


### String.as_str_ptr 与 C 字符串互操作（2026-12-20 晚续 6）

- String 对象布局调整：`str_from_lit` 与 `str_concat` 分配载荷为 `len + 1` 字节并在末尾写 `\0`（头部 aux 仍记录真实字节长度，`len`/`print`/`eq` 语义不变；GC 槽位扫描与 `cow_clone` 复制整个载荷自然包含尾部 NUL）。
- 运行时新增导出 `konlina_rt_str_cstr(ptr) -> ptr + 16`（空指针返回 null）；codegen 运行时表新增 `konlina_rt_str_cstr`，`force_link` 数组 19 项。
- typeck 内建方法 `String.as_str_ptr() -> i64`；MIR 方法调用分派走 `konlina_rt_str_cstr`。目前没有裸指针类型，所以返回 `i64` 原始地址，extern 侧用 `fn strlen(p: i64) -> i64;` 这类声明接收。
- 验证：runtime 新增 `string_cstr_is_nul_terminated_for_literal_and_concat`（字面量/拼接/空串尾部 NUL）；e2e 新增 `string_as_str_ptr_passes_c_strings_to_extern_c`（`strlen` 实测 3/11/0/12）；全 workspace 108 项过、无警告；新增 `examples/ffi.kon` 实测输出 3/7/0/hello from ffi/3.25。
- 边界：`as_str_ptr` 返回的指针指向 String 载荷，生命周期依赖该 String 对象仍存活（不要保存裸地址跨 GC/超出变量作用域）；外部分配的 C 字符串导入、`*const u8` 具名指针类型后续再加。


### as_str_ptr 实战：真实 std::fs + 标量 as + Error（2026-12-20 晚续 7）

- **标量 `as` 转换**：MIR 新增 `MirRvalue::Cast { from, to, operand }`；codegen 实现整数（I32/I64/Bool/Char 之间的 sextend/ireduce）与整数↔F64（fcvt_from_sint/fcvt_to_sint_sat），同表示的种别（如 char/i32）直接返回；MIR 降级 `HirExprKind::Cast`。
- **Error 值**：typeck 注册内建 `error(String) -> Error`；MIR `Ty::Con("Error")` 映射为单字段堆对象（`MirTy::Struct`，字段 0 为消息 String）；`error(msg)` 产生 Alloc(kind=2) 指针，可放入 `Result::Err` 并由模式绑定/传递。
- **Unit 类型统一**：typeck `resolve_hty` 把注解 `Unit` 映射为 `Ty::unit()`（Tuple([])），修复 `Ok(())` 无法与 `Result<Unit, E>` 合一的问题。
- **运行时**：新增 `konlina_rt_str_from_buf(ptr, len) -> String`（复制字节并补 NUL，负长度按 0），已纳入 force_link（20 项）。
- **真实 `std::fs`**：`std/fs.kon` 用 `extern "C"` 声明 `fopen/fseek/ftell/fread/fwrite/fclose/malloc/free` 与 `konlina_rt_str_from_buf`，用 `path.as_str_ptr()` / `"rb".as_str_ptr()` 传 C 字符串，用 `as i64` 处理指针/长度；`read` 失败返回 `Err(error(...))`，`write` 同理；`Ok(())` 返回 Unit。
- **验证**：workspace 110 项全过、无警告；e2e `stdlib_modules_compile_and_run` 实测真实 write/read 临时文件（输出 `write-ok / hello std::fs| / missing-err`）；新增 e2e `scalar_casts_between_int_and_float`（输出 7/3/42/2.5/15）；runtime 新增 `string_from_buf` 测试；`examples/std_demo.kon` 更新为先写 `std_demo_tmp.txt` 再读并输出（实测后清理临时文件）。
- **注意**：`std/fs` 的 `fseek(offset)` / `ftell` 按 64 位 long/size_t 假设（Windows long 为 32 位但成功路径小文件可用；错误路径值可能不准确，待平台抽象）；`std::json`/`config` 仍占位。


### 控制台输入 `std::io`（2026-12-20 晚续 8）

- **分层更正**：控制台输入不属于语言内建，已从 typeck globals / `BUILTIN_FNS` / MIR 特殊分支 / codegen `RUNTIME_FNS` 中全部撤出；现在只有 `use std::io::...` 才可用，单独写 `input()` / `read_all()` 会报“未绑定标识符”。
- **std/io.kon**：模块内 `extern "C" { fn konlina_rt_input_line() -> String; fn konlina_rt_read_all() -> String; }` 绑定运行时符号，导出 `read_line()`、`read_rest()`、`prompt(question)`；`std/mod.kon` 导出 `io`。调用走已有的 extern 声明/导入链路，无需任何编译器特判。
- **运行时**：`crates/runtime/src/lib.rs` 新增 `konlina_rt_input_line()` / `konlina_rt_read_all()`（`stdin().read_line/read_to_string` + `konlina_rt_str_from_buf` 构造 GC String），纳入 `force_link`（22 项）。`read_line` 去掉行尾 `\n` / `\r\n`，EOF 或读取失败返回空串；`read_rest` 保留原始换行读到 EOF。
- **验证**：全 workspace 113 项测试通过、无警告。e2e `reads_console_input_lines_and_rest` 改用 `use std::io::{read_line, read_rest}`；新增 `console_input_is_std_not_builtin` 断言未引入 std 时 `input`/`read_all` 报未绑定；`std_io_read_line_and_prompt` 与 `examples/input_demo.kon` 实测输出正确。
- **分层清理已完成**：`sqrt`→`std::math::sqrt`、`gc_collect/gc_live`→`std::gc::{collect, live}`、`error/Error`→`std::error`、`len` 改用 `.len()` 方法、`read/map/sum` 占位已删除；builtin 全局只剩需要按实参类型分派的 `print`。


---

## builtins 清理：把 std 内容搬回 std（2026-12-20 晚续 9）

- **原则**：编译器 builtin 只留 `print`（按实参类型分派到 print_i32/i64/f64/bool/char/unit/str）；其余全部由 `std/` 模块通过普通函数、方法或模块内 `extern "C"` 绑定运行时符号实现。
- **`std/error.kon`**：`pub struct Error { message: String }` + `Error::new/message` + 自由函数 `new`；移除内建 `Error` 类型（typeck `is_builtin_type`/`resolve_hty` 与 MIR `con_mir_ty`/`resolve_htype` 的 `Error` 特判）和内建 `error()` 调用；`std/fs`、`std/json`、`std/config`、`examples/tour.kon` 改为 `use std::error::{new as error, Error};` 等显式导入。`Error` 现在就是普通 GC struct，布局与之前兼容（偏移 16 为 message String）。
- **`std/math.kon`**：新增 `pub fn sqrt(x: f64) -> f64 { x.sqrt() }`（`.sqrt()` 作为 f64 原始方法保留）；移除全局 `sqrt` 内建与 MIR 特判。
- **`std/gc.kon`**：`collect()` / `live()` 通过 `extern "C"` 绑定 `konlina_rt_gc_collect` / `konlina_rt_gc_live`；移除 typeck/MIR/codegen 的 `gc_collect`/`gc_live` 内建特判与 `RUNTIME_FNS` 条目。**GC 本身一直是自动的**：运行时按分配阈值自动触发（当前阈值为 64KB 起，回收后按 `存活字节*2 + 64KB` 调整），`std::gc` 仅作为测试/诊断钩子，正常程序不需要手动 GC。
- **`len`**：移除全局多态 `len()` 内建；统一改用已有原始方法 `List.len()` / `String.len()`（std/string 原来就用 `.len()`），更新 `examples/showcase.kon`、MIR 测试与端到端测试。
- **占位清理**：删除 `read`（旧文件读占位，真实读取用 `std::fs::read`）、`map` / `sum` 自由全局与 `List::map` / `List::sum` 的假类型占位；`examples/tour.kon` 的 `.map().sum()` 链改为 `.len()` 示例；`infers_method_chain_with_closure` 改为 `infers_len_method_on_list_and_string`。
- **验证**：workspace 114 项测试全过、无警告；新增 semantic 测试 `std_capabilities_are_not_builtin_globals`（未引入 std 时 `sqrt/len/gc_collect/gc_live/error/read/map/sum` 全部报未绑定标识符）；`examples/demo.kon`（改用 `(2.0).sqrt()`）、`examples/showcase.kon`（改用 `use std::gc::{collect, live}` 与 `l.len()`）、`examples/tour.kon --check`、`std/fs/json/config/io` 全部实测通过；`stdlib_modules_compile_and_run` 增加 `std::math::sqrt(81.0) = 9` 校验。


---

## 原始指针类型 + std::bytes::Bytes（2026-12-20 晚续 10，修正版）

> 最初误把 Bytes 做成了编译期内置类型（含运行时高层 bytes_* 接口与 MIR 特判），已全部撤销；改为下面的正确分层：语言只提供原始指针原语与一个极小的 GC 原始分配，Bytes 在 std 里用 Konlina 实现。

- **指针类型 `*T` / `*mut T` / `*const T`**：
  - 语法/AST：`Type::Ptr { mutable, inner }`；parser 在类型位置解析 `*T`（默认可变）、`*mut T`、`*const T`。
  - 类型系统：`HType::Ptr` / `Ty::Ptr(Box<Ty>, mutable)`；`*mut` 与 `*const` 区分（unify 要求可变性一致）。
  - 表达式：一元 `*p` 解引用读（按指向类型宽度 1/2/4/8 加载并符号/零扩展，支持 u8/i8/u16/i16/u32/i32/u64/i64/bool/char/f64/指针）；`*p = v` 写入（禁止写 `*const`；按宽度截断存储）；`&expr` 仍保留原 `&T` 堆引用语义，与原始指针分开。
  - 转换：`as` 提升为正确优先级的中缀（92，介于一元 95 与乘除 90 之间），`*p as i32` 解析为 `(*p) as i32`；允许整数↔指针、指针↔指针转换（机器层均为 I64）；`0 as *mut u8` 表示空指针。
  - 指针方法：`p.offset(n: i32) -> 同种指针`（按指向类型字节宽度缩放；`*u8` 步长 1）、`p.is_null() -> bool`；指针支持 `==`/`!=`。
  - MIR/后端：`MirRvalue::Load { size, signed }`、`PtrOffset { scale }`、`PtrIsNull`、`MirStmt::PtrSet { size, ty }`；`Ty::Ptr` 机器表示 `MirTy::I64`；Cranelift 按宽度 load/store/扩展与指针算术。
  - 解析器注意：块表达式（`if/while`）后紧跟以 `*` 开头的语句需要写 `;`，否则会被当作乘法续接（语言现有无分号块的歧义，暂未改语句边界规则）。
- **GC 原始分配与内部指针保活**：
  - 运行时只新增一个原语 `konlina_rt_raw_alloc(size: i64) -> *mut u8`：分配 `KIND_RAW` GC 对象，返回载荷起始地址（对象基址 + 16）；载荷为原始字节、扫描时跳过。
  - `gc.rs` 根扫描改为**内部指针可保活**：`owner_of(heap, word)` 接受对象基址或落入 `[base, base+size)` 的任意内部指针（栈、寄存器、运行时根、堆槽位统一处理），确保 `*mut u8` 载荷指针存进结构体/局部变量时整块对象不被回收；其余对象与 GC 逻辑不变。
  - 零散泄漏清理：撤销 `KIND_BYTES/KIND_BYTES_BUF`、深拷贝特判、12 个 `konlina_rt_bytes_*` 高层导出与 codegen 对应的 RUNTIME_FNS/MirTy::Bytes/typeck 内建 Bytes 类型与方法。
- **`std/bytes.kon`（纯 Konlina 实现）**：
  - `pub struct Bytes { ptr: *mut u8, n: i32, cap: i32 }`，模块内 `extern "C"` 绑定 `konlina_rt_raw_alloc` 与 `konlina_rt_str_from_buf`。
  - 构造：`Bytes::new()`、`with_capacity(cap)`、`from_string(s)`（用 `s.as_str_ptr() as *const u8` + 指针循环复制）。
  - 方法：`len()`、`capacity()`、`get(i)`（越界 -1）、`set(i, v)`、`push(v)`、`slice(start, end)`、`memcpy(dst_off, &src, src_off, count)`（先 `src.slice` 快照，支持重叠/自拷贝；必要时 grow 并扩展长度）、`clone()`（深拷贝 = `slice(0, len)`）、`to_string()`。
  - 扩容：`grow` 用 `raw_alloc(newcap)` 分配新块（`max(need, cap*2, 8)`），指针循环复制旧内容，更新 `ptr/cap`；旧块由 GC 自动回收。
  - 语义：`Bytes` 是**可变缓冲句柄**（底层 raw pointer 包装）；`let c = b` 共享底层存储，需要独立副本用 `b.clone()`；通过 `&Bytes` 方法原地修改。字段 `n` 避开方法名 `len`（避免字段/方法同名歧义）。
- **验证**：workspace 121 项全过、无警告。新增/改写：
  - runtime 2 项：`raw_alloc` 内部指针跨 GC 保活、零尺寸分配可写；
  - parser 1 项：`*mut/*const/*T` 类型语法与 `*p as i32` 优先级；
  - infer 1 项：指针解引用类型、`offset/is_null`、`as` 转指针；
  - MIR 1 项：raw_alloc 外部调用、`Load` 1 字节读、`PtrSet` 1 字节写、`PtrOffset` scale=1、`PtrIsNull`；
  - e2e 2 项：`use std::bytes::Bytes` 的 push/get/set/slice/memcpy/clone/句柄共享语义，以及 3000 次 push 扩容 + GC 后数据完好 + Bytes→String→`strlen`；
  - `examples/bytes_demo.kon` 实测输出 `len=5 text=hello / push=7 text=hello!! / copy=hello!!? orig=hello!! / slice=ell / patched=hElLo`。
- **下一步**：基于 `*T` 指针与 `KIND_RAW` 原始分配，可以在 std 里实现更通用的 `RawVec<T>`（按元素宽度/槽位管理）、`Vec<T>` 以及最终重写 `String`（届时编译器只需保留字符串字面量/打印分派等最小特判）。


---

## std::vec::Vec<T>（2026-12-20 晚续 11）

- **std/vec.kon**：在标准库里用原始指针 `*mut T` + GC 槽位分配实现泛型动态数组 `Vec<T> { ptr: *mut T, n: i32, cap: i32 }`；`std/mod.kon` 导出 `pub mod vec;`。
  - 构造：`Vec::new()`、`Vec::with_capacity(cap)`；方法：`len/capacity/is_empty/get(i)->Option<T>/set(i,v)/reserve(additional)/push(v)/pop()->Option<T>/clear`。
  - 步长（元素字节宽）用 `(0 as *mut T).offset(1) as i32` 取得，与后端 `sizeof(T)` 一致（标量按宽度、String/struct/enum/List/指针按 8 字节槽）；扩容按 `max(need, cap*2, 8)` 分配新块并按字节复制旧内容。
  - 元素存储使用新增运行时原语 `konlina_rt_raw_alloc_traced(size)`：`KIND_RAW_TRACED` 块同样通过内部指针保活，但 GC 会按 8 字节槽扫描载荷中的堆对象指针，保证 `Vec<String>`/`Vec<结构体>` 元素跨 GC 存活（Bytes 仍用不扫描的 `KIND_RAW`）。
- **编译器泛型补全**：
  - `impl<T> Vec<T>` 的 impl 泛型并入每个方法的 HIR 泛型/约束（`lower_function_with_generics`），方法可按接收者类型单态化；`strict` 类型名中移除预留的 `Vec`，走正常 `use std::vec::Vec` 解析。
  - 类型推导 `impl_method_callable` 把方法签名的接收者类型（`&Vec<T>`）与实参基类型（`Vec<i32>`）合一，绑定 impl 泛型实参并回填到参数/返回类型；泛型函数体内 `let x: T` / `as *mut T` 的类型标注按当前泛型名解析为 `Rigid(i)`；修正 `let` 类型标注的合一替换未并回整体替换的问题（`let v: Vec<i32> = Vec::new();` 的构造器返回类型变量现在会被具体化）。
- **指针机器层扩展**：MIR `ptr_load_info`/`ptr_store_info`/`ptr_elem_size` 现在支持 String/struct/enum/List/元组等堆复合类型（统一 8 字节指针槽），并允许通过原始指针写入 `f64`（codegen PtrSet 8 字节支持 F64）。
- **验证**：`cargo test --workspace --offline` 123 项全过（新增 runtime `traced_raw_alloc_keeps_heap_elements_alive_across_gc` + e2e `std_vec_generic_ops_and_heap_elements_survive_gc`），`cargo check --workspace --all-targets` 无警告；`examples/vec_demo.kon` 实测输出 `len=3 cap=8 / get(1)=20 / pop=30 left=2 / f64=2.5 / point=3,4 / strings=item item item`。


---

## String 迁入 std::string（2026-12-20 晚续 12）

- **表示与运行时大幅收敛**：删除 `KIND_STRING` 对象类型与 `konlina_rt_str_from_lit/str_print/str_concat/str_eq/str_len/str_cstr/str_from_buf` 等一整套 String 运行时实现。String 值现在就是指向 GC 托管的 NUL 结尾原始字节块（`KIND_RAW` 载荷）的指针；运行时只保留两个最小原语：
  - `konlina_rt_lit_bytes(ptr, len)`：分配并复制字面量字节 + NUL，返回载荷指针（仅服务字符串字面量）。
  - `konlina_rt_print_cstr(ptr)`：打印 NUL 结尾字节（仅服务 `print(String)` 分派）。
  - 控制台输入 `konlina_rt_input_line/read_all` 改为返回原始字节块指针，std::io 仍直接作为 String 使用。
- **`std/string.kon` 纯 Konlina 实现**：
  - `impl String { len / is_empty / as_str_ptr / byte_at / equals / concat }`：长度扫描 NUL、`equals` 逐字节比较、`concat` 用 `konlina_rt_raw_alloc` 分配新块并复制两侧字节；`as_str_ptr` 返回指向字节块的 i64 地址；`byte_at` 越界返回 -1。
  - 自由函数：`from_buf(ptr, len)`（复制字节 + NUL，供 std::bytes/std::fs 使用）、`length`、`is_empty`、`concat`、`concat3`。
- **编译器最小特判保留**：`String` 仍是内建名义类型（`Ty::Con("String")` / `MirTy::Str`，8 字节指针），仅保留字面量/打印/`+`/`==` 运算符的降级：
  - `+` 降级为调用 `String::concat`，`==`/`!=` 与字符串字面量模式测试降级为 `String::equals`。
  - `.len()` / `.as_str_ptr()` 不再内建：typeck 让 `Ty::Con` 也走 `impl_methods` 派发，由 std 的 `impl String` 提供；MIR 普通方法调用解析到 `String::len` 等。
  - MIR `as` 允许 `String <-> *T`（同为 8 字节字）位转换，std 用 `self as *const u8` / `bytes as String` 在原始指针与 String 间转换。
- **标准库自动加载**：源码 token 中出现字符串字面量、`String` 标识符或 `std::` 路径时自动注入 `std` 根模块；`compile_object` / `check_source` 源码字符串入口也会在解析后按搜索路径注入 std（保留多语法错误恢复行为）；std 搜索新增当前目录祖先。
- **迁移调用点**：`std::bytes::to_string` 与 `std::fs::read` 改用 `std::string::from_buf`；`std/io` 的 extern 返回类型仍为 String（ABI 同为指针）。
- **验证**：workspace 124 项测试全过（新增 e2e `std_string_methods_operators_and_gc_survival`；重写 runtime 字面量字节块/GC 测试与 MIR 字符串降级断言），`cargo check --workspace --all-targets` 无警告；`examples/ffi.kon` 与 `examples/vec_demo.kon` 实测输出正常。


---

## 独立链接：直接调用平台链接器（2026-12-20 晚续 13）

- **不再生成 Rust 入口 shim，运行时链接完全不调用 `rustc`**：
  - `crates/runtime/Cargo.toml` 增加 `crate-type = ["rlib", "staticlib"]`，Cargo 构建时同时产出 `konlina_runtime*.lib/.a`（内含运行时与 Rust std/compiler-builtins，供最终直接链接）。
  - `crates/konlinac/build.rs` 在构建期记录 `RUSTC` 工具链的 sysroot 与 host triple（`KONLINA_RUST_SYSROOT`/`KONLINA_RUST_HOST`），供运行时定位随工具链附带的 lld；运行期不再调用 `rustc`。
  - 重写 `crates/konlinac/src/link.rs`：
    - **Windows**：调用工具链自带的 `gcc-ld/lld-link.exe`（或 `rust-lld -flavor link`，回退 MSVC `link.exe`），`/SUBSYSTEM:CONSOLE /ENTRY:konlina_main` 直接以 `konlina_main` 为 PE 入口；自动探测 Windows SDK（`um/{arch}` + `ucrt/{arch}`）与 MSVC 库目录（优先 `vswhere.exe`，扫描 `VC/Tools/MSVC/*/lib/{arch}`），链接 `kernel32/ntdll/userenv/ws2_32/dbghelp/vcruntime/ucrt/msvcrt`。
    - **Linux**：调用 `ld.lld`/`rust-lld -flavor gnu` + glibc CRT（`crt1.o/crti.o/crtbegin.o/crtn.o/crtend.o`、动态链接器、`-lc -lm -lpthread -ldl -lrt -lgcc_s -lgcc -lutil`）；由 `konlina_codegen::emit_entry_stub()` 用 Cranelift 额外生成极小 `main() -> i32` 入口桩对象（调用 `konlina_main`）。（Linux 分支在本机 Windows 环境未实测运行，仅完成实现。）
    - 运行时静态库查找支持 exe 旁/`deps`、workspace target、`CARGO_TARGET_DIR` 与当前目录祖先；环境变量覆盖：`KONLINA_RUNTIME_LIB`、`KONLINA_LINKER`、`KONLINA_MSVC_LIB`、`KONLINA_SDK_UM_LIB`/`KONLINA_SDK_UCRT_LIB`、`KONLINA_RUST_SYSROOT`。
  - 删除运行时 `force_link()`：codegen 针对 `RUNTIME_FNS` 的导入声明会让静态库自动拉取所需成员，不再需要强制拉入全部符号。
  - codegen 新增 `emit_entry_stub()`（Windows 路径不使用，供 Linux CRT 启动用）。
- **验证**：workspace 124 项测试全过（在 Windows 上直接 lld-link 链接并运行全部 e2e，包含 std::fs/std::io/std::gc/std::String/Vec/Bytes、extern C 默认系统库等）；`cargo check --workspace --all-targets` 无警告；`examples/demo.kon`、`examples/ffi.kon` 直接链接输出正常（debug exe 约 254KB）。

---

## 2026-12-25 状态同步：`std::iter` 适配器 + Option/Result 便捷方法 + trait 一致性 P2

- **`std/option.kon`**：新增 `impl<T> Option<T>`：`is_some/is_none/unwrap_or/map/and_then`。
- **`std/result.kon`**：新增 `impl<T, E> Result<T, E>`：`is_ok/is_err/unwrap_or/map/map_err`。
- **`std/iter.kon`**：`Iterator` trait 新增默认方法 `map/filter/take/skip/enumerate/zip/collect`（`collect` 收集到 `Vec<Self::Item>`；`sum` 需要 `Self::Item: Num` 的关联类型约束，暂缓），并新增泛型适配器结构体 `MapIter/FilterIter/TakeIter/SkipIter/EnumerateIter/ZipIter` 及各自的 `impl ... Iterator`。适配器字段形如 `inner: I`、`f: fn(I::Item) -> B`，完全用 Konlina 在 `std/` 实现（编译器只留最小原语）。
- **typeck/MIR 支撑改动**：
  - 关联类型投影统一编码为 `__proj__Assoc(T)`（带 bound 包 `Constrained`）；`unify` 对根未具体化的开放投影宽松合一；`infer` 包装层对结果先 `apply(sub)` 再 `normalize_ty`；结构体/变体/模式字段及 `lookup_field` 的字段类型归一。
  - MIR `resolve_htype` 对泛型参数上的关联类型路径 `I::Item` 编码为投影，由 `resolve_projections` 单态化后归约；`lookup_assoc` 支持 trait 侧关联类型默认值（`Self` 映射到具体目标类型）。
  - 用户 impl 缺省方法合成时临时切换到 trait 所在模块解析默认方法签名/方法体类型（用户代码 `impl Iterator for MyIter` 可省略 `map/filter/...`）。
- **trait 一致性 P2**（本轮完成）：
  - overlap：`impl_target_pattern` 把 impl 目标表示为带专属类型变量的模式，两个 impl 模式可合一即报「泛型 impl 重叠」；同目标多 impl 暂不支持特化报「重复实现 trait」；blanket impl 在 lowering 阶段拒绝；同一 impl 重复绑定关联类型报错。
  - orphan：用户代码（非 `in_std`）不能为外部类型（内建/std）实现外部 trait（`std::*` 或内建 trait 名单）；std 自身 impl 放行。
  - 关联类型默认值：`type Item = ...;`（可引用 `Self`），impl 省略绑定时 typeck 与 MIR 均回退默认值。
  - 标量 `&Self` 接收者：`&局部标量` 与标量 `&Self` 方法接收者装箱成 GC cell（`PtrSet` 写入、指针传参），`fn inc(x: &i32)` 与 `impl Show for i32 { fn show(self: &Self) }` 可编译运行。
- 测试：semantic `trait_coherence_orphan_and_overlap_rules`、`trait_assoc_type_defaults_and_duplicate_binding`；e2e `iter_adapters_map_filter_take_skip_enumerate_zip`、`option_and_result_convenience_methods`、`scalar_ref_self_receivers_and_assoc_type_defaults`；mir `scalar_references_lower_to_boxed_cells`（替换原拒绝标量引用的测试）。全量回归通过、无代码警告。

## dyn Trait 设计草案（P0 已实现，见文末 2027-01-01 记录）

目标：支持 `dyn Trait` 动态派发（`let s: &dyn Show = &p; s.show()`、`List<&dyn Show>` 等），保持「编译器最小原语、GC 非移动、单态化为默认路径」的原则。

1. **语法与 HIR**
   - `Type::DynTrait { path, args }`（`dyn Show`、`dyn Iterator<Item = i32>` 先只支持无泛型实参的 trait 路径，关联类型绑定作为后续扩展）。
   - `HirType::Dyn { trait_name }`；只允许出现在 `&dyn Trait` / `*mut dyn Trait` 位置（按值 `dyn Trait` 是 unsized，报错提示加 `&`）。
   - `Ty::Dyn { trait_name: String }`（`Type` 层新增 `Ty::Dyn`）；`&dyn Trait` = `Ty::Ref(Box::new(Ty::Dyn{..}))`。
2. **对象安全（object safety）检查**
   - trait 含关联类型且未绑定 → 拒绝 `dyn Trait`（提示「含关联类型的 trait 暂不支持 dyn」）；`Self: Sized` 约束方法 / 返回 `Self` 的方法 / 泛型方法 → 拒绝（报「trait `X` 非对象安全：方法 `m` 含泛型参数/返回 Self」）。
   - 首版只允许 `self: &Self` / `self: &mut Self` 接收者；`self: Self` 消耗接收者的方法不可用于 dyn。
3. **类型检查与强制转换（unsize）**
   - `&Concrete` → `&dyn Trait` 的隐式强制：在 `let` 注解、函数实参、返回值、结构体字段赋值处，若期望 `&dyn Trait` 而实际是 `&T` 且 `T: Trait` 已 impl，插入 `HirExprKind::DynCoerce { expr, trait_name }`。
   - 显式 `x as &dyn Trait` 走同一路径。
   - 方法调用：接收者类型为 `Ty::Ref(Ty::Dyn{tr})` 时按 trait 声明签名派发（`Self` 替换为 `dyn Trait`，关联类型若有绑定则用绑定）；不要求具体类型已知。
   - 泛型约束仍走静态单态化；`dyn Trait` 只用于需要运行时多态的边界（`List<&dyn Show>`、异构集合、跨模块插件接口）。
4. **表示与 MIR**
   - 胖指针：`&dyn Trait` 机器表示为 2 个 8 字节槽 `(data_ptr, vtable_ptr)`；MIR 新增 `MirTy::DynPtr`（16 字节，按值传递时用两个操作数或临时结构体承载）。首版简化：用 GC 分配的 16 字节 cell（`[data, vtable]`）作为 `&dyn Trait` 的单一指针表示，`MirTy::Ptr`，避免改调用约定的多返回值。
   - vtable：每个具体类型 × trait 的 impl 生成一张静态只读表（函数地址数组 + 可选 size/align/drop 槽），codegen 阶段发射到只读数据段；函数地址按 trait 方法声明顺序排列（`&Self` 方法统一 ABI：第一参数为 data 指针）。
   - `DynCoerce` 降级：分配 16 字节 cell 写入 `(data_ptr, &vtable_T_for_Trait)`；若源是标量（如 `i32`）先按标量 `&Self` 的规则装箱成 cell。
   - 动态调用：`DynCall { vtable_slot, args }` → 取 vtable 中第 i 个函数指针 → `CallIndirect`（参数 0 为 data 指针，其余按方法签名）。
   - 泛型函数体内 `T: Trait` 的调用仍是静态单态化，不生成 vtable；只有显式 `dyn` 才动态。
5. **GC 与生命周期**
   - 非移动 GC：vtable 指针是静态地址不参与扫描；data 指针指向 GC 堆对象，由 GC 内部指针保活（已有 `owner_of` 内部指针机制），无需 drop 槽（GC 统一回收）。
   - `&dyn Trait` 的 cell 自身由 GC 托管（`raw_alloc_traced`），避免悬垂。
6. **分阶段落地**
   - P0：`&dyn Trait` 单 trait、无关联类型、无泛型方法、`self: &Self` 方法；`DynCoerce` + vtable + `CallIndirect`；e2e 覆盖 `List<&dyn Show>` 遍历多态调用。
   - P1：`dyn Trait` 带关联类型绑定（`dyn Iterator<Item = i32>`）、`&mut dyn Trait`、跨模块 trait。
   - P2：多 trait object（`dyn A + B`）、`Box<dyn Trait>`（若引入 Box）、vtable 去重与代码体积优化。
7. **风险与备选**
   - 改动面：syntax AST/parser、typeck HIR/类型/推导/强制转换、MIR 表示/降级、codegen 只读数据与间接调用。预计与「闭包函数值」同量级或略大。
   - 备选方案（若不引入 vtable）：tagged enum 手工分派（用户层可行但样板多）或全局单态化 + 函数指针表（std 内 `enum DynShow { I32(i32), P(P) }`）；首版先做显式 vtable 方案，保持与 Rust 语义一致。


---

## 2026-12-25 续：`std::json` 真实实现（纯 Konlina）

- **`std/json.kon`**：递归下降解析 + 序列化
  - `pub enum Json { Null, Bool(bool), Num(i32), Str(String), Arr(Vec<Json>), Obj(Vec<(String, Json)>) }`（对象保序、允许重复键）。
  - `Json::parse(text)` / 自由函数 `parse`：整串必须恰好是一个值（允许前后空白）。
  - 支持：`null/true/false`、`i32` 整数（含 `-2147483648`、前导零/越界拒绝）、字符串（`\" \\ \/ \b \f \n \r \t` 与 `\uXXXX` 的 UTF-8 编码，拒绝代理对与 NUL）、数组、对象。
  - 方法：`is_null / as_bool / as_i32 / as_str / as_array / as_object / len / get(key) / at(i) / to_string`（紧凑序列化，按需转义）。
  - 错误统一为 `Error`（`std::error::new`），消息带 `at byte N` 位置。
- **`std/string.kon`**：新增 `from_i32(n: i32) -> String`（`i32::MIN` 正确）。
- **顺带修复的编译器/运行时 bug**：
  - `crates/codegen/src/lib.rs`：`MirConst::Int` 生成 i32 `iconst` 时负值按 u32 位模式零扩展（原来 `*v as i32 as i64` 符号扩展会被 Cranelift verifier 判越界）；`define_function` 失败时错误信息带函数名；`me()` 拼上 source 的 Debug 细节（Verifier 违例定位）。
  - 元组 GC 扫描：MIR 元组 `Alloc` 原来 kind=5 与运行时 `KIND_RAW` 撞号，GC 不扫描元组字段（`Vec<(String, Json)>` 在 `gc_collect` 后被回收损坏）；运行时新增 `KIND_TUPLE = 7`，MIR 元组改 kind=7。
  - `crates/mir/tests/lower_tests.rs`：`mir()` 辅助改用 `check_annotated`（std 里用了 `?`，需脱糖）；元组分配 kind 断言改 7。
- **已知缺口（其中前两条已在后续修复，见文末 2026-12-25 续）**：
  - ~~整数字面量固定按 i32，`let x: i64 = 10;` 不通过（std 内一律 `as i64`）；字面量 `2147483648` 会溢出成 i32 负数（JSON 里用 `2147483647 + 1`）。~~ → 已支持按期望类型定型（`let x: i64 = 10;`、`2147483648` 作为 i64 合法、越界报错；std 里的 `as i64` 保留兼容）。
  - ~~`Error::message()` 被字段 `message` 遮蔽，调用方需写 `e.message`。~~ → 已修（2026-12-26）：typeck 对 `Field` 形态被调在字段非函数类型时回退同名方法，字段访问仍取字段。
  - debug 构建下 `infer_inner` 单帧栈占用大（约 50KB），深嵌套函数（原 `parse_string` 的 else-if 链深度 38）会撑爆 2MB 测试线程栈；已拆 `parse_escape`/`parse_unicode_escape` 把最大深度降到 30（后续又把闭包/`let`/调用实参/结构体字面量分支拆出 `infer_inner`，缓解帧膨胀）。
  - JSON 暂不支持浮点/指数数字与 `\u` 代理对（明确报错）；`Json::Num` 为 `i32`。
- **测试**：e2e `std_json_parse_access_and_stringify`（含 `gc_collect` 后访问、转义、`\u`、`to_string` 往返）、`std_json_rejects_invalid_input`（17 种非法输入）、`tuple_fields_survive_gc`；更新 `stdlib_modules_compile_and_run` 与 `examples/std_demo.kon` 用 `j.to_string()`。全量 156 项通过。

## 2026-12-25 续：`std::hashmap` + `std::hash`（纯 Konlina）

- **`std/hash.kon`**：`pub trait Hash { fn hash(self: &Self) -> i32; }` + `i32/i64/bool/char/String` 实现（i32 用 i64 乘法取模混合、String 按字节多项式滚动哈希，结果非负）。
- **`std/hashmap.kon`**：开放寻址（线性探测 + 墓碑）泛型哈希表
  - `enum Slot<K, V> { Empty, Tomb, Full(K, V) }`；`pub struct HashMap<K, V> { slots: Vec<Slot<K, V>>, n, filled }`。
  - `impl<K: Eq + Hash, V> HashMap<K, V>`：`new/with_capacity/len/is_empty/capacity/grow/place/insert/get/contains_key/remove/clear/entries/keys/values`；负载 `(filled+1)*4 >= cap*3` 时 2 倍扩容重散列，`grow` 用 `saved_n` 恢复 `n`（`place` 会自增）；删除写墓碑、插入优先复用探测路径首个墓碑。
  - 桶下标对负哈希归一化 `((h % cap) + cap) % cap`（Konlina `%` 对负数左操作数返回负值；自定义 `Hash` 溢出为负也能安全存取）。
  - `impl<K: Eq + Hash, V> ToIter for HashMap<K, V>`（`Iter = VecIter<(K, V)>`，走 `entries()`），支持 `for (k, v) in map`。
  - `std/mod.kon` 注册 `pub mod hash; pub mod hashmap;`。
- **关于自定义结构体键**：`HashMap<K, V>` 内 `k == key` 在单态化后正确派发到 `P::eq`（此前 h5 探针失败实为探针 `P::hash` 的 i32 乘法溢出成负哈希，并非编译器缺口）；已加负哈希归一化与结构体键回归测试。
- **已知边界**：`Hash` 返回值约定非负（哈希表已容错负值）；无 `iter()`/迭代器适配器（`ToIter` 一次性导出 `Vec<(K,V)>`）；无 `entry` API / `HashMap` 的 `Clone`/`Eq`；`Eq` trait 需显式提供 `fn eq(self: &Self, other: Self) -> bool`（空 `impl Eq for P {}` 暂不支持）。
- **测试**：e2e `std_hashmap_basic_ops_grow_remove_and_iterate`、`std_hashmap_string_bool_char_and_struct_keys_survive_gc`；semantic `hashmap_generic_methods_typecheck`。全量 159 项通过。

## 2026-12-25 续：`std::ordmap`（插入顺序字典，IndexMap 语义）+ `std::ord`

- **`std/ordmap.kon`**：保持插入顺序的 `OrdMap<K, V>`（参考 Rust `indexmap::IndexMap`）
  - 结构：`items: Vec<(K, V)>` 按插入顺序保存条目；`index: HashMap<K, i32>` 记录键 → `items` 下标（复用 `std::hashmap`）。
  - `impl<K: Eq + Hash, V> OrdMap<K, V>`：`new/len/is_empty/get/contains_key/insert/remove/clear/first_key_value/last_key_value/entries/keys/values`；`insert` 键已存在时**原位覆盖**（位置不变）返回旧值，新键追加到末尾；`remove` 删除后左移并重建后缀下标（保持其余键相对顺序），再插入则追加到末尾；`entries/keys/values/for-in` 按插入顺序输出（`ToIter` → `VecIter<(K, V)>`）。
  - 平均 O(1) 查找/覆盖（内部哈希索引），`remove` 为 O(n) 移动 + 索引重建。
  - **`std/vec.kon`**：新增 `Vec::insert(i, v)`（越界等价 push）与 `Vec::remove(i) -> Option<T>`（OrdMap 删除/移位使用）。
  - `std/mod.kon` 注册 `pub mod ord; pub mod ordmap;`。
- **`std/ord.kon`**：保留通用比较抽象 `Ordering { Less, Equal, Greater }` + `pub trait Ord { fn cmp(self: &Self, other: Self) -> Ordering; }`（i32/i64/bool/char/String 实现）；不再被 OrdMap 使用。与 typeck 内建 trait 名 `Ord` 共存：未导入 `std::ord::Ord` 的 `impl Ord for Pt { fn lt }` 仍走内建运算符风格（o4 探针 + 原 e2e 通过）。
- **已知边界**：`remove` 需重建后缀索引（O(n)）；无 `swap_remove` / `range` / `entry` API；无 `Clone`/`Eq` 实现；键需 `Eq + Hash`（自定义键实现 `Hash::hash` 与 `Eq::eq`）。
- **测试**：e2e `std_ordmap_preserves_insertion_order_and_updates_in_place`（插入顺序/原位覆盖/删除保序/重插追加/for-in/clear）、`std_ordmap_string_keys_gc_and_bulk_remove_rebuilds_index`（String 键 GC 后存活 + 200 键删中间 50 个校验顺序与索引）、`std_ordmap_struct_keys_with_hash_eq_survive_gc`（自定义结构体键）；semantic `ordmap_generic_methods_typecheck`。全量 163 项通过。

## 2026-12-25 续：移除 `std::config`

- 按用户决定砍掉占位模块 `std::config`：删除 `std/config.kon`、`std/mod.kon` 去掉 `pub mod config;`；`examples/std_demo.kon` 与 `examples/tour.kon` 去除对 `std::config::load` 的引用（tour 的 `?.`/`??` 示例改为本地 `Option<Point>`），示例输出与 `--check` 仍通过。
- 至此 `std/` 无占位模块：`math/string/fs/json/bytes/vec/iter/hash/hashmap/ordmap/ord/option/result/error/gc/io` 全部真实实现；网络/时间/正则尚未开始。

## 2026-12-25 续：整数字面量按期望类型定型（双向检查）

- **typeck `crates/typeck/src/infer.rs`**：
  - `infer_inner(env, expr, expected: Option<&Ty>)` 增加期望类型参数；`infer_expect(env, expr, expected)` 供上下文传播（期望只作用于当前节点，不自动下渗到子表达式）。
  - 整数字面量按期望整数类型定型（`i8/i16/i32/i64/u8/u16/u32/u64`，带范围检查，越界报 `整数字面量 N 超出 T 的范围`）；无期望时仍默认 `i32`；浮点默认 `f64`、期望 `f32/f64` 时跟随。
  - 期望传播点：`let` 标注（含 let 的 body 延续）、函数返回（`check_function` / `return`）、调用实参（被调类型已具形时用形参类型）、调用结果先与期望合一（`Some(10)` / `id(10)` 等泛型构造器/函数）、闭包形参/体、`if`/`match` 分支、块尾表达式、结构体/具名变体字段、元组/数组（List/Vec）元素、一元取负（`-2147483648` 合法）、模式字面量、`??` 右侧、二元运算（算术期望下传首操作数；比较/算术/赋值用一侧类型定型另一侧，左侧为字面量时换序）、`as` 到数值类型时按目标类型定型字面量（`2654435761 as i64`）。
  - 帧瘦身：去掉 `Inferencer.expected` 字段，`infer`/`infer_expect` 直接调 `infer_inner`；闭包、`let`、调用实参、结构体字面量分支拆为 `infer_closure` / `infer_let` / `infer_call_args` / `infer_struct_lit` 辅助方法，恢复 debug 2MB 测试线程栈余量。
- **MIR/codegen 无需改动**：`MirConst::Int(i64)` 已存全值，codegen 按目标槽位 `MirTy` 落位（i64 走 I64）；同类型 `as` 直接透传。
- **测试**：semantic `integer_literals_follow_expected_type`；e2e `integer_literals_follow_expected_type_and_stay_64bit`（运行期验证 `2147483648`、`-2147483648`、`5000000000` 在 let/实参/字段/闭包/`as`/Option/赋值中不被截断）。全量 165 项通过。


## 2026-12-25 续：`std::bigint`（任意精度整数，纯 Konlina）

- **`std/bigint.kon`**：`BigInt { sign: i32, digits: Vec<i32> }`，小端 base `10^9`（零规范化为 `sign = 0`、空 digits，无前导零）；不可变值语义，所有运算返回新值、不修改输入。
  - 构造/解析：`BigInt::from_i32/from_i64`（`i64::MIN` 不取绝对值，按截断取余构造）、`BigInt::parse(String) -> Result<BigInt, Error>` / 自由函数 `parse`（可带 `+`/`-`、前导零，非法字符/空输入/无数字报错）。
  - 运算：`plus/minus/times/div_rem/pow`（快速幂，负指数返回 0）；`div_rem` 返回 `Option<DivRem>`（`quot`/`rem` 字段），截断向零、余数符号随被除数；除数为 0 时 `div_rem` 为 `None`、`/` `%` 运算符返回 0；幅值除法为逐位长除法 + 商位二分搜索（`div_digit`）。
  - 运算符/trait：`impl Num`（`add/sub/mul/div/rem` → `+ - * / %`）、`impl Eq`（`==/!=`）、`impl Ord`（`lt/le/gt/ge` → `< <= > >=`）、`impl Hash`（`HashMap<BigInt, V>` / `OrdMap` 键可用）；`abs/neg/cmp/is_zero/is_negative/is_positive/signum`。
  - 转换：`to_string`（按 9 位分组补零拼接）、`to_i64 -> Option<i64>`（含 `i64::MIN`/`i64::MAX` 边界，越界 `None`）。
  - `std/mod.kon` 注册 `pub mod bigint;`。
- **顺带修复**：`check_const` 把 `const` 标注类型作为初值期望类型（`const N: i64 = 10;` 不再把字面量默认成 i32 而报错）；MIR 侧暂不支持 `const` 引用，故 bigint 内用局部 `let base: i64 = 1000000000;` 而非模块 const。
- **栈深度**：把 `mul_mag`/`div_rem_mag`/`to_i64`/`parse` 拆出 `mul_add_row`/`div_digit`/`mag_to_i64_pos`/`mag_to_i64_neg`/`parse_digits`，避免块内语句链过深导致 debug 2MB 测试线程栈溢出（typeck 单元测试无需额外加栈即可通过）。
- **测试**：e2e `std_bigint_arithmetic_parse_and_to_string`（20!/50!/2^128、大数四则与 div_rem、负号截断除法、i64 边界与 to_i64、比较、解析错误、除零）、`std_bigint_hashmap_keys_gc_and_large_division`（`HashMap<BigInt,i32>` 键、GC 后 100! 与 10^60 除法、40! 反复运算 + GC）；semantic `bigint_operators_and_methods_typecheck`。随机 40 组 add/sub/mul/div/rem 与恒等式验证通过。全量 168 项通过。


## 2026-12-26：两个遗留 bug 修复（结构体字面量实参 + `Error::message()` 遮蔽）

- **结构体字面量实参（`crates/syntax/src/parser.rs`）**：`allow_struct_lit` 在 `if`/`while`/`match`/`for` 头部条件解析时置 false，但进入分隔上下文后没有恢复，导致 `match m.get(P { x: 1 }) { .. }` 报 `expected RParen, found LBrace`。按 Rust `NO_STRUCT_LITERAL` 的限制传播规则修复：
  - 新增 `parse_struct_expr()`（分隔上下文恢复 true 后解析表达式）用于括号组/元组、调用实参列表、数组字面量、索引表达式；
  - 新增 `with_struct_lit()`（保存/置 true/恢复）用于块体（`parse_block` 拆出 `parse_block_body`）、`match` 分支（拆出 `parse_match_arms`）、`if let`/`while let`/`for` 的 pattern 解析；
  - 顶层 `if P { .. } == x` 这类歧义形态仍被禁止（限制只沿非分隔符链传播）。
- **`Error::message()` 被字段遮蔽（`crates/typeck/src/infer.rs`）**：`lookup_field` 对 `Ty::App` 字段优先，`Call` 分支先 `infer(callee)` 得到字段类型 `String` 再与 `Fun` 合一 → 报错；而 MIR `lower_call` 早已是「字段存在且类型为 Fun 才走函数值调用，否则方法派发」。typeck 对齐：
  - 新增 `infer_field_callee`（`Call` 的 `Field` 形态被调）：先按字段/方法混合查一次，结果写入 callee 的 `expr_types`（供 MIR 判定 `is_field`）；字段类型不是函数值时用新增的 `lookup_method_only`（只查 impl 方法/trait 默认方法/内建方法/Ptr/泛型边界，不含字段）回退同名方法。
  - `infer_inner` 的 `Call` 分支只调用该方法，避免新增局部变量撑大 debug 栈帧（首次实现直接内联导致 MIR 测试栈溢出）。
- **测试**：parser `allows_struct_literals_inside_delimited_condition_contexts`；semantic `method_call_wins_over_non_function_field`；e2e `struct_literal_in_condition_call_args_and_error_message_method`（`HashMap<P,i32>` 的 `match m.get(P {..})`、`if m.contains_key(P {..})`、数组/索引、`if match ..`、`error("boom").message()` 与字段访问）。全量 171 项通过。


## 2026-12-26 续：主动找 bug —— 修复 6 个（穷尽性/递归枚举/while let/`??`/小整数 `as`）

- **穷尽性检查未归约投影（`crates/typeck/src/infer.rs`）**：`check_body_matches` 的 Match 分支在 `analyze_match` 前加 `let scrut_ty = self.normalize_ty(&scrut_ty);`；`for p in xs { match p { (a, b) => .. } }` 的 scrutinee 类型是 `__proj__Item(..)` 投影，未归约导致元组模式误报 non-exhaustive。
- **递归枚举穷尽性检查栈溢出（`crates/typeck/src/exhaust.rs`）**：`missing()` 开头若矩阵存在通配行，先走 `default_matrix` 再递归，避免对递归枚举（`enum N { Z, S(N) }`）逐构造子 specialize 无限展开。
- **`while let` 绑定不可见 / 脱糖错误（`crates/typeck/src/lower.rs`）**：改为先 `push_scope` → 降级 pattern/插绑定 → 降级 body → `pop_scope`，再脱糖为 `loop { match expr { pat => body, _ => break } }`（带通配兜底臂）；修复 `while let Some(v) = it.next() { .. v .. }` 报未绑定 `v`。
- **`??` 右结合（`crates/syntax/src/parser/precedence.rs`）**：`QuestionQuestion` 从 `bin(50, 51)` 改为 `bin(50, 50)`，`a ?? b ?? c` 解析为 `a ?? (b ?? c)`。
- **小整数 `as` 未截断（`crates/mir/src/lower.rs`）**：小整数类型（i8/i16/u8/u16）在 MIR 均映射 `MirTy::I32`，同 MirTy 的 `Cast` 原先直接透传；新增 `truncate_small_int(op, to_ty)`（u8/i8 掩码 `0xff`、u16/i16 掩码 `0xffff`，有符号再符号扩展），`Cast` 同 MirTy 分支与异 MirTy 转换后均调用；修复 `300 as u8` 输出 300（现为 44）。
- **`as` 字面量范围误报（`crates/typeck/src/infer.rs`）**：`Cast` 分支仅当整数字面量超出 i32 范围时才按目标类型定型（`5000000000 as i64`），范围内字面量（`200 as i8`、`-1 as u16`）按默认 i32 定型再由 `as` 截断，不再报「字面量超出范围」。
- **测试**：parser `coalesce_operator_is_right_associative`；semantic `exhaustiveness_handles_projected_scrutinee_and_recursive_enums`、`cast_literals_in_small_int_range_and_coalesce_right_assoc`；e2e `bugfixes_recursive_enum_while_let_coalesce_and_small_int_casts`。全量 175 项通过。
- **已发现未修（记录备查）**：
  - 元组字段访问 `t.0`：parser `parse_postfix` 在 `.` 后 `expect_ident()` 遇数字 token 报 `expected identifier, found Int`；typeck `lookup_field` 无 `Ty::Tuple` 分支；MIR `Field` 只支持 `Ty::App` 结构体字段。
  - `Vec<fn(..)>`：`mir_ty` 对 `Ty::Fun` 返回 `MirTy::Fn`，但指针算术只支持标量/指针/堆对象，`Vec::with_capacity` 的 `offset(1)` 报「指针算术暂不支持指向类型 Fun」。
  - 浮点 `%`：codegen 报「浮点数不支持运算 Rem」（未实现 fmod，也无诊断前置拦截）。
  - `5000000000 as u8` 仍报超出 u8 范围（>i32 字面量按目标定型后范围检查触发）。


## 2026-12-26 续：元组字段访问 `t.0` + `Vec<fn(..)>`

- **元组字段访问（三层补齐）**：
  - parser（`crates/syntax/src/parser.rs`）：新增 `parse_field_names()`，`.`/`?.` 后接受标识符或整数下标（`TokenKind::Int`）；`t.0.1` 被词法切成 `t` `.` `0.1`（Float），拆成两段下标 `["0","1"]` 依次构造嵌套 `Field`。
  - typeck（`crates/typeck/src/infer.rs::lookup_field`）：新增 `Ty::Tuple(elems)` 分支，数字字段名按 `usize` 下标取元素并 `normalize_ty`；非数字或越界返回 `InferError::BadField`（调用方显示 `no field ... on Tuple(...)`）。
  - MIR（`crates/mir/src/lower.rs`）：`ModuleCtx::tuple_field` 统一解析下标与越界错误；`HirExprKind::Field` 读、`field_chain` 写（含 `t.0 = x`、嵌套 `p.1.1 = x`、结构体内元组 `h.pair.1.0 = x`）、`lower_call` 的 `is_field` 判定（支持 `pair.0(args)` 调用元组里的函数值）均支持 `Ty::Tuple`，字段偏移与结构体一致 `16 + idx * 8`。
- **`Vec<fn(..)>`（`crates/mir/src/lower.rs`）**：`ptr_elem_size`/`ptr_load_info`/`ptr_store_info` 增加 `Ty::Fun(..)`：步长 8、加载/写入机器类型 `MirTy::Fn`（`cl_ty` 映射 I64，函数值本身是闭包环境指针，GC 保守扫描安全）。
- **测试**：parser `parses_tuple_index_field_access`；semantic `tuple_field_access_typechecks_and_rejects_out_of_range`；e2e `tuple_field_access_and_vec_of_fn_values`（元组读写/嵌套/引用/结构体嵌套/函数值字段调用；`Vec<fn(i32)->i32>` 含捕获闭包、push/grow/get/remove/pop 与 GC 后调用）。全量 178 项通过。
- **仍未修（次要）**：浮点 `%`（codegen 报「浮点数不支持运算 Rem」）；`5000000000 as u8` 仍报超出 u8 范围。


## 2026-12-26 续：浮点 `%` 与大整数字面量 `as` 小类型

- **浮点取余（`crates/runtime/src/lib.rs`、`crates/codegen/src/lib.rs`）**：运行时新增 `konlina_rt_fmod(a: f64, b: f64) -> f64`（Rust `a % b`，C fmod 语义：符号随被除数、除零 NaN）；codegen `RUNTIME_FNS` 注册该符号，`MirTy::F64` 的 `MirOp::Rem` 改为 `invoke("konlina_rt_fmod", [l, r])`（Cranelift 无浮点取余指令）。
- **`5000000000 as u8` 范围误报（`crates/typeck/src/infer.rs` Cast 分支）**：超出 i32 范围的整数字面量（含 `-5000000000` 这类一元取负形态）统一先按 `i64` 定型，再由 `as` 截断/转换；不再按目标类型定型，避免 `as u8` 时字面量被要求落在 u8 范围。范围内字面量（`200 as i8`、`-1 as u16`）仍按默认 i32 定型后截断。
- **测试**：semantic `float_remainder_and_large_int_literal_casts_typecheck`；e2e `float_remainder_and_large_int_literal_casts`（`7.5 % 2.0 = 1.5`、`-7.5 % 2.0 = -1.5`、`7.5 % -2.0 = 1.5`、`7.0 % 2.5 = 2`、`1.0 % 3.0 = 1`；`5000000000 as u8 = 0`、`5000000001 as u8 = 1`、`4294967361 as u8 = 65`、`as i64/i32/u32/f64`、`-5000000000 as i64`）。全量 180 项通过。
- **已知未修（记录）**：无符号 32 位宽化到 i64 仍走有符号扩展（`(3000000000 as u32) as i64` 得 `-1294967296`），根因是 MIR 把 u8/u16/u32 统一映射为 `MirTy::I32`、codegen 宽化统一 `sextend`，需要 MIR/codegen 跟踪无符号性才能修。


## 2026-12-26 续：`MirTy` 增加无符号类型（I8/I16/U8/U16/U32/U64）

- **`crates/mir/src/ir.rs`**：`MirTy` 新增 `I8/I16/U8/U16/U32/U64`（小整数与 I32/U32 机器层仍占 32 位槽，保留独立类型标记决定符号性）。
- **`crates/mir/src/lower.rs`**：
  - `con_mir_ty` 按真实类型映射（i8→I8、u8→U8、u16→U16、u32→U32、u64→U64 等）；`ptr_load_info`/`ptr_store_info` 返回对应无符号/有符号 `MirTy`（`*p` 解引用 u8 现在得到 U8，u32 指针为 U32）。
  - 删除 `truncate_small_int` 掩码补丁：`as` 转换在 `from_mir != to_mir` 时统一生成 `MirRvalue::Cast`，小整数截断/符号扩展与无符号宽化全部交给 codegen 按 `MirTy` 处理；新增 `is_scalar_mir` 替换原标量白名单。
  - `lower_print`：U8/U16/U32 走 `konlina_rt_print_u32`、U64 走 `konlina_rt_print_u64`。
- **`crates/codegen/src/lib.rs`**：
  - `cl_ty`：I8/I16/U8/U16/I32/U32/Char→I32、I64/U64→I64；新增 `is_unsigned_int`。
  - `binary`：无符号类型（U8/U16/U32/U64/Char）用 `udiv`/`urem`/无符号 `icmp`；小整数算术/一元取负结果按目标宽度规范化（u8/u16 掩码清零、i8/i16 符号扩展），`Char` 特判移除。
  - `cast`：按源符号性选择 `uextend`/`sextend`，窄化 `ireduce` 后按目标宽度规范化（`300 as u8=44`、`200 as i8=-56`）；转 `f64` 无符号用 `fcvt_from_uint`，浮点转整数无符号用 `fcvt_to_uint_sat`。
  - 新增 `normalize_int`；`RUNTIME_FNS` 注册 `konlina_rt_print_u32/u64`。
- **`crates/runtime/src/lib.rs`**：新增 `konlina_rt_print_u32` / `konlina_rt_print_u64`。
- **修复的旧限制**：`(3000000000 as u32) as i64` 现为 `3000000000`（此前 `-1294967296`）；`u32` 除法/取余/比较/打印/`as f64` 全部按无符号语义；`(0 as u32) - (1 as u32)` 打印 `4294967295`；`(0 as u64) - (1 as u64)` 打印 `18446744073709551615`；u8/i8 算术溢出按位宽回绕（`200u8+100u8=44`、`100i8+100i8=-56`）。
- **测试**：MIR `unsigned_types_are_tracked_in_mir`（Cast/Binary 的 MirTy 标记）；e2e `unsigned_integer_semantics`；原 `lowers_raw_pointer_alloc_deref_store_and_offset` 断言 `PtrSet.ty` 由 `I32` 改为 `U8`。全量 182 项通过。


## 2026-12-26 续：主动找 bug / 找特判（第二轮）

- **`crates/typeck/src/infer.rs`**：
  - `infer_binary`：`BinOp::BitAnd/BitOr` 不再硬编码 `Ty::int()`，改为 `unify(a, b)` + 两侧为整数类型（支持 `u8 & u8`、`i64 | i64` 等）；并加入 `is_arith` 参与期望类型传播。
  - `satisfies`：删除 `Ty::App` 的「`List` 或任意枚举名 → 元素全满足即满足」结构化兜底；改为查显式 `impl` 并**按实际类型实参校验 impl 的泛型约束**（新增 `impl_bounds_hold`，配合 `HirImpl/ImplInfo.generic_bounds`，修 `Option<无Eq类型> ==` 被类型检查放行、到 MIR 才报「不支持运算符 Eq」）。
  - `lookup_field`：已知 struct/enum 找不到字段、`Ty::Con` 找不到方法、`Ty::Ptr` 找不到方法不再返回 `fresh_ty()` 静默接受，改为 `InferError::BadField`（`Ty::Con` 分支同时补查 `trait_default_method`）。
  - `HirExprKind::Index`：先 `strip_refs` 基类型再合一（修 `&List<T>` 上的 `self[i]`，如 `impl<T: Eq> Eq for List<T>`）。
  - `Array` 字面量期望类型只认 `List`，删掉残留的 `Vec` / `*::Vec` 特判（`Vec<T>` 已是 std 结构体，数组字面量与之本就类型不匹配）。
  - `Match` / `If` 分支：无外部期望时，后续分支用前面已合并/已定型的类型作为期望类型，修 `match o { Some(v) => v / (2 as u32), None => 0 }`、`if c { u32值 } else { 0 }` 报 `u32 vs i32`；新增 `Ty::is_error()`。
- **`crates/typeck/src/hir.rs` / `lower.rs`**：`HirImpl` / `ImplInfo` 增加 `generic_bounds: Vec<(String, Vec<String>)>`，由 impl 泛型参数的 bounds 解析而来。
- **`crates/mir/src/lower.rs`**：`ptr_elem_size`/`ptr_load_info`/`ptr_store_info` 补 `"f32"`（此前 `f32 as i64` 生成的 `*self` 解引用报「暂不支持指向类型 f32」，也阻塞 `Hash for f32`）。
- **`std/`**：`option.kon` 增 `impl<T: Eq> Eq for Option<T>`；`result.kon` 增 `impl<T: Eq, E: Eq> Eq for Result<T, E>`；`vec.kon` 增 `impl<T: Eq> Eq for List<T>`（逐元素比较）；`hash.kon` 顶部 `use std::option::Option;` 并补 `Hash` for i8/i16/u8/u16/u32/u64/f32/f64/Option<T>/List<T>`。
- **测试**：semantic 新增 4 项（`bitwise_ops_require_matching_integer_types`、`unknown_field_and_method_on_known_types_are_errors`、`container_equality_respects_element_bounds`、`match_and_if_arm_literals_inherit_previous_arm_type`）；e2e 新增 2 项（`unsigned_containers_fields_enums_and_std_impls`、`match_and_if_branches_inherit_expected_type_from_prior_arm`）。全量 188 项通过。
- **保留的设计行为**：`List::len`、`f64/f32::sqrt`、`Ty::Ptr` 的 `offset/is_null` 内建；元组暂未实现 `Eq`（`satisfies` 对 `Ty::Tuple` 为 false，待定）。


## 2026-12-26 续：std::string 补全 + HashSet（HashMap/OrdMap 已有 ToIter）

- **`std/string.kon`**：新增 `String::substring/contains/starts_with/ends_with/trim/split/parse_i32/parse_i64` 与 `from_i64`（`i64::MIN` 正确处理）；`split` 保留空段，空分隔符返回单元素；`parse_*` 允许首尾空白与前导 `+`/`-`，溢出/非法返回 `None`。
- **`std/hashset.kon`（新）**：`HashSet<K>` 基于 `HashMap<K, ()>`，提供 `new/with_capacity/len/is_empty/insert/contains/remove/clear/keys/to_vec`，`insert`/`remove` 返回是否改变集合；`impl<K: Eq + Hash> ToIter for HashSet<K>`（`VecIter<K>`）；`std/mod.kon` 注册 `pub mod hashset;`。
- **核对**：`HashMap`/`OrdMap` 的 `impl ToIter` 早已存在（`VecIter<(K,V)>`，走 `entries()`），实测 `for (k,v) in hm`、`hm.to_iter().map(..).fold(..)`、`HashMap<i32,()>` 均正常，本轮补 e2e 回归覆盖。
- **测试**：e2e `std_string_methods_hashset_and_map_iterators`；全量 190 项通过。


## 2026-12-26 续：std::iter 补 filter_map

- **`std/iter.kon`**：`Iterator::filter_map<B>(self, f: fn(Self::Item) -> Option<B>) -> FilterMapIter<Self, B>`；新增 `FilterMapIter<I, Out>`（`Item = Out`，`next` 循环拉取内层直到 `f` 返回 `Some` 或内层耗尽）。
- **注意**：`split` 等返回 `Vec<T>`，链式适配器需先 `.to_iter()`（`Iterator` 方法接收的是迭代器自身）。
- **测试**：e2e `std_iter_filter_map`（闭包/函数值、与 map/filter/take 链式组合、全过滤、Vec 迭代、字符串 parse 过滤、for_each/count/last/fold）；全量 191 项通过。


## 2026-12-26 续：迭代器类型去 `Iter` 后缀（对齐 Rust 命名）

- `std/iter.kon`：适配器 `MapIter/FilterIter/FilterMapIter/TakeIter/SkipIter/EnumerateIter/ZipIter` → `Map/Filter/FilterMap/Take/Skip/Enumerate/Zip`；集合迭代器 `VecIter/ListIter` → `VecIntoIter/ListIntoIter`（Rust 叫 `IntoIter`，本模块 Vec/List 两个都要，前缀区分）。`std/hashmap.kon`/`hashset.kon`/`ordmap.kon` 同步改 `VecIntoIter`。
- `crates/typeck/src/lower.rs`：`is_builtin_type` 删掉残留占位名 `"Map"`（否则 std 里新结构体 `Map` 的构造被当内置类型报 arity 0）。
- 全量 191 项通过。


## 2026-12-27：元组 `==`/`!=`（结构化 Eq）+ String::join/repeat/replace

- **typeck**（`crates/typeck/src/infer.rs` `satisfies`）：`Ty::Tuple(elems)` 在 `Eq`/`PartialEq` 下按元素递归判断（`elems.iter().all(|e| self.satisfies(e, tr))`）；其余 trait（Hash/Ord/Clone/Debug）仍为 false。于是 `(i32, String) ==`、`Option<(i32,i32)> ==`、`List<(i32,i32)> ==`、`fn same<T: Eq>` 传元组、`()` 都通过；`(i32, 无Eq类型) ==` 在类型检查期报不满足 Eq。
- **MIR**（`crates/mir/src/lower.rs`）：`lower_binary` 在 Eq/Ne 且左值为 `Ty::Tuple` 时走 `lower_tuple_eq`——按槽位 `16 + i*8` 取出两侧元素，`lower_value_eq` 递归比较（标量 `MirBinOp::Eq`、String 调 `String::equals`、元组递归、其余复合类型（Option/List/Vec/struct/enum）调 `try_operator_overload` 的 `eq` 方法），首个不等即短路（res 初始 true，fail 块置 false）；`!=` 最后取反；空元组恒等。
- **std/string.kon**：
  - `String::repeat(n)`（`n <= 0` 或空串返回空串）；
  - `String::replace(pat, rep)`（非重叠替换，两遍扫描按最终长度一次分配；`pat` 为空串时在每个字节边界插入 `rep`，与 Rust 一致）；
  - `impl Vec<String> { pub fn join(self: &Vec<String>, sep: String) -> String }`（空列表返回空串，单遍按总长分配）；
  - 新增私有辅助 `match_at`（`buf[i..i+pn] == pat`）与 `copy_into`；顺带把 `contains`/`split` 里重复的内层匹配循环改为调用 `match_at`（代码更短、嵌套更浅；原先 `replace` 内联两层嵌套 while 时在 debug 2MB 测试线程栈上触发 MIR 降级栈溢出，重构后恢复）。
- **测试**：semantic 新增 `tuple_equality_is_structural_and_respects_element_bounds`；e2e 新增 `tuple_structural_equality`、`std_string_repeat_replace_and_vec_join`。全量 194 项通过。
- **限制**：元组暂不支持 `Hash`/`Ord`（`HashMap<(i32,i32), _>` 仍不行）；`join` 仅对 `Vec<String>`（特化 impl），`List<String>` 尚未提供。


## 2026-12-27 续：排查并修复「两层嵌套 while 干崩编译器」（`Let` 链递归 → 栈溢出）

- **根因**：`typeck/src/lower.rs` 的 `lower_block` 把块内语句从右到左包成**右嵌套的 `HirExprKind::Let { value, body }` 链**（每条语句一层）。各阶段遍历 `Let` 时直接递归 `body`，于是栈深度随函数语句数线性增长：
  - typeck：`infer_let` → `infer_expect` → `infer_inner`（debug 构建下每层实测约 **80KB** 栈，2MB 测试线程 ~25 条语句即溢出）；`check_body_matches`、`annotate_expr`、`desugar::rewrite`。
  - MIR：`lower_expr` 的 `Let` 分支，以及 `scan_boxed_in`/`collect_written_binds`/`collect_free_binds`/`collect_borrowed`；另外 `ModuleCtx::new` 把**每个函数整棵 HIR `clone()`**（`HirFunction: Clone` 经 `Box` 递归），也是按语句数递归（约 1KB/层）。
  - 正式 `konlinac` 管线用 64MB 大栈线程 `run_on_big_stack` 编译，掩盖了问题；直接调 `lower_module`/`check_annotated` 的测试线程（默认 2MB）就炸。`replace` 内联两层 `while` 只是语句数多，并非 while 嵌套本身。
- **修复**（全部改为沿 `Let` 链迭代，栈深度与语句数无关）：
  - `crates/typeck/src/infer.rs`：`infer_let` 改为 `loop` 逐条处理 `Let`（累积替换 `total`，尾表达式 `infer_expect`）；`check_body_matches` 的 `Let` 臂迭代。
  - `crates/typeck/src/annotate.rs`：`annotate_expr` 的 `Let` 臂迭代（`cur: &mut HirExpr` 沿链走）。
  - `crates/typeck/src/desugar.rs`：`rewrite` 的 `Let` 臂迭代收集链、自底向上重建（新增 `take_let` 辅助）。
  - `crates/mir/src/lower.rs`：`lower_expr` 的 `Let` 臂迭代；`scan_boxed_in`/`collect_written_binds`/`collect_free_binds`/`collect_borrowed` 的 `Let` 臂迭代（bound 集合在链尾统一恢复）；`ModuleCtx.functions` 改存 `&'a HirFunction`（`ModuleCtx::new(hir: &'a HirProgram, ..)`），不再克隆整棵 HIR。
- **验证**：2MB 栈探针（无 std）N=40/160/320/1000/1500/3000/6000 条语句全阶段通过（原先 N=25 即溢出）；用原始内联嵌套 while 版 `std/string.kon` 在 2MB 栈下编译通过。新增回归测试 `crates/mir/tests/lower_tests.rs::long_function_with_nested_while_compiles_on_small_stack`（200 条赋值 + `while` 内 `if` 内 `while`，显式 2MB 线程）。全量 **195 项**通过。
- **观察（未改）**：推导仍为 O(n²)（每条语句 `apply_env` 遍历环境），N=6000 约 74s；真要大函数再优化。


## 2026-12-27 续：类型推导 O(n²) → O(n)（实测 3000 条语句 12s → 0.30s）

- **真正的热点**（不是 `infer_let` 的环境推进，而是**每个 AST 节点**都克隆整表环境）：
  - `infer_binary` 每层二元运算都 `let envf = apply_env(env, &sf)`；`Call`/`If`/`Block`/`Tuple`/`Array`/`Index`/`Match` 同理。`apply_env` 即使替换为空也整表克隆 `HashMap<u32, Scheme>`（O(env)），而 `x + i` 每条语句有 2~3 层二元运算 → O(n²)。
  - `Env` 改为 `Rc<HashMap<u32, Scheme>>`：`apply_env` 空替换 O(1) 引用计数克隆；非空替换派生新表。写环境处改 `Rc::make_mut(&mut env).insert(...)`。
  - `infer_let`：只维护 `live: Vec<u32>`（方案含 `TyVar` 的绑定）并在替换时只改写它们（`apply_env_live`），单态绑定不再逐条扫描；新绑定 `value_ty.ftv().is_empty()` 时直接 `Scheme::mono` 并跳过 `live`。
  - `Scheme::generalize`：`ty.ftv()` 为空直接返回 mono，不再 `env_ftv(env)` 全环境扫描。
  - `compose`：任一为空直接返回另一个的克隆；`infer_let` 里 `total` 改为原地并入 `s_step`（按旧 total 展开后 insert），不再每条语句克隆累计替换。
- **实测**（debug，2MB 栈探针，无 std）：N=3000 12.0s→0.30s；N=6000 44.7s→0.59s；N=12000 204s→1.30s；N=24000 2.51s（线性）。全量 195 项通过。


## 2026-12-27 续：`std::regex` 正则引擎 + `std::iter` 补 find/find_map/position/step_by/cycle

- **`std/regex.kon`（新，纯 Konlina 实现）**：
  - 字节语义（ASCII），节点池 + 回溯式 VM（`Inst` 除 `Split`/`Match` 外都显式带 `next`，因为编译器按 continuation 逆序发射；`sp_pc`/`sp_pos` 显式回溯栈；步数上限 `2000000 + (n+1)*(plen+1)*8` 防病态回溯）。
  - 语法：字面量、`.`（不匹配 `\n`）、`^`/`$`（文本首尾）、`[...]`（范围、`[^...]`、类内 `\d\D\w\W\s\S` 与转义）、`(...)` 分组（不捕获）、`|`、贪婪 `*` `+` `?`、转义 `\n\t\r\f\v` 与标点。
  - API：`Regex::new(String) -> Result<Regex, Error>`、`find`/`find_from`（返回 `Option<(i32,i32)>` 字节区间）、`is_match`、`replace_first`、`replace_all`（空匹配跳过 `e+1`）、`split`（忽略空匹配）；自由函数 `is_match(pattern, text)`。错误：`unclosed group`/`unclosed character class`/`quantifier has nothing to repeat`/`unmatched ')'`/`trailing backslash`/`unknown escape sequence`/`invalid character class range` 等。
  - **限制**：不支持 `{m,n}`、非贪婪 `*?`、捕获组/反向引用、Unicode（按字节）。
  - `std/mod.kon` 登记 `pub mod regex;`。
- **`std/iter.kon`**：
  - `Iterator` 新增 `find`、`find_map<B>`、`position`（下标从 0，短路）、`step_by(self, step) -> StepBy<Self>`（`step <= 1` 视为 1）+ `StepBy<I>`。
  - `cycle`：新增 `trait Cycleable: Iterator { fn restart_clone(self: &Self) -> Self; fn cycle(self: Self) -> Cycle<Self> }` + `Cycle<I>`；为 `Range`/`RangeInclusive`/`VecIntoIter`/`ListIntoIter`/`StringBytes` 实现 `Cycleable` 与 `Clone`。**原因**：parser 不支持 trait 方法级 `where Self: Clone`；结构体方法内 `saved: self` 值复制共享同一对象（`self.inner = self.saved` 会写穿），必须 `restart_clone` 造独立副本。链式适配器（`Map`/`Filter` 等）暂不支持 `cycle`。`any`/`all` 原已存在。
- **顺带修编译器 bug**：用户根模块/项名与模式绑定同名（如 `mod m` + std 的 `find_map` 里 `Some(m)`）导致 `unbound name m`。
  - `crates/typeck/src/lower.rs` `lower_pattern`：`PatternKind::Binding` 只有解析到真正变体路径（`Found` 非 Module 且 canonical ≥ 2 段，如 `use Color::Red;` 的 `Red`）才按单元变体处理。
  - `crates/syntax/src/module.rs` `resolve_path`：`std` 内部不再回退到根模块（只允许 `std::...` 回退），用户根部同名项不泄漏进标准库。
- **测试**：e2e 新增 `std_regex_is_match_find_replace_split`、`std_iter_find_position_step_cycle`、`pattern_binding_not_shadowed_by_module_or_item_name`；全量 **198 项**通过。


## 2026-12-27 续：`String::chars`（`Chars`，`Item = char`）与 `String::index_of`

- 澄清：`char` **早已是完整内置类型**（`i32/i64/f64/bool/char/Unit`）：字面量 `'a'`/`'\n'`/`'\u{1F600}'`、`char as i32`/`i32 as char`、`==`/`<`、`match` 字面量模式、`print`、`Vec<char>`、`Option<char>`、`Hash`/`Ord` impl 均可用（本轮实测确认，无需新增）。
- `std/string.kon`：
  - 新增 `pub struct Chars { s: String, idx: i32 }` + `impl Iterator for Chars { type Item = char; }`：按 UTF-8 首字节判长解码（1/2/3/4 字节），非法/截断字节按单字节码点前进防死循环；实现 `Clone`、`Cycleable`（支持 `cycle`）、`ToIter`（支持 `for c in s.chars()`）。
  - 新增 `String::chars(self: &String) -> Chars`（复制一份字节块持有）。
  - 新增 `String::index_of(self: &String, needle: String) -> Option<i32>`：返回字节偏移（空串 `Some(0)`、未找到 `None`），复用 `match_at`。
  - `std/string.kon` 新增 `use std::iter::{Cycleable, Iterator, ToIter};`（iter 不依赖 string，无环）。
- **测试**：e2e 新增 `std_string_chars_iterator_and_index_of`（ASCII/UTF-8 多字节/码点值/for-in/cycle/index_of 边界）；全量 **199 项**通过。

## 2026-12-31 方法级 `where Self: Clone` 与 Rust 风格 `Iterator::cycle`

- **parser/AST**：`TraitMethod` 新增 `self_bounds: Vec<Type>`；`parse_trait_item` 在方法签名后调用 `parse_method_where_clause`：`Self: A + B` 收进 `self_bounds`，其余泛型参数约束并入对应 `GenericParam.bounds`（`T: Clone` 等）。
- **HIR/lower**：`HirTraitMethod`/`HirFunction` 新增 `self_bounds: Vec<String>`（trait 名）；合成默认方法（`impl` 目标 `target::method`）携带 `tm.self_bounds`。
- **typeck**：
  - `fn_self_bounds`/`TraitMethodInfo.self_bounds`：方法调用时接收者必须满足方法级约束；不满足时返回清晰错误 `method `cycle` requires `Self: Clone``（`bounds_method` 遍历完所有候选后才报错，`impl_method_callable` 同理）。
  - 合成默认方法检查：不满足 `self_bounds` 且无任何可能满足的实例化（具体类型不满足，或泛型目标类型名完全没有该 trait 的 impl）时跳过函数体并记入 `skipped_fns`（MIR 跳过生成）；泛型目标若类型名存在该 trait 的 impl（如 `impl<I: Clone> Clone for Map`）则继续检查。
- **MIR**：`lower_module` 跳过 `checked.skipped_fns` 中的非泛型函数。
- **std/iter.kon**：删除 `Cycleable` trait；`Iterator::cycle(self: Self) -> Cycle<Self> where Self: Clone` 改为 Rust 写法（`let saved = self.clone()`）；`impl<I: Iterator + Clone> Iterator for Cycle<I>`；为 `Map`/`Filter`/`FilterMap`/`Take`/`Skip`/`Enumerate`/`Zip`/`StepBy`/`Cycle` 实现 `Clone`（内部迭代器 `Clone` 即可），链式适配器现在也能 `.cycle()`。
- **std/string.kon**：`Chars` 移除 `Cycleable`，保留 `Clone`。
- **测试**：e2e 新增 `std_iter_cycle_clone_bound_and_chaining`（`map/filter/enumerate/chars` 链式 cycle 输出 + 泛型/具体类型缺 `Clone` 约束报错）；全量 **200 项**通过。


## 2027-01-01 dyn Trait P0（`&dyn Trait` 动态派发）

- **语法/AST**：`Type::DynTrait { path, span }`；parser `parse_type` 识别 `dyn` + 路径（`dyn Trait` / `dyn a::Trait`），带泛型实参报「`dyn Trait` 暂不支持泛型实参」。
- **HIR/lower**：`HType::Dyn { trait_name }`；`LowerCtx::resolve_trait_path` 解析 trait 规范名（拆自 `resolve_trait_name`）。
- **typeck**：
  - `Ty::Dyn { trait_name }`；`unify` 同名 `dyn` 合一；`satisfies` 对 `Ty::Dyn` 走 `trait_implies`（`&dyn Show` 满足 `Show` 及其超 trait）；`satisfies_cmp` 为 false；`resolve_hty` 支持 `HType::Dyn`。
  - `Inferencer::dyn_coerces: HashMap<ExprId, (Ty, String)>` + `CheckedProgram.dyn_coerces`：`infer_expect` 收尾调用 `try_dyn_coerce`，期望 `&dyn Trait`、实际 `&Concrete` 且 `satisfies(Concrete, Trait)` 时记录强制并把表达式类型改成 `&dyn Trait`（`let` 注解、实参、返回值、字段、数组/元组元素、`as` 都走 `infer_expect` 同一路径）；函数末尾把 `dyn_coerces` 中的具体类型随 `total` 替换归一（泛型函数单态化）。
  - 显式 `x as &dyn Trait` 在 `Cast` 分支走同一路径，非 `&具体类型` 报「`as` 转换为 `&dyn Trait` 需要 `&具体类型` 表达式」。
  - 强制失败报错：未实现报「类型 `T` 未实现 trait `X`，无法转换为 `&dyn X`」；嵌套引用 `&&T` 明确拒绝。
  - 对象安全：`check_dyn_safe` / `check_dyn_trait_methods`（trait 含泛型参数/关联类型、方法含泛型参数/`where Self:` 约束/接收者非 `self: &Self`/参数或返回含 `Self` 均拒绝，沿超 trait 递归）；`check_dyn_annotations` 在 `check_program` 开头扫描所有类型注解里的 `dyn`（即使未发生强制也校验）。内建 trait（`Clone`/`Eq` 等）不能作 `dyn`（`dyn Clone` 报错）。
  - 方法解析：`lookup_field`/`lookup_method_only` 对剥离引用后的 `Ty::Dyn { trait_name }` 走 `bounds_method(&bare, &[tr], name, span)`，按 trait 声明签名（含超 trait）解析，`Self` 映射为 `Ty::Dyn`。
- **MIR**：
  - `MirModule.vtables: Vec<MirVtable { name, funcs }>`；`MirRvalue::VtableAddr { vtable }`。
  - 降级 `DynCoerce`（按 `checked.dyn_coerces` 命中）：`raw_alloc_traced(16)` 分配 cell，槽 0 = data 指针（复合类型直接用对象指针；标量先 `box_value` 装箱），槽 1 = `VtableAddr`（vtable 符号 `konlina_vtable_<trait>__<mangled_ty>`）。
  - 动态调用：`lower_method_call` 识别接收者剥引用为 `Ty::Dyn` → 查 vtable 槽位（trait 方法声明顺序，含超 trait）→ 取 cell 的 vtable 指针、`PtrOffset` + `Load` 得函数地址 → `CallIndirect(code, [data, args...])`（首参为 data 指针，与 impl 方法 `&Self` 首参 ABI 一致）。
  - vtable 按需生成（`ModuleCtx.vtables`，只对实际用到的 `(具体类型, trait)` 生成），`funcs` 为 `target::method`（含泛型单态化实例名）。
- **codegen**：`module.vtables` 发射只读数据段（`declare_data(Local, readonly)` + `define(vec![0u8; n*8])` + `declare_func_in_data` / `write_function_addr(i*8)` + `set_align(8)`；不用 `define_zeroinit`，避免带重定位的数据落进 BSS）；`VtableAddr` 用 `symbol_value` 取地址。
- **测试**：e2e 新增 `dyn_trait_polymorphic_dispatch_and_coercion`（超 trait 方法 + 默认方法 + 多参方法；`&P/&Q/&i32` 强制；函数参数/返回值/`Vec<&dyn Show>` 异构集合遍历/`as` 强制/`let` 强制；泛型函数体内强制生成单态化 vtable；GC `collect` 后 dyn 值与 data 存活；7 个报错用例：含关联类型、泛型方法、返回 `Self`、`self: Self` 接收者、未实现 trait、`p as &dyn` 非引用、内建 trait）。全量 **201 项**（e2e 74 + semantic 44 + infer 20 + lower 18 + parser 19 + lexer 9 + module 8 + gc 5 + bytes 3 + doc 1）通过。
- **限制（P0）**：仅 `&dyn Trait`（无 `&mut dyn`、无按值 `dyn Trait`）；无关联类型绑定与泛型方法；vtable 仅含 trait 与超 trait 声明的方法；不支持 `&&T` 强制；对象安全校验按 HIR 形态判断接收者必须是 `self: &Self`。


## 2027-01-02 dyn Trait：关联类型绑定（`dyn Iterator<Item = i32>`）与 `Sized` 排除

- **前提确认**：引用语义默认可变（`&T` 共享可变，`&mut` 类型位置容忍为 `&T`）；实测 `&dyn Trait` 上 `self: &Self` 方法直接改写对象字段已可用（`self.n = self.n + 1`），无需新增 `&mut dyn`。
- **语法/AST**：`Type::DynTrait { path, bindings: Vec<(String, Type)>, span }`；parser 解析 `dyn Trait<Item = i32, ...>`（允许尾逗号；`<T>` 形式报「`dyn Trait` 的泛型实参需写成 `关联类型 = 类型`」）。
- **HIR**：`HType::Dyn { trait_name, bindings: Vec<(String, HType)> }`；`lower_type` 降级绑定并解析 trait 路径。
- **Ty**：`Ty::Dyn { trait_name, bindings: Vec<(String, Ty)> }`；`ftv_into`/`apply`/`apply_deep` 递归绑定；`unify` 对同名 `dyn` 按绑定名配对合一。
- **typeck**：
  - `check_dyn_binding_names`：trait 存在、无泛型参数；绑定名必须是 trait（含超 trait）声明的关联类型；无重复；声明了关联类型且既无绑定也无默认值 → 报「`dyn X` 缺少关联类型绑定 `Item = ...`」。
  - `check_dyn_safe_ht` / `check_dyn_safe_ty`：绑定类型不得含 `Self`；关联类型声明了约束（`type Item: Clone`）且绑定类型完全具体时校验 `satisfies`；随后做对象安全方法检查（沿超 trait 递归）。
  - `try_dyn_coerce`：强制到 `&dyn Trait<Item = ...>` 时按 trait 过滤查找 impl 关联类型（`lookup_assoc_for_trait`，含超 trait impl 与 trait 默认值），与绑定/默认绑定逐一 `unify` 比对，不一致报「类型 `A` 实现 trait `P` 的关联类型 `Out` 为 `i32`，与 `dyn P<Out = String>` 不符」；泛型/未定类型跳过比对。
  - `lookup_assoc_type` 支持 `Ty::Dyn`：投影 `__proj__Item(dyn ...)` 归约为绑定类型，未绑定回退 trait 默认值；`bounds_method` 返回的方法参数/返回类型做 `normalize_ty`，使 `next(&dyn Iterator<Item = i32>) -> Option<i32>` 直接得到具体类型。
  - `Sized` 约束：`satisfies(ty, "Sized")` 对 `dyn Trait` 为 false、其余（含泛型参数）为 true；`check_dyn_trait_methods` 跳过 `where Self: Sized` 方法（不要求对象安全、不进 vtable）；dyn 上调用被 `bounds_method` 拒绝并报 `method `map` requires `Self: Sized``。
- **MIR**：
  - （顺带）`check_function` 的 `could_satisfy` 启发式把 `Sized` 视为恒满足（否则 `Map::cycle` 等合成默认方法被误跳过，MIR 报「绑定缺少类型标注」）；`std_iter_cycle_clone_bound_and_chaining` 的报错断言改为前缀 `requires `Self: Clone`（现消息为 `Clone + Sized`）。
  - `resolve_htype`/`resolve_projections`/`subst_rigid`/`mangle_ty` 处理 `Ty::Dyn` 的绑定（符号含 `__Item_i32` 等后缀）；`lookup_assoc` 支持 `Ty::Dyn`（绑定优先、回退 trait 默认值）。
  - `collect_dyn_slots` 跳过 `where Self: Sized` 方法（与 typeck 的 vtable 槽位一致）；`lower_dyn_call` 将 `Self` 绑定为带绑定的 dyn 类型并归约投影，`next()` 的返回类型变为 `Option<i32>`。
- **std/iter.kon**：`Iterator` 的按值适配器方法（`map`/`filter`/`filter_map`/`step_by`/`take`/`skip`/`enumerate`/`zip`）、`cycle`（`Self: Clone + Sized`）、泛型方法 `fold`/`find_map` 加上 `where Self: Sized`，使 `Iterator` 对象安全（`dyn Iterator<Item = i32>` 可用，vtable 只含 `next`/`count`/`last`/`for_each`/`any`/`all`/`find`/`position`/`collect`）。
- **测试**：e2e 新增 `dyn_trait_assoc_type_bindings_and_mutable_receivers`（自定义 `type Out` 绑定 i32/String、`dyn Iterator<Item = i32>` 的 range/map/Vec 迭代器、`Vec<&dyn Iterator<Item = i32>>` 异构遍历、`&dyn Counter` 与 `&mut dyn Counter` 改写对象、超 trait 关联类型 `dyn Sub<Item = i32>`、trait 默认绑定 `dyn Def`、泛型函数体内强制；5 个报错用例：缺绑定、绑定不符、未知绑定名、`Map<_, String>` 绑 `Item = i32` 不符、dyn 上调用 `map` 需 `Self: Sized`）；更新 `dyn_err_assoc` 断言为「缺少关联类型绑定」。全量 **202 项**通过。
- **限制**：`dyn` 仍只支持 `&dyn Trait`；不支持多 trait object `dyn A + B`、`where Self: X`（非 Sized）方法的 vtable 槽；绑定类型含泛型参数时一致性比对延迟跳过。
