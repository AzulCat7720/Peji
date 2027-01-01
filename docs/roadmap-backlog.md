# Peji Roadmap & Backlog（Icebox / 延后清单）

> 用途：把所有好想法安全地存放在这里，避免打断当前轻量端 MVP 的开发节奏。
> 规则：每条待办必须写明 **触发条件**——条件未满足前，不插队进当前任务。

## Current（当前主线：轻量端 v0.1）
- [ ] Workspace 脚手架、`core-types`（`DocSpace`、`TextSpan`、`Command`、`Capability`）
- [ ] `peji-core` 无 UI 交互内核（视口缩放/平移/旋转、基础命中测试、命令解析）
- [ ] Win + Linux 轻量 GUI 壳（`egui` / `eframe`）+ Tier 1 位图查看
- [ ] 应用内底部 `/` 命令栏（`/zoom`、`/fit`、`/rot`、`/next`、`/meta`；触发键由 `:` 改为 `/` 的终端式打磨见 v0.1.x）
- [ ] 基础只读元数据侧边栏与 `fixtures/` 黄金样本集

## Next（v0.1.x 命令体验打磨 → v0.2：矢量核心与原生选字）
- [ ] **终端式命令栏打磨（v0.1.x）**
  - *触发条件*：v0.1 命令栏与 `Command` 总线基础稳定后启动；排在 v0.2（SVG + PDF）之前或与之并行。
  - *范围*：等宽字体输入条、`Ctrl+A/E/U/W` 等终端编辑键、上下键历史、`Tab` 补全（候选列在输入条上方）、执行结果回显（如 `/zoom 2` 回显 `zoom: 200%`）、报错红字一行不弹窗；触发键从 `:` 改为只保留 `/`，命令采用终端式参数（如 `/zoom 2.4`、`/goto 42`、`/open <路径>`），解析时区分触发符 `/` 与路径中的 `/`。
- [ ] **键位自定义配置（v0.1.x）**
  - *触发条件*：终端式命令栏体验切片完成后启动（可与之并行）；先做跨平台 `config.toml`（Linux `~/.config/peji/config.toml`、Windows `%APPDATA%\peji\config.toml`、macOS 对应配置目录）与键位表、`/reload` 热加载，图形化设置界面以后再做并写回同一配置文件；键位冲突检测与提示逻辑放 `peji-core` 并配单元测试。
- [ ] 接入 `resvg`（SVG/SVGZ）与 `pdfium-render`（PDF 单页/插画）
- [ ] 打通 `DocSpace` 原生矢量文本提取与精准划词复制
- [ ] 免鼠标选字：Vimium 风格 Hint 模式跳转至指定 `TextSpan`
- [ ] 元数据非破坏性编辑：`Patch` 对象、`Before / After` diff、`--dry-run`、`.xmp` 边车写入

## Later（v0.3+：按需扩展）
- [ ] **多语言实况 OCR（`ocr-worker`）**
  - *触发条件*：矢量原生选字与 `DocSpace` 对齐测试全部绿灯后开启。
- [ ] **外部终端遥控（`peji-ctl`）**
  - *触发条件*：应用内 `/` 命令栏与 `Command` 总线稳定后，再通过 `interprocess` 暴露本地 IPC。
- [ ] **元数据原子原地写回 + `exiftool` 桥接**
  - *触发条件*：`.xmp` 边车模式稳定，且补充了 Win/Linux 原子替换与损坏回滚测试。
- [ ] **本地索引与图内文字搜索（`rusqlite`）**
  - *触发条件*：原生文本与 OCR 输出结构定型后接入，同时承载用户标签/星标（替代平台耦合的 `xattr`）。

## Icebox（重型格式 / 远期脑洞）
- [ ] **WebKitGTK / WebView2 重型 SVG 后端（`LiveSurface`）**
  - *触发条件*：明确需要渲染带复杂 CSS/JS 动画的 SVG 时，作为独立 feature 引入。
- [ ] **Tier 2 冷门位图/矢量（RAW/PSD/HEIC/JXL/EPS/AI/WMF/EMF）**
  - *触发条件*：轻量端发布后按真实使用频率逐个以独立子进程接入。
- [ ] **Tier 3 设计/CAD 桥接（CDR/VSDX/DXF/DWG）**
  - *触发条件*：仅以“探测本机外部转换工具”方式按需解锁，不打包进核心发行版。
- [ ] **跨平台 Wasm 沙箱隔离高危文件解析**
  - *触发条件*：Peji 需要高频打开不可信外部来源文件时评估。