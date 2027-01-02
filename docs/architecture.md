# 架构

本文只描述现状与仍生效的约束。历史方案与逐条决策在 git 历史里。

## 1. 目标与边界

本地单文件 PDF 阅读器 + **注释写回**：

- 阅读：连续/横向滚动、缩放、旋转、单页/连续、选字复制、搜索、大纲、链接、引用点、浮窗截图、
 全屏、最近文件与阅读位置恢复。
- 注释：高亮 / 下划线 / 删除线 / 墨迹 / 便签；正文、作者、时间、颜色/透明度/线宽；
 撤销/重做；写入 PDF 后其它阅读器可见；从 PDF 读回。
- 自定义数据：preview（文字/图片）、链接、被引用点尺寸 → 同目录 `<pdf>.json`。
- 整理副本：去历史修订、生成更小 PDF；不覆盖源文件；拒绝签名/加密。
- 设置：`settings.json`（全局 UI、注释默认样式、每文件阅读状态、保存选项）。

不做：云端/账号、通用 PDF 编辑、把外部注释改成自有注释、旧格式迁移。

## 2. crate 与依赖方向

```text
    app（egui 外壳：胶水 + 纯逻辑 + 持久化/写回编排）
     │ 依赖
     ▼
    pdfcore（trait + 领域模型，零依赖，forbid(unsafe_code)）
     ▲
     │ 实现
  backend-pdfium（PDFium 适配；写回/整理用自带 FFI，只在子进程）
```

| crate | 角色 |
| --- | --- |
| `pdfcore` | 9 个 trait、领域类型、`DocumentSession`、几何/布局/分块/波段/缓存/调度/文本；`testkit` 假后端 |
| `backend-pdfium` | 文档几何、导航索引、渲染、字符级文本；`pdf_index`/`readback` 解析注释；`pdf_patch` 追加对象；`writeback`（子进程 FFI）；`pdf_compact` |
| `app` | `view`（纯逻辑，可测）+ `app`（egui 胶水、状态机）+ `persist`/`settings`（存档与设置）+ `export`/`writeback`/`compact`（写回与整理编排）+ `annotations_md` + `image_store` + `markdown`/`math` + `replay` |

## 3. 模块地图（按职责）

### pdfcore
- `geometry`：`Point`/`Rect`/`Size`/`Vec2`/`Rotation`/`Insets`，**坐标约定唯一实现处**。
- `layout`：`PageLayout`/`VerticalLayout`/`HorizontalLayout`/`PagePlacement`/`Viewport`/`ScrollAnchor`。
- `render`/`tiling`/`scheduler`/`cache`：渲染契约、渲染键、块几何、波段、后台调度、位图 LRU。
- `selection`/`text`：字符级文本、选区、搜索。
- `session`：命令进、事件出；`annotation`：标注模型与 `AnnotationStore`。
- `store`/`testkit`：少量持久化接口、内存假后端。

### backend-pdfium
- `document`/`raster`/`text`：PDFium 适配；`raster` 保证“块渲染 == 整页裁剪”。
- `pdf_index`：页面/Annots/对象号；`readback`：读注释（几何、颜色、正文、作者、时间）。
- `pdf_patch`：对象级增量（追加注释对象、正文更新、删除、内联注释更新）。
- `writeback`：写回任务编排；裸 FFI 在**子进程** `--writeback` 里执行。
- `pdf_compact`：xref 链解析 + 活对象表 + 重建 xref stream（`--compact` 子进程）。

### app
- `view.rs`：坐标换算、输入映射、`KeyedStore`、画法决策 `plan_page`、快照拼合、浮窗几何、
 摘要文案；**能脱离窗口验证的逻辑一律在这里**（生产 2008 行；测试在
 [`view/tests.rs`](../crates/app/src/view/tests.rs)，2245 行）。
- `app.rs`（~0.6k）：`PdfReaderApp` 状态/构造 + `eframe::App::ui` 转发到 `app::frame::frame`。
- `app/model.rs`（~1.0k）：`app` 子模块共用类型/常量/纯函数（`Float`/`AppEdit`/`Tool`/
  `CaptureState` 等；字段 `pub(super)`）。
- `app/state.rs`：`RuntimeState`（诊断/时钟/上一帧观察值）、`SaveFlowState`
  （另存为/整理/关闭确认/待保存）、`MarkdownState`（Markdown/数学/图片缓存）与
  `AnnotationPdfState`（对象号/读回/内外注释簿记）。四组都不持久化。
- [`app/interaction.rs`](../crates/app/src/app/interaction.rs) 管理阅读工具、互斥的临时模式和一次画布拖动。
  打开新文档时重置。保存重开保留阅读工具、墨迹或文本标记工具，清理手势和取点目标。
- [`app/textures.rs`](../crates/app/src/app/textures.rs) 中的 `PageRenderState` 管理页面纹理、预算、可见页、绘制决策和等待计时。
  纹理按渲染键复用，绘制决策仅跨连续可见帧复用。打开其他文档或保存后重开都会重置这组状态，保留配置的字节预算。
- [`app/snapshots.rs`](../crates/app/src/app/snapshots.rs) 的 `SnapshotCache` 以预览键或引用点位置定位可重建快照。
  每帧绘制后按闲置顺序裁剪，预算独立于页面纹理与 Markdown PNG。删除、替换、重选和历史反向操作使对应纹理失效。原地写回保留浮窗缓存，打开文档或切换副本时清空。
- `app/frame.rs`（~0.5k）：每帧编排（命令采集、pump、布局切换、纹理上传、绘制顺序）。
- `app/canvas/`：`mod.rs` 编排与输入；`paint.rs` 页面/选区/链接/标注/引用点；
  `interact.rs` 点击/滚轮/右键/帧尾浮窗，`drag.rs` 拖动起点、预览与松手提交。画布内容的原始命中先按 canvas 裁剪。
- [`app/previews.rs`](../crates/app/src/app/previews.rs) 管理自定义预览的编号、链接定位、删除和浮窗唤出。
  `PreviewList` 用 `IndexMap` 保持侧栏顺序，按 `PreviewKey` 查找当前会话内的记录。
  `app/body_editor.rs` 的 `BodyDraft` 一起保存正文来源、草稿、光标、焦点和错误。
- `app/floats.rs` 还负责 `pd-float://` 的复制/解析/打开（契约见
  [float-links.md](float-links.md)）与指针归属：`topmost_float_at`（z 序最上层浮窗）与
  `canvas_hover_allowed`（面板/画布本层之外的窗口/弹层/拖拽/浮窗排除，画布层由
  `canvas_layer` 记录）与 `pointer_over_overlay`（比较画布层，识别编辑窗口/菜单/模态）；每个浮窗还有一个只感知 drag 的全 rect 遮罩，
  防止拖动漏到下层浮窗或画布。
- `app/{toolbar,sidebar,hover,body_editor,dialogs,save,document,annotate,modes,capture,edit,textures,paint}.rs`：
  面板、浮窗、正文编辑器、保存/打开、标注与模式、截图、纹理、无状态绘制辅助。
- `app/tests.rs`：原 `app.rs` 内联测试（含浮窗链接/指针归属/注释 id 稳定性）。
- `markdown.rs`：浮窗 Markdown 预处理（单换行→硬换行、最小内容宽度测量）。
- `math.rs`：LaTeX `MathBackend` trait、SVG（PNG 可回退）后端、公式纹理缓存与错误类型。
- `persist.rs` 负责 `.pdf.json` 序列化与版本迁移。[`persist/sidecar.rs`](../crates/app/src/persist/sidecar.rs) 校验字段和记录 ID，
  `app/document/notes.rs` 校验页码、链接和引用点的对应关系。
- `settings.rs`：`settings.json`（缺字段默认、坏文件改名 `.bad-*`、原子写）。
- `export.rs`：写回 job 组装、`--writeback` 子进程调用、校验与原子改名。
- `writeback.rs`：子进程侧 `--writeback` job 执行。
- `compact.rs`：`--compact` 整理副本与校验。
- `image_store.rs`：内部图片 PNG 缓存与 `pd-img` loader。
- [`history.rs`](../crates/app/src/history.rs) 管理混合编辑历史、字节预算和 PDF 修订号。
- `annotations_md.rs`：注释摘要（Markdown）。
- `json.rs`：极简 JSON 解析/序列化。
- `clock.rs` / `diag.rs`：可注入时钟、诊断去处。
- `ink.rs`：墨迹手势状态机。
- `replay.rs`：脚本驱动真实 `App::ui`，逐帧采集 + 断言 + 结构基线。

## 4. 运行时数据流

### 4.1 打开文档

```text
窗口 OpenTask 读取原件或 SaveTask 在事务内重开，直接回放同步准备
   → PreparedDocument::read 校验快照、口令与页数
   → 等待旧搜索退出和渲染空闲，选择全量扫描或复用已核验的原生导航并读取注释
   → 创建候选会话，构建 PDF 对象索引（缓存命中时提前），读取同名 JSON，核对索引和源文件
   → 普通打开由 UI 接收结果，必要时等待密码重试或存档选择
   → 保存后重开在事务内另行核对原件几何、写入内容和注释身份
   → install_document 提交会话，更新对象号、阅读位置、文档标识和保存点
```

[后台打开](../crates/app/src/app/document/background.rs)同一时间只有一个任务。旧文档和未保存编辑留在窗口，后台接收目标、口令、缓存目录、等待旧任务退出的操作以及本次进度和取消标记。进入原生接口前暂停一切新的文档调用。等候帧只绘制已有页面纹理和对话框。正常运行时，UI 仅在线程已结束后接收结果，检查取消状态并核对后台全文复核时记录的 PDF 文件属性。文件属性变化或不可读时拒绝安装。关闭窗口时先取消加载，再对原会话执行退出检查。宿主直接销毁应用时，先回收打开线程再释放原文档。

[`operation.rs`](../crates/app/src/operation.rs) 用同一组阶段驱动可选通知、[本地计时](diagnostics.md#文档操作计时)和测试基准。接收方断开不影响保存。[`PdfiumBackend::load_shared`](../crates/backend-pdfium/src/backend.rs) 读取文档信息，`LoadedPdf::scan_with_control` 从同一快照采集页面、链接与注释。页面间检查取消标记，丢弃未完成的读回结果。

[独立页表缓存](../crates/app/src/app/document/cache.rs)仅用于窗口普通打开。首次写入要求全量合并扫描、每页注释与索引核对成功，且至少一页可复用。命中时先用原始 PDF 字节重建对象索引。只有空数组和原始条目全是 Link、条数与上次原生内部链接一致的页才跳过原生加载。其他页面照常读取注释，部分读回失败时回退全量扫描。加密文件、口令重试、保存重开、无窗口常规回放均不查询缓存。

[编码](../crates/app/src/app/document/cache/codec.rs)使用小端和原始单精度浮点，按格式版本、PDF 完整 SHA-256、PDFium 库长度与修改时间及页数核验。解析约定变化需递增 `FORMAT`。读取前校验整条记录的 SHA-256，限制文件大小、节点总数、大纲深度、坐标与页号。校验用于检测错配和损坏。仅从原件读取权限、注释和对象身份，始终独立处理同名 JSON。缓存不含外部 URI。

[`save/pdf.rs`](../crates/app/src/app/save/pdf.rs) 将编辑提取为自有数据，暂存、子进程写回和增量验证不借用窗口。写回重开用原件的几何快照作比较，身份核验通过后才安装会话。重开和核验在提交事务内完成，失败时逆序回滚。

[保存任务](../crates/app/src/app/save/background.rs)与打开任务互斥。窗口冻结编辑，提取注释、预览、待恢复原件和身份核验快照。[后台事务](../crates/app/src/app/save/job.rs)负责文件冲突检查、加锁、暂存、提交与核验。后台不等待窗口响应，窗口最小化也能完成提交或回滚并释放锁。窗口接收成功结果后安装已核验的会话或仅更新 JSON 基线，再判断是否可以关闭或切换。失败时保留编辑和历史。宿主销毁窗口时先等待保存结束。

[`prepare.rs`](../crates/app/src/app/document/prepare.rs) 通过回调协调旧会话，候选文档不直接持有旧会话或搜索状态。原生注释接口调用前，
旧会话断开搜索结果通道并取消在途渲染。窗口打开与 PDF 写回重开都在后台等待搜索退出和渲染空闲。前台记录已接收的页数，保留已有命中和当前序号。校验失败或取消打开后，旧搜索栏从首个未接收的页面继续。队列中尚未接收的页面会重新搜索。
[`transition.rs`](../crates/app/src/app/document/transition.rs) 在安装新会话时集中处理交互、正式浮窗、搜索和历史。仅原地写 JSON 不重建会话。
[`notes.rs`](../crates/app/src/app/document/notes.rs) 在普通打开时建立导航、链接和预览索引。
保存重开保留内存中的预览、引用点和链接，防止目标目录中未参与保存的 JSON 替换笔记。
[`annotations.rs`](../crates/app/src/app/document/annotations.rs) 负责读回配对和历史对象号更新。
[`reading.rs`](../crates/app/src/app/document/reading.rs) 管理按文件记录的页码、缩放、滚动锚点、布局方向和滚轮方向。

### 4.2 每帧（UI 线程）

```text
collect_commands → session.handle(命令…)   // 滚动/缩放/翻页/选择…
apply_and_pump  → scheduler.drain_events → cache.insert → SessionEvent
ensure_textures → 上传整页/块纹理 + 按波段裁剪
draw_*      → 布局矩形 + TileGrid 摆放绘制
RequestVisible  → 提交可见页/预取页渲染任务
```

### 4.3 一次渲染

```text
DocumentSession::request_page/request_tiles/request_region
 → RenderRequest{page, scale=渲染比例, rotation, tile, region, priority}
 → RenderTasks（按 RenderKey 合并需求）→ WorkerScheduler（PDFium 串行）
 → PdfiumRaster::render
 → RenderCompletion{job,key,event} → pump 核对任务号与键 → 成功时写入 RenderCache
```

调度器在同一把锁下维护队列、执行中任务和完成通知，调用后端时释放锁。
取消排队任务立即发出通知，执行中任务要等 PDFium 返回。两者都立即允许同键重提。
`wait_idle` 返回时结果均已发布，切换文档前还会清空旧通知，切换失败时旧会话可重新提交。
自定义 `RenderScheduler` 需要实现 `drain_completions` 和 `outstanding`。只读事件的调用方仍可使用
`drain_events`，它与会话共用一个结果队列。

### 4.4 注释编辑与撤销

```text
输入 → AppEdit（Add/Delete/Restyle/Move/SetBody/…）
   → apply_edit：改 AnnotationStore + history.push_tagged(affects_pdf)
   → 自定义数据编辑时刷新指纹
   → SavePoint::changes 比较 PDF 修订号与数据指纹，并计入待修复的注释
```

- 只有前五类 `affects_pdf`；preview/引用点编辑只影响 `.json` 脏位。
- 样式与墨迹平移保留对象引用。移动命令只记页码、标识和前后点列，重放时保留当前正文与样式。保存以首点计算整笔位移，主进程核对修订字节及读回的全部点。

`History` 以 `VecDeque` 保存时间序列，游标左侧可以撤销，右侧可以重做。两侧共用 64 MiB 软上限。撤销和重做时移动游标，交给应用的命令是副本。新增、裁剪和放弃重做分支只增减相关记录的权重。裁剪左侧时保留边界的两个修订号，后续仅编辑笔记仍继承当前 PDF 修订号。仅写 JSON 成功后也会结束连续尺寸调整的合并。

`AppEdit::weight` 统计活动记录槽位、描述、前后文本、作者、几何缓冲区、预览与引用点快照。可重建的图片归浮窗缓存管理。无法重建的原图按像素字节计费。跨记录共享的数据可能重复计费，空槽、分配器开销、应用中的当前文档和写回所需的原件另计。见[预算测量](architecture-review.md#编辑历史预算)。

### 4.5 保存与另存为

[`save_plan.rs`](../crates/app/src/app/save_plan.rs) 不依赖 egui、PDFium 或文件系统。
`SavePoint` 记录已保存的 PDF 修订号、已保存的数据指纹及当前数据指纹。迁移或切换到未写入笔记的副本时，
已保存的数据指纹为空，直到笔记成功落盘。PDF 编辑只推进历史修订号，查询保存状态无需遍历笔记。

`SavePlan::InPlace` 按实际改动选择文件。PDF 写回时，`in_place_writes` 也将已载入的存档加入写入范围，笔记本身的脏位保持独立。另存到同路径须确认，仍按原地保存处理。
`SavePlan::Copy` 写新 PDF，原路径和新路径的 JSON 分别按勾选处理。
[`save_snapshot.rs`](../crates/app/src/app/save_snapshot.rs) 提供注释差异、数据快照和指纹。
`write_document(target, plan)` 负责检查并执行计划。

[`PdfSource`](../crates/app/src/app/document/source.rs) 保存打开时的不可变字节，供页面渲染、文本提取、
注释索引与读回共享。写回子进程读取由这份快照生成的临时 PDF。复制无需重读源路径。
[对象索引](../crates/backend-pdfium/src/pdf_index.rs) `ObjectIndex` 借用一版不可变字节，按对象号和代号定位字典或数组。
整理和注释索引共用 [交叉引用解析](../crates/backend-pdfium/src/pdf_compact.rs)。从最后一次 `startxref` 沿修订链读取，
按有效偏移和 generation 定位直接对象，按容器号和序号定位对象流成员。空闲条目也保留其编号。
[增量核验](../crates/backend-pdfium/src/pdf_patch/verify.rs) 在主进程替换文件前检查新修订和原对象的允许改动范围。
子进程核对注释和批量修改原对象正文时共享该索引。后续补丁若读取追加后的字节，须为新输入另建索引。
存档从 v6 开始要求 `pdf_sha256`。快照按需计算一次 SHA-256，克隆快照共享结果。
[`save/sidecar.rs`](../crates/app/src/app/save/sidecar.rs) 用目标原有的 PDF 核验待覆盖存档。
同步原路径时取原快照的指纹，写入新 PDF 或原地替换时取暂存结果的指纹，再按原事务顺序提交。
[`document/relink.rs`](../crates/app/src/app/document/relink.rs) 在普通打开时暂存只有指纹不符的候选文档，确认前复核两份文件。
`SidecarState` 区分缺失、可写、受保护、待重新关联和已跳过。待重新关联的原文用于比较冲突，数据保存点仍为空。
已跳过的原文只有 `SavePlan::Rebuild` 能替换。重建仅写 JSON，复用普通保存的校验、独立备份、替换与回滚。
目标覆盖、暂存文件校验和保存后重开都严格核对指纹，不能接受人工豁免。

文件长度和修改时间用于界面预警。写原 PDF 或原 JSON 时，在暂存前、提交前及替换原 PDF 前分块核对完整内容。
仅写原 JSON 或另存时同步原 JSON，还会在替换后复查源 PDF。若内容冲突，只能另存到不同路径且不写原 JSON。
回滚时核对已安装文件的属性和内容，若已有第三方改动就保留恢复副本并报告路径。

[`save/target.rs`](../crates/app/src/app/save/target.rs) 按规范化的父目录和文件名标识路径。`Overwrite` 区分未确认、原路径确认和带有目标版本的副本确认。
勾选副本覆盖时，`CopyVersion` 分别记录目标 PDF 与 JSON 的路径、存在状态及完整内容的摘要。保存开始和恢复副本准备好后均复查两份文件。
替换 PDF 前再次核对目标 PDF，此时同一事务可能已替换 JSON。确认信息只用于本次另存，不写进 v6 存档。

保存过程通过 `File::try_lock` 对每个文档的 PDF 和 JSON 一起加锁。同步原数据的另存还要取得源文档锁。任一锁忙则停止，不等待或强行解锁。
文件句柄由保存调用持有，覆盖暂存、提交、重开与回滚。锁文件独立于被替换的文档，避免改名后另一进程锁到不同的文件对象。

```text
取快照（新注释/正文更新/删除/内联/数据）
 → 暂存所有待写 JSON 及 PDF → 准备恢复副本 → 各文件复查后逐个替换（PDF 最后）
 → 仅写 JSON 时复核原 PDF，涉及 PDF 时重开，验证暂存字节、页数、页面几何、注释数量、内部 ID、注释正文与新 JSON
 → 替换或重开失败时逆序恢复，保留旧会话和编辑；回滚失败时报告恢复副本路径
 → 成功后交回窗口，安装已核验的注释与对象号，恢复历史、预览、视图及保存点
```

**写回 PDF 的裸 FFI 永远在子进程**（主进程有渲染线程）。注释对象使用
`/NM = pd-fr:<id>` 做幂等标记。

### 4.6 整理副本

```text
app::compact::run_child → app --compact <in> <out>
 → pdf_compact：xref 链（经典表/xref 流，/Prev、/XRefStm，PNG 预测器）
       → 活对象表（每对象号只留最后一次定义）
       → 重建 xref stream；保留对象字节与 ObjStm；去 /Linearized
 → 校验页数/注释数/首页像素；不更小不落盘；临时文件 + 原子改名
```

## 5. 坐标系

| 空间 | 原点 | y 轴 | 单位 | 谁换算 |
| --- | --- | --- | --- | --- |
| PDF 页面空间 | 页面左下角 | 向上 | point | 后端原始值 |
| 内容空间 | 文档左上角 | 向下 | 设备无关像素 | `PagePlacement` |
| 视图空间 | 视口左上角 | 向下 | 设备无关像素 | UI（减滚动量） |
| 渲染像素 | 页位图左上角 | 向下 | 像素 | `TileGrid` |

约束：
- 只有 `PagePlacement` 做 page ↔ content 换算；
- 旋转先于缩放；`Rotation::map_point` 在 0°/180° 也包含 y 翻转；
- 先减 `PageGeometry.origin` 再换算；
- **注释几何一律存未旋转页面空间**（便签 `/Rect`、文本 quads、墨迹点、线宽都是页面空间）。

## 6. 线程与 FFI

| 谁 | 跑什么 | 约束 |
| --- | --- | --- |
| UI 线程 | `handle/pump`、纹理上传、绘制、会话安装 | 打开及保存等待帧不发起新的 PDFium 调用 |
| 保存线程 | 文件事务、写回子进程调度、正式重开与身份核验 | 不访问界面或纹理，不允许中途取消。仅保存 JSON 不暂停搜索和渲染 |
| 打开线程 | 快照读取、等待旧任务、原生扫描、构造并核验候选会话 | 不持有窗口或 GPU 资源，不提交渲染，不写回 PDF 或 JSON |
| 搜索线程 | `TextLayer::search_page` | 按需创建，每会话复用一个线程，与渲染共用 pdfium-render 的线程安全绑定。在直接调用原生注释接口前退出 |
| 渲染线程 ×N | `PageRaster::render` | `N = capabilities.max_concurrency`，PDFium 为 1；按 `RenderKey` 去重 |
| 子进程 | `--writeback` / `--compact` | 裸 FFI 不与渲染线程同进程；主进程只做编排/校验 |

[搜索任务](../crates/app/src/app/search/worker.rs)逐页扫描会话持有的文本层。每次提交有独立的结果通道，最多排队 32 页，每帧非阻塞接收至多 32 页。取消时断开接收端，并在进入下一页前检查取消标记。正在读取的一页可以完成，结果无法流入新查询。队列满时取消也会唤醒发送端。

同步接口和后台查询共用 [`match_chars`](../crates/pdfcore/src/text/search.rs)。PDFium 逐字符取文字，只查询匹配范围内的包围盒。结果按页序追加，绘制时对每个可见页二分定位并借用矩形。结果总量随命中数增长，不在会话中缓存整本书的字符框。

## 7. 持久化分工

| 数据 | 位置 | 规则 |
| --- | --- | --- |
| 注释（几何/正文/作者/时间） | **PDF 注释对象** | `/NM`、`/Contents`、`/Rect`、`/QuadPoints`、`/AP`、`/T`、`/M`、`/CreationDate` |
| preview/链接/引用点尺寸 | `<pdf>.json` | 逐版本校验并迁移，遇到未知字段保护整份原文 |
| 阅读状态/最近文件/UI/默认样式/保存选项 | `settings.json` | 全局，缺字段默认，坏文件改名 `.bad-*` |
| 页面尺寸、旋转、原点、内部链接和大纲 | 系统缓存目录下的 `pdf-reader/navigation/` | 可丢弃。保存完整核验成功后才更新，原地写回淘汰前一版本 |
| 旧 `.annot.json` | — | **已完全不读不写**；遗留文件忽略 |

## 8. 不变量清单（改代码前先看）

| # | 不变量 | 守它的测试/位置 |
| --- | --- | --- |
| INV-1 | 只有 `PagePlacement` 做 page↔content 换算 | `layout` 单测 |
| INV-2 | 后端只产出 PDF 页面空间；文本/链接减渲染盒原点 | `real_pdf.rs` |
| INV-3 | 一页一套网格；块边界整数、相邻严格相接 | `tiling::tests` |
| INV-4 | 渲染键比例 = 真正用于渲染的比例（波段上界） | `zooming_inside_a_band…` |
| INV-5 | 位图尺寸唯一来源：`TileGrid::render_px`/`tile_px` | `tiling_policy…` |
| INV-6 | 块渲染 == 整页裁剪（逐像素），含 `/Rotate` | `tiles_match_the_crop…` |
| INV-7 | `u=显示/渲染` 作用在摆放上 | `tile_view_rect_uses…` |
| INV-8 | 画法整页级降级，不逐块混比例 | `view::tests::plan_page_*` |
| INV-9 | 预览图不存像素，只存元数据+分辨率 | `persist::tests`、`region_render…` |
| INV-10 | UI 线程不直接调后端；渲染只经调度器 | 结构约束 |
| INV-11 | 每个已接收任务只发布一次结果。在结果发布前经调度器取消的任务返回 `Cancelled` | `scheduler::tests` |
| INV-12 | 页面 `/Rotate` 只应用一次（减去 intrinsic） | `intrinsic_rotation_is_applied_exactly_once` |
| INV-13 | `encrypted` 只在 security handler 非 Unprotected 时为真 | `unencrypted_documents…` |
| INV-14 | 页面位图不含 PDF 注释（注释只由应用叠层绘制） | `annotations_are_not_baked…` |
| INV-15 | 注释几何存未旋转页面空间；旋转只在显示/写回边界 | `readback`/`writeback` 测试 |
| INV-16 | 写回幂等：`/NM = pd-fr:<id>`；重复 id 由 INV-26 重编号，不静默覆盖 | `annotation_meta.rs`、`duplicate_annotation_markers_are_renumbered_and_saved` |
| INV-17 | 平移独立单笔沿用原引用与扩展字段。跨保存撤销、删除恢复与随后添加的回复保留原件身份 | `ink_move_only_translates_coordinates_and_appearance`、`ink_move_roundtrip_preserves_identity_metadata_and_undo`、`ink_move_then_reply_keeps_parent_through_history`、`undo_deletion_of_moved_ink_keeps_the_new_geometry` |
| INV-18 | PDF 待保存条件为修订号偏离保存点或注释需要修复。预览编辑只刷新数据指纹 | `redo_back_to_the_save_point_is_clean`、`preview_edits…` |
| INV-19 | 设置恢复顺序：`GoToPage` → `SetZoom` → 可选 `SetScroll(anchor)` | `settings` 单测 + 人工验收 |
| INV-20 | 写原 PDF 或其 JSON 前逐字节检查源 PDF，同路径确认不能绕过 | `same_stamp_replacement_blocks_notes_and_same_path_override` |
| INV-21 | 整理副本不覆盖源文件；签名/加密拒绝；不更小不落盘 | `tests/compact.rs` |
| INV-22 | 外部注释只读几何/颜色；改正文/删除可以写回 | `readback`/UI 人工验收 |
| INV-23 | Markdown 只影响文字浮窗的显示：不改 `Float.body`、不改源文本/持久化/写回；LaTeX 纹理只是临时缓存；滚轮不穿透浮窗；外部链接不打开浏览器 | `markdown`/`math` 单测 + 浮窗人工验收 |
| INV-24 | 浮窗链接“要么正确、要么断链”：内部注释 id 不复用且除删除外的编辑保持 id；preview 用稳定记录 id；外部注释仅会话 token/校验后可用；不可验证时提示而不按 id 猜 | `float_link_tests`、`annot_roundtrip`、人工验收 |
| INV-25 | 新注释 `/QuadPoints` 每个 quad 后必须有空白；否则数字粘连会让高亮/下划线位置错乱 | `multi_quad_highlight_keeps_quad_separators` |
| INV-26 | 读回重复 `pd-fr:<id>` 时保留第一条，后续重编号并重建对象；不能静默覆盖/丢失 | `duplicate_annotation_markers_are_renumbered_and_saved` |
| INV-27 | 低于 1.5 或无法确认版本时仍可阅读、保存自定义数据。禁止注释编辑和自动重建重复编号，另存副本保留原始 PDF | `pdf_version_controls_edits_across_switch_and_real_save`、`low_pdf_version_preserves_duplicate_markers_without_repairing_the_source` |
| INV-28 | `pdf_index` 配对失败时保留 readback 显示并禁用 PDF 注释写回，不能静默丢成 0 条 | `readback_without_refs_is_kept_and_blocks_pdf_writeback`、`annotation_loss` |
| INV-29 | 注释索引按页判断：不完整页只读，完整页仍可新建/改注释；整份索引不可用时全部注释只读。文档权限另行判断 | `incomplete_page_is_read_only_but_complete_page_allows_new_annotations`、`annotation_loss` |
| INV-30 | 打开成功但 `page_count == 0` 时不建会话/不访问第 1 页，直接提示空文档或未启用过滤器 | `zero_page_pdf_is_rejected_before_layout`、`2.0_Brotli` 人工 |
| INV-31 | 打开失败时，空窗口显示可见错误并允许按路径重试，已有文档保持旧会话与历史。仅改笔记继承当前 PDF 修订位置，包含撤销后分支及裁剪边界 | `open_window_tests`、`failed_open_preserves_saved_revision_and_undo`、`undo_saved_ink_then_edit_preview_persists_both_changes` |
| INV-32 | 存档冲突禁止覆盖。提交失败不提前更新保存点，替换操作禁止先删除已有目标 | `app::save::tests` |
| INV-33 | 关闭、切换、原地保存共用待写入判断。保存后仍有未保存笔记时，挂起的关闭或切换必须等待用户决定 | `repair_only_change_warns_on_close_and_rejects_external_pdf_conflict`、`copy_options_and_pending_switch_follow_the_written_notes`、`closing_after_copy_without_notes_waits_for_save_and_preserves_backup` |
| INV-34 | 切换成功后，待执行命令、交互和渲染缓存不得跨会话复用。保存重开保留笔记身份与历史，快速切换优先记录待恢复位置 | `app::document::tests` |
| INV-35 | 一次拖动只产生一种手势。墨迹新建和移动在松手前不得修改注释、保存点或历史。取消后松手不得提交 | `ink_move_preview_cancel_and_commit_have_one_undo_boundary`、`cancelling_a_stroke_does_not_leave_ink_or_exit_the_tool` |
| INV-36 | 对话框和输入框持有键盘时，文档不得响应撤销、删除或标记。删除必须命中本帧画布上的可见注释 | `note_dialog_keeps_the_draft_and_blocks_document_shortcuts`、`delete_uses_the_current_frames_canvas_hit` |
| INV-37 | 浮窗、截图和草稿按会话键关联预览。删除、移动和撤销不得把目标转移给另一行。重新打开后按存档记录 ID 解析链接 | `preview_link_follows_edited_record_through_history_save_and_reopen`、`preview_move_interface_keeps_stable_key` |
| INV-38 | 有修改的正文草稿阻止删除其来源。提交失败时保留草稿，停止待执行的关闭或切换操作。被拒绝的撤销或重做保持历史位置 | `app::body_editor::tests` |
| INV-39 | 每个渲染键只计费一次。条目数和字节预算都要为可见内容预留空间，上传不得挤掉仍必需的键 | `render_budget_charges_each_key_once_even_when_classes_overlap`、`render_budget_does_not_evict_visible_tiles_during_upload` |
| INV-40 | 页面离开视口后清除其等待时间与绘制决策。换文档清理页面纹理和旧文档所有已加载的内部图片 URI，包括 PNG 字节已被淘汰的图片 | `app::textures::tests`、`switching_documents_forgets_decoded_internal_images_in_the_same_context` |
| INV-41 | 仅接收与当前任务号及渲染键均匹配的结果。旧任务不能清除同键新任务，单块失败不影响同页其他块 | `session::render_tasks::tests` |
| INV-42 | 待取回的结果计入重绘判断。对持续需要的同一键至多自动重试一次 | `promotion_preserves_job_id_and_idle_publishes_all_completions`、`persistent_preview_failure_stops_retrying_and_can_recover` |
| INV-43 | 退出和切换先逐项处理非空或已修改的输入草稿，再检查文档保存点。确认期间不得替换目标。提交失败保留输入，原地保存和另存为都不能跳过草稿 | `app::drafts::tests` |
| INV-44 | 源 PDF 被替换或移走后，独立副本仍使用打开时的页面和当前编辑，保留原路径及其 JSON 的状态 | `missing_or_replaced_source_can_only_save_the_opened_pdf_to_a_separate_copy` |
| INV-45 | 存档存在未知字段、错误类型、重复 ID 或无效的文档关联时，原文受保护，禁止部分导入。覆盖已有目标时按目标 PDF 校验 | `strict_sidecar_protects_unknown_data_on_open_and_copy`、`strict_sidecar_validates_links_and_mark_pairing_before_restore`、`strict_sidecar_checks_existing_copy_against_its_own_page_count` |
| INV-46 | 写自定义数据 JSON 前先验证生成的文本可以载入。校验失败不替换文件，不更新保存点 | `strict_sidecar_blocks_unreadable_output_before_json_only_save` |
| INV-47 | 自动导入 v6 存档必须匹配打开的 PDF 全文字节。路径和修改时间不参与指纹，旧存档迁移在保存时绑定 | `bound_sidecar_follows_renames_but_rejects_same_shape_replacement`、`bound_sidecar_migrates_v5_only_when_saved_and_preserves_record_ids` |
| INV-48 | PDF 注释写回同步更新已有存档的指纹。保存副本不能覆盖错配存档或遗留与新 PDF 不匹配的旧笔记 | `annotation_only_save_rebinds_existing_notes_to_the_new_pdf`、`bound_sidecar_prevents_overwriting_a_mismatched_target`、`bound_sidecar_does_not_leave_notes_with_a_different_pdf_when_target_write_is_off` |
| INV-49 | 仅普通打开且只有指纹不符时允许手动加载。确认前复核两份文件，取消保留原会话。加载本身不落盘，首次改写原 JSON 或确认重建均强制备份 | `relink_cancel_and_stale_choices_preserve_previous_session`、`relink_backs_up_once_only_after_explicit_save`、`relink_default_skip_requires_separate_rebuild_and_preserves_pdf_edits`、`relink_never_bypasses_page_validation` |
| INV-50 | 副本覆盖确认仅适用于勾选时的目标文件对，目标内容或存在状态变化后不写入。失败保留编辑并重置确认 | `changed_copy_after_confirmation_preserves_all_files_and_edits`、`changed_copy_during_staging_stops_before_first_install`、`save_dialog_invalidates_stale_confirmation_and_keeps_path_for_retry` |
| INV-51 | 采用相同锁目录的本程序进程不能并发写同一文档。无法取得全部锁时保留编辑，允许重试或另存独立副本 | `concurrent_save_rejects_another_process_and_allows_retry`、`directory_aliases_share_a_lock_across_file_replacement` |
| INV-52 | 保存重开保留外部注释的会话 ID。内联修改使用源页位置，先于间接对象删除。外部正文、几何或可核对的对象引用不一致时回滚 | `inline_body_survives_new_ink_save_undo_and_redo`、`mixed_deletes_and_inline_update_use_original_positions`、`mismatched_readback_rolls_back_without_losing_edits_or_history` |
| INV-53 | 每条 Ink 的有效路径共用一个身份。绘制、命中逐笔处理，删除后跨保存撤销复用原件，禁止按单笔截断重建 | `separate_strokes_share_bounds_without_a_connecting_segment`、`multipath_delete_restore_uses_original_across_copy_and_repeated_saves`、`single_stroke_export_cannot_truncate_a_multipath_original` |
| INV-54 | 注释菜单、侧栏、正文编辑、拖动和历史共用可写性判断。只读、目标缺失或 ID 冲突时操作不生效 | `read_only_and_missing_annotations_cannot_create_history` |
| INV-55 | 顶层正文和修改时间字段按 PDF 名称解码后替换。重开时自有注释逐条核对 ID、页码及正文，漏写时回滚并保留编辑 | `escaped_contents_clear_and_update_in_inline_and_indirect_annotations`、`missing_owned_body_update_rolls_back_both_files_and_can_retry` |
| INV-56 | 所有待写文件在首个替换前核对完整内容，各自替换前再查。同步原 JSON 也要核对，Unix 拒绝被换成链接或不同文件的暂存 | `changed_staged_notes_abort_entire_save_as_before_install`、`changed_pdf_stage_is_rejected_even_without_reopen`、`staging_rejects_replaced_files_and_links_with_identical_contents` |
| INV-57 | Unix 下暂存目录与新文件限制为本人访问。覆盖及独立备份保留对应目标的普通权限位 | `permissions_preserved_on_pdf_notes_backups_and_new_copy`、`failed_commit_restores_original_access_mode`、`private_stages_and_exclusive_creation_protect_existing_files` |
| INV-58 | 原地写回 PDF 通过核验后，正式浮窗保留 ID、来源、层次、位置、尺寸和窗口缓存。重新打开或切换副本时清空。失败保留旧会话 | `ctrl_s_reloads_pdf_without_losing_float_layout_or_owners`、`inline_body_survives_new_ink_save_undo_and_redo`、`missing_owned_body_update_rolls_back_both_files_and_can_retry` |
| INV-59 | PDFium 读回和对象索引必须逐页双向核对，包括无可见条目的页。整份失败时禁止编辑 PDF 注释，局部失败保护相关页。写回后不得丢失已有可靠索引 | `empty_page_requires_both_successful_reads`、`matching_counts_do_not_override_position_type_or_marker`、`empty_page_losing_its_index_cannot_replace_the_session`、`failed_readback_is_readonly_on_open_and_fatal_after_save` |
| INV-60 | 读取、增删和内联修改共用顶层字典解析，支持转义名称。重复或损坏的数组不能当作空页追加 | `only_the_escaped_top_level_array_is_changed`、`ambiguous_and_broken_arrays_cannot_be_extended`、`mixed_deletes_and_inline_update_use_original_positions` |
| INV-61 | 搜索命中范围、全词边界和矩形均以原始页面字符为准。小写展开不能使后续命中偏移 | `expanded_letters_map_both_ends_to_the_original_text`、`search_ranges_and_boxes_refer_to_original_pdf_characters` |
| INV-62 | 搜索计数、跳转和高亮共用已提交查询的结果。编辑关键词、查询失败或重建文档会话后旧命中失效 | `search_navigation_and_edits_share_the_current_results`、`failed_query_cannot_leave_previous_highlights_or_jump_targets` |
| INV-63 | 未完成的搜索可取消，旧结果不能进入新查询。原生注释读回前必须等搜索退出，满队列不能阻碍退出 | `replacement_and_shutdown_disconnect_a_full_queue`、`partial_hits_cancel_and_never_follow_a_new_query_or_document`、`pdf_writeback_stops_search_but_notes_keep_the_same_session` |
| INV-64 | 按需读框与选区字符编号一致，只绘制可见页的命中并保留全局活动序号 | `only_matched_characters_need_geometry`、`search_ranges_and_boxes_refer_to_original_pdf_characters`、`search_navigation_and_edits_share_the_current_results` |
| INV-65 | 同一版 PDF 的批量正文更新不按条重建索引，间接注释数组和恢复引用不按页重扫。增量追加后使用新字节的索引 | `batch_updates_share_one_scan_and_reindex_new_bytes`、`indirect_arrays_and_restored_references_do_not_rescan_per_page`、`newer_direct_objects_and_arrays_survive_object_stream_expansion` |
| INV-66 | 多页正文更新中任意一条读回不符，PDF 与配套存档整批回滚，编辑可重试 | `one_missing_body_rolls_back_the_batch_and_allows_retry` |
| INV-67 | 可重建的闲置快照合计至多 16 MiB、8 张。悬停与正式浮窗共用纹理，独立截图与无法重建的手动截图不参与回收 | `idle_limits_protect_hover_pinned_and_standalone_images`、`oversized_texture_leaves_only_after_last_window_closes`、`non_rebuildable_capture_survives_eviction_delete_and_undo` |
| INV-68 | 可重建纹理不由历史持有。替换、撤销、删除、重开和引用点重选按来源重建。仅 Markdown 引用时不上传额外的浮窗纹理 | `app::snapshots::tests` |
| INV-69 | 撤销与重做共用预算，移动游标不改变总额。新分支只释放未应用的记录，裁剪后仍可回到正确的 PDF 修订位置 | `cursor_moves_keep_bytes_and_branch_releases_only_future_entries`、`mixed_edits_return_to_saved_boundary_after_eviction`、`restored_ink_survives_trimming_and_discarding_redo_before_save` |
| INV-70 | 历史记录计入前后两份数据和保底图片。连续调整尺寸不跨保存合并，历史窗口显示实际重做步数 | `weight_counts_both_versions_geometry_and_reserved_buffers`、`only_fallback_images_charge_pixel_bytes_to_history`、`data_save_breaks_resize_merge_even_within_one_second`、`history_window_shows_all_redo_steps` |
| INV-71 | 完整检查必须实际加载 PDFium、读页、通过本次构建的程序写回并重开、跑完脚本并比较结构基线。漏测或缺少必备基线时失败 | [发布检查自测](../scripts/test_release_checks.py)、`binds_pdfium_and_reads_page_geometry`、`one_missing_body_rolls_back_the_batch_and_allows_retry`、`every_script_finishes_with_no_violations` |
| INV-72 | 原生注释读回前停止搜索线程。保留旧会话时从前台已接收的页数续搜，命中不重复、当前序号不变。换词、主动取消或成功替换会话后不续搜 | `failed_readback_resumes_partial_search_without_repeating_pages`、`cancelling_sidecar_prompt_resumes_search_but_accepting_discards_it`、`closing_or_editing_search_before_resume_discards_the_paused_scan` |
| INV-73 | 新对象从整条交叉引用链和已有对象号的安全上界开始分配。追加的每一段都要接回源修订，保留原正文、外观、资源和无关数组条目 | `linearized_adobe_survives_repeated_in_place_edits`、`allocation_respects_sparse_history_and_rejects_broken_chains`、`staged_revision_cannot_shadow_original_objects_or_change_page_content` |
| INV-74 | 新墨迹、下划线和删除线的外观流只能通过已定义的图形状态设置不透明度。读回以注释字典的 `/CA` 为准，普通增量保存不修复历史外观 | `stroke_appearances_preserve_width_color_and_opacity_in_both_writers`、`legacy_ink_remains_readable_and_is_not_rewritten_by_other_edits`、[跨引擎验证](../scripts/check-annotation-appearance.py) |
| INV-75 | 整页配对通过后按原始数组下标取字典颜色。便签底色优先取有效的 `/C`，其他类型优先用 PDFium 或外观流结果，仅补取缺色或校正各通道至多 1 级的量化误差。补色不改变显隐、保存状态或底图 | `note_background_requires_a_verified_dictionary_color`、`edit_after_external_roundtrip`、`dictionary_color_fills_only_missing_colors_on_verified_pages`、`adobe_nested_highlights_match_white_paper_color` |
| INV-76 | 显式高亮不透明度与来源无关。正片叠底只作用于可见页面内的 PDF 高亮，普通混合降级只限制显示，不改变保存值。窗口持有 GL 资源并在退出时释放 | `highlight_gl_pixels`、`fallback_caps_opacity_only_for_display_and_clips`、`highlight_chart_preserves_both_sources_after_edits`、`absent_highlight_opacity_and_explicit_one_are_distinct` |
| INV-77 | 保存重开在原点归一化后核对五种注释的几何、样式与元数据。读回不一致时中止提交，保留编辑 | `five_kinds_keep_properties_across_save_edit_and_reopen`、`unchanged_body_and_id_cannot_hide_missing_style_or_geometry_updates` |
| INV-78 | 仅实际更新正文时移除该条旧富文本。带弹窗或回复关系的原件不能按新对象重建，删除父对象不能留下指向它的回复 | `body_edits_preserve_linked_objects_and_retire_only_edited_rich_text`、`appends_same_generation_update_for_adobe_object_stream_ref` |
| INV-79 | 单条注释的正文与删除权限按原件分别判断。无可用普通正文时禁止覆盖富文本。界面、编辑命令、写回和跨保存撤销保留相同限制 | `permissions_survive_body_change_and_undo_across_saves`、`permissions_reject_forbidden_jobs_before_creating_output`、`inline_permissions_apply_to_patches_and_removed_entries` |
| INV-80 | 仅有富文本时，从 `/RC` 提取的文字只供展示、侧栏检索和导出。不得填入 `Annotation.body`、参与保存差分或触发 Markdown 渲染。跨保存撤销同时恢复预览和原件 | `rich_preview_is_searchable_but_never_written_as_contents`、`annotation_columns_align_in_both_views_and_keep_the_menu_clear` |
| INV-81 | 注释浮窗标题按类型和页码显示，完整 ID 仅在悬停标题时显示。短标题不参与身份匹配或链接生成。状态图标与侧栏共用权限判断，不能覆盖操作按钮或截获拖动 | `annotation_header_reserves_space_for_actions_at_minimum_width`、`annotation_header_tooltips_keep_full_id_and_explain_permissions` |
| INV-82 | 图片预览按来源区分等待和失败。缓存未命中、排队和取消均不算失败。区域无效、对应瓦片重试耗尽或合成失败才在预览内提示。重新等待或就绪时清除旧提示 | `snapshot_waiting_is_quiet_and_failures_clear_on_retry`、`persistent_preview_failure_stops_retrying_and_can_recover` |
| INV-83 | [样式更新](annotation-restyle.md)保留原注释对象号、代号、页内顺序和未改字段。外观必须可核验，新外观另分配对象，保留共享原件 | `scripts/check-annotation-restyle.py`、`foreign_appearance_with_own_id_cannot_be_rebuilt` |
| INV-84 | 主进程从原件及样式差分复算完整样式修订，逐字节比对后才核对后续正文、增删。样式历史仅覆盖样式值 | `verify_binds_metadata_and_fresh_form_to_the_style_request`、`style_and_body_share_identity_through_undo_restore_and_compact` |
| INV-85 | 仅改样式时保留富文本原始值、流及弹窗与普通回复引用，禁止借此移动关联墨迹。界面与写回共用[关联检查](../crates/backend-pdfium/src/pdf_index/style_links.rs)，分组和歧义关系不开放 | `preserve_rich_text_bytes_popup_and_ordinary_reply`、`ambiguous_links_and_rich_only_do_not_authorize_restyle`、`rich_ink_style_never_authorizes_move_or_triggers_body_cleanup` |
| INV-86 | [讨论串](../crates/app/src/app/threads.rs)只用核验后的对象引用绑定同页普通回复。按根展开，环、断链、分组和不明关系不隐藏。仅文字回复用上级标记定位，绘制和命中一致，PDF 几何不变 | `grouped_notes_are_not_replies`、`nested_geometry_stays_visible_and_cycles_or_missing_parents_fall_back`、`separated_reply_hidden_on_page_searchable_and_linked_in_one_window` |
| INV-87 | 每串复用一个根浮窗，各条正文、权限、链接、编辑草稿和撤销保持各自的 ID。搜索与链接可展开祖先并定位，切换文档清空讨论串状态 | `nested_pdf_scrolls_to_linked_reply_and_keeps_other_marks_independent`、`thread_buttons_and_double_click_target_the_reply`、`reply_draft_and_undo_stay_bound_to_the_child` |
| INV-88 | [讨论串浮窗](../crates/app/src/app/floats/thread.rs)每条从同一滚动视口宽度排版。最多三级缩进，标题操作区右对齐。回复铅笔和引用只使用本条 ID，仍受编辑权限和外部链接设置限制 | `thread_layout_stays_within_viewport`、`thread_buttons_and_double_click_target_the_reply`、`external_default_reply_uses_the_same_thread` |
| INV-89 | [浮窗提示](../crates/app/src/app/floats.rs)仅为悬停说明设置局部背景和文字颜色。浅深两种主题下都应能与点击菜单及正文浮窗区分 | `float_hint_contrasts_with_clicked_menu_in_both_themes` |
| INV-90 | [新建回复](../crates/app/src/app/threads/create.rs)草稿绑定直接父项，提交前不插入占位，提交须重新检查目标与权限。有下级的父项不能删除或移动，撤销重做保留父链 | `reply_draft_never_overwrites_its_parent_or_inserts_a_placeholder`、`same_save_branches_survive_undo_save_redo_and_compaction` |
| INV-91 | [增量写回](../crates/backend-pdfium/src/pdf_patch/replies.rs)按已有对象引用或同批标识解析同页直接上级，拒绝断链、分组与环。候选 PDF 须核对普通回复的直接上级和代号，失败不能替换原件 | `verify_parent_before_emitting_reply_including_forward_references`、`candidate_with_broken_reply_is_rejected_even_when_both_bodies_match`、`reply_to_external_reply_reopens_with_correct_parent` |
| INV-92 | [注释菜单](../crates/app/src/app/annotate/menu.rs)共用操作与权限。禁用项显示简短原因，悬停显示完整说明，点击不得进入历史。锁定正文与禁止删除分别判断 | `annotation_menu_shows_the_reason_on_the_disabled_action_only`、`annotation_menu_distinguishes_body_lock_from_delete_lock` |
| INV-93 | [讨论串返存检查](../scripts/check-annotation-threads.py)按直接父项与标识配对。文字标记按原始四边形、便签按左上角检查。单独的图标缩放和正常外观有无变化只提示 | `test_icon_resize_and_highlight_padding_are_not_moves`、`test_moves_and_changed_text_ranges_fail_even_if_rect_is_unchanged` |
| INV-94 | 画布注释菜单省略「跳到位置」，侧栏和讨论串保留定位。各入口的操作按钮左对齐并占满菜单行 | `canvas_annotation_menu_omits_jump_and_accepts_click_at_right_edge`、`annotation_menu_shows_the_reason_on_the_disabled_action_only` |
| INV-95 | [注释侧栏](../crates/app/src/app/sidebar/annotation_columns.rs)按整份文档实际状态的最大文字宽度留列，整列同步切换图标。筛选、折叠和缩进不改变模式，无状态行不留位。读回及增删注释时清空列信息缓存 | `annotation_columns_align_in_both_views_and_keep_the_menu_clear`、`annotation_status_switches_together_after_replies_and_undo` |
| INV-96 | [版本判断](../crates/backend-pdfium/src/pdf_index/version.rs)与注释索引共用同一快照和交叉引用链。只有当前根目录顶层的有效版本声明可以提升文件头版本。单页配对与读回保护独立生效 | `version_and_pages_use_one_current_directory`、`invalid_or_unrelated_version_cannot_raise_the_header`、`version_inside_a_flate_object_stream_follows_its_xref` |
| INV-97 | [基准测试的 CPU 计时](../crates/app/src/app/load_benchmark.rs)仅在显式运行的测试中采集。两版各自调用配套写回程序，单独记录 Linux 父线程耗时与子进程 CPU，同轮先求差再统计 | `loading_cpu_counters_are_interval_deltas`、[对照脚本测试](../scripts/test_measure_loading.py) |
| INV-98 | [注释集合](../crates/pdfcore/src/annotation.rs)的 ID 索引与添加顺序同步。侧栏只复用同一视图、筛选与展开状态下的行，编辑、撤销、重做和读回后失效 | `store_index_survives_shift_duplicate_restore_and_clear`、`long_thread_jumps_remeasure_the_destination_and_filter_tracks_undo` |
| INV-99 | [长串浮窗](../crates/app/src/app/floats/thread.rs)屏幕外高度只作占位，实际正文、权限和交互按当前 ID 绘制。跳转前测量目标附近。历史裁剪不删除现存或可恢复的父子关系 | `scrolling_moves_the_visible_rows_in_both_lists`、`evicted_and_abandoned_replies_release_only_unreachable_edges`、`same_save_branches_survive_undo_save_redo_and_compaction` |
| INV-100 | [非高亮不透明度实验](annotation-restyle.md#非高亮注释的五档不透明度)使用现有权限和正式写回链路。外观字段、应用绘图指令和第三方渲染分别验证 | `non_highlight_opacity_roundtrip`、`non_highlight_opacity_reaches_canvas_shapes`、[样式检查脚本](../scripts/check-annotation-restyle.py) |
| INV-101 | [不透明度菜单](../crates/app/src/app/annotate/menu.rs)显示实际值，仅对有样式权限的文本标记、单段墨迹和独立便签提供预设。便签各区域分区绘制，低缩放时点击、悬停和回复角标使用扩展后的图标几何 | `opacity_menu_respects_permissions_and_replies_in_all_views`、`canvas_opacity_submenu_changes_only_the_chosen_value`、`tiny_note_hover_and_click_track_the_same_icon_after_rotation` |
| INV-102 | [半透明墨迹](../crates/app/src/app/ink_mask.rs)在预算内每笔只着色一次。按旋转后的页内坐标和原始线宽查找，逐点核对。正常复用须匹配栅格参数。遮罩不进入 PDF 页面缓存或存档 | `short_ink_retracing_preserves_coverage_and_round_caps`、`fractional_scroll_reuses_the_remaining_visible_strokes`、`large_ink_masks_respect_device_and_frame_limits` |
| INV-103 | [连续缩放](annotation-restyle.md#连续缩放)只临时缩放覆盖整笔的旧遮罩，不复用残缺图形。暂时离屏的完整笔画只占剩余预算。预览结束后，未完成细化的帧请求下一帧，隐藏注释或重置文档清空遮罩 | `zoom_preview_keeps_page_alignment_and_rejects_stale_geometry`、`zoom_refinement_repaints_until_complete_and_releases_offscreen_entries` |
| INV-104 | 新样式命令按当前讨论串层级判断。跨保存的撤销重做只允许核验通过的普通回复树，异常关联整组拒绝，顺序无关 | `nested_replies_do_not_strand_earlier_ink_or_style_history`、`style_history_requires_an_unambiguous_tree_in_any_array_order` |
| INV-105 | 加密或检测到签名的文档从打开起禁止 PDF 注释编辑，重号条目不触发自动修复。正常文档不继承限制 | `encrypted_pdf_rejects_annotation_edits_before_save`、`signed_pdf_rejects_annotation_edits_before_save` |
| INV-106 | 加密文档只写独立 JSON。仅在用户已确认本次明文写入或已明确关闭提示时允许提交。PDF 字节、加密状态和注释不变，取消或失败不消耗提示 | `encrypted_previews_persist_after_consent_without_modifying_pdf`、`encrypted_first_save_on_switch_warns_and_remembers_only_after_success`、`encrypted_migration_relink_and_rebuild_require_plaintext_consent`、`signed_pdf_still_saves_independent_previews` |
| INV-107 | 全量扫描按页序共用一个页句柄采集几何与链接。空链接页保留下标，热区按来源页的渲染盒原点归一化，保留原始旋转与目标页。原生注释仍与独立对象索引核验 | `linked_pages_keep_source_geometry_and_forward_and_backward_targets`、`linked_pages.json`、`document_loading` |
| INV-108 | 加载候选文档不提前替换当前会话。阶段通知只包含枚举，计时默认关闭，接收方退出不影响读写。真实页面内容首次绘制与会话准备分别计时 | `preparing_a_candidate_reports_stages_without_installing_it`、`document_timing_is_opt_in_and_covers_open_write_and_first_content`、`disabled_timing_still_notifies_and_disconnect_is_harmless` |
| INV-109 | 排版和滚轮方向按路径独立记忆。切换排版后不套用旧布局的待恢复坐标。更改阅读偏好不置脏 PDF 或笔记 | `legacy_wheel_setting_only_fills_missing_document_fields`、`layout_choice_is_written_for_one_file_before_closing_and_survives_restart`、`changing_layout_during_restore_discards_only_the_old_axes` |
| INV-110 | [暂存 PDF 检查](../crates/backend-pdfium/src/document.rs)核对页数并只试渲染指定页，不采集全书几何与导航。失败时禁止替换目标。保存后重开仍完整核验 | `probe_reads_only_selected_geometry_and_matches_full_render`、`smoke_checks_selected_page_before_rename`、`finalize_checks_and_moves_a_real_written_file_into_place` |
| INV-111 | [逐页计数](writeback.md#写回校验)只跟随已核验的原始 PDF 快照。增量写回核对输入全文摘要、页数和各页原始条目数后才能复用，缺失或不符须重数。输出仍由 PDFium 逐页独立核验 | `raw_counts_follow_the_installed_snapshot_through_saves_and_switches`、`writer_scans_when_the_hint_is_absent_stale_or_incomplete`、`mixed_deletes_and_inline_update_use_original_positions` |
| INV-112 | [候选文档](../crates/app/src/app/document/prepare.rs)先等待搜索、渲染归还 PDFium，全量扫描时再[逐页读取几何、链接和注释](../crates/backend-pdfium/src/readback/pages.rs)。只采用完整页表，回退重建页表不能覆盖原始读回错误。保存后仍以新快照核验 | `combined_scan_preserves_geometry_navigation_and_raw_annotations`、`incomplete_page_table_falls_back_without_masking_read_errors`、`preparing_a_candidate_reports_stages_without_installing_it` |
| INV-113 | [窗口打开](../crates/app/src/app/document/background.rs)只在首帧或后续帧启动。等待与接收结果的帧均阻断文档输入。取消、失败和过期结果不能替换原会话。关闭请求仍保护原文档 | `initial_path_waits_for_a_frame_and_stale_results_cannot_install`、`waiting_frames_are_modal_before_and_after_the_spinner_delay`、`failed_cancelled_and_closed_switches_protect_unsaved_edits`、`password_retry_uses_the_same_background_path` |
| INV-114 | [窗口保存](../crates/app/src/app/save/background.rs)不可中断。提交和重开核验在同一后台事务中完成。成功后才推进保存点和继续关闭或切换。失败保留原会话与编辑 | `saving_blocks_input_and_defers_close_until_notes_commit`、`failed_worker_identity_check_restores_both_files`、`close_after_background_copy_without_notes_still_requires_a_decision` |
| INV-115 | 导航缓存只能用于同一 PDF 快照的普通打开。加密文档不读写。保存核验全量扫描，缓存异常不影响文档或笔记 | `hit_reuses_only_verified_navigation_and_rereads_mixed_pages`、`successful_save_refreshes_navigation_but_always_verifies_all_pages`、`corrupted_stale_or_busy_cache_is_disposable` |

## 9. 架构层面的已知限制

复现样本、风险与处理顺序见[整体架构复查](architecture-review.md)。

- 会话常驻一份 PDF 字节。写回时需要额外内存和临时磁盘空间，完整核对时间随文件大小增长。
- 保存锁只协调使用相同用户目录、临时目录和路径标识的本程序实例。外部应用仍可能在最终核验与文件替换之间改写文件，进程中断时也无法保证多文件一起恢复。

- 页面纹理的预算基于像素尺寸估算。每帧上传按张数限流，尚未按字节限流。
- 本地 pdf.js 测试集扫描（不随仓库分发）见 [pdfjs-corpus.md](pdfjs-corpus.md)；
  问题文件清单见 [pdfjs-bug-list.md](pdfjs-bug-list.md)。
- 各 PDF 版本（1.4–2.0）的注释字段差异与版本策略见
  [annotation-versions.md](annotation-versions.md)。
- `app.rs` 已拆成 `app/` 子模块（~0.6k 行只剩状态/构造/入口）；`PdfReaderApp` 仍保留多个顶层状态组。状态分组评估见
  [state-grouping-evaluation.md](state-grouping-evaluation.md)；`view.rs` 生产 2008 行，
  测试已拆到 `view/tests.rs`；生产模块拆分评估见
  [view-split-evaluation.md](view-split-evaluation.md)。
- 无头回放只覆盖主视图渲染主线；UI 对话框、浮窗、便签、保存提示依赖人工验收。
- v1–v5 无指纹，无法识别所有历史错配。v6 指纹只验证内容配对，外部程序改写 PDF 后，手动关联需要用户核对页面内容。预览坐标和历史截图不会自动校正。
- 性能基线只能在同类机器上比较，未接 CI。
