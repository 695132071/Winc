//! 代码插件的编辑建议：插件用 `winc/setEditSuggestion` 给出或清除一处修改，编辑器显示差异预览，
//! 接受或取消后通知插件。

use winc_editor::Document;

use super::editor::offset;
use super::ghost::{Suggestion, check_size, line_col};
use super::messages::{self, Inbound, Position, Reason};
use super::*;

/// 取消编辑建议时通知插件的方法名。
pub(super) const DISMISSED: &str = "winc/editSuggestionDismissed";

/// `winc/setEditSuggestion` 的内容。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct EditUpdate {
    /// 文档标识。
    pub(super) document: u64,
    /// 建议基于的文档版本。
    pub(super) revision: u64,
    /// 被替换的范围和替换后的文字，为 `None` 时清除建议。
    pub(super) edit: Option<(Position, Position, String)>,
}

/// 读取 `winc/setEditSuggestion` 的参数。
pub(super) fn set_edit_suggestion(params: &Json) -> Result<Inbound, Reason> {
    const METHOD: &str = "winc/setEditSuggestion";
    let bad = |field| Reason::BadParams {
        method: METHOD,
        field,
    };
    let document = messages::integer(params.get("document"), 0.0, messages::MAX_INTEGER)
        .ok_or_else(|| bad("document"))?;
    let revision = messages::integer(params.get("revision"), 0.0, messages::MAX_INTEGER)
        .ok_or_else(|| bad("revision"))?;
    let edit = match params.get("range") {
        None | Some(Json::Null) => None,
        Some(range) => {
            let start = messages::position(range.get("start")).ok_or_else(|| bad("range.start"))?;
            let end = messages::position(range.get("end")).ok_or_else(|| bad("range.end"))?;
            let text = (params.get("text").and_then(Json::as_str)).ok_or_else(|| bad("text"))?;
            check_size(text.len(), text.split('\n').count())?;
            Some((start, end, text.to_owned()))
        }
    };
    Ok(Inbound::Suggest(Suggestion::Edit(EditUpdate {
        document,
        revision,
        edit,
    })))
}

impl App {
    /// 设置或清除插件 `plugin` 的编辑建议。范围在文本之外时忽略。
    pub(super) fn code_set_edit_suggestion(&mut self, plugin: &str, update: EditUpdate) {
        let id = DocumentId(update.document);
        let replaced = self.other_suggestion(plugin, id);
        let Some(doc) = self.editor.document_mut(id) else {
            return;
        };
        let Some((start, end, text)) = update.edit else {
            if doc.clear_edit_suggestion(Some(plugin)).is_some() {
                self.request_redraw();
            }
            return;
        };
        let (Some(from), Some(to)) = (offset(doc.text(), start), offset(doc.text(), end)) else {
            return;
        };
        let lines = end.line.saturating_sub(start.line) + 1;
        if let Err(reason) = check_size(to.saturating_sub(from), lines) {
            self.code_log(plugin, &reason.text());
            return;
        }
        if doc.set_edit_suggestion(plugin, update.revision, from..to, &text) {
            self.request_redraw();
            self.suggestion_replaced(id, replaced);
        }
    }

    /// 当前文档是否显示着可以用按键接受或取消的编辑建议：只有一个光标，没有选区。
    pub(super) fn edit_suggestion_usable(&self) -> bool {
        let usable = |doc: &Document| {
            doc.edit_suggestion().is_some()
                && doc.selection.is_empty()
                && doc.extra_selections().is_empty()
        };
        self.editor.active().is_some_and(usable) && self.active_shows_text()
    }

    /// 当前文档的编辑建议不在可见范围内时，返回修改起点的行号（从 0 起）和它是否在上方。
    pub(crate) fn edit_suggestion_away(&self) -> Option<(usize, bool)> {
        if !self.edit_suggestion_usable() {
            return None;
        }
        let doc = self.editor.active()?;
        let shown = doc.edit_suggestion()?;
        let line = shown.first_line();
        let mut row = doc.row_of(line);
        if shown.old.is_empty() {
            row += doc.rows_of(line).saturating_sub(shown.rows());
        }
        let row = row as f64;
        let bottom = doc.scroll_line + self.visible_lines() as f64;
        let above = row < doc.scroll_line.floor();
        let start = doc.text().line_of(shown.range.start);
        (above || row >= bottom || doc.folds().is_hidden(line)).then_some((start, above))
    }

    /// 接受编辑建议，作为一个撤销单元写入文档。建议不在可见范围内时只把光标移到该处。
    pub(super) fn accept_edit_suggestion(&mut self) -> bool {
        let away = self.edit_suggestion_away().is_some();
        let Some(doc) = self.editor.active_mut() else {
            return false;
        };
        let Some(shown) = doc.edit_suggestion() else {
            return false;
        };
        let start = shown.range.start;
        let position = line_col(doc.text(), start);
        if away {
            self.jump_to(position.0 - 1, position.1 - 1, 0);
            return true;
        }
        let Some(edit) = doc.clear_edit_suggestion(None) else {
            return false;
        };
        let id = doc.id;
        let ending = doc.line_ending.as_str();
        let text = winc_editor::normalize_newlines(&edit.text, ending).into_owned();
        let after = Selection::point(start + text.chars().count());
        if !doc.replace_text_range(edit.range, text, after) {
            return false;
        }
        self.relayout();
        self.ensure_caret_visible();
        self.reset_blink();
        self.request_redraw();
        let method = "winc/editSuggestionAccepted";
        self.ghost_notify(&edit.plugin, method, id, position, None);
        true
    }

    /// 取消当前文档的编辑建议并通知插件。
    pub(super) fn dismiss_edit_suggestion(&mut self) -> bool {
        let Some(doc) = self.editor.active_mut() else {
            return false;
        };
        let Some(edit) = doc.clear_edit_suggestion(None) else {
            return false;
        };
        let (id, position) = (doc.id, line_col(doc.text(), edit.range.start));
        self.request_redraw();
        self.ghost_notify(&edit.plugin, DISMISSED, id, position, Some("escape"));
        true
    }

    /// 清除已失效或不在当前文档中的编辑建议并通知插件，其余的按当前的自动换行宽度断行。
    pub(super) fn sweep_edit_suggestions(&mut self) {
        let active = self.editor.active().map(|doc| doc.id);
        let mut cleared = Vec::new();
        for doc in &mut self.editor.documents {
            if doc.stored_edit_suggestion().is_none() {
                continue;
            }
            if active == Some(doc.id) && doc.edit_suggestion().is_some() {
                doc.refresh_edit_suggestion();
                continue;
            }
            if let Some(edit) = doc.clear_edit_suggestion(None) {
                let at = edit.range.start.min(doc.text().end_pos());
                cleared.push((doc.id, edit.plugin, line_col(doc.text(), at)));
            }
        }
        for (id, plugin, position) in cleared {
            self.request_redraw();
            self.ghost_notify(&plugin, DISMISSED, id, position, Some("stale"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edit_suggestion_jumps_then_accepts_as_one_edit() {
        let mut app = App::for_test(Editor::default(), Config::default());
        app.plugins = Some(Box::default());
        app.code_fake_start("acme.a", "test");
        app.code_fake_grants("acme.a", &[Permission::Edit]);
        let text = "line\n".repeat(500);
        app.editor
            .insert_document(Document::from_text(DocumentId(1), &text));
        app.focus = Focus::Editor;
        let set = r#"{"method":"winc/setEditSuggestion","params":{"document":1,"revision":0,"range":{"start":{"line":400,"column":1},"end":{"line":401,"column":5}},"text":"a\nb\nc"}}"#;
        app.code_message("acme.a", set);
        assert!(app.edit_suggestion_away().is_some());

        assert!(app.accept_edit_suggestion());
        let doc = app.editor.active().unwrap();
        assert_eq!((doc.revision, doc.selection.head), (0, 399 * 5));
        assert!(app.edit_suggestion_away().is_none());

        assert!(app.accept_edit_suggestion());
        assert_eq!(app.editor.active().unwrap().text().line_count(), 502);
        app.run(winc_editor::Command::Undo);
        let doc = app.editor.active().unwrap();
        assert_eq!(doc.text().rope().unwrap().to_string(), text);
        let sent = app.code_fake_sent("acme.a");
        assert!((sent.iter()).any(|m| m.contains("winc/editSuggestionAccepted")));
    }
}
