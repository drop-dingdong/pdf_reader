# 渲染与分块（现状）

> 这是本项目最容易出错的一块。改动前请读完 §3–§8；每节末尾都列出守它的测试。
> 设计约束与不变量见 [architecture.md](architecture.md)；历史原因在 git 历史里。

## 1. 三层比例

| 名称 | 含义 | 谁给 | 备注 |
| --- | --- | --- | --- |
| **显示比例** `placement.scale` | 内容空间像素 / point（`zoom`） | 布局 | 连续值，UI 缩放会小幅变动 |
| **渲染比例** `render.scale` | 位图实际使用的比例，= 所在波段的**上界** | `tiling::render_scale_for` | **离散**：与主视图同波段时完全相同 |
| `u` | `显示比例 / 渲染比例`，`(0, 1]` | 计算 | 只用于摆放与重采样（INV-7） |

```text
band_for(display, overscan)    = floor(ln(display) / ln(overscan))
render_scale_for_band(band, over) = over^(band + 1)     // 波段上界
render_scale_for(display, over)  = render_scale_for_band(band_for(display))
```

`DEFAULT_OVERSCAN = 1.6`；`render_scale_for(display, overscan ≤ 1.0)` 表示**关闭超采样**
（渲染比例 = 显示比例，仅供测试与新旧对比）。

推论（INV-4）：同一波段内任意缩放 → 同一个渲染比例 → **同一个 `RenderKey`** → 不重渲染、
也不取消在飞任务。100%→800% 依次经过 5 个波段：`1.6 / 2.56 / 4.096 / 6.554 / 10.486`。

## 2. `TileGrid`：一页一套网格

`pdfcore::tiling::TileGrid`（`crates/pdfcore/src/tiling.rs`）是**唯一的块几何来源**：

```rust
TileGrid::new_bounded(旋转后的页尺寸(point), 渲染比例, 纹理单边上限)
 → side      每边块数（2 的幂，level 5 封顶 = 32×32）
 → edges_x/edges_y 共享整数边界 edges[i] = round(i * total / side)
 → render_px()   整页渲染像素 = 最后一条边界
 → tile_px(col,row)       块在该页位图里的整数像素矩形
 → display_rect(页矩形, col,row, 显示比例, 渲染比例) → 块在内容空间的位置/尺寸（×u）
 → tile_page_rect(col,row, 页尺寸, 旋转)       → 块的 PDF 页面空间矩形
 → tiles_in_view(页矩形, 视口, 显示, 渲染)      → 视口覆盖的块范围
 → tiles_for_page_rect(页面矩形, 页尺寸, 旋转)    → 覆盖某页面矩形的块范围（预览用）
```

**分块判据是两条，任一成立就分**（`TilingPolicy::requires_tiling_bounded`）：

1. 渲染像素**面积** > 4 MP（性能/内存取舍）；
2. 渲染像素**单边** > 纹理上限（显卡硬约束，例如 16384）。**这条优先于策略** ——
  即使策略是 `Never`，单边超限也必须分（不然那张纹理根本创建不出来）。

要点：

* 边界 `round(i·total/side)` **共享**：相邻块 `x_i + w_i == x_{i+1}` 严格成立（f32 相等）；
* `side` 先由"再细分一级后块边长仍 ≥ `TARGET_TILE_PX = 512`"决定，再**保证块边长 ≤ 纹理上限**
 （必要时继续细分，最多 32×32）；
* 同一渲染比例下网格固定 ⇒ `(页, 渲染比例, 旋转, 块坐标)` 唯一确定一块区域（拱卫 `RenderKey`）。

守它的测试：`tiling::tests::*`（边界单调/覆盖整页、相邻块相接、视口探测==全量扫描、
`tiles_for_page_rect`==全量扫描、`render_px`==最后一条边界、越界块为空）。

## 3. 请求与键

```rust
RenderKey { page, scale_milli /*渲染比例×1000*/, rotation, tile: Option<TileSpec> }
RenderRequest { page, scale /*渲染比例*/, rotation, tile, region: Option<RenderRegion>,
        priority, cancel }
RenderRegion { page_rect: Rect /*PDF 页面空间*/, pixel_size: (u32, u32) }
```

* `scale_milli = round(scale × 1000)`，**不做 1/8 量化**（量化会让键里的比例 ≠ 真正渲染的比例，
 预览重建网格时会差几像素）；
* `tile = None` 表示整页（`region = None`，尺寸由后端推导）；`tile = Some` 用
 `RenderRequest::tiled(..., region)`，**region 必填**；
* `region.pixel_size` 必须等于 `TileGrid::tile_px` 的尺寸；`region.page_rect` 必须等于
 `TileGrid::tile_page_rect`。

## 4. 后端渲染路径（`backend-pdfium/src/raster.rs`）

**注释渲染（INV-14）**：`PdfRenderConfig` 默认会带上 `FPDF_ANNOT` 把注释烤进位图；我们**默认关闭**
（`PdfiumBackend::new()`），注释只由应用叠层绘制。原因：写回的 PDF 里已经有注释，烤进来会与叠加层双份；
而且删掉注释后位图里还会留着。只有验证写回外观的测试用 `with_annotations(true)` 显式打开。
副作用：页面位图里永远没有注释，所有注释（自有 + 外部）都由应用叠加层绘制。

**PDF 高亮（INV-76）** 由 [highlight.rs](../crates/app/src/app/highlight.rs) 负责。使用桌面 OpenGL 3.3+ 或 OpenGL ES 3.0+。
每帧沿用页面旋转和缩放换算，将矩形裁到纸面及画布。所有可见高亮合并为一个 egui_glow 回调，在其余 PDF 注释之前绘制。
每矩形上传 20 字节，含 4 个屏幕逻辑坐标和预乘 RGBA8。顶点着色器使用真实视口和像素密度换算坐标，片元着色器按像素覆盖率处理边缘。
颜色混合因子为 `DST_COLOR` 和 `ONE_MINUS_SRC_ALPHA`，目标 alpha 保持不变。egui_glow 在回调结束后恢复普通绘制状态。
无整页中间纹理或像素读回。窗口创建时初始化，切换文档复用，退出时释放。无 GL、版本不足或着色器初始化失败时，
统一用普通填充矩形，alpha 上限为 179/255。该限制只在显示时应用。选区和搜索使用独立绘制逻辑。

**旋转契约（INV-12）**：`RenderRequest.rotation` 是"页面自带 `/Rotate` ⊕ 用户旋转"的**最终**旋转，
`pdfcore` 的布局、网格、摆放都假设后端产出的位图方向**恰好**等于它。
PDFium 的 `FPDF_RenderPageBitmap` 会自己应用页面的 intrinsic `/Rotate`，
因此适配层必须先减掉它，只把差值交给 `.rotate()`：

```rust
let extra = request.rotation.compose(geometry.rotation.inverse());
```

漏掉这一步的后果是旋转被应用两次：`/Rotate 90` 的页显示成 180°，且位图按 90° 算、内容按 180° 画 → 被压扁
。

```text
整页在渲染比例下的像素 page_px = round(旋转后页尺寸 × 渲染比例)  // 与 render_px 同一表达式
page_rect --Rotation::map_point--> 显示坐标 --×渲染比例--> 设备像素 → 取整得到 (left, top, size)
set_fixed_size(page_px) + set_origin(-left, -top) + rotate(rotation) → 只渲染该区域
```

**三条硬校验**（不符返回 `CoreError::Internal`，绝不静默拉伸）：

1. 映射后的 `left/top/w/h` 必须落在整像素上（容差 0.01px）；
2. `size == region.pixel_size`；
3. 区域必须在页内、块必须落在整页位图内。

真实 PDF 断言：`backend-pdfium/tests/real_pdf.rs::tiles_match_the_crop_of_the_whole_page_render`
（612×792 边界整数 / 610×790 边界要取整 / `/Rotate 90°`），以及
`wrong_expected_tile_size_is_rejected_not_stretched`。

## 5. 会话侧（`pdfcore/src/session.rs`）

| 方法 | 用途 |
| --- | --- |
| `request_page(page, priority)` | 分块 → 只提交**视口覆盖的块**；否则整页 |
| `request_tiles` | 每个块带 `RenderRegion`（页面矩形 + 期望尺寸），按 `RenderKey` 去重 |
| `request_region(page, page_rect, 渲染比例)` | 按指定比例请求预览截图，与主视图共享同键瓦片，允许请求视口外的页 |
| `region_tiles(...)` | 该区域全部就绪 → `Some(块列表)`；缺一块 → `None`（调用方继续等） |
| `tiles_for(page)` / `image_for(page)` | 当前波段的已缓存块 / 整页图（分块时 `image_for` 返回 `None`） |
| `tile_grid(page)` / `render_scale(page)` | UI 与核心**共用**同一套网格与比例 |
| `visible_tiles(page)` | 视口覆盖的块范围 `(col0,row0,col1,row1)` |
| `begin_preview_frame` | 开始收集本帧的预览请求。一次性区域请求可省略 |
| `submit_visible` | 汇总可见页、相邻页预取和预览需求，按任务号批量取消离屏且不再需要的块 |

`session/render_tasks.rs` 按完整渲染键管理任务。同一波段缩放可以复用在途任务。
切换波段时保留仍供预览或开场底图使用的任务。预取变为可见时直接提升队列优先级。
从高到低依次为 `Interactive`、`Visible`、`Preview`、`Prefetch`、`Background`，同级按原提交顺序执行。

`pending_renders()` 包括排队、执行以及已完成尚未取回的结果。每次 `pump` 最多处理 64 条，
仅接收与当前任务号和键匹配的结果。连续需要的键首次失败后再试一次，再失败就报告错误并暂停。
该键不再需要后重新请求、显式跳转到该页或切换波段均可恢复尝试。取消不计入失败。

## 6. 摆放（UI 侧）

```rust
// app/view.rs
let content = grid.display_rect(placement.rect, col, row, 显示比例, 渲染比例); // ×u
let view  = content.translate(scroll);                    // 减滚动
let screen = canvas.min + view;
```

即 `x = 页.x + 块像素_x · u`、`w = 块像素_w · u`（INV-7）。`u == 1`（渲染比例 = 显示比例）
时退化为"像素偏移直接相加"——那是历史不变量 的特例，**不是**通用规则。

守它的测试：`view::tests::tile_view_rect_uses_the_display_to_render_ratio`、
`tile_placement_agrees_with_layout_coordinates`（块摆放与布局换算重合，选区/高亮才不会错位）。

## 7. 缓存与保留

### 7.1 CPU 位图层（`LruCache`，`RenderCache` 的默认实现）

* 512 MiB 上限（`PDF_READER_BITMAP_BUDGET_MB` 可覆盖，0 = 不限制），按字节 LRU；
 **不按波段裁剪**——没超限就一直留着（缩回旧波段可秒回）。
* 单张超限时保留最后一张（避免"存进去立刻被丢"的抖动）。

### 7.1.1 颜色通道顺序（易错点）

PDFium 写入 `PdfBitmapFormat::BGRA` 位图的字节序，取决于 `PdfRenderConfig` 的
`reverse_byte_order` 标志：**pdfium-render 默认把它打开**（`FPDF_REVERSE_BYTE_ORDER`），
此时写出来的是 **RGBA**。我们按 `PixelFormat::Bgra8` 声明并在 `view::color_image` 里交换
R/B，所以适配层必须**显式** `set_reverse_byte_order(false)`。

踩过的坑：漏了这一行 → 红蓝对调（黄色页显示成青色、蓝色字显示成红色），而灰度样本完全看不出来。
现在由 `real_pdf::yellow_page_stays_yellow_in_bgra_bytes` 钉住：整页黄色的样本，
在 Bgra8 字节里必须是 `(B=0,G=255,R=255,A=255)`。

### 7.2 GPU 纹理层（`app::view::KeyedStore`）

**一个纯函数决定"该有哪些"，另一段代码只负责对账**：

```
每帧：
 desired = textures.retain_for_view(facts, 几何字节)  // plan_textures 计算后裁剪
 for key in desired.upload: 位图已到就上传             // 每帧最多 40 张，拖动中暂停
```

| 类 | 内容 | 超预算 | 会不会上传 |
| --- | --- | --- | --- |
| **A 必须** | 当前波段的可见内容（分块时只算可见范围的块） | **不淘汰**（软上限，只报告） | **会**（缺了就永远糊着） |
| **B 底料** | `facts.whole_pages` 声明的整页图（含开场底料） | 按字节留，底料优先 | 会（位图存在时） |
| **C 旧内容** | 每页"现有键里最近一个旧波段" | 先让位（类内 LRU） | **不会**（只保留） |

三条硬规则：

1. **上传集合 ⊆ 保留集合** —— `upload` 就是 `keep` 里"现在没有"的那些，由构造保证；
  不会再有"传上去 → 下一帧被裁 → 再传"的循环。
2. **预算在 `desired` 里一次算完**，且**按几何算字节**（整页 = 渲染像素 × 4，块 = 该比例下
  网格的块像素 × 4）—— 决策与"纹理现在有没有"无关，不会抖动。
3. **每次都要有 A**：超预算时 `upload` 只保留 A 类。漏掉这条会让"当前视口"永远传不上去，
  画面停在糊的旧图上（实测踩过，断言⑥抓到）。

同一渲染键按 A、B、C 的顺序只计入第一类。预取页的整页图参与 B 类预算。
当前可见内容恰好用完预算时不报超限。页面离开视口后，即使相邻页纹理仍在，也清除旧的绘制决策和等待计时。

页面纹理预算默认 **256 MiB**，可用 `PDF_READER_TEXTURE_BUDGET_MB` 覆盖，0 表示关闭字节限制。
`TEXTURE_CAPACITY = 128` 是常规条目上限。两项限制都在上传前计算，先给 A 预留全部位置。
若可见内容需要 144 块，就允许它们分帧传完，视口缩小后按新需求收回。
统计范围只含应用持有的页面纹理，按宽 × 高 × 4 估算。CPU 位图、浮窗快照、内部图片、字体和驱动开销另计。

## 8. 画法决策（`app/view.rs::plan_page`）

每页每帧先算一组输入，再决定"这一帧画什么"：

```rust
DrawInput { tiled, has_whole_current, ready, total, preview, waited_ms }
PageDraw = Whole | Stretch(scale) | TilePreview(scale) | Tiles | Blank
```

判据顺序（**顺序即语义**）：

| # | 条件 | 结果 |
| --- | --- | --- |
| 1 | 当前波段的整页纹理在 | `Whole` |
| 2 | 该页当前不分块 | 有整页旧图 → `Stretch`；只有旧块 → `TilePreview`；都没有 → `Blank` |
| 3 | **该页在本波段上一帧已经是 `Tiles`** | `Tiles`（缺的块由底料补，已清晰的部分保持清晰） |
| 4 | `total > 0 && ready >= total` | `Tiles`（可见范围一块不缺才进门） |
| 5 | `ready > 0` 且 `waited_ms >= READY_TIMEOUT_MS(400)` | `Tiles`（**兜底**：某块渲染失败时不永远停在糊图） |
| 6 | 有旧内容 | `Stretch` / `TilePreview` |
| 7 | 都没有 | `Tiles`（首次打开，白不可避免） |

第 3 条解决的是"波段内滚动"：新露出的块没就绪时，若退回预览层，
**整页**会短暂变糊（实测 40–100ms）；粘性规则让页面留在 `Tiles`，
缺失处由底料补上 —— 即"已清晰的部分保持清晰，新块先给低分辨率"。
波段一变，上一帧的波段号不等于当前波段号，粘性自然失效，仍走第 4/5 条的进门门槛
。

配套三个纯函数：

| 函数 | 规则 |
| --- | --- |
| `ready_tiles_in_view` | 与绘制循环**同一段** `grid.contains` 枚举，数出 `ready/total`（否则会"永远差一块"） |
| `preview_source` | 整屏预览取谁：缩小方向优先整页图（旧块只覆盖缩之前那一片）；放大方向取更接近目标的；等距优先整页图 |
| `underlay_source` | **覆盖优先**：有整页图就用整页图，否则旧块（打底用，必须能盖满） |
| `needs_underlay` | `Stretch`/`TilePreview` 总是要底料；`Tiles` 只在 `ready < total` 时要 |

绘制顺序（每页）：**纸张 → 底料 → 主图层（预览或当前波段的块）**。
缺块处露出底料（糊的旧图），**不补白**。

> 关键约束（INV-8）：降级/预览一律在**整页层面**，绝不"缺哪块就用旧块补哪块"——
> 那种做法会让相邻块各持一个比例，接缝变成几何错位。
> 底料是一张整页图（单一比例、单一映射），与块都对齐到同一页面矩形，因此只有**清晰度差**。

守它的测试：`view::tests::plan_page_*`（含"17/18 不翻页、18/18 才翻页"）、
`preview_source_prefers_coverage_when_zooming_out`、
`preview_layers_always_need_an_underlay`、
`zooming_out_keeps_a_whole_page_preview_even_after_bitmaps_are_evicted`（真实会话 + 清空位图缓存）。

## 8.5 纹理单边上限

`max_texture_side` 从 egui/后端传进 `DocumentSession`（`set_max_texture_side`），导致两个行为：

| 位置 | 行为 |
| --- | --- |
| 分块判据 | 单边超限 → 强制分块（见 §2） |
| 预览图重建 | 记录的分辨率若让区域超过上限，按 1.6 步长**降档**（`view::preview_render_scale`，最多降 4 档） |

## 8.6 开场底料

打开文档或首次进入某页时，若该页**一张整页图都没有**，会话会额外请求一张低分辨率整页图：

```
scale = min(1.6, sqrt(1.5 MP / 页面面积), 纹理上限 / 最长边)
```

| 页 | 取到的比例 | 尺寸 | 体积 |
| --- | --- | --- | --- |
| A4 | 1.6（= 波段 0，复用同一张） | 952×1347 | 1.28 MP / 5 MB |
| A0 | 0.43（按面积反算） | ~1030×1450 | 1.5 MP / 6 MB |
| 条幅 100×15000pt | 1.0（面积够小，但单边也要 ≤ 上限） | 100×15000 | 1.5 MP / 6 MB |

它只当底料：比例不等于任何波段，因此 `has_whole_current` 永远不认它（不会被误当成"这档已经清楚"），
第④条断言也不会被绕过。请求记在独立的 `thumbnail_jobs` 里，**不会被"波段过时"的取消清掉**。
作用：从 800% 起步、或跳到没去过的页再往回缩时，页面**不会露白**（验证见 `testing.md` 的断言⑤）。

## 9. 预览图（截图）的重建

见 [`persistence.md`](persistence.md) §4：按存档里记录的 **`scale`（截图时的显示比例）**
→ 吸到波段 → `request_region` / `region_tiles` → `compose_region_snapshot` 在**渲染像素**里
1:1 拼图。输出尺寸 = 区域 × 渲染比例，**与当前缩放无关**。

[`SnapshotCache`](../crates/app/src/app/snapshots.rs) 缓存拼合后的纹理。可重建的截图进入闲置队列后，超出 16 MiB 或 8 张时先释放最早闲置的图片。正在显示或悬停的来源不进队列。独立截图只由浮窗持有。无法按页面区域重建的手动图片预览在会话记录中保留原图。Markdown 的内部图片按需生成 PNG，由已有加载器管理其显示纹理。见[测量结果](architecture-review.md#图片浮窗纹理)。

## 10. 已知限制

* `TileGrid` 的层级最大 32×32；超大页在高倍下块边长会小于 512px（可接受）。
* 预览重建用 `scale_milli/1000` 近似旧渲染比例重建网格：理论误差 < 0.1%，块数在极端页码尺寸下
 可能差一级；旧块预览对越界块直接跳过（不用错误矩形贴图）。
* `tiles_for(page)` 遍历整个网格的缓存查询（≤1024 次），每帧每页一次。
* 整页位图的渲染像素面积永远 < 4 MP（否则走分块），因此单张整页位图 ≤ 16 MB。
* **极端长宽比**（如 100×15000pt 的条幅页）会按"最长边"决定网格层级，于是被切成很多
 极窄的块（实测 32×32 = 1024 块，可见范围一次 64 块）。正确但目前浪费；要改需要**非正方网格**
 （每轴独立层级），暂列待办。
