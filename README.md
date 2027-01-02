# Peji

面向 **Windows + Linux + macOS** 的轻量 Rust 图片查看器，当前版本 v0.6.0（轻量端 MVP）。macOS 目前仅通过 CI 编译/测试验证，尚未经过实机测试。

>项目建设中...
>
>Project under construction...
>
>プロジェクトは進行中…

<img width="100%" height="100%" alt="Peji_01" src="https://github.com/user-attachments/assets/34fdb369-02b7-4e44-a4b8-84e14483b7c1" />

## 当前功能（v0.6.0）

- Tier 1 位图查看：PNG / JPEG / WebP
- 静态 SVG / SVGZ 查看（`resvg`，缩放防抖后按目标分辨率重渲染）
- 基础 PDF 查看（`pdfium-render`，多页翻页、`/page N`、缩放防抖重渲染；需外部 PDFium 动态库）
- PDF 矢量文本选择：拖拽框选高亮，`Ctrl+C` 或 `/copy` 复制到剪贴板，`Esc` 取消选择；扫描件/无文本层页面支持整页 OCR
- OCR 框选与整页识别：纯 Rust `rten` 加载官方 PaddlePaddle ONNX（PP-OCRv6 Tiny 中英、PP-OCRv5 Mobile 多语言）；支持 `/ocr page`、右键「整页 OCR」与 `Ctrl+Shift+O`，大图按检测上限分块去重、后台进度与取消，结果进入 `TextSelection` 可高亮、拖选子集与 `Ctrl+C` 复制全文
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

## OCR 模型与许可证（PP-OCRv6 Tiny 中英 / PP-OCRv5 Mobile 多语言）

Peji 使用纯 Rust 推理运行时 `rten` 直接加载官方 PaddlePaddle PP-OCR ONNX 导出模型，不依赖 ONNX Runtime 或 C++ 动态库。模型文件**不提交进 Git 仓库**，仅在用户通过 `/ocr on` + `/ocr use <scheme>` 选择方案时按需下载到平台配置目录（Linux `~/.config/peji/ocr/<scheme-id>/`、Windows `%APPDATA%\peji\ocr\<scheme-id>\`、macOS `~/Library/Application Support/peji/ocr/<scheme-id>/`），并在落盘前校验 SHA-256 与大小。CI 不下载模型。

### PP-OCRv6 Tiny（中英）

- **上游来源**：PaddlePaddle / PaddleOCR 官方 Hugging Face 仓库（Apache License 2.0）：
  - 检测模型：`PaddlePaddle/PP-OCRv6_tiny_det_onnx`（commit `2ba1506c0380b8f0b03dd142459aac66d4421f6c`）
  - 识别模型与字典：`PaddlePaddle/PP-OCRv6_tiny_rec_onnx`（commit `2612ab37152ae0a677521bae4e1e3d4fb4cf7c30`）
  - 下载地址使用 `hf-mirror.com` 镜像上述官方仓库的固定 commit 文件；SHA-256 校验确保与官方文件一致。
- **覆盖语言**：简体中文、英文（字典 6,904 字）。
- **文件清单**（总计约 6.3 MB）：

| 本地文件 | 上游文件 | 字节数 | SHA-256 |
| --- | --- | ---: | --- |
| `det.onnx` | `PP-OCRv6_tiny_det_onnx/inference.onnx` | 1,780,590 | `193bab7a04fca699a6c82e6abb5b81bdb28177f0abd4062552b04908dafb19f8` |
| `rec.onnx` | `PP-OCRv6_tiny_rec_onnx/inference.onnx` | 4,462,639 | `9ef676d6ed3c88256a2d92c640c44f25b0c40947e111b14b8be8f594091563e6` |
| `dict.yml` | `PP-OCRv6_tiny_rec_onnx/inference.yml`（从 `character_dict` 读取 6,904 字字典） | 55,571 | `66170210bad538e83fff3c4a3867e547d6bf20b50d64b20347c4b913f3034ea1` |

### PP-OCRv5 Mobile 多语言（`pp-ocrv5-multilingual`）

PaddlePaddle 官方 PP-OCRv5 **没有**一个同时覆盖中/日/韩/拉丁/西里尔语系的单一 ONNX 模型，而是发布 1 个检测模型与多个按语系拆分的识别模型。Peji 的 `pp-ocrv5-multilingual` 方案由以下官方 ONNX 仓库的固定 commit 组合而成，全部通过 `hf-mirror.com` 镜像下载并在落盘前校验 SHA-256 与字节数：

- **上游仓库与固定 commit**（均为 PaddlePaddle / PaddleOCR 官方 Hugging Face 仓库，Apache License 2.0）：
  - 检测：`PaddlePaddle/PP-OCRv5_mobile_det_onnx`（commit `e6f4fa85f00e168c862bc462aebca69eef9b3d3d`）
  - 识别（简体中文 / 繁体中文 / 英文 / 日文）：`PaddlePaddle/PP-OCRv5_mobile_rec_onnx`（commit `ed152b8b495f84de93cda5709d768548a9127622`，字典 18,383 字）
  - 识别（拉丁语系）：`PaddlePaddle/latin_PP-OCRv5_mobile_rec_onnx`（commit `89d3a50e2c27e2e7cceeab0e944c25c807d5db4f`，字典 836 字）
  - 识别（韩语）：`PaddlePaddle/korean_PP-OCRv5_mobile_rec_onnx`（commit `5c6f574b8e2230adf4287b33e736d71b9fabd28e`，字典 11,945 字）
  - 识别（东斯拉夫语系，含俄语）：`PaddlePaddle/eslav_PP-OCRv5_mobile_rec_onnx`（commit `9a32171fc5718746875e1a261818884517975013`，字典 517 字）
- **覆盖语言**：简体中文（`zh`）、繁体中文（`zh-Hant`）、英文（`en`）、日文（`ja`）、韩文（`ko`）、拉丁语系（`fr`/`de`/`es` 等大部分拉丁字母语言）、俄语（`ru`）等东斯拉夫语言。
- **文件清单**（总计 50,965,476 字节，约 51.0 MB）：

| 本地文件 | 上游仓库 / 文件（固定 commit） | 字节数 | SHA-256 |
| --- | --- | ---: | --- |
| `det.onnx` | `PP-OCRv5_mobile_det_onnx/inference.onnx` @ `e6f4fa85f00e168c862bc462aebca69eef9b3d3d` | 4,826,518 | `a431985659dc921974177a95adcfbb90fd9e51989a5e04d70d0b75f597b6e61d` |
| `rec.onnx` | `PP-OCRv5_mobile_rec_onnx/inference.onnx` @ `ed152b8b495f84de93cda5709d768548a9127622` | 16,534,782 | `da72dc72ca4dc220df0dfde68c1dedc31c58d3e76a25871122e5056227d50092` |
| `dict.yml` | `PP-OCRv5_mobile_rec_onnx/inference.yml` @ `ed152b8b495f84de93cda5709d768548a9127622` | 148,345 | `5dfeb2777f6d0db8177d8128a8acfcf6e6276dc4ac73ea3bf0dc06d6a5e85d8e` |
| `rec-latin.onnx` | `latin_PP-OCRv5_mobile_rec_onnx/inference.onnx` @ `89d3a50e2c27e2e7cceeab0e944c25c807d5db4f` | 8,042,023 | `7888113072263cb471b93f66dd5e2ad70548dc526fa1ace760d0d973dd121498` |
| `dict-latin.yml` | `latin_PP-OCRv5_mobile_rec_onnx/inference.yml` @ `89d3a50e2c27e2e7cceeab0e944c25c807d5db4f` | 6,817 | `0bbe984570f597af3638e50bdf2e8276f3ab26a61966096538b3b0d1849f5c84` |
| `rec-korean.onnx` | `korean_PP-OCRv5_mobile_rec_onnx/inference.onnx` @ `5c6f574b8e2230adf4287b33e736d71b9fabd28e` | 13,418,787 | `92f0b7785e64fc9090106a241cf4c1eb97472824558272751b88a2a4476d3a08` |
| `dict-korean.yml` | `korean_PP-OCRv5_mobile_rec_onnx/inference.yml` @ `5c6f574b8e2230adf4287b33e736d71b9fabd28e` | 96,039 | `f757fa1c40e99edcf27e9cce879b93eb2a51fa46f5ef39095689b8c37dd75998` |
| `rec-eslav.onnx` | `eslav_PP-OCRv5_mobile_rec_onnx/inference.onnx` @ `9a32171fc5718746875e1a261818884517975013` | 7,887,627 | `b3018ef2b09a0250b6e0c8e871c927098363e5fd4df890cc68e8358eb0aaf1bd` |
| `dict-eslav.yml` | `eslav_PP-OCRv5_mobile_rec_onnx/inference.yml` @ `9a32171fc5718746875e1a261818884517975013` | 4,538 | `025039bac23eb4a308efcefa4d58eab3af440767815c6ba6938468bf6353ee5a` |

- **推理与参数化**：检测/识别的输入尺寸、归一化、检测后处理阈值、字典格式与识别模型列表均记录在方案元数据中（PP-OCRv5 检测阈值 `0.3/0.6/1.5`、输入长边 960；PP-OCRv6 检测阈值 `0.2/0.4/1.4`）。加载时校验字典字符数与模型输出类别数一致（字典字符数 + blank + space），不一致返回明确错误而不 panic。多识别模型方案对每条检测文本框运行所有识别模型，按“命中该模型声明的主文字脚本字符数 → 置信度”排序选出最佳结果。
- **许可证**：以上模型与字典均由 PaddlePaddle 发布，采用 **Apache License 2.0**（<https://github.com/PaddlePaddle/PaddleOCR>）。

## 规划中（尚未实现）

- 元数据查看与非破坏性 `.xmp` 编辑

## 文档

- [CHANGELOG.md](CHANGELOG.md)：版本更新记录
- [ROADMAP.md](ROADMAP.md)：版本路线与阶段规划
- [AGENTS.md](AGENTS.md)：工程规范、范围锁与架构红线
