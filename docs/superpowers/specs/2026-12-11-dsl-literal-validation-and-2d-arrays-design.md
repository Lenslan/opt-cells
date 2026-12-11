# DSL 数字字面量错误校验与二维中间变量数组 — Design Spec

**Date**: 2026-12-11
**Status**: Approved

## 1. 目标

对 `opt-cells` 前端做两项改进：

1. **数字表示的安全解析与严格错误提示**：彻底消除 DSL 解析器在解析数字字面量及整数下标时的 `.unwrap()` panic。遇到非法进制数字（如 `4'b15`、`4'd9a`、`8'hZZ`）、未知或缺失进制符、缺少数字、数值溢出以及数值超出声明位宽（如 `4'b10101`、`4'd16`、`4'h1f`）时，返回带源码 span 的解析错误并以非零退出码正常退出。
2. **二维中间变量数组支持**：延续现有无声明中间变量风格，支持在赋值左侧通过双下标定义二维中间变量数组（如 `arr[0][3:0] = ...;`、`arr[0][1] = ...;`），支持同数组后续整行赋值（`arr[1] = ...;`）以及全部静态/动态读取形式，同时保持严格的位宽、越界、重复赋值与使用前赋值检查。

不在范围内：显式 `wire`/`reg` 声明关键字、三维及以上数组、对 `input`/`output` 声明二维端口、在数字字面量中支持 `_` 分隔符、赋值左侧使用动态下标或第一维切片。

## 2. 总体方案

两项改动全部集中在前端（`src/frontend/ast.rs`、`src/frontend/parser.rs`、`src/frontend/elaborate.rs`、`src/frontend/library.rs`），`aig`、`match_npn`、`mapper`、`report` 无需改动。

- **数字校验**：抽取统一的安全整数解析器 `uint_parser`，重构 `vec_lit` 与 `int_lit`，在解析期一次性捕获完整字面量 token 并完成全部合法性与位宽范围校验，直接产出精确指向错误字面量的 `Rich::custom` 错误。
- **二维数组**：单下标读取（`arr[i]`、`arr[idx]`）继续复用现有的 `Expr::Ref` 和 `Expr::DynIndex`，仅对双下标新增 `Expr::Index2D` 和 `LvalueSel::Two`；在 `Elaborator` 中将 `decl_widths` 升级为 `SignalShape`（`Bit` / `Vector` / `Array2D`），并用独立的 `signals_2d: HashMap<(String, u32, u32), Edge>` 存储二维位驱动，通过共享辅助函数 `select_row_slice` 统一所有静态/动态读取与 MUX 树展开。

## 3. 详细设计

### 3.1 数字字面量与整数的安全解析和严格校验（`src/frontend/parser.rs`）

#### 3.1.1 统一无符号 32 位整数解析器
新增模块内部辅助函数 `uint_parser()`，替代 `expr_parser`、`decl_parser`、`stmt_parser` 中所有 `s.parse::<u32>().unwrap()`：

```rust
fn uint_parser<'src>() -> impl Parser<'src, &'src str, u32, extra::Err<Rich<'src, char>>> + Clone {
    text::int(10).try_map(|s: &str, span| {
        s.parse::<u32>()
            .map_err(|_| Rich::custom(span, "integer literal does not fit in 32 bits"))
    })
}
```

解析器内不再保留任何对数字字符串调用 `.unwrap()` 的代码。

#### 3.1.2 向量字面量 `<width>'<radix><digits>` 校验
在 `expr_parser` 中，`vec_lit` 先完整消费 `<width>`、`'` 以及紧随其后的连续 `[A-Za-z0-9_]*` 字符（保证如 `4'b15`、`4'o7`、`4'b1_0`、`4'b`、`4'` 均作为完整 token 捕获，不会截断为合法前缀加残余字符），再在 `try_map` 中按以下顺序校验，失败即返回覆盖整个字面量 span 的 `Rich::custom` 错误：

1. **位宽解析与非零检查**：
   - `width_s.parse::<u32>()` 失败 → `"vector literal width '{width_s}' does not fit in 32 bits"`。
   - `width == 0` → `"vector literal width must be at least 1"`。
2. **进制符检查**：
   - 紧随 `'` 的内容为空（如 `4'`）→ `"missing radix and digits in vector literal '{width_s}''"`。
   - 首字符按 ASCII 小写匹配：
     - `'b'` / `'B'` → 基数 `2`（`"binary"`）
     - `'d'` / `'D'` → 基数 `10`（`"decimal"`）
     - `'h'` / `'H'` → 基数 `16`（`"hexadecimal"`）
     - 其他字符 `c`（如 `'o'`、`'x'`、`'_'`、数字）→ `"unsupported radix '{c}' in vector literal '{width_s}'{body}'; expected 'b', 'd', or 'h'"`。
3. **数字体检查**：
   - 进制符之后为空（如 `4'b`）→ `"missing digits in {radix_name} literal '{width_s}'{radix_ch}'"`。
   - 逐字符用 `ch.is_digit(radix)` 校验；首个非法字符 `bad`（如 `4'b15` 的 `'5'`、`4'd9a` 的 `'a'`、`8'hZZ` 的 `'Z'`、`4'b1_0` 的 `'_'`）→ `"invalid {radix_name} digit '{bad}' in literal '{width_s}'{body}'"`。
4. **64 位数值解析**：
   - `u64::from_str_radix(digits, radix)` 失败（此时所有字符已确认合法，只可能是超出 `u64::MAX`）→ `"vector literal '{width_s}'{body}' exceeds 64-bit value limit"`。
5. **严格位宽上界检查**：
   - 当 `width < 64` 且 `value >= (1u64 << width)`（如 `4'b10101`、`4'd16`、`4'h1f`）→ `"value of literal '{width_s}'{body}' ({value}) does not fit in {width} bits"`。
   - 当 `width >= 64` 时，任意合法 `u64` 均可完整表示（超过 64 位的高位由 `bitvec::constant` 零扩展，如 `128'd0` 合法）。

#### 3.1.3 无位宽整数后缀校验
`int_lit`（已通过 `just('\'').not().rewind()` 排除向量字面量）额外捕获紧接十进制数字之后的 `[A-Za-z_][A-Za-z0-9_]*` 后缀；若非空（如误写 `0x10`、`0b101`、`123abc`），直接返回 `Rich::custom(span, format!("invalid number literal '{s}{trailing}'"))`。

在 `choice((parens, braces, vec_lit, int_lit, signal_ref))` 中，对任何包含 `'` 的畸形向量字面量（包括 `4'`），`vec_lit` 至少消费到 `'` 之后，推进位置严格大于 `int_lit` 失败的位置（`'` 之前），因此 `chumsky` 始终保留 `vec_lit` 的精确自定义报错。

---

### 3.2 二维中间变量数组（`ast.rs`、`parser.rs`、`elaborate.rs`、`library.rs`）

#### 3.2.1 AST 扩展（`src/frontend/ast.rs`）
- 赋值左侧选择器：
  ```rust
  #[derive(Debug, Clone, Copy, PartialEq, Eq)]
  pub enum LvalueSel {
      /// `name[i]` or `name[hi:lo]`
      One(BitSel),
      /// `name[row][j]` or `name[row][hi:lo]`
      Two { row: u32, col: BitSel },
  }

  #[derive(Debug, Clone, PartialEq, Eq)]
  pub struct Lvalue {
      pub name: String,
      pub sel: Option<LvalueSel>,
      pub span: Span,
  }
  ```
- 二维表达式下标：
  ```rust
  #[derive(Debug, Clone, PartialEq, Eq)]
  pub enum ArrayIndex {
      Static(u32),
      Dynamic(Box<Expr>),
  }

  #[derive(Debug, Clone, PartialEq, Eq)]
  pub enum ColSel {
      Bit(u32),
      Range { hi: u32, lo: u32 },
      Dynamic(Box<Expr>),
  }
  ```
- `Expr` 新增变体（并在 `Expr::span()` 中覆盖）：
  ```rust
  Index2D {
      name: String,
      row: ArrayIndex,
      col: ColSel,
      span: Span,
  },
  ```

#### 3.2.2 语法解析（`src/frontend/parser.rs`）
- **`stmt_parser`**：
  `lvalue` 匹配 `ident` 后跟 0 个、1 个或 2 个 `[uint]` / `[uint:uint]` 选择器：
  - 0 个 → `sel: None`
  - 1 个 → `sel: Some(LvalueSel::One(s1))`
  - 2 个：
    - 若 `s1` 为 `BitSel::Index(row)` → `sel: Some(LvalueSel::Two { row, col: s2 })`
    - 若 `s1` 为 `BitSel::Range { .. }` → 返回 `Rich::custom(span, "cannot slice outer dimension of 2D array")`
- **`expr_parser`**：
  `signal_ref` 匹配 `ident` 后跟 0 个、1 个或 2 个 `[hi:lo]` / `[expr]` 选择器：
  - 0 个 → `Expr::Ref { name, sel: None, span }`
  - 1 个 → 保持现有规则（静态范围或无位宽整数字面量产出 `Expr::Ref`，其他表达式产出 `Expr::DynIndex`）
  - 2 个：
    - 若第 1 个选择器是 `[hi:lo]` → 返回 `Rich::custom(span, "cannot slice outer dimension of 2D array")`
    - 否则第 1 个选择器按无位宽整数字面量 / 一般表达式映射为 `ArrayIndex::Static(u32)` / `ArrayIndex::Dynamic(Box<Expr>)`；第 2 个选择器按范围 / 无位宽整数字面量 / 一般表达式映射为 `ColSel::Range` / `ColSel::Bit` / `ColSel::Dynamic`；产出 `Expr::Index2D`。
- **`src/frontend/library.rs`**：
  `eval_expr_to_aig` 增加 `Index2D { name, .. } => Err(format!("bit-select not allowed in cell function on '{}'", name))`。

#### 3.2.3 展开与位宽检查（`src/frontend/elaborate.rs`）

##### 数据结构
将 `decl_widths: HashMap<String, Width>` 替换为 `decl_shapes: HashMap<String, SignalShape>`：

```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SignalShape {
    Bit,
    Vector { hi: u32, lo: u32 },
    Array2D {
        row_hi: u32,
        row_lo: u32,
        bit_hi: u32,
        bit_lo: u32,
    },
}
```

新增 `signals_2d: HashMap<(String, u32, u32), Edge>` 专门保存二维数组每一位 `(name, row, bit)` 的驱动 `Edge`，不与一维的 `bit_key(name, i)` 混存，杜绝命名冲突。显示标签函数为 `bit_label_2d(name, r, b) -> format!("{name}[{r}][{b}]")`。

##### 阶段 1：预扫描 `prescan_intermediates`
遍历 `program.stmts`，忽略已在 `decl_shapes` 中声明的 `input` / `output`：

1. **识别二维中间变量（仅双下标触发）**：
   - 先收集所有至少出现过一次 `LvalueSel::Two { .. }` 赋值的未声明名字集合 `is_2d`。
   - 对每个 `name ∈ is_2d`：
     - 从全部 `LvalueSel::Two { row, col }` 与 `LvalueSel::One(BitSel::Index(row))` 中聚合行号范围 `(row_lo, row_hi)`。
     - 从全部 `LvalueSel::Two { col, .. }` 中聚合统一的第二维位宽范围 `(bit_lo, bit_hi)`（`Index(b)` 为 `(b, b)`，`Range { hi, lo }` 规范化为 `(lo.min(hi), lo.max(hi))`）。
     - 登记 `decl_shapes[name] = SignalShape::Array2D { row_hi, row_lo, bit_hi, bit_lo }` 并加入 `intermediates`。
     - 若该名字同时存在非法左侧形式（`arr = ...;` 或 `arr[hi:lo] = ...;`），预扫描跳过其边界收集，留待阶段 2 按精确 span 报错。
2. **识别一维多 bit 中间变量（保持原语义）**：
   - 对不在 `is_2d` 中的未声明名字，按原有逻辑汇总 `LvalueSel::One(sel)` 登记为 `SignalShape::Vector { hi, lo }`。
   - 因此仅出现单下标的 `t[0] = a[3:0];` 仍被识别为一维向量并立即触发 `width mismatch`。

##### 阶段 2：赋值处理 `assign_stmt`
1. 若 `name` 在 `inputs` 中 → 报 `cannot assign to input '{name}'`（优先于一切形态检查）。
2. 若 `name` 不在 `decl_shapes` 中（仅无下标赋值）→ 调用 `define_intermediate`（同原有逻辑）。
3. 若 `target_shape` 为 `SignalShape::Bit` 或 `SignalShape::Vector`：
   - 若 `s.lhs.sel` 为 `Some(LvalueSel::Two { .. })` → 报 `signal '{name}' is not a 2D array; cannot use 2D indexing`。
   - 否则沿用原有标量 / 一维向量处理逻辑。
4. 若 `target_shape` 为 `SignalShape::Array2D { row_hi, row_lo, bit_hi, bit_lo }`：
   - `None` → 报 `2D array '{name}' requires row index on lhs`。
   - `Some(LvalueSel::One(BitSel::Range { .. }))` → 报 `cannot slice outer dimension of 2D array '{name}'`。
   - `Some(LvalueSel::One(BitSel::Index(row)))` → 目标位为 `(row, b)`，`b ∈ bit_lo..=bit_hi`，`lhs_width = bit_hi - bit_lo + 1`。
   - `Some(LvalueSel::Two { row, col })` → `col` 规范化为 `(lo, hi)`，目标位为 `(row, b)`，`b ∈ lo..=hi`，`lhs_width = hi - lo + 1`。
   - **严格位宽检查**：若 `!rhs_ty.flex && rhs_ty.width > lhs_width`，报 `width mismatch: lhs is {lhs_width} bits, rhs is {rhs_ty.width} bits`。
   - **重复赋值检查**：任一 `(name, row, b)` 已在 `signals_2d` 中，报 `duplicate assignment to intermediate signal '{name}[{row}][{b}]'`（统一覆盖同位重复、切片重叠、整行与按位混写）。
   - **求值与别名**：按上下文位宽 `lhs_width` 调用 `self.eval(&s.rhs, lhs_width)`（右侧较窄则零扩展，算术如 `arr[0][4:0] = a[3:0] + b[3:0];` 保留进位），逐位写入 `signals_2d` 并调用 `self.record_net_alias(bit_label_2d(name, row, b), bit)`（`eco_` 开头时自动在 report 与 Tcl 中显示为 `eco_xxx[r][b]` 并与 `--prefix` 联动）。

##### 类型检查 `ty` 与求值 `eval`
抽取辅助方法：
- `get_bit_2d(&self, name, row, bit, span) -> Result<Edge, OptCellsError>`：查 `signals_2d`，缺失时报 `signal '{name}[{row}][{bit}]' used before assignment`。
- `select_row_slice(&mut self, name, shape, row: &ArrayIndex, b_lo, b_hi, span) -> Result<Vec<Edge>, OptCellsError>`：
  - `ArrayIndex::Static(r)`：返回 `(b_lo..=b_hi)` 对应的 `get_bit_2d(name, r, b, span)`。
  - `ArrayIndex::Dynamic(r_idx)`：按自定位宽求值 `r_idx` 得 `idx_bits`；对每个 `b ∈ b_lo..=b_hi`，构造长度 `row_hi + 1` 的查找表（`0..row_lo` 填 `const0`，`row_lo..=row_hi` 填 `get_bit_2d(name, r, b, span)`），调用 `bitvec::select(&mut self.aig, &table, &idx_bits)`。

全部表达式读取形式与检查规则汇总如下（记 `W = bit_hi - bit_lo + 1`）：

| 表达式 | 目标为 `Array2D` 时的类型与行为 | 目标非 `Array2D` |
|---|---|---|
| `arr` | 报错：`2D array 'arr' requires an index` | 原有一维/标量逻辑 |
| `arr[hi:lo]` | 报错：`cannot slice outer dimension of 2D array 'arr'` | 原有一维切片逻辑 |
| `arr[i]` | 校验 `row_lo <= i <= row_hi`（否则报 `row index {i} out of range [{row_hi}:{row_lo}]`）；宽 `W`；调用 `select_row_slice(..., Static(i), bit_lo, bit_hi)` | 原有一维按位读取 |
| `arr[idx]` | 校验 `ty(idx)`；宽 `W`；调用 `select_row_slice(..., Dynamic(idx), bit_lo, bit_hi)`（越界读 0） | 原有一维动态按位读取（宽 1） |
| `arr[r][b]` | 校验 `r` 与 `bit_lo <= b <= bit_hi`（否则报 `bit index {b} out of range [{bit_hi}:{bit_lo}]`）；宽 `1`；`select_row_slice(..., r, b, b)` | 报错：`signal '...' is not a 2D array; cannot use 2D indexing` |
| `arr[r][hi:lo]` | 规范化 `(l2, h2)`，校验 `bit_lo <= l2 && h2 <= bit_hi`（否则报 `slice [{h2}:{l2}] out of range [{bit_hi}:{bit_lo}]`）；宽 `h2 - l2 + 1`；`select_row_slice(..., r, l2, h2)` | 同上 |
| `arr[r][c_idx]` | 校验 `r` 与 `ty(c_idx)`；宽 `1`；先 `select_row_slice(..., r, bit_lo, bit_hi)` 得整行，前面补 `bit_lo` 个 `const0`，再调用 `bitvec::select` 按 `c_idx` 选 1 bit（越界读 0） | 同上 |

所有读取均按目标上下文位宽 `w` 调用 `bitvec::resize`。注意：对稀疏行或部分赋值行（如 `arr[0][3:0] = a; arr[1][1:0] = b;`），仅读取已赋值的位/切片（如 `arr[1][1:0]` 或 `arr[idx][1:0]`）合法，读取触及未赋值位（如 `arr[1]`、`arr[1][2]`、`arr[idx]`、`arr[idx][2]`、`arr[1][c_idx]`）均报 `used before assignment`。

## 4. 验证计划

1. **单元测试**：
   - `src/frontend/parser.rs`：
     - 需求 1：`4'b15`、`4'b2`、`4'd9a`、`8'hZZ`、`4'b1_0`、`4'o7`、`4'x1`、`4'b`、`4'`、`0'b0`、`4'b10101`、`4'd16`、`4'h1f`、`99999999999'b1`、`64'h10000000000000000`、`0x10`、`123abc`、`a[99999999999]`、`input a[99999999999:0];`、`{4'b15, a}` 均返回清晰的 `ParseDsl` 错误且 span 准确；大小写进制 `4'B0101`、`8'Hff`、`6'D42` 与 `64'hffffffffffffffff`、`128'd0` 正常解析。
     - 需求 2：`arr[0][3:0] = x;`、`arr[0][1] = x;`、`arr[i][j]`、`arr[i][3:1]`、`arr[idx][j]`、`arr[idx][3:1]`、`arr[i][c_idx]`、`arr[idx1][idx2]` 正确解析；`arr[1:0][2] = x;` 与 `arr[1:0][2]` 报解析错误。
   - `src/frontend/elaborate.rs`：
     - 二维数组双下标定义 + 同数组整行赋值 + 进位保留（`arr[0][4:0] = a + b; arr[1] = c + d;`）；
     - 全部静态与动态读取组合（`arr[i]`、`arr[idx]`、`arr[i][j]`、`arr[i][hi:lo]`、`arr[idx][j]`、`arr[idx][hi:lo]`、`arr[i][c_idx]`、`arr[idx1][idx2]`），含非零下界 `row_lo > 0` / `bit_lo > 0` 与单 bit 元素 `arr[0][0]`；
     - 严格位宽检查：仅单下标 `t[0] = a[3:0];` 仍报 `width mismatch`；二维整行/按位/切片右侧过宽报 `width mismatch`；比较运算中 `arr[0]` 与不同宽信号比较报 `width mismatch`；
     - 错误路径：重复位/切片重叠/整行与按位混写、读取未赋值位/稀疏行、`arr` 裸引用与 `arr[hi:lo]` 外维切片、行/位越界、对 `input`/`output`/1D 变量使用双下标；
     - `eco_` 二维中间变量别名记录为 `eco_m[r][b]`。
   - `src/frontend/library.rs`：单元库 `function` 中出现 `4'b15` 返回 `ParseLibrary` 错误而非 panic；出现 `a[0][1]` 被拒绝。
2. **集成与 CLI 测试**：
   - 新增或扩展 `tests/dsl_extensions.rs`：穷举仿真验证 AIG 与 mapped netlist 等价于整数参考模型（涵盖二维数组查找表、动态行/列下标、分片与整行混合赋值、与拼接/算术组合、`eco_` + `--prefix` Tcl 输出），并运行真实二进制验证 `4'b15` 等非法数字输出清晰错误到 stderr 且以退出码 1 结束（不崩溃）。
3. **回归与文档**：
   - 更新 `README.md` 补充向量字面量大小写/严格位宽规则与二维中间变量数组说明。
   - 执行 `cargo fmt --all -- --check`、`cargo clippy --all-targets -- -D warnings`、`cargo test --all-targets`。
