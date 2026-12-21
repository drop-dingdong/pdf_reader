# UI 层（现状）

> `app` crate = `view`（纯逻辑，可单测）+ `app`（egui 胶水，需真机）+ 存档/设置/写回/整理等无 UI 模块。
> 这里的每条"每帧顺序"与"层级"都直接对应代码；改动请同步本文。
> 浮窗链接的语法、身份与失败语义见 [float-links.md](float-links.md)；
> 新增按钮/侧栏行/图标/主题颜色的约定见 [ui-standards.md](ui-standards.md)。

## 1. 模块划分

| 模块 | 内容 | 怎么验证 |
| --- | --- | --- |
| [`view.rs`](../crates/app/src/view.rs) (~4.2k) | 坐标换算、输入映射、`KeyedStore`、画法决策（`plan_page`/`preview_source`/`underlay_source`）、快照拼合（`compose_snapshot`/`compose_region_snapshot`）、浮窗几何、持久化辅助 | `cargo test -p app --lib` |
| [`app.rs`](../crates/app/src/app.rs) (~0.6k) | `PdfReaderApp` 状态 + 构造 + `eframe::App::ui` 转发到 `app::frame::frame` | 人工 |
| [`app/model.rs`](../crates/app/src/app/model.rs) (~1.0k) | `app` 子模块共用类型/常量/纯函数（`Float`/`AppEdit`/`Tool`/`CaptureState`…） | `cargo test -p app --lib` |
| [`app/state.rs`](../crates/app/src/app/state.rs) (~0.4k) | `RuntimeState`（诊断/时钟/上一帧观察值）、`SaveFlowState`（另存为/整理/关闭确认）、`MarkdownState`（Markdown/数学/图片缓存）、`AnnotationPdfState`（对象号/读回/内外注释簿记） | 编译 + 回放/人工 |
| [`app/icons.rs`](../crates/app/src/app/icons.rs) (~0.2k) | SVG 图标光栅化、按 DPI/主题色缓存、标准图标按钮 | `cargo test -p app --lib icons::` + 人工 |
| [`app/frame.rs`](../crates/app/src/app/frame.rs) (~0.5k) | 每帧编排：命令采集、pump、布局切换、纹理上传、绘制顺序 | 回放 + 人工 |
| [`app/interaction.rs`](../crates/app/src/app/interaction.rs) | 阅读工具、注释、取点、截图模式和拖动的生命周期 | `pointer_ownership_tests` + 人工 |
| `app/canvas/` | `mod.rs` 编排、`paint.rs` 绘制、`interact.rs` 点击和滚轮、[`drag.rs`](../crates/app/src/app/canvas/drag.rs) 拖动 | 回放 + 人工 |
| [`app/toolbar.rs`](../crates/app/src/app/toolbar.rs) (~0.6k) | 顶栏三行（文件菜单 / 视图开关 / 页与缩放） | 人工 |
| [`app/sidebar.rs`](../crates/app/src/app/sidebar.rs) (~0.6k) | 目录、自定义 preview 列表 | 人工 |
| [`app/search.rs`](../crates/app/src/app/search.rs) | 全文搜索栏、结果状态、跳转 | `cargo test -p app --lib app::search` + 人工 |
| [`app/previews.rs`](../crates/app/src/app/previews.rs) | 自定义预览的会话键、链接、顺序及浮窗唤出 | `float_link_tests` + 人工 |
| [`app/floats.rs`](../crates/app/src/app/floats.rs) (~1.1k) | 浮窗绘制/打开/关闭/正文内容；指针归属（`topmost_float_at`/`canvas_hover_allowed`） | 无窗口测试 + 人工 |
| [`app/hover.rs`](../crates/app/src/app/hover.rs) (~0.4k) | 悬停预览（含 hover MD） | 人工 |
| [`app/body_editor.rs`](../crates/app/src/app/body_editor.rs) (~0.4k) | 正文编辑器与预览标题编辑 | 无窗口测试 + 人工 |
| [`app/drafts.rs`](../crates/app/src/app/drafts.rs) | 输入草稿检查、确认、继续或中止关闭和切换 | 无窗口测试 + 人工 |
| [`app/dialogs.rs`](../crates/app/src/app/dialogs.rs) (~0.8k) | 保存确认/未保存提示/整理/密码/数学帮助 | 人工 |
| [`app/save_plan.rs`](../crates/app/src/app/save_plan.rs) | 保存点、写入选择与副本提示 | 独立单测 |
| [`app/save_snapshot.rs`](../crates/app/src/app/save_snapshot.rs) | 注释差异、预览与引用点快照、数据指纹 | 保存与撤销测试 |
| [`app/save.rs`](../crates/app/src/app/save.rs) | 保存、另存为、关闭与切换。文件提交和回滚见 [`transaction.rs`](../crates/app/src/app/save/transaction.rs) | 集成测试 + 人工 |
| [`app/document.rs`](../crates/app/src/app/document.rs) 与 `app/document/` | 候选会话、注释配对、笔记恢复、阅读位置和切换 | `cargo test -p app --lib app::document::tests` |
| [`app/annotate.rs`](../crates/app/src/app/annotate.rs) (~0.7k) | 标注编辑/右键菜单/历史窗口 | 回放 + 人工 |
| [`app/modes.rs`](../crates/app/src/app/modes.rs) | 便签和自定义预览选点、创建草稿 | 回放 + 人工 |
| [`app/capture.rs`](../crates/app/src/app/capture.rs) (~0.5k) | 截图/引用点/快照拼合 | 人工 |
| [`app/edit.rs`](../crates/app/src/app/edit.rs) (~0.4k) | 撤销/重做/视图记忆/settings flush | 单测 |
| [`app/textures.rs`](../crates/app/src/app/textures.rs) (~0.4k) | 纹理上传/预算/预览纹理 | 回放 |
| [`app/paint.rs`](../crates/app/src/app/paint.rs) (~0.3k) | 无状态绘制辅助（`paint_*`/坐标换算） | 人工 |
| [`app/tests.rs`](../crates/app/src/app/tests.rs) | 应用测试，包括多帧鼠标和键盘输入 | `cargo test -p app --lib` |
| [`app/replay.rs`](../crates/app/src/app/replay.rs) (+`replay/baseline.rs`、`replay/samples.rs`，合计 ~3.2k) | 无窗口回放：脚本驱动真实 `App::ui`，逐帧采集与结构基线 | `cargo run -p app -- --replay …` |
| [`math.rs`](../crates/app/src/math.rs) (~0.9k) | LaTeX 后端 trait、`latex-rust` SVG（PNG 可回退）实现、公式纹理缓存、错误类型 | `cargo test -p app --lib math::` |
| [`markdown.rs`](../crates/app/src/markdown.rs) (~0.3k) | 浮窗 Markdown 预处理（单换行→硬换行、最小内容宽度测量） | `cargo test -p app --lib markdown::` |
| [`image_store.rs`](../crates/app/src/image_store.rs) (~0.5k) | 内部图片 PNG 缓存（32 张/64MB）与 `pd-img` loader | `cargo test -p app --lib image_store::` |
| [`ink.rs`](../crates/app/src/ink.rs) (~0.24k) | 墨迹手势状态机（纯逻辑）：页面空间采样、0.5 抽稀、2000 点上限、收笔判定 | `cargo test -p app --lib ink::` |
| [`persist.rs`](../crates/app/src/persist.rs) (~1.6k) | 存档 JSON（手写序列化 + 极简 JSON 解析）+ 版本迁移 | `cargo test -p app --lib persist::` |
| [`settings.rs`](../crates/app/src/settings.rs) (~0.7k) | `settings.json`（缺字段默认、坏文件改名 `.bad-*`、原子写） | `cargo test -p app --lib settings::` |
| [`export.rs`](../crates/app/src/export.rs) (~1.0k) | 写回 job 组装、`--writeback` 子进程调用、校验与原子改名 | `cargo test -p app --test writeback_cli` |
| [`writeback.rs`](../crates/app/src/writeback.rs) (~0.5k) | 子进程侧 `--writeback` job 执行 | `cargo test -p app --test writeback_cli` |
| [`compact.rs`](../crates/app/src/compact.rs) (~0.2k) | 整理副本子进程入口与校验 | `cargo test -p app --test compact_cli` |
| [`history.rs`](../crates/app/src/history.rs) (~0.3k) | 撤销栈（带 `affects_pdf` 标记的修订号） | `cargo test -p app --lib history::` |
| [`annotations_md.rs`](../crates/app/src/annotations_md.rs) (~0.2k) | 注释摘要 Markdown 渲染 | `cargo test -p app --lib annotations_md::` |
| [`json.rs`](../crates/app/src/json.rs) (~0.3k) | 极简 JSON 解析/序列化 | `cargo test -p app --lib json::` |
| `clock.rs` / `diag.rs` (~0.2k 合计) | 可注入时钟（回放/测试）、诊断去处（stderr 或内存缓冲） | `cargo test -p app --lib clock::` |
| `main.rs` / `lib.rs` | 启动、子命令分发（`--writeback` / `--compact` / `--replay`）、模块导出 | 人工 |

约定：**能脱离窗口验证的逻辑一律放 `view.rs`**；`app.rs` 只留"读输入、调会话、画"。

## 2. 每帧顺序（`app::frame::frame`，由 `PdfReaderApp::ui` 转发）

```text
1. handle_dropped_files → 保存确认 → 处理待打开文件 → 恢复当前文档阅读位置
2. session.take()            借出会话，避免与其它字段借用冲突
3. collect_commands           键盘 → 会话命令和仅本帧有效的画布快捷键
4. pending_layout → session.set_layout  仅在用户切换布局时执行，初始布局在提交会话时设置
5. apply_and_pump            session.handle(命令) + pump 事件
6. 预览窗口判定（previewing）       缩放/旋转后 160ms 内暂缓提交主视图渲染
7. ensure_textures            按预算裁剪并上传缺失的可见内容和整页底图
8. draw_toolbar             顶栏（三行；全屏时为悬浮 Area）
9. begin_preview_frame → draw_sidebar(ui, &mut session)    侧栏（目录 / 自定义preview 两个标签页）
10. draw_status             底部状态栏
11. draw_canvas(ui, &mut session, shortcuts)    滚轮/拖动 → 页面 → 高亮/链接/标注 → 删除命中项 → 浮窗 → 悬停预览
12. RequestVisible            提交渲染（预览窗口内跳过）
13. draw_password_prompt / draw_edit_dialogs（草稿确认或输入窗口）
```

侧栏和画布逐帧请求预览缺少的瓦片。关闭预览后，下一次 `RequestVisible` 会取消已无用途的任务。
翻页或缩放时取消的旧任务不会弹出错误。单块连续两次渲染失败后提示页码和原因，暂停重复提交。
可跳转至该页重试，或在关闭预览后重新打开。

画布内部的顺序（决定遮挡关系）：

```text
纸张(白底+页框) → 底料 → 主图层(Preview/Tiles) → 瓦片红线(可选诊断)
→ 选区/搜索高亮 → 链接框 → **标注叠加层（高亮/下划线/删除线/墨迹 + 正在画的一笔）**
→ 引用点 → 内容空间浮窗(draw_floats)
→ 正文原位编辑框 → 临时悬停预览(draw_hover_preview) → 侧栏悬浮浮窗
```

"后画的在上面"：临时预览必须在固定浮窗之后，才能与"点击取消"竞争时赢。

## 2.5 消息记录侧栏

顶栏「消息」开关打开右侧消息记录：

- 最多保留最近 100 条状态消息；
- 每条带本地时间 `HH:MM:SS`；
- 可滚动回看；「清空」清空历史；
- 记录在帧首采集上一帧最终状态，连续相同文本不重复；
- `CHECK_PDF_FILE` 的 qpdf 检查结果也写入这里。

## 3. 面板结构

| 区域 | 内容 |
| --- | --- |
| 顶栏（`Panel::top`，全屏为 `Area`） | 第 0 行：文件路径（中间截断）+ **`文件` 菜单**（保存 / 另存为… / 整理副本… / 导出注释摘要… / 最近打开 / 原地保存前备份）；第 1 行：侧栏开关、＋文字/＋图片预览、Pin悬浮响应、**Markdown**；第 2 行：上一页/页码/下一页、缩放比与菜单、顺/逆时针、平移/选字、**注释工具 ▾**（高亮/下划线/删除线/墨迹/便签，弹出菜单）+ **样式** 按钮、纵向/横向、横向滚动、引用显示、全屏；Pin悬浮响应 / 横向滚动 / Markdown / hover MD / 链接框 / 引用点 / 标注七个开关写入 `settings.json` 并恢复；「样式」菜单显式切换浅色/深色（`ui.dark_mode`） |
| 侧栏（拖拽条 + 自绘面板） | 标签页「目录」（虚拟化行）/「自定义preview」（行单击唤出浮窗，行末 `⋯` 菜单） |
| 中央画布 | 见 §2 画布顺序；左侧 5px 拖拽条 |
| 底部搜索栏（中央区域 `Panel::bottom`） | 命中计数、上一条/下一条、输入框 |
| 状态栏 | 页码、缩放、消息、错误 |
| 浮窗层 | 固定浮窗（可拖动/改大小/关闭/点击置顶）+ 临时预览（最上层） |

### 全文搜索

Ctrl+F 打开搜索栏并聚焦输入框。输入非空关键词，按 Enter 或点「查找」从第一页搜索，默认忽略大小写。全词和区分大小写仅供核心接口使用。搜索栏和画布共用一份结果。

- 查到内容后定位第一处，显示当前序号与总数。「上一个」「下一个」按页序循环，定位到命中的首个矩形。没有矩形时只跳页。
- 编辑或清空关键词立即移除计数、跳转按钮和高亮。查询结束后若无命中，显示「未找到」。读取出错时显示「搜索失败」，悬停查看原因。
- 按 Esc、再按 Ctrl+F 或点「关闭」均可收起搜索栏并隐藏高亮。同一会话中重新展开时保留关键词、结果和当前序号。写回 PDF 或切换文档时的状态见[文档切换与交互](architecture-review.md#文档切换与交互)。

## 4. 交互状态机

`InteractionState` 分开记录基础阅读工具、当前模式和进行中的拖动。注释、便签选点、自定义预览选点、
等待移动墨迹和截图互斥。切换工具会取消未完成的编辑。切换文档后从平移开始，保存重开保留阅读工具和正在使用的墨迹或文本标记工具。
普通阅读时按住 Shift 临时交换平移和选字，拖动中改变 Shift 不会改变本次手势。
画布把拖动起点固定在按下的位置，每帧只更新一次。文本标记在松手当帧生效，从空白处按下不会复用旧选区。

一次 Esc 只处理一项。编辑窗口、模态框或截图先处理自己的键盘输入。
画布右键菜单打开时先关闭菜单。画笔或墨迹移动中按 Esc 取消本次拖动，松手后不写入历史。
没有拖动时，搜索栏优先于注释工具关闭。退出注释工具后恢复最初的阅读工具。

| 状态 | 进入 | 退出 | 行为 |
| --- | --- | --- | --- |
| `Drag::Pan` / `Select` | 工具栏「平移/选字」 | 切换工具 | 平移 = `ScrollBy`；选字 = `SelectBegin/Extend`（起点不在字上时不做动作） |
| `Drag::Ink`（墨迹工具） | 工具栏「墨迹」 | 抬笔入库；`Esc` 或切工具 → **丢弃整笔** | 按下（`press_origin`）起笔 → 拖动累积**页面空间**点（0.5 抽稀、2000 点上限）→ **抬笔时** `annotate_ink`（一笔 = 一条标注 = 一次撤销）。拖动中只画临时折线，不进标注集合、不产生命令 |
| Pin（自定义 preview 取点） | 文字/图片预览图标按钮 | 选点完成、Esc 或切到选字、截图、注释工具时退出 | 平移、缩放、翻页保留取点。取点时隐藏的浮窗不拦截点击或滚轮。点击页面打开对话框，图片预览继续框选截图 |
| 截图模式（`CaptureState`） | 截图按钮 / 图片 preview / 点击引用点 | `Enter` 保存、`Esc` 取消 | 主视图动作全部短路（但 `pump` 继续）；蒙层挖洞；`Enter` 后输出区域信息（stderr） |
| 悬停预览 | 指针在带落点的页内链接 / 侧栏 Pin 行上 | 指针离开 / 滚动静默窗口 / **正在画墨迹** | 显示目标区域截图；已有同来源浮窗时改为高亮置顶；画墨迹期间一律不弹 |
| 原位编辑 | 双击页码/缩放/浮窗标题 | 失焦或「完成」 | 编辑期间不采集视图键盘命令（`memory().focused()`） |
| 正文编辑 | 标题栏编辑图标（正文双击在能落到 body 时也可用） | 「保存」/「取消」/关闭窗口 | 打开可调整大小的正式 `Window`；内部 `ScrollArea` + 多行源码编辑器，不受浮窗尺寸限制；双击位置尽量把光标/滚动放到源码对应处（纯文本精确，Markdown 按纵向比例近似）；保存走原 `SetBody`/`SetPreviewBody` |
| Markdown 浮窗 | 顶栏「Markdown」开启（全局） | 关闭开关 | 文字浮窗改为 Markdown 阅读视图：标题栏拖动，正文内部滚动/点链接；外部链接只提示，`pd-float://` 浮窗链接在应用内跳转；图片浮窗不受影响 |
| Markdown/数学帮助 | 顶栏「?」 | 关闭窗口 | 列出 Markdown 与数学语法、当前后端能力、支持/不支持与限制；错误在状态栏提示 |
| 密码框 | `CoreError::PasswordRequired` | 输入正确密码重试 | 模态 |

### 4.1 标注

* **几何只在未旋转页面空间**；叠加层在画布上按布局换算后绘制，**不进渲染管线**（不产生 `RenderKey`、不改瓦片）。
* 种类：高亮 / 下划线 / 删除线（文本行矩形）+ **墨迹**（折线 + 页面空间线宽）。新建时文本类默认半透明黄、
 墨迹默认不透明深色（`pdfcore::annotation::{TEXT_MARK_*, INK_*}`）。
* 墨迹绘制（`paint_ink`）：**按页面矩形裁剪**（跨页拖拽时不会画到相邻页的空白上，与 PDF 阅读器一致）；
 折角补半径 = 半线宽的圆点（egui 的折线逐段四边形，直角处会漏缝）。
* 空正文浮窗仍保留标题栏编辑图标 和正文双击入口，不会因为 `Text("")` 省掉命中区域；
  Markdown 模式空正文不创建 ScrollArea，直接用一个正文点击层接收双击。
* 空窗口可输入或粘贴本地 PDF 路径（相对路径从进程工作目录解析），按回车或点“打开”。
  打开失败时保留路径供修改，窗口显示错误摘要，多行详情可展开并复制。终端同步输出 `[open]`，密码提示另行处理。
* 拖放打开前会打印 `[drag] hovered/dropped files: ...`；Linux Wayland 的 winit 0.30
  后端不实现外部文件 DnD（指针显示禁止）。实测可用 `env -u WAYLAND_DISPLAY cargo run -p app`
  走 X11/XWayland；`WINIT_UNIX_BACKEND=x11` 在本环境不可靠。
* `Ctrl+S` 在普通阅读、搜索和截图时可用。正文编辑器提示用 `Ctrl+Enter`。
  新建便签、自定义预览和其他模态框打开时先完成或取消当前操作，防止保存重开清掉输入草稿。
* 注释几何进入模型前按页面的 `MediaBox ∩ CropBox` 原点归一化；写回 job 再带回该原点，
  避免原点非 0 的 PDF 上注释整体偏移。
* 注释正文**直接属于注释**（`Annotation.body`），点击注释打开独立浮窗（`FloatOwner::Annotation`），
 双击正文/编辑图标 打开正式编辑窗口，显式保存为一条 `SetBody` 撤销命令；不进侧栏、不写 `.json`。
* 「保存」是一个入口：PDF 脏就写回 PDF，自定义数据脏就写 `.json`；星号是两者合并的脏位；
 Ctrl+S 同路径；旧 `.annot.json` 不读取、不生成。
 撤销/重做回到保存点时对应脏位会清零；未保存的新注释关闭/切换文件即丢弃。
 同一会话内，保存或另存后撤销删除会恢复外部注释原件。再次保存时原件追加到该页注释数组末尾，重叠注释的前后顺序可能变化。
* 打开时提示注释读取或索引不完整的页数。只读页上点击便签工具的放置位置会提示页码，保持便签工具选中，可继续在其他可写页放置。整份读回或索引失败时提示全部注释只读。
* 外部注释也进入主集合：点击打开正文浮窗、可改正文/删除；几何/颜色仍只读。
 正文修改和删除在保存时按对象号或内联位置落盘。侧栏和导出摘要分别标记「内联」和「只读」。
 侧栏「注释 → 筛选 → 仅只读」按实际编辑权限筛选，索引完整且允许批注的内联便签可改正文、删除。
 搜索框与筛选在第一行。可用宽度小于 210 个逻辑像素时，「按页」与「最近修改」收进「筛选」菜单。搜索正文或作者，点 × 清空。侧栏顶部标签可换行。
* 多段墨迹的每条有效路径分别绘制和命中。点任一笔打开同一浮窗，笔间空白不连线。侧栏只列一条，删除和撤销作用于整条。
* 悬停/右键删除**只看几何**，与“有没有正文”无关。
* 注释的正文 / 作者 / 时间**只存 PDF**（旧 `.annot.json` 已完全不读不写）：
 平时只存内存，写进 PDF 后是 `/Contents`、`/T`、`/M`、`/CreationDate`；重开时由读回恢复
 （时间按本地时区显示）。点标注打开浮窗；正文缺失时显示"正文已丢失"但不影响加载。
* **指针归属 / z 序**：画布内容的原始命中（注释、链接、右键目标）先裁剪到画布矩形，
  再排除弹层/窗口/模态（按**图层顺序**判断，非 Background 层）和连续动作，
  最后排除**任意浮窗矩形**；浮窗内部则按 `floats`
  顺序（后画在上）判定，双击只认最上层浮窗的正文区，标题栏按钮不会被下层正文抢。
  指针落在编辑窗口/弹层（非画布本层）时，浮窗的 raw click 置顶、标题/正文/按钮
  拖动全部跳过；编辑窗口背景不再把下面浮窗置顶。画布 hover（链接/注释）与点击也先走
  `canvas_hover_allowed`：canvas 矩形 → 非画布本层 → 浮窗/连续动作；链接 hover、
  点击链接、选字、便签选点都不会穿过编辑窗口。
  因此高浮窗标题栏压在低浮窗正文上时，编辑/关闭仍属于高浮窗。
* **浮窗引用链接**：标题栏 `↗` 复制当前浮窗的 `pd-float://` 链接，`→` 跳到来源页/位置；
  文字和**图片 preview**都提供，注释也提供。正文 Markdown 里点击这类链接会打开/置顶目标浮窗
  （已打开则高亮一段时间），断链或旧写法歧义只在状态栏提示。语法：
  `pd-float://annotation/<page>/<id>`、`pd-float://preview/<record_id>`；
  旧写法 `annotation/<id>`、`preview/<page>/<id>`、`preview/<id>` 兼容（页号 0 起）。
  不自动扫描、不级联打开；链接不写进 `.pdf.json`，只存在于浮窗正文文本里。
  内部注释依赖 `/NM = pd-fr:<id>`；外部注释默认不给复制入口，`?` 中可开启
  “允许跨会话外部注释链接”，链接带当前文档加载 token，跨会话按页号/类型/创建时间校验
  或弹确认框。
  注释 id 是**会话内** id：重开后可能变化（外部注释尤其），跨文档粘贴若 id 恰好相同会指向
  目标文档里的同名注释——目前不做文档身份校验，也没有全局映射。
* 注释列表 tooltip：正文摘要 + `类型 · 作者 · 自有|外部 · 内联 · 只读`（按需显示），**第二行**是
 `创建 … · 修改 …`（两者相同只显示"创建"；没有时间就不显示）。作者替代了原来的"第 N 页"——
 列表本来就按页分组。作者缺失显示"未署名"。
* 注释列表顶部：**视图**（按页 / 最近修改）、**搜索**（正文/作者，忽略大小写）、**筛选**菜单
 （类型、仅外部、仅只读）。按页视图的页头可**折叠**并显示该页条数；最近修改是平铺列表，
 按修改时间倒序（没有时间的排最后）。
* 删除：悬停 + `Delete`，或右键菜单「删除标注」；两者都可 `Ctrl+Z` 撤销。
  悬停只在**画布内、且未被浮窗覆盖**时成立（指针移到侧栏/顶栏、弹层上或浮窗上时
  `hovered_annotation` 会立即清空，`Delete` 不会误删上一条）；悬停不再改变浮窗高亮或层级。
* **便签**：`注释工具 → 便签` → 点击页面位置 → 输入正文 →「添加」（一条撤销记录）。
 便签模式与四种标记模式互斥：进入任一方都会退出另一方（不再出现"两种同时选中、Esc 回到便签"）。
 与墨迹一样，**便签不改变阅读模式、也不高亮平移/选字**；进入时记住当前阅读模式 A，
 `Esc` 回到 A；点任一阅读模式则直接切换并丢弃 A。
 在注释模式之间切换（高亮↔墨迹↔便签）**不会改写 A**，Esc 始终回到最初进入注释前的阅读模式。
 画布上显示带折角的小图标；点击打开正文浮窗，双击正文沿用浮窗编辑；侧栏类型筛选有「便签」。
 暂不支持拖动/缩放。
* **移动墨迹**：**平移工具或选择工具**下 `Ctrl+拖拽` 或 `Alt+拖拽` 一条自有墨迹（悬停时指针变抓手）→
 平移。也可以右键「移动（拖动）」选中后直接拖。拖动仅预览位移，松手才提交一条编辑。
 `Esc` 取消本次移动。松手后用 `Ctrl+Z` 回原位。隐藏或只读的墨迹无法移动。
 外部墨迹拒绝（会提示）。写回时旧对象删除、按新几何重建。
 （`Alt+拖拽` 在部分 Linux 桌面上会被窗口管理器抢去拖窗口，所以主推 `Ctrl+拖拽` 或右键入口。）
* 已有注释改样式（自有注释）：右键「颜色 / 透明度（高亮）/ 线宽（墨迹）」，可撤销；
 外部注释只读（不重建，避免变成自有对象）。新注释的默认样式来自 `settings.json` 的
 `annotation_defaults`（[persistence.md](persistence.md) §6）。
* 撤销：全局单栈（`Ctrl+Z` / `Ctrl+Shift+Z`）+ 可视历史窗口（点击行只定位，不做状态跳转）；
 历史窗口**虚拟化**（`ScrollArea::show_rows`，行高 18、最大高 360）—— 1000 条编辑时也只排版可见行
 。
* 压力门槛：回放 `ink_many.json`（1000 条）+ 结构基线保证"标注不进渲染管线"；
 时间上限只在测试里（debug 宽松值），见 [`testing.md`](testing.md)。
* **带注释的副本**：用「文件 → 另存为…」；另存为允许覆盖已存在的目标（对话框里勾选）。
  勾选时计算目标 PDF 与同名 JSON 的内容摘要。大文件可能需要等待。保存时若目标变化，保留对话框和输入路径，取消覆盖勾选。请核对后重新确认或更换路径。
  即使不写新数据文件，也要检查目标 JSON 是否变化。改路径或保存失败都会重置覆盖确认。
  若另一窗口正在保存同一文档，本次保存立即停止，编辑和撤销记录保留。另存新路径且取消同步原数据文件时只需要副本可写。
* **输入草稿**。关闭窗口、从最近文件打开或拖入另一份 PDF 时，先检查新建便签、文字预览题目与内容、图片预览题目、已有预览标题和正文。
  新建时完全空白的输入框、与原文一致的编辑不触发草稿确认。把原有标题或正文清空仍算修改。
  「提交并继续」将当前草稿提交为一条可撤销的编辑。「放弃修改」只放弃当前草稿。「取消」或 Esc 保留输入并停止操作。
  图片预览仍在输入题目时需要继续编辑并截图，也可以放弃输入。确认框不会创建空图片。
  前台草稿处理完后会继续检查后台正文。重复拖放或关闭不替换已挂起的目标。提交失败保留输入，停止关闭或切换。
  草稿未处理时，文件菜单禁用保存和另存为，Ctrl+S 提示先完成输入，文件写入入口也会拒绝保存。
* **文档保存**。所有草稿处理完毕后，若文档仍有改动，关闭或切换前再显示「保存并继续 / 另存为… / 不保存 / 取消」。
 检测到原 PDF 内容变化、缺失或无法核验时，关闭或切换只提供「另存为… / 不保存 / 取消」。
 只写预览、引用点等数据和修复重复注释编号时同样检查。属性未变的替换可能在点击保存时才提示。
 另存副本会使用打开时的 PDF 和当前编辑，禁用「写入原 PDF 的数据文件」，默认写入新数据文件。
 另存为选择原路径时，显示原地保存确认及待写入内容。副本的两项 JSON 选项仅在选择新路径时显示。
 确认原路径不能绕过 PDF 或 JSON 的冲突检查。整理副本前也会核验源 PDF。
 写回细节与排查见 [writeback.md](writeback.md)。
* **存档与 PDF 配对**。打开 v1–v5 存档时会提示核对旧笔记并显示未保存标记，首次保存才写入 v6 指纹。
  两个文件一起改名并保留同名对应关系后可以正常打开。只改注释且已有存档时，保存确认框会说明同步更新 PDF 指纹。
  另存时若同时写原件和副本的数据文件，两份存档分别对应各自的 PDF。取消写入新数据文件时，无法匹配副本的已有 JSON 也会阻止替换。
* **指纹不匹配**。仅当 v6 存档通过其余校验时显示选择框，列出两个路径、文字与图片预览数、引用点数。
  默认「不加载，继续阅读」，此时原 JSON 受保护。另存可保留新笔记。也可在「文件 → 重新建立数据文件…」确认用当前数据替换旧 JSON。
  重建只保存自定义数据，待写回的 PDF 注释仍显示未保存。取消打开或按 Esc 保留原会话，关闭窗口按钮也会先取消本次选择。
  「加载已有数据」会显示未保存标记，方便核对预览和截图。退出时可放弃这次关联。另存为默认只写副本，可主动勾选同步原数据文件。
  手动关联后首次更新原 JSON 及明确重建时均强制备份旧 JSON。加密 PDF 仍不支持写入。
* **存档受保护**。打开时若指纹字段损坏、JSON 有未知或重复字段、无效记录、页码或引用点错误，状态栏提示原因。
  PDF 仍可阅读，存档内的预览、引用点修改和自定义链接整份跳过。原地写入自定义数据会失败，当前编辑和撤销记录保留。
  另存为时原数据文件选项禁用，新文件仅包含当前会话的数据。若已有目标 JSON 无法通过校验，勾选覆盖后仍会停止写入。
* **导出注释摘要**：`文件 → 导出注释摘要…` → 同目录 `<stem>.annotations.md`（不覆盖，递增）。
 内容：# 文件名 / 共 N 条（含外部 M 条）/ 按页分组；每条标题 `序号. 类型 · 作者`，
 下一行 `创建 … · 修改 …`，正文用引用块（空正文写"（无正文）"）。
 渲染是纯函数 `annotations_md::render`（有单测）。
* **保存**：`文件 → 保存` 显示确认框，`Ctrl+S` 直接执行保存。JSON 和 PDF 先暂存，复查后逐个替换，
 涉及 PDF 时重开并恢复视图。暂存内容变化会中止保存，重开时注释正文不符会触发回滚。
 失败时保留编辑，菜单对话框显示错误，快捷键在状态栏报告。
 Unix 下，覆盖和备份保留原文件的普通权限位，新建文件默认只允许本人读写。
 原 JSON 新建、变动、删除或无法解析时，另存到新路径，取消写入原数据文件，勾选写入新数据文件。
 关闭或切换过程中另存为后如果仍有未保存数据，继续提示。启用备份时分别保留被替换的原 PDF 与 JSON。
 删除最后一条注释仍有待保存的 PDF 改动，可以写回空注释集合。
* 切换到另一份 PDF 后，清空搜索、浮窗、手势和上份文档的撤销历史。没有阅读记录的文件从第一页纵向打开。
  已有记录的文件恢复自己的页码、缩放、滚动锚点和布局方向。恢复完成前再次切换或关闭也保留原记录。
* 保存后重开或切换到另存的副本时，保留阅读位置、当前旋转、预览及撤销历史。旋转仅在当前阅读过程中保留。
  原地保存保留已打开的正式浮窗，包括注释正文、自定义预览、固定的引用点和截图。位置、尺寸与层叠顺序沿用。删除来源时关闭的浮窗不会因保存重现。
  写回 PDF 重建会话时仍清除悬停提示和全文搜索命中。另存并切换副本或手动重开文件时关闭浮窗，窗口布局不写入存档。
  存档中的预览页码超出实际页数时，仍可阅读 PDF，原 JSON 受保护，新笔记可以另存到新路径。
* **整理副本**：`文件 → 整理副本…` → 对话框（默认同目录 `<stem>.compact.pdf`，已存在则递增）→
 **子进程**跑 `--compact`（与导出/写回同一条隔离策略：主进程有渲染线程，校验会碰裸 FFI）→
 状态栏报告 `已整理：<原> → <新>（-33%，丢弃 N 个旧对象）`。
 只写新文件、**不切换当前文档**、不动 `.json`。
 `changes().pdf`（有待写入的注释改动或编号修复）时对话框显示红字"当前注释改动尚未写入 PDF，不会被整理进副本"，
 但**不阻止**整理；目标已存在、加密、带签名、已经很紧凑都会拒绝并给出原因。
 算法与边界见 [architecture.md](architecture.md) §4.6 与 `backend-pdfium/src/pdf_compact.rs`。

* **重开即从 PDF 导入**：打开文件就会按 PDF 读回注释；
 所以"丢弃内存改动、以 PDF 为准"不需要单独入口：**「从 PDF 重建」已移除**。
 未写回 PDF 的注释在关闭/重开时会丢，这是既有语义。
* **最近打开**：`文件 → 最近打开` 列出 `settings.json` 里的 `documents`（最多 8 条，
 显示文件名与上次页码）；文件不存在时禁用并提示。打开后会按该文件的上次页码/缩放恢复。

## 5. 浮窗（`Float`）

* 浮窗用 `FloatContent::{Text, Image}` 表示内容，`FloatOwner` 标明注释 ID 或自定义预览键。
  引用点浮窗另用 `origin` 保存页码和页内下标。删除一条预览只清理它的浮窗、缓存和截图目标。
  删除前面的条目时，已打开的浮窗、题目和正文编辑器仍指向原记录。
* **尺寸权威来自浮窗自身**（`Float.body`）：只在创建与拖右下角改大小时写入，
 回写到记录（`body_size`），**不从矩形反算**（避免亚像素误差逐帧漂移）。
* 标题栏按钮（SVG 图标）：关闭、编辑文字、复制引用链接、跳到来源；
  图片 preview 浮窗同时有图片引用、复制链接、跳到来源；引用点/dest 浮窗有
  关闭 + 图片引用（有图片记录时）+ 跳到来源（`DestMark.point`）；截图/测试浮窗
  没有链接/跳转。
* 层级：`floats` 的顺序即 z 序；点击/标题栏点击 → `move_to_last`；临时预览最后绘制。
  交互（拖动/按钮/双击编辑器）同样按这个顺序判定；被高浮窗盖住的部分不会再把事件漏给低浮窗。
  每个浮窗还会先注册一个**只感知 drag 的全 rect 遮罩**（在本浮窗自己的正文/标题/手柄之前），
  因此 Markdown 正文这类"只感知 click"的区域在拖动时也会挡住下层浮窗和 PDF 正文，
  但不会挡住正文里的文字选择/滚动条（它们注册得更晚）。
* 关闭：右上圆形关闭按钮（SVG 交叉线，跨平台可见）。
* **Markdown 阅读视图**：顶栏「Markdown」是**全局开关**（`settings.json` 的 `ui.markdown_floats`，
 默认关闭）。开启后所有**固定文字浮窗**（自定义文字 preview、注释/便签正文）改用
 `egui_commonmark` 渲染；图片浮窗、侧栏悬浮的临时预览不变。
* Markdown 只改变**显示**：源文本仍是 `CustomPreview.text` / `Annotation.body`，保存语义、撤销、
 写回 `/Contents` 全部不变；`Float.body` 不因开关变化。
 正文默认允许选词/复制，因此双击文字可能先选中词；**标题栏编辑图标** 是稳定入口，打开统一的正式编辑窗口。
 编辑器高度跟随窗口、按钮固定在底部；每次打开换一个滚动会话（不同文本不继承滚动位置），
 窗口大小仍由 egui 记忆。
* 正文窗口的「保存」或 `Ctrl+Enter` 将修改提交到文档，`Ctrl+S` 再写入磁盘。正文编辑期间暂停文档撤销和重做。
  有修改时删除当前来源会被拒绝，编辑器保留草稿并提示先保存或取消。仍可删除其他条目。
  点编辑器或所属浮窗的关闭按钮、切换文件或退出软件时，先确认有修改的草稿。
  在确认框中点「取消」或按 `Esc` 会返回编辑。选择「提交并继续」后若提交失败，保留草稿并停止后续操作。
  在正文编辑器直接点「取消」或按 `Esc` 会放弃草稿。
* 正文内是独立的 `ScrollArea`，且**填满 body 高度**：短内容也把横向滚动条放在浮窗底部；
 改变浮窗大小只需重新排版（正文每帧渲染，不依赖旧尺寸缓存）。
 标题栏拖动窗口，正文滚动/点链接；右下角缩放手柄与滚动条错开。
 滚轮/缩放只在指针**不在任何浮窗上**时驱动 PDF；在浮窗上时归浮窗内部。
* 代码块/表格/长 ASCII token 会按真实字体测一个最小内容宽度；超过 body 时由横向滚动条承载，
 `Float.body` 仍不变。表格使用 `CommonMarkViewer::show` + 外层 `ScrollArea` 的完整渲染路径；
 `show_scrollable` 的视口切片路径在 0.26.0 会把表格排到视口右侧，因此不采用。
* 外部链接**只提示**（状态栏显示 URL），不打开浏览器；与 PDF URI 的现有行为一致。
* 内部图片用 `pd-img` 伪协议：图片 preview 的固定浮窗点 @，引用点标记右键「复制图片引用」；
  正文编辑窗口也可从「插入内部图片」列表追加。临时预览本身可点击或拖动固定。
  导出 Markdown 摘要时，已缓存的内部图片替换成 `data:image/png;base64,...`；内部存档仍保留引用。
  正文浮窗和启用 Markdown 的悬浮预览按记录 ID 共用图片。最后一个使用者关闭或关闭 Markdown 后，
  下一次绘制释放相应的解码缓存和纹理。成功打开其他文档时清除旧文档的内部图片，打开失败保留原图。
  sidecar 从 v4 开始保存
  `image_id`/`image_revision`，PNG 字节按需缓存（32 张/64MB 上限）。不加载本地/网络图片。
* 滚轮/缩放在指针位于任意 Window（如正文编辑、帮助窗口）上时不驱动 PDF；
 多个浮窗重叠时，滚轮只归 z 轴最高的那个浮窗；画布拖动/点击仍可按原方式操作（编辑器窗口不是模态）。
* **LaTeX 数学**：`$...$` / `$$...$$` 经 `MathBackend` trait（当前默认实现 `latex-rust` SVG）
  生成矢量 SVG，再按目标像素光栅化成 egui 纹理；按公式/行内/DPI 缓存（最多 64 条，超宽降采样/回退）。
  目标像素由公式逻辑尺寸 × `pixels_per_point` × 质量倍率决定；高 DPI/缩放更清晰。
  `PDF_READER_MATH_BACKEND=png` 可临时回退旧 PNG 后端做对照；
  默认构建是 `latex-rust` SVG；`./scripts/build.sh --backend latex-png` 可编译默认 PNG 的二进制，
  `--backend ratex` 可编译默认 RaTeX 的二进制（可选 feature，不进入默认构建）。
  运行时仍可用 `PDF_READER_MATH_BACKEND=svg|png` 覆盖。
  RaTeX 的 `\text{中文}` 依赖系统 Unicode/CJK 字体；没有系统字体时设置
  `RATEX_UNICODE_FONT=/path/to/CJK.otf`。若字体不覆盖汉字，会回退原文并提示，
  不再用缺字形占位把同一行文字拉宽。
  应用**不自行**设置系统缩放/UI zoom，`pixels_per_point` 由 eframe/winit 从窗口系统继承；
  Linux 可用 `WINIT_X11_SCALE_FACTOR=2` 验证高 DPI 路径。
  行内公式会显式把当前行高设为“正文行高与公式高度取大”；同一行内公式前后文本的基线
  仍受 `egui_commonmark` 行布局限制，待后续 patch 行布局根治。
  解析失败、缺字形（如 STIX 没有 CJK，`\text{中文}` 或全角标点 `，`）、超长/超纹理限制
  都会回退原文，并在状态栏提示原因（下一条消息可直接顶替）；顶栏「?」有支持/限制说明。
  显示公式 `$$` 块内的空行会在渲染前去掉（CommonMark 空行会断段）；`~` 作为不断行空格会在渲染前转换为空格（后端本身把 `~` 当字面量）。
  如果公式没有正确识别，应把行内 `$...$` 换成块级 `$$...$$` 重试。
  浮窗内锚点：标题写 `## 标题 {#id}`，链接写 `[文字](#id)`；每个浮窗使用独立 Markdown 缓存，点击后在当前浮窗内滚动到标题。
  数学纹理只是临时缓存，不持久化、不写回 PDF。
* **换行策略**（本应用对笔记正文的约定）：代码块之外，单个换行按硬换行渲染（保留用户按 Enter
 写的行结构），空行仍是段落分隔；源文本不被改写，只影响渲染前的预处理。

## 6. 侧栏

* 目录：打开文档时 `view::flatten_outline` 摊平成行，`ScrollArea::show_rows` 只布局可见行。
* 自定义preview：每行 = 类型符号 + 标题（截断）+ 页码 + `→`（跳转）+ `✎`（改题目）+ `❎`（删除）；
 行为**先占位 → 绘制 → 最后在同一矩形上 `ui.interact`**（否则 hover/click 全不生效）。
* 注释行与 preview 行同构：整行单击/hover/右键；右侧透明 `⋯`；hover 整行背景变化；
  右侧空白也能弹菜单；按页分组标题仍保留。
* 悬浮：有正式浮窗 → 只高亮置顶；没有 → 显示临时预览（可被「Pin悬浮响应」开关关闭）。
* 行末 `⋯` 与右键弹同一菜单：复制引用链接、跳到位置、编辑标题、删除、复制图片引用（图片）；
  注释行：复制引用链接（外部注释按设置置灰）、跳到位置、删除。行单击仍是打开/置顶。
  临时预览默认是**轻量缩略**：文字直接按纯文本截断绘制，图片直接画纹理；不跑 Markdown/数学/
  内部图片引用。开启顶栏「hover MD」后才走完整 Markdown/数学/图片引用（会触发 owner 渲染），
  并可能引入滚动/链接交互；点击固定后始终进入完整 Markdown 渲染路径。

## 7. 纹理上传与裁剪

`PageRenderState` 跟踪可见页和页面纹理。目标范围含可见页、相邻页和当前页。
`KeyedStore::retain_for_view` 优先保留可见内容，再安排整页底图和最近旧波段。
同一张图只计一次，预取页的整页图也受预算约束。常规容量为 128 张，默认字节预算为 256 MiB，
超过这两项限制时仍保留当前可见内容。调整方法和估算范围见 [渲染说明](rendering.md)。

拖动期间只裁剪，松手后每帧最多上传 40 张。页面滚出视口后清除该页的等待时间和绘制决策。
旋转角度或设备纹理单边限制改变时，清空旧网格的页面纹理。

## 8. 与核心的接口（只在会话上）

| 用途 | 调用 |
| --- | --- |
| 布局/视口 | `layout()` / `placement(page)` / `visible_pages(&mut out)` |
| 渲染 | `apply_and_pump` 取回结果，画布绘制后由 `frame` 提交 `RequestVisible` 并检查 `pending_renders()` |
| 纹理 | `image_for(page)` / `tiles_for(page)` / `tile_grid(page)` / `render_scale(page)` |
| 预览截图 | `region_tiles` / `request_region`（见 [`persistence.md`](persistence.md) §4） |
| 文本 | `text_position_at` / `highlight_selection` / `selected_text` / `search` |
| 导航 | `navigation()`（打开时已解析）、`link_at` |

## 9. 可测试性接缝

| 接缝 | 作用 |
| --- | --- |
| `PdfReaderApp::new_headless(clock, diag, initial)` | 无 `CreationContext` 也能构造（回放/测试） |
| `Clock`（`clock.rs`） | 行为性截止时间（160ms 预览窗口、400ms 兜底、250ms 静默、高亮消退）统一读它；测试注入可推进的手动时钟。**耗时测量**仍用真实 `Instant::now()` |
| `Diagnostics`（`diag.rs`） | 诊断去处：stderr 或内存缓冲（按动作分组） |
| `render.last_plan: HashMap<PageIndex, PlanStamp>` | 每帧每页的画法快照（无条件记录），`[画法]` 边沿触发与回放断言共用 |
| `KeyedStore::iter()` | 把 egui 的 `TextureId` 反查成 `RenderKey`（回放器据此判断"哪些格子是清晰层"） |
| `view::region_device_rect` | 预览区域的像素矩形（唯一来源：拼图与断言共用） |

## 10. 已知债务

* `app.rs` 已拆成 `app/` 子模块（~0.6k 行只剩状态/构造/入口）；`view.rs` 仍有 ~4.2k 行，拆分可行性见 [roadmap.md](roadmap.md)。
 新逻辑优先落 `view.rs`；`app.rs` 拆分见 [roadmap.md](roadmap.md)。
* 每帧上传和像素转换的字节数仍随纹理尺寸变化。真实 GPU 上的延迟与显存占用需要真机观察。
