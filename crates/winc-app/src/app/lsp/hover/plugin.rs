//! 代码插件转换悬停说明：先显示服务器的原文，插件应答后就地替换。卡片收起时取消未应答的请求。

use std::collections::VecDeque;
use std::sync::Arc;

use super::*;

/// 正在由插件转换的一份说明。
pub(super) struct Asked {
    plugin: Arc<str>,
    /// 插件进程的启动序号与请求序号。
    call: (u64, u64),
    /// 说明所属服务器运行的编号。
    wake: u64,
    /// 服务器的原文，取消后重新询问时使用。
    source: Vec<Markup>,
    /// 尚未询问的插件，依次处理前一个插件的结果。
    rest: VecDeque<Arc<str>>,
}

impl App {
    /// 请插件转换卡片中尚未处理的各份说明，与前面的服务器相同、没有显示的一份不处理。
    pub(super) fn ask_hover_plugins(&mut self) {
        let Some(anchor) = self.lsp.hover.anchor else {
            return;
        };
        let current = |doc: &&Document| doc.revision == anchor.revision;
        let providers = (self.editor.document(anchor.doc).filter(current))
            .map_or_else(Vec::new, |doc| self.code_hover_providers(doc));
        if providers.is_empty() {
            return;
        }
        let mut found = Vec::new();
        let answers = &mut self.lsp.hover.answers;
        for i in 0..answers.len() {
            let (earlier, rest) = answers.split_at_mut(i);
            if !rest[0].contents.is_empty() && earlier.iter().all(|a| a.lines != rest[0].lines) {
                found.push((rest[0].wake, std::mem::take(&mut rest[0].contents)));
            }
        }
        for (wake, source) in found {
            let rest = providers.iter().cloned().collect();
            let contents = source.clone();
            self.ask_next_hover_plugin((wake, source, rest), &contents);
        }
    }

    /// 把 `contents` 交给 `rest` 中第一个可以接收的插件。
    fn ask_next_hover_plugin(
        &mut self,
        (wake, source, mut rest): (u64, Vec<Markup>, VecDeque<Arc<str>>),
        contents: &[Markup],
    ) {
        let Some(anchor) = self.lsp.hover.anchor else {
            return;
        };
        while let Some(plugin) = rest.pop_front() {
            if let Some(call) = self.code_hover_ask(&plugin, (anchor.doc, anchor.at), contents) {
                self.lsp.hover.asked.push(Asked {
                    plugin,
                    call,
                    wake,
                    source,
                    rest,
                });
                return;
            }
        }
    }

    /// 取消所有未应答的请求。这些说明再次显示时重新询问。
    pub(super) fn cancel_hover_plugins(&mut self) {
        for asked in std::mem::take(&mut self.lsp.hover.asked) {
            self.code_completion_cancel(&asked.plugin, asked.call);
            self.keep_hover_source(asked.wake, asked.source);
        }
    }

    /// 保留说明的原文 `source`，供下次显示时询问插件。
    fn keep_hover_source(&mut self, wake: u64, source: Vec<Markup>) {
        let answers = &mut self.lsp.hover.answers;
        if let Some(answer) = answers.iter_mut().find(|a| a.wake == wake) {
            answer.contents = source;
        }
    }

    /// 是否正在等待插件 `plugin` 对请求 `call` 的应答。
    pub(in crate::app) fn lsp_hover_waiting(&self, plugin: &str, call: (u64, u64)) -> bool {
        (self.lsp.hover.asked.iter()).any(|a| &*a.plugin == plugin && a.call == call)
    }

    /// 插件 `plugin` 对请求 `call` 给出了 `contents`，没有给出内容时保留已有的说明。正在选取卡片
    /// 中的文字时不改变卡片，下次显示时重新询问。
    pub(in crate::app) fn lsp_hover_transformed(
        &mut self,
        plugin: &str,
        call: (u64, u64),
        contents: Option<Vec<Markup>>,
    ) {
        let asked = &mut self.lsp.hover.asked;
        let Some(at) = (asked.iter()).position(|a| &*a.plugin == plugin && a.call == call) else {
            return;
        };
        let asked = asked.swap_remove(at);
        if self.lsp_tip_selecting(TipCard::Hover) || self.lsp_tip_selecting(TipCard::Diagnostic) {
            self.keep_hover_source(asked.wake, asked.source);
            return;
        }
        let lines = contents.as_deref().map_or_else(Vec::new, markup_lines);
        let state = &mut self.lsp.hover;
        let Some(answer) = state.answers.iter_mut().find(|a| a.wake == asked.wake) else {
            return;
        };
        if !lines.is_empty() {
            answer.shown = Some(lines);
            state.merge();
            self.request_redraw();
        }
        let contents = contents
            .filter(|contents| !contents.is_empty())
            .unwrap_or_else(|| asked.source.clone());
        self.ask_next_hover_plugin((asked.wake, asked.source, asked.rest), &contents);
    }
}
