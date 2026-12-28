//! 只为可见行排版。页号与类型使用统一列宽，正文占用到右侧状态或菜单为止。
use super::*;
use egui::{Color32, FontId};
use icons::Icon;

pub(super) struct Columns {
    page: f32,
    kind: f32,
    status_width: f32,
}

impl Columns {
    pub(super) fn new(ui: &egui::Ui, width: f32, recent: bool, rows: &[AnnotationRow]) -> Self {
        let measure = |text: &str| {
            ui.painter()
                .layout_no_wrap(text.to_owned(), FontId::proportional(12.0), Color32::WHITE)
                .size()
                .x
                .ceil()
        };
        let kind = measure("下划线").max(measure("删除线")).max(36.0);
        let mut page = 0.0;
        if recent {
            let max_page = rows
                .iter()
                .map(|r| r.page.display_number())
                .max()
                .unwrap_or(1);
            let needed = measure(&"8".repeat(max_page.to_string().len())) + 7.0;
            // 很窄时保留类型和正文，页号仍可在悬停提示中查看。
            if width >= needed + kind + 108.0 {
                page = needed;
            }
        }
        Self {
            page,
            kind,
            status_width: measure("正文锁定").max(measure("禁止删除")),
        }
    }
}

impl PdfReaderApp {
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

    fn annotation_status(&self, annotation: &Annotation) -> Option<(&'static str, Icon)> {
        let access = self.annotation_access(annotation);
        if access.readonly {
            Some(("只读", Icon::Locked))
        } else if self.rich_preview(annotation.id).is_some() {
            Some(("富文本", Icon::TextPreview))
        } else if access.body_error.is_some() {
            Some(("正文锁定", Icon::NoEdit))
        } else if access.delete_error.is_some() {
            Some(("禁止删除", Icon::NoDelete))
        } else if access.inline {
            Some(("内联", Icon::Link))
        } else {
            None
        }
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
            egui::pos2(x + 11.0, y),
            Align2::LEFT_CENTER,
            row.label,
            FontId::proportional(12.0),
            ui.visuals().text_color(),
        );
        let left = x + 11.0 + columns.kind + 6.0;
        let right = rect.right() - 28.0;
        let mut end = right;
        let mut compact = None;
        if let Some((tag, icon)) = self.annotation_status(annotation) {
            let galley = painter.layout_no_wrap(tag.into(), FontId::proportional(11.5), weak);
            let size = galley.size();
            if right - left >= columns.status_width + 54.0 {
                painter.galley(egui::pos2(right - size.x, y - size.y / 2.0), galley, weak);
                end -= size.x + 7.0;
            } else {
                compact = Some(icon);
                end -= 18.0;
            }
        }
        let summary = if matches!(self.rich_preview(row.id), Some(RichPreview::Unavailable)) {
            "无法读取富文本".to_string()
        } else {
            body_summary(self.annotation_list_body(annotation))
        };
        if end > left {
            let color = ui.visuals().strong_text_color();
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
        if let Some(line) = annotation_time_line(a.created, a.modified) {
            ui.weak(line);
        }
        if let Some(reason) = access.body_error {
            ui.label(reason);
        }
        if let Some(reason) = access
            .delete_error
            .filter(|r| Some(*r) != access.body_error)
        {
            ui.label(reason);
        }
        if self.rich_preview(row.id).is_some() {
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
