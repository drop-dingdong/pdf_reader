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
            if self.threads.anchor(row.id) != row.id {
                "回复"
            } else {
                row.label
            },
            FontId::proportional(12.0),
            ui.visuals().text_color(),
        );
        let left = x + 11.0 + columns.kind + 6.0;
        let right = rect.right() - 28.0;
        let mut end = right;
        let mut compact = None;
        let status = self
            .annotation_status(annotation)
            .map(|s| (s.label, s.icon))
            .or_else(|| {
                self.annotation_access(annotation)
                    .inline
                    .then_some(("内联", Icon::Link))
            });
        if let Some((tag, icon)) = status {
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
