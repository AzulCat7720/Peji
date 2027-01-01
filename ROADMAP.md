# Peji Roadmap

Peji 是面向 **Windows + Linux + macOS 三端**的 Rust 图片查看器（其中 macOS 目前仅通过 CI 编译/测试验证，未经实机测试），全程以 vibe coding 方式开发：小步可运行切片 + 严格契约 + 自动化回归。

本文件是路线总览。详细规划见 [`docs/development-plan.md`](docs/development-plan.md)，延后清单与触发条件见 [`docs/roadmap-backlog.md`](docs/roadmap-backlog.md)，关键取舍见 [`docs/adr/0001-lightweight-cross-platform-first.md`](docs/adr/0001-lightweight-cross-platform-first.md)，AI 协作规范见 [`AGENTS.md`](AGENTS.md)。

## 当前策略：轻量端优先

- 先打通纯 Rust / 跨平台核心体验：常见位图、`resvg` 静态 SVG、基础 PDF、内嵌 `/` 命令栏、只读元数据与非破坏 `.xmp` 边车。
- 重型能力（WebKitGTK/WebView2、CAD 桥接、OCR、外部 `peji-ctl`、全量元数据写回）通过 Cargo feature flag 隔离并延后，触发条件见 backlog。
- 架构红线：UI 壳层极薄，交互内核在无 UI 依赖的 `peji-core`；统一 `Command` 总线；`DocSpace` 为唯一坐标真值。

## Phase 0：脚手架与契约

- Cargo Workspace 脚手架，先只建最小集：`core-types`（`DocSpace`、`TextSpan`、`Command`、`Capability` 最小契约）与 `peji`（egui/eframe 空窗口）。
- `AGENTS.md` 工程规范与范围锁。
- `fixtures/` 黄金样本集（已知精确坐标的合成 SVG/PDF 等），随功能逐步补齐。

## v0.1：轻量端 MVP 看图骨架 + 内嵌命令栏

- Tier 1 位图查看（PNG/JPEG/WebP 等）：打开、显示、目录遍历切换。
- `peji-core` 视口缩放 / 平移 / 旋转，鼠标与快捷键统一翻译为 `Command`。
- 底部内嵌 `:` 命令栏（`:zoom`、`:fit`、`:rot`、`:next`、`:meta`；v0.1.x 将把触发键改为 `/`）。
- 基础只读元数据侧边栏。
- Win + Linux 可编译运行，macOS 通过 CI 编译/测试验证（未经实机测试）；CI 三端检查。

## v0.1.x：命令体验打磨（规划/待办，排在 v0.2 之前或与之并行）

- 命令栏改为类 Linux 终端体验：等宽字体输入条、`Ctrl+A` / `Ctrl+E` / `Ctrl+U` / `Ctrl+W` 等终端编辑键、上下键历史、`Tab` 补全（候选列在输入条上方）、执行结果回显（如 `/zoom 2` 回显 `zoom: 200%`）、报错红字一行不弹窗。
- 触发键从 `:` 改为只保留 `/`（不保留 `:` 兼容）；命令风格改为终端式参数，如 `/zoom 2.4`、`/goto 42`、`/open <路径>`，解析时需区分触发符 `/` 与路径中的 `/`。
- 键位自定义：先做配置文件（Linux `~/.config/peji/config.toml`、Windows `%APPDATA%\peji\config.toml`、macOS 对应配置目录），采用键位表形式，支持 `/reload` 热加载；图形化设置界面以后再做并写回同一配置文件；键位冲突检测与提示逻辑放在 `peji-core` 并配单元测试。
- 实施顺序：先完成终端式命令栏体验切片，再做键位配置系统切片；两者均属 v0.1.x 打磨，排在 v0.2（SVG + PDF）之前或与之并行。

## v0.2：矢量核心与原生选字

- 接入 `resvg`（SVG/SVGZ）与 `pdfium-render`（PDF 单页/插画），无级缩放重绘。
- `DocSpace` 原生矢量文本提取与精准划词复制；Vimium 风格 Hint 跳转。
- 元数据非破坏性编辑：`Patch` 预览、`Before / After` diff、`--dry-run`、`.xmp` 边车写入。

## v0.3：多语言 OCR 与外部遥控（触发条件满足后）

- `ocr-worker`（feature 隔离）：多语言框选识别与复制，置信度降噪。
- `peji-ctl` 外部终端遥控（`interprocess` 本地 IPC），前提是内嵌命令栏与 `Command` 总线已稳定。

## v0.4：原子写回与本地索引

- 元数据原子原地写回（临时文件 + `fsync` + 原子替换 + 失败回滚），按需 `exiftool` 桥接。
- `rusqlite` 本地索引：图内文字搜索、用户标签/星标。

## v0.5+：Tier 2/3 格式扩展

- Tier 2（RAW/PSD/HEIC/AVIF/JXL 等）独立子进程解码，带超时熔断。
- Tier 3（CDR/VSDX/DXF/DWG 等）仅探测本机外部转换工具，按需解锁。
- 重型 SVG 后端（WebKitGTK/WebView2 `LiveSurface`）仅在明确需要动态 CSS/JS SVG 时评估。

## 已知坑（提前记录）

- egui 默认字体不带中文字形：中文界面与 OCR 结果显示前，需专门加载中文字体（如 Noto Sans CJK / 苹方 / 华文黑体），Win/Linux/macOS 三端验证（macOS 暂为 CI 验证）。
- `pdfium` 是外部动态库：走可选 feature + `ToolResolver` 探测（应用旁侧目录 → `PATH` → 明确指引），CI 固定版本并校验哈希。
