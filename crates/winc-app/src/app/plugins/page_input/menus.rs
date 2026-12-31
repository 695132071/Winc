//! 页面节点的右键菜单：树形列表的一项或有标识的容器由插件给出菜单，选中的项以
//! `winc/nodeMenu` 告知插件。

use super::super::code::menus::PageMenu;
use super::super::pages::Pick;
use super::super::sidebar_pages::PageTabSymbol;
use super::*;
use crate::app::input::context_menu::{MenuCommand, MenuEntry, MenuTarget};

/// 弹出的节点菜单。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct NodeMenu {
    doc: DocumentId,
    /// 节点的标识。
    id: Arc<str>,
    /// 菜单属于树形列表的一项时，该项的标识。
    item: Option<Arc<str>>,
    /// 弹出时的各项。
    menu: PageMenu,
}

impl NodeMenu {
    /// 各菜单项。
    pub(in crate::app) fn entries(&self) -> Vec<MenuEntry> {
        let entry = |(at, item): (usize, &super::super::code::menus::MenuItem<_>)| {
            MenuEntry::Item(MenuCommand::PageOption(at), !item.disabled)
        };
        self.menu.iter().enumerate().map(entry).collect()
    }

    /// 第 `at` 项的标题。
    pub(in crate::app) fn title(&self, at: usize) -> &str {
        self.menu.get(at).map_or("", |item| &item.title)
    }

    /// 第 `at` 项的图标。
    pub(in crate::app) fn icon(&self, at: usize) -> Option<PageTabSymbol> {
        (self.menu.get(at)?.icon.clone()).map(PageTabSymbol::of)
    }
}

impl App {
    /// 在页面 `doc` 的 (`x`, `y`) 处点击右键时的菜单，没有时为 `None`。
    ///
    /// 列表的行有菜单时先选中这一行，它已在选区中时选区不变。其余位置依次为图片、选中的文字和
    /// 所在容器的菜单，选中的文字不在有菜单的容器内时容器优先。
    pub(in crate::app) fn page_context_target(
        &mut self,
        doc: DocumentId,
        x: f32,
        y: f32,
    ) -> Option<MenuTarget> {
        let mut field = false;
        if let Some(index) = self.page_hit_index(x, y) {
            if let Some(row) = self.page_tree_row(index, (x, y))
                && let Some(menu) = self.tree_row_menu(row)
            {
                return Some(menu);
            }
            let hit = self.page_hit_at(index, (x, y));
            field = hit.is_some_and(|(_, hit)| matches!(hit.kind, HitKind::Field(_)));
        }
        if let Some(target) = self.page_image_context_target(doc, x, y) {
            return Some(target);
        }
        if !field && !self.on_document_view(x, y) {
            let menu = self.box_menu_at(doc, x, y);
            if menu.is_some() {
                return menu;
            }
        }
        self.page_copy_target(doc)
    }

    /// 列表的一行 `row` 的菜单，有菜单时选中这一行。
    fn tree_row_menu(&mut self, row: PageItem) -> Option<MenuTarget> {
        let (doc, id, item) = &row;
        let page = self.plugin_page(*doc)?;
        let menu = page.node_menu(id, Some(item))?.clone();
        let tree = page.item_tree(id)?;
        let own = &tree.items[tree.find(item)?];
        if !page.view.trees.get(id)?.picked(own) {
            self.pick_tree_row(&row, Pick::Only);
        }
        let (doc, id, item) = row;
        let item = Some(item);
        Some(MenuTarget::PageNode(Arc::new(NodeMenu {
            doc,
            id,
            item,
            menu,
        })))
    }

    /// 页面 `doc` 的 (`x`, `y`) 处最内层有菜单的容器的菜单，选中的文字在这个容器内时为 `None`。
    fn box_menu_at(&self, doc: DocumentId, x: f32, y: f32) -> Option<MenuTarget> {
        let float = self.hits.page_popover_at(x, y).is_some();
        let (_, (_, hit)) = (self.hits.page_menus.iter())
            .find(|(rect, (own, hit))| *own == float && hit.doc == doc && rect.contains(x, y))?;
        let page = self.plugin_page(doc)?;
        let menu = page.node_menu(&hit.id, None)?.clone();
        if let PageState::Ready(tree) = &page.state
            && let Some(selection) = &page.view.selection
            && !selection.range().is_empty()
            && selection.target.inside(tree, &hit.id)
        {
            return None;
        }
        let id = Arc::clone(&hit.id);
        Some(MenuTarget::PageNode(Arc::new(NodeMenu {
            doc,
            id,
            item: None,
            menu,
        })))
    }

    /// 选中了节点菜单 `menu` 的第 `at` 项：节点仍显示着且仍有这一项时告知插件。
    pub(in crate::app) fn page_menu_chosen(&mut self, menu: &NodeMenu, at: usize) {
        let Some(chosen) = menu.menu.get(at).filter(|_| self.page_visible(menu.doc)) else {
            return;
        };
        let event = PageEvent::NodeMenu {
            id: menu.id.to_string(),
            item: menu.item.as_ref().map(ToString::to_string),
            entry: chosen.id.to_string(),
        };
        if (self.plugin_page(menu.doc)).is_some_and(|page| page.accepts_action(&event)) {
            self.page_interaction(Some(menu.doc));
            self.send_page_event(menu.doc, event);
        }
    }
}
