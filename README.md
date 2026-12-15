# opt-cells

`opt-cells` 是一个 Rust 实现的组合逻辑映射工具。它读取自定义 DSL 描述的布尔逻辑和 TOML 格式的单元库，将逻辑映射为以最少 cell 数为目标的单元级实现，并输出文本报告、ECO Tcl 脚本和 cell usage 统计。

项目定位是一个轻量但工程化的逻辑综合子集：它不解析 Verilog/Liberty，也不做时序、面积或延迟优化，当前优化目标只关注 cell 数。

## 主要功能

- 支持命令行工具 `opt-cells`，也提供可复用的 Rust library pipeline。
- 支持 DSL 语言服务器及 VS Code 扩展，见[编辑器配置](#编辑器配置windows-x64)。
- 支持自定义 DSL 描述组合逻辑，包括 `//` / `/* ... */` 注释、标量/向量输入输出、位选择、动态下标 `bitmap[idx]`、位拼接 `{a, b}` 与重复拼接 `{N{a, b}}`、向量比较（`== != < <= > >=`）、无符号算术（`+ - *`）、多 bit 赋值、多 bit 中间信号（支持按位/切片赋值）、二维中间信号数组（`arr[i][j]`、`arr[i][hi:lo]`，支持静态/动态行列下标）和三目选择。
- 支持 TOML 单元库，cell 的逻辑函数复用同一套表达式语法。
- 基于 AIG、k-cut 枚举、NPN canonical matching 和两阶段 DP covering 进行 cell 映射。
- 严格区分“cell 内建反相”和“额外插入反相器”：额外反相必须由真实 `INV` cell 实现并计入 cell 数。
- 输出 human-readable mapping report，包含 mapped netlist、ECO Tcl script 和 cell usage，也支持用 `-t, --tcl` 将纯 Tcl 脚本单独写入指定文件。
- 新建的 cell 和 net 统一带 `eco_` 前缀，可用 `--prefix` 为每次运行追加自定义标记（`eco_<PREFIX>_`）。
- cell 实例名只保留 cell 的功能码：`AO21D0BWP7T40P140` 的实例是 `eco_AO21_u0`。
- 带有 unit tests、golden tests、property tests 和 GitHub Actions CI。

## 项目结构

```text
src/
  cli.rs                 # clap 命令行参数定义
  main.rs                # CLI 入口：读文件/stdin、运行 pipeline、写 stdout/文件
  lsp/                   # 语言服务器、文档分析与编辑功能
  lib.rs                 # run_pipeline，对外复用入口
  error.rs               # 统一错误类型和 ariadne 诊断渲染
  frontend/
    parser.rs            # DSL 表达式、声明和语句解析
    ast.rs               # DSL AST
    elaborate.rs         # DSL AST 展开为 AIG
    library.rs           # TOML 单元库加载和 truth table 计算
  aig/
    builder.rs           # AIG 构建、hash-consing 和基本布尔 lowering
    bitvec.rs            # 字级运算（加减乘、比较、MUX 树）到 1-bit AIG 的展开
    cuts.rs              # k-cut 枚举
    truth_table.rs       # truth table 运算
  match_npn/
    canonical.rs         # NPN canonical form
    index.rs             # 单元库 NPN 匹配索引
  mapper/
    phase1.rs            # bottom-up cost estimation
    phase2.rs            # top-down commit 生成 mapped netlist
    netlist.rs           # 映射后 netlist 数据结构
  report/
    mod.rs               # 文本报告和 Tcl 渲染

tests/
  fixtures/              # DSL、library、golden report、参考 Tcl
  *.rs                   # integration/property/behavior tests

workspace/
  STATE_3.dsl            # 示例输入
  lib/basic.toml         # 示例标准单元风格库
```

## 构建与运行

### 环境要求

- Rust 1.75 或更新版本
- Cargo

项目使用 Rust 2021 edition。依赖包括 `clap`、`serde`、`toml`、`chumsky`、`ariadne`、`thiserror` 等。

### 构建

```powershell
cargo build --release
```

### 查看帮助

```powershell
cargo run -- --help
```

CLI 参数由 `clap` 生成，核心参数如下：

| 参数 | 说明 |
|---|---|
| `<INPUT>` | DSL 输入文件路径；传 `-` 时从 stdin 读取 |
| `-l, --library <FILE>` | TOML 单元库路径，默认是 `./lib/basic.toml` |
| `-o, --output <FILE>` | 将报告写入文件，默认输出到 stdout |
| `-t, --tcl <FILE>` | 将纯 Tcl 脚本写入指定文件（不影响 stdout / `-o` / `-q` 报告输出） |
| `-q, --quiet` | 只输出总 cell 数摘要 |
| `-p, --prefix <PREFIX>` | 自定义名称前缀：新建的 cell 和 net 由 `eco_*` 改为 `eco_<PREFIX>_*`；只能包含字母、数字和下划线 |
| `-h, --help` | 显示帮助 |
| `-V, --version` | 显示版本 |

仓库中没有 `./lib/basic.toml`，示例运行时建议显式传入 `-l`。

## 编辑器配置（Windows x64）

`opt-cells-lsp` 通过标准输入输出与编辑器通信。打开本地 `.dsl` 文件时由编辑器启动，提供语法和语义诊断、语义高亮、补全、悬停、定义、引用、同名符号高亮、大纲和重命名。分析范围是当前文件，无需加载单元库。生成 Tcl 仍使用 `opt-cells` 命令。

### VS Code

1. 在仓库根目录运行下面的 PowerShell 命令。已有 `target/release/opt-cells-dsl.vsix` 时可跳过前两行。首次打包需要 Rust、Node.js 22 或更高版本和 npm。

   ```powershell
   npm.cmd --prefix .\editors\vscode ci --ignore-scripts
   npm.cmd --prefix .\editors\vscode run package:windows
   code --install-extension .\target\release\opt-cells-dsl.vsix --force
   code .\tests\fixtures\inputs\nand.dsl
   ```

2. 右下角应显示 **Opt Cells DSL**。如果已有其他扩展关联了 `.dsl`，单击语言模式，选择 **Opt Cells DSL**。也可以在设置的 `files.associations` 对象中加入 `"*.dsl": "opt-cells-dsl"`。
3. 扩展内置语言服务器。更新服务器后，重新打包、安装，再执行 `Developer: Reload Window`。从扩展 0.2.0 开始，DSL 默认启用语义高亮。服务器启动前，扩展通过 TextMate 提供基础着色。

### Winc

1. 在仓库根目录运行 `cargo build --locked --release --bin opt-cells-lsp`。已有可执行文件时可跳过。
2. 在 Windows 用户配置 `%APPDATA%\winc\config.json` 中合并以下字段，保留已有的 `editor`、`lsp.servers` 和其他语言配置。将命令中的路径改为本机的绝对路径。也可以在「设置 → 模块」开启语言服务器，然后在「设置 → 语言服务器」为 D 添加自定义命令。

   ```json
   {
     "editor": {
       "extensionLanguages": { "dsl": "d" }
     },
     "lsp": {
       "enabled": true,
       "commands": {
         "d": "D:/rust-proj/opt-cells/target/release/opt-cells-lsp.exe --dsl-only"
       }
     }
   }
   ```

3. 保存配置，重新打开 Winc 和 `tests/fixtures/inputs/nand.dsl`。若出现项目启用提示，确认程序路径后选择「启用」。单击状态栏的服务器可查看问题或重启服务。

Winc 0.2.991 借用 D 模式启动服务器，状态栏显示 D 属于正常情况。服务器启动后，Winc 会把 DSL 语义高亮叠加到 D 的基础着色上。已有上述配置时，更新程序后重启语言服务器即可。若 Windows 在构建时提示程序被占用，先退出使用该程序的编辑器再构建。

`--dsl-only` 让本服务器忽略其他后缀。若已有 D 语言服务器，请保留原命令并使用命令数组。Winc 只采用第一个支持语义高亮的服务器，其他 D 服务器也可能收到 `.dsl` 文件。执行 `cargo clean` 会删除 `target` 中的程序，之后需要重新构建。

### 验证语法高亮

将下面的内容保存为 `colors.dsl`。无需选中符号，服务器会自动标记关键字、注释、数字、运算符和信号。

```text
// 比较低四位
input a, b, data[7:0];
output y;
tmp = a & b;
y = tmp | (data[3:0] == 4'hF);
```

输入 `a`、`b`、`data` 标为只读参数（`parameter.readonly`），输出 `y` 标为属性（`property`），中间信号 `tmp` 标为变量（`variable`）。具体颜色由编辑器主题决定，部分主题会对不同类型使用相同颜色。

在 VS Code 中，按 `Ctrl+Shift+P` 运行 `Developer: Inspect Editor Tokens and Scopes`，单击信号查看语义类型。若只有 TextMate 规则，请确认已更新扩展、语言模式为 **Opt Cells DSL**，且 `editor.semanticHighlighting.enabled` 已开启。想在深色主题下明确区分三类信号，可以把以下配置合并到 `settings.json`，规则仅作用于此 DSL。

```json
{
  "editor.semanticTokenColorCustomizations": {
    "rules": {
      "parameter.readonly:opt-cells-dsl": "#4EC9B0",
      "property:opt-cells-dsl": "#DCDCAA",
      "variable:opt-cells-dsl": "#9CDCFE"
    }
  }
}
```

### 验证诊断和补全

把下面的内容保存为 `demo.dsl`。

```text
input a, b;
output y;
tmp = a & b;
y = tmp | missing;
```

最后一行应提示 `undefined signal 'missing'`。删除 `missing`，在 `|` 后、分号前按 `Ctrl+Space`，应看到 `a`、`b` 和 `tmp`。选择 `a` 后错误消失。在 VS Code 中把光标移到最后一行的 `tmp`，按 `F12` 可跳到定义，按 `F2` 可重命名。

## 快速开始

### 1. NAND 示例

输入 DSL：

```text
input a, b;
output y;
y = !(a & b);
```

运行：

```powershell
cargo run -- tests/fixtures/inputs/nand.dsl -l tests/fixtures/libs/basic.toml
```

输出报告会包含：

```text
Total cells used : 1

Mapped netlist
---------------------------------------------------------------
  u0 : NAND2  (a=a, b=b)  -> y

Tcl script
---------------------------------------------------------------
create_cell     eco_NAND2_u0                           [get_lib_cells */NAND2]

connect_net     a                                      [get_pin eco_NAND2_u0/a]
connect_net     b                                      [get_pin eco_NAND2_u0/b]
connect_net     y                                      [get_pin eco_NAND2_u0/y]

Cell usage
---------------------------------------------------------------
  NAND2 x 1
```

因为库中有 `NAND2`，工具会使用一个 native NAND cell，而不是 `AND2 + INV`。

### 2. 输出到文件

```powershell
cargo run -- tests/fixtures/inputs/nand.dsl `
  -l tests/fixtures/libs/basic.toml `
  -o report.txt
```

如果只需要把纯 Tcl 脚本部分单独落盘（不含报告标题和分隔线），使用 `-t, --tcl`：

```powershell
cargo run -- tests/fixtures/inputs/nand.dsl `
  -l tests/fixtures/libs/basic.toml `
  -q -t eco.tcl
```

`-t` 可与 `-o`、`-q`、`-p` 任意组合；上述命令会在 stdout 打印 `total cells: 1`，同时将纯 Tcl 命令写入 `eco.tcl`。

### 3. 只输出 cell 数

```powershell
cargo run -- tests/fixtures/inputs/nand.dsl `
  -l tests/fixtures/libs/basic.toml `
  --quiet
```

输出：

```text
total cells: 1
```

### 4. 从 stdin 读取

```powershell
"input a, b; output y; y = !(a & b);" | cargo run -- - -l tests/fixtures/libs/basic.toml
```

### 5. 使用 workspace 示例库

```powershell
cargo run -- workspace/STATE_3.dsl -l workspace/lib/basic.toml
```

`workspace/lib/basic.toml` 包含一组标准单元风格命名的示例 cell，例如 `INVD0BWP7T40P140`、`AN2D0BWP7T40P140`、`MUX2D0BWP7T40P140`、`XOR4D0BWP7T40P140` 等。

这类名字在实例名中只保留功能码，例如 `AN2D0BWP7T40P140` 的实例是 `eco_AN2_u0`，见[实例名中的功能码](#实例名中的功能码)。

### 6. 自定义名称前缀

多份 ECO 脚本要落到同一个设计时，用 `-p, --prefix` 给每次运行新建的 cell 和 net 加上各自的标记，避免重名：

```powershell
cargo run -- tests/fixtures/inputs/nand.dsl `
  -l tests/fixtures/libs/basic.toml `
  --prefix test
```

Tcl 中新建的名字由 `eco_` 变为 `eco_test_`：

```text
create_cell     eco_test_NAND2_u0                      [get_lib_cells */NAND2]

connect_net     a                                      [get_pin eco_test_NAND2_u0/a]
connect_net     b                                      [get_pin eco_test_NAND2_u0/b]
connect_net     y                                      [get_pin eco_test_NAND2_u0/y]
```

完整规则见 [Tcl 命名规则](#tcl-命名规则)。

## DSL 语法

DSL 用来描述组合逻辑。所有声明必须出现在赋值语句之前。

### 注释

支持 C / Verilog 风格注释：

```text
// 单行注释，直到行尾
/* 多行块注释，
   不支持嵌套 */
```

注释可以出现在文件头尾、声明与语句之间以及表达式内部。

### 声明

```text
input a, b, c;
input state[5:0];

output y;
output decoded;
output out_bus[3:0];
```

说明：

- `input` 和 `output` 支持多个逗号分隔的名字。
- 位宽写法是 `[hi:lo]`，内部会展开为单 bit 信号。

### 赋值

```text
y = !(a & b);
decoded = (state == 6'b101011);
out_bus[0] = a ^ b;
out_bus[1] = sel ? a : b;
sum[4:0] = a_bus[3:0] + b_bus[3:0];
hit = bitmap[idx] & (cnt < 10);
```

赋值目标可以是：

- 已声明的标量输出，例如 `y`
- 已声明向量输出的某一位、某一段或整体，例如 `out_bus[0]`、`out_bus[3:2]`、`out_bus`
- 未声明的中间信号，例如 `tmp = a & b;`、`t = a_bus + b_bus;`
- 未声明多 bit 中间信号的位或切片，例如 `sum[4:0] = a[3:0] + b[3:0];`、`bus[0] = a; bus[3:1] = b[2:0];`
- 未声明二维中间信号数组的位、切片或整行，例如 `mat[0][3:0] = a + b;`、`mat[1] = {1'b0, a ^ b};`、`mat[2][1:0] = a[1:0] & b[1:0];`

未声明的名字若仅以整体赋值（不带下标），位宽由右侧表达式决定（无位宽整数不会把它撑到 32 位：`t = a_bus + 1` 与 `a_bus` 同宽，`t = 5` 是 3 位）；若在赋值左侧仅使用单下标 `[i]` 或 `[hi:lo]`，它为一维多 bit 中间信号，位宽范围由全部赋值语句中出现的最小到最大位下标决定，可按任意顺序分位/分片赋值，并显式指定上下文位宽（如 `sum[4:0] = a[3:0] + b[3:0];` 保留进位）。多 bit 中间信号之后可以写 `t[3]`、`t[2:0]` 或整体 `t`（引用尚未赋值的位会报错）。

当某个未声明的名字在赋值左侧至少出现一次双下标 `arr[i][j]` 或 `arr[i][hi:lo]` 时，它会被推断为二维中间信号数组：第二维统一采用所有双下标赋值中的最小到最大位下标范围，之后允许用 `arr[k] = ...;` 进行整行赋值，并按该统一第二维位宽执行严格位宽检查（右侧显式位宽更宽报 `width mismatch`，更窄时零扩展）。若未声明的名字只在赋值左侧出现单下标，则始终保持为一维位向量。

普通中间信号名主要用于后续表达式引用，不会默认出现在报告/Tcl 中；如果中间信号名以 `eco_` 开头，它会作为内部 net alias 出现在报告和 Tcl 中（一维多 bit 为 `eco_xxx[i]`，二维数组为 `eco_xxx[r][b]`）。

同一个输出 bit、一维中间信号 bit 或二维数组元素 `(row, bit)` 只能赋值一次，`input` 不能被赋值。

示例：

```text
input a, b, c;
output y;

eco_ab = a & b;
y = eco_ab | c;
```

报告/Tcl 中会优先使用 `eco_ab` 作为该中间 net 的名称。传入 `--prefix test` 时这个名字是 `eco_test_ab`：DSL 里仍然写 `eco_ab`，开头的 `eco_` 会换成本次运行的完整前缀。

### 表达式

支持的表达式形式：

| 语法 | 说明 |
|---|---|
| `0`, `1`, `10` | 无位宽十进制整数（同 Verilog，自定位宽场合按 32 位，最大 32 位无符号） |
| `4'b0111` | 二进制向量字面量（进制字母不区分大小写：`b`/`B`） |
| `8'hff` | 十六进制向量字面量（进制字母不区分大小写：`h`/`H`） |
| `6'd42` | 十进制向量字面量（进制字母不区分大小写：`d`/`D`） |
| `a` | 标量信号引用 |
| `state[3]` | bit select |
| `state[3:0]` | range select |
| `bitmap[idx]` | 一维动态下标，`idx` 可以是任意表达式；越界读出 0 |
| `arr[i]` | 二维中间数组静态整行读取 |
| `arr[i][j]`, `arr[i][hi:lo]` | 二维中间数组静态行 + 静态位/切片读取 |
| `arr[idx]` | 二维中间数组动态行读取；越界读出 0 |
| `arr[idx][j]`, `arr[idx][hi:lo]` | 二维中间数组动态行 + 静态位/切片读取；越界读出 0 |
| `arr[i][idx]`, `arr[idx1][idx2]` | 二维中间数组动态位读取（静态或动态行）；越界读出 0 |
| `!a` | 逻辑非：结果 1 bit，`a` 为 0 时为 1 |
| `~a` | 按位取反 |
| `a * b` | 无符号乘法 |
| `a + b`, `a - b` | 无符号加法、减法（按位宽回绕） |
| `a < b`, `a <= b`, `a > b`, `a >= b` | 无符号大小比较，结果 1 bit |
| `a == b`, `a != b` | 等值、不等比较，结果 1 bit |
| `a & b`, `a ^ b`, `a \| b` | 按位 AND、XOR、OR |
| `sel ? a : b` | mux，分支可以是多 bit |
| `{a, b, 2'b01}` | 位拼接（高位在左、低位在右），要求操作数有显式位宽，支持嵌套 |
| `{4{a}}`, `{2{a, b}}` | 重复拼接，重复次数为正整数常量（`>= 1`），支持嵌套 |
| `(expr)` | 显式括号 |

字面量在解析阶段严格校验：进制字母仅支持 `b`/`B`、`d`/`D`、`h`/`H`，非法数字（如 `4'b15`）、不支持的进制（如 `4'o7`）、非法后缀（如 `0x10`）、数值超出声明位宽（如 `4'd16`）或无位宽整数超出 32 位都会直接报解析错误。

运算符优先级从高到低（同 Verilog）：

1. 括号、位拼接/重复拼接、常量、信号引用
2. `!`、`~`
3. `*`
4. `+`、`-`
5. `<`、`<=`、`>`、`>=`
6. `==`、`!=`
7. `&`
8. `^`
9. `|`
10. `?:`

### 向量语义

所有值都是无符号位向量，位宽规则与 Verilog 一致：

- `+ - * & ^ | ~ ?:` 的操作数先扩展到上下文位宽再运算。赋值时上下文位宽就是左侧位宽，所以 `s[4:0] = a[3:0] + b[3:0];` 会保留进位，`p[7:0] = a[3:0] * b[3:0];` 得到完整乘积，而 `s[3:0] = a[3:0] + b[3:0];` 按 4 位回绕。
- 比较运算的两侧扩展到两者中较宽的位宽：`(a + b) < c`（均为 4 位）在 4 位内回绕；`(a + 1) < c` 因为含无位宽整数，按 32 位计算，不回绕。
- 右侧比左侧窄时零扩展：`y[3:0] = a[1:0];`。

为了尽早发现转写错误，保留两项严格检查（报 `width mismatch`）：

- 比较两侧都是显式位宽且不相等，例如 `s[3:0] == 3'b011`、`a[3:0] < b[4:0]`。
- 赋值右侧是显式位宽且比左侧宽，例如 `y = state[3:0];`（`y` 为 1 bit）。

含无位宽整数的表达式不受这两项检查限制，例如 `cnt == 0`、`cnt < 10`、`nxt[3:0] = cnt + 1;`。

向量会在 elaboration 阶段展开为单 bit AIG 输入或输出。例如：

```text
input state[3:0];
output decoded;

decoded = (state == 4'b0111);
```

会展开成对 `state[0]` 到 `state[3]` 的逐 bit 比较，再把每一位 equality 结果 AND 起来。

算术和比较同样在这一阶段展开成 1-bit 逻辑，之后与普通布尔逻辑一起映射：

| 运算 | 展开结构 |
|---|---|
| `+`、`-` | 行波进位加法器（减法为 `a + ~b + 1`） |
| `*` | 阵列乘法器（部分积逐行相加） |
| `<`、`<=`、`>`、`>=` | 从低位到高位的逐位比较链 |
| `bitmap[idx]` / 二维动态索引 | 以索引各位为选择端的二叉 MUX 树 |

操作数是常数时会自动化简，例如 `cnt < 10` 只剩一条与或链，`cnt + 1` 退化为半加器链。

当前限制：

- 全部按无符号处理，没有有符号数和一元负号。
- `?:` 的 selector 必须是 1 bit。
- 动态下标只能用于表达式读取（一维 `bitmap[idx]` 或二维 `arr[idx]` / `arr[r][c]`），不能用于赋值左侧。
- 二维数组仅支持中间信号，不支持 `input`/`output` 端口声明，也不支持三维及以上数组或对外维切片（如 `arr[1:0][2]`）。
- 位拼接内不允许直接放无位宽整数（如 `{a, 0}`），需写显式位宽字面量（如 `{a, 1'b0}`）；赋值左侧暂不支持拼接。
- 不支持 `&&`、`||`、移位、缩位运算、always/case、寄存器、模块层次或其它 Verilog 语法。

## 单元库格式

单元库使用 TOML 描述。每个 `[[cell]]` 定义一个 cell：

```toml
[[cell]]
name = "INV"
inputs = ["a"]
output = "y"
function = "!a"

[[cell]]
name = "NAND2"
inputs = ["a", "b"]
output = "y"
function = "!(a & b)"

[[cell]]
name = "MUX2"
inputs = ["I0", "I1", "S"]
output = "Z"
function = "S ? I1 : I0"
```

字段说明：

| 字段 | 说明 |
|---|---|
| `name` | cell 名称，必须唯一 |
| `inputs` | 输入 pin 名称列表，顺序就是报告和 Tcl 中使用的 pin 顺序 |
| `output` | 输出 pin 名称 |
| `function` | cell 逻辑函数，使用 DSL 表达式语法 |

库函数约束：

- `function` 只能引用 `inputs` 中列出的 pin。
- cell 输入数需要在 1 到 6 之间才能参与匹配。
- `function` 中不允许使用向量字面量、bit select、位拼接、算术或大小比较运算；整数常量只能是 `0` 和 `1`。
- 重复 cell 名称会报错。
- 空库会报错。

## 映射模型

`opt-cells` 的核心目标是减少总 cell 数。流水线如下：

```text
input.dsl
  -> parse DSL
  -> elaborate to AIG
  -> enumerate k-cuts
  -> match cuts against TOML cell library by NPN class
  -> choose a low-cell-count covering
  -> render report and Tcl
```

### AIG

内部使用 And-Inverter Graph：

- primary input 表示外部输入。
- `AND2` 是唯一的真实逻辑节点。
- edge 上带 invert bit。
- `OR`、`XOR`、`EQ`、`MUX` 等表达式都会 lowering 到 AIG。
- AIG 构建时会做 hash-consing，相同 AND 子图会复用节点。

### k-cut 和 NPN matching

映射时枚举每个 AIG 节点的 cut，并为 cut 计算 truth table。单元库中的每个 cell 也会从 `function` 计算 truth table，再建立 NPN canonical index。

NPN matching 允许：

- 输入 pin permutation。
- 匹配 cell 本身实现的输入反相或输出反相逻辑。

NPN matching 不表示“可以免费在任意 pin 前加反相器”。额外反相仍然需要真实 cell。

### 反相成本规则

这是项目里很重要的行为：

- 如果 cell 的 `function` 自带反相输入，例如 `!(!A1 | B1 | B2 | B3)`，这种反相是 cell 自身逻辑的一部分，不额外计 cell。
- 如果映射需要某个信号的反相信号，而库里没有 native inverted-input cell 或 native inverted-output cell 可以直接覆盖，就必须插入真实 `INV` cell。
- 如果需要反相但库中没有 `INV` 类 cell，并且没有其他 native cell 能覆盖该极性，映射会失败。

例子：

```text
input a, b;
output y;
y = !(a & b);
```

- 库中有 `NAND2` 时：映射为 1 个 `NAND2`。
- 库中只有 `AND2 + INV` 时：映射为 1 个 `AND2` 加 1 个 `INV`。
- 库中既没有 `NAND2` 也没有可用 `INV` 时：如果需要反相，映射报错。

### 两阶段 covering

当前 mapper 分两阶段：

1. `phase1` 自底向上估算每个节点正/负极性的最低 cell cost。
2. `phase2` 从 primary outputs 出发，自顶向下提交实际需要的 cell instance，并共享已经提交的 `(node, polarity)`。

这是一种实用的 DP covering 策略，不是全局 ILP 最优。它能稳定处理常见组合逻辑，并通过测试保证映射后 netlist 与原 AIG 逻辑等价。

此外，mapper 中有一个小的 library-aware rewrite：当库中存在适合的 3 输入正 cube cell 和 4 输入混合极性 cube cell 时，会尝试重排特定 6 项 AND cube，以暴露更少 cell 的 `AN3 + INR4` 这类覆盖。

## 输出报告

完整报告包含四部分：

1. Summary：输入文件、单元库路径、总 cell 数。
2. Mapped netlist：每个 mapped cell 的实例号、cell 类型、pin 连接和输出 net。
3. Tcl script：用于 ECO 流程的 `create_cell`、`create_net`、`connect_net` 命令。
4. Cell usage：按 cell 类型统计使用数量。

示例：

```text
===============================================================
  opt-cells mapping report
===============================================================
  Input file       : tests/fixtures/inputs/nand.dsl
  Cell library     : tests/fixtures/libs/basic.toml
  Total cells used : 1
---------------------------------------------------------------
  Mapped netlist
---------------------------------------------------------------
  u0 : NAND2  (a=a, b=b)  -> y

---------------------------------------------------------------
  Tcl script
---------------------------------------------------------------
create_cell     eco_NAND2_u0                           [get_lib_cells */NAND2]

connect_net     a                                      [get_pin eco_NAND2_u0/a]
connect_net     b                                      [get_pin eco_NAND2_u0/b]
connect_net     y                                      [get_pin eco_NAND2_u0/y]

---------------------------------------------------------------
  Cell usage
---------------------------------------------------------------
  NAND2 x 1
===============================================================
```

### Tcl 命名规则

- cell instance 名称默认为 `eco_<功能码>_u<uid>`，例如 `eco_NAND2_u0`、`eco_AO21_u0`；功能码见[实例名中的功能码](#实例名中的功能码)。
- 内部 net 名称默认为 `eco_n<node>_u<uid>`，例如 `eco_n3_u1`。
- 非 primary output 的 mapped cell 输出会生成 `create_net`。
- primary output 对应的 net 不会额外生成 `create_net`。
- pin 名称来自 TOML library 的 `inputs` 和 `output` 字段。
- 中间信号只有以 `eco_` 开头时才会作为 Tcl/report alias 保留。
- 常量输入会以 `0` 或 `1` 作为 net 名称。

#### 实例名中的功能码

标准单元的名字在功能码之后还带有驱动强度和工艺信息，例如 `AO21D0BWP7T40P140` = `AO21` + `D0` + `BWP7T40P140`。实例名只保留功能码，`get_lib_cells` 引用的仍是完整的 cell 名：

```text
create_cell     eco_AO21_u0                            [get_lib_cells */AO21D0BWP7T40P140]

connect_net     a                                      [get_pin eco_AO21_u0/A1]
connect_net     b                                      [get_pin eco_AO21_u0/A2]
connect_net     c                                      [get_pin eco_AO21_u0/B]
connect_net     y                                      [get_pin eco_AO21_u0/Z]
```

功能码是 cell 名中第一个 `D<数字>BWP` 之前的部分；名字里没有 `D<数字>BWP` 时，功能码就是完整的 cell 名：

| cell 名 | 实例名 | |
|---|---|---|
| `AO21D0BWP7T40P140` | `eco_AO21_u0` | |
| `ND2D0BWP7T40P140` | `eco_ND2_u0` | `D2` 后面不是 `BWP`，属于功能码 |
| `MUX2ND0BWP7T40P140` | `eco_MUX2N_u0` | |
| `AO21D16BWP7T40P140LVT` | `eco_AO21_u0` | 多位驱动强度、VT 后缀 |
| `NAND2` | `eco_NAND2_u0` | 没有 `D<数字>BWP`，保持完整名字 |

- 报告的 Mapped netlist 段和 Cell usage 段仍然显示完整的 cell 名。
- 功能码相同的实例不会重名：uid 在一次运行内唯一。库里同时有 `AN2D0…` 和 `AN2D4…` 时，实例是 `eco_AN2_u0`、`eco_AN2_u1`，各自的 `get_lib_cells` 指向各自的 cell。
- `--prefix test` 时实例名为 `eco_test_AO21_u0`。

#### 自定义前缀

`-p, --prefix <PREFIX>` 把本次运行新建的全部 cell 和 net 从 `eco_` 换到 `eco_<PREFIX>_` 下：

| | 不传 | `--prefix test` |
|---|---|---|
| cell instance | `eco_NAND2_u0` | `eco_test_NAND2_u0` |
| 内部 net | `eco_n3_u1` | `eco_test_n3_u1` |
| DSL 中间信号 `eco_ab` | `eco_ab` | `eco_test_ab` |
| `input` / `output` 端口、常量 | 原名 | 原名 |

- `PREFIX` 只能包含 ASCII 字母、数字和下划线，且不能为空；否则报错并以退出码 1 结束。
- `input` / `output` 声明的名字即使以 `eco_` 开头也保持原样：它们指向脚本之外已有的 net（可能由另一份 ECO 脚本以别的前缀创建），不属于本次新建的名字。
- 报告的 Mapped netlist 段中，别名与 Tcl 段显示同一个名字；`u0`、`n3_u1` 这类简写标签不变。
- 不传 `--prefix` 时输出与没有这个参数之前完全一致。

## Rust API

除了 CLI，项目也暴露 `run_pipeline` 和 `run_pipeline_detailed`：

```rust
use opt_cells::{run_pipeline, run_pipeline_detailed, RunInputs};

let (report, display_names) = run_pipeline(RunInputs {
    input_path: "inline.dsl".to_string(),
    input_text: "input a, b; output y; y = !(a & b);".to_string(),
    library_path: "tests/fixtures/libs/basic.toml".to_string(),
    prefix: None, // Some("test".to_string()) 对应 CLI 的 --prefix test
})?;

let detailed = run_pipeline_detailed(RunInputs {
    input_path: "inline.dsl".to_string(),
    input_text: "input a, b; output y; y = !(a & b);".to_string(),
    library_path: "tests/fixtures/libs/basic.toml".to_string(),
    prefix: None,
})?;
// detailed.report / detailed.tcl / detailed.display_names / detailed.total_cells
```

`prefix` 非法（为空或含字母、数字、下划线以外的字符）时返回 `OptCellsError::InvalidPrefix`。

返回值：

- `report`：完整文本报告。
- `display_names`：内部信号名到用户可读名字的映射，主要用于向量 bit 显示。

## 测试与验证

常用检查：

```powershell
cargo fmt --all -- --check
cargo clippy --all-targets -- -D warnings
cargo test --all-targets
```

测试覆盖包括：

- parser 和 AST 基础语法测试。
- elaboration 语义测试，例如向量展开、宽度不匹配、未声明信号、共享子表达式。
- library loader 测试，例如重复 cell、未知 pin、truth table 计算。
- mapper 行为测试，例如 native NAND 优先、INV 计数、缺 INV 报错、内建反相 pin 不额外计数。
- golden report 测试，确保输出格式稳定。
- property tests，验证 NPN canonical 的性质以及随机小 AIG 映射后的功能等价。
- workspace-level 测试，检查 Tcl 生成命令和 netlist 一致性。

CI 位于 `.github/workflows/ci.yml`，会执行 `fmt`、`clippy` 和 `cargo test`。

更新 golden 文件时可以使用测试中的 `UPDATE_GOLDEN=1` 约定：

```powershell
$env:UPDATE_GOLDEN = "1"
cargo test --test golden
```

## 当前限制

- 只处理组合逻辑，不支持寄存器、时钟、复位或时序约束。
- 不解析 Verilog、SystemVerilog、Liberty 或 LEF/DEF。
- 优化目标只有 cell 数，不考虑面积、delay、power 或 fanout。
- cell matching 目前限制在最多 6 输入。
- 算术运算使用最简单的行波/阵列结构，只为 cell 数服务，不考虑延迟。
- 输出格式是文本报告和 Tcl 脚本，没有 JSON、Verilog netlist 或图形化输出。
- covering 使用实用 DP 策略，不保证 DAG sharing 场景下的严格全局最优。

## License

`Cargo.toml` 声明为 `MIT OR Apache-2.0`。
