# DSL 注释、Tcl 独立输出、多比特中间变量与位拼接 — Design Spec

**Date**: 2026-12-02
**Status**: Proposed

## 1. 目标

对 `opt-cells` 做四项实用增强：

1. **DSL 注释语法**：支持 C / Verilog 风格单行注释 `// ...` 和多行块注释 `/* ... */`。
2. **Tcl 脚本独立输出**：新增 CLI 参数 `-t, --tcl <FILE>`，将纯 Tcl 脚本写入指定文件，主报告（stdout / `-o` / `-q`）行为不变。
3. **多比特中间变量表示**：不新增声明关键字，允许在未声明中间变量的赋值左侧使用位/切片下标（如 `tmp[3:0] = ...;`、`tmp[0] = ...; tmp[1] = ...;`），显式控制中间变量位宽并支持分位/分片组装。
4. **位拼接运算**：支持表达式中的位拼接 `{a, b, c}` 和重复拼接 `{N{a, b}}`（支持嵌套）。

不在范围内：`#` 注释、块注释嵌套、`wire` 显式声明关键字、赋值左侧拼接（如 `{c, s} = a + b;`）、TOML 单元库 `function` 字段中的注释或拼接。

## 2. 总体方案

四项增强集中在前端（`src/frontend/`）和输出层（`src/cli.rs`、`src/main.rs`、`src/lib.rs`、`src/report/mod.rs`），`aig`、`match_npn`、`mapper` 不变。

- 注释通过 `parse_program` 入口的字节保长预处理清除，不增加 `chumsky` 解析器的递归栈帧，也不破坏 `ariadne` 的字节偏移与行号。
- `-t, --tcl` 通过 `lib.rs` 暴露结构化返回值 `RunOutput` 获取纯 Tcl，复用 `report::render_tcl`，保留原 `run_pipeline` 签名向后兼容。
- 多比特中间变量在 `elaborate` 中采用“先预扫描左侧位范围、再按序展开”的两阶段方式，与已声明向量共享位宽/越界/重复赋值检查和 `eco_` 别名机制。
- 位拼接与重复拼接作为 `Expr` 的新变体，按 Verilog 自定位宽、高位在左的语义展开为 1-bit AIG 向量。

## 3. 详细设计

### 3.1 DSL 注释语法（`src/frontend/parser.rs`）

在 `parse_program(source, source_name)` 开头调用 `strip_comments(source, source_name) -> Result<String, OptCellsError>`，把返回的字符串交给 `program_parser()`。

扫描规则（按字节扫描 `source.as_bytes()`；`/`、`*`、`\r`、`\n` 均为单字节 ASCII，不会出现在多字节 UTF-8 序列内部）：

- 遇到 `//`：进入行注释，跳过至 `\n` 或 EOF；期间除 `\r`、`\n` 外的每个字节替换为 `b' '`（`0x20`）。
- 遇到 `/*`：记录起始字节位置 `start`，进入块注释，向后查找第一个 `*/`（遵循 C / Verilog 标准，**不嵌套**）；起止标记与注释体中除 `\r`、`\n` 外的每个字节均替换为 `b' '`。
- 到达 EOF 仍未遇到 `*/`：返回 `OptCellsError::ParseDsl`，`message` 为 `"unterminated block comment"`，`span` 为 `Span::new(start, start + 2)`（精确指向未闭合的 `/*`），`source_text` 传原始 `source`。
- 其余字节原样保留。

关键不变式与边界：

- 输出字节长度与原始 `source` 完全一致、换行位置完全一致，即使注释包含中文等 UTF-8 多字节字符，`ariadne` 报错位置在原始源码中仍然精确。
- `// /*` 按行注释处理，不会开启块注释；`/* // */` 按块注释处理，到 `*/` 结束。
- `a/*c*/b` 替换为空格后成为两个独立 token（与 C / Verilog 一致）。
- 仅由注释和空白组成的位置（文件头、声明间、语句间、表达式内部、文件尾，以及整文件只有注释/空白）均合法；`program_parser` 在 `end()` 前允许空白。
- 单元库 TOML 中的 `function` 仍直接调用 `expr_parser()`，不经过 `strip_comments`。

### 3.2 CLI `-t, --tcl <FILE>` 与 Rust API

涉及文件：`src/cli.rs`、`src/report/mod.rs`、`src/lib.rs`、`src/main.rs`。

- **`src/cli.rs`**：`Args` 增加：
  ```rust
  /// Write Tcl script to file.
  #[arg(short = 't', long = "tcl")]
  pub tcl: Option<String>,
  ```
- **`src/report/mod.rs`**：
  - 新增 `pub fn render_report_and_tcl(r: &ReportInput) -> (String, String)`：调用一次 `render_tcl(r)` 生成纯 Tcl 文本，嵌入报告的 `Tcl script` 段，并同时返回 `(report, tcl)`。两者逐字节一致，无重复渲染。
  - 保留 `pub fn render(r: &ReportInput) -> String`，内部委托给 `render_report_and_tcl(r).0`。
- **`src/lib.rs`**：
  - 新增公开结构体与函数：
    ```rust
    pub struct RunOutput {
        pub report: String,
        pub tcl: String,
        pub display_names: HashMap<String, String>,
        pub total_cells: usize,
    }

    pub fn run_pipeline_detailed(inputs: RunInputs) -> Result<RunOutput, OptCellsError>
    ```
  - 保留 `pub fn run_pipeline(inputs: RunInputs) -> Result<(String, HashMap<String, String>), OptCellsError>`，委托给 `run_pipeline_detailed`，保证现有 Rust 调用方与测试零改动。
- **`src/main.rs`**：
  - 改用 `run_pipeline_detailed`。
  - 当输入读取、解析、展开、映射或 `--prefix` 校验失败时，渲染错误到 `stderr` 并以退出码 `1` 返回，不创建或覆盖 `-o`、`-t` 指定的文件。
  - 成功时：
    - 若指定 `-t <FILE>`，将 `output.tcl` 写入 `<FILE>`（仅含 `create_cell` / `create_net` / `connect_net` 命令，无报告标题和分隔线；0 cell 时写入空文件）。
    - 主报告输出保持原有行为：`--quiet` 输出 `format!("total cells: {}\n", output.total_cells)`，否则输出 `output.report`；指定 `-o <FILE>` 则写入该文件，否则输出到 stdout。
    - `-t` 与 `-q`、`-o`、`-p` 可任意组合使用（例如 `-q -t eco.tcl` 在 stdout 打印 cell 总数并将 Tcl 写入 `eco.tcl`）。
    - 写 `-o` 或 `-t` 文件失败时，向 `stderr` 打印 `error: failed to write '<path>': <err>` 并以退出码 `1` 退出（替换原有 `-o` 的 `.expect("write")`）。

### 3.3 多比特中间变量（`src/frontend/elaborate.rs`）

不新增关键字，在 `elaborate` 中处理完 `program.decls` 后、执行 `program.stmts` 前增加预扫描阶段：

1. **阶段 1：预扫描带下标/切片的中间变量**
   - 遍历 `program.stmts`，忽略已在 `decl_widths` 中声明的 `input` / `output`。
   - 对所有至少出现过一次带 `BitSel`（`Index(i)` 或 `Range { hi, lo }`）赋值的未声明名字 `name`，收集其所有 `BitSel` 的位区间（`Index(i)` 为 `(i, i)`，`Range { hi, lo }` 规范化为 `(lo.min(hi), lo.max(hi))`），取所有区间的最小下标 `min_lo` 与最大下标 `max_hi`。
   - 将该 `name` 预先登记为 `decl_widths[name] = Width::Vector { hi: max_hi, lo: min_lo }` 并加入 `intermediates`。
   - 仅以无下标形式 `t = expr;` 赋值的未声明名字不参与预扫描，仍沿用原 `define_intermediate` 逻辑（按右侧 `natural` 决定位宽），完全向后兼容。

2. **阶段 2：按语句顺序展开赋值与引用**
   - 当 `assign_stmt` 遇到已在 `intermediates` 中的名字时：
     - 与 `output` 一样通过 `resolve_sel` 解析本次赋值的目标位列表 `targets`（LSB 在前），计算 `lhs_width = targets.len() as u32`。
     - 位宽检查：若 `!rhs_ty.flex && rhs_ty.width > lhs_width`，报 `width mismatch: lhs is {lhs_width} bits, rhs is {rhs_ty.width} bits`。
     - 重复赋值检查：检查 `targets` 中是否已有任意位存在于 `self.signals`；若有，报 `duplicate assignment to intermediate signal '{label}'`（标量为 `t`，向量位为 `t[i]`）。这同时捕获了：
       - 同位重复赋值（`t[0] = a; t[0] = b;`）
       - 重叠切片赋值（`t[2:0] = x; t[3:2] = y;`）
       - 整向量与下标混写（`t = x; t[0] = y;` 或 `t[0] = y; t = x;`）
     - 求值与记录：按上下文位宽 `lhs_width` 调用 `self.eval(&s.rhs, lhs_width)`（因此 `tmp[4:0] = a[3:0] + b[3:0];` 在 5 位上下文下求值并保留进位；`tmp[3:0] = a[1:0];` 零扩展），逐位写入 `self.signals` 并调用 `self.record_net_alias(label, bit)`（`eco_` 开头时自动注册 `eco_xxx[i]`，并与 `--prefix` 联动）。**不**调用 `self.aig.add_output`。
   - 引用端完全复用现有 `resolve_sel` 和 `ref_bits`：
     - 支持任意顺序分位/分片赋值（如 `t[1] = b; t[0] = a;`）以及先赋低位再用于计算高位（`t[0] = a; t[1] = t[0] ^ b; y = t;`）。
     - 尚未赋值的位被引用时（包括稀疏赋值 `t[0] = a; t[2] = b;` 后引用 `t`、`t[1]` 或动态下标 `t[idx]`），报 `signal 't[1]' used before assignment`；仅引用已赋值的 `t[0]` 和 `t[2]` 合法。
     - 超出 `[max_hi:min_lo]` 范围的静态下标/切片报 `out of range`。
     - 只有 1 位被下标赋值（如仅 `t[0] = a;`）时，`decl_widths["t"] = Width::Vector { hi: 0, lo: 0 }`，宽度为 1，引用 `t` 和 `t[0]` 均合法。

### 3.4 位拼接与重复拼接

涉及文件：`src/frontend/ast.rs`、`src/frontend/parser.rs`、`src/frontend/elaborate.rs`、`src/frontend/library.rs`。

- **AST（`src/frontend/ast.rs`）**：`Expr` 新增：
  ```rust
  /// Bit concatenation `{a, b, c}`, MSB first.
  Concat {
      items: Vec<Expr>,
      span: Span,
  },
  /// Replication `{count{a, b}}`: repeat the inner concatenation `count` times.
  Repeat {
      count: u32,
      items: Vec<Expr>,
      span: Span,
  },
  ```
  `Expr::span` 同步覆盖两个新变体。

- **解析（`src/frontend/parser.rs`）**：
  - 在 `expr_parser` 的 `primary` 层增加 `repeat_expr` 与 `concat_expr`（与括号、字面量、信号引用同处最高优先级）：
    - `concat_items`：逗号分隔的 1 个或多个 `expr`（不允许空 `{}` 或尾逗号 `{a,}`）。
    - `repeat_expr`：`{ <uint> { <concat_items> } }`，其中 `<uint>` 使用 `try_map` 解析为 `u32`（超出 `u32` 范围返回解析错误而非 panic）。
    - `concat_expr`：`{ <concat_items> }`。
  - 在 `choice` 中 `repeat_expr` 排在 `concat_expr` 之前：当 `{` 后是数字但不紧跟 `{`（例如 `{1'b0, a}`、`{3 + a, b}`、`{4'b1010}`）时，解析器平滑回溯到 `concat_expr`。
  - 因为两者均为 `primary`，天然支持任意嵌套（`{a, {2{b, c}}, 2'b01}`、`{{2{a}}, b}`、`{2{{a, b}, c}}`）及参与一切后续运算（算术、比较、位运算、`?:`）。

- **类型检查与展开（`src/frontend/elaborate.rs`）**：
  - 辅助函数 `concat_items_width(items, span) -> Result<u32, OptCellsError>`：
    - 逐项求 `t = self.ty(item)?`。
    - 若 `t.flex` 为真（即操作数为无位宽字面量或由无位宽字面量决定位宽的表达式，如 `{a, 0}`、`{a, b + 1}`），报 `unsized expression not allowed in concatenation; use a sized literal (e.g. 1'b0)`，span 指向该操作数。
    - 比较（`cnt == 0`、`cnt < 10`）和逻辑非（`!b`）返回 `Ty::sized(1)`（`flex = false`），因此 `{a, cnt == 0}`、`{a, !b}` 合法。
    - 累加宽度使用 `checked_add`，溢出报 `concatenation width overflow`。
  - `ty`：
    - `Expr::Concat { items, span }` → `Ok(Ty::sized(concat_items_width(items, *span)?))`。
    - `Expr::Repeat { count, items, span }` → 若 `*count == 0` 报 `replication count must be at least 1`；否则用 `count.checked_mul(unit_width)` 计算总宽（溢出报 `replication width overflow`），返回 `Ok(Ty::sized(total))`。
  - `eval(e, width)`（返回 LSB-first 的 `Vec<Edge>`）：
    - `Expr::Concat { items, .. }`：按从右到左顺序（`items.iter().rev()`），对每一项以自身自定位宽 `self.ty(item)?.width` 求值并依次 `extend` 到 `bits`（因此最左侧操作数位于最高位）；最后用 `bitvec::resize(&self.aig, bits, w)` 适配外层上下文位宽。
    - `Expr::Repeat { count, items, .. }`：先按上述方式只求值一次内层拼接得到 `unit`，再重复拷贝 `count` 份（复用同一批 AIG `Edge`，不重复构建子图），最后 `bitvec::resize` 适配外层上下文位宽。

- **单元库（`src/frontend/library.rs`）**：
  - `eval_expr_to_aig` 对 `Expr::Concat` / `Expr::Repeat` 返回错误 `"concatenation not allowed in cell function"`。

## 4. 验证计划

1. **单元测试**：
   - `src/frontend/parser.rs`：`//` 与 `/* ... */` 注释（含中文注释、跨行注释、`// /*` 与 `/* // */`、token 间注释 `a/*c*/b`、未闭合块注释报错与精确 span、后续语法错误 span 偏移准确性）；`{a, b}`、`{a}`、`{N{a}}`、`{N{a, b}}`、嵌套拼接、`{1'b0, a}` 回溯、非法空 `{}` 与超大 `N`。
   - `src/frontend/elaborate.rs`：带下标/切片中间变量（显式拓宽保留进位、分位/分片、乱序、增量引用、`eco_` 别名、单 bit 下标、重复位报错、重叠切片报错、整向量与下标混写报错、未赋值位报错、稀疏空洞报错、位宽不匹配报错）；拼接与重复拼接（高位在左位序、外层零扩展、无位宽操作数报错、`count == 0` 报错）。
   - `src/frontend/library.rs`：单元库 `function` 拒绝拼接/重复拼接。
   - `src/report/mod.rs`：`render_report_and_tcl` 返回的报告与 `render` 一致、Tcl 与 `render_tcl` 一致。
2. **集成与 CLI 测试**：
   - 新增 `tests/dsl_extensions.rs`：按 `tests/dsl_arith.rs` 的穷举仿真模式，同时验证 AIG 与 mapped netlist 对整数参考模型的等价性（覆盖注释、多比特中间变量、拼接与重复拼接及它们的组合，以及 `eco_` 别名与 `--prefix` 联动）。
   - 真实可执行文件测试 `-t` / `--tcl`：单独使用、与 `-o` / `-q` / `-p` 组合、0-cell 输出、流水线报错时不产生文件、写入不可达路径返回退出码 1。
3. **回归与文档**：
   - 运行 `cargo fmt --all -- --check`、`cargo clippy --all-targets -- -D warnings`、`cargo test --all-targets`（确认现有 golden 与全部测试通过）。
   - 更新 `README.md` 记录注释语法、`-t/--tcl` 参数、多比特中间变量切片赋值和位拼接语法。
