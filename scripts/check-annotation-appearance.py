"""独立引擎检查真实写回。需要 PyMuPDF 和 Poppler 的 pdftoppm。"""
import argparse
from collections import Counter
import json
from pathlib import Path
import subprocess
import sys
import tempfile

import pymupdf as mu


def write(app, tmp, incremental, opacity):
    items = [
        {"kind": "underline", "quads": [[50, 300, 240, 20]]},
        {"kind": "strike_out", "quads": [[50, 200, 240, 20]]},
        {"kind": "ink", "points": [[50, 100], [290, 100]], "width": 4},
    ]
    for number, item in enumerate(items, 1):
        item.update(id=number, body=item["kind"], color=[0, 0, 0], opacity=opacity)
    name = f"{'incremental' if incremental else 'full'}-{opacity}.pdf"
    job = {"pdf": "blank.pdf", "output": name, "incremental": incremental,
           "pages": [{"page": 0, "annotations": items}]}
    path = tmp / "job.json"
    path.write_text(json.dumps(job), encoding="utf-8")
    subprocess.run([app, "--writeback", path], check=True)
    return tmp / name


def inspect(path):
    mu.TOOLS.reset_mupdf_warnings()
    with mu.open(path) as doc:
        page = doc[0]
        names = set()
        for annot in page.annots():
            names.add(annot.type[1])
            kind, ref = doc.xref_get_key(annot.xref, "AP/N")
            if kind != "xref":
                raise ValueError(f"{path.name} {annot.type}: 缺少外观流")
            tokens = doc.xref_stream(int(ref.split()[0])).split()
            if not tokens or {b"CA", b"ca"}.intersection(tokens):
                raise ValueError(f"{path.name} {annot.type}: 外观流为空或含非法绘图指令")
        if doc.is_repaired or names != {"Underline", "StrikeOut", "Ink"}:
            raise ValueError(f"{path.name}: 文件需要修复或注释不全")
        mupdf = page.get_pixmap(dpi=144, alpha=False).samples
        warnings = mu.TOOLS.mupdf_warnings()
        if warnings:
            raise ValueError(f"{path.name}: MuPDF {warnings}")
    pop = subprocess.run(["pdftoppm", "-r", "144", "-singlefile", path],
                         capture_output=True, check=True)
    errors = [line for line in pop.stderr.splitlines() if b"Syntax" in line]
    if errors:
        raise ValueError(f"{path.name}: Poppler {errors}")
    header = b"P6\n800 800\n255\n"
    if not pop.stdout.startswith(header):
        raise ValueError("pdftoppm 输出格式不符")
    return {"MuPDF": mupdf, "Poppler": pop.stdout[len(header):]}


def coverage(rgb, y):
    # 白纸上的水平黑线。在远离端点的位置积分，避开不同引擎的抗锯齿差异。
    if len(rgb) != 800 * 800 * 3:
        raise ValueError("页面像素尺寸不符")
    center = (400 - y) * 2
    return sum(255 - rgb[(row * 800 + 320) * 3] for row in range(center - 16, center + 16)) / 510


def check_repair(tmp):
    tool = Path(__file__).with_name("repair-annotation-appearance.py")
    old, fixed = tmp / "old.pdf", tmp / "fixed.pdf"
    with mu.open(tmp / "incremental-0.2.pdf") as doc:
        page = doc[0]
        for annot in page.annots():
            ref = int(doc.xref_get_key(annot.xref, "AP/N")[1].split()[0])
            data = doc.xref_stream(ref).replace(b"/GS gs ", b"")
            if annot.type[1] == "Ink":
                data = data.replace(b" 1 j ", b" 1 j 0.200 CA 0.200 ca ")
            else:
                data = data.replace(b" 1.50 w ", b" 1 w 0.200 CA 0.200 ca ")
                doc.xref_set_key(ref, "Resources", "null")
            doc.update_stream(ref, data)
        doc.save(old)
    original = old.read_bytes()
    command = [sys.executable, tool, old]
    subprocess.run(command, check=True)
    subprocess.run([*command, fixed], check=True)
    saved = fixed.read_bytes()
    if old.read_bytes() != original or not saved.startswith(original):
        raise ValueError("修复必须保留原文件和原修订")
    for engine, rgb in inspect(fixed).items():
        for y, width in [(298, 1), (208, 1), (100, 4)]:
            if abs(coverage(rgb, y) - width * 0.2) > 0.08:
                raise ValueError(f"{engine} 修复后线宽或不透明度错误")
    if subprocess.run([*command, fixed], capture_output=True).returncode == 0 or fixed.read_bytes() != saved:
        raise ValueError("修复工具覆盖了已有文件")
    second = tmp / "second.pdf"
    subprocess.run([sys.executable, tool, fixed, second], check=True)
    if second.exists():
        raise ValueError("已修复的注释不应重复修复")
    # 故意让外部条目共用待修复外观，确认只重定向自有条目。
    with mu.open(old) as doc:
        page = doc[0]
        own, external, other = (a.xref for a in page.annots())
        ap = doc.xref_get_key(own, "AP")[1]
        ref = int(doc.xref_get_key(own, "AP/N")[1].split()[0])
        original_stream = doc.xref_stream(ref)
        doc.xref_set_key(external, "NM", "(external)")
        doc.xref_set_key(external, "AP", ap)
        doc.xref_set_key(other, "CA", "1")  # 与模板不符也应跳过
        other_ap = doc.xref_get_key(other, "AP")
        mixed = tmp / "mixed.pdf"
        doc.save(mixed)
    subprocess.run([sys.executable, tool, mixed, second], check=True)
    with mu.open(second) as doc:
        if (doc.xref_get_key(own, "AP")[1] == ap
                or doc.xref_get_key(external, "AP")[1] != ap
                or doc.xref_stream(ref) != original_stream
                or doc.xref_get_key(other, "AP") != other_ap):
            raise ValueError("共享外观或不匹配的注释被误改")
    print("旧外观修复、重复执行、外部注释和覆盖保护均通过")


def check_highlight_styles(app, tmp):
    """以 Okular 原有纯黄为对照，分别改变颜色和不透明度。"""
    source = Path(__file__).resolve().parents[1] / "crates/backend-pdfium/tests/fixtures/s6b/okular.pdf"
    styles = [([255, 255, 0], 1), ([255, 214, 0], 1),
              ([255, 214, 0], 0.35), ([255, 255, 0], 0.35)]
    items = [{"kind": "highlight", "id": i, "color": color, "opacity": alpha,
              "quads": [[100 * i, 520, 72, 22]]}
             for i, (color, alpha) in enumerate(styles, 1)]
    job = {"pdf": str(source), "output": "styles.pdf", "incremental": True,
           "pages": [{"page": 0, "annotations": items}]}
    path = tmp / "styles.json"
    path.write_text(json.dumps(job), encoding="utf-8")
    subprocess.run([app, "--writeback", path], check=True)
    out = tmp / "styles.pdf"
    with mu.open(out) as doc:
        page = doc[0]
        pix = page.get_pixmap()
        # 原件的高亮跨过正文，取矩形内部最常见的颜色，排除文字和边缘。
        regions = [tuple(map(round, (*a.vertices[0], *a.vertices[3])))
                   for a in page.annots() if a.type[1] == "Highlight"]
    pop = subprocess.run(["pdftoppm", "-r", "72", "-singlefile", out],
                         check=True, capture_output=True)
    header = f"P6\n{pix.width} {pix.height}\n255\n".encode()
    if not pop.stdout.startswith(header) or b"Syntax" in pop.stderr:
        raise ValueError("Poppler 高亮渲染失败")
    for engine, rgb in [("MuPDF", pix.samples), ("Poppler", pop.stdout[len(header):])]:
        colors = []
        for x0, y0, x1, y1 in regions:
            offsets = (3 * (y * pix.width + x) for y in range(y0 + 3, y1 - 3)
                       for x in range(x0 + 3, x1 - 3))
            colors.append(Counter(tuple(rgb[i:i+3]) for i in offsets).most_common(1)[0][0])
        if len(colors) != 5 or colors[0] != colors[1] or len(set(colors)) != 4:
            raise ValueError(f"{engine} 同样式高亮不一致或无法区分不同样式 {colors}")
        print(f"{engine} 高亮对照 {colors}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("app", type=Path, help="本次构建的 app 可执行文件")
    app = parser.parse_args().app.resolve(strict=True)
    with tempfile.TemporaryDirectory() as folder:
        tmp = Path(folder)
        with mu.open() as doc:
            doc.new_page(width=400, height=400)
            doc.save(tmp / "blank.pdf")
        for incremental in (True, False):
            for opacity in (0, 0.2, 0.5, 0.997, 0.999, 1):
                path = write(app, tmp, incremental, opacity)
                for engine, rgb in inspect(path).items():
                    for kind, y, width in [("underline", 298, 1.5), ("strike_out", 208, 1.5),
                                           ("ink", 100, 4)]:
                        observed = coverage(rgb, y)
                        if abs(observed - width * opacity) > 0.12:
                            raise ValueError(f"{path.name} {engine} {kind}: "
                                             f"期望 {width * opacity:.2f}，实测 {observed:.2f}")
                    print(f"{path.name} {engine} 三种外观均通过")
        check_repair(tmp)
        check_highlight_styles(app, tmp)


if __name__ == "__main__":
    main()
