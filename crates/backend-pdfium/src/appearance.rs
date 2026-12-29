//! 增量写回和 PDFium 全量导出共用的线条绘制指令，坐标均为未旋转的页面空间。
use pdfcore::annotation::{STRIKE_FRACTION, TEXT_MARK_LINE_WIDTH, UNDERLINE_GAP};
use pdfcore::prelude::{Point, Rect};
use std::fmt::Write;

fn stroke(color: [u8; 3], width: f32, use_gs: bool) -> String {
    let [r, g, b] = color.map(|value| f32::from(value) / 255.0);
    let graphics = if use_gs { " /GS gs" } else { "" };
    format!("q{graphics} {r:.3} {g:.3} {b:.3} RG {} w", number(width))
}

pub(crate) fn lines(quads: &[Rect], middle: bool, color: [u8; 3], use_gs: bool) -> String {
    let mut content = stroke(color, TEXT_MARK_LINE_WIDTH, use_gs);
    for quad in quads {
        let y = if middle {
            quad.y + quad.height * STRIKE_FRACTION
        } else {
            quad.y - UNDERLINE_GAP
        };
        let y = number(y);
        write!(
            content,
            " {} {y} m {} {y} l",
            number(quad.x),
            number(quad.x + quad.width)
        )
        .unwrap();
    }
    content.push_str(" S Q");
    content
}

pub(crate) fn ink(points: &[Point], width: f32, color: [u8; 3]) -> String {
    let mut content = stroke(color, width.max(0.1), true);
    content.push_str(" 1 J 1 j");
    for (i, p) in points.iter().enumerate() {
        let op = if i == 0 { 'm' } else { 'l' };
        write!(content, " {} {} {op}", number(p.x), number(p.y)).unwrap();
    }
    content.push_str(" S Q");
    content
}

fn number(value: f32) -> String {
    if !value.is_finite() {
        return "0.00".to_string();
    }
    // 与 /InkList 和 /Border 使用同一种十进制舍入，避免临界值二次舍入。
    let rounded = format!("{value:.2}");
    if rounded == "-0.00" {
        "0.00".into()
    } else {
        rounded
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn numbers_are_finite_and_fixed_precision() {
        assert_eq!(number(12.345), "12.35");
        assert_eq!(number(1.005), format!("{:.2}", 1.005_f32));
        assert_eq!(number(-0.001), "0.00");
        assert_eq!(number(f32::NAN), "0.00", "NaN 绝不能进内容流");
        assert_eq!(number(f32::INFINITY), "0.00");
    }
}
