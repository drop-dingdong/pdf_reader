//! 单条注释的 PDF 限制。只描述原件，页索引、来源、关联等限制由调用方叠加。
const READ_ONLY: i64 = 64;
const LOCKED: i64 = 128;
const LOCKED_CONTENTS: i64 = 512;

/// PDF 注释的原始操作限制，和页面可写性分别判断。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AnnotationProtection {
    flags: i64,
    rich_only: bool,
}

impl AnnotationProtection {
    pub(super) fn new(flags: i64, rich_text: bool, contents: Option<&[u8]>) -> Self {
        Self {
            flags: flags & (READ_ONLY | LOCKED | LOCKED_CONTENTS),
            rich_only: rich_text && !contents.is_some_and(has_plain_text),
        }
    }

    /// 已有富文本，但无法确认存在可供编辑的普通正文。
    pub fn rich_only(self) -> bool {
        self.rich_only
    }

    /// 仅在读入原件时核对。用户在编辑器中主动清空普通正文后仍须允许撤销。
    pub fn with_readback(mut self, rich_text: bool, body: Option<&str>) -> Self {
        self.rich_only |= rich_text && body.is_none_or(|s| s.trim().is_empty());
        self
    }

    /// 回复是独立的文字注释，不会重写父项的富文本。对有权限标志的原件保守处理。
    pub fn check_reply(self) -> Result<(), &'static str> {
        if self.flags != 0 {
            Err("此注释只读或已锁定，不能添加回复")
        } else {
            Ok(())
        }
    }

    /// 能否修改或清空正文。
    pub fn check_body(self) -> Result<(), &'static str> {
        if self.rich_only {
            Err("富文本受保护，无法确认普通正文，请使用支持富文本的阅读器编辑")
        } else if self.flags & READ_ONLY != 0 {
            Err("此注释只读")
        } else if self.flags & LOCKED_CONTENTS != 0 {
            Err("此注释的正文已锁定")
        } else {
            Ok(())
        }
    }

    /// 能否移除整条注释。LockedContents 不禁止删除。
    pub fn check_delete(self) -> Result<(), &'static str> {
        if self.flags & READ_ONLY != 0 {
            Err("此注释只读")
        } else if self.flags & LOCKED != 0 {
            Err("此注释已锁定，不能删除或移动")
        } else {
            Ok(())
        }
    }

    /// 样式修改和对象重建都要求无锁定且未受富文本保护。
    pub fn can_rebuild(self) -> bool {
        self == Self::default()
    }
}

// 只有带 /RC 时需要此检查。独立写回入口没有应用的正文模型，不能仅凭存在
// /Contents 键就允许替换。无法核实的间接值、空串、BOM 和纯空白均予以保护。
fn has_plain_text(value: &[u8]) -> bool {
    let mut bytes = Vec::new();
    if let Some(raw) = value.strip_prefix(b"(").and_then(|s| s.strip_suffix(b")")) {
        let mut input = raw.iter().copied().peekable();
        while let Some(c) = input.next() {
            if c != b'\\' {
                bytes.push(c);
                continue;
            }
            match input.next() {
                Some(b'\r') => {
                    input.next_if_eq(&b'\n');
                }
                Some(b'\n') => {}
                Some(b'n' | b'r' | b't' | b'f' | b'b') => bytes.push(b' '),
                Some(d @ b'0'..=b'7') => {
                    let mut n = d - b'0';
                    for _ in 0..2 {
                        let Some(d) = input.next_if(|d| matches!(d, b'0'..=b'7')) else {
                            break;
                        };
                        n = n.wrapping_mul(8).wrapping_add(d - b'0');
                    }
                    bytes.push(n);
                }
                Some(other) => bytes.push(other),
                None => return false,
            }
        }
    } else if let Some(hex) = value.strip_prefix(b"<").and_then(|s| s.strip_suffix(b">")) {
        let mut digits = hex.iter().filter(|b| !b.is_ascii_whitespace());
        while let Some(&hi) = digits.next() {
            let lo = digits.next().copied().unwrap_or(b'0');
            let (Some(a), Some(b)) = ((hi as char).to_digit(16), (lo as char).to_digit(16)) else {
                return false;
            };
            bytes.push((a * 16 + b) as u8);
        }
    } else {
        return false;
    }
    if let Some(wide) = bytes.strip_prefix(&[0xfe, 0xff]) {
        let (units, []) = wide.as_chunks::<2>() else {
            return false;
        };
        let mut visible = false;
        for c in char::decode_utf16(units.iter().map(|b| u16::from_be_bytes(*b))) {
            let Ok(c) = c else { return false };
            visible |= c != '\0' && !c.is_whitespace();
        }
        return visible;
    }
    if let Some(utf8) = bytes.strip_prefix(b"\xef\xbb\xbf") {
        return std::str::from_utf8(utf8)
            .is_ok_and(|s| s.chars().any(|c| c != '\0' && !c.is_whitespace()));
    }
    bytes.iter().any(|b| *b != 0 && !b.is_ascii_whitespace())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rich_text_needs_a_nonblank_fallback() {
        for raw in [
            "null",
            "()",
            "(  )",
            "(\\040\\n)",
            "<>",
            "<FEFF>",
            "<fe ff 00 20>",
            "<efbbbf>",
            "<EFBBBFE38080>",
            "<FEFF0041D800>",
            "(\\376\\377\\000\\040)",
            "5 0 R",
        ] {
            assert!(!has_plain_text(raw.as_bytes()), "{raw}");
        }
        for raw in ["(old)", "(\\101)", "<FEFF4E2D>", "<6162>"] {
            assert!(has_plain_text(raw.as_bytes()), "{raw}");
        }
        let p = AnnotationProtection::new(4, true, Some(b"(old)"));
        assert!(!p.with_readback(true, Some("old")).rich_only());
        assert!(p.with_readback(true, None).rich_only());
        assert!(AnnotationProtection::new(4, false, None)
            .check_body()
            .is_ok());
    }
}
