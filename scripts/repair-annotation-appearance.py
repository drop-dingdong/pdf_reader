"""检查旧版线条外观。指定输出路径时写入新 PDF 副本，源文件和自定义数据文件保持原样。"""
import argparse
import os
from pathlib import Path
import re
import tempfile

import pymupdf as mu


def legacy_stroke(subtype, stream, opacity):
    """只接受本程序两条旧写入路径的完整绘图模板，不对任意内容流做替换。"""
    parts = stream.split()
    ink = subtype == "Ink"
    index = 11 if ink else 7
    if len(parts) < index + 12 or parts[0] != b"q" or parts[4] != b"RG" or parts[6] != b"w":
        return None
    if ink:
        if parts[7:11] != [b"1", b"J", b"1", b"j"] or not re.fullmatch(rb"[0-9]+\.[0-9]{2}", parts[5]):
            return None
    elif parts[5] not in (b"1", b"1.50"):
        return None
    alpha = parts[index]
    if parts[index:index + 4] != [alpha, b"CA", alpha, b"ca"]:
        return None
    if not all(re.fullmatch(rb"(0\.[0-9]{2,3}|1\.0{2,3})", x) for x in parts[1:4] + [alpha]):
        return None
    # 全量写回使用 8 位 alpha 和两位小数 AP。
    if abs(float(alpha) - opacity) > 0.007 or parts[-2:] != [b"S", b"Q"]:
        return None
    path = parts[index + 4:-2]
    if len(path) % (3 if ink else 6):
        return None
    for i in range(0, len(path), 3):
        op = b"m" if i == 0 or (not ink and i % 6 == 0) else b"l"
        if path[i + 2] != op or not all(re.fullmatch(rb"-?[0-9]+\.[0-9]{2}", v) for v in path[i:i + 2]):
            return None
    return b" ".join(parts[:index] + [b"/GS", b"gs"] + parts[index + 4:])


def candidates(doc):
    for page in doc:
        for annot in page.annots():
            subtype = annot.type[1]
            if subtype not in ("Ink", "Underline", "StrikeOut"):
                continue
            if not re.fullmatch(r"pd-fr:[0-9]+", annot.info["id"]):
                continue
            kind, ap = doc.xref_get_key(annot.xref, "AP")
            match = re.fullmatch(r"<</N ([0-9]+) 0 R>>", ap)
            if kind != "dict" or not match or not 0 <= annot.opacity <= 1:
                continue
            form = int(match[1])
            if doc.xref_get_key(form, "Subtype") != ("name", "/Form") or not doc.xref_is_stream(form):
                continue
            fixed = legacy_stroke(subtype, doc.xref_stream(form), annot.opacity)
            if fixed:
                yield page.number + 1, annot.xref, form, annot.opacity, fixed


def repair(source, output):
    if output and (output.suffix.lower() != ".pdf" or output.exists() or Path(str(output) + ".json").exists()):
        raise ValueError("请指定新的 .pdf 路径，且不能已有同名数据文件")
    original = source.read_bytes()
    with tempfile.TemporaryDirectory(dir=output.parent if output else None) as folder:
        copy = Path(folder) / "copy.pdf"
        copy.write_bytes(original)
        with mu.open(copy) as doc:
            if (not doc.is_pdf or doc.needs_pass or doc.xref_get_key(-1, "Encrypt")[0] != "null"
                    or doc.get_sigflags() > 0 or b"/ByteRange" in original
                    or doc.is_repaired or not doc.can_save_incrementally()):
                raise ValueError("不处理加密、签名或不能安全增量保存的 PDF")
            edits = list(candidates(doc))
            for page, obj, *_ in edits:
                print(f"第 {page} 页，注释对象 {obj}")
            print(f"匹配旧外观 {len(edits)} 条")
            if not output or not edits:
                return
            expected = {}
            for _, obj, form, opacity, fixed in edits:
                # 旧 Form 可能由其他注释共用。只替换目标注释的 AP 引用。
                new = doc.get_new_xref()
                doc.update_object(new, "<<>>")
                doc.xref_copy(form, new)
                doc.update_stream(new, fixed)
                state = f"<</Type/ExtGState/CA {opacity:.6f}/ca {opacity:.6f}>>"
                doc.xref_set_key(new, "Resources", f"<</ExtGState<</GS {state}>>>>")
                doc.xref_set_key(obj, "AP", f"<</N {new} 0 R>>")
                expected[obj] = new, fixed
            doc.saveIncr()
        with mu.open(copy) as check, copy.open("rb") as file:
            if check.is_repaired or file.read(len(original)) != original:
                raise ValueError("增量副本校验失败")
            for obj, (new, fixed) in expected.items():
                if (check.xref_get_key(obj, "AP/N") != ("xref", f"{new} 0 R")
                        or check.xref_stream(new) != fixed
                        or check.xref_get_key(new, "Resources/ExtGState/GS/Type")[1] != "/ExtGState"):
                    raise ValueError(f"注释对象 {obj} 修复后校验失败")
        # 同目录发布已校验的完整文件。目标已存在时 link 会失败，绝不覆盖。
        os.link(copy, output)
        print(f"已生成 {output}，未复制 .pdf.json")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path)
    parser.add_argument("output", type=Path, nargs="?")
    args = parser.parse_args()
    try:
        repair(args.source, args.output)
    except (ValueError, RuntimeError, OSError) as exc:
        parser.error(str(exc))
