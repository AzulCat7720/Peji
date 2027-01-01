# AGENTS.md — Peji 工程规范与 Vibe Coding 护栏

> 每次开始新会话前，请先阅读本文件。本项目的首要原则是：**小步可运行切片 + 严格契约 + 轻量端优先（Win + Linux + macOS）**。

## 1. 当前阶段与范围锁（Scope Lock）

* **当前阶段**：轻量端 MVP（Windows + Linux + macOS 三端 core 体验；macOS 目前仅 CI 编译/测试验证，未经实机运行验证）。
* **核心能力边界**：常见位图查看、SVG (`resvg`) 与基础 PDF 查看、`DocSpace` 统一坐标契约、应用内 `:` 命令栏、基础元数据只读预览与非破坏性 `.xmp` 边车思路。
* **禁止提前实现**：在主线未稳定前，禁止主动引入 WebKitGTK / WebView2、CDR/DWG/VSDX 桥接器、重型 ONNX 推理依赖、复杂的跨平台共享内存原语或外部 `peji-ctl` 双向 RPC。相关想法一律记录在 `docs/roadmap-backlog.md`。

## 2. 常用命令

```bash
cargo check --workspace
cargo test --workspace
cargo clippy --workspace --all-targets
```

（若本机已配置交叉目标，请额外保持 Win/Linux/macOS 平台无关代码可通过检查。）

## 3. 架构红线（不可违反）

1. **UI 壳层必须保持极薄**：视口变换、命中测试（Hit-testing）、选区合并、撤销栈与命令解析必须放在无 UI 依赖的 `peji-core` 中，禁止把业务逻辑堆进 `peji` 主 UI crate。
2. **统一 `Command` 总线**：鼠标、快捷键、内嵌 `:` 命令栏（以及未来的 `peji-ctl`）必须翻译为 `core-types` 中定义的同一个 `Command` 枚举。
3. **唯一真值坐标契约（`DocSpace`）**：所有图像与矢量后端的选字命中测试和框选叠加层统一在 `DocSpace` 计算，输出必须附带 `doc_to_view` 仿射矩阵，禁止在 UI 层硬编码 Y 轴翻转。
4. **跨平台洁癖**：禁止在非 `platform/` 模块中写死 POSIX 路径、Unix Domain Socket、`memfd` 或 Linux 专属命令。平台特性一律走条件编译与 `Feature Flag` 隔离。
5. **数据安全红线**：
   * 禁止直接覆写原图而不走临时文件 + `fsync` + `rename`（或回退为 `.xmp` 边车）。
   * 禁止在 UI 线程同步运行重型解码、矢量渲染或 OCR。
   * 所有会修改磁盘文件的命令默认支持 `--dry-run`。

## 4. 修改范围与协作协议

* **单次修改限制**：每次任务最多只允许修改指定的 1–3 个 crate。
* **契约优先**：跨模块接口变更必须先更新 `core-types`，再修改调用方。
* **拒绝空壳实现**：为未来预留扩展位时，只定义 Trait / 枚举槽位并默认返回 `Unsupported`，不要提前编写未使用的假后端或重型胶水代码。
* **排错闭环**：遇报错时先写最小复现测试或断言，再修改实现；连续两轮未收敛时回滚到上一个绿灯 commit 并缩小任务粒度。

## 5. 默认 Feature Flags 约定

* 默认保持轻量构建；重型能力通过 `Cargo.toml` feature 按需开启（例如：`ocr-worker`、`heavy-vector`、`remote-ctl`、`exiftool-bridge`），未获明确指示不得将其设为默认依赖。