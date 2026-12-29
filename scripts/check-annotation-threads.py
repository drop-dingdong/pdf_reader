"""只读核对讨论串样本的返存件。只将独立便签 07 的正文改为 Checked。"""
import argparse
from dataclasses import dataclass
from pathlib import Path
import sys

try:
    import pymupdf as mu
except ImportError:
    sys.exit('需要 PyMuPDF，请执行 python3 -m pip install "PyMuPDF>=1.24.3"')

SAMPLES = Path(__file__).resolve().parents[1] / "test_samples"
FILES = {"A": "annotation-threads.pdf", "B": "annotation-threads-separated.pdf",
         "C": "annotation-threads-siblings.pdf", "D": "annotation-replies.pdf"}
IDS = [f"pd-fr:{1700000000000100 + i}" for i in range(1, 8)]


@dataclass(frozen=True)
class Entry:
    kind: str
    author: str
    body: str
    parent: str
    rect: tuple


def read(path):
    # 对象号仅在同一份 PDF 内解析 /IRT。外部阅读器可以重排对象及页面注释数组。
    with mu.open(path) as doc:
        if not doc.is_pdf or doc.needs_pass or len(doc) != 1 or doc.is_repaired:
            raise ValueError("需要可直接读取、未修复的单页 PDF")
        page = doc[0]
        names = {}
        for ref, kind, name in page.annot_xrefs():
            if kind == mu.PDF_ANNOT_POPUP:
                continue  # 弹窗不是独立回复
            if not name or not ref:
                raise ValueError(f"对象 {ref} 缺少 /NM 或独立对象引用")
            if name in names.values() or ref in names:
                raise ValueError(f"重复的 /NM 或对象引用 {name}")
            names[ref] = name
        entries = {}
        for ref, name in names.items():
            parent = ""
            typ, value = doc.xref_get_key(ref, "IRT")
            if typ != "null":
                if typ != "xref" or int(value.split()[0]) not in names:
                    raise ValueError(f"{name} 的 /IRT 未指向本页注释")
                parent = names[int(value.split()[0])]
                if doc.xref_get_key(ref, "IRT/NM") != ("string", parent):
                    raise ValueError(f"{name} 的 /IRT 无法核验")
                if doc.xref_get_key(ref, "RT") not in (("null", "null"), ("name", "/R")):
                    raise ValueError(f"{name} 已不再是普通回复")
            annot = page.load_annot(ref)
            info = annot.info
            body = info["content"].replace("\r\n", "\n").replace("\r", "\n")
            entries[name] = Entry(annot.type[1], info["title"], body, parent, tuple(annot.rect))
        if doc.is_repaired:
            raise ValueError("解析过程中需要修复 PDF")
        return entries


def compare(source, saved):
    errors, notes = [], []
    for name in sorted(source.keys() - saved.keys()):
        errors.append(f"缺少原标识 {name}")
    for name in sorted(saved.keys() - source.keys()):
        errors.append(f"出现新标识 {name}")
    for name in sorted(source.keys() & saved.keys()):
        old, new = source[name], saved[name]
        if old.kind != new.kind:
            errors.append(f"{name} 类型从 {old.kind} 变为 {new.kind}")
        if old.parent != new.parent:
            errors.append(f"{name} 的上级从 {old.parent or '无'} 变为 {new.parent or '无'}")
        edited = name == IDS[6]
        if edited and new.body.strip() != "Checked":
            errors.append("独立便签 07 的正文应改为 Checked，请确认打开了返存件")
        if not edited and old.body != new.body:
            errors.append(f"{name} 的正文（/Contents）发生变化")
        if old.author != new.author:
            (notes if edited else errors).append(f"{name} 的作者发生变化")
        if any(abs(x-y) > 0.5 for x, y in zip(old.rect, new.rect)):
            notes.append(f"{name} 的矩形位置或尺寸发生变化")
    return errors, notes


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("sample", choices=FILES, type=str.upper, help="原样本 A、B、C 或 D")
    parser.add_argument("saved", type=Path, nargs="+", help="一份或多份同一原样本的返存件")
    args = parser.parse_args()
    try:
        source = read(SAMPLES / FILES[args.sample])
        if set(source) != set(IDS) or source[IDS[6]].body != "Independent note. No parent.":
            raise ValueError("原样本可能已修改，请使用仓库中的原件")
    except (OSError, RuntimeError, ValueError) as exc:
        parser.error(str(exc))
    failed = False
    for path in args.saved:
        try:
            errors, notes = compare(source, read(path))
        except (OSError, RuntimeError, ValueError) as exc:
            errors, notes = [str(exc)], []
        print(path, "未通过" if errors else "通过，7 条标识、5 条回复关系和预期正文均保留")
        for msg in errors:
            print("  差异", msg)
        for msg in notes:
            print("  提示", msg)
        failed |= bool(errors)
    return int(failed)


if __name__ == "__main__":
    sys.exit(main())
