//! 只为可见行排版。页号与类型使用统一列宽，正文占用到右侧状态或菜单为止。
use super::*;
use egui::{Color32, FontId};
use icons::Icon;

const COLOR_WIDTH: f32 = 11.;
const KIND_GAP: f32 = 6.;
const MENU_WIDTH: f32 = 28.;
const STATUS_FONT: f32 = 11.5;
const STATUS_GAP: f32 = 7.;
const ICON_WIDTH: f32 = 18.;

pub(super) struct Columns {
    page: f32,
    kind: f32,
    status_width: f32,
    compact: bool,
    pub(super) max_indent: f32,
}

impl Columns {
    pub(super) fn new(ui: &egui::Ui, width: f32, recent: bool, content: &ColumnContent) -> Self {
        let measure = |text: &str, size| {
            ui.painter()
                .layout_no_wrap(text.to_owned(), FontId::proportional(size), Color32::WHITE)
                .size()
                .x
                .ceil()
        };
        let kind = measure("下划线", 12.).max(measure("删除线", 12.)).max(36.);
        let available = width
            - ROW_INSET
            - COLOR_WIDTH
            - kind
            - KIND_GAP
            - MENU_WIDTH
            - if content.has_threads {
                THREAD_TOGGLE
            } else {
                0.
            };
        let widest = content
            .labels
            .iter()
            .map(|s| measure(s, STATUS_FONT))
            .fold(0., f32::max);
        let text_width = if content.labels.is_empty() {
            0.
        } else {
            widest + STATUS_GAP
        };
        // 给正文留至少 54 pt 再显示状态文字，最近视图再有余量才显示页号。
        // 切换点不依赖单行缩进或回复数，也不会因收起页号而反复切换。
        let compact = text_width > 0. && available < text_width + 54.;
        let status_width = if compact { ICON_WIDTH } else { text_width };
        let mut page = 0.;
        if recent {
            let needed = measure(&"8".repeat(content.max_page.to_string().len()), 12.) + 7.;
            if available >= needed + text_width + 54. {
                page = needed;
            }
        }
        Self {
            page,
            kind,
            status_width,
            compact,
            max_indent: (available - page - status_width - 32.).max(0.),
        }
    }
}

impl PdfReaderApp {
    pub(super) fn sidebar_status(&self, annotation: &Annotation) -> Option<(&'static str, Icon)> {
        let access = self.annotation_access(annotation);
        self.annotation_status_with_access(annotation, &access)
            .map(|s| (s.label, s.icon))
            .or_else(|| access.inline.then_some(("内联", Icon::Link)))
    }

    fn annotation_list_body<'a>(&'a self, annotation: &'a Annotation) -> Option<&'a str> {
        match self.rich_preview(annotation.id) {
            Some(RichPreview::Plain(text)) => Some(text),
            Some(RichPreview::Unavailable) => None,
            None => annotation.body.as_deref(),
        }
    }

    /// 查询词已在遍历前转换为小写，不把显示占位符计入搜索结果。
    pub(in crate::app) fn annotation_matches_query(
        &self,
        annotation: &Annotation,
        query: &str,
    ) -> bool {
        [
            self.annotation_list_body(annotation),
            annotation.author.as_deref(),
        ]
        .into_iter()
        .flatten()
        .any(|s| s.to_lowercase().contains(query))
    }

    pub(super) fn paint_annotation_columns(
        &mut self,
        ui: &egui::Ui,
        row: &AnnotationRow,
        rect: egui::Rect,
        columns: &Columns,
    ) {
        let Some(annotation) = self.annotations.get(row.id) else {
            return;
        };
        let painter = ui.painter();
        let weak = ui.visuals().weak_text_color();
        let y = rect.center().y;
        let x = rect.left() + columns.page;
        if columns.page > 0.0 {
            painter.text(
                egui::pos2(x - 7.0, y),
                Align2::RIGHT_CENTER,
                row.page.display_number().to_string(),
                FontId::proportional(12.0),
                weak,
            );
        }
        let [r, g, b] = annotation.color;
        painter.circle(
            egui::pos2(x + 4.0, y),
            3.2,
            Color32::from_rgb(r, g, b),
            egui::Stroke::new(0.7, weak),
        );
        painter.text(
            egui::pos2(x + COLOR_WIDTH, y),
            Align2::LEFT_CENTER,
            if self.threads.anchor(row.id) != row.id {
                "回复"
            } else {
                row.label
            },
            FontId::proportional(12.0),
            ui.visuals().text_color(),
        );
        let left = x + COLOR_WIDTH + columns.kind + KIND_GAP;
        let right = rect.right() - MENU_WIDTH;
        let mut end = right;
        let mut compact = None;
        if let Some((tag, icon)) = self.sidebar_status(annotation) {
            end -= columns.status_width;
            if columns.compact {
                compact = Some(icon);
            } else {
                let galley =
                    painter.layout_no_wrap(tag.into(), FontId::proportional(STATUS_FONT), weak);
                let size = galley.size();
                painter.galley(egui::pos2(right - size.x, y - size.y / 2.0), galley, weak);
            }
        }
        let failed = matches!(self.rich_preview(row.id), Some(RichPreview::Unavailable));
        let summary = if failed {
            "无法读取富文本".to_string()
        } else {
            body_summary(self.annotation_list_body(annotation))
        };
        let count = self.threads.node(row.id).map_or(0, |n| n.descendants);
        if count > 0 && end - left > 58. {
            let label = format!("+{count}");
            let galley = painter.layout_no_wrap(label, FontId::proportional(11.), weak);
            let size = galley.size();
            end -= size.x;
            painter.galley(egui::pos2(end, y - size.y / 2.), galley, weak);
            end -= 6.;
        }
        if end > left {
            let color = if failed {
                float_palette(self.dark_mode).warning
            } else {
                ui.visuals().strong_text_color()
            };
            let job = overflow_layout(&summary, FontId::proportional(13.0), color, end - left, 1);
            let galley = painter.layout_job(job);
            let area = egui::Rect::from_min_max(
                egui::pos2(left, rect.top()),
                egui::pos2(end, rect.bottom()),
            );
            painter.with_clip_rect(area).galley(
                egui::pos2(left, y - galley.size().y / 2.0),
                galley,
                color,
            );
        }
        if let Some(icon) = compact {
            self.paint_icon(ui, icon, egui::pos2(right - 6.5, y), 13.0, weak);
        }
    }

    pub(super) fn annotation_tooltip(&self, ui: &mut egui::Ui, row: &AnnotationRow) {
        let Some(a) = self.annotations.get(row.id) else {
            return;
        };
        let access = self.annotation_access(a);
        let origin = if self.annotation_pdf.external_ids.contains(&row.id) {
            "外部"
        } else {
            "自有"
        };
        let inline = if access.inline { " · 内联" } else { "" };
        ui.set_max_width(360.0);
        ui.label(format!(
            "第 {} 页 · {} · {} · {origin}{inline}",
            row.page.display_number(),
            row.label,
            a.author.as_deref().unwrap_or("未署名")
        ));
        if let Some(parent) = self
            .threads
            .node(row.id)
            .and_then(|n| n.parent)
            .and_then(|p| self.annotations.get(p))
        {
            ui.weak(format!(
                "回复 {} · {}",
                parent.author.as_deref().unwrap_or("未署名"),
                body_summary(self.annotation_list_body(parent))
            ));
        }
        if let Some(line) = annotation_time_line(a.created, a.modified) {
            ui.weak(line);
        }
        if let Some(reason) = access.body_error {
            ui.label(reason.detail);
        }
        if let Some(reason) = access
            .delete_error
            .filter(|r| Some(*r) != access.body_error)
        {
            ui.label(reason.detail);
        }
        if matches!(self.rich_preview(row.id), Some(RichPreview::Plain(_))) {
            ui.weak("富文本 · 仅显示纯文字");
        }
        ui.separator();
        let body = self
            .rich_preview(row.id)
            .map(RichPreview::display)
            .or(a.body.as_deref())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or("无正文");
        egui::ScrollArea::vertical()
            .max_height(240.0)
            .show(ui, |ui| {
                ui.add(egui::Label::new(body).wrap().selectable(true));
            });
    }
}

#[test]
fn annotation_column_uses_only_statuses_present_in_the_document() {
    let ctx = egui::Context::default();
    ctx.run_ui(Default::default(), |ui| {
        let mut content = ColumnContent::default();
        let wide = |content: &ColumnContent| Columns::new(ui, 320., false, content).status_width;
        assert_eq!(wide(&content), 0.);
        content.labels.push("只读");
        let short = wide(&content);
        content.labels.push("禁止删除");
        let long = wide(&content);
        assert!(short > 0. && long > short);
        content.labels.reverse();
        assert_eq!(wide(&content), long);
        let width = ROW_INSET
            + COLOR_WIDTH
            + Columns::new(ui, 320., false, &content).kind
            + KIND_GAP
            + MENU_WIDTH
            + 54.
            + short;
        assert!(Columns::new(ui, width, false, &content).compact);
        content.labels.remove(0);
        assert!(!Columns::new(ui, width, false, &content).compact);
    })
    .drop_without_applying_deltas();
}
