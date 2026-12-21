//! 文档搜索。搜索栏和画布使用同一份结果，编辑关键词时立即使上次结果失效。
use super::*;

#[derive(Default)]
pub(super) enum SearchResults {
    #[default]
    Idle,
    Matches {
        hits: Vec<SearchHit>,
        active: usize,
    },
    NotFound,
    Failed(String),
}

impl PdfReaderApp {
    pub(super) fn visible_search_hits(&self) -> (&[SearchHit], Option<usize>) {
        match &self.search_results {
            SearchResults::Matches { hits, active } if self.search_open => (hits, Some(*active)),
            _ => (&[], None),
        }
    }

    fn set_search_results(&mut self, result: pdfcore::error::Result<Vec<SearchHit>>) {
        self.search_results = match result {
            Ok(hits) if hits.is_empty() => SearchResults::NotFound,
            Ok(hits) => SearchResults::Matches { hits, active: 0 },
            Err(error) => SearchResults::Failed(error.to_string()),
        };
        self.goto_hit(0);
    }

    /// 首个可见矩形居中。无可见包围盒的命中仍能跳到所在页。
    fn goto_hit(&mut self, index: usize) {
        let SearchResults::Matches { hits, active } = &mut self.search_results else {
            return;
        };
        let Some(hit) = hits.get(index) else {
            return;
        };
        *active = index;
        let page = hit.page;
        self.commands.push(ViewerCommand::GoToPage(page));
        if let Some(rect) = hit.rects.first() {
            self.commands.push(ViewerCommand::CenterOnPagePoint {
                page,
                point: rect.center(),
            });
        }
    }

    pub(super) fn draw_search_bar_in_center(
        &mut self,
        ui: &mut egui::Ui,
        session: &DocumentSession,
    ) {
        if !self.search_open {
            return;
        }
        egui::Panel::bottom("search-bar").show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label("搜索：");
                let response = ui.add(
                    egui::TextEdit::singleline(&mut self.search_input)
                        .id(egui::Id::unique("document-search"))
                        .desired_width(180.0)
                        .hint_text("关键词"),
                );
                if self.focus_search {
                    response.request_focus();
                    self.focus_search = false;
                }
                if response.changed() {
                    self.search_results = SearchResults::Idle;
                }
                let submitted =
                    response.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                if (ui.button("查找").clicked() || submitted) && !self.search_input.is_empty() {
                    self.set_search_results(
                        session.search(&SearchQuery::new(self.search_input.clone())),
                    );
                }
                match &self.search_results {
                    SearchResults::Idle => {}
                    SearchResults::NotFound => {
                        ui.label("未找到")
                            .on_hover_text("扫描件若没有文本层，无法搜索。");
                    }
                    SearchResults::Failed(error) => {
                        ui.colored_label(ui.visuals().error_fg_color, "搜索失败")
                            .on_hover_text(error);
                    }
                    SearchResults::Matches { hits, active } => {
                        let count = hits.len();
                        let previous = ui.button("上一个").clicked();
                        let next = ui.button("下一个").clicked();
                        let mut index = *active;
                        if previous || next {
                            // 只有一处命中时，也要允许从别处跳回它。
                            index = if previous {
                                (index + count - 1) % count
                            } else {
                                (index + 1) % count
                            };
                            self.goto_hit(index);
                        }
                        ui.label(format!("{} / {}", index + 1, count));
                    }
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button("关闭").clicked() {
                        self.search_open = false;
                    }
                });
            });
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::replay::samples::Sample;
    use crate::app::test_support::{click, frame, reader, Scratch};
    use egui::{Event, Key, Modifiers, RawInput};

    fn press(app: &mut PdfReaderApp, ctx: &egui::Context, key: Key, modifiers: Modifiers) {
        let event = |pressed| Event::Key {
            key,
            physical_key: None,
            pressed,
            repeat: false,
            modifiers,
        };
        frame(
            app,
            ctx,
            RawInput {
                events: vec![
                    Event::ModifiersChanged(modifiers),
                    event(true),
                    event(false),
                ],
                ..Default::default()
            },
        );
    }

    fn type_text(app: &mut PdfReaderApp, ctx: &egui::Context, text: &str) {
        frame(
            app,
            ctx,
            RawInput {
                events: vec![
                    Event::ModifiersChanged(Modifiers::NONE),
                    Event::Text(text.into()),
                ],
                ..Default::default()
            },
        );
    }

    #[test]
    fn search_navigation_and_edits_share_the_current_results() {
        let _guard = crate::pdfium_test_lock();
        if backend_pdfium::pdfium().is_err() {
            return;
        }
        let dir = Scratch::new();
        let pdf = Sample::Search.write(&dir.0).unwrap();
        let mut app = reader();
        app.open(&pdf, None);
        let ctx = egui::Context::default();
        frame(
            &mut app,
            &ctx,
            RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1280., 760.),
                )),
                ..Default::default()
            },
        );
        let ctrl = Modifiers::CTRL | Modifiers::COMMAND;
        press(&mut app, &ctx, Key::F, ctrl);
        assert!(app.search_open);
        type_text(&mut app, &ctx, "b");
        press(&mut app, &ctx, Key::Enter, Modifiers::NONE);
        let (hits, active) = app.visible_search_hits();
        assert_eq!(hits.len(), 2);
        assert_eq!(active, Some(0));
        assert_eq!(hits[0].range, TextRange::new(2, 3));
        assert_eq!(hits[1].range, TextRange::new(3, 4));
        for (button, index) in [("上一个", 1), ("下一个", 0), ("下一个", 1)] {
            click(&mut app, &ctx, button);
            frame(&mut app, &ctx, Default::default());
            assert_eq!(app.visible_search_hits().1, Some(index));
            assert_eq!(
                app.session.as_ref().unwrap().state().current_page.get(),
                index as u32
            );
        }
        press(&mut app, &ctx, Key::Escape, Modifiers::NONE);
        assert!(!app.search_open && app.visible_search_hits().0.is_empty());
        press(&mut app, &ctx, Key::F, ctrl);
        assert_eq!(app.visible_search_hits().1, Some(1));
        press(&mut app, &ctx, Key::A, ctrl);
        press(&mut app, &ctx, Key::Backspace, Modifiers::NONE);
        assert!(app.search_input.is_empty());
        assert_eq!(app.visible_search_hits(), (&[][..], None));
        type_text(&mut app, &ctx, "a");
        press(&mut app, &ctx, Key::Enter, Modifiers::NONE);
        assert_eq!(app.visible_search_hits().0.len(), 2);
        click(&mut app, &ctx, "关闭");
        assert!(!app.search_open && app.visible_search_hits().0.is_empty());
        press(&mut app, &ctx, Key::F, ctrl);
        type_text(&mut app, &ctx, "z");
        assert!(matches!(app.search_results, SearchResults::Idle));
        assert_eq!(app.visible_search_hits(), (&[][..], None));
        click(&mut app, &ctx, "查找");
        assert!(matches!(app.search_results, SearchResults::NotFound));
        app.open(&pdf, None);
        assert!(!app.search_open && app.search_input.is_empty());
        assert!(matches!(app.search_results, SearchResults::Idle));
    }

    #[test]
    fn failed_query_cannot_leave_previous_highlights_or_jump_targets() {
        let mut app = reader();
        app.search_open = true;
        app.set_search_results(Ok(vec![SearchHit {
            page: PageIndex::FIRST,
            range: TextRange::new(1, 2),
            rects: vec![Rect::new(20., 40., 8., 12.)],
        }]));
        assert!(matches!(
            app.commands.last(),
            Some(ViewerCommand::CenterOnPagePoint { point, .. }) if *point == Point::new(24., 46.)
        ));
        app.commands.clear();
        app.set_search_results(Err(CoreError::Backend("read failed".into())));
        assert!(matches!(app.search_results, SearchResults::Failed(_)));
        assert_eq!(app.visible_search_hits(), (&[][..], None));
        app.goto_hit(0);
        assert!(app.commands.is_empty());
    }
}
