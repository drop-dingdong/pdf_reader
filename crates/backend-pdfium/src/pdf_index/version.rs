//! 版本声明只来自标头和本次修订的目录。标题、内容流及旧版本的对象均不参与。
use super::*;

/// PDF 版本（用于注释能力判断；只比较主/次版本）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct PdfVersion {
    /// 主版本，例如 1、2。
    pub major: u8,
    /// 次版本，例如 4、5、7。
    pub minor: u8,
}

impl PdfVersion {
    /// 1.5：本软件开始支持注释编辑的版本边界。
    pub const ANNOTATION_MIN: Self = Self { major: 1, minor: 5 };

    /// 仅在文件开头的 1024 字节内定位标头，兼容标头前少量多余字节。
    pub fn from_header(pdf: &[u8]) -> Option<Self> {
        let prefix = &pdf[..pdf.len().min(1024)];
        let start = find_from(prefix, 0, b"%PDF-")? + b"%PDF-".len();
        let token = pdf.get(start..start + 3)?;
        if pdf
            .get(start + 3)
            .is_some_and(|b| !b.is_ascii_whitespace() && *b != 0)
        {
            return None;
        }
        Self::parse(token)
    }

    /// 完整版本号，不接受多余的后缀或未定义的版本。
    pub fn parse(text: &[u8]) -> Option<Self> {
        match text {
            [b'1', b'.', minor @ b'0'..=b'7'] => Some(Self {
                major: 1,
                minor: minor - b'0',
            }),
            b"2.0" => Some(Self { major: 2, minor: 0 }),
            _ => None,
        }
    }

    /// 只需版本时使用。还需要注释时用 [super::annotation_index_with_version] 共用索引。
    pub fn document(pdf: &[u8]) -> Option<Self> {
        ObjectIndex::new(pdf).version()
    }

    /// 是否低于注释支持边界。
    pub fn below_annotation_support(self) -> bool {
        self < Self::ANNOTATION_MIN
    }

    /// 用于信息栏/诊断的文本。
    pub fn label(self) -> String {
        format!("{}.{}", self.major, self.minor)
    }
}

// 名称可能使用 #xx 转义。只保留完整且已定义的版本名称，不解析字符串或实数。
fn version_name(value: &[u8]) -> Option<PdfVersion> {
    let name = value.strip_prefix(b"/")?;
    if !name.contains(&b'#') {
        return PdfVersion::parse(name);
    }
    [
        b"1.0", b"1.1", b"1.2", b"1.3", b"1.4", b"1.5", b"1.6", b"1.7", b"2.0",
    ]
    .into_iter()
    .find(|candidate| name_is(name, *candidate))
    .and_then(|candidate| PdfVersion::parse(candidate))
}

// 间接值只需保留版本名称。三个字符全部转义时也只占九个字节。
pub(super) fn name_end(body: &[u8]) -> Option<usize> {
    let name = body.strip_prefix(b"/")?;
    let len = name
        .iter()
        .take(10)
        .take_while(|b| !is_delimiter(**b))
        .count();
    let end = 1 + len;
    version_name(&body[..end]).map(|_| end)
}

pub(super) fn ends_object(body: &[u8]) -> bool {
    let mut cursor = 0;
    skip_space(body, &mut cursor);
    body[cursor..]
        .strip_prefix(b"endobj")
        .is_some_and(|tail| tail.first().is_none_or(|b| is_delimiter(*b)))
}

impl ObjectIndex<'_> {
    pub(super) fn version(&self) -> Option<PdfVersion> {
        PdfVersion::from_header(self.pdf).max(self.catalog_version())
    }

    fn catalog_version(&self) -> Option<PdfVersion> {
        let root = self.root_ref().ok()?;
        let dict = self.dict(root)?;
        let entries = fields(dict).ok()?;
        let value = |key| unique_range(&entries, key).ok().flatten().map(|r| &dict[r]);
        let version = value(b"Version")?;
        if !name_is(value(b"Type")?.strip_prefix(b"/")?, b"Catalog") {
            return None;
        }
        self.dict(parse_ref_at(value(b"Pages")?, &mut 0)?)?;
        // 直接对象应在字典后结束，流字典不能作为目录。对象流内的条目已检查边界。
        if let Some(body) = self.object_body(root) {
            if !ends_object(&body[dict.len()..]) {
                return None;
            }
        }
        if let Some(reference) = parse_ref_at(version, &mut 0) {
            version_name(&self.objects.get(&reference)?.bytes)
        } else {
            version_name(version)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    const HEADER: &[u8] = include_bytes!("../../../../test_samples/version-header.pdf");
    const RAISED: &[u8] = include_bytes!("../../../../test_samples/version-catalog.pdf");

    fn revision(pdf: &[u8], root: u32, fields: &str) -> Vec<u8> {
        let mut trailer = ObjectIndex::new(pdf).trailer().unwrap();
        trailer.root = PdfObjectRef { num: root, gen: 0 };
        trailer.size = trailer.size.max(10);
        let mut out = pdf.to_vec();
        let mut entries = vec![(trailer.root, out.len())];
        writeln!(
            out,
            "{root} 0 obj\n<< /Type /Catalog /Pages 2 0 R {fields} >>\nendobj"
        )
        .unwrap();
        if fields.contains("/Version 9 ") {
            entries.push((PdfObjectRef { num: 9, gen: 0 }, out.len()));
            writeln!(out, "9 0 obj\n/1.6 % indirect version\nendobj").unwrap();
        }
        crate::pdf_patch::append_xref(trailer, out, entries).unwrap()
    }

    #[test]
    fn version_and_pages_use_one_current_directory() {
        for (pdf, expected) in [(HEADER, "1.4"), (RAISED, "1.7")] {
            let before = SCANS.get();
            let (version, pages) = annotation_index_with_version(pdf);
            assert_eq!(SCANS.get() - before, 1);
            assert_eq!(version.unwrap().label(), expected);
            let pages = pages.unwrap();
            assert_eq!(pages.len(), 1);
            assert_eq!(
                pages[0].as_ref().unwrap()[0].reference,
                Some(PdfObjectRef { num: 6, gen: 0 })
            );
        }
        // 旧 Catalog 仍然可寻址，只有 /Root 指向的新对象有效。
        let changed = revision(RAISED, 8, "/Ver#73ion % comment\n /1#2E5");
        assert_eq!(PdfVersion::document(&changed).unwrap().label(), "1.5");
        let removed = revision(&changed, 8, "");
        assert_eq!(PdfVersion::document(&removed).unwrap().label(), "1.4");
        let indirect = revision(HEADER, 1, "/Version 9 0 R");
        assert_eq!(PdfVersion::document(&indirect).unwrap().label(), "1.6");
        let mut high = indirect;
        high[7] = b'7';
        assert_eq!(PdfVersion::document(&high).unwrap().label(), "1.7");
    }

    #[test]
    fn invalid_or_unrelated_version_cannot_raise_the_header() {
        for field in [
            "/Details << /Version /2.0 >> /Label (/Version /1.7)",
            "/Version /1.7 /#56ersion /2.0",
            "/Version /1.7suffix",
            "/Version /1.7.1",
            "/Version /1.9",
            "/Version 1.7",
            "/Version (1.7)",
            "/VersionMissing /1.7",
            "/Version [ /1.7 ]",
            "/Version 9 1 R",
            "/Version 77 0 R",
            "/Version /2.0 /Type /Other",
        ] {
            let pdf = revision(RAISED, 1, field);
            assert_eq!(
                PdfVersion::document(&pdf).unwrap().label(),
                "1.4",
                "{field}"
            );
        }
        let mut broken = RAISED.to_vec();
        let root = find_from(&broken, HEADER.len(), b"/Root 1").unwrap();
        broken[root + 6] = b'9';
        let (version, pages) = annotation_index_with_version(&broken);
        assert!(pages.is_err());
        assert_eq!(version.unwrap().label(), "1.4");
        assert!(PdfVersion::from_header(b"%PDF-1.7junk\n").is_none());
        let mut late = vec![b' '; 1024];
        late.extend_from_slice(b"%PDF-2.0\n");
        assert!(PdfVersion::from_header(&late).is_none());
    }

    #[test]
    fn version_inside_a_flate_object_stream_follows_its_xref() {
        // 增量修订把 1 号目录和 8 号版本名称放进 9 号对象流，沿 /Prev 继承页面。
        let prev = ObjectIndex::new(RAISED).trailer().unwrap().startxref;
        let catalog = "<< /Type /Catalog /Pages 2 0 R /Version 8 0 R >> ";
        let header = format!("1 0 8 {} ", catalog.len());
        let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        write!(z, "{header}{catalog}/2.0").unwrap();
        let data = z.finish().unwrap();
        let mut out = RAISED.to_vec();
        let stream = out.len();
        writeln!(
            out,
            "9 0 obj\n<< /Type /ObjStm /N 2 /First {} /Length {} /Filter /FlateDecode >>\nstream",
            header.len(),
            data.len()
        )
        .unwrap();
        out.extend(data);
        writeln!(out, "\nendstream\nendobj").unwrap();
        let xref = out.len();
        writeln!(out,"10 0 obj\n<< /Type /XRef /Size 11 /Root 1 0 R /Prev {prev} /Index [1 1 8 3] /W [1 4 1] /Length 24 >>\nstream").unwrap();
        for (kind, num, slot) in [(2, 9, 0), (2, 9, 1), (1, stream, 0), (1, xref, 0)] {
            out.push(kind);
            out.extend((num as u32).to_be_bytes());
            out.push(slot);
        }
        writeln!(out, "\nendstream\nendobj\nstartxref\n{xref}\n%%EOF").unwrap();
        let (version, pages) = annotation_index_with_version(&out);
        assert_eq!(version.unwrap().label(), "2.0");
        assert_eq!(pages.unwrap()[0].as_ref().unwrap().len(), 1);
        // 用同一对象号覆盖压缩目录，旧对象流不能再提升版本。
        let direct = revision(&out, 1, "/Version /1.5");
        assert_eq!(PdfVersion::document(&direct).unwrap().label(), "1.5");
    }
}
