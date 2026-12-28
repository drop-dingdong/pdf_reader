# 项目现状

> 门禁与手工验收见 [testing.md](testing.md)。

## 1. 它是什么

一个本地单文件 PDF 阅读器（Rust + egui/eframe + PDFium），阅读之外支持**把注释写回 PDF**：

- 阅读：连续/横向滚动、缩放、分页、选字复制、搜索、大纲、页内链接、引用点、浮窗截图、
 旋转、全屏、最近文件与阅读位置恢复。
- 注释：高亮 / 下划线 / 删除线 / 墨迹 / 便签；正文、作者、时间；样式（颜色/透明度/线宽）；
 可撤销/重做；写入 PDF 后其它阅读器可见。
- 写回：注释直接写进 PDF 的注释对象（`/NM`、`/Contents`、`/AP` 等），不是旁挂 JSON；
 读回按 `/NM` 恢复 id，并与 PDF 对象号配对。
- 自定义数据：preview（文字/图片）、链接、被引用点尺寸存在同目录 `<pdf>.json`。
- 整理副本：去掉历史修订、生成更小的单段 PDF；不覆盖源文件，拒绝签名/加密文件。
- 用户设置：窗口/侧栏、注释默认样式、每个文件的页码/缩放/锚点/排版，以及顶栏的显示开关。

## 2. 最近一轮完成的东西

- **[单条注释权限](testing.md#18-单条注释权限)**。正文编辑与整条删除分别判断，保存后撤销可恢复受保护的原件。缺少可用普通正文的富文本受保护。

- **[五类注释保存检查](testing.md#16-五类注释的保存与重开)**。读回核对几何、样式和元数据，保留便签不透明度，按边框样式读取墨迹线宽。增量修改正文会提示并移除旧富文本副本。带弹窗或回复关系的自有注释保留原对象。

- **加载性能测量**。[计时脚本](testing.md#15-文档打开切换与保存后重开)覆盖 3 至 2,000 页样本，区分首次打开、后台任务运行时切换、写回子进程、暂存检查和最终重开。仅在测试构建采集各阶段耗时。见[测量结果](architecture-review.md#文档加载耗时)。
- **编辑历史**。撤销和重做共用 64 MiB 软上限，按记录、文本和几何缓冲区等估算，超过预算时从最早的编辑开始裁剪。历史窗口显示实际重做步数，保存成功会分隔前后两次浮窗尺寸调整。见[测量结果](architecture-review.md#编辑历史预算)与[验收](testing.md#13-编辑历史与保存点)。
- **图片浮窗纹理**。闲置的可重建快照合计最多 16 MiB、8 张。固定浮窗、临时悬停和独立截图受保护。Markdown 单独引用图片时只生成 PNG。见[测量结果](architecture-review.md#图片浮窗纹理)与[六页验收样本](testing.md#12-图片浮窗纹理)。
- **批量修改注释正文**。写回子进程核对对象号和更新同一版 PDF 的多条正文时共用一份对象索引。跨页删除和恢复也按阶段复用索引。见[计时与验收](testing.md#11-批量修改注释正文)和[测量结果](architecture-review.md#批量注释正文写回)。
- **全文搜索**。后台逐页搜索 PDF 文本层，首批命中即可跳转。仅提取命中字符的包围盒，仅绘制可见页的高亮。修改关键词或收起搜索栏会取消未完成的扫描，同一会话中可重新展开已完成的结果。`search` 样本自带 İ 字形，`search-long` 提供 500 页可检索正文。见[全文搜索验收](testing.md#10-全文搜索)和[性能测量](architecture-review.md#全文搜索定位)。
- **注释索引与读取**。支持转义的页注释数组与类型名称。打开时逐页核对总数、原始位置、类型和标记。读取不完整的页只读，核对成功的空页可继续标注。见[验收第 9 节](testing.md)。
- **原地保存与浮窗**。Ctrl+S 写回注释后，已打开的正式浮窗保持位置、大小和层叠顺序，可继续编辑。另存并切换到副本时关闭浮窗。注释搜索与筛选同排，窄侧栏在「筛选」里选择排序。见[验收第 15j3、15j4 项](testing.md)。
- **保存完整性**。识别转义的正文与修改时间字段，写回后核对自有和外部注释正文。
  所有暂存文件先整体核验，替换前再次检查。Unix 下保留 PDF、JSON 与备份的普通权限位。
  最窄侧栏可通过「注释 → 筛选 → 仅只读」筛选注释。
- **外部注释和多段墨迹**。内联便签跨保存保持会话 ID，外部注释跨保存撤销删除复用原件。
  一条墨迹的各笔分别命中，删除与恢复以整条为单位。侧栏区分内联和只读。见[验收第 8 节](testing.md)。
- **并发保存与副本覆盖**。保存时按文档加锁。另存为覆盖确认绑定勾选时的目标 PDF 和 JSON，文件变化时保留编辑并要求重新确认。验收见[测试清单](testing.md) 第 25a 项。
- **手动关联 v6 存档**。仅指纹不符时可先加载核对、跳过或取消打开。首次更新原 JSON 时强制备份。
  跳过后可以另存副本，或确认备份并重建 JSON。验收见[测试清单](testing.md) 第 24e、24f 项。
- **PDF 与存档配对**。v6 存档通过 PDF 全文 SHA-256 检查配对。PDF 与 JSON 可一同改名或移动。
  原地写注释同步更新已有存档，另存时原件和副本分别绑定。验收见[测试清单](testing.md) 第 24c、24d 项。
- **自定义数据校验**。读取、另存覆盖和保存前检查 JSON 的字段、数值、记录标识、页码及引用点。
  无法完整载入时保护原文，用户可在新路径保存当前编辑。v1–v5 在核对后保存为 v6，验收见[测试清单](testing.md) 第 24a、24b 项。
- **源 PDF 保护**。页面、文本、注释和保存共用打开时的 PDF 快照。原文件被修改或移走后，禁止写回原 PDF 和原 JSON。
  另存副本可以保留当前编辑。验收见 [测试清单](testing.md) 第 23a、23b 项。
- **输入草稿**统一由 `app::drafts` 检查。退出或切换文档前逐项确认便签、预览和正文输入，再决定是否写入文件。
  只读页面拒绝添加便签时保留草稿。操作验收见 [测试清单](testing.md) 第 10i、10i1–10i3 项。
- **渲染调度**由 `RenderTasks` 汇总页面、预览与底图需求。后台队列支持提升优先级和批量取消。
  只接收当前任务的结果，单块失败最多自动重试一次。连续操作验收见 [测试清单](testing.md) 第 4c、4d 项。
- **渲染资源**由 `PageRenderState` 管理。预算按唯一渲染键计算，优先保留完整视口。
  离开视口后释放该页的绘制决策和等待计时，切换文档同时释放旧页面纹理及界面缓存中的内部图片。
- **编辑与交互**由 `InteractionState` 管理工具切换和拖动。墨迹移动只在松手时提交，Esc 取消后不留下撤销记录。
  搜索、对话框与画布分别处理键盘输入，Delete 使用本帧命中结果。连续操作验收见 [测试清单](testing.md#63-注释) 第 14a–14c 项。
- **文档切换**先校验候选会话。[切换规则](architecture-review.md#文档切换与交互)统一管理浮窗、搜索、历史和交互。核验失败或取消打开后，原文档继续搜索并保留当前命中。
  切换成功后清理旧交互和渲染缓存，横向布局只在进入会话和用户切换方向时设置。
  保存后重开保留内存笔记、历史和阅读位置，包括本次阅读的临时旋转。退出后再次打开仍按 PDF 原方向显示。存档预览页码超出文档范围时保护原文件。
- **保存可靠性**：混合撤销、历史裁剪后使用当前 PDF 修订位置。切换失败保留旧文档和历史。
  保存前对照 JSON 原文，保护损坏和外部修改的存档。所有文件暂存后提交，替换或重开失败时尝试反向恢复。
  手工核验见[连续操作验收](testing.md#数据保存的连续操作验收)。

- **`app.rs` 拆分（Phase 1）**：12.2k 行的 `app.rs` 拆成 `app/` 子模块
  （`model`/`frame`/`canvas`/`toolbar`/`sidebar`/`floats`/`hover`/`body_editor`/`dialogs`/
  `save`/`document`/`annotate`/`modes`/`capture`/`edit`/`textures`/`paint`）；
  `app.rs` 只剩状态/构造/入口（~0.6k），内联测试移到 `app/tests.rs`。
  **Phase 2**：`draw_canvas` 拆成 `canvas::{paint,interact}`、`draw_floats` 抽出正文绘制、
  `toolbar_rows` 拆成三行子方法。逐模块提交，10 份回放结构基线全程一致。
- **引用点浮窗改大小**：新增 `ResizeDestMark`（历史写“调整引用点浮窗大小”），
  数据指纹补 `DestMark.body_size`，连续 resize 按 1 秒窗口合并成一条；撤销回保存点重新干净。
- **浮窗 z 序与指针归属**：双击编辑器只认最上层浮窗的正文区（标题栏按钮不再被下层正文抢）；
  画布注释/右键的原始命中先裁剪到 canvas，再排除弹层/窗口/模态、连续动作和任意浮窗；
  注释 hover 只保留 `Delete` 目标，不再高亮/置顶浮窗；指针离开画布立即清空。
  弹层判定用**图层顺序**（非 Background）而不是 `is_pointer_over_egui()`：
  后者按 root Ui 剩余矩形判断，而 `CentralPanel` 会消费掉剩余区域，导致画布 hover 被误判。
  新增 `canvas_annotation_hover_right_click_and_delete_are_scoped` 覆盖 hover/右键/Delete/侧栏越界。
- **浮窗拖动遮罩**：每个浮窗先注册一个只感知 drag 的全 rect 遮罩；高浮窗正文（Markdown 只感知 click）
  上的拖动不再落到下层浮窗的标题栏/图片正文，也不会漏到 PDF 正文。标题/正文/手柄的拖动仍按各自控件工作。
- **文本/图片浮窗跳转与稳定链接**：文字浮窗标题栏「↗ 复制引用链接」与「→ 跳到来源」
  也适用于图片 preview；注释链接改为 `pd-float://annotation/<page>/<id>`，
  preview 链接用 sidecar 从 v5 开始保存的稳定记录 id（文字 preview 复用 `image_id`）：
  `pd-float://preview/<record_id>`。点击后复用注释单击/侧栏 preview 的打开/置顶/高亮路径；
  断链与歧义只在状态栏提示，不自动扫描或级联打开。旧写法
  `annotation/<id>`、`preview/<page>/<id>`、`preview/<id>` 继续兼容。
- **注释 id 稳定性**：新建内部注释用时间戳/单调、**不复用**的 id（<2^53，避免写回 job 的
  JSON number 被 f64 舍入）；改样式（颜色/透明度/墨迹线宽）改为同 id 重建
  （`pdf_ref=None` 进 deletes），改正文/移动墨迹/撤销重做也保持 id。外部注释仍按加载顺序
  分配 id。
- **外部注释链接**：默认禁止复制；`?` 中可开启“允许跨会话外部注释链接”。链接带本次
  文档加载 token；token 不匹配时校验页号/类型/创建时间，不完全可验证则弹确认框；
  关闭时 token 不匹配直接断链。外部编辑器改写 `/NM` 会让原内部注释退化为外部注释，
  旧链接明确断链而不是按 id 猜。
- **侧栏 ⋯ 菜单**：preview/注释行只保留一个 `⋯` 按钮，点按钮与右键弹同一菜单
  （复制链接、跳转、编辑/删除、复制图片引用）；行单击行为不变。
- **编辑窗口遮挡浮窗**：raw click 置顶先按图层判定，编辑窗口/弹层覆盖处不再置顶；
  浮窗按钮/拖动也在指针位于非 Background 图层时禁用。画布 hover/点击统一走
  `canvas_hover_allowed`（先 canvas 矩形，再“非画布本层”的窗口/弹层，再浮窗/连续动作），
  编辑窗口盖住的链接 hover、点击、选字、便签选点都不再触发。画布层用
  `app.canvas_layer` 记录，回放/布局中画布处于 Middle 层也能正确区分。
- **浮窗与正文草稿**按来源标识关联。删除其他预览、调整顺序或撤销时，浮窗和草稿仍指向同一条记录。
  删除正在修改的正文来源会提示先保存或取消。提交失败保留输入并中止关闭或切换文件。
  两项人工验收见 [testing.md](testing.md) 的 15j1、15j2。
- **高亮不透明度**：显式 `/CA 1.0` 对所有来源保留 100%。缺省保持 35%。标记预设包含纯黄、纯红、纯绿和纯蓝。
- **Phase 3 四组状态分组**：`app/state.rs` 收进 RuntimeState（诊断/时钟/观察值）、
  SaveFlowState（另存为/整理/关闭确认）、MarkdownState（Markdown/数学/图片缓存）、
  AnnotationPdfState（对象号/读回/内外注释簿记）；`PdfReaderApp` 顶层字段
  159 → 118。热点字段（session/floats/annotations/previews/settings）保持顶层，
  无行为变化。
- **UI 样式共识（未实施）**：新增按钮/侧栏行/图标/主题颜色的约定落在
  [ui-standards.md](ui-standards.md)；当前代码仍使用部分 Unicode 图标和未统一侧栏行。
- **UI 第二步：SVG 图标**：新增 `app/icons.rs` 与 `assets/icons/*.svg`，用 `resvg`
  按 DPI/主题色缓存纹理；浮窗关闭/编辑/link/goto/image-ref、顶栏文字/图片预览、
  侧栏类型/更多图标已替换，`CUSTOM_SYMBOL_*` 常量移除；删除图标资源已备，菜单项暂用文字。
- **UI 第一步：hover 固定 + dest goto**：链接 hover 的临时预览在按下帧不再被
  `using_pointer` 清掉，点击/拖动可固定；引用点/dest 浮窗增加 `→`，目标为
  `DestMark.point`（不是截图 rect 中心），仍不提供 `↗`。新增回放回归与单测。
- **UI 第三步：侧栏行统一**：注释行改为和 preview 行相同的整行 response +
  透明 `⋯` + 整行右键；hover 整行背景；不再只让左侧 label 响应。
- **UI 第四步：显式主题**：新增 `ui.dark_mode`（默认浅色），启动/切换时显式
  `ctx.set_theme(Theme::Light/Dark)`；顶栏「样式」菜单；自绘浮窗/临时预览使用
  `FloatPalette`（深浅两套），Markdown 局部 Visuals 随主题；`PDF_READER_DIAGNOSE=1`
  启动打印实际 panel/window/text 色。
- **UI 实机修正**：关闭按钮在标题栏背景之后绘制；link/goto 图标改用调色板；
  标题文字在浅色下用深色；Markdown 公式按主题 tint；dest 浮窗增加图片引用按钮
  （复制图标与图片类型图标区分）；侧栏标题改用 strong text 提升深色对比；
  注释行去掉嵌套 `ui.horizontal`，整表固定行宽 + `interact` 菜单，右侧 `⋯`
  不再逐行右移。
- **PDF 注释版本矩阵（文档）**：1.4–2.0 的五类注释字段差异、文件结构差异与
  `<1.5` 拒绝注释而非拒绝打开的策略，见 [annotation-versions.md](annotation-versions.md)。
- **pdf.js 测试集扫描留存**：新增 `cargo run -p app --example pdfjs_scan`，结果与
  问题文件清单见 [pdfjs-corpus.md](pdfjs-corpus.md)、[pdfjs-bug-list.md](pdfjs-bug-list.md)；
  测试集本身通过 `.gitignore` 排除。
- **PDF 对象流间接 `/Length` 修复**：`/Length 154 0 R` 不再被误当 154 字节，
  `bug1868759.pdf` 这类 1.5 对象流可正常建立索引；另外直接对象优先于
  ObjStm 旧版本，`issue12504` / `issue14565` 的页对象/Annots 已能完整解析。
  扫描完全成功率 1036 → 1042，1.5 完全成功 100 → 105。
- **消息记录侧栏**：顶栏「消息」打开右侧历史，最多 100 条、带时间、可滚动/清空；
  连续相同消息去重。
- **`CHECK_PDF_FILE`**：环境变量存在时，保存暂存 PDF 复制到系统临时目录后调用
  `qpdf --check`；0/3 放行，错误拒绝替换，qpdf 缺失/副本不可读记录跳过。
  副本不 chmod；旧流程直接检查目标目录隐藏暂存名会 Permission denied。
- **增量保存**沿交叉引用链确定编号上界，主进程在提交前检查新增修订、保留字段及原有注释和链接。
  [Adobe 线性化样本](../crates/backend-pdfium/tests/fixtures/s6b/adobe.pdf) 覆盖六次独立新增墨迹并保存、修改高亮正文、删除、撤销、再保存和重开。
- **0 页防御**：PDFium 打开成功但 `page_count == 0` 时直接拒绝并提示；
  若原始字节含 `/BrotliDecode`，提示可能是当前 PDFium 未启用 Brotli，
  不再进入第 1 页触发“page#1/0”。
- **C2 页级注释能力**：`page_index` 按页标记完整/不完整；不完整页的旧注释只读、
  禁止在该页新建/改注释，其他页仍可标注；错误提示不再建议“另存”。
- **对象流优先级修复**：直接对象不再被 ObjStm 旧版本覆盖，
  `issue12504` / `issue14565` 的页对象与 `/Annots` 可完整解析。
- **P0-C1 版本/索引降级**：读取有效版本；低于 1.5 时只拒绝注释编辑、不拒绝打开；
  `pdf_index` 配对失败时保留 readback 显示、禁止 PDF 注释写回；`annotation_loss.pdf`
  由 0 条变为 2 条只读。
- **`view.rs` 只拆测试**：生产代码 2008 行，73 个测试移到
  `crates/app/src/view/tests.rs`（2245 行）；生产模块拆分仍暂缓，见
  [view-split-evaluation.md](view-split-evaluation.md)。
- **注释几何写回修复**：`/QuadPoints` 的每个 quad 末尾补空格，避免上一段最后一个数字
  与下一段第一个数字粘成坏 token；三处新注释写入统一走 `push_quad_points`，并补
  多 quad 回读回归测试。
- **dest 浮窗换图/清晰度**：重选 dest rect 后清空旧截图，按
  `preview_image` 的 overscan 区域重新生成（与 hover 预览同一比例），
  已有浮窗从 `SnapshotCache` 取得新图。
- **PowerShell BOM**：`scripts/*.ps1` 加 UTF-8 BOM；`scripts/check.sh` 增加 BOM 门禁；
  agent.md 记录规则。
- **图片可获取性重检**：文字浮窗引用的 `pd-img` 每次 owner 扫描都重新判定来源
  preview/dest 是否还在；来源被删时清掉 `ImageStore` 的旧 revision 并 `forget_image`，
  不再继续显示缓存里的已删除图片。
- **Markdown 空正文双击**：`detect_body_double_click` 不再对整个 Markdown 模式提前返回，
  只跳过**非空** Markdown 正文（它们有自己的链接/滚动控件），空正文仍走全窗双击层；
  新增无窗口双击回归测试。
- **文字浮窗 Markdown 阅读视图**：顶栏全局开关（`settings.json` 的 `ui.markdown_floats`）；
  注释/便签/文字 preview 用 `egui_commonmark` 渲染，正文可滚动、链接只提示；
  单换行按笔记语义保留为硬换行；代码块/表格/长 URL 会测最小内容宽度并横向滚动；
  标题栏 ✎/双击打开正式的可调整编辑窗口（高度跟随窗口、每次打开重置滚动、未保存时确认）；表格走完整渲染路径，避免视口切片把表格推到右侧；
  图片浮窗与 PDF 写回路径不变。多个浮窗重叠时滚轮只归 z 最高者。
  空窗口支持粘贴路径并按回车打开，也接收桌面投递的拖放事件。失败时可修改路径重试，窗口和终端均显示原因。
  Linux Wayland 受 winit 0.30 限制，测试拖放可走 X11 并观察 `[drag]` 日志。
  注释坐标按渲染盒原点归一化，写回时加回；`Ctrl+S` 不再被输入焦点吞掉。
  Markdown 预处理（规范化/最小宽度/图片引用）按源文本哈希缓存；完整布局仍由 commonmark 每帧排版。
  内部图片 B1：sidecar v4 增加 `image_id`/`image_revision`（v5 起文字 preview 也用它作链接 id）；`ImageStore` + `pd-img` loader；
  只扫描打开的文字浮窗引用，缺图时由 preview/被引用点 owner 懒渲染；图片浮窗 @、引用点右键复制引用；
  编辑窗口「插入内部图片」；导出摘要时已缓存图片转 base64；同一来源的旧 rev 在渲染前规范化，
  重开 PDF / 重选目的地后旧引用也能显示当前图。顶栏「hover MD」开关持久化，
  开启后侧栏文字临时预览也走 Markdown/数学/图片引用。Markdown 锚点：`## 标题 {#id}` + `[文字](#id)` 在当前浮窗内滚动；每个浮窗独立缓存，多浮窗相同 id 不串；
  正文双击打开编辑器时按点击位置放置光标/滚动（纯文本精确，Markdown 近似）。
- **LaTeX 数学（P1.5）**：`MathBackend` trait + `latex-rust 3.0.1` SVG 后端（默认；PNG 可 env 回退）；按公式/行内/DPI
  缓存（64 条上限，超宽降采样/回退）；错误类型区分语法/字形/不支持/过大；
  解析失败或 `\text{中文}`/全角标点缺字形回退原文，状态栏提示（下一条消息可顶替）；
  显示公式块内空行在渲染前去重，`~` 在送入后端前转换为空格；保存正文后重新检查公式，
 提示可合并为“已更新内容；数学公式：…”。顶栏「?」同时说明 Markdown 与数学语法/后端能力/限制。
  SVG 按公式逻辑尺寸 × ppp × 质量倍率光栅化；行内公式显式同步行高；公式前后文本基线仍受 CommonMark 行布局限制。
  应用不自行设置系统缩放，ppp 由 eframe/winit 继承；应用级 UI 缩放/高 DPI 清晰度留待后续一并验证。
  数学纹理不持久化、不写回 PDF。
  工作区 MSRV 因此升到 1.99。
- **注释写回/读回**：对象级增量写回；读回配对 `Text(1)` 等 subtype；重复标记会重新编号并提示保存修复；
 外部注释只读（可改正文/删除）。
- **便签**：`/Subtype /Text` 图标 + 正文；创建、编辑、删除、侧栏筛选、导出摘要。
- **线条外观**：增量和全量写回均支持墨迹、下划线和删除线的不透明度。PDFium、MuPDF 和 Poppler 已验证 20% 和 100% 两档，后两者另有 0%、50% 及接近完全不透明的舍入边界检查。
- **[跨引擎往返测试](testing.md#17-跨阅读器双向编辑)**。本程序生成的五类注释分别由 Poppler-GLib 25.03.0 和 MuPDF 1.26.6 编辑，应用接手改正文并保存后，两种引擎均能读回结果。MuPDF 重建多色便签外观后，本程序按已核对的字典颜色显示橙黄色底色。
- **五类注释双向编辑**。Okular 和 Acrobat 实机往返已通过。验收时 Acrobat 为五条注释添加了富文本，并在首次编辑时将作者改为平台用户名。核对本程序保存结果时以外部编辑后的文件为准。
- **跨阅读器验收**：新版线条、Okular 追加 Freehand 后的副本及旧外观修复样本均已通过 Acrobat 打开测试。在 Adobe 样本中新增五种注释并经 Okular 编辑正文后，Acrobat 打开无报错。对 Adobe 样本已有高亮的富文本正文进行修改和清空后，Acrobat 均已通过人工验收。
- **高亮显示**：支持批量正片叠底、像素边缘抗锯齿及普通混合降级。见[绘制说明](rendering.md)与[彩色文字样本](../test_samples/highlight-colors.pdf)。
- **外部高亮**：嵌套外观缺少顶层颜色时可从已核对的注释字典补色。`adobe.pdf` 两页的高亮在白底混合测试中均为 RGB(255, 192, 153)，与 Poppler 一致。
- **墨迹平移**：Ctrl（或 Alt）+拖拽、右键「移动（拖动）」；一条撤销；写回重建对象。
- **保存语义合并**：保存与另存为共用 `write_document`；顶栏只留一个「保存」；
 删除“保存自定义数据”按钮和“导出副本”；原地保存备份改为设置项（默认关闭）。
- **保存点**由 `SavePoint` 统一记录。保存与关闭提示共用 PDF 修订号、注释修复状态和自定义数据指纹。
  纯注释编辑不重新计算笔记指纹。另存为后，未写入新文件的笔记仍在内存中，关闭或切换前继续提示。
- **未保存提示**：关闭窗口 / 最近打开 / 拖放在脏时提示；发现源 PDF 冲突后可另存为、不保存或取消。保存失败保留对话框。
- **设置**：`settings.json` 增加 `save.backup_in_place` 与五个顶栏开关。
- **旧格式移除**：不再读取/创建 `.annot.json`，也不会再产生 `.annot.json.bak-*`；遗留文件忽略。

## 3. 当前已知限制
- **交叉引用和对象流**支持经典表、未压缩或 Flate 编码的交叉引用流、混合引用及常见 PNG 预测器。其他编码、损坏或不完整的索引可能使注释只读。旧文件中已覆盖的对象不会自动恢复。
- 旧 PDF 中的非法 `CA`、`ca` 绘图指令可能触发 Acrobat 页面错误。可用[独立工具](writeback.md#旧版线条外观修复)生成副本。它只处理符合旧模板的自有注释，不修复其他 PDF 结构问题。

- **既有坏 QuadPoints**：`annotation_error.pdf` 旧对象已经粘连；新写入已修复，
  旧对象本身无法可靠还原，需要重新添加或等修复扫描。
- **Adobe 高亮兼容**：高亮不写 AP，依赖 `/QuadPoints`；有效 QuadPoints 下仍待 Acrobat 实测。
- **高亮限制**：不支持所需 GL 功能时普通混合最高约 70%。正片叠底可能改变彩色文字的颜色，互补色高亮重叠时可能变暗甚至全黑。真实硬件和跨驱动效果待验收。
- **dest 重选后清晰度**：已有浮窗会换图；若仍比临时预览糊，需要继续查快照 scale/body。
- **窗口整体拖动黑帧/迟滞**：疑似 eframe/winit/GPU 交换链，非主视图重排；待 Windows/Linux 对照。


- **Linux Wayland 外部文件拖放不可用**：winit 0.30 的 Wayland 后端不投递 DnD 事件；
  用 `env -u WAYLAND_DISPLAY` 走 X11/XWayland 可用。Windows 正常。
- **Linux XWayland 窗口移动黑帧/迟滞**：原生 Wayland、Windows 均无；XWayland 下窗口移动
  出现整窗黑帧/网格感，软件渲染仍复现，暂按 XWayland/合成环境限制接受，不改应用绘制。
  icewm 等无合成器会话的 resize 暗区是另一类环境现象。
- 外部注释的几何/颜色/样式仍只读；改正文/删除会写回 PDF。
- 便签不支持拖动/缩放；墨迹平移没有吸附、页面边界夹取，浮窗不跟随。
- 页面文本搜索不索引注释正文；侧栏搜索覆盖注释正文/作者。
- 无头回放只覆盖主视图渲染主线；浮窗、侧栏、截图、便签、保存提示等仍需人工验收。
- 每帧上传按张数限流，尚未按字节限流。极端长宽比页面的分块未按轴分级。
- 签名/加密 PDF 拒绝原地写入与整理；加密文档不能另存为。
- 未接 CI；性能基线只能在固定机器上比较。
- Adobe 对作者/时间的兼容性尚未人工验证（Okular 已验证）。

## 4. Markdown 模式计划完成情况

| 项目 | 状态 | 说明 |
| --- | --- | --- |
| 文字浮窗 Markdown 阅读视图开关 | 完成 | 顶栏全局开关，`settings.json` 持久化 |
| 单换行/块级公式空白规范化 | 完成 | 笔记语义硬换行；块内空行去重 |
| 正式正文编辑器 | 完成 | 标题栏 ✎、双击、光标定位、未保存确认；空正文 ✎ 可用 |
| LaTeX 数学后端抽象 | 完成 | `MathBackend`；`latex-rust` 默认 SVG，PNG 可 env 回退 |
| 数学错误/帮助 UX | 完成 | 语法/字形/不支持/过大分类，帮助窗口与状态栏提示 |
| 内部图片 B1 数据/解析 | 完成 | sidecar v4 `image_id`/`image_revision`、`ImageStore`、`pd-img` |
| 内部图片 B2 UI/导出 | 完成 | 插入引用、@ 复制、懒渲染、旧 rev 规范化、base64 导出 |
| Markdown 锚点 | 完成 | `## 标题 {#id}` + `[文字](#id)`，每浮窗独立缓存 |
| hover 临时预览 Markdown | 完成 | 顶栏 `hover MD`，默认关闭 |
| 侧栏 preview/注释 `⋯` 菜单 | 完成 | 复制引用链接、跳转、编辑/删除、复制图片引用；与右键同一菜单 |
| Markdown 预处理缓存 | 完成 | 规范化/最小宽度/图片引用按源文本哈希；完整布局仍每帧执行 |
| SVG 后端 | 完成，视觉验证暂缓 | 按 ppp/目标像素光栅化；等应用级 UI 缩放时一起验高 DPI |
| RaTeX 可选后端 | 完成（可选） | `math-ratex` feature 默认 RaTeX；不默认构建；CJK 依赖系统字体 |
| 行内公式行高/基线 | 部分完成 | 显式同步行高；前后文本基线仍受 CommonMark row 布局限制 |
| Markdown 空正文双击 | 完成 | 空正文走全窗双击层；带无窗口回归测试 |
| Markdown 完整布局复用 | 未完成 | `egui_commonmark` 不暴露布局缓存；需上游/自研渲染器 |

## 5. 代码地图（先看哪）

| 路径 | 内容 |
| --- | --- |
| `crates/pdfcore` | 不依赖 UI 的模型/会话/几何/布局/渲染调度；`#![forbid(unsafe_code)]` |
| `crates/backend-pdfium` | PDFium 适配、索引/读回、写回（子进程 FFI）、整理副本 |
| `crates/app/src/view.rs` | 可测的纯逻辑：坐标、画法、浮窗几何、摘要格式 |
| `crates/app/src/app.rs` | 状态/构造/`eframe::App::ui` 入口（~0.6k）；子模块见 `crates/app/src/app/` |
| `crates/app/src/app/model.rs` | `app` 共用类型/常量/纯函数 |
| `crates/app/src/app/canvas/` | 画布：输入与交互（`interact.rs`）、页面/叠加层绘制（`paint.rs`） |
| `crates/app/src/app/frame.rs` | 每帧编排（命令、pump、纹理、绘制顺序） |
| `crates/app/src/app/save_plan.rs` / `save_snapshot.rs` | 保存决策、注释差异与数据快照 |
| `crates/app/src/app/save.rs` / `document.rs` / `document/` | 写回编排、候选会话校验、注释配对、笔记与阅读位置恢复 |
| `crates/app/src/app/tests.rs` | 原 `app.rs` 内联测试 |
| `crates/app/src/persist.rs` | `<pdf>.json` 自定义数据（手写 JSON + 版本迁移） |
| `crates/app/src/settings.rs` | `settings.json`（全局 UI + 每文件阅读状态 + 保存选项） |
| `crates/app/src/annotations_md.rs` | 注释摘要（Markdown） |
| `scripts/check.sh` | 格式、Clippy、脚本自测、自动构建与 PDFium 自检、工作区测试与真实写回重开核对、回放清单和结构基线、PowerShell 编码、文档链接 |

## 6. 接手建议

1. 先读 [architecture.md](architecture.md) 的不变量清单，再读你准备改的模块对应的文档。
2. 改 UI/保存/注释行为前读 [app-ui.md](app-ui.md)；改写回/读回前读 [writeback.md](writeback.md)、
  [readback.md](readback.md)。
3. 未完成/暂缓事项集中在 [roadmap.md](roadmap.md)，不要凭印象加功能。
