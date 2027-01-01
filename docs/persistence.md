# 存档与预览图（现状）

> 两件事放在一起，因为它们是同一条链：**存档只记元数据 + 分辨率，像素靠按需渲染重建**。

## 1. 持久化数据

| 数据 | 位置 | 形态 | 代码 |
| --- | --- | --- | --- |
| 自定义数据（链接、被引用点、自定义 preview） | 与 PDF 同目录：`<pdf>.json`（如 `aa/bb.pdf` → `aa/bb.pdf.json`） | 手写 JSON，无第三方依赖 | [`persist.rs`](../crates/app/src/persist.rs) |
| 用户设置（UI 尺寸、注释默认样式、每文件阅读状态/最近文件） | 配置目录 `settings.json` | 手写 JSON | [`app/src/settings.rs`](../crates/app/src/settings.rs)（见 §6） |

自定义数据**不存像素**：只存"页号 + 页面空间矩形 + 浮窗正文尺寸 + 题目/文字 + **分辨率**"，
载入后按分辨率重新请求渲染并合成（见 §4）。旧 `.annot.json` 不再读取/创建，遗留文件忽略。

## 2. 文件格式（v6）

```jsonc
{
 "version": 6,
 "pdf_sha256": "…",  // 完整 PDF 字节的 SHA-256，64 个十六进制字符
 "links":    [ [ {"rect":[x,y,w,h], "dest":{"kind":"page","page":3,"offset":[x,y]}} ], … ],
 "dest_marks": [ [ {"point":[x,y], "rect":[x,y,w,h], "body":[w,h], "scale":8.0,
                   "image_id":"dest-…", "image_revision":0} ], … ],
 "custom_previews": [
  {"kind":"image", "page":1, "point":[x,y], "rect":[x,y,w,h], "body":[w,h], "scale":2.5,
   "title":"…", "image_id":"custom-…", "image_revision":0},
  {"kind":"text", "page":2, "point":[x,y], "rect":[x,y,w,h], "body":[w,h], "scale":1,
   "title":"…", "text":"…", "image_id":"preview-…", "image_revision":0}
 ]
}
```

字段语义：

| 字段 | 含义 |
| --- | --- |
| `pdf_sha256` | v6 必填。写入小写十六进制，读取时接受大小写。路径和修改时间不参与计算 |
| `rect` / `point` | **PDF 页面空间**（左下原点、point） |
| `body` | 浮窗**正文尺寸**（egui 单位）；浮窗创建时的初始大小，用户改窗口后回写 |
| `scale` | ▲v2 截图时的**显示比例**（`1.0` = 100%）；决定预览图按什么分辨率重建 |
| `kind` | ▲v3 `image` / `text`；统一列表按当前显示顺序保存 |
| `title` / `text` | 题目 / 文字预览的正文 |
| `image_id` | ▲v4/v5 稳定记录 id：图片 preview 用作图片引用，文字 preview 用作 `pd-float://preview/<record_id>` 链接 id |
| `image_revision` | ▲v4 图片内容版本；影响像素的修改递增；文字 preview 固定 0 |

v3 不再写 `custom_images` / `custom_texts`，也不使用 `order` 字段；
旧 v1/v2 的两个数组仍可读入，并按“先图片后文字”的顺序迁移成 `custom_previews`。

### 2.1 标注图层（已移除）

`.annot.json` 是 2026-11-01 之前的注释存储格式。注释改为直接写进 PDF（`/NM`/`/Contents`）后，
程序**不再读取、也不再创建** `<pdf>.annot.json`；同目录里遗留的旧文件会被完全忽略，
也不会再产生 `.annot.json.bak-*`。旧文件可以手动删除。

## 3. 版本与迁移

| 版本 | 变更 | 迁移 |
| --- | --- | --- |
| **v1** | 没有 `version` 字段（或写 `1`）；**没有 `scale`** | 缺 `version` 按 v1 读 |
| **v2** | `dest_marks[]` 与 `custom_images[]` 增加 `scale` | v1 → v2：缺失或非正的有限 `scale` 填 `DEFAULT_SCALE = 1.0`，并**置脏** |
| **v3** | preview 改为单一有序 `custom_previews[]`（每条带 `kind`） | v1/v2 读入后迁移为统一列表，置脏 |
| **v4** | dest_marks 与图片 preview 增加 `image_id` / `image_revision` | v1–v3 读取后按页/下标生成 `legacy-*` id，置脏 |
| **v5** | 文字 preview 也把 `image_id` 当稳定记录 id（链接用），不再强制为空 | v4 读取时给空值生成 `preview-*` id 并置脏；v5 文件由旧版读取会按 D-107 拒绝加载 |
| **v6** | 增加 `pdf_sha256` | v1–v5 保留原有结构校验，提示核对笔记，首次保存时才将指纹写入 JSON |
| **v7+** | 未定义 | **拒绝读取**（见下面第 6 条）：不加载、不保存、不覆盖 |

规则（新增版本时必须遵守）：

1. **解析与迁移分开**：`SavedData::from_json` 只解析；`persist::migrate(&mut data)` 显式迁移，
  返回 `Migration { from, to, changed, notes }`。
2. **只做加法**：给新字段填默认值；不删字段、不改名、不改已有字段语义。默认值集中在解析函数里。
3. 一个版本一个 `if data.version < N` 分支，可连续升级；**幂等**。
4. `changed == true` → 调用方置 `data_dirty`（菜单/标题出现 `*`），下次保存写回当前版本。
5. `to_json` **永远写 `CURRENT_VERSION`**。
6. **禁止向前兼容**：`version > CURRENT_VERSION` 的存档**不读、也不写**。
  * 载入：`sidecar_base` 区分不存在、原文、读取或解析错误（含版本过高）。
  * 写原路径的 JSON 前先逐字节核对打开时的 PDF 内容。若原 PDF 被替换、移走或无法核验，可另存副本并只写新 JSON。
  * 保存：逐字节复查上次打开或保存的原文。外部修改、新建、删除、读取失败或损坏时禁止覆盖。
    可另存到新文件，只写新 JSON。仅保存 PDF 不会接受未合并的外部 JSON 作为新基线。
  * 理由：旧程序只认识一部分字段，读一半再保存就是用残缺数据覆盖完整数据，
   比"什么都不做"更糟；而"读进来但不许保存"又会让用户的编辑被静默丢弃。

旧存档迁移后会显示未保存标记。请先核对预览和引用点是否属于当前 PDF，再保存。相关测试包括
`persist::tests::v1_…` / `v2_…` / `newer_…` / `invalid_scale_…`。

### 存档校验

1. `json.rs` 检查数字、转义、代理项、控制字符和分隔符，嵌套深度上限为 64。非负整数字面量单独解析，避免修订号因浮点转换丢失精度。
2. [`persist/sidecar.rs`](../crates/app/src/persist/sidecar.rs) 按版本检查每层字段。未知字段、重复键、新旧预览数组混用、字段类型错误均会拒绝整份存档。v5 和 v6 需要 `links`、`dest_marks`、`custom_previews` 三个数组。v1/v2 允许旧的 `order` 和缺失的标题，按图片、文字的顺序迁移。
3. 版本、页码和修订号必须是范围内的非负整数字面量，版本从 1 开始。几何数据必须为有限值，矩形宽高不得为负，正文尺寸必须大于零。v3 起 `scale` 必须为正。文字预览的正文可以是空字符串。文字和待截图预览允许零面积矩形。
4. 迁移后所有引用点与预览的 `image_id` 必须非空且唯一。ID 允许英文字母、数字和 `-_.~`。文字预览修订号为 0。数值写入保留 `f32` 往返精度。
5. [`document/notes.rs`](../crates/app/src/app/document/notes.rs) 检查预览和链接的目标页码。非空逐页数组的长度须与 PDF 页数一致。引用点与按链接顺序去重、量化后的点逐个核对，避免把截图绑定到其他位置。
6. 打开时检查失败仍可阅读 PDF，原存档整份跳过并禁止覆盖。另存新路径可以保存当前编辑，不会恢复或合并未导入的旧数据。写入前会校验程序生成的 JSON，包括仅保存自定义数据。另存覆盖已有 JSON 时按目标 PDF 校验，若目标 PDF 尚不存在则按即将保存的 PDF 校验。

### PDF 指纹与写入范围

- `persist::load` 记录文件中原有的指纹。`document::parse_sidecar` 用同一份渲染快照核验。v6 指纹缺失或格式错误时，整份存档受保护。
- 只有普通打开且指纹是唯一不符项时，用户才能选择加载。取消保留之前的会话。确认前重新核对 PDF 和 JSON，任一文件变化都中止打开。无头回放默认跳过。
- 手动加载后旧 JSON 仍作为冲突检查的基线，数据保持未保存，直到主动写入。另存默认不写原 JSON。跳过后禁止常规写回，只有确认重新建立时才用当前会话替换原 JSON。
- 上述两条路径首次更新原 JSON 时，先独立复制旧 JSON 到同目录的 `.bak-*` 文件，备份失败即停止。仅保存副本时原存档不变。
- v1–v5 无法证明配对关系。打开只在内存中迁移，取消保存不会改变原文。首次保存后，旧版程序会拒绝读取 v6。
- 仅保存预览和引用点时，使用已打开 PDF 的指纹，PDF 本身保持不变。原地写回注释时，使用写回后暂存 PDF 的指纹更新已有 JSON。没有存档也没有自定义数据改动时仍只写 PDF。
- 另存为时，写原 JSON 使用原 PDF 的指纹，写新 JSON 使用副本最终内容的指纹。两份文件可使用同一批笔记。若不写新 JSON，目标已有的笔记必须能通过副本指纹校验。
- 指纹只检查内容一致性。文件字节完全相同的副本可共用相同内容的存档。外部程序重新导出、改注释或改元数据都可能改变指纹。手动关联不会调整坐标或检查截图内容。无法确认页面是否对应时，建议保留文件并找回与旧 JSON 配套的 PDF。

## 4. 预览图的生成（初次生成与重建）

数据流：

```text
记录 {rect(页面空间), scale} → render = render_scale_for(scale, overscan)  // 吸到波段
 → TileGrid::new(旋转后页尺寸, render) → tiles_for_page_rect 找出覆盖的块
   ├─ region_tiles 全部就绪 → compose_region_snapshot：在【渲染像素】里 1:1 拼图
   │   输出尺寸 = 区域 × 渲染比例（与当前缩放无关）；未覆盖=白；零覆盖=None
   └─ 缺块 → request_region 提交这些块（可与主视图共用，预览仍需要时保留）
        本帧不出图；下一帧重试
```

触发点：

| 对象 | 触发 | 重试入口 |
| --- | --- | --- |
| 被引用点（链接目的地） | 悬停链接、固定浮窗或重选区域 | 临时预览与已固定窗口按需重试 |
| 自定义图片 preview | 侧栏条目悬浮/单击；**浮窗正在显示** | 每帧（`ensure_pending_custom_snapshots`，只处理被浮窗引用的） |

诊断（`PDF_READER_DIAGNOSE=1`）：

```text
[预览] 初次生成：被引用点 页=3 区域pt=(…) 记录分辨率=800% 渲染比例=10.486 可见块=(…) 提交渲染=6 块（等待就绪）
[预览] 初次生成完成：被引用点 页=3 … 尺寸=2097x1573
[预览] 初次生成失败：…（区域无效 / 超出纹理限制 / 块都为空）
```

守它的测试：`app/tests/tiling_plan.rs::region_render_feeds_the_preview_at_the_recorded_scale`、
`view::tests::compose_region_snapshot_copies_tiles_one_to_one`、
`pdfcore::tiling::tests::page_rect_probe_matches_a_full_scan`。

## 5. 载入与保存时机

| 时机 | 行为 |
| --- | --- |
| 打开 PDF | 读 `<pdf>.json` → `migrate` → 用存档的链接**替换** `NavigationIndex.links_by_page`、覆盖被引用点的 `rect/body/scale`、重建 `custom_previews`（初始缓存为空，按需生成） |
| 「保存」 | 数据脏时把当前内存数据写成 JSON（写 `CURRENT_VERSION`），成功后 `data_dirty = false` |
| 置脏 | 改矩形/重截图/新建/删除/改题目/改正文/浮窗尺寸真的变化（带容差）/存档迁移 |
| 切换文档 | 先验证候选文档及其存档，确认切换后记录旧阅读状态、清理旧交互并安装新会话 |

## 6. 用户设置（`settings.json`）

同一份设置文件保存全局习惯和按文件路径区分的阅读记录。

```json
{
 "version": 1,
 "ui": { "window_size": [1100, 900], "sidebar_width": 260,
     "pin_hover_enabled": true,
     "show_links": false, "show_dest_points": false, "show_annotations": true,
     "markdown_floats": false, "hover_preview_markdown": false },
 "save": { "backup_in_place": false },
 "annotation_defaults": {
  "markup_color": [255, 214, 0], "highlight_opacity": 0.35,
  "ink_color": [25, 25, 25], "ink_width": 2.0
 },
 "documents": [
  { "path": "/data/a.pdf", "page": 3, "zoom": 1.25, "anchor": [0.0, 412.5],
   "horizontal": false, "horizontal_scroll": false, "opened_at": 1762000000 }
 ]
}
```

| 字段 | 含义 |
| --- | --- |
| `ui.window_size` / `sidebar_width` | 窗口与侧栏尺寸（逻辑像素）；只在**已有设置文件**时用于恢复窗口大小 |
| `ui.pin_hover_enabled` | 顶栏 Pin 悬浮响应开关 |
| `ui.show_links` / `show_dest_points` / `show_annotations` | 引用显示样式（链接框 / 引用点 / 标注）的持久化值 |
| `ui.markdown_floats` | 文字浮窗是否默认按 Markdown 渲染（顶栏「Markdown」，默认 `false`；只影响显示，不改源文本/`.json`） |
| `ui.hover_preview_markdown` | 侧栏 hover 临时预览是否也按 Markdown 渲染（顶栏「hover MD」，默认 `false`；会触发公式/图片 owner 渲染） |
| `ui.allow_external_annotation_links` | 是否允许复制外部注释链接（`?` 帮助窗口，默认 `false`；开启后链接仍带文档加载 token，跨会话按页号/类型/创建时间校验或确认） |
| `ui.dark_mode` | 显式主题：`false=浅色`（默认）、`true=深色`；顶栏「样式」切换，不跟随系统 |
| `save.backup_in_place` | 原地保存前是否留一份 `.bak`（默认 `false`，文件菜单可切换） |
| `annotation_defaults` | 新注释的默认样式（颜色、高亮透明度、墨迹线宽） |
| `documents` | **每个文件一份**的阅读状态，同时充当"最近文件"（最多 12 条，按 `opened_at` 降序；文件菜单 →「最近打开」展示前 8 条） |
| `documents[].horizontal` / `documents[].horizontal_scroll` | 分别表示页面横排和横向滚动。旧记录缺少滚轮字段时继承旧的 `ui.horizontal_scroll`，下次写入时迁移。未记录的路径两项均为 `false` |
| `documents[].anchor` | ▲2026-11-01 **页面锚点**：视口左上角在内容空间的坐标 `[x, y]`（内容空间与缩放/排版一起保存，所以能回到原位置）；旧文件缺这个字段就只按页码恢复 |

规则：

* 位置：Linux `$XDG_CONFIG_HOME/pdf-reader/settings.json`（缺省 `~/.config/…`）、
 Windows `%APPDATA%\pdf-reader\settings.json`、macOS `~/Library/Application Support/…`；
* 缺字段用默认、未知字段忽略、数值夹取（透明度 0.1–1、线宽 0.5–8、缩放 0.1–10）；
* 损坏 → 改名 `settings.json.bad-<时间>`，用默认值继续；
* 写盘：临时文件 + rename；时机 = 样式/视图变化后的空闲帧、切换文档、关闭窗口；
* 回放/无窗口构造不读写设置（`settings_path = None`），测试不会碰用户配置。

## 7. 已知限制

* **未知字段**会触发整份存档保护。使用能识别这些字段的版本打开原文件，或另存新副本以保存当前编辑。
* `scale` 记录的是"显示比例"，未记录 `overscan`；改变 `DEFAULT_OVERSCAN` 后同一存档重建出的
 像素尺寸会有 ≤1.6 倍差异（待办：记录渲染比例快照）。
* 旧档迁移后 `scale = 1.0` 而 `body` 仍是当年的大窗口 → 预览会偏糊（不自动改用户窗口尺寸）。
* 文本 preview 与图片 preview 共用 `SavedCustom`（`scale` 对文字无意义，写 1.0）。
* 文字 preview 的 `image_id` 是**链接记录 id**，不是图片；`ImageStore`/`pd-img` 只处理
  `kind=image` 的记录，不会把文字 preview 当图片。

## 8. 将来的版本（还没做，先记着）

增加版本时，同步更新 `CURRENT_VERSION`、版本字段校验、序列化、迁移分支和往返测试。

| 候选 | 内容 | 触发条件 |
| --- | --- | --- |
| v7 | 记录 `overscan` 快照（或直接记录渲染比例），让预览的像素尺寸不受 `DEFAULT_OVERSCAN` 变化影响 | 真要改 `DEFAULT_OVERSCAN` 时 |
| v7 | `quality.source`：记录预览是"当时截的图"还是"后来重建的"，便于诊断 | 出现"预览看起来不对"的反馈时 |
| v7 | `body` 与 `scale` 的一致性策略（旧档迁移后 `body` 偏大导致预览偏糊） | 旧档数量多、被投诉糊时 |
