# 路线图与未决事项

只记录“还没做/暂缓/明确不做”的内容。完成后从本文件删除，并把现状写进 [status.md](status.md)。

## 1. 暂缓（有触发条件再做）

- 打开和保存后重开仍同步执行。切换文档可以取消排队任务，已进入 PDFium 的渲染仍需等待返回。若大文档切换时出现明显阻塞，再评估后台加载与取消机制，保留原生注释读回前的渲染同步。
- 当前草稿仅在内存中保留，正常退出和切换前会确认。断电或进程被强制终止后的草稿恢复与跨文件自动恢复仍待设计。现有回滚只覆盖进程能捕获的失败。保存点保存在内存中，跨进程恢复需要独立的持久化记录及恢复测试。


| 事项 | 现状 | 触发条件 |
| --- | --- | --- |
| 每帧上传和像素转换按字节限流 | 页面纹理有字节和条目预算，每帧上传最多 40 张，单帧字节量随尺寸变化 | 真机出现“切波段卡顿”，或做 GPU 异步上传 |
| 诊断分级 + 环形缓冲 + 一次手势轨迹 | 已有 stderr / 内存缓冲（回放用） | 再出现“拖动时看不了日志” |
| `<pdf>.json` 保留未知字段；记录 overscan 快照 | 未知字段不保留；改 `DEFAULT_OVERSCAN` 会丢预览尺度依据 | 需要无损新旧互读，或改 overscan |
| CI 门禁 + 固定机器时序门禁 | 已有 `scripts/check.sh` 与 `perf/baseline` | 准备发版/接 CI |
| 预览图“整页旧图打底 + 新块叠加”的最终取舍 | 当前是底图→预览→清晰瓦片链 | 用户对糊的时长/程度有新反馈 |
| S8c：ObjStm 重打包 / 流式整理 / qpdf 检测 | 整理副本已可用；qpdf 已安装但未接入 | 需要进一步压缩对象流，或整理大文件内存不够 |
| CSV 导出 | 只有 Markdown 摘要；字段已拍平 | 需要跨文档统计/导入表格时 |
| `view.rs` 生产模块拆分（~2k 行） | 测试已拆到 `view/tests.rs`；生产仍单文件，评估见 [view-split-evaluation.md](view-split-evaluation.md) | 生产文件仍难找，或改动继续集中在 `view.rs` |
| 页面纸张背景色/透明 PDF 背景 | 当前页面纹理直接绘制；透明区域可能露出画布；共识为后续独立事项，不在 UI 样式轮 | 用户遇到透明页面显示异常，或需要非白纸张背景 |

| `PdfReaderApp` 全量多级状态树 | 运行时、对话框、Markdown 和注释状态已分组，保存点由 `SavePoint` 管理，阅读工具、编辑模式和拖动由 `InteractionState` 管理，正文输入由 `BodyDraft` 管理，页面渲染资源由 `PageRenderState` 管理。见 [state-grouping-evaluation.md](state-grouping-evaluation.md) | 字段继续增长，或跨组借用明显变难 |


- **PDF 1.5 注释兼容（P0-C）**：1.5 vs 1.7 的五类注释字段差异很小，问题在
  xref/object stream 解析；字段矩阵与版本策略见
  [annotation-versions.md](annotation-versions.md)。先做 P1，再做 P0-C。

## 2. 已决定但还没做

推荐实现顺序：行内基线/完整布局（后者需改上游渲染器，成本高）。
`app.rs` 拆分、Markdown 空正文双击、文本/图片浮窗跳转与稳定链接已完成，见 [status.md](status.md) §2 与 [float-links.md](float-links.md)。

- **Linux Wayland 文件拖放**：winit 0.30 Wayland 后端不支持；触发条件：升级 eframe/winit 或实现 Wayland data-device。
  原生 Wayland 下已支持空窗口粘贴路径打开。需要拖放且有 XWayland 时可用 `env -u WAYLAND_DISPLAY cargo run -p app`。
- **便签几何编辑**：拖动/缩放便签图标；目前只有固定 18pt，不能移动。
- **多 path 墨迹**：外部墨迹的 `/InkList` 目前只显示第一条 path（其余只计数）；需要完整显示/编辑时再做。
- **墨迹平移增强**：吸附、页面边界夹取、浮窗跟随；目前只支持墨迹，其它种类不能移动。
- **多文件拖放**：当前只打开 `dropped_files.first()`。
- **Adobe 兼容性人工验证**：作者/时间/便签在 Acrobat 的显示与再保存（Okular 已验证）。
- **图片预览/截图的更多来源**（目前只有页内引用点截图与手动文字/图片 preview）。
- **引用点（dest mark）链接**：目前只链接注释/preview；若要做，可用 `DestMark.image_id` 做
  `pd-float://dest/<id>`，但需处理“新 dest 每次打开生成新 id”和 PDF 链接表变化；
  暂不做。

- **注释正文参与页面搜索**：当前刻意不索引（`/Contents` 不在页面内容流里），侧栏搜索才覆盖。
- **LaTeX 数学后续**：`latex-rust` 默认 SVG（PNG 可 env 回退），数学纹理按 key 缓存/淘汰已完成；
  行内基线仍受 CommonMark row 布局限制；CJK `\text{}` 依赖系统字体或 `RATEX_UNICODE_FONT`。
- **RaTeX 后端评估（已起步）**：`math-ratex` 可选 feature 启用后默认用 RaTeX；`PDF_READER_MATH_BACKEND=svg/png`
  可回 latex-rust 对照。已跑通分式/CJK/化学式；`scripts/build.sh` 可按后端编译。后续再比较排版/性能/字体体积，不默认启用。
- **内部截图 B3（可选）**：批量管理图片记录/清理旧 revision；当前按 32 张、64MB 自动淘汰。
  见 [internal-images.md](internal-images.md)。
- **系统缩放/UI 缩放适配**：当前应用不设置 `pixels_per_point`，由 eframe/winit 继承系统值；
  实现应用级 UI 缩放时一并验证 SVG 高 DPI 清晰度与数学目标像素。
- **行内公式行高/基线根治**：`math::paint` 侧只能做局部补偿，实际不一致来自
  `egui_commonmark` 的 wrapping row 在行中由图片撑高；需要 patch/vendored 行布局。
- **长词强制按字符换行**：当前长连续英文按不可断 token 走横向滚动；可选做“超长 token 强制断行”
  （会破坏 URL/代码可读性，默认关闭）。
- **PDF 文档链接**：浮窗内 Markdown 锚点已完成（`{#id}`/`#id`）；PDF 页内/外部文档链接仍未做。
- **Markdown 完整布局复用**：预处理缓存已完成；`egui_commonmark` 的完整布局仍每帧重排，
  真正的布局复用需要上游/自研渲染器。
- **编辑器打开位置定位到光标**：纯文本已按 `overflow_layout` 精确映射；Markdown 因渲染结果与源码
  行结构不同，目前按纵向比例近似，完整源码映射待后续做。

## 3. 明确不做（设计约束）

- 不做云端、账号、跨设备同步。
- 不做通用 PDF 编辑器：只处理注释；不编辑页面内容、文字、图像。
- 不把外部注释“变成自有注释”：几何/颜色只读，改正文/删除可以。
- 不为设置文件/旧格式做兼容迁移：缺字段用默认，旧 `.annot.json` 直接忽略。
- 签名或加密 PDF：拒绝原地写入与整理；加密文档不能另存为。
- 写回 PDFium 的裸 FFI **只能在子进程**里跑（主进程有渲染线程）。
- 注释只在**未旋转页面空间**存几何；旋转只在显示/写回边界处理。
- 另存为成功会切换到新文件；整理副本不切换。这是有意行为，不恢复“保存副本但不切换”的旧入口。

## 4. 人工验收（自动化覆盖不到）

- 数据保存必须完成[六项连续操作验收](testing.md#数据保存的连续操作验收)，包括失败后重试和跨进程读回。

- 关闭/切换时的未保存提示：保存并继续、另存为、不保存、取消、冲突覆盖。
- 便签：创建、正文编辑、删除、筛选、写回后 Okular 可见。
- 墨迹拖拽：Ctrl/右键入口、撤销/重做、写回后再撤销再保存。
- 浮窗 z 序、侧栏折叠、搜索定位、导出摘要。
- 五个顶栏开关重启保持；备份开关行为。
