//! 延迟恢复页码和滚动位置，避免默认窗口大小将锚点夹到错误位置。
use super::*;

#[derive(Clone, Copy)]
pub(in crate::app) struct ReadingPosition {
    page: PageIndex,
    zoom: f32,
    scroll: Option<Vec2>,
    remaining: u8,
}

impl PdfReaderApp {
    fn reading_position(&self) -> Option<ReadingPosition> {
        // 快速切换、关闭或再次保存时，上一次恢复可能尚未应用。
        let session = self.session.as_ref()?;
        Some(
            self.pending_view_restore
                .unwrap_or_else(|| ReadingPosition {
                    page: session.state().current_page,
                    zoom: session.state().zoom,
                    scroll: Some(session.viewport().scroll),
                    remaining: 2,
                }),
        )
    }

    pub(in crate::app) fn remember_document_view(&mut self) {
        let (Some(path), Some(position)) = (&self.document_path, self.reading_position()) else {
            return;
        };
        self.settings
            .remember_document(crate::settings::DocumentState {
                path: settings_key(path),
                page: position.page.get(),
                zoom: position.zoom,
                anchor: position
                    .scroll
                    .map(|scroll| [scroll.x.max(0.0), scroll.y.max(0.0)]),
                horizontal: self.horizontal_layout,
                horizontal_scroll: self.horizontal_scroll,
                opened_at: unix_now(),
            });
        self.settings_dirty = true;
    }

    pub(in crate::app) fn apply_document_layout(
        &mut self,
        session: &mut DocumentSession,
        horizontal: bool,
    ) {
        if horizontal != self.horizontal_layout {
            // 打开后的前两帧中切换布局时，旧的内容空间坐标已失效，保留页码及缩放。
            if let Some(view) = &mut self.pending_view_restore {
                view.scroll = None;
            }
        }
        self.horizontal_layout = horizontal;
        if horizontal {
            session.set_layout(Box::new(pdfcore::layout::HorizontalLayout));
        } else {
            session.set_layout(Box::new(pdfcore::layout::VerticalLayout));
        }
    }

    pub(super) fn restore_reading_position(&mut self, path: &Path, page_count: u32) {
        let state = self.settings.document(&settings_key(path));
        self.horizontal_layout = state.is_some_and(|s| s.horizontal);
        self.horizontal_scroll = state.is_some_and(|s| s.horizontal_scroll);
        self.pending_view_restore = state.map(|s| ReadingPosition {
            page: PageIndex::new(s.page.min(page_count.saturating_sub(1))),
            zoom: s.zoom,
            scroll: s.anchor.map(|[x, y]| Vec2::new(x, y)),
            remaining: 2,
        });
    }

    pub(super) fn keep_reading_position(&mut self, next: &mut DocumentSession) {
        self.pending_view_restore = self.reading_position().map(|pos| ReadingPosition {
            remaining: 2,
            ..pos
        });
        if let Some(old) = &self.session {
            next.handle(
                ViewerCommand::SetUserRotation(old.state().user_rotation),
                &mut Vec::new(),
            );
        }
    }

    pub(in crate::app) fn apply_pending_view_restore(&mut self, ctx: &egui::Context) {
        let Some(mut view) = self.pending_view_restore.take() else {
            return;
        };
        if self.session.is_none() {
            return;
        }
        if view.remaining > 0 {
            view.remaining -= 1;
            self.pending_view_restore = Some(view);
            ctx.request_repaint();
            return;
        }
        self.commands.push(ViewerCommand::GoToPage(view.page));
        self.commands.push(ViewerCommand::SetZoom(view.zoom));
        // 没有滚动锚点时保留跳页结果。
        if let Some(scroll) = view.scroll {
            self.commands.push(ViewerCommand::SetScroll(scroll));
        }
    }
}
