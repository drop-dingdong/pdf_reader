"""用真实写回子进程生成样本，外部修改后再由应用层接手。见 docs/testing.md。"""
import argparse
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile

ROOT = Path(__file__).resolve().parents[1]
KINDS = ("Highlight", "Underline", "StrikeOut", "Ink", "Text")
IDS = [f"pd-fr:{1700000000000000 + i}" for i in range(1, 6)]


def generate(app, tmp):
    import pymupdf as mu

    # 页面内容由标准字体绘制，所有待测注释都经应用的增量写回生成。
    items = []
    with mu.open() as doc:
        page = doc.new_page(width=540, height=690)

        def label(x, y, text, size, bold=False, color=(.10, .18, .28)):
            page.insert_text((x, y), text, fontsize=size, fontname="hebo" if bold else "helv",
                             color=color)

        teal = (.02, .43, .43)
        page.draw_rect((0, 0, 540, 8), color=None, fill=teal)
        label(40, 47, "PDF READER    /    COMPATIBILITY TEST", 10, True, teal)
        label(40, 86, "Five PDF annotations", 29, True)
        label(40, 112, "Edit the comment on each mark. Keep the two-digit number in its text.", 12)
        for i, (kind, title, color) in enumerate(zip(
                ("highlight", "underline", "strike_out", "ink", "note"),
                ("Highlight", "Underline", "Strikeout", "Ink", "Sticky note"),
                ([255, 215, 0], [15, 117, 200], [209, 58, 65], [5, 135, 120], [255, 183, 15])), 1):
            y = 110 + 96 * i
            page.draw_line((40, y-60), (500, y-60), color=(.8, .86, .9), width=.7)
            label(40, y-18, f"{i:02}", 12, True, teal)
            label(72, y-18, title, 14, True)
            label(72, y+3, f"Original {i:02}", 10, color=(.32, .40, .49))
            item = dict(kind=kind, id=1700000000000000+i, color=color,
                        opacity=.675 if i == 1 else 1, body=f"Original {i:02}",
                        author="PDF Reader", created=1700000000+i, modified=1700000000+i)
            base = 690 - y + 10
            if i <= 3:
                text = ["A line worth keeping.", "Look closely here.", "Remove these words."][i-1]
                label(252, y-10, text, 16)
                item["quads"] = [[252, base-3, round(mu.get_text_length(text, fontsize=16), 2), 16]]
            elif i == 4:
                item.update(width=3.25, points=[[252, base], [270, base-11], [298, base+18],
                                                [315, base], [376, base], [399, base+9]])
            else:
                item["rect"] = [252, base-5, 20, 20]
                label(290, y-9, "Open the note.", 13)
            items.append(item)
        page.draw_line((40, 626), (500, 626), color=(.8, .86, .9), width=.7)
        label(40, 657, "01 - 05     /     One page, five comments", 10, True, teal)
        doc.save(tmp / "base.pdf", deflate=True, no_new_id=True)
    job = tmp / "job.json"
    job.write_text(json.dumps(dict(pdf="base.pdf", output="original.pdf", incremental=True,
                                   pages=[dict(page=0, annotations=items)])), encoding="utf-8")
    subprocess.run([app, "--writeback", job], check=True)
    return tmp / "original.pdf"


def poppler_edit(source, dest):
    import gi
    gi.require_version("Poppler", "0.18")
    from gi.repository import Poppler

    doc = Poppler.Document.new_from_file(source.as_uri(), None)
    page = doc.get_page(0)
    seen = []
    for mapping in page.get_annot_mapping():
        annot = mapping.annot
        key = annot.get_name()
        i = IDS.index(key) + 1
        if annot.get_contents() != f"Original {i:02}":
            raise ValueError(f"Poppler 读回 {key} 正文不一致")
        seen.append(key)
        annot.set_contents(f"External {i:02} 中文")
        if isinstance(annot, Poppler.AnnotMarkup):
            annot.set_label(f"Editor {i:02}")
        if i == 1:
            rect = Poppler.Rectangle()
            rect.x1, rect.y1, rect.x2, rect.y2 = 305, 340, 480, 470
            annot.set_popup(rect)
    if sorted(seen) != IDS or not doc.save(dest.as_uri()):
        raise ValueError("Poppler 未写出五条注释")
    print("Poppler", Poppler.get_version(), flush=True)


def mupdf_edit(source, dest):
    import pymupdf as mu
    with mu.open(source) as doc:
        page = doc[0]
        for annot in page.annots():
            i = IDS.index(annot.info["id"]) + 1
            text = f"External {i:02} 中文"
            annot.set_info(content=text, title=f"Editor {i:02}", modDate="D:20241101093000+08'00'")
            annot.update()
            if i == 1:
                parent = annot.xref
                annot.set_popup(mu.Rect(305, 220, 480, 350))
                # 模拟 Acrobat 的并存富文本字段，PyMuPDF 的 set_info 只写普通正文。
                rich = f'<body xmlns="http://www.w3.org/1999/xhtml"><p>{text}</p></body>'
                doc.xref_set_key(parent, "RC", mu.get_pdf_str(rich))
        reply = page.add_text_annot((475, 185), "Reply 01")
        reply.set_irt_xref(parent)
        doc.save(dest, garbage=3, deflate=True, use_objstms=1)
    print("MuPDF", mu.VersionBind, flush=True)


def poppler_check(path):
    import gi
    gi.require_version("Poppler", "0.18")
    from gi.repository import Poppler

    doc = Poppler.Document.new_from_file(path.as_uri(), None)
    page = doc.get_page(0)
    seen = []
    for mapping in page.get_annot_mapping():
        annot = mapping.annot
        key = annot.get_name()
        if key in IDS:
            i = IDS.index(key) + 1
            if annot.get_contents() != f"Reader {i:02} 回写":
                raise ValueError(f"{path.name} Poppler 正文错误 {key}")
            if i == 1 and not annot.has_popup():
                raise ValueError(f"{path.name} Poppler 未找到高亮弹窗")
            seen.append(key)
    if sorted(seen) != IDS:
        raise ValueError(f"{path.name} Poppler 标识重复或缺失")


def inspect(path, stage, reply):
    """核对外部编辑后的文件和应用回写结果。外部引擎可重排对象号、更新外观。"""
    import pymupdf as mu
    with mu.open(path) as doc:
        page = doc[0]
        if doc.is_repaired or len(doc) != 1:
            raise ValueError(f"{path.name} 结构异常")
        annots = list(page.annots())
        own = {a.info["id"]: a for a in annots if a.info["id"] in IDS}
        if sorted(own) != IDS or len(annots) != 5 + int(reply):
            raise ValueError(f"{path.name} 标识或条数异常")
        parent = own[IDS[0]]
        if stage != "Original":
            popup = parent.popup_xref
            if not popup or doc.xref_get_key(popup, "Parent") != ("xref", f"{parent.xref} 0 R"):
                raise ValueError(f"{path.name} 弹窗与父注释连接错误")
        if reply and not any(a.irt_xref == parent.xref and a.info["content"] == "Reply 01"
                             for a in annots):
            raise ValueError(f"{path.name} 回复或关联丢失")
        for i, key in enumerate(IDS, 1):
            a = own[key]
            prefix = f"{path.name} {key}"
            suffix = {"Original": "", "External": " 中文", "Reader": " 回写"}[stage]
            if a.type[1] != KINDS[i-1] or a.info["content"] != f"{stage} {i:02}{suffix}":
                raise ValueError(f"{prefix} 类型或正文错误")
            if a.info["creationDate"] != f"D:2023111422132{i}Z" or not a.info["modDate"]:
                raise ValueError(f"{prefix} 日期错误")
            rich = doc.xref_get_key(a.xref, "RC")[0] != "null"
            if rich != (reply and i == 1 and stage == "External"):
                raise ValueError(f"{prefix} 富文本副本错误")
        # 按对象号保留所有字段、关联对象及外观内容，只有指定注释的正文与修改时间可变。
        snapshot = {}
        for ref, _, key in page.annot_xrefs():
            exclude = {"M", "Contents", "RC"} if key in IDS else set()
            snapshot[ref] = {k: doc.xref_get_key(ref, k)
                             for k in doc.xref_get_keys(ref) if k not in exclude}
            kind, ap = doc.xref_get_key(ref, "AP/N")
            if kind == "xref":
                snapshot[ref]["appearance"] = doc.xref_stream(int(ap.split()[0]))
        return snapshot


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--poppler-python", default=sys.executable,
                        help="安装 PyGObject 与 Poppler typelib 的 Python 解释器")
    parser.add_argument("--export", type=Path, help="通过后将样本和结果复制到新目录")
    args = parser.parse_args()
    from release_checks import build_app
    app = build_app()
    subprocess.run([app, "--selftest"], check=True)
    with tempfile.TemporaryDirectory() as work:
        tmp = Path(work).resolve()
        source = generate(app, tmp)
        inspect(source, "Original", False)
        worker = [args.poppler_python, Path(__file__).resolve(), "_poppler"]
        subprocess.run([*worker, "edit", tmp], check=True)
        mupdf_edit(source, tmp / "mupdf.pdf")
        before = {name: inspect(tmp / f"{name}.pdf", "External", name == "mupdf")
                  for name in ("poppler", "mupdf")}
        subprocess.run(["cargo", "test", "--offline", "-p", "app", "--lib",
                        "app::save::tests::roundtrip::edit_after_external_roundtrip", "--", "--exact"],
                       check=True, env=dict(os.environ, PDF_READER_WRITEBACK_EXE=str(app),
                                           PDF_READER_ROUNDTRIP_DIR=str(tmp)))
        for name, old in before.items():
            saved = tmp / f"{name}-saved.pdf"
            if inspect(saved, "Reader", name == "mupdf") != old:
                raise ValueError(f"{name} 回写改变了受保护的字段、对象号或外观")
            subprocess.run([*worker, "check", saved], check=True)
            print(f"{name} 往返通过，两个引擎均可读取五条新正文")
        if args.export:
            args.export.mkdir(parents=True, exist_ok=False)
            for path in [source, *(tmp / f"{n}{end}.pdf" for n in before for end in ("", "-saved"))]:
                shutil.copyfile(path, args.export / path.name)


if __name__ == "__main__":
    if sys.argv[1:3] == ["_poppler", "edit"]:
        folder = Path(sys.argv[3])
        if (folder / "poppler.pdf").exists():
            raise FileExistsError("请使用空的临时目录")
        poppler_edit(folder / "original.pdf", folder / "poppler.pdf")
    elif sys.argv[1:3] == ["_poppler", "check"]:
        poppler_check(Path(sys.argv[3]))
    else:
        if Path.cwd().resolve() != ROOT:
            raise SystemExit("请在仓库根目录执行")
        main()
