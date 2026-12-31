//! `tree` 节点：插件给出的树形列表，以及它在一个标签中的展开和选中状态。
//!
//! 各项按显示顺序平铺在一个数组中，每项记录其下各级子项的结尾，收起时整段跳过。

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use winc_config::Json;

use super::super::code::FileMark;
use super::super::code::menus::{self, PageMenu};
use super::{ButtonImage, NodeKind, PageState, PluginPage, Span, SpanStyle};

/// 一个页面中各树形列表合计最多的项数。
pub(crate) const MAX_TREE_ITEMS: usize = 10_000;
/// 树形列表的各项最多嵌套的层数。
pub(crate) const MAX_TREE_DEPTH: usize = 32;
/// 插件在这段时间内给出刚告知它的选中项时，视为对通知的回应，不移回选中。
const ECHO: Duration = Duration::from_secs(1);

/// 名称之前的图标。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) enum ItemIcon {
    /// 文件名对应的类型图标。
    File(Box<str>),
    /// 文件树的目录图标，随展开状态开合。
    Folder,
    /// 内置图标或插件的 SVG，值为在 [`ItemTree::icons`] 中的序号。
    Image(u16),
}

/// 树形列表中的一项。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct TreeItem {
    /// 在所属列表中唯一的标识，随事件发回插件。
    pub id: Arc<str>,
    /// 名称。
    pub text: Box<str>,
    /// 名称的各段样式，最后一段在名称的结尾结束。名称没有分段时为空。
    pub spans: Box<[Span]>,
    /// 名称之后的淡色说明，没有时为空串。
    pub detail: Box<str>,
    /// 名称之前的图标。
    pub icon: Option<ItemIcon>,
    /// 右端的状态标记，名称随之着色。
    pub mark: Option<FileMark>,
    /// 右端的计数。
    pub count: Option<u64>,
    /// 右键菜单在 [`ItemTree::menus`] 中的序号。
    pub menu: Option<u8>,
    /// 悬停时的提示。
    pub tip: Option<Arc<str>>,
    /// 所在的层，从 0 起。
    pub depth: u8,
    /// 上级项的序号。
    pub parent: Option<u32>,
    /// 其下各级子项之后的序号，没有子项时为自身的下一项。
    pub end: u32,
    /// 是否可以展开：有子项，或插件说明子项尚未给出。
    pub expandable: bool,
    /// 插件给出的展开状态，没有给出时为 `None`。显示的状态见 [`TreeState`]。
    pub expanded: Option<bool>,
}

impl TreeItem {
    /// 依次返回名称的各段文字和样式，名称没有分段时为空。
    pub(crate) fn runs(&self) -> impl Iterator<Item = (&str, &SpanStyle)> {
        let mut start = 0;
        self.spans.iter().map(move |span| {
            let text = &self.text[start..span.end];
            start = span.end;
            (text, &span.style)
        })
    }
}

/// 插件给出的树形列表。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct ItemTree {
    /// 各项，按全部展开时的显示顺序排列。
    pub items: Arc<[TreeItem]>,
    /// 各项用到的图标，不重复。
    pub icons: Arc<[ButtonImage]>,
    /// 各项用到的右键菜单。
    pub menus: Arc<[PageMenu]>,
    /// 插件给出的选中项的标识，为空时不选中任何项。没有给出时为 `None`。
    pub selected: Option<Vec<Arc<str>>>,
    /// 是否可以选中多项，由插件以数组给出选中项时为真。
    pub multiple: bool,
    /// 放不下的行是否横向滚动。为假时缩进有上限，放不下的文字截短或淡出。
    pub scroll_x: bool,
}

impl ItemTree {
    /// 返回标识为 `id` 的项的序号。
    pub(crate) fn find(&self, id: &str) -> Option<usize> {
        self.items.iter().position(|item| &*item.id == id)
    }

    /// 第 `at` 项和它的各级上级的标识，从下往上排列。
    fn lineage(&self, at: usize) -> Vec<Arc<str>> {
        let item = |at: usize| self.items.get(at);
        std::iter::successors(item(at), |own| item(own.parent? as usize))
            .map(|own| Arc::clone(&own.id))
            .collect()
    }

    /// 各项的文字（含提示）的字符数，计入页面的文字总量。
    pub(super) fn chars(&self) -> usize {
        let count = |text: &str| text.chars().count();
        (self.items.iter())
            .map(|item| {
                count(&item.text) + count(&item.detail) + item.tip.as_deref().map_or(0, count)
            })
            .sum()
    }

    /// 各项和图标的字节数，计入页面的内存预算。
    pub(super) fn bytes(&self) -> usize {
        let shared = |text: &str| text.len() + 16;
        let items: usize = (self.items.iter())
            .map(|item| {
                let icon = match &item.icon {
                    Some(ItemIcon::File(name)) => name.len(),
                    _ => 0,
                };
                size_of::<TreeItem>()
                    + shared(&item.id)
                    + item.text.len()
                    + size_of_val(&*item.spans)
                    + item.detail.len()
                    + icon
                    + item.tip.as_deref().map_or(0, shared)
            })
            .sum();
        let selected = self.selected.iter().flatten().map(|id| shared(id));
        let menus: usize = self.menus.iter().map(|menu| menus::bytes(menu)).sum();
        items
            + menus
            + selected.sum::<usize>()
            + self.icons.iter().map(ButtonImage::bytes).sum::<usize>()
    }
}

/// 一项的展开状态。
#[derive(Debug, Clone, Copy)]
struct Fold {
    /// 插件上次给出的取值。
    given: Option<bool>,
    /// 是否展开。
    open: bool,
}

/// 选中一项的方式，与文件树相同。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Pick {
    /// 只选中这一项。
    Only,
    /// 把这一项加入或移出选区。
    Toggle,
    /// 选中从扩展选区的起点到这一项之间显示出来的各项。
    Range,
}

/// 树形列表在一个标签中的状态。
///
/// 插件给出的取值与上次不同时才采用，重复给出或不给出时保留用户的选择。
#[derive(Debug, Clone, Default)]
pub(crate) struct TreeState {
    /// 上次核对的各项，内容未变时不再核对。
    items: Option<Arc<[TreeItem]>>,
    /// 插件上次给出的选中项，见 [`ItemTree::selected`]。
    given: Option<Vec<Arc<str>>>,
    /// 插件给出的选中项尚未出现在内容中，出现后再选中。
    pending: bool,
    /// 当前项和它的各级上级的标识，从下往上排列，没有选中时为空。
    selected: Vec<Arc<str>>,
    /// 选中了多项时的各项，为空时只选中当前项。当前项刚移出选区时不在其中。
    marked: HashSet<Arc<str>>,
    /// 扩展选区的起点。
    anchor: Option<Arc<str>>,
    /// 最近一次按下鼠标是否只增减了选区，松开时因此不展开或收起。
    pub adjusted: bool,
    /// 近期告知插件的选中项。
    told: Vec<(Vec<Arc<str>>, Instant)>,
    /// 可以展开的项和插件给出过取值的项的展开状态。
    folds: HashMap<Arc<str>, Fold>,
    /// 展开状态的版本号，布局据此判断是否重排。
    pub revision: u64,
    /// 上次绘制时列表所在滚动区域的高度（逻辑像素）。
    pub view_h: f32,
    /// 横向滚动时最宽一行的内容宽度，和测量时的界面字号（逻辑像素）。只计入绘制过的行，各行或
    /// 展开状态变化后重新计算。
    pub widest: (f32, f32),
}

impl TreeState {
    /// 项 `item` 是否展开着。
    pub(crate) fn is_open(&self, item: &TreeItem) -> bool {
        item.expandable
            && match self.folds.get(&item.id) {
                Some(fold) => fold.open,
                None => item.expanded == Some(true),
            }
    }

    /// 依次返回 `tree` 中显示出来的各项的序号，收起的项的子项不计入。
    pub(crate) fn shown(&self, tree: &ItemTree) -> Vec<u32> {
        let mut rows = Vec::new();
        let mut at = 0;
        while let Some(item) = tree.items.get(at) {
            rows.push(at as u32);
            at = match self.is_open(item) {
                true => at + 1,
                false => item.end as usize,
            };
        }
        rows
    }

    /// 当前项的标识，按键从它开始移动。
    pub(crate) fn selected(&self) -> Option<&Arc<str>> {
        self.selected.first()
    }

    /// 选中的各项的标识，按显示顺序排列。
    fn chosen(&self, tree: &ItemTree) -> Vec<Arc<str>> {
        if self.marked.is_empty() {
            return self.selected.first().cloned().into_iter().collect();
        }
        let ids = tree.items.iter().map(|item| &item.id);
        ids.filter(|id| self.marked.contains(*id))
            .cloned()
            .collect()
    }

    /// 告知插件的选中项：可以选中多项时为数组，否则为标识或 `null`。
    pub(crate) fn value(&self, tree: &ItemTree) -> Json {
        let mut ids = (self.chosen(tree).into_iter()).map(|id| Json::String(id.to_string()));
        match tree.multiple {
            true => Json::Array(ids.collect()),
            false => ids.next().unwrap_or(Json::Null),
        }
    }

    /// 项 `item` 是否选中，不论是否显示出来。
    pub(crate) fn picked(&self, item: &TreeItem) -> bool {
        match self.marked.is_empty() {
            true => self.selected.first() == Some(&item.id),
            false => self.marked.contains(&item.id),
        }
    }

    /// 是否选中了不止一项。
    pub(crate) fn several(&self) -> bool {
        self.marked.len() > 1
    }

    /// 显示出来的项 `item` 是否标为选中：它已选中，或只选中的一项在它收起的子项之下。
    pub(crate) fn marks(&self, item: &TreeItem) -> bool {
        if !self.marked.is_empty() {
            return self.picked(item);
        }
        self.selected.first() == Some(&item.id)
            || !self.is_open(item) && self.selected.contains(&item.id)
    }

    /// 选中项在显示出来的各行 `rows` 中的位置，它在收起的项之下时为显示出来的最近的上级。
    pub(crate) fn row(&self, tree: &ItemTree, rows: &[u32]) -> Option<usize> {
        self.selected.iter().find_map(|id| {
            rows.iter()
                .position(|&at| tree.items[at as usize].id == *id)
        })
    }

    /// 以方式 `pick` 选中 `tree` 中的第 `at` 项，返回选中的各项是否改变。不能选中多项的列表总是
    /// 只选中这一项。
    pub(crate) fn select(&mut self, tree: &ItemTree, at: usize, pick: Pick) -> bool {
        self.pending = false;
        let Some(item) = tree.items.get(at) else {
            return false;
        };
        let before = self.chosen(tree);
        match pick {
            Pick::Toggle if tree.multiple => {
                if self.marked.is_empty() {
                    self.marked.extend(self.selected.first().cloned());
                }
                if !self.marked.remove(&item.id) {
                    self.marked.insert(Arc::clone(&item.id));
                }
                self.anchor = Some(Arc::clone(&item.id));
            }
            Pick::Range if tree.multiple => {
                let rows = self.shown(tree);
                let row = |id: &str| rows.iter().position(|&r| *tree.items[r as usize].id == *id);
                let Some(to) = row(&item.id) else {
                    return false;
                };
                let from = (self.anchor.as_deref().and_then(row))
                    .or_else(|| self.row(tree, &rows))
                    .unwrap_or(to);
                let id = |&r: &u32| Arc::clone(&tree.items[r as usize].id);
                self.anchor = Some(id(&rows[from]));
                self.marked = rows[from.min(to)..=from.max(to)].iter().map(id).collect();
            }
            _ => {
                self.marked.clear();
                self.anchor = Some(Arc::clone(&item.id));
            }
        }
        self.selected = match pick == Pick::Toggle && tree.multiple && self.marked.is_empty() {
            true => Vec::new(),
            false => tree.lineage(at),
        };
        self.changed(tree, &before)
    }

    /// 选中显示出来的全部项，返回选中的各项是否改变。不能选中多项时不改变。
    pub(crate) fn select_all(&mut self, tree: &ItemTree) -> bool {
        let rows = self.shown(tree);
        let Some(&first) = rows.first().filter(|_| tree.multiple) else {
            return false;
        };
        self.pending = false;
        let before = self.chosen(tree);
        if self.selected.is_empty() {
            self.selected = tree.lineage(first as usize);
        }
        let ids = rows.iter().map(|&r| Arc::clone(&tree.items[r as usize].id));
        self.marked = ids.collect();
        self.changed(tree, &before)
    }

    /// 选中的各项是否与此前的 `before` 不同，不同时记下新的各项已告知插件。
    fn changed(&mut self, tree: &ItemTree, before: &[Arc<str>]) -> bool {
        let changed = self.chosen(tree) != before;
        if changed {
            self.tell(tree);
        }
        changed
    }

    /// 可以选中多项的列表收起第 `at` 项后，把其下选中的各项改为选中这一项，返回选中的各项是否
    /// 改变。
    pub(crate) fn gather(&mut self, tree: &ItemTree, at: usize) -> bool {
        let item = &tree.items[at];
        if !tree.multiple || self.is_open(item) {
            return false;
        }
        let before = self.chosen(tree);
        let mut inside = false;
        for inner in &tree.items[at + 1..item.end as usize] {
            inside |= self.marked.remove(&inner.id);
        }
        if inside {
            self.marked.insert(Arc::clone(&item.id));
        }
        if self.selected.iter().skip(1).any(|id| *id == item.id) {
            self.selected = tree.lineage(at);
        }
        self.changed(tree, &before)
    }

    /// 切换项 `item` 的展开状态，返回是否展开。
    pub(crate) fn toggle(&mut self, item: &TreeItem) -> bool {
        let open = !self.is_open(item);
        let given = item.expanded;
        self.folds
            .insert(Arc::clone(&item.id), Fold { given, open });
        self.revision = super::tree::next_revision();
        self.widest = Default::default();
        open
    }

    /// 记下选中项已告知插件，不再保留早先的。
    fn tell(&mut self, tree: &ItemTree) {
        self.told.retain(|(_, at)| at.elapsed() < ECHO);
        self.told.push((self.chosen(tree), Instant::now()));
    }

    /// 按新内容 `tree` 核对状态，返回选中项是否因为已不在内容中而改变。
    ///
    /// 选中项消失后改选仍在的最近的上级，与文件树相同。
    fn sync(&mut self, tree: &ItemTree) -> bool {
        let same = (self.items.as_ref()).is_some_and(|old| Arc::ptr_eq(old, &tree.items));
        if same && tree.selected == self.given {
            return false;
        }
        if !same {
            self.widest = Default::default();
        }
        self.items = Some(Arc::clone(&tree.items));
        self.sync_folds(tree);
        if !tree.multiple {
            self.marked.clear();
        }
        if tree.selected != self.given {
            self.given.clone_from(&tree.selected);
            self.pending = (tree.selected.as_ref()).is_some_and(|chosen| !self.echoes(chosen));
        }
        if self.pending
            && let Some(chosen) = &tree.selected
        {
            let wanted: HashSet<&Arc<str>> = chosen.iter().collect();
            let ids = tree.items.iter().map(|item| &item.id).enumerate();
            let found: Vec<(usize, &Arc<str>)> =
                ids.filter(|(_, id)| wanted.contains(id)).collect();
            if !found.is_empty() || chosen.is_empty() {
                self.pending = false;
                // 当前项仍然选中时留在原处。
                let kept = found
                    .iter()
                    .find(|(_, id)| self.selected.first() == Some(*id));
                if kept.is_none() {
                    self.anchor = None;
                }
                let at = kept.or(found.first()).map(|&(at, _)| at);
                self.selected = at.map_or_else(Vec::new, |at| tree.lineage(at));
                self.marked = match found.len() {
                    0 | 1 => HashSet::new(),
                    _ => found.into_iter().map(|(_, id)| Arc::clone(id)).collect(),
                };
                return false;
            }
        }
        let marked = self.marked.len();
        if marked != 0 && !same {
            let ids: HashSet<&Arc<str>> = tree.items.iter().map(|item| &item.id).collect();
            self.marked.retain(|id| ids.contains(id));
        }
        let lost = self.marked.len() != marked;
        let Some(old) = self.selected.first().cloned() else {
            return false;
        };
        // 仍在的项可能换了上级，重新记下它的各级上级。
        let at = self.selected.iter().find_map(|id| tree.find(id));
        self.selected = at.map_or_else(Vec::new, |at| tree.lineage(at));
        let moved = lost || self.marked.is_empty() && self.selected.first() != Some(&old);
        if moved {
            self.tell(tree);
        }
        moved
    }

    /// 采用插件新给出的展开状态，不再记录已不在内容中的项。
    fn sync_folds(&mut self, tree: &ItemTree) {
        let old = std::mem::take(&mut self.folds);
        let mut changed = false;
        for item in tree.items.iter() {
            let given = item.expanded;
            if !item.expandable && given.is_none() {
                continue;
            }
            let before = old.get(&item.id);
            let open = match before {
                Some(fold) if given.is_none() || given == fold.given => fold.open,
                _ => given == Some(true),
            };
            changed |= before.is_none_or(|fold| fold.open != open);
            self.folds
                .insert(Arc::clone(&item.id), Fold { given, open });
        }
        if changed {
            self.revision = super::tree::next_revision();
        }
    }

    /// 插件给出的选中项 `chosen` 是否只是对近期通知的回应。用户可能已经选中了别的项，此时不移回。
    fn echoes(&self, chosen: &[Arc<str>]) -> bool {
        self.told
            .iter()
            .any(|(ids, at)| *ids == chosen && at.elapsed() < ECHO)
    }
}

impl PluginPage {
    /// 标识为 `id` 的显示出来的树形列表。
    pub(crate) fn item_tree(&self, id: &str) -> Option<&ItemTree> {
        let PageState::Ready(content) = &self.state else {
            return None;
        };
        match &content.visible(id, &self.view)?.kind {
            NodeKind::Tree(tree) => Some(tree),
            _ => None,
        }
    }

    /// 显示出来的节点 `id` 的右键菜单。`item` 为树形列表中的一项时返回这一项的菜单。
    pub(in crate::app::plugins) fn node_menu(
        &self,
        id: &str,
        item: Option<&str>,
    ) -> Option<&PageMenu> {
        let PageState::Ready(content) = &self.state else {
            return None;
        };
        match (&content.visible(id, &self.view)?.kind, item) {
            (NodeKind::Box { menu, .. }, None) => Some(menu),
            (NodeKind::Tree(tree), Some(item)) => {
                let menu = tree.items[tree.find(item)?].menu?;
                tree.menus.get(usize::from(menu))
            }
            _ => None,
        }
        .filter(|menu| !menu.is_empty())
    }

    /// 内容变化之后核对各树形列表的状态，返回选中项因此改变的列表和要告知插件的选中项。
    pub(crate) fn sync_trees(&mut self) -> Vec<(Arc<str>, Json)> {
        let PageState::Ready(content) = &self.state else {
            return Vec::new();
        };
        let mut old = std::mem::take(&mut self.view.trees);
        let mut moved = Vec::new();
        for (id, tree) in content.item_trees() {
            let mut state = old.remove(id).unwrap_or_default();
            if state.sync(tree) {
                moved.push((Arc::clone(id), state.value(tree)));
            }
            self.view.trees.insert(Arc::clone(id), state);
        }
        moved
    }
}
