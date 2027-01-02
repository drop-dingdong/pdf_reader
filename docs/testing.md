# 测试与验收

> 分工（见 [agent.md](../agent.md)）：**逻辑层必须自动化**；依赖真实窗口/GPU/人工观察的项
> 交给用户验收，并写清“看什么、怎么看”。

## 1. 命令

```bash
./scripts/check.sh           # 完整检查，含真实读写、回放、结构基线、脚本编码和文档链接
cargo test --workspace       # 局部开发，依赖未就绪时部分用例会直接返回
cargo test -p pdfcore         # 核心：几何/布局/分块/波段/调度/缓存/会话
cargo test -p app           # UI 纯逻辑 + 存档 + 设置 + 联调
cargo test -p backend-pdfium      # 真实后端（缺动态库时静默跳过，见 §4）
cargo test -p pdfcore --lib tiling   # 单模块
```

发布前使用 `./scripts/check.sh`。准备好 Python 3、离线 Cargo 依赖和 PDFium 即可，无需先手动构建。
[发布检查](../scripts/release_checks.py)从 Cargo 构建消息获取实际可执行文件，支持自定义 `CARGO_TARGET_DIR`。
如已设置 `PDF_READER_WRITEBACK_EXE` 且指向其他程序，先取消这个变量。只跑某组保存测试时仍可自行指定绝对路径。

完整检查先运行 `app --selftest`，再将同一个程序作为写回子进程传给工作区测试。每次使用独立临时目录收集以下结果，缺少任一结果都失败。

- 后端打开两页 PDF，核对尺寸、提取文字并读取字符框。
- 保存测试模拟一条正文漏写，核对回滚，再用真实子进程重试，重开后逐条验证正文和对象号。
- 整组回放逐项验证无违规、实际绘制和动作稳定。完成列表必须与 `scripts/replay` 中的脚本一一对应，忽略样本的配套数据文件。

随后在临时目录生成样本并用命令行逐项比较 `perf/baseline` 的结构基线。当前有 19 个脚本，其中 10 个要求结构基线。
新增脚本时同步更新 [CASES](../crates/app/tests/replay_scripts.rs)，新增必备基线时将名称加入 `release_checks.py` 的 `REQUIRED`。
脚本故障测试可单独运行 `python3 -B scripts/test_release_checks.py`。

可选跨引擎检查需要 PyMuPDF 和 Poppler 的 `pdftoppm`。运行 `cargo build -p app` 后执行
`python3 scripts/check-annotation-appearance.py target/debug/app`。它分别渲染增量和全量写回的六档不透明度样本（含 0%、20%、50%、99.7%、99.9%、100%），
检查语法、线宽、位置与覆盖量，验证旧外观修复、重复执行、外部注释和覆盖保护，并对比 Okular 样本与本程序写回的同样式高亮。

Linux 可选离屏基准见[高亮显示的一致性与绘制成本](highlight-blending.md)。独立运行 `cargo run --release -p app --example highlight_blending`，先检查像素，再输出各场景的计时结果。

实际应用着色器可以在支持 EGL 的 Linux 机器上用 `cargo test -p app --lib highlight_gl_pixels -- --ignored --nocapture` 验证。
该测试读取 GL 像素，检查 150% 像素密度、视口偏移、裁剪、半像素边缘、黑字、彩底、重叠和回调后的普通绘制。
默认测试另行验证降级路径，并用临时副本核对[彩色文字样本](../test_samples/highlight-colors.pdf)的 24 条高亮和保存重开。
第一页外部列用 PyMuPDF 生成，显式设置 `/CA 1`，后两列由本程序增量写回。第二页保留可选文字，不含预置注释。

## 2. 分层

| 层 | 位置 | 守什么 |
| --- | --- | --- |
| `pdfcore` 单元 | `crates/pdfcore/src/**/tests` | 坐标/旋转往返、布局/锚点、`TileGrid`、波段、LRU、调度器、文本/搜索 |
| `pdfcore` 装配/运行期 | `crates/pdfcore/tests/{assemble,runtime}.rs` | 命令/事件链、同波段零重渲染、取消、真实调度线程与缓存 |
| 后端单元 | `crates/backend-pdfium/src/**/tests` | 旋转映射、设备矩形整像素/越界校验、xref/patch 解析 |
| 真实 PDF | `crates/backend-pdfium/tests/*.rs` | 页几何/`/Rotate`、密码、文本盒、**块渲染 == 整页裁剪**、写回/读回、注释元数据、整理副本 |
| UI 纯逻辑 | `crates/app/src/view.rs` 测试 | `plan_page` 判据、可见块、预览/底料选择、拼合、`KeyedStore`、浮窗几何、摘要格式 |
| 存档/设置 | `crates/app/src/{persist,settings}.rs` 测试 | `.pdf.json` 往返与迁移、`settings.json` 往返/坏文件/夹取 |
| 历史/编辑 | `crates/app/src/{history,app}.rs` 测试 | 撤销/重做、保存点脏位、注释编辑、模式记忆、对象号 reconcile |
| UI 联调 | `crates/app/tests/*.rs` | 真实 `DocumentSession` + `view`、注释往返、replay 脚本、CLI 写回 |
| 回放 | `crates/app/src/app/replay.rs` + `scripts/replay/` | 驱动真实 `App::ui`，逐帧检查绘制输出 |

测试数量以 `cargo test` 输出为准。应用单测中会打开真实文档或访问原生 PDFium 接口的用例，必须在创建会话前取得
`crate::pdfium_test_lock()` 并持有到会话释放。原生注释接口不受 pdfium-render 的全局锁保护。

## 3. 基础设施

- `pdfcore::testkit`：`MemoryBackend`/`MemoryRaster`/`MemoryTextLayer`/`ImmediateScheduler`/`MemoryCache`
 等替身；`MemoryRaster` 执行与真实后端相同的尺寸/块矩形校验。
- 真实 PDF 夹具在 `crates/backend-pdfium/tests/common/mod.rs` 现场生成（含 `/Rotate 90`、
 大纲/链接、多页），仓库里没有二进制夹具。
- 回放样本：`app::replay::samples` + `scripts/replay/*.json`；错误样本不留在仓库。

## 4. PDFium 缺失

完整检查缺库时直接失败。运行 `./scripts/fetch-pdfium.sh` 或将 `PDFIUM_PATH` 指向本机库文件或目录，再用
`cargo run -p app -- --selftest` 单独确认加载。直接运行 `cargo test` 时，缺库或未设置写回程序会使部分测试提前返回。
`PDF_READER_REQUIRE_PDFIUM=1 cargo test -p backend-pdfium --test smoke` 可以要求后端冒烟测试必须加载库。

## 5. 回放器（`--replay`）

```bash
work="$(mktemp -d)"
cp scripts/replay/tiling_800.json "$work/"
cargo run -p app -- --samples "$work"
cargo run -p app -- --replay "$work/tiling_800.json" --out "$work/run.jsonl"
cargo run -p app -- --replay "$work/tiling_800.json" --timing
```

- 确定性来自 `Clock::manual()`（每帧推进 20ms）+ 诊断缓冲；动作“稳定”= 连续 3 帧无在飞渲染、
 不在预览窗口、纹理/画法签名不变。
- 断言（5 条）：已清晰区域不变白；一次波段切换只翻一次；预览尺寸 == 区域 × 分辨率；
 可见区域不露白；不提前切瓦片。
- 输出 JSONL：`frames/settled/cpu_ms/upload_bytes/textures/violations/notes/previews/diag`；
 退出码 `0` 通过、`1` 违规、`2` 脚本/打开失败。
- 测不到：真实 GPU 上传/显存、字体、DPI、浮窗/侧栏/编辑等交互。

性能基线：`--timing --record perf/<脚本>.json`，之后 `--compare`；结构指标（提交数、纹理峰值、
预览尺寸、上传字节 ±10%）作门禁，时序只做同机前后对比。仅提交 `perf/baseline/` 下的结构基线。
提交数精确匹配，重复帧复用预取任务，提升优先级不增加计数。

## 6. 人工验收清单（当前）

> 准备：`scripts/fetch-pdfium.sh`；`cargo run -p app -- <文件.pdf>`；
> 需要日志加 `PDF_READER_DIAGNOSE=1`（见 [diagnostics.md](diagnostics.md)）。

### 6.1 基础与渲染

| # | 操作 | 预期 |
| --- | --- | --- |
| 1 | 打开 / 拖入 PDF（含空状态拖入） | 显示第一页；页数/缩放正确 |
| 2 | 滚动、翻页、缩放、旋转、横向布局/横向滚动 | 跟手；新页不卡；750% 以上无错位/重影 |
| 3 | 跨波段连续缩放后停止 | 接缝不错开；波段内换比例不重新渲染（日志无新 `[瓦片]`） |
| 4 | 800% 拖动 | 新区域先糊后清晰；不露白；已清晰区域不退回白 |
| 4a | 在多页 PDF 依次切换 100%、400%、800%，拖动、翻页、返回首页并缩回 100% | 停止操作后各页恢复清晰，静止时不重复闪白或反复变糊 |
| 4b | 打开一份带图片预览的测试文档，打开引用该图的 Markdown 浮窗。关闭并重新打开浮窗，再切换到另一份 PDF，最后切回并重新打开浮窗 | 图像可重新加载，切换后旧文档的页面和浮窗消失，切回后引用仍显示正确图片 |
| 4c | 打开 `many_120p.pdf`，快速跳到第 1、60、120、1 页，连续缩放至 100%、120%、150%、400%、800%，拖动后缩回 100% | 停下后显示正确页面且恢复清晰，无持续空白、残留错块或取消报错 |
| 4d | 独立打开 `preview.pdf`，从侧栏反复打开、关闭“回放预览”，期间缩放和滚动。切换到 `a4_3p.pdf` 再切回，重新打开预览，高倍缩放时退出 | 预览最终完整，切换后旧浮窗和图片消失，切回仍可加载。退出允许等待当前 PDFium 调用结束，无持续卡死 |
| 5 | 加密 PDF | 密码框；输错不崩溃 |
| 6 | 全屏 / 恢复 | 顶栏内容一致；指针靠近顶部才出现 |

### 6.2 阅读与预览

| # | 操作 | 预期 |
| --- | --- | --- |
| 7 | 拖选复制、双击选词、搜索、大纲/链接跳转 | 高亮/居中对齐/命中计数正确 |
| 8 | 悬停带落点链接、点击固定、滚动经过 | 悬停出预览；滚动/画墨迹时不弹；固定浮窗可置顶/拖动/缩放/关闭 |
| 9 | 文字/图片 preview、截图 Enter/Esc、Pin 状态 | 保存题目/正文；截图浮窗自包含；Pin 不因翻页/缩放退出 |
| 10 | 改浮窗尺寸后重开侧栏 | 尺寸保持（来自 `.pdf.json`） |
| 10a | 顶栏「Markdown」开/关，打开文字 preview/注释浮窗 | 开关立即改变所有文字浮窗；图片浮窗不变；重启后开关保持 |
| 10b | Markdown 长文/短文滚动、拖滚动条、标题栏拖动、右下角缩放 | 正文滚动不带动 PDF；短内容的横向滚动条也在浮窗底部；标题栏可拖；滚动条不压缩放手柄；滚轮在浮窗上只滚浮窗 |
| 10c | Markdown 链接、标题栏 ✎、双击正文、外部链接 | ✎ 稳定打开正式编辑窗口（可调整大小、可滚动）；正文仍可双击选词；外部链接只在状态栏提示、不打开浏览器；保存后显示更新且浮窗尺寸不变 |
| 10d | 在浮窗里键入三列表格 `\|a\|b\|c\|` | 表格从左开始、落在浮窗内；简单表格不出现内部横向滚动；改浮窗大小后重新排版 |
| 10e | 键入行内 `$x^2$`（行首/行中）、高分式、块级 `$$\frac{1}{2}$$`、矩阵/积分；`WINIT_X11_SCALE_FACTOR=2` | 公式以 SVG 光栅化显示；高 DPI 不糊；行首/行中行高一致；公式前后文本基线在已知限制内；块级居中 |
| 10f | 键入错误公式 `$\frac{1}{$`、`$\text{中文}$`、`$$\n\n~，\n1~\n$$` | 回退为原文文本，不崩溃；状态栏提示原因，其他消息可顶替；`$$` 块内空行不应被误判为删除线；修正后重新渲染 |
| 10g | 长正文点 ✎ 编辑、拉大/拉小窗口、滚动、关闭再打开另一段文本 | 编辑区填满窗口、按钮固定在底部；单行不出现无谓滚动条；不同文本不继承上次滚动位置；取消不改内容；保存后一条撤销 |
| 10i | 正文改动未提交时关闭浮窗或切换文件 | 显示「提交并继续 / 放弃修改 / 取消」。取消留在编辑器，提交后关闭浮窗不会自动写盘 |
| 10i1 | 新建文字预览并输入标题和正文，拖入 B.pdf，按 Esc。再拖入 B.pdf，点「提交并继续」「保存并继续」，重新打开原文件 | 第一次保留输入，第二次切换到 B。重新打开原文件时标题和正文完整，只有一条新预览 |
| 10i2 | 新建便签并输入正文，按 Ctrl+S，再关闭主窗口，点「取消」。继续输入后点「添加」，按 Ctrl+Z | 快捷键不写盘，取消关闭后原文仍在。添加后撤销一次便签消失 |
| 10i3 | 新建图片预览并输入题目，在点击截图前关闭主窗口。选「继续编辑」，再次关闭主窗口并选「放弃修改」 | 题目仍可编辑。放弃后没有新增空图片，文档中其他未保存的改动仍会触发保存确认 |
| 10h | 顶栏「?」Markdown/数学帮助 | 显示 Markdown 与数学语法/支持/限制/当前后端；错误信息与帮助描述一致 |
| 10j | 两个 Markdown 浮窗都写 `## 标题 {#my-id}` + `[跳转](#my-id)` | 各自在当前浮窗内滚动到自己的标题，互不串；不打开浏览器 |
| 10k | 双击正文中段/底部打开编辑器 | 纯文本光标落在点击处附近；Markdown 大致滚到对应区域；✎ 从开头打开 |
| 10m | 两个可滚动 Markdown 浮窗重叠，指针在重叠区滚动 | 只有 z 轴最高的浮窗滚动，下层不动 |
| 10n | 悬浮图片 preview 后点击临时预览（或点侧栏条目）固定，再点 @ | 临时预览能固定为浮窗；@ 复制引用，粘贴到注释正文后 Markdown 显示图片；关闭文字浮窗后不再触发渲染 |
| 10o | 引用点标记右键、正文编辑窗口「插入内部图片」、导出摘要 | 右键/列表都能插入引用；导出后的 Markdown 中图片为 base64，内部 `.pdf.json` 仍保留 `pd-img` |
| 10p | 顶栏「hover MD」开/关，重新启动后检查 | 开启时侧栏文字临时预览渲染 Markdown/数学/图片；关闭时纯文本缩略；开关状态持久化 |
| 10q | 修改 Markdown 正文、切换 Markdown 开关、重开 PDF | 预处理缓存随源文本失效；公式/图片引用仍正常；缓存不跨浮窗串用 |
| 10s | 启动空状态直接拖入 PDF（Windows/Linux X11） | 立即打开，不需要命令行/最近打开 |
| 10t | 打开正文为空的注释/自定义 preview 浮窗 | 标题栏 ✎ 可见；双击正文能打开编辑器 |
| 10u | 打开 `scripts/replay/sample/error/annotation_pos_error.pdf` | 注释与页面文字对齐；移动/写回后重开仍对齐 |
| 10v | 空正文浮窗在 Markdown 开/关下双击 | 两种模式都能打开正文编辑器 |
| 10w | Linux Wayland 拖入 PDF；观察终端 `[drag]` | winit 0.30 Wayland 不投递；`env -u WAYLAND_DISPLAY` 走 X11 后应打印路径并打开 |
| 10x | 主视图/输入框聚焦时按 `Ctrl+S` | 触发保存；正文编辑器草稿时提示 `Ctrl+Enter` |
| 10r | `./scripts/build.sh --backend ratex` 后运行；再用 `PDF_READER_MATH_BACKEND=svg` 对照 | 分式/上下标/矩阵/化学式按 RaTeX 渲染；`\text{中文}` 在系统有 CJK 字体或设 `RATEX_UNICODE_FONT` 时正常，缺字体时回退原文而不拉伸；`--backend latex-svg/latex-png` 默认后端正确 |

### 6.3 注释

| # | 操作 | 预期 |
| --- | --- | --- |
| 11 | 高亮/下划线/删除线拖选；墨迹拖画；便签点击输入 | 几何正确；可撤销/重做 |
| 12 | 点注释看浮窗、双击正文编辑、失焦提交 | 正文写入 `/Contents`；作者/时间显示本地时区 |
| 13 | 右键改颜色/不透明度/线宽；Ctrl/右键移动墨迹 | 生效且一条撤销；外部墨迹拒绝移动并提示 |
| 14 | 便签/标记/墨迹模式来回切换 + Esc | 不高亮无关阅读模式；Esc 回到最初阅读模式 |
| 14a | 从「选字」依次切换高亮、墨迹、便签。按 Ctrl+F，按一次 Esc，再按一次 Esc | 第一次只关闭搜索栏，便签仍可选点。第二次退出便签并恢复「选字」 |
| 14b | 用测试副本，进入墨迹模式。画到一半按 Esc 再松手。正常画一笔，按 Esc 退出墨迹，Ctrl+S 保存。按住 Ctrl 拖动这笔墨迹，按 Esc 再松手。再次移动并松手，按 Ctrl+Z、Ctrl+Shift+Z | 取消半笔后仍可继续画。取消移动后墨迹在原位，文件名无星号。完成移动后有星号，撤销一次回原位并去掉星号，重做后位置和星号一起恢复 |
| 14c | 在测试副本上保留一笔未保存的墨迹。新建便签，输入文字，按 Ctrl+S，随后点「添加」 | 按快捷键后文字仍在，文档未保存。点「添加」后只新增一条便签，原有墨迹保留 |
| 15 | 侧栏按页/最近修改、搜索正文/作者、筛选、页头折叠 | 列表与画布一致；外部/自有/内联标记正确 |
| 15a | 两个注释浮窗重叠，把高浮窗标题栏的 ✎/✕ 压在低浮窗正文上，点击/双击 ✎ | 打开高浮窗编辑器；拖动/关闭也只作用于高浮窗 |
| 15b | 放大一条很大的注释，使其延伸到侧栏/顶栏；hover 那块不可见区域后按 `Delete` | 不高亮浮窗、不删除注释；指针离开画布即清空悬停目标 |
| 15c | 两个浮窗重叠：在上浮窗的 Markdown 正文上拖动；再在图片浮窗正文上拖动 | 前者不带动下层浮窗、不拖动 PDF；后者正常移动图片浮窗 |
| 15d | 在文字浮窗正文写一个指向 `pd-float://annotation/<页>/<id>` 的 Markdown 链接；点标题栏 ↗ 复制链接、→ 跳到来源；再改成不存在/歧义的 id | 点击链接打开或置顶目标浮窗并短暂高亮；↗ 复制、→ 跳转；断链/歧义只在状态栏提示，不崩溃 |
| 15e | 文字/图片 preview 各建一条，标题栏 ↗ 复制；关闭/重开 PDF 后点击链接；删除 preview、撤销删除 | 文字/图片都按稳定记录 id 打开；删除后断链，撤销后恢复同一记录 id；旧写法 `preview/<页>/<id>` 仍可用 |
| 15f | 注释链接复制后改颜色/不透明度/线宽、移动墨迹、改正文；保存重开 | 注释 id 不变，链接仍打开同一条；删除后新注释不得复用旧 id |
| 15g | 在 `?` 中关闭/开启“允许跨会话外部注释链接”，复制外部注释链接；重开 PDF 后点击 | 关闭时没有复制入口，token 不匹配断链；开启后同会话可用，跨会话按页号/类型/创建时间校验或弹确认框 |
| 15h | 两张浮窗重叠，把正文编辑器窗口压在浮窗上，点击窗口覆盖处 | 浮窗不置顶、不触发标题栏按钮/拖动；关闭窗口后浮窗交互恢复 |
| 15i | preview/注释行只显示 `⋯`，点它和右键 | 同一个菜单出现；复制链接/跳转/编辑/删除/复制图片引用都只作用于该行 |
| 15j | 打开 preview a、b 两个浮窗，删除 a | 只关闭 a 的浮窗，b 的浮窗保留并仍对应 b；撤销删除后 a 不自动恢复浮窗 |
| 15j1 | 用测试副本依次建文字预览 A、B、C，正文为 A0、B0、C0。用 B 浮窗的铅笔改为 B1，保留编辑器，点侧栏 A 的 ⋯ 删除 A，再在编辑器点「保存」 | B 为 B1，C 为 C0。撤销一次 B 回到 B0，再撤销一次恢复 A。重做两次，Ctrl+S 后关闭并重开，列表只剩 B、C，正文为 B1、C0 |
| 15j2 | 独立测试。新建文字预览，修改正文后先不提交。点该条目 ⋯ 尝试删除，再点正文窗口 ×，在确认框中点「取消」 | 删除被阻止并显示提示，取消关闭后修改仍在。点正文「保存」后可删除，撤销一次恢复该条目，重新点开能看到修改后的正文 |
| 15j3 | 新样本中打开 alpha、beta 正文浮窗和一张截图，调整大小、位置并重叠。修改 beta，Ctrl+Enter 提交，再 Ctrl+S。再次点击 beta，修改后再保存，最后另存并切换副本 | 两次原地保存后窗口都在原位，层次不因保存改变。点 beta 只置顶已有窗口，内容更新。切到副本后窗口关闭，重新打开 beta 能看到最后一次修改 |
| 15j4 | 独立样本。打开「注释」，在第一行搜索 alpha，缩窄到最小后清空。点「筛选」选「最近修改」，再打开「筛选」选「仅只读」，最后拉宽侧栏 | 搜索框与筛选始终同排，× 可点。内联可编辑便签被过滤，拉宽后独立排序框仍为「最近修改」 |
| 15k | preview b 正文用 `pd-img` 引用图片 preview a 的图，删除 a | b 浮窗保留，但图片不再显示旧缓存；重新创建/指向新图后可恢复 |
| 15l | 把高亮不透明度改成 100%，保存并重开 | 重开后仍是 100%，不是 35%；其它不透明度值同样保持 |
| 15n | 打开由其它阅读器写出的显式 `/CA 1.0` 和无 `/CA` 高亮 | 显式 100% 与自有 100% 一致。缺省高亮按 35% 显示 |
| 15m | 编辑窗口盖住带链接 hover 的画布，移动指针到链接上 | 不出现链接 hover/临时预览；也不触发点击链接/注释/选字 |
| 15o | 链接 hover 出现临时预览后，单击/拖动预览 | 固定为正式浮窗；不新建重复浮窗 |
| 15p | 引用点/dest 浮窗标题栏 `→` | 跳到链接目的地 point（不是截图 rect 中心）；没有 `↗` |
| 15q | Windows/Linux 分别打开应用，看顶栏/侧栏/浮窗 | 关闭、编辑、link、goto、更多、文字/图片类型图标都可见；深浅主题下对比度正常 |
| 15r | 注释行和 preview 行的单击/hover/右键/`⋯` | 两栏一致：整行可点、hover 整行背景、右键任意位置弹同一菜单；页分组标题正常 |
| 15s | 顶栏「样式」切浅色/深色；重启；Windows/Linux 各看一遍 | 主题立即切换且重启保持；浮窗/临时预览/Markdown 文字与背景不出现低对比或残留深色；`PDF_READER_DIAGNOSE=1` 打印色值 |
| 15t | 浅色主题下看浮窗关闭/标题/公式/侧栏；深色下看侧栏 | 关闭按钮可见；link/goto/编辑图标颜色一致；标题不是白字；公式清楚；侧栏文字对比足够 |
| 15u | 有图片记录的 dest 浮窗 | 显示图片引用按钮，图标与图片 preview 类型图标可区分；复制 URI 可粘贴 |
| 15v | 注释列表多行，观察右侧 `⋯` | 所有行的 `⋯` 在同一竖线上；与 preview 列表一致 |
| 15w | Windows PowerShell：`cargo run -p app -- <pdf>`；再拖入 PDF | 能打开；若停在空状态，先跑 `cargo run -p app -- --selftest` 看 PDFium 候选路径 |
| 15x | arXiv 样本：多行选中高亮/下划线，保存重开 | 选中区域与保存后位置一致；多个 QuadPoints 不粘连 |
| 15y | 已固定 dest 浮窗，重新框选该 dest rect | 浮窗图片立即更新；清晰度与临时 hover 预览一致（同 overscan 分辨率） |
| 15z | Windows PowerShell 运行 `scripts\fetch-pdfium.ps1` 等 | 中文输出正常；脚本首部为 UTF-8 BOM（`scripts/check.sh` 会检查） |
| 15aa | 打开格式正常但两页 `/NM` 相同的 PDF | 侧栏显示两条；状态提示重复标记；保存后两条都在且 `/NM` 唯一 |
| 15ab | 打开 PDF 1.4 | 文档可阅读；信息栏提示注释不启用；新建/编辑/删除注释无效 |
| 15ad | 本地 pdf.js 测试集：`cargo run -p app --example pdfjs_scan -- pdfjs_test_pdfs /tmp/pdfjs.tsv` | 只读扫描；测试集不入库；报告保留在 docs/pdfjs-corpus-scan.tsv |
| 15ae | 1.5 文件中某页索引不完整，另一页正常 | 坏页旧注释只读、不能新建；完整页仍可新建/保存，不再整份 PDF 全局只读 |
| 15af | 打开 `2.0_Brotli-Prototype-FileA.pdf` 或任意 0 页 PDF | 提示页数为 0 / 可能 Brotli 未启用；不进入第 1 页、不报 page#1/0 |
| 15ai | 复制 [adobe.pdf](../crates/backend-pdfium/tests/fixtures/s6b/adobe.pdf)，在第一页下半部画六笔，每笔单独保存。修改原高亮正文并保存，删除该高亮并保存，撤销删除再保存。关闭后在本程序及另一款阅读器中打开 | 两页正文和原注释保留，六笔均可见，高亮正文是修改后的内容。无修复文件提示。 |
| 15aj | 复制一份干净的 [adobe.pdf](../crates/backend-pdfium/tests/fixtures/s6b/adobe.pdf)，新建墨迹、下划线和删除线。保存后用 Acrobat 打开，再用 Okular 加一笔，另存后回到 Acrobat | 两次打开均无页面错误，原注释仍在，三种线条位置正确，新增的一笔可见 |
| 15ak | 可选。用[旧版线条外观修复](writeback.md#旧版线条外观修复)处理已知报错的旧样本，分别打开原件和副本 | 原件未变，副本在 Acrobat 中无对应页面错误，注释、位置和正文保留。再次检查副本匹配零条 |
| 15al | 打开 [adobe.pdf](../crates/backend-pdfium/tests/fixtures/s6b/adobe.pdf)，在第一页第一条高亮内部的白纸区域取色，避开文字和边缘。关闭再打开标注显示，检查第二页旋转页 | 白底高亮约为 RGB(255, 192, 153)，关掉标注后高亮消失，重新打开恢复原色，两页正文仍在，文档不因显隐而标脏 |
| 15am | 打开[彩色文字样本](../test_samples/highlight-colors.pdf)副本，在本程序及另一款阅读器中分别比较第一页中间两列。开关标注并缩放、旋转 | 同一窗口内比较纯黄 100% 的外部与自有注释。正片叠底下黑字保持黑色、蓝字变黑，右侧 50% 列蓝字仍带蓝色。关闭标注后四列文字颜色相同 |
| 15an | 在副本第二页分别添加纯色高亮和墨迹，让墨迹穿过高亮，保存并重开 | 墨迹在高亮上方且不变色。重叠处优先命中墨迹。缩放、滚动后无错位或越出页面，第一页样式保持不变 |
| 15ag | 在 `2601.19991v3-1.pdf` 上连续添加 4 条注释并保存，用 Adobe 打开 | 四条注释都能显示；正文不被破坏；`qpdf --check` 无 `/Size` 小于最高对象号警告 |
| 15ah | 顶栏「消息」；连续保存；`CHECK_PDF_FILE=1` 保存 | 侧栏最多 100 条、可滚动/清空；qpdf 检查结果显示在历史；qpdf 结构失败时不替换原文件；权限/占用错误只跳过 |
| 15ac | 打开 `annotation_loss.pdf`（1.5 object stream） | 侧栏显示 2 条只读；信息栏提示索引不完整；保存注释写回被拒绝且不出现计数错误 |
| 16 | 保存 → 重开 → Okular 查看 | 注释可见可改；id 不重复；再保存不叠对象 |
| 17 | 在 [样式样本](../test_samples/annotation-restyle-before.pdf)副本上用 Ctrl 拖动 04 墨迹，保存、撤销、保存，再重做、保存并重开 | 撤销回原位，重做回新位置。重开后只有一笔，作者、正文、颜色和线宽不变 |
| 17a | 在独立副本中移动 04，给它添加一条回复，一起保存。连续撤销两次，保存，再连续重做两次，保存并重开 | 撤销后无回复，墨迹回原位。重做后墨迹回新位置，回复仍在 04 下，已有回复时禁止继续拖动 |
| 18 | 保存后 Okular 修改正文/便签，再用本程序重新打开 | 修改保留，同一 id 取最后一份 |

### 6.4 保存、提示与设置

| # | 操作 | 预期 |
| --- | --- | --- |
| 19 | 只改 preview → 保存 | 只写 `.pdf.json`（PDF mtime 不变）；弹窗只提数据 |
| 20 | 只改注释 → 保存 | 无存档只写 PDF，有存档同步更新 PDF 指纹。弹窗列注释计数和备份状态 |
| 21 | 两者都改 → 保存 | 弹窗两段都列；状态栏两段都报 |
| 22 | 脏状态关窗口 / 最近打开 / 拖放 | 提示：保存并继续 / 另存为 / 不保存 / 取消；再次点 X 不绕过 |
| 23 | Okular 改原文件 + 本程序有注释改动 → 关闭 | 检测到冲突后只提供另存为、不保存和取消 |
| 23a | 打开 A4 样本副本 A，新建文字预览。用长页 PDF 替换 A 后 Ctrl+S，再另存到新路径 | 拒绝写入，保留未保存标记和预览。原数据选项禁用，默认写新数据。重开副本仍为 A4 且有预览，A 保持长页，原 JSON 未动 |
| 23b | 打开另一份 A4 副本 B，新建便签和文字预览。把 B 移走后另存到新路径，再加一条便签并保存 | 原位置不重建 PDF 和 JSON。重开副本有两条便签和文字预览，移走的文件保持原样 |
| 24 | 保存失败/冲突后点保存 | 对话框不关闭，错误显示在框内；可在框内改走另存为 |
| 24a | 生成样本后将 `preview.pdf` 及其 JSON 复制为 A 和 A.pdf.json，给 JSON 根对象增加 `"future_note": "保留"`。打开 A，新建文字预览并保存，再另存到新路径 | PDF 可阅读，提示未知字段，旧预览整份跳过。原地保存失败且原文不变。另存为禁用写原数据选项，重开副本能看到新笔记 |
| 24b | 独立打开未经修改的 v2 `preview.pdf` 样本，新增文字预览并保存。关闭重开，尝试另存覆盖带有小数页码存档的其他 PDF，再改用全新路径 | 旧图和新文字均可读回，未保存标记消失。覆盖失败时目标 PDF 与 JSON 原样保留。更换路径后能成功保存 |
| 24c | 打开新生成的 v2 `preview.pdf`，保存并关闭。将 PDF 与 JSON 一起复制为 A 和 A.pdf.json，先重开确认可读，再只改 A 的页面文字并重新打开 | 迁移到 v6，复制后仍可读。页面文字变化即使不影响页数和文件大小也会弹出选择，选择「不加载，继续阅读」。原 JSON 不变，恢复配对后旧笔记重新可见 |
| 24d | 用独立 A4 样本新建文字预览并保存。添加便签后另存为新路径，勾选两份数据文件。再在副本增加便签并原地保存 | 重开原件只有文字预览，重开副本有预览和两条便签。两份存档都匹配各自 PDF，无未保存提示 |
| 24e | 用 24c 的方式准备独立错配样本 A，关闭普通备份，选择「加载已有数据」后核对预览，Ctrl+S 再重开 | 加载后显示未保存，原 JSON 未变。保存后同目录旧 JSON 备份与原文一致，重开自动恢复且无未保存标记 |
| 24f | 准备独立错配样本 B，在其他文档中拖入 B，先按 Esc。再次拖入后默认跳过。新建文字预览并保存，再通过文件菜单确认重新建立数据文件 | 取消时保留原文档。跳过后看不到旧预览，普通保存被拒绝。重建后仅有新预览，旧 JSON 有独立备份，重开不再询问 |
| 25 | 另存为到已存在文件（不勾覆盖 / 勾覆盖） | 不勾报错；勾选替换；目标是原文件时按原地写回 |
| 25a | 准备独立样本 A 和 B。给 A 添加文字预览，另存为 B 并勾选覆盖，先不提交。另一窗口给 B 添加不同的文字预览并保存。回到 A 提交，再改用全新路径仅写副本 | 第一次提示目标数据文件变化，A 仍有星号，路径保留且覆盖勾选取消。B 重开仍有第二个窗口的笔记。新路径重开可见 A 的笔记 |
| 26 | 备份开关默认关 / 开 | 普通保存默认不保留备份，开启后每个被替换的原文件分别保留一份。重新关联与重建始终备份旧 JSON |
| 26a | 添加文字预览，关闭时选另存为新路径，取消写入新数据文件 | 切换到副本后仍有星号，继续提示。保存并继续后重开副本能看到预览 |
| 26b | 添加文字预览，另存为输入原路径，再改为新路径 | 同路径只显示原地保存确认和写入内容。换到新路径后恢复两个数据文件选项，覆盖确认重置 |
| 26c | A 横向阅读，跳到第 3 页并放大，打开搜索框。切到从未打开过的 B，再从最近文件打开 A | B 从第一页纵向打开，不带 A 的搜索或编辑状态。返回 A 恢复横向、页码和缩放 |
| 26d | 旋转页面，添加文字预览并另存到新路径，勾选写入新数据。切到副本后撤销、重做 | 副本保留旋转和预览。撤销移除预览并出现星号，重做恢复预览且星号消失 |
| 27 | 五个顶栏开关 + 注释默认样式改后重启 | 全部保持 |
| 28 | 打开带 `.pdf.json` 的干净文件 | 不脏；关闭不提示 |
| 29 | 打开带旧 `.annot.json` 的文件 | 旧文件被忽略（无迁移、无 `.annot.json.bak` 新产物） |

## 7. 交付前自检

- [ ] `./scripts/check.sh` 全绿
- [ ] 改动涉及的文档已同步（architecture 不变量、app-ui、status/roadmap）
- [ ] 需要真机的项已在回复里列清“看什么、怎么看”

## 8. 内联注释与多段墨迹

每项使用独立样本。在仓库目录执行以下命令，使用空临时目录防止覆盖已有文件。

```bash
d=$(mktemp -d)
cargo run -p app -- --sample annotations "$d/inline.pdf"
cargo run -p app -- --sample annotations "$d/ink.pdf"
cargo run -p app -- "$d/inline.pdf"
```

1. **内联便签**。侧栏应有 alpha、beta 两条内联便签和一条墨迹。缩窄侧栏，点「注释 → 筛选 → 仅只读」，这两条可编辑便签应从列表隐藏。
   关闭筛选，修改 beta 正文并按 Ctrl+Enter 提交，删除 alpha，按 Ctrl+S。
   留在同一窗口，连续按两次 Ctrl+Z，先恢复 alpha，再让 beta 恢复原文。
   两次 Ctrl+Shift+Z 应重新修改 beta、删除 alpha。再撤销两次，保存并重开，核对两条原文和墨迹均在。
2. **多段墨迹**。执行 `cargo run -p app -- "$d/ink.pdf"`。两条蓝线分别点击应打开同一条 two strokes 正文，
   中间空白不命中，侧栏只列一条墨迹。从下方蓝线删除，两条同时消失。
   按 Ctrl+S，留在该窗口按 Ctrl+Z，两条同时恢复。再保存并退出重开，确认两笔都在，仍为一条外部墨迹。

运行包含真实写回子进程的回归测试可用以下命令。

```bash
cargo build -p app
PDF_READER_WRITEBACK_EXE="$PWD/target/debug/app" cargo test -p app --lib save::tests::identity
```

`python3 scripts/make_inline_sample.py [out.pdf]` 生成含直接 `/Annots` 字典的高亮注释，
用于验证外部内联注释的正文编辑/删除。

### 正文与暂存完整性

重新生成独立样本，避免沿用已经写回过的普通字段。样本的 alpha 便签和 two strokes 墨迹使用转义字段名。

```bash
d=$(mktemp -d)
cargo run -p app -- --sample annotations "$d/check.pdf"
cargo run -p app -- "$d/check.pdf"
```

1. 分别清空 alpha 与 two strokes 的正文，每次按 Ctrl+Enter 提交。按 Ctrl+S，退出并重开。
   两条注释仍在，正文为空，beta 不变。给其中一条写入多行中文，再保存重开核对。
2. 暂存替换、回滚、权限和读回漏写由自动化测试注入故障，无需人工改动保存中的文件。

```bash
cargo build -p app
PDF_READER_WRITEBACK_EXE="$PWD/target/debug/app" cargo test -p app --lib save::tests::
```

## 9. 注释索引与空页保护

两项独立测试。用当前代码在新目录生成样本。

```bash
d=$(mktemp -d)
cargo run -p app -- --sample annotations "$d/escaped.pdf"
cargo run -p app -- --sample annotation-index "$d/pages.pdf"
```

1. 打开 `escaped.pdf`，侧栏应有 alpha、beta 和 two strokes。修改 beta 正文并提交，删除 alpha，Ctrl+S，再 Ctrl+Z 撤销删除，再次保存并重新打开。应有三条，alpha 恢复，beta 保持修改，两笔墨迹完整。
2. 打开 `pages.pdf`，两页看起来都是白纸。第一页有一条尺寸无效的便签，第二页完全没有注释。打开时应提示有一页只读。选择便签，点第一页应提示只读且不打开输入框，继续点第二页应弹出输入框。输入文字并提交，Ctrl+S 后重开。第二页便签存在，第一页仍受保护。

自动验证覆盖整份读取失败、页数错误、原始下标或类型不一致、重开丢失索引、重复引用和来自多种阅读器的样本。无需手动损坏文件。

## 10. 全文搜索

两项可独立验收。生成两页带文本层的 PDF，并在阅读器中打开。

```bash
d=$(mktemp -d)
cargo run -p app -- --sample search "$d/search.pdf"
cargo run -p app -- "$d/search.pdf"
```

1. **字符位置和跨页跳转**。按 Ctrl+F 输入 `A` 并按 Enter。应显示 `1 / 2`，高亮第一页的 `A`。点「下一个」应高亮第二页的 `a`，再点回到第一页。换成 `B` 重新查找，应分别高亮两页末尾的 `B` 和 `b`。复制带点的大写 `İ` 搜索应有三处，第一页一处，第二页两处。
2. **旧结果失效**。搜索 `B` 后跳到第二处，按 Esc 应隐藏搜索栏和高亮。再按 Ctrl+F 应恢复 `2 / 2` 和高亮。清空输入框，计数、跳转按钮和高亮应立即消失。输入 `zzz` 并点「查找」，应显示「未找到」，不跳回旧位置。

### 长文档与取消

```bash
d=$(mktemp -d)
cargo run -p app -- --sample search-long "$d/book.pdf"
cargo run -p app -- "$d/book.pdf"
```

- 查找 `e`，尝试在扫描中滚动和点「下一个」。计数中的 `+` 表示还有页面待查。最终应有 120,500 处，后续命中到达不会反复跳回第一处。
- 重新查找，进度仍显示时点「取消」或按 Esc。应清空部分结果，保留关键词。改搜 `Chapter 0500`，最终只命中第 500 页一处。若机器扫描过快，取消和切换路径也有可控的自动化测试。

无窗口计时使用真实 PDFium 与 egui 帧。每个词独立启动一次进程，默认套件跳过此耗时测试。以下命令在仓库根目录执行。

```bash
for term in Chapter 'Chapter 0500' absent fox e
do
  SEARCH_TERM="$term" cargo test -p app --lib long_document_search -- --ignored --nocapture
done
```

从提交查询的 Enter 帧开始计时，记录首批可供绘制的命中、完成时间和扫描期间最长帧。每次采样间隔约 8 毫秒，完成后再采 15 帧取中位数。Linux 同时记录提交前和最终的进程 RSS、进程峰值 VmHWM。先前打开文档、渲染和跳页等分配也计入进程内存。此测试不测真实窗口显示延迟。

## 11. 批量修改注释正文

在 Linux 仓库根目录运行以下命令。计时测试依次修改 1、10、100 条外部便签，调用完整原地保存。计时结束后再次从磁盘打开，逐页核对对象号和全部正文。每组使用独立副本。

```bash
cargo build -p app
PDF_READER_WRITEBACK_EXE="$PWD/target/debug/app" cargo test -p app --lib batch_body_save -- --ignored --nocapture
```

用下列命令准备人工验收样本。

```bash
d=$(mktemp -d)
cargo run -p app -- --sample batch-notes "$d/notes.pdf"
cargo run -p app -- "$d/notes.pdf"
```

将第 1、50、100 页的 `note 1`、`note 50`、`note 100` 分别改为不同正文，每条按 Ctrl+Enter 提交。最后点一下画布，只按一次 Ctrl+S。未保存标记应消失。退出后再次运行最后一条命令，应仍有 100 条注释，三条新正文各在原页，第 49、51 页仍为 `note 49`、`note 51`。无需手动计时。

## 12. 图片浮窗纹理

使用无窗口 egui 和 PDFium 测量 16 个浮窗。输出中 `peak` 是各次打开后的最大采样值，`closed` 是关闭后下一帧的采样值，括号内依次为去重的纹理数与像素字节数。

```bash
cargo test -p app --lib snapshot_residency -- --ignored --nocapture
```

人工验收使用单独的临时目录。以下样本会同时生成预览存档，沿用旧版预览样本的导入路径，打开后可能提示存档迁移。

```bash
d=$(mktemp -d)
cargo run -p app -- --sample snapshots "$d/images.pdf"
cargo run -p app -- "$d/images.pdf"
```

在「自定义preview」中，打开「图片 1」并保持浮窗。依次打开「图片 2」至「图片 6」，每次等看到对应的 `Page N` 再关闭该张，最后重新打开「图片 2」。第一张始终显示 `Page 1`，重开的图片显示 `Page 2`。可拖开重叠的窗口核对。初次加载和重建允许短暂等待。无需手动读显存数值。

## 13. 编辑历史与保存点

以下命令输出五种编辑记录的估算字节数与两组固定队列长度下的裁剪耗时（微秒）。为单独测队列开销，各条命令统一给权重 1。堆分配计数仅用于专项对照，常规构建不安装计数器。

```bash
cargo test -p app --lib history_budget_profile -- --ignored --nocapture --test-threads=1
```

人工验收用新生成的测试副本。

```bash
d=$(mktemp -d)
cargo run -p app -- --sample a4 "$d/history.pdf"
cargo run -p app -- "$d/history.pdf"
```

1. 分别画三笔墨迹，按 Esc 退出工具，按 Ctrl+S 保存。保持文档打开。
2. 连按两次 Ctrl+Z。画布只剩第一笔，历史窗口显示「可撤销 1 步 · 可重做 2 步」，文件菜单有未保存标记。
3. 按两次 Ctrl+Shift+Z。第一次恢复第二笔，仍有未保存标记。第二次恢复第三笔，标记消失，可重做步数回到零。

小预算裁剪、撤销后新分支、多段墨迹写回和一秒内的尺寸调整合并由自动化测试覆盖，无需手工制造超限。

## 14. 文档切换与搜索恢复

完整检查包含[连续切换测试](../crates/app/src/app/document/tests/transitions.rs)，使用真实 PDF、写回子进程和无窗口 egui。测试在同一个窗口中依次保存笔记、尝试打开坏文件、保存墨迹、另存并切换、撤销重做、手动打开原件。期望结果见[切换规则](architecture-review.md#文档切换与交互)。

[搜索测试](../crates/app/src/app/search/tests.rs)使用 120 页样本，每页有一处 `Page`。前台只接收部分结果，停在第二处，再模拟注释读回核验失败或在存档不匹配提示中按 Esc。恢复后应仍在第二处，120 页各出现一次。接受切换、改词和关闭搜索栏分别验证旧进度已丢弃。无需人工抢在搜索结束前操作。

## 15. 文档打开、切换与保存后重开

在仓库根目录运行。需要 Python 3、已缓存的 Cargo 依赖和 PDFium。建议在机器空闲时运行，首次编译发布配置会较慢。

```bash
python3 scripts/measure-loading.py
python3 scripts/measure-loading.py --debug --runs 3 --cases text500 large500 lines2000
cargo test --release --offline --locked -p backend-pdfium --lib document_page_passes -- --ignored --nocapture
```

[计时脚本](../scripts/measure-loading.py)从 Cargo 取得同一配置下的应用与测试程序，默认每个样本启动 7 次独立测试进程。仅使用临时目录里的样本，写回子进程自动指定，关闭备份和可选的 qpdf 检查。测试要求页面数、注释数与保存点正确，重开后必须多出一条墨迹且文档会话已经更新。正常阅读不启用计时。

| 样本 | 内容 |
| --- | --- |
| `small`、`lines120`、`lines2000` | 3、120、2,000 页横线和页码，页面结构相同 |
| `links2000` | 2,000 页，每页一个链接，轮换四种旋转和 15 种裁剪原点，最后一页返回首页 |
| `notes100` | 100 页，每页一条外部便签，注释和数组各有独立对象 |
| `text500` | 500 页，每页一个标题和 40 行正文 |
| `large500` | 与 `text500` 相同的页面，另带一份 32 MiB 的未压缩附件，页面不绘制附件 |

[应用计时](../crates/app/src/app/load_benchmark.rs)从同步调用开始到返回为止。原始 `LOAD` 行是微秒，`MEDIAN_MS` 按列输出毫秒中位数。各列中位数相加可能与总耗时中位数不同。

- `first` 包含进程内首次加载 PDFium。样本已经写入临时目录，操作系统可能缓存文件。计时排除启动测试进程、生成样本、首帧绘制和 GPU 上传。
- `idle` 从另一份 500 页正文切换到目标。仅 `text500` 再测三组，在旧文档中提交全文搜索 `fox`、提交第一页 400% 区域渲染、同时提交两者后立即切换，对应 `search`、`render`、`both`。任务可能在准备候选文档期间完成。显式等待只统计退出搜索线程和取消、等待渲染的调用，较早发生的 PDFium 锁竞争也可能计入 `pdfium`。
- `source` 在打开时包含读取快照，重开时包含准备核验数据和复用快照。`pdfium` 包含打开 PDF 和读取元数据，`scan` 包含页面几何、导航和原生注释读回。独立的 `document_page_passes` 分别记录文档加载、几何与导航合计（`pages_and_navigation`）、文档信息采集，跳过一轮预热后输出 30 轮配对微秒值，每轮交换先后顺序。
- `session` 为创建会话及布局，`index` 合并统计有效版本判断和注释对象索引，与旧记录比较时取同一轮的 `version` 加 `index`，`match_index` 为原生注释与索引核对，`verify` 为再次比较文件与快照。
- `save` 计时前已在第一页添加一笔墨迹。`total` 覆盖整个原地保存，包含 `writer` 子进程写回、`smoke` 暂存文件打开、页数检查与指定页试渲染（不扫描全书）、`reopen` 最终重开核验和安装，以及文件操作等开销。重开中的各字段是 `reopen` 的组成部分。

这些测量不设跨机器耗时门槛。结果和适用范围见[架构复查](architecture-review.md#文档加载耗时)。

### 页面与注释合并扫描对照

取上一版 `a9003e1` 与当前版各预热一次，逐轮交换执行顺序。Linux 下按本机可用编号选择 CPU，两个工作区的 Cargo 输出目录须独立。

```bash
base=$(mktemp -d)
git archive a9003e1 | tar -xf - -C "$base"
export CARGO_PROFILE_DEV_DEBUG=0
export PDFIUM_PATH="$(realpath vendor/pdfium-linux-x64/lib/libpdfium.so)"
taskset -c 2 python3 scripts/measure-loading.py --debug --cases links2000 lines2000 text500 notes100 --runs 6 --baseline-dir "$base"
```

对照 `first` 和 `save`，比较 `total`、保存的 `reopen` 与同轮 `scan_and_match`。最后一项在旧版是 `backend + readback`，在当前版是 `pdfium + scan + match_index`，两者均排除显式等待和独立对象索引构建。`text500` 还覆盖搜索和渲染仍在运行时的切换。

按下节方法测试实际书籍。打开、两次原地保存和另存为的日志应含 `scan=combined`，比较 `ScanWithAnnotations_ms` 与旧版 `PageScan_ms + Readback_ms`。检查远端链接、旋转页的文字标记和重开后的注释。出现 `scan=separate` 时记录该次操作及耗时。

### 写回输入计数同轮对照

在本轮分支根目录执行，使用同一份 PDFium 和两个独立的构建目录。Linux 下按可用的 CPU 编号调整。对照 [写回输入计数复用](architecture-review.md#写回输入计数复用) 时同时看 `before_writer`、`writer` 和 `total`，主进程首次计算原件摘要在启动子进程之前。

```bash
base=$(mktemp -d)
git archive b95774a | tar -xf - -C "$base"
export CARGO_PROFILE_DEV_DEBUG=0
export PDFIUM_PATH="$(realpath vendor/pdfium-linux-x64/lib/libpdfium.so)"
taskset -c 2 python3 scripts/measure-loading.py --debug --cases links2000 lines2000 --runs 6 --baseline-dir "$base"
taskset -c 2 python3 scripts/measure-loading.py --debug --cases large500 --runs 4 --baseline-dir "$base"
```

单测子进程时可参照 [CLI 计数回退测试](../crates/app/tests/replay_smoke.rs) 构造增量任务。用 `--sample links2000` 或 `--sample search-long` 生成原件，前者每页 1 个链接，后者每页 0 条。只在第一页新增便签，固定 `id=12345678`、`author=perf`、`created=1700000000`、`modified=1700000001`、`rect=[24,32,12,12]`。一份任务带原件全文 SHA-256 和逐页计数，另一份省略 `input_counts`。启用计时后交替调用同一程序的 `--writeback`，先各预热一次，再比较 12 轮的 `InputCount_ms` 和输出 PDF 完整字节。每次使用未改动的原件。

用可编辑文档的副本执行 `PDF_READER_TIMING=1 cargo run --release -p app -- "$pdf"`。连续两次分别新增一笔并保存，再新增一笔另存为。全部页配对成功时每次应有 `op=Writer counts=reused` 及 `OutputCount_ms`。重新打开两份文件核对新增笔数分别为 2 和 3。部分页面无法配对时允许 `counts=scanned`。输入不符、计数损坏和撤销删除后的恢复路径由自动测试覆盖。

### 暂存检查同轮对照

在本轮分支根目录执行，`PDFIUM_PATH` 指向同一动态库。比较 `action=save` 的 `smoke` 和 `total`，并检查 `writer`、`reopen` 的波动。Linux 下按本机允许的 CPU 编号替换 2。

```bash
base=$(mktemp -d)
git archive ddeffa3 | tar -xf - -C "$base"
export PDFIUM_PATH="$(realpath vendor/pdfium-linux-x64/lib/libpdfium.so)"
python3 scripts/measure-loading.py --debug --cases small lines2000 links2000 --runs 7 --baseline-dir "$base"
taskset -c 2 python3 scripts/measure-loading.py --debug --cases links2000 lines2000 --runs 10 --baseline-dir "$base"
```

在真实文档副本上用 `PDF_READER_TIMING=1 cargo run --release -p app -- "$pdf"` 打开，新增一笔后原地保存，再新增一笔另存为。比较 `Save` 和 `SaveAs` 的 `Smoke_ms` 与 `total_ms`，确认重开后两份文件各自的注释正确。只改自定义数据或直接复制未修改的 PDF 不经过这项试渲染。

### 页面几何与链接同轮对照

[合并采集前后对照](architecture-review.md#页面几何与链接合并采集)使用相同的计时探针和样本生成器。在仓库根目录执行，确保两边能加载同一份 PDFium，必要时将 `PDFIUM_PATH` 设为动态库的绝对路径。两版使用独立的 Cargo 输出目录。

```bash
base=$(mktemp -d)
git archive 1b3252a | tar -xf - -C "$base"
cp --parents crates/app/src/app/load_benchmark.rs crates/backend-pdfium/src/fixtures.rs "$base/"
export CARGO_PROFILE_DEV_DEBUG=0
python3 scripts/measure-loading.py --debug --cases lines2000 links2000 text500 --runs 10 --baseline-dir "$base"
# Linux 单核复查，按本机允许的 CPU 编号替换 2
taskset -c 2 python3 scripts/measure-loading.py --debug --cases links2000 lines2000 --runs 12 --baseline-dir "$base"
taskset -c 2 cargo test --offline --locked -p backend-pdfium --lib document_page_passes -- --ignored --nocapture
```

预热和配对方法见下节。`links2000` 在首次打开、切换和保存重开后逐页核对链接数量、热区和目标页，核对耗时不计入加载。常规检查中的 [linked_pages.json](../scripts/replay/linked_pages.json) 还会通过视图点击验证跳转。

如需手工抽查，可在 100% 缩放下点击第 1、1,000、2,000 页的 `Page … to …` 文字，依次应跳到第 2、1,001、1 页。页面本身有旋转，首尾两页方向不同。

```bash
d=$(mktemp -d)
cargo run -p app -- --sample links2000 "$d/book.pdf"
cargo run -p app -- "$d/book.pdf"
```

### 2,000 页同轮对照

[复查结果](architecture-review.md#2000-页性能复查)比较 `e3dfcd9` 与 `6033644` 的生产路径。两边都使用本轮的测试探针。以下命令在本轮分支根目录执行，基准代码解包至独立临时目录。两次提交之间应用的依赖清单及锁文件相同，本轮只增加了 Linux 测试依赖 `libc`。比较其他提交前应核对依赖差异。

```bash
base=$(mktemp -d)
git archive e3dfcd9 | tar -xf - -C "$base"
cp --parents Cargo.lock crates/app/Cargo.toml crates/app/src/app/load_benchmark.rs crates/backend-pdfium/src/fixtures.rs "$base/"
export CARGO_PROFILE_DEV_DEBUG=0
python3 scripts/measure-loading.py --debug --cases lines2000 --runs 12 --baseline-dir "$base"
```

两版分别构建测试与写回程序，工作目录一致，使用同一份 PDFium。请使用独立的 Cargo 输出目录。每份样本在两边各预热一次，预热不计入统计。第 1 轮先基准后当前，第 2 轮顺序相反，依此类推。每次启动一个测试进程，依次完成首次打开、从另一份 500 页文档切换、添加一笔墨迹并保存。可在命令前加 `taskset -c 4` 绑定允许使用的逻辑 CPU，也可加 `--pause-ms 1000` 在各次正式启动前空闲一秒。固定核心会改变可用并行度。

- `LOAD` 按微秒给出单次数据，`MEDIAN_MS` 分别统计两版，`PAIRED` 先求每轮当前值减基准值再取中位数（毫秒）。`lower` 为当前值较小的轮数。跨版本的 `version_index` 合并同一轮的版本判断和索引耗时。
- Linux 的 `*_cpu` 来自同步调用线程的 CPU 时钟。`*_offcpu` 为该段实际耗时减去线程 CPU 时间，最小为零，包含调度、等待其他线程、进程或 I/O 等开销。两个时钟有采样误差。其他平台保留原始耗时。
- `writer_child_cpu` 使用 Linux 已回收子进程的用户态和内核态 CPU 增量。该段只启动一个写回进程。其工作发生在父线程的 `writer_offcpu` 等待期间，两项不能直接相加。主线程时间也不代表整个应用进程的 CPU 时间。
- 自动检查通过 `loading_cpu_counters_are_interval_deltas` 和 [Python 测试](../scripts/test_measure_loading.py)验证计时差、合并规则、预热、轮次、写回程序配对和统计。完整性能对照需单独执行，不用固定毫秒数判断发布是否合格。

## 16. 五类注释的保存与重开

`./scripts/check.sh` 会运行 [roundtrip](../crates/app/src/app/save/tests/roundtrip.rs)。单独复测时在仓库根目录执行以下命令。

```bash
cargo build --offline -p app
PDF_READER_WRITEBACK_EXE="$PWD/target/debug/app" cargo test --offline -p app --lib save::tests::roundtrip -- --nocapture
```

- 在旋转 90° 的非标准尺寸页和非零原点页上，创建多行高亮、下划线、删除线、单笔墨迹和便签。核对原地保存、独立打开、改正文、改色另存后的标识、几何、样式、作者和日期。另测多段墨迹的边框线宽。
- 用仓库内 Adobe、Foxit、Okular 的样本副本核对正文、对象号、作者和日期。后两份源样本是 PDF 1.4，应用按版本策略只读。测试只在临时副本将头部等长改为 1.5，原件保持不变。
- 模拟漏写样式，检查 PDF 和关联存档回滚、编辑保留、可重试。构造带富文本、弹窗和回复的文档，核对编辑、拒绝孤立回复、整组删除和撤销恢复。
- 人工验收使用 [Adobe 样本](../crates/backend-pdfium/tests/fixtures/s6b/adobe.pdf)的副本。修改第一页高亮正文，确认编辑器先提示富文本格式变化。保存后用 Acrobat 查看新正文，确认未修改的另一条注释仍保留原文。再用独立副本清空正文，确认旧正文不会重新出现。原厂阅读器的实际显示需人工确认。

## 17. 跨阅读器双向编辑

[单页样本](../test_samples/annotation-roundtrip.pdf)由应用的增量写回子进程生成。01 至 05 依次为高亮、下划线、删除线、墨迹和便签。左栏的 `Original 01` 等是静态页面文字，核对正文时请打开右侧对应的注释。

### 实机验收

为 Okular 和 Acrobat 各准备一个独立的空目录，各放一份样本副本。每次保存完成后关闭原阅读器，再用下一款打开保存结果。

1. 用外部阅读器把五条注释正文分别改成 `外部 01` 到 `外部 05`。若支持回复，给 01 添加一条「保留回复」。记录一条注释的作者和创建时间。
2. 在本程序核对五条正文、颜色和位置。仅将 01 和 05 改成 `本地 01` 和 `本地 05`，按 Ctrl+S。若编辑器提示富文本格式变化，测试副本可继续。便签底色应为橙黄色，图标形状可不同。
3. 回到原外部阅读器。预期打开无报错，01 和 05 为本地版本，02 至 04 保留外部版本。五条主体注释无重复、无缺失，回复仍属于 01，作者与创建时间以第 1 步的外部编辑稿为准，编辑过的注释允许更新修改时间。Acrobat 可能添加富文本或将作者改为当前用户。

只验证便签底色时，可直接在本程序打开 [MuPDF 重写样本](../crates/app/tests/fixtures/roundtrip/mupdf.pdf) 查看 05。

### 自动检查

`./scripts/check.sh` 会运行 `edit_after_external_roundtrip`，使用仓库中 [Poppler](../crates/app/tests/fixtures/roundtrip/poppler.pdf) 与 [MuPDF](../crates/app/tests/fixtures/roundtrip/mupdf.pdf) 生成的副本，经应用的打开、正文编辑、原地保存和独立会话重开路径。测试在临时目录中操作。常规检查无需额外的 Python PDF 库。

要重新生成样本、让两种外部引擎实际写回并交叉读取结果，使用 [检查脚本](../scripts/check-annotation-roundtrip.py)。仓库根目录需要可离线构建应用、可加载 PDFium，主 Python 环境需要 PyMuPDF，Poppler 环境需要 PyGObject 和 Poppler 0.18 typelib。两者在同一解释器中时可省略 `--poppler-python`。

```bash
python3 -B scripts/check-annotation-roundtrip.py --poppler-python /usr/bin/python3
```

可加 `--export 新目录` 留下 `original.pdf`、两份外部编辑稿及两份应用回写稿，已有目录不会被覆盖。每次生成的修改时间和对象号可能不同。

| 外部写入路径 | 测试内容 |
| --- | --- |
| Poppler-GLib 25.03.0 | 改写五条中文正文，给高亮添加弹窗，更新接口支持的作者字段。该版本的墨迹保留原作者 |
| MuPDF 1.26.6 | 重建外观、重排对象、压缩对象流，写入带时区的修改时间，添加弹窗与回复。脚本给高亮额外写入模拟的 `/RC` 富文本 |
| 应用回写 | 根据稳定标识核对类型、位置、样式、作者和日期。MuPDF 会将便签从 20 点调整到 18 点，跨引擎比较中心点，应用改正文后要求保留调整后的尺寸 |
| 最终核对 | 两种引擎都要读到五条新正文。以外部编辑稿为基准，核对注释对象号、关联、其余字典字段和普通外观流内容，检查旧富文本已移除 |

这些检查覆盖 PDF 文件读写。Okular 或 Acrobat 的窗口行为、提示和实际显示由实机验收覆盖。

## 18. 单条注释权限

使用[权限样本](../test_samples/annotation-permissions.pdf)的副本。左栏为静态说明，操作右侧注释。无需外部阅读器。

| 编号 | 限制 | 修改正文 | 删除整条 |
| --- | --- | --- | --- |
| 01 高亮 | ReadOnly | 禁止 | 禁止 |
| 02 下划线 | Locked | 允许 | 禁止 |
| 03 删除线 | LockedContents | 禁止 | 允许 |
| 04 墨迹 | Locked 和 LockedContents | 禁止 | 禁止 |
| 05 便签 | 仅有富文本 | 禁止 | 允许 |

1. 侧栏「注释 → 筛选 → 仅只读」应只列 01 和 04。取消筛选，检查各条浮窗的编辑入口和右键删除按钮。05 应显示 `Protected note`，正文不可编辑。五条均不可改色，04 不可移动。灰色或隐藏的操作入口无需额外尝试，底层拒绝和未保存标记由自动测试覆盖。
2. 将 02 正文改为「新正文」并提交，在空白处画一笔。先删 03 再删 05，按 Ctrl+S。留在同一窗口，连续按两次 Ctrl+Z，确认两条恢复。再次按 Ctrl+S，关闭重开。应有六条注释，02 保留新正文，03 保留原正文 `Original 03`，05 仍显示 `Protected note` 且不可编辑，各条权限与上表一致。

自动测试覆盖独立对象、内联字典、转义字段、组合标志和仅含空白的普通正文，禁止的全量和增量写回任务不生成输出文件。

## 19. 注释侧栏和富文本预览

打开[两页九条注释样本](../test_samples/annotation-sidebar.pdf)。左侧编号为页面静态文字。本轮人工验收只需本程序，无需修改 PDF。

1. **侧栏排版**。在「按页」和「最近修改」间切换，拉宽和缩窄侧栏。类型不同的条目正文起点应相同，长摘要有省略号，右侧状态与菜单各自对齐。窄栏状态改用图标。悬停查看完整正文、作者及限制，06 普通便签无需权限标记。
2. **富文本阅读**。在注释侧栏搜索 `second line`，应仅命中 05。打开浮窗，能读到「中文测试」并滚动到底部。切换 Markdown 后 `**literal**` 和 `$x$` 均保留原样，不能编辑。清空搜索，07 使用普通正文 `Use this plain text`，08 提示无法读取富文本，09 能看到「中文数据流 & more.」。不应出现未保存标记。

自动测试覆盖两种排序和三种宽度下的绘制坐标，以及富文本搜索、Markdown 导出、删除保存后撤销、再次保存和重开。测试核对同一条注释的普通正文仍为空。

## 20. 注释浮窗

打开[注释侧栏样本](../test_samples/annotation-sidebar.pdf)，按页面印刷编号定位。两项可独立进行，无需修改或保存。

1. **标题和权限**。打开 02、03、06，拉宽再缩到最窄。标题显示类型与页码，过窄时只留类型。悬停标题查看完整 ID，06 应为 `1700000000000006` 且无权限图标。悬停 02 的图标应提示可编辑、禁止删除，03 则正文锁定、允许删除。检查按钮互不遮挡，从图标处拖动仍能移动窗口。
2. **富文本**。05 能阅读和滚动，悬停图标提示当前显示提取的纯文字，无法编辑正文。08 在侧栏显示红字，浮窗内有警告图标、红色「无法读取富文本」及原文仍在 PDF 中的说明。与 01 的普通只读正文对比，不应弹出额外对话框或产生未保存标记。

自动测试覆盖等待、渲染重试、失败提示清除和状态栏消息保留。无需手动制造图片加载失败。

## 21. 注释样式无损修改实验

`./scripts/check.sh` 包含[固定样本结构测试](../crates/backend-pdfium/src/pdf_patch/restyle_probe.rs)。完整对照需要 PDFium、可离线构建应用的 Rust 环境、PyMuPDF 和 Poppler 的 `pdftoppm`。在仓库根目录运行以下命令，省略 `--export` 可只检查临时副本。导出目录必须尚不存在。

```bash
python3 -B scripts/check-annotation-restyle.py --export restyle-results
```

[脚本](../scripts/check-annotation-restyle.py)调用应用读回与正式保存，检查外部引擎渲染和原对象字段。导出目录含原样本、改色、不透明度、细笔、粗笔、连续改动，以及正式保存 11 次的 `current.pdf`、整理后的 `compact.pdf`、正式修改父项与回复的 `linked.pdf` 和移动 04 的 `translated.pdf`，共十份。脚本同时核对移动前后各对象字段、顺序及两种引擎渲染的笔迹面积与位置。[实验结论和限制](annotation-restyle.md)适用于这些样本。

可选真机核对。用 Acrobat 或 Okular 打开[改动前](../test_samples/annotation-restyle-before.pdf)和[改动后](../test_samples/annotation-restyle-after.pdf)。忽略原页面印刷的编辑指引，无需修改文件。两份文件都应正常打开。改动后 01–05 为品红、25% 不透明度，04 墨迹明显加粗。05 作为 01 的回复，部分阅读器会将它收在回复列表。页脚右侧额外的蓝色下划线与 02 原来共用外观，必须保持蓝色。核对 01 的正文、作者和回复仍在。

### 非高亮注释不透明度复测

沿用第 21 节的构建和渲染依赖。常规检查覆盖画布绘图指令和应用的保存、重新打开及撤销重做。以下独立实验还会检查对象、外观、墨迹折点和整页像素。加 `--export` 可保留十份阶段文件，去掉该参数则使用临时目录。

```bash
python3 -B scripts/check-annotation-restyle.py --opacity --export opacity-results
```

`standalone` 是独立便签，`thread` 为带回复和共享外观的样本，文件名末尾数字是不透明度百分数。输出四列依次为下划线、删除线、墨迹和便签相对原始 100% 的色差比例。[实验结果和建议](annotation-restyle.md#非高亮注释的五档不透明度)。

**真机验收**。编号按页面印刷的行号，前两项用[原件](../test_samples/annotation-roundtrip.pdf)的副本。

1. 01 高亮的菜单应显示 67.5%，子菜单仅显示五个百分比，均无勾号。鼠标悬停只改变背景。02 至 05 初始显示 100%，对应档位打勾。通过画布右键和侧栏分别设置 04 墨迹为 35%、05 便签为 50%。撤销只恢复 05，重做后保存重开，核对两项和 01 的原值。讨论串中的回复便签不提供此选项。
2. 缩小到 10% 至 25%，点击 05 靠近右下角的可见区域应打开同一便签，旋转后也可点击。放大时折角比例保持稳定，04 接点不应出现深色圆点或棱角分明的叠色块。[固定 35% 样本](../test_samples/annotation-opacity-35.pdf)也可单独核对外观。
3. 用[千笔样本](../test_samples/dense-ink.pdf)在 100% 左右来回缓慢滚动，观察墨迹是否跟随页面、有无残影或持续停顿。首次加载和改变缩放可能需要重新生成遮罩。样本为 PyMuPDF 生成的外部墨迹，仅供观察，无需编辑。该文件已通过 libqpdf 语法检查，应用回放可读出 1000 条墨迹。
4. [缩放定位样本](../test_samples/ink-zoom.pdf)含 975 条浅色墨迹和 25 个彩色图形。黑色十字印在页面上，红菱形、蓝方框和绿圆环是墨迹。选择一个十字，连续从 100% 放大到约 130% 再缩回，最后停在约 115%。彩色图形应跟随十字，停下后逐步清晰。隐藏注释只留下黑色十字，重新显示后图形应回到原处。无需修改文件。

复测[密集半透明墨迹](annotation-restyle.md#密集半透明墨迹)和[连续缩放](annotation-restyle.md#连续缩放)使用以下命令。第一组输出各场景中位帧的耗时（微秒）、上传纹理数和字节数、缓存张数、绘制批次。第二组输出缩放中位耗时、最大耗时、累计上传张数以及停下后有纹理上传的帧数和最大耗时。

```bash
cargo test --offline -p app --lib dense_ink_frames -- --ignored --nocapture
cargo test --offline -p app --lib dense_ink_zoom -- --ignored --nocapture
```

复测旧版滚动对照时，将 `90c7021` 的 `ink_mask/benchmark.rs` 拷到 `ec48b3c` 的相同位置，在其 `ink_mask.rs` 末尾声明 `#[cfg(test)] mod benchmark;`。复测旧版缩放对照时，将本版的计时文件放到 `90c7021` 对照树，去掉 `masks.set_previewing(preview)`，并将 `dense_ink_zoom` 内传给 `paint_ink` 的线宽改为 `2. * zoom`，以适配旧版按屏幕单位接收线宽的接口。

## 22. 样式保存与整理副本

以下两项独立进行。各自复制一份[改动前样本](../test_samples/annotation-restyle-before.pdf)，用本程序打开副本。编号按样本页面行号。

1. 右键把 02 下划线改为红色，修改其正文并提交，Ctrl+S。连续撤销两次，保存，再连续重做两次，保存并重开。颜色与正文应一起恢复，页脚共用旧外观的蓝色下划线始终不变。用 Acrobat 或 Okular 打开最终文件，核对 02 的颜色和正文。Okular 没有显示 01 的回复时可用 Acrobat 复核。
2. 将 04 墨迹线宽改为 6 pt，保存。改为 1 pt，再保存。执行「文件 → 整理副本…」。当前窗口应仍为原文档。手动打开整理结果，04 应保持细线，其他注释不变。再修改 04 的颜色，保存并重开，核对颜色、线宽和正文。

## 23. 关联注释的样式

复制[样本](../test_samples/annotation-restyle-before.pdf)，用本程序打开副本。编号按页面行号。全程只改注释样式，保留普通正文。

1. 右键把 01 高亮改为红色，不透明度选 50%，Ctrl+S。05 便签仍为原色。从讨论串浮窗的 05「⋯」菜单将其改为蓝色，保存。撤销一次应只恢复 05 原色，重做并保存，重开后两项颜色及 01 的不透明度保持。页脚锁定下划线仍不能改色。
2. 使用 Acrobat 对照打开原件和保存的副本，核对 01 的正文、作者、05 回复归属以及原件中可见的富文本格式。原件未显示粗体时无需凭外观推断格式是否丢失，自动化测试单独比对原始富文本。Okular 可以核对高亮，回复可见性以 Acrobat 为准。

## 24. 已有回复的讨论串

1. **多级讨论和链接**。打开[多级样本](../test_samples/annotation-threads.pdf)，开启 Markdown。首行高亮旁应显示 `+5`，点击后在一个浮窗中看到父项与回复。折叠 Alex 的第一条回复，点击父项的 `Jump to the final check`，分支应展开并滚动到 `Boundary check`，短暂突出该条。点击页面中段下划线应复用同一浮窗并定位 Sam 的回复。底部独立便签应另开一个浮窗。侧栏搜索 `Boundary check` 应仅计一次匹配，同时列出上级。
2. **分离和重叠**。打开[分离样本](../test_samples/annotation-restyle-before.pdf)，05 原位置应无独立图标，01 的讨论串中能找到它。若有 Acrobat 返存件，点击 01 高亮与「保留回复」重合处，应打开同一讨论串，原来独立的 05 仍可单独打开。两种情况下都可双击回复或点铅笔图标确认编辑对象，再取消。阅读、定位、折叠和取消均不产生未保存标记。

自动测试覆盖实际鼠标事件、回复草稿、跨保存撤销、断链、分组和循环。Acrobat 返存件不随仓库提供，可另用本地文件执行附加测试。测试仅读取临时副本。

```bash
PDF_READER_ACROBAT_THREAD=/path/to/tmp_adobe_change-1.pdf cargo test -p app --lib overlapping_acrobat_reply -- --ignored
```

## 25. 讨论串布局与返存检查

### 讨论串布局

在本阅读器打开 A，点击高亮旁的 `+5`。从默认宽度缩到最窄，再拉宽，分别检查 Markdown 开启和关闭时的效果。各级作者紧跟色点，铅笔、链接、更多菜单按列右对齐，正文换行后末尾可见。第三级与第四级允许同一缩进。点击最后一条 Lin 回复的铅笔应打开含 `Boundary check` 的正文，取消后点该条链接图标，复制的链接应以 `/1700000000000105` 结束。阅读、复制与取消不产生未保存标记。

在浅色和深色主题下分别悬停回复的「⋯」，等提示出现后再点击。提示应与正文、菜单明显分色。点击后菜单沿用原主题，关闭后悬停标题栏图标仍能查看说明。

### 对照样本

编号采用注释标识末两位。01 是 Lin 的高亮，02 至 05 是文字回复，06 是 Sam 的下划线回复，07 是位于「03 / INDEPENDENT NOTE」旁的独立便签。箭头从父项指向回复。

| 样本 | 文字回复位置 | 关联关系 |
|---|---|---|
| [A 重叠](../test_samples/annotation-threads.pdf) | 四个图标重叠于 01 | 01 → 02 → 03 → 04 → 05，01 → 06 |
| [B 分离](../test_samples/annotation-threads-separated.pdf) | 页底标号 02 至 05 旁各一个 | 与 A 相同 |
| [C 平级和多级](../test_samples/annotation-threads-siblings.pdf) | 与 B 相同 | 01 → 02 → 03，01 → 04 → 05，01 → 06 |

- 在 Firefox、Evince 或 Chromium 中可用 B 对照 A，观察分开后能否分别点开四条回复。只记录实际可访问的内容。本阅读器仍将它们收进高亮的讨论串。
- **返存优先用 C**。每款阅读器从全新副本开始。仅将 07 的正文 `Independent note. No parent.` 全选替换为 `Checked`，保存为独立 PDF。不要打印为 PDF 或扁平化。保留仓库原件。若阅读器禁止编辑，记录版本和限制即可。
- 核对 Acrobat、Foxit、Okular 的返存件，可一次传入同一样本的多份文件。使用 Python 3 和 PyMuPDF 1.24.3 以上版本。脚本仅读取文件。

```bash
python3 scripts/check-annotation-threads.py C acrobat.pdf foxit.pdf okular.pdf
python3 scripts/test_annotation_threads.py
```

第一行只填已有的返存件。若用其他样本，把 C 改为对应字母。第二行独立运行脚本自测。检查器按 `/NM` 配对，核对类型、`/Contents`（统一换行）、作者、`/IRT` 和普通回复类型。允许对象号重排、缺省的 `/RT /R` 和附加弹窗。07 作者变化只提示。位置与外观的判断见[返存几何](#27-注释菜单与返存几何)。检查范围不含富文本样式、外观流内容和客户端的可见性。反馈时附阅读器版本和输出即可。

### 跨阅读器验收记录

人工验收覆盖 A、B、C 三份样本。以下为所测客户端的表现，未记录具体版本。

| 阅读器 | B 和 C 的页面表现 |
|---|---|
| 本阅读器 | 保留顶层高亮、Sam 的下划线和独立便签。页底四条文字回复归入高亮讨论串。C 中 04 的父项改为 01，05 随 04 一起移动 |
| Firefox、Evince、Chromium | 分开图标后可以从页底访问文字回复，说明重叠样本中无法逐条点击并不能证明回复已丢失 |
| Okular | 主视图能点开的为 Sam 的下划线和独立便签。C 的首级回复比 B 多一条 |
| Acrobat、Foxit | 页底文字回复没有单独图标 |

Acrobat、Foxit、Okular 分别在 A、B、C 上仅修改独立便签 07。人工验收使用小写 `checked`，本地脚本同步调整了 07 的预期正文。9 份返存件均通过 7 条标识、预期正文及 5 条父子关系的检查。Acrobat 的 3 份返存件均提示 07 作者变化。此结果只覆盖修改独立便签的情形，未验证这些客户端新增、删除或重排讨论串成员后的保存行为。

## 26. 新建多级回复

以下两项独立，分别使用[样本 D](../test_samples/annotation-replies.pdf)的新副本。该样本使用本程序 `--writeback` 一次写入全部七条。01 是高亮，02 至 06 均为文字回复。两支分别为 01 → 02 → 03 → 04 和 01 → 05 → 06。07 是独立便签。

1. **创建、分支和保存**。打开 07，在浮窗或侧栏点「回复」，输入内容后取消并放弃草稿，应无空回复和未保存标记。再回复 07 为 A，回复 A 为 B，再回复 07 为 C。每次用 Ctrl+Enter 提交，最后统一 Ctrl+S。07 应显示 `+3`，A 与 C 同级，B 的直接上级为 A。A 不可删除。撤销 C、保存、重做 C、再保存，重开后仍为这两支。命中 B 的侧栏搜索应能展开并定位到 B。
2. **外部返存**。用 Acrobat、Foxit 或 Okular 打开未经修改的 D。观察两支的显示与阅读器有无报错。在每份独立副本中只把 07 正文替换为 `Checked`（大写 C），另存后执行下列命令，参数只填实际返存件。预期保留 7 个标识、5 条关系和约定正文。07 作者变化只提示。检查器不验证阅读器界面是否展示全部层级。

```bash
python3 scripts/check-annotation-threads.py D acrobat.pdf foxit.pdf okular.pdf
```

PyMuPDF、Poppler 和 libqpdf 分别修改 07 并重存后已通过检查。PDFium 读回、另存为、整理副本、权限和拒绝异常引用由工作区测试覆盖。以下命令还会倒序写入五类新父项和多级回复，比较写回和整理副本前后的全部 29 个标识与 22 条关系。未指定写回程序时仅运行检查器自测。

```bash
cargo build -p app
PDF_READER_WRITEBACK_EXE=target/debug/app python3 scripts/test_annotation_threads.py
```

## 27. 注释菜单与返存几何

**菜单验收**。用[样本 D](../test_samples/annotation-replies.pdf)的副本，分别打开 01 的画布右键菜单和侧栏「⋯」，再打开讨论串中 02 的「⋯」。另用右键打开侧栏 01 的菜单。仅画布省略「跳到位置」，侧栏两种入口应相同，讨论串也应保留定位。各菜单的按钮背景铺满行，点击「回复」靠近右边缘的空白处应对选中项打开回复编辑器，取消即可。各处均应显示灰色的「删除注释（存在下级回复）」，悬停可读到「该注释还有回复，请先删除下级回复」，点击不会删除或产生未保存标记。04 和 07 应显示可用的「删除注释（可撤销）」。在 04 点「编辑正文」，确认目标为 04 后取消。在[权限样本](../test_samples/annotation-permissions.pdf)的 02 和 03，分别确认禁止删除和正文锁定不影响另一项被允许的操作。建议在浅、深主题各检查一次。

**状态列验收**。打开[侧栏样本](../test_samples/annotation-sidebar.pdf)，观察第 1 页只读、禁止删除和正文锁定行。缓慢拖窄侧栏，这几行的正文可用区域应等宽，状态文字靠右，同时变为图标。无状态的 `A plain comment` 可使用状态列空间。在「最近修改」中搜索 `Original 04` 再清空，状态列应保持原宽。展开样本 D 的多层回复，确认缩进不会单独触发某一行切换图标。

**只读检查**。对照原样本与只改 07 为 `Checked` 的返存件，命令同第 26 节。检查器仅用于同版面、同坐标系的这些单页样本，按 PDF 字典中的原始坐标比较，避免把 PyMuPDF 自动计算的显示边界当成移动。各坐标允许 0.5 pt 的差异。

- 高亮、下划线和删除线检查 `/QuadPoints` 的数量、顺序及坐标。四边形改变或丢失会报错。外接矩形单独改变只提示。
- 便签使用 `/Rect` 的左上角（最小 x、最大 y）作为锚点，锚点移动超出容差时报错，宽高改变只提示。缺失或无效几何不能通过。
- `/AP/N` 的新增或移除只提示，不比较外观流的具体内容。重复的外观提示按编号合并。其他字段仍按第 25 节核验。检查不等同于全文件验证。

**样本 D 人工验收**。多级创建、分支、撤销、重做、重开和定位通过。仅改独立便签后，三种阅读器均通过原有的标识、关系和正文检查。下表区分阅读器的界面表现与用新版脚本复核的实际文件。

| 阅读器 | 讨论串展示 | 返存文件核对 |
| --- | --- | --- |
| Acrobat | 侧栏按 01 至 06 排列，页面打开 01 时平铺回复 | 07 作者变化。高亮外接矩形变化，四边形相同。便签由 18 pt 变成 24 pt，左上角不变。七条均新增正常外观 |
| Foxit | 侧栏顺序相同，页面打开 01 时呈树状 | 高亮原始矩形和四边形不变。便签由 18 pt 变成 20 pt，左上角不变。七条均新增正常外观 |
| Okular | 侧栏可见 01、02、05、07，页面 05 弹窗还显示 01 和 02 的正文 | 依据人工返存检查，未用新版脚本复核该文件 |

另有 Evince 48.4 在样本 A 的窗口操作中崩溃的报告，栈顶为 `gtk_window_get_size`，缺少稳定复现步骤及符号化的调用栈。尚未确定触发条件。

## 28. PDF 有效版本与注释权限

将两个样本复制到空目录，避免修改仓库样本。文件头均为 PDF 1.4，页面正文包含 `/Version /1.7`，标题包含 `/Version /2.0`。两份文件各有一条正文为 `Original note` 的便签。

1. 打开[文件头样本](../test_samples/version-header.pdf)。信息栏应提示低于 1.5。便签可读，尝试画墨迹不会留下新注释或未保存标记。添加文字预览并保存，重开后预览仍在，PDF 字节不变。
2. 切换到[目录升级样本](../test_samples/version-catalog.pdf)。它在第一份文件后追加了声明 1.7 的目录修订。应可画墨迹并原地保存。重开后原便签和新墨迹均在，切回第一份文件仍然只读。

自动测试另覆盖字段转义、目录替换和移除、压缩对象、重号便签的原样复制。两份样本已通过 libqpdf 语法检查。

## 29. 长讨论串性能与定位

生成可丢弃的单页样本，根便签位于页面左上方。50 个分支各含 20 层回复，共 1,001 条注释，正文从 `Post-0000` 到 `Post-1000`。

```bash
d=$(mktemp -d)
cargo run -p app -- --sample long-thread "$d/thread.pdf"
cargo run -p app -- "$d/thread.pdf"
```

1. **滚动和跳转**。打开根便签，滚动浮窗并折叠、再展开第一个分支。缩窄浮窗，在注释侧栏搜索 `Post-1000`，应仅匹配一条，并显示通往它的上级。点中末条后应在原浮窗看到它。点击「回复 Reader 5」应定位到 `Post-0999`。放宽浮窗再试。允许滚动条随实际高度微调。检查有无持续空白、正文重叠、无法抵达目标或长时间冻结。
2. **侧栏刷新**。给 `Post-1000` 新增回复 `tail-check`。侧栏搜索 `tail-check` 应匹配一条。将焦点移回画布，撤销后应没有匹配项，重做后应恢复。清空搜索，核对它仍直接属于 `Post-1000`。无需保存或用第三方阅读器检查。

命令行复测需要 PDFium，计时不包括生成及打开文件。建议固定单一可用 CPU，关闭其他高负载任务。

```bash
CARGO_PROFILE_DEV_DEBUG=0 cargo test --offline --locked -p app --lib long_thread_costs -- --ignored --nocapture
```

[测量说明和结果](architecture-review.md#长讨论串性能)。`THREAD` 每项输出本进程内的中位数（微秒）和次数。独立的 `HISTORY` 使用 4 KiB 历史上限，记录连续添加并删除 200 条回复后剩余的注释数、父子关系数、关系表容量、历史条数、历史估算字节数和裁剪条数。正式版默认历史上限仍为 64 MiB。

## 30. 注释收尾复查

两项独立进行。操作前请让画布获得键盘焦点，避免撤销只作用于输入框。

1. 在[样式样本](../test_samples/annotation-restyle-before.pdf)的副本中，按 Ctrl 拖动 04 墨迹，改成另一种颜色，回复该墨迹，再回复刚添加的回复。保存后连续撤销四次，依次撤销第二层回复、第一层回复、改色、移动。墨迹应回到原位置和原颜色。再次保存，重做四次，保存并重开，确认位置、颜色、两层直接回复关系都恢复。多级讨论串不提供新的样式编辑。
2. 打开[加密样本](../test_samples/annotation-encrypted.pdf)，密码为 `reader`。可读到便签 `Original note`，信息栏提示注释只读，注释工具不可用，便签不能编辑、删除或回复。无需点击灰色按钮。切换到普通可写文件，确认可正常添加便签。

加密样本由 PyMuPDF 创建，仅含一页测试文字和一条便签。签名字段由[测试代码](../crates/backend-pdfium/src/fixtures.rs)生成，自动检查覆盖签名计数、重号保护与复制。无需提供个人签名文件。

## 31. 加密文档的预览与引用点

使用[加密样本](../test_samples/annotation-encrypted.pdf)和[配套数据](../test_samples/encrypted-preview.json)。数据文件内预置了两条预览和一条页内链接。以下命令另备一份未加密的低版本 PDF，方便测试切换。

```bash
d=$(mktemp -d)
cp test_samples/annotation-encrypted.pdf "$d/book.pdf"
cp test_samples/encrypted-preview.json "$d/book.pdf.json"
cp test_samples/version-header.pdf "$d/plain.pdf"
echo "$d"
cargo run -p app -- "$d/book.pdf"
```

1. **首次保存和重开**。输入密码 `reader`。编辑「文字笔记」的正文并用 Ctrl+Enter 提交，再修改「标题截图」的浮窗尺寸。按 Ctrl+S，确认提示 JSON 和备份为明文。先取消，星号应保留。再次按 Ctrl+S，保持「以后不再提示」未勾选，点「继续保存」。再新增一条文字预览并保存，同一次打开不再提示。切换至 `plain.pdf` 后再打开 `book.pdf`，确认正文、尺寸、新条目均保留。PDF 注释仍只读，另存为和整理副本不可用。
2. **切换前保存**。在重开的 `book.pdf` 中修改预览标题，直接切换到 `plain.pdf`。确认「有未保存的改动」里有明文提示，点「保存并继续」。重新打开 `book.pdf`，检查新标题。退出后在同一终端运行下方命令，PDF 比较应无输出且成功，JSON 应能看到新标题。

```bash
cmp "$d/book.pdf" test_samples/annotation-encrypted.pdf
cat "$d/book.pdf.json"
```

如果之前已勾选「以后不再提示」，先在「文件」菜单恢复明文保存提示。自动测试另覆盖旧版升级、重新关联、重建、取消、失败重试、记住偏好、损坏存档及原件冲突。

## 32. 文档计时与阅读方向

1. 将一份多页 PDF 复制到两个新的路径 A 和 B。打开 A，选择横向排版并勾选「横向滚动」。切到 B 应为纵向排版、未勾选。给 B 只勾选「横向滚动」，确认页面仍纵排。重启后再次打开两份文件，各自设置应保留。更改方向不应提示文档未保存。若使用旧偏好文件，已有记录会先继承旧滚轮设置。
2. 在 A 上另存并切换到 C。C 初始沿用 A 的两项选择，取消 C 的横向滚动，重开 A 仍应勾选。原地写回 PDF 后方向保持。
3. 按[本地计时](diagnostics.md#文档操作计时)启动工作副本，分别打开、写入一笔墨迹并保存、另存为。确认 `[timing]` 有 `Open`、`Save`、`SaveAs` 记录，绘制后有 `first_content_ms`。只改自定义预览并原地保存应显示 `Notes`，无需等待另一条首次绘制记录。关闭环境变量后这些行应消失。

自动测试覆盖实际工具栏点击、同内容不同路径、旧字段迁移、延迟恢复、保存后重开、计时开关和阶段顺序。手工主要观察滚轮实际移动方向与窗口首次显示。首轮测量不需要提供 PDF 或其他终端日志。

## 33. 后台打开与取消

用 `PDF_READER_TIMING=1 cargo run --release -p app -- "$pdf"` 打开一份较慢的长文档，另备小文件工作副本 A。仅对副本进行编辑。

1. 窗口先出现，超过约 200 毫秒可见等待动画。扫描时页码递增，移动窗口或改变大小仍可重绘。加载完成后核对页面、链接、注释和阅读位置。小文件可以不出现等待框。窗口日志成功时有 `op=Open status=Ok` 和 `Handoff_ms`。
2. 打开 A，新增一笔但不保存。通过最近文件切到长文档，选择「不保存」，在扫描时按 Esc 或点「取消打开」。确认返回 A，新增笔迹、未保存状态和撤销均可用。重复操作改为在加载中关闭窗口，应再次询问 A 的未保存改动。选择取消退出后仍可继续阅读。

[无窗口交互测试](../crates/app/src/app/document/background/tests.rs)包括延迟显示、任务仍在运行时的输入隔离、错误口令后重试、关闭保护和失效结果。搜索测试覆盖等待旧任务退出及存档选择。回放和测量脚本的直接打开仍同步执行，不包含窗口调度时间。

## 34. 后台保存与关闭

用 `PDF_READER_TIMING=1 cargo run --release -p app -- "$pdf"` 打开一份较慢的、允许修改注释的长文档副本。每项使用独立副本。

1. 画一笔墨迹，按 Ctrl+S。等待期间移动窗口、改变大小，按 Esc 或再次按 Ctrl+S。超过约 200 毫秒后应显示动画和阶段，窗口能重绘，保存不会被取消或重复执行。再画一笔，另存到新路径，等待切换到副本。重新打开原件和副本，分别应有一笔和两笔新增墨迹。检查两次保存各有一行含 `status=Ok` 和 `Handoff_ms` 的操作日志。
2. 新增墨迹后按 Ctrl+S，等待动画出现后关闭窗口。应先完成保存再退出。重新打开确认笔迹已保留。仅改文字预览再保存时，操作可能很快，无需看到等待框。

[后台保存测试](../crates/app/src/app/save/background/tests.rs)覆盖输入隔离、最小化时关闭、重复关闭、保存失败重试和副本未写笔记时的继续确认。[提交后核验测试](../crates/app/src/app/save/job.rs)在真实写回后使用不匹配的注释快照，检查 PDF 和 JSON 都回到原内容，内存编辑仍可重试。

## 35. 文档解析缓存

1. 用 `PDF_READER_TIMING=1 cargo run --release -p app -- "$pdf"` 打开一份未加密、注释稀疏的长文档副本。在「文件」里清空文档解析缓存，退出。用同一命令连续打开两次，期间正常退出，不编辑文件。第一次应为 `cache=miss`，第二次应为 `cache=hit` 和 `scan=cached`，检查 `skipped_pages`。核对书签、内部链接跳转、旋转页选字和已有注释。
2. 在第二次打开的文件中新增一笔并保存。`op=Save` 应保留全量扫描。退出再打开，新笔迹应存在，原有注释和自定义预览保持正常。对照 `PDF_READER_CACHE=0` 的结果。若全部页面都必须加载或索引无法完整配对，允许始终走全量扫描。

可复跑[无窗口对照](../crates/app/src/app/document/cache/tests.rs)。在已配置 PDFium 的仓库根目录执行以下命令，样本与缓存均在临时目录。每份样本预热一次后跑六轮。各行 `CACHE` 依次列出样本名、轮次、禁用、首次写入、再次打开的耗时（微秒）、跳过页数以及缓存字节数。测量止于候选会话核验，不含窗口安装和首帧。

```bash
cargo build --offline -p app
PDF_READER_WRITEBACK_EXE="$PWD/target/debug/app" cargo test --offline -p app --lib navigation_cache_benchmark -- --ignored --nocapture
```

## 数据保存的连续操作验收

仅用可丢弃的副本。每项在独立目录从头开始。准备一个可正常加墨迹的未加密、未签名 PDF（例如生成的 `scripts/replay/a4_3p.pdf`），复制成 `A.pdf`。另备一个页数不同的 `B.pdf` 和一个空文件 `坏.pdf`。开始时不要带旧 JSON。可以在文件菜单打开备份选项。

**验收标准**：以下六项全部通过。每次要求“重开”时，彻底退出阅读器，用新进程打开指定路径，分别核对画布、注释列表和侧栏「自定义preview」里的标题、正文。不要只看状态栏。画完墨迹后按 Esc 退出工具，编辑正文后先按 Ctrl+Enter 提交，使用 Ctrl+S 时先让画布获得焦点。拖放不可用时可在 X11 或 Windows 上做第 2 项。

| 编号 | 操作 | 必须看到的结果 |
| --- | --- | --- |
| 1 混合撤销 | 在 A 画一笔并保存。不要退出，Ctrl+Z 撤销这笔，新增文字预览「甲」，正文「保留」。保存并重开 A。 | 撤销后墨迹消失，「文件」出现星号。新建预览后星号仍在。保存后星号消失。重开为 0 条注释，预览甲仅一条，正文正确。 |
| 2 切换失败 | 在 A 第 1 页画一笔并保存。拖入坏.pdf，看到错误后在 A 第 2 页再画一笔。保存并重开 A。 | 失败后路径仍是 A，第一笔与撤销历史都在。第二笔出现后有星号，保存不能提示无改动。重开两页各有一笔。 |
| 3 另存为失败与重试 | 在 A 加一笔和预览「乙」。在 B 旁新建名为 `B.pdf.json` 的**文件夹**。另存为 B，勾选覆盖、写入原和新数据文件。失败后取消，另存到不存在的 C，仅写新数据文件。 | 第一次必须报错并停留在 A，编辑和星号仍在。B 文件内容不变，A 旁没有新增 JSON。第二次切换到 C。重开 C 有墨迹和乙，重开 A 无两项改动。 |
| 4 两个窗口冲突 | 在 A 建文字预览「旧」并保存。再启动第二个进程打开 A。第一个进程改正文为「甲」并保存，第二个改为「乙」后保存。第二个进程改用另存为 C，只写新数据文件。 | 第二个进程原地保存必须被拒绝，星号仍在。重开 A 是甲，C 是乙。两个文件不能互相覆盖。 |
| 5 损坏存档 | 阅读器退出时给 A 配一个只含 `{bad` 的 `A.pdf.json`。打开 A，新建文字预览，尝试保存，然后另存到 C，只写新数据文件。 | A 可阅读，提示数据文件受保护。原地写数据失败，原 JSON 内容仍是 `{bad`。重开 C 能看到新预览。 |
| 6 关闭与备份 | 开启原地备份，在 A 添加一笔和文字预览「旧」，保存。再画一笔并把标题改为「新」。关闭时先取消，再关闭并选择「保存并继续」。 | 取消后编辑仍在。重开 A 有两笔和「新」。把最后一轮 PDF、JSON 的 .bak 副本分别复制为另一目录的 `A.pdf` 和 `A.pdf.json`，重开应为一笔和「旧」。 |

失败时停止在该副本上继续保存，保留 PDF、JSON、备份和错误截图。反馈「编号、系统、版本、最后一步、预期、实际、星号是否还在」。仅提供可分享的测试样本。
