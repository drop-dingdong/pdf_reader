//! 测试用 PDF 生成器：**用 Rust 现场拼出一个合法 PDF**，避免把二进制夹具提交进仓库。
//!
//!
//! 位置说明：放在 `backend-pdfium` 的 **lib**（而不是 `tests/`）里，是因为
//! `crates/app` 的回放器（`--replay`）也要用它生成样本，而 `tests/` 里的模块无法跨 crate 复用。
//! 内容只用 std 拼字符串，不需要 PDFium 动态库。
//!
//! 生成的文档包含：
//! * 2 页：第 1 页 612×792、第 2 页 200×400 且带 `/Rotate 90`；
//! * 每页一段文本（标准 Type1 字体 Helvetica，无需嵌入）；
//! * 第 1 页一个指向第 2 页的链接注释；
//! * 一个大纲项（指向第 1 页）。
//!
//! 交叉引用表（xref）的字节偏移在生成时精确计算 —— 手写 PDF 最容易错的就是这里。

/// 生成测试 PDF 的字节。
pub fn two_page_pdf() -> Vec<u8> {
    let content1 = "BT /F1 24 Tf 72 700 Td (Hello World) Tj ET\n";
    let content2 = "BT /F1 12 Tf 20 300 Td (Second page) Tj ET\n";

    let objects: Vec<String> = vec![
        // 1: Catalog（含大纲根）
        "<< /Type /Catalog /Pages 2 0 R /Outlines 8 0 R /PageMode /UseOutlines >>".to_string(),
        // 2: Pages
        "<< /Type /Pages /Kids [3 0 R 5 0 R] /Count 2 >>".to_string(),
        // 3: 第 1 页（含链接注释：跳到第 2 页）
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] \
         /Resources << /Font << /F1 7 0 R >> >> /Contents 4 0 R /Annots [9 0 R] >>"
            .to_string(),
        // 4: 第 1 页内容流
        stream_object(content1),
        // 5: 第 2 页（/Rotate 90）
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 400] /Rotate 90 \
         /Resources << /Font << /F1 7 0 R >> >> /Contents 6 0 R >>"
            .to_string(),
        // 6: 第 2 页内容流
        stream_object(content2),
        // 7: 字体
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_string(),
        // 8: 大纲
        "<< /Type /Outlines /First 10 0 R /Last 10 0 R /Count 1 >>".to_string(),
        // 9: 链接注释（矩形 + 跳转到第 2 页顶部）
        "<< /Type /Annot /Subtype /Link /Rect [72 690 300 730] /Border [0 0 1] \
         /Dest [5 0 R /Fit] >>"
            .to_string(),
        // 10: 大纲项
        "<< /Title (Chapter One) /Parent 8 0 R /Dest [3 0 R /Fit] >>".to_string(),
    ];

    let mut out = String::from("%PDF-1.5\n");
    let mut offsets = Vec::with_capacity(objects.len());
    for (index, body) in objects.iter().enumerate() {
        offsets.push(out.len());
        out.push_str(&format!("{} 0 obj\n{}\nendobj\n", index + 1, body));
    }

    let xref_offset = out.len();
    let size = objects.len() + 1;
    out.push_str(&format!("xref\n0 {size}\n"));
    out.push_str("0000000000 65535 f \n");
    for offset in &offsets {
        out.push_str(&format!("{offset:010} 00000 n \n"));
    }
    out.push_str(&format!(
        "trailer\n<< /Size {size} /Root 1 0 R >>\nstartxref\n{xref_offset}\n%%EOF\n"
    ));

    out.into_bytes()
}

/// 把内容包成流对象（`/Length` 必须等于流数据的字节数）。
fn stream_object(content: &str) -> String {
    format!(
        "<< /Length {} >>\nstream\n{}endstream",
        content.len(),
        content
    )
}

/// 两层嵌套 + 一个平级项的大纲：A > A1 > A1a，以及平级的 B。
///
/// 存在的唯一目的：**钉住大纲的树形遍历**。pdfium-render 的 `bookmarks().iter()`
/// 是整棵树的先序遍历（深处节点会被祖先的递归再收集一次），
/// 只有 `root()` + `next_sibling()` + `iter_direct_children()` 才是"每个节点恰好一次"。
pub fn nested_outline_pdf() -> Vec<u8> {
    let page = |content: u32| {
        format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] \
             /Resources << /Font << /F1 7 0 R >> >> /Contents {content} 0 R >>"
        )
    };
    let objects: Vec<String> = vec![
        "<< /Type /Catalog /Pages 2 0 R /Outlines 8 0 R >>".to_string(),
        "<< /Type /Pages /Kids [3 0 R 5 0 R] /Count 2 >>".to_string(),
        page(4),
        stream_object("BT /F1 12 Tf 20 100 Td (Page one) Tj ET\n"),
        page(6),
        stream_object("BT /F1 12 Tf 20 100 Td (Page two) Tj ET\n"),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_string(),
        "<< /Type /Outlines /First 9 0 R /Last 12 0 R /Count 4 >>".to_string(),
        "<< /Title (A) /Parent 8 0 R /Next 12 0 R /First 10 0 R /Last 10 0 R /Count 2 \
         /Dest [3 0 R /Fit] >>"
            .to_string(),
        "<< /Title (A1) /Parent 9 0 R /First 11 0 R /Last 11 0 R /Count 1 \
         /Dest [3 0 R /XYZ 0 500 null] >>"
            .to_string(),
        "<< /Title (A1a) /Parent 10 0 R /Dest [5 0 R /Fit] >>".to_string(),
        "<< /Title (B) /Parent 8 0 R /Prev 9 0 R /Dest [5 0 R /Fit] >>".to_string(),
    ];

    let mut out = String::from("%PDF-1.5\n");
    let mut offsets = Vec::with_capacity(objects.len());
    for (index, body) in objects.iter().enumerate() {
        offsets.push(out.len());
        out.push_str(&format!("{} 0 obj\n{}\nendobj\n", index + 1, body));
    }
    let xref_offset = out.len();
    let size = objects.len() + 1;
    out.push_str(&format!("xref\n0 {size}\n"));
    out.push_str("0000000000 65535 f \n");
    for offset in &offsets {
        out.push_str(&format!("{offset:010} 00000 n \n"));
    }
    out.push_str(&format!(
        "trailer\n<< /Size {size} /Root 1 0 R >>\nstartxref\n{xref_offset}\n%%EOF\n"
    ));
    out.into_bytes()
}

/// 一页"整页黄色 + 蓝色文字"的 PDF（200×200 pt）。
///
/// 存在的唯一目的：**钉住颜色通道顺序**。红蓝对调时，黄底会变成青色、蓝字变成红色，
/// 而灰度样本完全看不出来。
pub fn colored_page_pdf() -> Vec<u8> {
    let content = "1 1 0 rg 0 0 200 200 re f\n0 0 1 rg BT /F1 20 Tf 20 100 Td (Blue) Tj ET\n";
    let objects: Vec<String> = vec![
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] \
         /Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R >>"
            .to_string(),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_string(),
        stream_object(content),
    ];

    assemble_pdf(objects)
}

/// 两条内联便签与一条含两笔的间接墨迹，用于跨保存的撤销和重做。
pub fn annotation_identity_pdf() -> Vec<u8> {
    assemble_pdf(vec![
        "<< /Type /Catalog /Pages 2 0 R >>".into(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 595 842] /Resources << >> /Contents 4 0 R /TestDict << /Annots [] >> /Ann#6Fts [ \
        << /Type /Annot /Sub#74ype /Te#78t /Rect [80 720 100 740] /Conten#74s (alpha) >> \
        5 0 R \
        << /Type /Annot /Subtype /Text /Rect [80 620 100 640] /Contents (beta) >> ] >>".into(),
        stream_object("q Q\n"),
        "<< /Type /Annot /Subtype /Ink /Rect [165 465 425 555] /InkList [[200 550 390 550] [170 470 420 470]] \
        /BS << /W 4 >> /C [0.1 0.25 0.8] /#43ontents (two strokes) /T (Writer) /NM (external-ink) >>".into(),
    ])
}

/// 第一页有一条无法构造几何的便签，第二页没有任何注释。测试逐页只读保护。
pub fn annotation_index_pdf() -> Vec<u8> {
    assemble_pdf(vec![
        "<< /Type /Catalog /Pages 2 0 R >>".into(),
        "<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 >>".into(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 595 842] /Resources << >> /Annots [5 0 R] >>"
            .into(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 595 842] /Resources << >> >>".into(),
        "<< /Type /Annot /Subtype /Text /Rect [80 720 80 720] /Contents (unreadable) >>".into(),
    ])
}

/// 两页的文本层分别是 İAB 和 İİab。U+0130 小写展开为两个字符。
pub fn search_pdf() -> Vec<u8> {
    let page = |contents| {
        format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 595 842] \
             /Resources << /Font << /F 7 0 R /L 10 0 R >> >> /Contents {contents} 0 R >>"
        )
    };
    // 自带 İ 的竖笔和点。标准 Helvetica 的替代字体不保证包含 Idotaccent。
    assemble_pdf(vec![
        "<< /Type /Catalog /Pages 2 0 R >>".into(),
        "<< /Type /Pages /Count 2 /Kids [3 0 R 5 0 R] >>".into(),
        page(4),
        stream_object("BT /F 48 Tf 92 620 Td (I) Tj /L 48 Tf (AB) Tj ET\n"),
        page(6),
        stream_object("BT /F 48 Tf 92 420 Td (II) Tj /L 48 Tf (ab) Tj ET\n"),
        "<< /Type /Font /Subtype /Type3 /FontBBox [80 0 200 920] \
         /FontMatrix [0.001 0 0 0.001 0 0] /FirstChar 73 /LastChar 73 /Widths [280] \
         /CharProcs << /Idotaccent 9 0 R >> /Encoding << /Type /Encoding /Differences [73 /Idotaccent] >> \
         /Resources << >> /ToUnicode 8 0 R >>".into(),
        stream_object("/CIDInit /ProcSet findresource begin
12 dict begin begincmap
/CIDSystemInfo << /Registry (Adobe) /Ordering (UCS) /Supplement 0 >> def
/CMapName /Search def /CMapType 2 def
1 begincodespacerange
<00> <FF>
endcodespacerange
1 beginbfchar
<49> <0130>
endbfchar
endcmap CMapName currentdict /CMap defineresource pop end end
"),
        stream_object("280 0 80 0 200 920 d1 90 0 100 720 re 80 800 120 120 re f\n"),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".into(),
    ])
}

fn assemble_pdf(objects: Vec<String>) -> Vec<u8> {
    let mut out = String::from("%PDF-1.5\n");
    let mut offsets = Vec::with_capacity(objects.len());
    for (index, body) in objects.iter().enumerate() {
        offsets.push(out.len());
        out.push_str(&format!("{} 0 obj\n{}\nendobj\n", index + 1, body));
    }
    let xref_offset = out.len();
    let size = objects.len() + 1;
    out.push_str(&format!("xref\n0 {size}\n"));
    out.push_str("0000000000 65535 f \n");
    for offset in &offsets {
        out.push_str(&format!("{offset:010} 00000 n \n"));
    }
    out.push_str(&format!(
        "trailer\n<< /Size {size} /Root 1 0 R >>\nstartxref\n{xref_offset}\n%%EOF\n"
    ));
    out.into_bytes()
}

/// 把测试 PDF 写到临时文件，返回路径（供 `Source::Path` 路径测试使用）。
pub fn two_page_pdf_file(name: &str) -> std::path::PathBuf {
    let mut path = std::env::temp_dir();
    path.push(format!("pdfcore-fixture-{name}.pdf"));
    std::fs::write(&path, two_page_pdf()).expect("写入临时 PDF");
    path
}

/// 生成 `page_count` 页、每页 `width × height` 的 PDF。
///
/// 用途：复现"多页 + 高倍缩放"的真实场景（分块渲染、几百页的滚动范围）。
/// 每页都画满横线与边框，保证页面上到处都有"墨"，便于断言渲染结果不是空白。
pub fn many_page_pdf(page_count: usize, width: f32, height: f32) -> Vec<u8> {
    let font_object = 3 + page_count * 2; // 字体对象排在所有页之后
    let kids: Vec<String> = (0..page_count)
        .map(|index| format!("{} 0 R", 3 + index * 2))
        .collect();

    let mut objects: Vec<String> = Vec::with_capacity(page_count * 2 + 3);
    objects.push("<< /Type /Catalog /Pages 2 0 R >>".to_string());
    objects.push(format!(
        "<< /Type /Pages /Kids [{}] /Count {page_count} >>",
        kids.join(" ")
    ));

    for index in 0..page_count {
        let content_object = 4 + index * 2;
        let mut content = format!(
            "0 0 0 RG 4 w 20 20 {} {} re S\n",
            width - 40.0,
            height - 40.0
        );
        let mut y = height - 80.0;
        while y > 60.0 {
            content.push_str(&format!("20 {y} m {} {y} l S\n", width - 20.0));
            y -= 40.0;
        }
        content.push_str(&format!(
            "BT /F1 24 Tf 72 {} Td (Page {}) Tj ET\n",
            height - 120.0,
            index + 1
        ));
        objects.push(format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {width} {height}] \
             /Resources << /Font << /F1 {font_object} 0 R >> >> /Contents {content_object} 0 R >>"
        ));
        objects.push(stream_object(&content));
    }
    objects.push("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_string());

    let mut out = String::from("%PDF-1.5\n");
    let mut offsets = Vec::with_capacity(objects.len());
    for (index, body) in objects.iter().enumerate() {
        offsets.push(out.len());
        out.push_str(&format!("{} 0 obj\n{}\nendobj\n", index + 1, body));
    }

    let xref_offset = out.len();
    let size = objects.len() + 1;
    out.push_str(&format!("xref\n0 {size}\n"));
    out.push_str("0000000000 65535 f \n");
    for offset in &offsets {
        out.push_str(&format!("{offset:010} 00000 n \n"));
    }
    out.push_str(&format!(
        "trailer\n<< /Size {size} /Root 1 0 R >>\nstartxref\n{xref_offset}\n%%EOF\n"
    ));
    out.into_bytes()
}

/// 把多页测试 PDF 写到临时文件。
pub fn many_page_pdf_file(
    name: &str,
    page_count: usize,
    width: f32,
    height: f32,
) -> std::path::PathBuf {
    let mut path = std::env::temp_dir();
    path.push(format!("pdfcore-fixture-{name}.pdf"));
    std::fs::write(&path, many_page_pdf(page_count, width, height)).expect("写入临时 PDF");
    path
}

/// 生成一页 PDF，其 `/MediaBox` 原点**不为 0**（`[20 30 632 822]`）。
///
/// 用途：复现"文本/注释坐标按 MediaBox，而渲染按 MediaBox ∩ CropBox"造成的整体错位。
/// 内容与热区都写在页面坐标 (20,30) 起算的空间里，因此归一化后应当整体减去 (20,30)。
pub fn offset_media_box_pdf() -> Vec<u8> {
    let content = "BT /F1 24 Tf 72 700 Td (Offset box) Tj ET\n";
    let objects: Vec<String> = vec![
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
        // 页面：MediaBox 原点 (20,30)，尺寸仍是 612×792
        "<< /Type /Page /Parent 2 0 R /MediaBox [20 30 632 822] \
         /Resources << /Font << /F1 5 0 R >> >> /Contents 4 0 R /Annots [6 0 R] >>"
            .to_string(),
        stream_object(content),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_string(),
        // 链接热区：写在 MediaBox 坐标系里（y=500 附近）
        "<< /Type /Annot /Subtype /Link /Rect [70 500 300 520] /Border [0 0 1] \
         /Dest [3 0 R /Fit] >>"
            .to_string(),
    ];

    let mut out = String::from("%PDF-1.5\n");
    let mut offsets = Vec::with_capacity(objects.len());
    for (index, body) in objects.iter().enumerate() {
        offsets.push(out.len());
        out.push_str(&format!("{} 0 obj\n{}\nendobj\n", index + 1, body));
    }
    let xref_offset = out.len();
    let size = objects.len() + 1;
    out.push_str(&format!("xref\n0 {size}\n"));
    out.push_str("0000000000 65535 f \n");
    for offset in &offsets {
        out.push_str(&format!("{offset:010} 00000 n \n"));
    }
    out.push_str(&format!(
        "trailer\n<< /Size {size} /Root 1 0 R >>\nstartxref\n{xref_offset}\n%%EOF\n"
    ));
    out.into_bytes()
}

/// 把"MediaBox 原点非 0"的测试 PDF 写到临时文件。
pub fn offset_media_box_pdf_file(name: &str) -> std::path::PathBuf {
    let mut path = std::env::temp_dir();
    path.push(format!("pdfcore-fixture-{name}.pdf"));
    std::fs::write(&path, offset_media_box_pdf()).expect("写入临时 PDF");
    path
}

/// 500 页可检索正文，每页一个页码标题和 40 行等长文本。
pub fn long_search_pdf() -> Vec<u8> {
    search_book(false)
}

/// 同样的 500 页正文，另带 32 MiB 未压缩附件，用于单独测量文件大小的影响。
pub fn large_search_pdf() -> Vec<u8> {
    search_book(true)
}

fn search_book(attachment: bool) -> Vec<u8> {
    let count = 500;
    let kids = (0..count)
        .map(|i| format!("{} 0 R", 4 + 2 * i))
        .collect::<Vec<_>>()
        .join(" ");
    let mut objects = vec![
        "<< /Type /Catalog /Pages 2 0 R >>".to_owned(),
        format!("<< /Type /Pages /Count {count} /Kids [{kids}] >>"),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_owned(),
    ];
    for i in 0..count {
        let contents = 5 + 2 * i;
        objects.push(format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 595 842] /Resources << /Font << /F 3 0 R >> >> /Contents {contents} 0 R >>"
        ));
        let mut text = format!("BT /F 11 Tf 50 792 Td 18 TL (Chapter {:04}) Tj\n", i + 1);
        for line in 1..=40 {
            text.push_str(&format!("T* (Row {line:02} - The quick brown fox jumps over the lazy dog near the river.) Tj\n"));
        }
        text.push_str("ET\n");
        objects.push(stream_object(&text));
    }
    if attachment {
        let stream = objects.len() + 1;
        objects[0] = format!(
            "<< /Type /Catalog /Pages 2 0 R /Names << /EmbeddedFiles << /Names [(data.bin) << /Type /Filespec /F (data.bin) /EF << /F {stream} 0 R >> >>] >> >> >>"
        );
        let size = 32 * 1024 * 1024;
        objects.push(format!(
            "<< /Type /EmbeddedFile /Length {size} >>\nstream\n{}\nendstream",
            "x".repeat(size)
        ));
    }
    assemble_pdf(objects)
}

/// 每页一个到下一页的链接，末页回到首页。裁剪原点和旋转逐页变化。
pub fn linked_pages_pdf(count: usize) -> Vec<u8> {
    assert!(count > 0);
    let page = |i: usize| 4 + 3 * i;
    let kids = (0..count)
        .map(|i| format!("{} 0 R", page(i)))
        .collect::<Vec<_>>()
        .join(" ");
    let mut objects = vec![
        "<< /Type /Catalog /Pages 2 0 R >>".into(),
        format!("<< /Type /Pages /Count {count} /Kids [{kids}] >>"),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".into(),
    ];
    for i in 0..count {
        let left = (i % 5) * 10;
        let bottom = (i % 3) * 15;
        let angle = (i % 4) * 90;
        let next = (i + 1) % count;
        objects.push(format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /CropBox [{left} {bottom} 600 780] /Rotate {angle} \
             /Resources << /Font << /F 3 0 R >> >> /Contents {} 0 R /Annots [{} 0 R] >>",
            page(i) + 1, page(i) + 2
        ));
        objects.push(stream_object(&format!(
            "BT /F 18 Tf 80 500 Td (Page {} to {}) Tj ET\n",
            i + 1,
            next + 1
        )));
        objects.push(format!(
            "<< /Type /Annot /Subtype /Link /Rect [75 490 300 525] /Border [0 0 1] /Dest [{} 0 R /Fit] >>",
            page(next)
        ));
    }
    assemble_pdf(objects)
}

/// 100 页，每页一条外部便签，/Annots 数组与便签均使用独立对象。
pub fn batch_notes_pdf() -> Vec<u8> {
    let count = 100;
    let kids = (0..count)
        .map(|i| format!("{} 0 R", 4 + 4 * i))
        .collect::<Vec<_>>()
        .join(" ");
    let mut objects = vec![
        "<< /Type /Catalog /Pages 2 0 R >>".to_owned(),
        format!("<< /Type /Pages /Count {count} /Kids [{kids}] >>"),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_owned(),
    ];
    for i in 0..count {
        let page = 4 + 4 * i;
        let number = i + 1;
        objects.push(format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 595 842] /Resources << /Font << /F 3 0 R >> >> /Contents {} 0 R /Annots {} 0 R >>",page+1,page+2
        ));
        objects.push(stream_object(&format!(
            "BT /F 18 Tf 70 760 Td (Page {number}) Tj ET\n"
        )));
        objects.push(format!("[{} 0 R]", page + 3));
        objects.push(format!(
            "<< /Type /Annot /Subtype /Text /Rect [70 700 90 720] /T (Writer) /NM (external-{number}) /Contents (note {number}) >>"
        ));
    }
    assemble_pdf(objects)
}

/// 其他编辑器为带本程序标记的注释添加弹窗、回复和富文本后的结构。
pub fn linked_annotations_pdf() -> Vec<u8> {
    assemble_pdf(vec![
        "<< /Type /Catalog /Pages 2 0 R >>".into(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 595 842] /Resources << >> /Annots [4 0 R 5 0 R 6 0 R << /Subtype /Text /Rect [20 50 38 68] /Contents (inline) /R#43 (<p>inline</p>) >>] >>".into(),
        "<< /Type /Annot /Subtype /Text /Rect [80 720 100 740] /Contents (parent) /NM (pd-fr:42) /Popup 5 0 R /RC (<p>parent</p>) /T (Writer) >>".into(),
        "<< /Type /Annot /Subtype /Popup /Rect [100 720 180 770] /Parent 4 0 R >>".into(),
        "<< /Type /Annot /Subtype /Text /Rect [120 720 140 740] /Contents (reply) /NM (pd-fr:43) /I#52T 4 0 R >>".into(),
    ])
}

/// 50 个同级分支，各有 20 层。不同正文长度用于测量换行、折叠和跨串内定位。
pub fn long_thread_pdf() -> Vec<u8> {
    let refs = (4..=1004)
        .map(|i| format!("{i} 0 R"))
        .collect::<Vec<_>>()
        .join(" ");
    let mut objects = vec![
        "<< /Type /Catalog /Pages 2 0 R >>".into(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
        format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 595 842] /Resources << >> /Annots [{refs}] >>"),
    ];
    for i in 0..=1000 {
        let id = 1_700_000_000_000_000u64 + i;
        let relation = if i == 0 {
            String::new()
        } else {
            let parent = if i % 20 == 1 { 4 } else { i + 3 };
            format!("/IRT {parent} 0 R /RT /R")
        };
        let details = " **Review** text for wrapping.".repeat((i % 5) as usize);
        objects.push(format!("<< /Type /Annot /Subtype /Text /Rect [80 720 100 740] /T (Reader {}) /NM (pd-fr:{id}) /Contents (Post-{i:04}{details}) {relation} >>",i%7));
    }
    assemble_pdf(objects)
}

/// 仅供 PDFium 签名计数与批注只读测试。签名值是占位数据，不代表有效签名。
pub fn signature_field_pdf() -> Vec<u8> {
    assemble_pdf(vec![
        "<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [5 0 R] /SigFlags 3 >> >>".into(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 460 340] /Resources << >> /Annots [4 0 R 5 0 R 7 0 R] >>".into(),
        "<< /Type /Annot /Subtype /Text /Rect [40 90 60 110] /NM (pd-fr:1234) /Contents (Original note) >>".into(),
        "<< /Type /Annot /Subtype /Widget /FT /Sig /T (Signature1) /Rect [0 0 0 0] /V 6 0 R /P 3 0 R >>".into(),
        "<< /Type /Sig /Filter /Adobe.PPKLite /SubFilter /adbe.pkcs7.detached /Contents <00> /ByteRange [0 0 0 0] >>".into(),
        "<< /Type /Annot /Subtype /Text /Rect [80 90 100 110] /NM (pd-fr:1234) /Contents (Duplicate ID) >>".into(),
    ])
}

/// 便签、完整和缺失坐标的 XYZ 链接以及外部链接交错出现。
pub fn mixed_links_pdf() -> Vec<u8> {
    assemble_pdf(vec![
        "<< /Type /Catalog /Pages 2 0 R >>".into(),
        "<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 >>".into(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [10 20 595 842] /Resources << >> /Annots [5 0 R 6 0 R 7 0 R 8 0 R] >>".into(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 595 842] /Resources << >> >>".into(),
        "<< /Type /Annot /Subtype /Text /Rect [80 720 100 740] /Contents (note) >>".into(),
        "<< /Type /Annot /Subtype /Link /Rect [40 60 140 80] /Dest [4 0 R /XYZ 12 345 null] >>".into(),
        "<< /Type /Annot /Subtype /Link /Rect [40 90 140 110] /A << /S /URI /URI (https://example.org/) >> >>".into(),
        "<< /Type /Annot /Subtype /Link /Rect [40 120 140 140] /Dest [4 0 R /XYZ null 345 1] >>".into(),
    ])
}
