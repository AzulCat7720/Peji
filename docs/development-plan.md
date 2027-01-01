# Peji 开发规划（Rust + 全程 Vibe Coding）

> **Peji** — A fast Linux & Windows image viewer in Rust with universal vector rendering, multilingual OCR text selection, complete metadata editing, and a scriptable terminal/command control plane.

## 1. 项目定位与核心目标

**Peji**（源自日语 ページ / *pēji*，意为“页面”）是一款面向 **Windows + Linux 双端** 的现代图片查看器与视觉工作台。它不是终端图片查看器，但将**终端与命令层作为代替鼠标的高效操控面**，围绕五个核心诉求构建：

1. **全格式查看（位图 + 现代/专业格式）**：覆盖常见位图、现代格式（WebP/AVIF/HEIC/JXL）、专业/冷门格式（RAW/PSD/TIFF）及兜底解码。
2. **全矢量格式查看（Universal Vector Support）**：支持 SVG/SVGZ、PDF（单页/插画）、AI、EPS/PS、WMF/EMF、CDR、VSDX、DXF 等，支持无级缩放重绘（Infinite Zoom）与原生矢量文本提取。
3. **多语言实况选字（矢量优先 + OCR 回退）**：优先提取矢量图原生文本层（无需识别、字形精准）；针对位图或已转曲文字，通过按需多语言 OCR 实现中、英、日、韩及多方向文本的框选与复制。
4. **全量元数据编辑**：支持 EXIF、IPTC、XMP、ICC、文本块及矢量文件元数据的查看、差异预览（Before/After diff）、批量修改与安全写回。
5. **终端/命令层免鼠标操控（Command Control Plane）**：通过统一 `Command` 总线，将鼠标、快捷键、内嵌命令行（类 Vim `:`）与外部 `peji-ctl` 遥控融为一体，实现可脚本化、可组合、可回放的交互。

**当前策略：轻量端优先（Win + Linux）**
* 先打通纯 Rust / 跨平台核心体验（位图、`resvg`、`pdfium`、内嵌 `:` 命令栏、非破坏 `.xmp` 边车），通过 `Cargo.toml` feature flags 与 `docs/roadmap-backlog.md` 隔离重型能力，避免同时维护两套重型依赖和系统胶水。

**命名与标识约定**：
* **展示名**：`Peji`
* **CLI / 二进制 / 主 Crate 名**：`peji`（主程序）、`peji-ctl`（可选外部遥控客户端，或作为子命令）
* **配置目录**：通过 `directories` crate 自动适配（Linux `~/.config/peji`，Windows `%APPDATA%\peji`）
* **运行时 IPC**：Linux `$XDG_RUNTIME_DIR/peji/<session>.sock`，Windows Named Pipe（后续统一由 `interprocess` 封装）
* **Flatpak / Desktop App ID**：`io.github.<username>.Peji`

**Vibe Coding 原则**：用“小步可运行切片 + 严格契约 + 自动化回归”替代一次性大改。每次只让 AI 完成一个边界清晰的模块或垂直切片，优先保证编译通过、界面可交互、数据不损坏。

## 2. 终端融入架构：用命令层代替鼠标

Peji 保留完整的图形主界面，将终端/命令层作为与鼠标等价的“第一公民操控面”：

1. **内嵌命令栏（Vim `:` / Command Palette）**
   * 按 `:` 或 `Ctrl+K` 呼出底部命令条，直接输入动作与参数：
     * 视图操控：`:zoom 2.4`、`:fit width`、`:rot 90`、`:pan -200 100`
     * 选字与 OCR：`:ocr --lang jpn+eng`、`:copy-text`、`:search /regex/`
     * 元数据安全编辑：`:meta set Artist "xxx" --dry-run`、`:xmp export`、`:meta diff`
2. **外部终端双向联动（`peji-ctl` 遥控已打开窗口）**
   * 轻量端先聚焦内嵌 `:` 命令栏；v0.3+ 再通过 `interprocess` 暴露受权限保护的本地 IPC：
     * `peji-ctl next` / `peji-ctl goto 42`
     * `peji-ctl ocr --json | jq ...`
     * 管道选图：`fd -e svg -e pdf | peji --stdin-playlist`
3. **免鼠标选字与审稿（Hint 模式）**
   * 支持网格/编号叠加（类似 Vimium 的 hint 模式），按字母直接跳转到某个 `TextSpan` 或矢量图层；或通过命令按正则搜图内文字并跳转到命中框。
4. **安全与幂等护栏**
   * 本地 IPC 严格限制为当前用户可读写，支持多会话隔离。
   * 所有会修改磁盘文件的命令（如写元数据、导出）默认支持 `--dry-run` 差异预览，需显式确认或传 `--apply` 才会落盘。

## 3. Rust 技术栈选型（偏 Vibe Coding 友好）

| 层级 | 推荐选型 | 选型理由 |
| :--- | :--- | :--- |
| **GUI 框架** | `egui` / `eframe` 或 `Slint` | 原生跨 Win/Linux；`egui` 状态流最简单，AI 生成 UI 代码成功率最高；**关键在于把交互内核抽离，让 UI 壳层尽量薄** |
| **交互内核 / 命令总线** | 无 UI 依赖的 `peji-core` 状态机 | 统一接收鼠标、快捷键、`:` 命令与 `peji-ctl` 的 `Command` 枚举，未来可无痛切换 UI 壳 |
| **Workspace 组织** | Cargo Workspace（多 Crate 拆分） | 把渲染、解码、矢量、OCR、元数据、UI 拆开，降低单次上下文长度，减少 AI 改崩全局的概率 |
| **常见/现代位图解码** | `image`、`ravif`/`rgb` 或可选系统库 FFI（`libheif`、`libjxl`、`libraw`） | 常见格式纯 Rust 保底；冷门格式放独立子进程解码，防崩溃 |
| **全矢量渲染 (`peji-vector`)** | 轻量端优先 `resvg`（SVG）+ `pdfium-render`（PDF）；重型后端（WebKitGTK/WebView2、Ghostscript、CDR/DXF 桥接）走 Feature Flag 按需扩展 | 避免早期陷入双端浏览器内核和闭源解析器泥潭；通过**双层抽象与能力声明**统一接入 |
| **跨进程 IPC** | 轻量控制消息（带 `generation_id`） + 编码后缓冲 / `memmap2` | 像素传输优先走轻量方案，切图时递增 `generation_id` 直接丢弃过期帧，替代复杂取消锁 |
| **OCR 后端** | 独立 Worker（`ort` / ONNX Runtime 或外部 Tesseract CLI/库） | 将重型推理隔离在独立进程，避免阻塞 UI 与内存泄漏；输出附带 `confidence` 与角色降噪提示 |
| **元数据读写** | 纯 Rust 读写 + `.xmp` 边车优先；`exiftool` 桥接作为可选高级后端 | 轻量端减少外部依赖与文件占用风险，未来再扩展受控封装 `exiftool` |
| **本地索引** | `rusqlite` | 缓存缩略图元数据、OCR/矢量文本结果、用户标签/星标与增量搜索索引 |

## 4. 核心架构设计（解决关键深水区问题）

### 4.1 统一坐标契约与 `peji-vector` 双层抽象

不同矢量后端的脾气差异极大（按需瓦片 vs 重型整页引擎），强行塞进同一套重绘节奏容易产生缓存失效和 Y 轴翻转暗坑。因此采用**双层抽象 + 能力声明**：

* **唯一真值坐标系（`DocSpace`）**：
  * 所有后端输出必须附带 `doc_to_view` 仿射变换矩阵。
  * 选字命中测试（Hit-testing）、选区合并与框选叠加层统一在 `DocSpace` 计算，避免旋转与坐标系翻转错位。
* **语义层（统一）**：
  * `DocumentMeta`（页数、逻辑包围盒、字体/缺失提示）
  * `TextSpan { text, bbox, polygon, matrix, direction, confidence }`
  * `LayerInfo`
* **渲染层（分策略能力声明）**：
  * `RasterTile`（适合 `resvg`、`pdfium`、CAD 导出）：支持按 `(page, rect, zoom)` 裁切与瓦片缓存。
  * `LiveSurface`（适合 WebKitGTK/WebView2 等重型引擎，放入远期 Icebox）：负责整页/视口离屏缓冲。

### 4.2 格式分级支持策略（防范围蔓延）

将格式矩阵划分为三个 Tier，避免早期在 FFI 胶水代码里打转：

| 分级 | 定位 | 典型格式 | 策略 |
| :--- | :--- | :--- | :--- |
| **Tier 1** | 主线核心验收 | 常见位图（PNG/JPEG/WebP 等）、SVG/SVGZ、PDF（单页/插画）、基础 EXIF/XMP | 必须内置稳定支持，跑通无级缩放、原生选字与非破坏写回 |
| **Tier 2** | 独立子进程可选能力 | RAW、PSD、HEIC、AVIF、JXL、EPS/PS、AI、WMF/EMF | 独立 Worker 隔离运行，带超时熔断与退出码兜底 |
| **Tier 3** | 外部工具探测降级 | CDR、XAR、VSDX、DXF、DWG | 启动时探测本机是否安装对应转换器（如 Inkscape/LibreOffice/桥接器），有则亮起能力，无则明确提示 |

### 4.3 跨进程 IPC 与切图防抖

* 控制面使用极简版本化帧（包含 `request_id`、`generation_id`、超时预算）。
* 连续切图或快速缩放时，主进程立即递增 `generation_id`；Worker 计算完毕后若发现代际过期，直接丢弃结果，避免复杂的跨线程取消锁。

### 4.4 Win + Linux 双端 5 个核心问题及应对方案

在转向 Windows + Linux 双端轻量开发时，重点规避以下 5 个跨平台耦合点，并优先采用**更适合轻量端 + Vibe Coding 维护**的解法：

| 问题 | 标准跨平台解法 | 轻量端更优解法（当前采纳） | 代价 / 取舍 |
| :--- | :--- | :--- | :--- |
| **1. 终端遥控 (`peji-ctl`)** | 手写 UDS（Linux）+ Named Pipe（Win）双传输 | **优先做“内嵌 `:` 命令栏 + 单实例锁文件/轮询”或直接用 `interprocess` 统一封装**；外部遥控先只支持“唤起/追加文件列表”，核心跑通后再上双向 RPC | 少了一点早期实时流式查询能力，但省掉大半跨平台 socket 边界测试 |
| **2. 跨进程传像素** | `memfd`（Linux）+ File Mapping（Win）共享内存 | **轻量端直接走“内存内解码（Tier 1）+ 独立子进程只传编码后缓冲（如 QOI/PNG 或压缩帧）”**；真要上共享内存，优先复用同一套 `memmap2` 临时映射文件 | 极端 8K 连续缩放会多一次编码/拷贝开销，但砍掉整套平台内存原语 |
| **3. 子进程隔离与沙箱** | Job Object（Win）+ 进程组/seccomp（Linux） | **拆分“可信解析”和“不可信解析”**：纯 Rust 算子尽量走单测/内存限制；外部高危格式（EPS/复杂 SVG）轻量端默认禁用或只做超时强杀，进阶再评估 **Wasm 沙箱**（跨平台天然一致） | 早期不追求强安全隔离，适合本地个人看图；对外审稿需补提示 |
| **4. 矢量重型后端与外部工具** | Linux WebKitGTK + Win WebView2 + 探测 `exiftool` | **轻量端直接砍掉浏览器内核（WebKitGTK / WebView2）**，SVG 统一走 `resvg`、PDF 走 `pdfium`；元数据先用**纯 Rust 读写 + `.xmp` 边车**，把 `exiftool` 降级为“高级导出/兜底” | 放弃动态 CSS/JS 动画 SVG 与部分冷门写回字段，但安装包和排错成本断崖下降 |
| **5. 文件系统与 `xattr` / 原子替换** | 适配 `xattr` + 平台原子替换 | **把“用户标签/星标/搜索索引”从文件 `xattr` 迁到 `rusqlite` 本地库**，元数据改写统一走**同目录临时文件替换 + 失败回退“写 `.xmp` 边车”** | 换机迁移时标签不会跟着单文件走，需要靠导出/XMP 补齐 |

## 5. 推荐目录结构（AI 友好的边界切分）

```text
peji/
├── Cargo.toml
├── AGENTS.md                  # 给 AI 的长期工程规范（禁区、命令、契约）
├── docs/
│   ├── roadmap-backlog.md     # Icebox / 延后清单（按触发条件管理）
│   └── adr/
│       └── 0001-lightweight-cross-platform-first.md
├── crates/
│   ├── core-types/            # 唯一坐标契约(DocSpace)、TextSpan、Command 枚举、Capability 槽位
│   ├── peji-core/             # 无 UI 依赖的交互内核：视口变换、命中测试、撤销栈、命令总线
│   ├── decoder-worker/        # 可选独立子进程：冷门位图解码、超时与内存保护
│   ├── peji-vector/           # 矢量双层抽象与渲染（轻量端 resvg / pdfium）
│   ├── ocr-worker/            # 多语言 OCR 推理与文本排序（Feature 隔离）
│   ├── meta-engine/           # 元数据读取、Patch 差异预览、XMP 边车、原子写回
│   ├── peji-ctl/              # 外部终端遥控客户端（v0.3+ Feature 隔离）
│   └── peji/                  # 主程序 crate（薄 UI 壳）：窗口、视口渲染、叠加层、内嵌命令栏
└── fixtures/                  # 测试样本：合成精确坐标 SVG/PDF、畸形图、多语言图、带 GPS 图
```

## 6. Vibe Coding 工作流规范

### 6.1 轻量文档三件套
1. **`AGENTS.md`**：管 AI 不越界（阶段范围锁、测试命令、架构红线）。
2. **`docs/roadmap-backlog.md`**：管未来想法不丢失（`Current / Next / Later / Icebox` + 触发条件）。
3. **`docs/adr/`**：管关键取舍为什么这么选，避免新会话重复争论。

### 6.2 单次 Prompt 模板
```text
目标：实现 [具体切片，如：DocSpace 到视口坐标的仿射变换与 Hit-testing]。
范围：仅修改 crates/core-types 与 crates/peji-core/src/viewport.rs。
契约：输入 DocSpace 逻辑坐标与缩放/旋转参数，输出屏幕坐标与可见裁剪矩形。
验收：
1. 补充单元测试（含边界缩放、负坐标、旋转后映射、Y 轴翻转）。
2. 运行 cargo test -p core-types -p peji-core 通过。
不要顺手重构其他模块，不要引入新依赖除非必要。
```

### 6.3 排错闭环
1. 报错直接贴完整 `cargo` 输出与复现样本路径。
2. 要求 AI 先写最小复现测试或断言，再改实现。
3. 连续两轮未收敛时，回滚到上一个绿灯 commit，缩小任务粒度。

## 7. 分阶段实施路线图（垂直切片）

### Phase 0：脚手架、契约与黄金样本（1–2 天）
* 初始化 `peji` Cargo Workspace、`core-types`（锁定 `DocSpace` 坐标、`TextSpan`、`Command` 枚举、`Capability` 槽位）、`AGENTS.md`。
* 建立 `fixtures/` 黄金样本集（含已知精确字符坐标的合成 SVG/PDF，用于自动化对齐断言）。

### Phase 1：轻量端 MVP 看图骨架 + 内嵌命令栏（v0.1）
* 目录遍历、缩略图缓存、`peji-core` 视口缩放/平移/旋转、Tier 1 位图展示（Win + Linux）。
* 接入底部内嵌 `:` 命令栏（`:zoom`、`:fit`、`:rot`、`:next`）与只读元数据侧边栏。

### Phase 2：矢量核心与原生选字（v0.2）
* 接入 `resvg`（SVG/SVGZ）与 `pdfium-render`（PDF 单页/插画）。
* 打通 `DocSpace` 原生矢量文本层精准划词复制与 Vimium 风格 Hint 跳转。
* 接入非破坏性元数据编辑：`Patch` 对象、`Before / After` diff、`--dry-run`、`.xmp` 边车写入。

### Phase 3：多语言实况 OCR 与 `peji-ctl`（v0.3）
* 接入 `ocr-worker`（Feature 隔离），实现按需触发、语言包切换、置信度降噪与正则搜词跳转。
* 通过 `interprocess` 暴露本地 IPC，上线 `peji-ctl` 外部终端遥控。

### Phase 4：原子原地写回与本地索引（v0.4）
* 完善 Win/Linux 原子替换与损坏回滚测试，按需接入 `exiftool` 桥接。
* 基于 `rusqlite` 复用原生矢量文本与 OCR 结果，承载用户标签/星标与增量搜索。

### Phase 5：Tier 2/3 格式攻坚（v0.5+）
* `decoder-worker` 扩展 Tier 2（RAW/PSD/HEIC/AVIF/JXL）与超时熔断。
* `peji-vector` 按外部工具探测方式扩展 Tier 3（WMF/EMF、CDR、VSDX、DXF/DWG）。

## 8. 最高风险点与应对清单

1. **AI 容易把所有逻辑堆进 UI crate**
   * 对策：用 `peji-core` 物理隔离交互内核与 `Command` 总线，PR/diff 审查时直接拒绝跨层调用。
2. **元数据写回损坏原图或丢失方向信息**
   * 对策：默认提供 `--dry-run`、`Before / After` diff 与 `.xmp` 边车模式；旋转操作明确区分“改 Orientation 标签”与“重采样像素”。
3. **坐标系翻转导致矢量选字/OCR 框选错位**
   * 对策：强制所有后端附带 `doc_to_view` 矩阵并在 `DocSpace` 做命中测试，用合成 SVG/PDF 黄金样本做 CI 断言。
4. **冷门位图/矢量解码器崩溃拖垮主程序**
   * 对策：解码与矢量转换一律走独立子进程，设置超时、退出码兜底与 `generation_id` 丢帧保护。
5. **跨平台依赖与范围蔓延**
   * 对策：坚守 `AGENTS.md` 范围锁与 Feature Flag 隔离，重型后端一律先入 `docs/roadmap-backlog.md`。