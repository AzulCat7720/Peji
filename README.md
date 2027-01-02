# Peji

面向 **Windows + Linux + macOS** 的轻量 Rust 图片查看器，当前版本 v0.5.0（轻量端 MVP）。macOS 目前仅通过 CI 编译/测试验证，尚未经过实机测试。

>项目建设中...
>
>Project under construction...
>
>プロジェクトは進行中…

<img width="100%" height="100%" alt="Peji_01" src="https://github.com/user-attachments/assets/34fdb369-02b7-4e44-a4b8-84e14483b7c1" />

## 当前功能（v0.5.0）

- Tier 1 位图查看：PNG / JPEG / WebP
- 静态 SVG / SVGZ 查看（`resvg`，缩放防抖后按目标分辨率重渲染）
- 基础 PDF 查看（`pdfium-render`，多页翻页、`/page N`、缩放防抖重渲染；需外部 PDFium 动态库）
- PDF 矢量文本选择：拖拽框选高亮，`Ctrl+C` 或 `/copy` 复制到剪贴板，`Esc` 取消选择；扫描件/无文本层翻页提示后续 OCR 支持
- 视口缩放 / 平移 / 旋转（滚轮缩放、拖拽平移，`0` 适配窗口、`1` 实际大小、`R` 旋转；PDF 中左键拖拽框选、中键拖拽平移）
- 同目录图片切换（`←` / `→` / `Space`，右上角显示当前序号与文件名；多页 PDF 中左右键/PageUp/PageDown 先翻页，翻到头再切换文件）
- 底部 `/` 命令栏：当前支持 `/zoom <factor>`、`/page <number>`、`/copy`、`/next`、`/prev`、`/fit`、`/rot`、`/quit`；终端式参数如 `/zoom 2.4`、`/goto 42`、`/open <路径>` 仍在打磨规划中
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

## PDF 支持（外部 PDFium 动态库）

Peji 使用 `pdfium-render = 0.9.8`（`pdfium_latest` / `pdfium_8179` 绑定，启用 `thread_safe`）在运行时绑定 PDFium；PDFium 动态库是外部依赖，**不提交进本仓库**。

- **版本锁定**：PDFium `chromium/8179`（`MAJOR=160, MINOR=0, BUILD=8179`，对应 `pdfium-render` 的 `pdfium_8179` 绑定）。
- **下载来源建议**：<https://github.com/bblanchon/pdfium-binaries/releases> 的 `chromium/8179` 发布，按平台下载对应产物（如 Linux `pdfium-linux-x64.tgz`、Windows `pdfium-win-x64.tgz`、macOS `pdfium-mac-x64.tgz` / `pdfium-mac-arm64.tgz`）。建议在分发/部署流程中固定该版本并校验下载文件的 SHA-256，不要把二进制提交进 Git。
- **放置位置**：
  1. 首选：与 `peji` 可执行文件同目录，文件名为 `libpdfium.so`（Linux）、`pdfium.dll`（Windows）、`libpdfium.dylib`（macOS）。
  2. 其次：系统库搜索路径（`PATH`、`LD_LIBRARY_PATH` / `DYLD_LIBRARY_PATH` 以及平台标准库目录）。
- **探测与报错**：`ToolResolver` 按“程序同目录 → 系统路径”顺序探测；找不到时会显示缺少的库文件名、下载地址和放置位置，不会崩溃。加密 PDF、损坏 PDF、伪装成 `.pdf` 的文件均返回友好错误（加密 PDF 暂不支持密码输入）。
- **CI 说明**：三端 CI 不安装 PDFium；`cargo check` / `cargo test` / `cargo clippy` 只依赖纯 Rust 解析、页码范围钳制、临时目录模拟的 `ToolResolver` 探测以及损坏文件预校验，因此缺少 PDFium 不会让测试变红。实际渲染 PDF 需要在本机按上述方式放置动态库。

## OCR 模型与许可证（PP-OCRv6 Tiny 中英）

Peji 使用纯 Rust 推理运行时 `rten` 直接加载官方 PaddlePaddle PP-OCRv6 Tiny ONNX 导出模型，不依赖 ONNX Runtime 或 C++ 动态库。模型文件**不提交进 Git 仓库**，仅在用户通过 `/ocr on` + `/ocr use pp-ocrv6-tiny` 选择方案时按需下载到平台配置目录（Linux `~/.config/peji/ocr/pp-ocrv6-tiny/`、Windows `%APPDATA%\peji\ocr\pp-ocrv6-tiny\`、macOS `~/Library/Application Support/peji/ocr/pp-ocrv6-tiny/`），并在落盘前校验 SHA-256 与大小。CI 不下载模型。

- **上游来源**：PaddlePaddle / PaddleOCR 官方 Hugging Face 仓库（Apache License 2.0）：
  - 检测模型：`PaddlePaddle/PP-OCRv6_tiny_det_onnx`（commit `2ba1506c0380b8f0b03dd142459aac66d4421f6c`）
  - 识别模型与字典：`PaddlePaddle/PP-OCRv6_tiny_rec_onnx`（commit `2612ab37152ae0a677521bae4e1e3d4fb4cf7c30`）
  - 下载地址使用 `hf-mirror.com` 镜像上述官方仓库的固定 commit 文件；SHA-256 校验确保与官方文件一致。
- **文件清单**（总计约 6.3 MB）：

| 本地文件 | 上游文件 | 字节数 | SHA-256 |
| --- | --- | ---: | --- |
| `det.onnx` | `PP-OCRv6_tiny_det_onnx/inference.onnx` | 1,780,590 | `193bab7a04fca699a6c82e6abb5b81bdb28177f0abd4062552b04908dafb19f8` |
| `rec.onnx` | `PP-OCRv6_tiny_rec_onnx/inference.onnx` | 4,462,639 | `9ef676d6ed3c88256a2d92c640c44f25b0c40947e111b14b8be8f594091563e6` |
| `dict.yml` | `PP-OCRv6_tiny_rec_onnx/inference.yml`（从 `character_dict` 读取 6,904 字字典） | 55,571 | `66170210bad538e83fff3c4a3867e547d6bf20b50d64b20347c4b913f3034ea1` |

- **许可证**：模型与字典由 PaddlePaddle 发布，采用 **Apache License 2.0**（<https://github.com/PaddlePaddle/PaddleOCR>）。`pp-ocrv5-multilingual` 目前仅保留占位条目，尚未接入，不可下载/使用。

## 规划中（尚未实现）

- 元数据查看与非破坏性 `.xmp` 编辑

## 文档

- [CHANGELOG.md](CHANGELOG.md)：版本更新记录
- [ROADMAP.md](ROADMAP.md)：版本路线与阶段规划
- [AGENTS.md](AGENTS.md)：工程规范、范围锁与架构红线
