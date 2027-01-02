# Konlina trait 机制修复清单

> 基于 2026-12-22 实测盘点。基线 129 项测试，修复后 133 项全过。
> 本机跑测试用 `RUSTFLAGS="-C linker=F:/softhdd/pl/konlina/target/lldshim/lld-link.exe"` 绕过 MSVC link.exe I/O 错误。

## P0 正确性/核心能力

- [x] **F1 Self 替换丢泛型实参 / 不认内建类型**
  - 根因：`typeck/src/infer.rs` 里 `check_method_conformance` / `trait_default_method` 把 `Self` 写成 `Ty::App(target, [])`，与带实参的 `App("Wrap",[P])` 元数不一致；内建类型是 `Ty::Con`。
  - 修复：`ImplInfo` 保留 impl 泛型列表；新增 `impl_self_ty`（内建 `Ty::Con`，具名 `Ty::App(target, fresh vars)`）；`lower.rs` 中 `Self` 展开为目标类型并带上 impl 泛型实参（`impl<T> Wrap<T>` 里的 `Self` 是 `Wrap<T>`）。
  - 验收：泛型 trait impl（`impl<T: Show> Show for Wrap<T>`）、泛型固有 impl 的 `&Self` 接收者、`impl Clone for String/i32` 均可编译运行。

- [x] **F2 默认方法没有代码生成**
  - 修复：`lower_program` 预收集所有模块的 trait AST 定义（`collect_trait_defs`）；lower impl 时为未覆盖的默认方法合成 `Target::method` 函数（`Self` 替换为 impl 目标，impl 泛型并入方法泛型），加入 `HirImpl.methods` 与函数项。
  - 验收：默认方法直接调用、经 `T: Greet` 边界调用、默认方法内部调用必需方法均运行正确；覆盖默认方法仍优先。

- [x] **F3 `&复合类型` 解引用段错误 + match 不自动解引用**
  - 修复：MIR `UnOp::Deref` 对 `&复合类型` 降级为恒等（不再按对象头 8 字节加载）；typeck `match` 对 `&T` scrutinee 自动解引用一层（`match self` 可直接匹配 `&E`）。
  - 验收：`match *self`、`match self`、`let q = *p` 均运行正确。

## P1 语义完整性

- [x] **F4 关联类型投影进 MIR**
  - 修复：typeck `resolve_hty` 把泛型参数上的投影 `T::Item` 编码为 `App("__proj__Item", [T])`，函数末尾 `normalize_ty` 按 impl 关联类型绑定归约；MIR `resolve_projections` 在单态化时按 `f.generics/bounds` 解析 `__proj__` 与旧的 `T::Item` 形式（含 impl 泛型实参替换）。
  - 验收：`fn get<T: It>(x: &T) -> T::Item { x.next() }` 编译运行输出 8。

- [x] **F5 trait 方法级泛型**
  - 根因：MIR `Cast` 用 `resolve_htype` + 空泛型环境解析 `as U`，得到 `App("U")`；改为直接使用类型检查回填的表达式类型（已含 Rigid 替换）。
  - 验收：`trait Conv { fn conv<U>(self: &Self) -> U; }` 通过返回类型反推 `U` 可运行。

- [x] **F6 重复 impl / 方法名冲突检查**
  - 修复：`validate_declarations` 在 typeck 阶段检查重复 `impl Trait for T` 与同目标方法重名（含固有 vs trait），带 span 报错；不再拖到 codegen 撞符号。
  - 验收：`重复实现 trait` / `类型 P 上重复定义方法` 在 `--check` 即报错。

- [x] **F7 运算符 trait 接后端**
  - 约定：用户类型运算符分派到 impl 方法——算术 `add/sub/mul/div/rem`（返回 Self），相等 `eq/ne`（返回 bool，`!=` 可只实现 `eq` 后取反），排序 `lt/le/gt/ge`（返回 bool）；支持泛型函数内经 `T: Ord/Num/Eq` 单态化后派发。
  - 验收：`impl Eq/Ord/Num for Pt` 的 `==`/`!=`/`<`/`+` 及 `fn less<T: Ord>` 均运行正确。

## P2 后续（本轮只记录）

- [ ] 标量类型的 `&Self` trait 方法：`impl T for i32 { fn f(self: &Self) }` 的 `&i32` 在 MIR 仍是 I64 槽，调用点传 I32 会触发 Cranelift verifier 错误；需补标量引用表示（或约定标量 trait 方法用 `self: Self` 按值接收者）。
- [ ] trait object：`dyn Trait` 语法、`Ty::Dyn`、vtable 与动态派发（改动大，单独立项）。
- [ ] overlap / orphan 完整一致性规则。
- [x] 默认方法签名/体中的 `Self::Item` 展开：`typeck/lower.rs` 在 impl 内记录 `self_assoc_types`，`lower_type` 直接把 `Self::Item` 替换为该 impl 的关联类型绑定；`std::iter` 的默认方法（`any`/`all`/`fold` 等）已大量使用。
- [ ] 关联类型默认值（trait 侧 `type Item = ...;` 的默认绑定）尚未支持，impl 必须显式写 `type Item`。

## 测试补强

- [x] **F8 补 trait 的 e2e / 语义回归测试**
  - `semantic_tests::trait_impl_consistency_and_generic_self`（重复 impl/重名、泛型 trait impl + 默认方法、内建类型 impl）
  - `e2e::trait_default_methods_generic_impls_and_builtin_impls`
  - `e2e::trait_method_generics_assoc_projection_and_operator_overloading`
  - `e2e::trait_ref_receiver_deref_and_match_auto_deref`
  - 更新 `infer_tests::infers_len_method_on_list_and_string`（去掉与 std 重复的 `impl String { len }`，改由 std 提供）
  - 全量：`cargo test --workspace --offline` 133 项全过，`cargo check --workspace --all-targets` 无警告。

## 修复顺序

F1 → F2 → F3 → F4 → F5 → F6 → F7 → F8，已完成。

## 2026-12-22 续：`std::iter` 落地（for-in 前置）

- 新增 `std/iter.kon` 并在 `std/mod.kon` 注册 `pub mod iter;`：
  - `pub trait ToIter { type Iter; fn to_iter(self: Self) -> Self::Iter; }`：把可迭代对象转换成迭代器；`for-in` 降级基于 `expr.to_iter()`。
  - `pub trait Iterator { type Item; fn next(self: &Self) -> Option<Self::Item>; ... }`，默认方法 `count` / `last` / `for_each` / `any` / `all` / `fold`（含方法级泛型 `fold<B>`）。
  - `ToIter` / `Iterator` 实现全部在 std（编译器没有加任何迭代器内建类型/方法）：`Vec<T>` → `VecIter<T>`、`Range` / `RangeInclusive`（自身即迭代器）、`List<T>` → `ListIter<T>`、`String` → `StringBytes`。
- 为支撑 std::iter 修了两个通用编译器问题：
  1. `typeck/lower.rs`：`Self::Item` 在 impl 方法签名/合成默认方法体中展开为 impl 关联类型绑定（见 P2）。
  2. `mir/lower.rs`：具名函数作为函数值传递时生成统一调用约定（首位 env 指针）的转发 thunk，修复 `r.for_each(show)` / `apply(show, x)` 把 env 指针当成第一个实参导致打印垃圾值的问题。
- 测试：`e2e::std_iter_to_iter_trait_and_defaults`、`semantic::std_iter_is_a_plain_trait_with_assoc_types`、`semantic::std_to_iter_trait_on_vec`；全量 136 项过，无警告。
- 下一步：`for-in` 降级即可基于 `Iterator::next` 展开（按被迭代表达式类型调用 `range`/`iter`/`iter_list`/`bytes` 或统一的 `IntoIterator`），`0..n` 区间表达式可产出 `std::iter::Range`。

## 2026-12-22 续：关联类型 trait bound（`type Iter: Iterator;`）

- 需求：`ToIter` 写 `type Iter: Iterator;`，让泛型体 `fn f<T: ToIter>(x: T) { x.to_iter().next(); }` 知道 `T::Iter` 实现 `Iterator`（Rust 靠 `type IntoIter: Iterator` 解决）。
- 全链路改动：
  - `syntax/ast.rs` + `syntax/parser.rs`：`AssocTypeDecl` 增加 `bounds: Vec<Type>`，解析 `type Name: Bound + ... [= Default];`。
  - `typeck/hir.rs` + `typeck/lower.rs`：`HirTrait.assoc_types` 携带规范 trait 名 bounds；`lower_trait` 用 `resolve_trait_name` 解析。
  - `typeck/infer.rs`：`TraitInfo.assoc_types` 带 bounds；`validate_declarations` 校验 impl 的关联类型绑定满足每个 bound；`bounds_method`（从 `generic_bound_method` 抽出）对带 bounds 的 `Self::Assoc` 产出 `Constrained(__proj__Assoc(self_ty), bounds)`，`lookup_field` 对 `Ty::Constrained` 按 bounds 派发 trait 方法。无 bound 的关联类型保持原推导变量行为（避免破坏既有 `I: Iterator` 泛型辅助函数）。
  - `mir/lower.rs`：`concrete_ty` 单态化后递归剥掉 `Constrained` 外壳（`strip_constrained`），避免干扰泛型方法实参推导。
- `std/iter.kon`：`ToIter` 改为 `type Iter: Iterator;`。
- 验证：`generic_to_iter_bound_enables_iterator_methods`（e2e）、`generic_to_iter_associates_iterator_bound`（semantic）、更新 `std_to_iter_trait_on_vec` 覆盖约束违背报错；全量 138 项过，无警告。for-in 暂未动。

## 2026-12-22 续：`for-in` 降级 + 区间表达式

- `for pat in expr { body }` 在 typeck lowering 阶段脱糖为：
  ```
  let __iter_{id}_it = expr.to_iter();
  loop {
      match __iter_{id}_it.next() {
          Some(pat) => body,
          None => break,
      }
  }
  ```
  - 临时迭代器绑定使用 `BindId` 作为名字后缀（`__iter_{id}_it`），身份是 `BindId` 不是字符串，天然不会与用户变量冲突，也不会被同名变量遮蔽。
  - 不依赖内建迭代器类型：完全基于 `std::iter::ToIter::to_iter` + `Iterator::next`；由于 GC + 句柄语义，不需要像 Rust 那样用 `match` 延长临时迭代器生命周期，`let` 折叠绑定即可。
  - 支持 `Some(pat)` 任意模式解构、嵌套 `break`/`continue`、空迭代、提前 `return`、循环变量遮蔽、泛型函数 `T: ToIter` 内 `for`。
- 区间表达式：`a..b` / `a..=b` 降级为 `std::iter::range(a, b)` / `std::iter::range_inclusive(a, b)`。
- `syntax/module.rs`：`tokens_need_std` 对 `For` / `..` / `..=` 触发自动注入 std（for-in 与区间依赖 `std::iter`）。
- `typeck/infer.rs`：`satisfies` 的 `Ty::App` 分支先查显式 `user_impls`（如 `impl<T> ToIter for List<T>`），再退回 `List`/enum 的元素级判断，修复泛型 `for-in` 中 `List<T>` 不满足 `ToIter` 约束的问题。
- 测试：`e2e::for_in_desugars_via_to_iter_and_next`、`e2e::for_in_over_vec_and_generic_to_iter`；全量回归通过，无警告。

## 2026-12-24 续：`?` / `??` / `?.` 接通 std Option/Result + 泛型函数值/turbofish

### `?` / `??` / `?.`（移除 `Ty::Nullable`，`T?` 归一 `Option<T>`）
- `syntax/module.rs`：`tokens_need_std` 对 `?` / `??` / `?.` 自动注入 std（仅用这些符号也无需显式 `std::`）。
- 类型层：删除 `HType::Nullable` / `Ty::Nullable`；`Type::Nullable` 在 `typeck/lower.rs` 直接降级为 `HType::Named{path:["std","option","Option"], args:[inner]}`。
- typeck 推导：
  - `?.` 要求左侧为 `Option<T>`，字段访问结果为 `Option<FieldTy>`；`base?.method(args)` 结果为 `Option<Ret>`（参数在 Some 分支求值，None 时短路）；禁止对 `?.` 结果赋值。
  - `??` 仅接受 `Option<T>`，结果为 `T`。
  - `infer_try` 补校验（修复 `fn f() -> i32 { get()? }` 漏洞）：Option 的 `?` 要求外层返回 `Option<_>`；Result 的 `?` 要求外层返回 `Result<_, E>` 且错误类型一致。
- 新增 `crates/typeck/src/desugar.rs`（`check_annotated` 类型检查后调用）：把 `?`/`??`/`?.` 展开为基于 std Option/Result 的 `match`/`return`/枚举构造，复用 MIR 现有 match 降级，MIR 无需为糖单独写分支。临时 BindId 全局递增，跨函数不冲突。
- 同步修正：`examples/tour.kon` 原先在 `main() -> i32` 里用 `std::config::load()?`（正是被堵上的漏洞）；`semantic_tests::external_library_paths_are_accepted` 补 `use std::error::Error;`（原来错误类型实际是未解析的 `App("Error")`）。
- 测试：e2e `try_coalesce_and_safe_chain_use_std_option_and_result`、`question_mark_alone_injects_std`；semantic `try_requires_matching_enclosing_return_type`、`safe_chain_and_coalesce_require_option_and_try_aliases_option`。

### 泛型函数值 / turbofish
- `syntax/ast.rs` + `parser.rs`：表达式路径支持 `path::<T, ...>`（`ExprKind::GenericPath`）。
- `typeck/hir.rs` + `lower.rs`：`HirExprKind::GenericFn { target, type_args }`；`LowerCtx` 增加 `current_generics`，表达式中的 turbofish 与 `as` 类型注解按当前泛型环境解析（`T` → `HType::Var`）。
- `typeck/infer.rs`：按显式类型实参实例化全局函数 scheme，校验类型实参个数（非泛型函数带实参报错）并登记 trait 约束（`max::<NoOrd>` 报不满足 `Ord`）；泛型体内 `max::<T>` 解析为 `Rigid(i)`。
- `mir/lower.rs`：`GenericFn` 按当前实例替换泛型实参 → `ensure_instance` 单态化 → `make_named_fn_value` 包装为统一调用约定函数值；`make_named_fn_value` 改为接收返回类型（兼容实例名）；`mangle_ty` 支持 `Ty::Fun`（`fn_<p>_to_<r>`），函数类型可作泛型实参。
- 测试：e2e `generic_function_values_and_turbofish`（含 `id::<fn(i32,i32)->i32>(max::<i32>)`、模块路径 turbofish、泛型体内 `max::<T>`）；semantic `turbofish_validates_generic_arity_and_bounds`。
- 全量：146 项测试通过，`cargo check --workspace --all-targets` 无代码警告。
- `todo.md`：已把 trait 一致性补齐（P2：overlap/orphan、关联类型默认值、标量 `&Self`、`dyn Trait`）列为 todo，并同步本轮完成项。

## 2026-12-25：`std::iter` 适配器 + Option/Result 便捷方法 + trait 一致性 P2

### 泛型迭代器适配器（纯 std 实现）
- 关联类型投影打通（泛型适配器结构体字段里出现 `I::Item`）：
  - `typeck/infer.rs`：`bounds_method` 所有 `Self::Assoc` 统一编码为投影 `__proj__Assoc(self_ty)`（带 bound 时包 `Constrained`）；`infer` 包装层对结果先 `apply(sub)` 再 `normalize_ty`；结构体字面量/变体/模式字段类型与 `lookup_field` 结果 `normalize_ty`；`validate_declarations` 方法返回类型校验用完整关联类型映射并输出实际/声明类型。
  - `typeck/unify.rs`：新增 `is_open_projection`，根未具体化的投影与任意类型宽松合一（同形投影继续统一根）。
  - `mir/lower.rs`：`resolve_htype` 对泛型参数上的 `I::Item` 编码为投影，单态化后由 `resolve_projections` 归约。
- `std/iter.kon`：`Iterator` 新增默认方法 `map<B>/filter/take/skip/enumerate/zip<U>/collect`；新增 `MapIter/FilterIter/TakeIter/SkipIter/EnumerateIter/ZipIter` 及各自 `impl ... Iterator`。`collect` 直接返回 `Vec<Self::Item>`（默认方法体内 `Vec::new()` + `push`，依赖 `Self::Item` 投影在单态化时归约），`sum` 因缺 `Self::Item: Num` 关联类型约束暂未加。
- `std/option.kon`：`is_some/is_none/unwrap_or/map/and_then`；`std/result.kon`：`is_ok/is_err/unwrap_or/map/map_err`。
- 用户自定义 `impl Iterator for MyIter` 省略默认方法时，lowering 合成默认方法临时切到 trait 所在模块解析类型（否则 `MapIter` 等按用户模块解析失败）。

### trait 一致性 P2
- `HirImpl` 增加 `target_args`（目标类型实参模式）与 `in_std`（std 模块树内 impl 标记）。
- overlap：`impl_target_pattern` 用专属类型变量段构造目标模式，两个 impl 模式 `unify` 成功即报「泛型 impl 重叠」；同目标多 impl（具体但不同实例）报「重复实现 trait（暂不支持特化）」；`impl<T> Trait for T` blanket impl 在 lowering 拒绝；同一 impl 重复绑定关联类型报错。
- orphan：`trait_external && target_external && !in_std` 报「孤儿规则」；`BUILTIN_TRAITS` 名单 + `std::` 前缀 + 内建/List/Unit 判定外部性。
- 关联类型默认值：typeck 校验/归一与 MIR `lookup_assoc`（`impl_assocs` 合并 `trait_assoc_defaults`，`Self` 映射到具体目标类型）均支持省略 `type Item`；默认值可引用 `Self`。
- 标量 `&Self` 接收者：`&局部标量` 改为装箱成 GC cell（`box_value` 写 `PtrSet`）；`collect_boxed_binds` 扫描 `&x` 的标量绑定使其按 cell 存储；方法调用新增 `lower_receiver`，标量 `&Self` 接收者先装箱再传指针。
- 测试：semantic `trait_coherence_orphan_and_overlap_rules`、`trait_assoc_type_defaults_and_duplicate_binding`；e2e `iter_adapters_map_filter_take_skip_enumerate_zip`、`option_and_result_convenience_methods`、`scalar_ref_self_receivers_and_assoc_type_defaults`；mir `scalar_references_lower_to_boxed_cells`（原 `rejects_scalar_reference_with_span` 改为验证装箱降级）。
- `todo.md`：P2 四项勾选完成；`dyn Trait` 保留为设计草案（对象安全、`Ty::Dyn`、胖指针/vtable 表示、`DynCoerce`、`CallIndirect`、分阶段落地）。

## 2026-12-25 续：`std::iter::collect`

- `std/iter.kon`：`Iterator` 新增默认方法 `fn collect(self: &Self) -> Vec<Self::Item>`，方法体内 `let out: Vec<Self::Item> = Vec::new();` 循环 `next()` + `out.push(v)`。
- 无需编译器改动：`Self::Item` 投影在默认方法合成到各 impl 时替换，MIR 单态化后归约为具体元素类型（`Vec<i32>` / `Vec<(i32,i32)>` 等）；调用点 `let v: Vec<i32> = it.collect();` 或直接 `let v = it.collect();` 均可推导。
- 暂不做 Rust 式泛型 `FromIter`（`collect<C: FromIter<Self::Item>>` 需支持泛型参数限定的关联函数调用 `C::from_iter`，且当前 trait bound 仅存 trait 名、不带泛型实参），留待需要多容器收集时再立项；`sum` 仍需 `Self::Item: Num` 关联类型约束。
- 测试：e2e `iter_collect_gathers_elements_into_vec`（filter/map/zip/enumerate/空迭代/用户自定义 `Iterator` 收集）；semantic `iter_collect_returns_vec_of_item`（返回 `Vec<i32>` 通过、返回 `i32` 报错）。


## 2026-12-25 续：`std::json` 真实实现

- `std/json.kon`：`enum Json { Null, Bool(bool), Num(i32), Str(String), Arr(Vec<Json>), Obj(Vec<(String, Json)>) }` + 递归下降 `Parser`（`parse_value/parse_array/parse_object/parse_number/parse_string/parse_escape/parse_unicode_escape`）+ `Json::parse` / 访问器（`is_null/as_bool/as_i32/as_str/as_array/as_object/len/get/at`）+ `to_string`（经 `Bytes` 拼接、字符串转义）。
- `std/string.kon`：新增 `from_i32`（用 `i64` 累加避免 `i32::MIN` 取负溢出，`konlina_rt_raw_alloc` 参数须 `as i64`）。
- 途中修掉：
  - `codegen` 负 i32 常量 `iconst` 符号扩展越界（改按 u32 位模式）；Cranelift 验证错误带函数名与 source 细节。
  - 元组分配 kind 5 与运行时 `KIND_RAW` 撞号导致 GC 不扫描元组字段；改运行时 `KIND_TUPLE=7` + MIR kind=7。
  - `parse_string` 拆分转义解析，避免 debug 构建 2MB 线程栈溢出（typeck 推导最大深度 38→30）。
  - `lower_tests::mir()` 改走 `check_annotated`。
- 测试：e2e 3 项（`std_json_parse_access_and_stringify`、`std_json_rejects_invalid_input`、`tuple_fields_survive_gc`）；全量 156 项通过。


## 2026-12-25 续：`std::hashmap` + `std::hash`

- 新增 `std/hash.kon`（`Hash` trait + i32/i64/bool/char/String 实现）与 `std/hashmap.kon`（`Slot<K,V>` 枚举 + 开放寻址线性探测 + 墓碑 + 3/4 负载 2 倍扩容 + `ToIter` 遍历），`std/mod.kon` 导出。
- 排查记录：自定义结构体键在 `HashMap<P, i32>` 中 `get` 返回 `None` 并非编译器缺口——`P::hash` 里 `self.x.hash() * 31` 的 i32 乘法溢出成负数，`h % cap` 得负桶下标；`HashMap` 三处桶下标改为 `((key.hash() % cap) + cap) % cap` 归一化，探针与回归均通过。
- 无需编译器改动；`k == key` 在单态化实例中经 `try_operator_overload` 正常派发 `P::eq`（h10 探针 + e2e 结构体键覆盖）。
- 测试：e2e `std_hashmap_basic_ops_grow_remove_and_iterate`、`std_hashmap_string_bool_char_and_struct_keys_survive_gc`；semantic `hashmap_generic_methods_typecheck`；全量 159 项通过。



## 2026-12-25 续：`std::ordmap`（插入顺序，IndexMap 语义）+ `std::ord`

- `std/ordmap.kon` 重写为保持插入顺序的 `OrdMap<K, V>`：`items: Vec<(K, V)>`（插入顺序）+ `index: HashMap<K, i32>`（键→下标，复用 std::hashmap）；`insert` 覆盖原位返回旧值、新键追加；`remove` 后左移并重建后缀下标；`keys/values/entries/for-in` 均按插入顺序；`K: Eq + Hash`。
- `std/ord.kon` 保留为通用比较抽象（`Ordering` + `Ord::cmp`，i32/i64/bool/char/String），不再被 OrdMap 使用；与 typeck 内建 `Ord` 共存无冲突（未导入 `std::ord::Ord` 的 `impl Ord for Pt { fn lt }` 走内建路径）。
- `std/vec.kon` 的 `Vec::insert(i,v)` / `Vec::remove(i)` 继续供 OrdMap 使用；无需编译器改动。
- 测试：e2e 3 项（`std_ordmap_preserves_insertion_order_and_updates_in_place`、`std_ordmap_string_keys_gc_and_bulk_remove_rebuilds_index`、`std_ordmap_struct_keys_with_hash_eq_survive_gc`）、semantic `ordmap_generic_methods_typecheck`；全量 163 项通过。


## 2026-12-25 续：移除 `std::config`

- 删除 `std/config.kon` 与 `std/mod.kon` 的 `pub mod config;`；清理 `examples/std_demo.kon`、`examples/tour.kon` 中的 `std::config::load` 引用（tour 的 Option `?.`/`??` 示例改为本地 `Some(Point)`，`--check` 通过；std_demo 实测输出更新为不含 `localhost`）。
- `std/` 当前无占位模块；全量回归通过。

## 2026-12-25 续：整数字面量按期望类型定型

- `crates/typeck/src/infer.rs`：`infer_inner` 增加 `expected: Option<&Ty>`，新增 `infer_expect` 上下文传播；`literal_ty_expected` 按期望整数类型定型并做范围检查（越界报「整数字面量 N 超出 T 的范围」），默认仍 `i32`/`f64`；`let` 标注/函数返回/调用实参/泛型调用结果（先合一返回类型再推实参，`Some(10)`、`id(10)` 生效）/闭包/if/match/块尾/结构体与变体字段/元组/数组/取负/模式字面量/`??`/二元运算换序/`as` 数值转换均传递期望类型。
- 栈帧：移除 `Inferencer.expected` 字段，拆分 `infer_closure` / `infer_let` / `infer_call_args` / `infer_struct_lit`，避免 debug 下 `infer_inner` 帧膨胀导致 2MB 测试线程栈溢出。
- 测试：semantic `integer_literals_follow_expected_type`、e2e `integer_literals_follow_expected_type_and_stay_64bit`；全量 165 项通过。


## 2026-12-25 续：`std::bigint`（任意精度整数）

- 新增 `std/bigint.kon`：`BigInt { sign, digits: Vec<i32> }`（小端 base 1e9，不可变值语义）；`from_i32/from_i64/parse`、`plus/minus/times/div_rem/pow`、`abs/neg/cmp/to_string/to_i64`；`impl Num/Eq/Ord/Hash` 支持 `+ - * / % == != < <= > >=` 与哈希键；除零 `div_rem -> None`、`/` `%` 返回 0。
- 幅值运算：`add_mag/sub_mag/mul_small/mul_mag/div_rem_mag`（学校乘法、逐位长除 + 商位二分 `div_digit`）；`mul_add_row`/`div_digit`/`mag_to_i64_pos`/`mag_to_i64_neg`/`parse_digits` 拆函数控制块内语句链深度，debug 2MB 栈测试通过。
- `crates/typeck/src/infer.rs`：`check_const` 将 `const` 标注作为初值期望类型（`const N: i64 = 10;`）。
- 测试：e2e `std_bigint_arithmetic_parse_and_to_string`、`std_bigint_hashmap_keys_gc_and_large_division`；semantic `bigint_operators_and_methods_typecheck`；随机 40 组四则/恒等式验证；全量 168 项通过。


## 2026-12-26：结构体字面量实参 + `Error::message()` 遮蔽

- `crates/syntax/src/parser.rs`：新增 `parse_struct_expr()`（括号组/元组、调用实参、数组、索引恢复 `allow_struct_lit`）与 `with_struct_lit()`（`parse_block` 拆 `parse_block_body`、`match` 分支拆 `parse_match_arms`、`if let`/`while let`/`for` pattern 恢复允许）；修复 `match m.get(P { x: 1 }) { .. }` 报 `expected RParen, found LBrace`。
- `crates/typeck/src/infer.rs`：新增 `infer_field_callee`（`Field` 形态被调：先字段/方法混合查并把结果写入 callee 的 `expr_types` 供 MIR 判定 `is_field`；字段类型非 `Fun` 时回退方法）与 `lookup_method_only`（只查 impl/trait 默认/内建/Ptr/泛型边界方法，不含字段）；修复 `Error::message()` 被字段 `message` 遮蔽。`Call` 分支只调用辅助方法，不增大 `infer_inner` 栈帧。
- 测试：parser `allows_struct_literals_inside_delimited_condition_contexts`、semantic `method_call_wins_over_non_function_field`、e2e `struct_literal_in_condition_call_args_and_error_message_method`；全量 171 项通过。


## 2026-12-26 续：主动找 bug（6 个修复 + 3 个已知未修）

- `crates/typeck/src/infer.rs`：`check_body_matches` 的 Match 分支先 `normalize_ty(&scrut_ty)` 再 `analyze_match`（修复 `for p in xs { match p { (a,b) => .. } }` 误报非穷尽）；`Cast` 分支仅 >i32 范围的整数字面量按目标定型（修复 `200 as i8` / `-1 as u16` 误报范围）。
- `crates/typeck/src/exhaust.rs`：`missing()` 在通配行存在时先走 `default_matrix`（修复递归枚举穷尽性检查无限展开栈溢出）。
- `crates/typeck/src/lower.rs`：`WhileLet` 改为先 `push_scope` 降级 pattern/插绑定/降级 body/`pop_scope`，再脱糖为 `loop { match expr { pat => body, _ => break } }`。
- `crates/syntax/src/parser/precedence.rs`：`??` 改 `bin(50, 50)` 右结合。
- `crates/mir/src/lower.rs`：新增 `truncate_small_int`，`Cast` 同 MirTy（I32）分支与异 MirTy 转换后均做 u8/i8/u16/i16 截断+符号扩展（修复 `300 as u8`）。
- 测试：parser `coalesce_operator_is_right_associative`、semantic 2 项、e2e `bugfixes_recursive_enum_while_let_coalesce_and_small_int_casts`；全量 175 项通过。
- 已知未修：`t.0` 元组字段访问（parser/typeck/MIR 三层均缺）、`Vec<fn(..)>`（`MirTy::Fn` 不支持指针算术）、浮点 `%`（codegen 无 fmod）。


## 2026-12-26 续：元组字段 `t.0` + `Vec<fn(..)>`

- `crates/syntax/src/parser.rs`：`parse_field_names()` 支持 `.`/`?.` 后整数下标与 Float `0.1` 拆分为两段下标；`parse_postfix` 构造嵌套 `Field`。
- `crates/typeck/src/infer.rs::lookup_field`：新增 `Ty::Tuple(elems)` 分支，数字下标取元素，非数字/越界报 `BadField`。
- `crates/mir/src/lower.rs`：新增 `ModuleCtx::tuple_field`；`Field` 读、`field_chain` 写、`lower_call` 的 `is_field` 判定均支持 `Ty::Tuple`（偏移 `16 + idx*8`）。
- `crates/mir/src/lower.rs`：`ptr_elem_size`/`ptr_load_info`/`ptr_store_info` 支持 `Ty::Fun`（步长 8，`MirTy::Fn`）。
- 测试：parser 1、semantic 1、e2e 1；全量 178 项通过。


## 2026-12-26 续：浮点 `%` 与大整数字面量 `as` 小类型

- `crates/runtime/src/lib.rs`：新增 `konlina_rt_fmod(f64, f64) -> f64`（Rust `a % b`）。
- `crates/codegen/src/lib.rs`：`RUNTIME_FNS` 注册 `konlina_rt_fmod`；`MirTy::F64` 的 `Rem` 调用该运行时函数。
- `crates/typeck/src/infer.rs` Cast 分支：超出 i32 的整数字面量（含一元负）按 `i64` 定型后 `as` 截断，修 `5000000000 as u8` 误报范围。
- 测试：semantic 1、e2e 1；全量 180 项通过。
- 已知未修：`(3000000000 as u32) as i64` 仍按有符号扩展得 `-1294967296`（u32 在 MIR 即 I32，宽化统一 sextend）。


## 2026-12-26 续：`MirTy` 无符号类型（I8/I16/U8/U16/U32/U64）

- `crates/mir/src/ir.rs`：`MirTy` 增加 `I8/I16/U8/U16/U32/U64`。
- `crates/mir/src/lower.rs`：`con_mir_ty`/`ptr_load_info`/`ptr_store_info` 按真实类型映射；删除 `truncate_small_int`，`as` 统一走 `MirRvalue::Cast`（新增 `is_scalar_mir`）；`lower_print` 增加 u32/u64 分支。
- `crates/codegen/src/lib.rs`：`cl_ty` 覆盖新类型；`binary` 无符号用 udiv/urem/无符号 icmp，小整数结果规范化；`cast` 按符号性 uextend/sextend、规范化窄化目标、f64 用 fcvt_from_uint/uint_sat；新增 `normalize_int`；注册 print_u32/u64。
- `crates/runtime/src/lib.rs`：新增 `konlina_rt_print_u32/u64`。
- 测试：MIR `unsigned_types_are_tracked_in_mir`、e2e `unsigned_integer_semantics`，更新 1 处旧断言；全量 182 项通过。


## 2026-12-26 续：主动找 bug / 找特判（第二轮）

- `crates/typeck/src/infer.rs`：BitAnd/BitOr 改 `unify(a,b)` + 整数检查（不再硬编码 i32）；`satisfies` 删除 `Ty::App` 的结构化兜底并新增 `impl_bounds_hold` 校验 impl 泛型约束（配合 `HirImpl/ImplInfo.generic_bounds`）；`lookup_field` 未知字段/方法改报 `BadField`；`Index` 先 `strip_refs`；`Array` 删除 `Vec`/`::Vec` 残留特判；`Match`/`If` 后续分支继承前面分支类型作为期望；`Ty::is_error()`。
- `crates/typeck/src/hir.rs` / `lower.rs`：`HirImpl`/`ImplInfo` 新增 `generic_bounds`。
- `crates/mir/src/lower.rs`：指针读/写/步长补 `f32`。
- `std/option.kon`、`std/result.kon`、`std/vec.kon`：补 `Eq` 实现；`std/hash.kon`：补数值/Option/List 的 `Hash`。
- 测试：semantic 4、e2e 2；全量 188 项通过。


## 2026-12-26 续：std::string 补全 + HashSet

- `std/string.kon`：`substring/contains/starts_with/ends_with/trim/split/parse_i32/parse_i64`、`from_i64`。
- `std/hashset.kon`：`HashSet<K>`（基于 `HashMap<K, ()>`）+ `ToIter`；`std/mod.kon` 注册。
- 确认 `HashMap`/`OrdMap` 已有 `ToIter`；补 e2e `std_string_methods_hashset_and_map_iterators`，全量 190 项通过。


## 2026-12-26 续：std::iter 补 filter_map

- `std/iter.kon`：新增 `Iterator::filter_map` 与 `FilterMapIter<I, Out>`；e2e `std_iter_filter_map`；全量 191 项通过。


## 2026-12-26 续：迭代器类型去 Iter 后缀

- std/iter.kon：MapIter→Map、FilterIter→Filter、FilterMapIter→FilterMap、TakeIter→Take、SkipIter→Skip、EnumerateIter→Enumerate、ZipIter→Zip、VecIter→VecIntoIter、ListIter→ListIntoIter；hashmap/hashset/ordmap 同步。
- typeck/lower.rs：is_builtin_type 删残留占位 "Map"。全量 191 项通过。


## 2026-12-27：元组 == / != 与 String::join/repeat/replace

- typeck infer.rs satisfies：Ty::Tuple 对 Eq/PartialEq 按元素递归判断。
- mir lower.rs：lower_binary 对元组 Eq/Ne 走 lower_tuple_eq（逐槽位 FieldGet + lower_value_eq 递归，短路），lower_value_eq 支持标量/String/元组/复合类型 eq 方法。
- std/string.kon：String::repeat、String::replace（含空模式），impl Vec<String> join；新增 match_at/copy_into 辅助并把 contains/split 改为复用 match_at（消除深嵌套导致的 MIR 测试线程栈溢出）。
- 测试：semantic 1 + e2e 2，全量 194 项通过。


## 2026-12-27 续：修复 `Let` 链递归导致的编译器栈溢出

- 根因：HIR 块展开为右嵌套 `Let` 链，typeck（infer_let/check_body_matches/annotate/desugar）与 MIR（lower_expr 及 4 个 walker）按语句数递归；MIR `ModuleCtx::new` 还克隆整棵函数 HIR（Clone 也递归）。debug 下 typeck 每层 ~80KB，2MB 测试线程 ~25 条语句溢出；CLI 靠 64MB 大栈线程掩盖。
- 修复：以上各处 `Let` 链遍历全部改为迭代；`ModuleCtx.functions` 改存 `&'a HirFunction` 免克隆。
- 验证：2MB 栈下 N=40..6000 条语句全阶段通过；旧版内联嵌套 while 的 std/string.kon 也通过；新增 lower_tests 回归测试（200 语句 + while-if-while，2MB 线程）。全量 195 项通过。


## 2026-12-27 续：类型推导 O(n²) → O(n)

- 热点：`infer_binary`/`Call`/`If`/`Block`/`Tuple`/`Array`/`Index`/`Match` 每个节点都 `apply_env(env, sub)` 整表克隆环境（空替换也克隆）；`generalize` 每条语句 `env_ftv` 全扫；`compose` 每条语句克隆累计替换。
- 修复：`Env` 改 `Rc<HashMap<u32, Scheme>>`（空替换 O(1) 克隆，写处 `Rc::make_mut`）；`infer_let` 只对含 `TyVar` 的 `live` 绑定应用替换（`apply_env_live`），单态值直接 `Scheme::mono`；`generalize` 对无自由变量类型快返；`compose` 空替换快返、`total` 原地并入。
- 实测（debug）：N=3000 12.0s→0.30s，N=6000 44.7s→0.59s，N=12000 204s→1.30s，N=24000 2.51s。全量 195 项通过。


## 2026-12-27 续：std::regex + std::iter find/find_map/position/step_by/cycle

- std/regex.kon：纯 Konlina 回溯式 VM 正则引擎（字节语义），支持字面量/`.`/`^`/`$`/`[...]`（含范围/取反/`\d\w\s`）/分组/`|`/`*+?`/转义；API Regex::new/find/find_from/is_match/replace_first/replace_all/split 与自由函数 is_match；错误消息齐全。不支持 {m,n}、非贪婪、捕获组、Unicode。std/mod.kon 加 pub mod regex。
- std/iter.kon：Iterator 加 find/find_map/position/step_by(+StepBy)；cycle 用 Cycleable trait（restart_clone）+ Cycle<I>，为 Range/RangeInclusive/VecIntoIter/ListIntoIter/StringBytes 实现 Cycleable 与 Clone；链式适配器暂不支持 cycle。
- 修 bug：lower.rs lower_pattern 不再把模块/单段项当单元变体（避免 mod m 抢占 Some(m) 绑定）；syntax module.rs resolve_path 的 std 模块不再回退根模块（隔离用户根同名项）。
- 测试：e2e 3 项（std_regex_is_match_find_replace_split、std_iter_find_position_step_cycle、pattern_binding_not_shadowed_by_module_or_item_name），全量 198 项通过。


## 2026-12-27 续：String::chars（Chars，Item = char）+ index_of

- 确认 char 已是完整内置类型（字面量/转义/Unicode/as 转换/比较/match/print/Hash/Ord 均可用），无需改编译器。
- std/string.kon：新增 Chars 迭代器（UTF-8 解码 1-4 字节，非法字节单字节前进）、Clone/Cycleable/ToIter、String::chars、String::index_of（字节偏移，空串 Some(0)）。
- 测试：e2e std_string_chars_iterator_and_index_of；全量 199 项通过。

## 2026-12-31 cycle 改为 Rust 风格 `where Self: Clone`

- trait 方法支持方法级 `where Self: ...`：parser `parse_method_where_clause`、AST `TraitMethod.self_bounds`、HIR `HirTraitMethod/HirFunction.self_bounds`；typeck 在方法查找（`bounds_method`/`impl_method_callable`/`trait_default_method`）检查接收者满足约束，不满足报 `method `cycle` requires `Self: Clone``；合成默认方法不满足且无潜在 impl 时跳过（`skipped_fns`，MIR 不生成）。
- std/iter.kon：删 `Cycleable`，`Iterator::cycle` 改 `where Self: Clone`，`Cycle<I: Iterator + Clone>`；为 Map/Filter/FilterMap/Take/Skip/Enumerate/Zip/StepBy/Cycle 加 `Clone`，链式适配器可 cycle。std/string.kon 的 Chars 只保留 `Clone`。
- 测试：e2e 新增 std_iter_cycle_clone_bound_and_chaining；全量 200 项通过。

## 2027-01-01 dyn Trait P0

- 语法：`Type::DynTrait` + parser `dyn path`（带泛型实参拒绝）；HIR `HType::Dyn`、`Ty::Dyn`、unify/satisfies/resolve_hty/mir_ty 等分支。
- typeck：`CheckedProgram.dyn_coerces` 记录 `&Concrete → &dyn Trait` 强制（`infer_expect` 统一收口，`as` 走同路径）；对象安全校验（关联类型/泛型方法/`Self` 参数或返回/非 `&Self` 接收者/内建 trait 全拒）；`Ty::Dyn` 方法解析走 trait 声明（含超 trait）。
- MIR/codegen：16 字节 GC cell `(data, vtable)`；静态只读 vtable（函数地址数组，`write_function_addr`）；动态调用 `CallIndirect(code, [data, args...])`；标量 data 先装箱。
- 测试：e2e `dyn_trait_polymorphic_dispatch_and_coercion`（含 7 个报错用例）；全量 201 项通过。


## 2027-01-02 dyn Trait 关联类型绑定 + Sized 排除

- 语法/HIR/Ty：`dyn Trait<Item = i32>` 绑定（`Type::DynTrait.bindings`、`HType::Dyn.bindings`、`Ty::Dyn.bindings`），unify 按绑定名配对合一，ftv/apply/apply_deep 递归绑定。
- typeck：绑定名校验（未知/重复/缺绑定）、绑定类型不得含 Self、关联类型约束校验；强制时按 trait 过滤 impl 关联类型与绑定/默认值比对（不一致报「与 `dyn P<Out = String>` 不符」）；`lookup_assoc_type` 支持 Ty::Dyn；`bounds_method` 归一方法签名投影。
- `Sized`：satisfies(dyn, Sized)=false；`where Self: Sized` 方法从对象安全校验与 dyn vtable 槽位排除；dyn 上调用报 requires `Self: Sized`。
- std/iter.kon：Iterator 适配器（map/filter/filter_map/step_by/take/skip/enumerate/zip）、cycle、fold、find_map 加 `where Self: Sized`，Iterator 现在对象安全（`dyn Iterator<Item = i32>` 可用）。
- 引用默认可变：`&dyn Trait` 上 `self: &Self` 直接改写对象已可用，`&mut dyn Trait` 类型位置与 `&dyn` 同义。
- 测试：e2e `dyn_trait_assoc_type_bindings_and_mutable_receivers`（含 5 报错用例）+ 更新 dyn_err_assoc；全量 202 项通过。
