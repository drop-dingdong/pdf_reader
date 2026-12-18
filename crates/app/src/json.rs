//! 自定义存档、设置、写回任务与回放共用的 JSON 语法和字符串转义。
//! 各文件的字段约束由对应模块处理。

use std::fmt::Write as _;

/// 本模块的错误类型（避开 pdfcore prelude 里的 `Result` 别名）。
pub(crate) type Parsed<T> = std::result::Result<T, String>;

pub(crate) fn quote(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    push_escaped(&mut out, value);
    out.push('"');
    out
}

pub(crate) fn escape(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    push_escaped(&mut out, value);
    out
}

fn push_escaped(out: &mut String, value: &str) {
    for ch in value.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\0'..='\u{1f}' => {
                let _ = write!(out, "\\u{:04x}", ch as u32);
            }
            _ => out.push(ch),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Json {
    /// 空值
    Null,
    /// 布尔
    Bool(bool),
    /// 非负整数字面量单独保存，避免图片修订号经过浮点转换。
    Unsigned(u64),
    /// 数字
    Number(f64),
    /// 字符串
    Str(String),
    /// 数组
    Array(Vec<Json>),
    /// 对象（保持键顺序）
    Object(Vec<(String, Json)>),
}

impl Json {
    pub(crate) fn parse(text: &str) -> Parsed<Json> {
        let mut parser = Parser {
            bytes: text.as_bytes(),
            position: 0,
        };
        let value = parser.value(0)?;
        parser.skip_whitespace();
        if parser.position != parser.bytes.len() {
            return Err("末尾有多余内容".to_string());
        }
        Ok(value)
    }

    pub(crate) fn as_object(&self) -> Option<&[(String, Json)]> {
        match self {
            Json::Object(items) => Some(items),
            _ => None,
        }
    }

    pub(crate) fn as_array(&self) -> Option<&[Json]> {
        match self {
            Json::Array(items) => Some(items),
            _ => None,
        }
    }
}

impl Json {
    fn get_from<'b>(items: &'b [(String, Json)], key: &str) -> Option<&'b Json> {
        items
            .iter()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value)
    }
}

pub(crate) trait JsonLookup {
    fn field(&self, key: &str) -> Option<&Json>;
}

impl JsonLookup for Vec<(String, Json)> {
    fn field(&self, key: &str) -> Option<&Json> {
        Json::get_from(self, key)
    }
}

impl JsonLookup for [(String, Json)] {
    fn field(&self, key: &str) -> Option<&Json> {
        Json::get_from(self, key)
    }
}

impl Json {
    pub(crate) fn as_str(&self) -> Option<&str> {
        match self {
            Json::Str(text) => Some(text),
            _ => None,
        }
    }

    pub(crate) fn as_number(&self) -> Option<f32> {
        match self {
            Json::Unsigned(value) => Some(*value as f32),
            Json::Number(value) => Some(*value as f32),
            _ => None,
        }
    }

    /// 精确整数（Unix 秒这类值不能用 f32 读，会把分钟级精度丢掉）。
    pub(crate) fn as_i64(&self) -> Option<i64> {
        match self {
            Json::Unsigned(value) => i64::try_from(*value).ok(),
            Json::Number(value) if value.is_finite() && value.fract() == 0.0 => Some(*value as i64),
            _ => None,
        }
    }

    pub(crate) fn as_bool(&self) -> Option<bool> {
        match self {
            Json::Bool(value) => Some(*value),
            _ => None,
        }
    }
}

struct Parser<'a> {
    /// 输入字节
    bytes: &'a [u8],
    /// 当前位置
    position: usize,
}

impl Parser<'_> {
    fn skip_whitespace(&mut self) {
        while let Some(byte) = self.bytes.get(self.position) {
            if matches!(byte, b' ' | b'\t' | b'\n' | b'\r') {
                self.position += 1;
            } else {
                break;
            }
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.position).copied()
    }

    fn value(&mut self, depth: usize) -> Parsed<Json> {
        if depth > 64 {
            return Err("JSON 嵌套过深".into());
        }
        self.skip_whitespace();
        match self.peek() {
            Some(b'{') => self.object(depth),
            Some(b'[') => self.array(depth),
            Some(b'"') => self.string().map(Json::Str),
            Some(b't') | Some(b'f') | Some(b'n') => self.literal(),
            Some(_) => self.number(),
            None => Err("意外的结尾".to_string()),
        }
    }

    fn object(&mut self, depth: usize) -> Parsed<Json> {
        self.position += 1; // '{'
        let mut items = Vec::new();
        loop {
            self.skip_whitespace();
            if items.is_empty() && self.peek() == Some(b'}') {
                self.position += 1;
                return Ok(Json::Object(items));
            }
            if self.peek() != Some(b'"') {
                return Err("对象键不合法".into());
            }
            let key = self.string()?;
            self.skip_whitespace();
            if self.peek() != Some(b':') {
                return Err("对象缺少冒号".into());
            }
            self.position += 1;
            items.push((key, self.value(depth + 1)?));
            self.skip_whitespace();
            match self.peek() {
                Some(b',') => self.position += 1,
                Some(b'}') => {
                    self.position += 1;
                    return Ok(Json::Object(items));
                }
                _ => return Err("对象缺少逗号或右括号".into()),
            }
        }
    }

    fn array(&mut self, depth: usize) -> Parsed<Json> {
        self.position += 1; // '['
        let mut items = Vec::new();
        loop {
            self.skip_whitespace();
            if items.is_empty() && self.peek() == Some(b']') {
                self.position += 1;
                return Ok(Json::Array(items));
            }
            items.push(self.value(depth + 1)?);
            self.skip_whitespace();
            match self.peek() {
                Some(b',') => self.position += 1,
                Some(b']') => {
                    self.position += 1;
                    return Ok(Json::Array(items));
                }
                _ => return Err("数组缺少逗号或右括号".to_string()),
            }
        }
    }

    fn string(&mut self) -> Parsed<String> {
        self.position += 1; // '"'
        let mut out = String::new();
        loop {
            match self.peek() {
                Some(b'"') => {
                    self.position += 1;
                    return Ok(out);
                }
                Some(b'\\') => {
                    self.position += 1;
                    match self.peek() {
                        Some(b'"') => out.push('"'),
                        Some(b'\\') => out.push('\\'),
                        Some(b'/') => out.push('/'),
                        Some(b'n') => out.push('\n'),
                        Some(b'r') => out.push('\r'),
                        Some(b't') => out.push('\t'),
                        Some(b'b') => out.push('\u{8}'),
                        Some(b'f') => out.push('\u{c}'),
                        Some(b'u') => {
                            self.position += 1;
                            let first = self.hex_quad()?;
                            let code = if (0xd800..=0xdbff).contains(&first) {
                                if !self.bytes[self.position..].starts_with(b"\\u") {
                                    return Err("缺少 Unicode 低代理项".into());
                                }
                                self.position += 2;
                                let second = self.hex_quad()?;
                                if !(0xdc00..=0xdfff).contains(&second) {
                                    return Err("非法 Unicode 低代理项".into());
                                }
                                0x10000 + ((first - 0xd800) << 10) + second - 0xdc00
                            } else {
                                first
                            };
                            out.push(char::from_u32(code).ok_or("非法 Unicode 转义")?);
                            continue;
                        }
                        _ => return Err("非法转义".to_string()),
                    }
                    self.position += 1;
                }
                Some(0..=31) => return Err("字符串含未转义的控制字符".into()),
                Some(_) => {
                    let start = self.position;
                    while matches!(self.peek(), Some(c) if c >= 32 && c != b'"' && c != b'\\') {
                        self.position += 1;
                    }
                    out.push_str(
                        std::str::from_utf8(&self.bytes[start..self.position])
                            .map_err(|e| e.to_string())?,
                    );
                }
                None => return Err("字符串未闭合".to_string()),
            }
        }
    }

    fn literal(&mut self) -> Parsed<Json> {
        for (text, value) in [
            ("true", Json::Bool(true)),
            ("false", Json::Bool(false)),
            ("null", Json::Null),
        ] {
            if self.bytes[self.position..].starts_with(text.as_bytes()) {
                self.position += text.len();
                return Ok(value);
            }
        }
        Err("非法字面量".to_string())
    }

    fn hex_quad(&mut self) -> Parsed<u32> {
        let mut code = 0;
        for _ in 0..4 {
            let digit = self
                .peek()
                .and_then(|b| char::from(b).to_digit(16))
                .ok_or("Unicode 转义需要四位十六进制数字")?;
            self.position += 1;
            code = code * 16 + digit;
        }
        Ok(code)
    }

    fn digits(&mut self) -> Parsed<()> {
        let start = self.position;
        while matches!(self.peek(), Some(b'0'..=b'9')) {
            self.position += 1;
        }
        if self.position == start {
            return Err(format!("第 {} 字节缺少数字", start + 1));
        }
        Ok(())
    }

    fn number(&mut self) -> Parsed<Json> {
        let start = self.position;
        if self.peek() == Some(b'-') {
            self.position += 1;
        }
        if self.peek() == Some(b'0') {
            self.position += 1;
        } else {
            self.digits()?;
        }
        if self.peek() == Some(b'.') {
            self.position += 1;
            self.digits()?;
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            self.position += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.position += 1;
            }
            self.digits()?;
        }
        let text =
            std::str::from_utf8(&self.bytes[start..self.position]).map_err(|e| e.to_string())?;
        if let Ok(value) = text.parse::<u64>() {
            return Ok(Json::Unsigned(value));
        }
        let value = text.parse::<f64>().map_err(|e| e.to_string())?;
        if !value.is_finite() {
            return Err("数字超出范围".into());
        }
        Ok(Json::Number(value))
    }
}
