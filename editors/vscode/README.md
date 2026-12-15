# Opt Cells DSL

打开本地的 `.dsl` 文件即可启动扩展自带的语言服务器。支持语法高亮、诊断、补全、悬停、跳转到定义、查找引用、重命名与文档大纲。信号分析的范围是当前文件。

扩展用 TextMate 立即显示基础语法高亮。语言服务器启动后会进一步区分只读输入、输出和中间信号。语义高亮默认开启，颜色取决于当前主题。可运行 `Developer: Inspect Editor Tokens and Scopes` 查看光标处的分类。

在 Windows x64 上从本目录运行以下命令即可重新打包并安装。构建需要 Rust、Node.js 22 或更高版本，以及 npm。

    npm.cmd ci --ignore-scripts
    npm.cmd run package:windows
    code --install-extension ../../target/release/opt-cells-dsl.vsix --force
