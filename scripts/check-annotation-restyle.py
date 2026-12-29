"""对固定样本验证保留对象号的样式修改。依赖 PyMuPDF、pdftoppm 和项目构建环境。"""
import argparse
import os
from pathlib import Path
import shutil
import subprocess
import tempfile

import pymupdf as mu
from release_checks import build_app

ROOT = Path(__file__).resolve().parents[1]
FOREIGN = ROOT / "crates/app/tests/fixtures/roundtrip/mupdf.pdf"
CASES = ("color", "opacity", "thin", "thick", "combined")
WIDTH, HEIGHT = 1080, 1380  # 144 dpi


def check(ok, message):
    if not ok:
        raise ValueError(message)


def inspect(folder):
    with mu.open(folder / "source.pdf") as source:
        refs = source[0].annot_xrefs()
        parent, line, strike, ink, note, popup, locked = (r for r, _, _ in refs)
        check(source.xref_get_key(parent, "RC")[0] == "string", "缺少富文本")
        for ref, key, target in [(popup, "Parent", parent), (parent, "Popup", popup),
                                 (note, "IRT", parent), (line, "AP/N", 39), (locked, "AP/N", 39)]:
            check(source.xref_get_key(ref, key) == ("xref", f"{target} 0 R"), f"缺少 {key}")
        for name in CASES:
            with mu.open(folder / f"{name}.pdf") as out:
                check(not out.is_repaired and out[0].annot_xrefs() == refs, f"{name} 注释顺序错误")
                for ref in range(1, source.xref_length()):
                    if ref not in (parent, line, strike, ink, note):
                        check(source.xref_object(ref) == out.xref_object(ref)
                              and source.xref_stream_raw(ref) == out.xref_stream_raw(ref),
                              f"{name} 修改了受保护对象 {ref}")
                        continue
                    allowed = {"M"}
                    if name in ("color", "combined"):
                        allowed.add("C")
                    if name in ("opacity", "combined"):
                        allowed.add("CA")
                    if ref == ink and name in ("thin", "thick", "combined"):
                        allowed.update(("Border", "Rect"))
                    if ref == ink or ref in (line, strike) and name not in ("thin", "thick"):
                        allowed.add("AP")
                        kind, target = out.xref_get_key(ref, "AP/N")
                        check(kind == "xref" and int(target.split()[0]) >= source.xref_length(),
                              f"{name} 未独立分配外观流")
                    keys = set(source.xref_get_keys(ref)) | set(out.xref_get_keys(ref))
                    changed = {k for k in keys if source.xref_get_key(ref, k) != out.xref_get_key(ref, k)}
                    expected = set() if name in ("thin", "thick") and ref != ink else allowed
                    check(changed == expected, f"{name} 对象 {ref} 实际改变了 {changed}")
        with mu.open(folder / "linked.pdf") as doc:
            check(not doc.is_repaired and doc[0].annot_xrefs() == refs, "关联样式保存改变了顺序或引用")
            check(doc.xref_length() == source.xref_length(), "改色时不应重建弹窗、父项或回复")
            for ref in range(1, source.xref_length()):
                if ref in (parent, note):
                    keys = set(source.xref_get_keys(ref)) | set(doc.xref_get_keys(ref))
                    changed = {k for k in keys if source.xref_get_key(ref, k) != doc.xref_get_key(ref, k)}
                    expected = {"C", "M", "CA"} if ref == parent else {"C", "M"}
                    check(changed == expected, f"父项或回复 {ref} 修改了错误的字段 {changed}")
                else:
                    check(source.xref_object(ref) == doc.xref_object(ref)
                          and source.xref_stream_raw(ref) == doc.xref_stream_raw(ref),
                          f"改父项和回复样式时其他对象 {ref} 变化")
        with mu.open(folder / "current.pdf") as current, mu.open(folder / "compact.pdf") as compact:
            for doc in (current, compact):
                check(not doc.is_repaired and doc[0].annot_xrefs() == refs, "改样式或整理改变了对象或顺序")
                for ref, _, _ in refs:
                    keys = set(source.xref_get_keys(ref)) | set(doc.xref_get_keys(ref))
                    changed = {k for k in keys if source.xref_get_key(ref, k) != doc.xref_get_key(ref, k)}
                    expected = {line: {"C", "M", "AP"}, ink: {"C", "M", "AP", "Rect", "Border"}}
                    check(changed == expected.get(ref, set()), f"正式保存改变了对象 {ref} 的字段 {changed}")
                check(doc.xref_stream_raw(39) == source.xref_stream_raw(39), "共用外观流被覆盖")
            for ref, _, _ in refs:
                check(current.xref_object(ref) == compact.xref_object(ref), f"整理改变了注释 {ref}")


def render(engine, path, visible=True):
    if engine == "MuPDF":
        with mu.open(path) as doc:
            check(not doc.is_repaired, f"{path.name} 需要修复")
            image = doc[0].get_pixmap(dpi=144, annots=visible, alpha=False)
            check((image.width, image.height) == (WIDTH, HEIGHT), "页面尺寸异常")
            return image.samples
    cmd = ["pdftoppm", "-r", "144", "-singlefile"]
    if not visible:
        cmd.append("-hide-annotations")
    pop = subprocess.run([*cmd, path], capture_output=True, check=True)
    header = f"P6\n{WIDTH} {HEIGHT}\n255\n".encode()
    check(pop.stdout.startswith(header) and b"Syntax" not in pop.stderr, str(pop.stderr[:300]))
    rgb = pop.stdout[len(header):]
    check(len(rgb) == WIDTH * HEIGHT * 3, "Poppler 图片尺寸异常")
    return rgb


def rows(rgb):
    # 01–05 及与 02 共用原外观的 06，各取一个互不重叠的区域。
    return [b"".join(rgb[(y*WIDTH+480)*3:(y*WIDTH+846)*3] for y in range(mid*2-60, mid*2+60))
            for mid in (190, 286, 382, 478, 574, 634)]


def ink_width(rgb, green):
    # 在水平段白底上积分绿通道的覆盖率，避开端点与拐角。
    return sum(255-rgb[(y*WIDTH+700)*3+1] for y in range(952, 985)) / (2*(255-green))


def pixels(folder, engine):
    def load(name):
        return render(engine, folder / f"{name}.pdf")

    old = rows(load("source"))
    paper = rows(render(engine, folder / "source.pdf", False))

    def changed(a, b):
        return [i for i, (x, y) in enumerate(zip(a, b), 1) if x != y]

    own = changed(old, rows(load("dictionary")))
    foreign = changed(rows(render(engine, FOREIGN)), rows(load("foreign-dictionary")))
    check(own == [1, 5] and not foreign, f"{engine} 只改 /C 的对照结果变化 {own} {foreign}")
    linked = rows(load("linked"))
    check(changed(old, linked) == [1, 5], f"{engine} 正式关联样式保存的影响区域错误")
    check(linked[0] == rows(load("combined"))[0] and linked[4] == rows(load("color"))[4],
          f"{engine} 父项透明度或回复颜色错误")
    current = load("current")
    check(current == load("compact"), f"{engine} 整理副本后渲染不同")
    check(changed(old, rows(current)) == [2, 4], f"{engine} 正式保存的影响区域错误")
    check(rows(current)[1] == rows(load("color"))[1], f"{engine} 下划线颜色错误")
    check(abs(ink_width(current, 0) - 6) < .2, f"{engine} 墨迹线宽错误")
    print(f"{engine} 仅改 /C 时变色的条目，原外观 {own}，MuPDF 重写后 {foreign}")
    for name in CASES:
        image = load(name)
        new = rows(image)
        expected = [4] if name in ("thin", "thick") else [1, 2, 3, 4, 5]
        check(changed(old, new) == expected, f"{engine} {name} 影响了错误的区域")
        for i, region in enumerate(new[:5]):
            if name in ("color", "combined"):
                magenta = sum(r-g > 30 and b-g > 30
                              for r, g, b in zip(region[::3], region[1::3], region[2::3]))
                check(magenta >= 50, f"{engine} {name} 第 {i+1} 条缺少品红色")
            if name == "opacity":
                def contrast(data):
                    return sum(abs(a-b) for a, b in zip(data, paper[i]))
                ratio = contrast(region) / contrast(old[i])
                target = .25 / (.675 if i == 0 else 1)
                check(abs(ratio-target) < .06, f"{engine} 第 {i+1} 条不透明度比例异常 {ratio}")
        if name in ("thin", "thick", "combined"):
            width = ink_width(image, 191.25 if name == "combined" else 135)
            check(abs(width-(1 if name == "thin" else 6)) < .2, f"{engine} {name} 线宽异常")
            print(f"{engine} {name} 墨迹实测 {width:.2f} pt")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--export", type=Path, help="通过后将原样本和实验结果复制到新目录")
    args = parser.parse_args()
    app = build_app()
    subprocess.run([app, "--selftest"], check=True)
    with tempfile.TemporaryDirectory() as work:
        folder = Path(work).resolve()
        env = dict(os.environ, PDF_READER_RESTYLE_DIR=str(folder), PDF_READER_WRITEBACK_EXE=str(app))
        for package, test, flags in [
            ("backend-pdfium", "pdf_patch::restyle_probe::original_objects_and_shared_forms", []),
            ("app", "app::save::tests::roundtrip::reopen_restyle_probe", ["--ignored"]),
        ]:
            subprocess.run(["cargo", "test", "--offline", "-p", package, "--lib", test,
                            "--", "--exact", *flags], env=env, check=True)
        subprocess.run([app, "--compact", folder / "current.pdf", folder / "compact.pdf"], check=True)
        inspect(folder)
        for engine in ("MuPDF", "Poppler"):
            pixels(folder, engine)
        if args.export:
            args.export.mkdir(parents=True, exist_ok=False)
            for name in ("source", *CASES, "current", "compact", "linked"):
                shutil.copyfile(folder / f"{name}.pdf", args.export / f"{name}.pdf")
        print("样式实验通过")


if __name__ == "__main__":
    if Path.cwd().resolve() != ROOT:
        raise SystemExit("请在仓库根目录执行")
    main()
