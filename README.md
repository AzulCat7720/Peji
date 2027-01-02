# Peji

面向 **Windows + Linux + macOS** 的轻量 Rust 图片查看器，当前处于 v0.1 轻量端 MVP。macOS 目前仅通过 CI 编译/测试验证，尚未经过实机测试。

>项目建设中...
>
>Project under construction...
>
>プロジェクトは進行中…

<img width="100%" height="100%" alt="Peji_01" src="https://github.com/user-attachments/assets/34fdb369-02b7-4e44-a4b8-84e14483b7c1" />

## 当前功能（v0.1）

- Tier 1 位图查看：PNG / JPEG / WebP
- 视口缩放 / 平移 / 旋转（滚轮缩放、拖拽平移，`0` 适配窗口、`1` 实际大小、`R` 旋转）
- 同目录图片切换（`←` / `→` / `Space`，右上角显示当前序号与文件名）
- 底部 `/` 命令栏：当前支持 `/zoom <factor>`、`/next`、`/prev`、`/fit`、`/rot`、`/quit`；终端式参数如 `/zoom 2.4`、`/goto 42`、`/open <路径>` 仍在打磨规划中
- 自动加载系统 CJK 字体（Windows / Linux / macOS），中文文件名可正常显示

## 构建与运行（Windows / Linux / macOS）

> macOS 支持为 CI 编译/测试验证（未经实机测试），欢迎补充实机反馈。

需要稳定版 Rust 工具链，在仓库根目录执行：

```bash
cargo run -- path/to/image.png
```

检查与测试：

```bash
cargo check --workspace
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
```

CI 在三端并行运行上述检查：ubuntu-latest、windows-latest、macos-latest。

## 规划中（尚未实现）

- SVG / PDF 矢量查看与原生选字
- 多语言 OCR 文字识别
- 元数据查看与非破坏性 `.xmp` 编辑

## 文档

- [ROADMAP.md](ROADMAP.md)：版本路线与阶段规划
- [AGENTS.md](AGENTS.md)：工程规范、范围锁与架构红线
