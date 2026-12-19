# 写回 PDF

把内存里的注释写成**真正的 PDF 注释**（不是旁挂 JSON）。读回见 [readback.md](readback.md)。

## 1. 为什么在子进程

主进程有渲染线程，PDFium 的裸 FFI 与 `pdfium-render` 并行不安全。因此写回/整理都由
`app` 以子进程执行：

```text
app（编排） --job.json--> app --writeback（子进程，裸 FFI） --输出--> app（校验 → 原子替换）
```

- 子进程入口：`app --writeback <job.json>`；整理副本：`app --compact <in> <out>`。
- 子进程只做 PDF 对象操作 + 一次冒烟渲染，不创建窗口。
- 测试可用 `PDF_READER_WRITEBACK_EXE` 指定子进程可执行文件（回放测试进程本身不处理 `--writeback`）。

## 2. 写什么

| 注释种类 | PDF 对象 | 关键字段 |
| --- | --- | --- |
| 高亮 | `/Subtype /Highlight` | `/QuadPoints`、`/C`、`/CA`、**不写 `/AP`** |
| 下划线 | `/Subtype /Underline` | `/QuadPoints`、`/C`、`/AP`（线段 Form） |
| 删除线 | `/Subtype /StrikeOut` | `/QuadPoints`、`/C`、`/AP`（线段 Form） |
| 墨迹 | `/Subtype /Ink` | `/InkList`、`/BS /W`、`/AP`（PDFium 路径对象生成的 Form） |
| 便签 | `/Subtype /Text` | `/Rect`、`/Contents`、`/Name /Comment`、`/C`、`/CA`、**不写 `/AP`** |

所有新旧注释统一写：

- `/NM (pd-fr:<id>)`：幂等标记，读回按它恢复 id；job 里的 `id` 是 JSON number，
  经过 f64 解析，因此 **id 必须 < 2^53**（应用的新注释分配器已保证；内部注释改样式/移动
  也保持同一个 id）；
- `/Contents <UTF-16BE>`：正文（可空）；
- `/T`：作者（优先内存里的作者，否则环境变量/系统用户）；
- `/M`、`/CreationDate`：修改/创建时间（PDF 日期串，带时区）；
- `/P <页对象>`：所属页；`/F 4`：可打印。

外观约定：

- **`/QuadPoints` 每个 quad 的 8 个数字之间和末尾都必须有空白**；漏掉末尾空格会让
  相邻 quad 的数字粘成坏 token（高亮/下划线位置错乱）。新注释统一用
  `pdf_patch::push_quad_points`。
- 高亮不写 AP，让阅读器按 `/QuadPoints` 半透明合成（写 AP 会盖住文字）；
- 下划线/删除线写线段 Form；墨迹用 PDFium 路径对象生成带 `/Resources`/`/Matrix` 的 Form；
- 便签靠阅读器自己画图标，不写 AP；
- 透明度写 `/CA`（读回据此还原，见 [readback.md](readback.md)）。

## 3. 新增 / 更新 / 删除

写回任务携带三组数据：

1. **新注释**：没有 PDF 对象号的注释（`pdf_ref = None`）→ 新建对象并追加到页 `/Annots`。
2. **对象更新**：已有对象号的正文修改 → 对同 `(num,gen)` 追加新版本（`/Contents`、`/M`、`/T`）。
  不重建对象，避免 id 漂移。
3. **删除**：对象号不再被任何注释引用的（被删、改样式/移动后重建、重复 id 清理）→
  追加页对象，把对应引用从 `/Annots` 去掉。

幂等性：同一 id 重复保存不会叠加对象——已有 `/NM = pd-fr:<id>` 的对象要么被更新、要么被删除；
`/Annots` 里同一 id 的多份历史对象在保存时清理，读回取**最后一份**。

外部注释（没有 `pd-fr:` 标记）：

- 几何/颜色只读；
- 改正文/删除会写回对应对象（正文更新走对象号；内联注释走 `/Annots` 位置更新/删除）；
- 不会把外部注释“变成自有注释”。

## 4. 保存模式

统一入口 `app::write_document`（见 [architecture.md](architecture.md) §4.5）：

| 模式 | 临时文件位置 | 替换 | 额外 |
| --- | --- | --- | --- |
| 原地保存 | 源文件旁边 | `rename` 覆盖源文件 | 写原 PDF 或原 JSON 前核对源 PDF 内容，可选备份，重开成功后才切换会话 |
| 另存为 | 目标目录 | `rename` 覆盖目标 | 可覆盖已存在目标（需确认）；写源/目标 `.json` |
| 另存到原路径 | 同原地保存 | 同原地保存 | 需明确确认，同样禁止覆盖外部修改 |

写回子进程以打开时的 PDF 快照为输入。原路径内容发生变化或无法核验时，另存到新路径并只写新数据文件。
副本包含打开时的文档和本次编辑。外部版本保留在原处，程序不合并两份修改。

有配套数据文件时，原地写注释也会更新 JSON 内的 `pdf_sha256`。另存时勾选两份数据文件，原件记录打开时的指纹，副本记录写回完成后的指纹。
手动关联后首次写原 JSON（含另存时勾选同步原件），或确认重建时，始终独立备份旧 JSON。备份失败时不替换任何文件，普通 PDF 备份仍由设置控制。
另存为时，若目标旧存档和原来的目标 PDF 不配套，禁止覆盖该存档。未勾选写入新数据文件时，也不能在副本旁留下无法匹配的旧存档。

写回流程分阶段校验 PDF。

- 重开时核对目标与暂存结果的完整内容，检查页数、尺寸、原点和旋转一致。
- 注释数量与任务一致（删除/新增分别核对）；
- 至少渲染一页做冒烟检查（打不开/渲染失败即失败）。

替换前校验失败会停止写入。替换后重开失败会按反序回滚，旧会话保留编辑。若目标又被其他程序修改，回滚会保留外部版本并报告已有恢复副本的位置。

## 5. 文件对象层面的注意点

- 增量写回追加经典 xref 表 + trailer `/Prev`；不重写整个文件。
- 追加的 xref trailer `/Size` 必须覆盖原文件所有对象，包括 xref stream 自身；
  只沿用上一个 trailer 的 `/Size` 会写出 `Size < 最高对象号+1` 的非法增量，
  Adobe 会在多次保存后拒绝页面/注释。
- 页面对象以追加新版本的方式修改 `/Annots`，旧版本仍在历史链里。
- `/Length` 等流长度必须精确；写 AP 时由 PDFium 生成流对象。
- 注释的 `/Rect` 必须覆盖外观（下划线会向下扩 `UNDERLINE_GAP`，否则 AP 被裁剪）。
- 加密文档拒绝写入；签名由整理副本拒绝（见 `pdf_compact`），普通写回只追加对象，不动签名块。
- “能打开”不等于“可写回”：PDF 可以用空用户密码加密，阅读器无需输入密码即可打开，
  但权限可能禁止修改注释；本程序对所有加密文档统一拒绝写回，不绕过权限。

- 若平台或其他应用锁定文件，替换报错并保留旧会话。不会先删除目标来重试。多文件提交失败时按逆序尝试恢复，期间若目标又被修改会保留恢复副本并报错。此机制不保证断电原子性。

## 6. 命令行与排查

```bash
cargo run -p app -- --writeback /tmp/job.json   # 子进程入口（通常由应用调用）
cargo run -p app -- --compact in.pdf out.pdf
```

常见问题：

| 现象 | 检查 |
| --- | --- |
| 写回子进程启动失败 | `app --selftest`；`PDF_READER_WRITEBACK_EXE` 是否指向可执行文件 |
| “PDF 已被其他程序修改” | 内容不同、文件缺失或无法核验，另存为新路径并只写新数据文件 |
| 写回成功但本程序看不到注释 | 读回配对（[readback.md](readback.md)）；`/NM` 是否写对；页 `/Annots` 是否包含对象 |
| 同一注释出现多份 | 旧对象未进 `deletes`；检查 `pdf_ref_changes` 的同 id 分支 |
| 便签在 Okular 可见、本程序不可见 | 读回 subtype `Text(1)`、`GetRect` 与对象号配对 |
| 备份文件 | 设置 `save.backup_in_place` 开启时才有 `<pdf>.bak-<时间>` |

## 7. 测试

- `crates/backend-pdfium/tests/writeback.rs`：对象字段、增量、删除、内联、AP、像素冒烟。
- `crates/backend-pdfium/tests/annotation_meta.rs`：作者/时间、便签读写回、正文更新只刷 `/M`。
- `crates/app/tests/annot_roundtrip.rs`：应用层写回→重开→再写回。
- `crates/app/tests/writeback_cli.rs`：CLI 子进程路径。

## 8. 相关

- 读回与配对：[readback.md](readback.md)
- 保存/另存为/提示状态机：[app-ui.md](app-ui.md) §2
- 整体流程：[architecture.md](architecture.md) §4.5
