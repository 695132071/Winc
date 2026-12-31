//! Python 导入语句中名称的补全时机。

use winc_core::Lines;

use super::*;

/// Python 文档的 `head` 处是否刚输入空格，且接下来要写 `from … import` 导入的名称：位于 `import`、
/// 左括号或逗号之后。这里的空格不在语言服务器声明的触发字符中。
pub(super) fn naming_imports(doc: &Document, head: usize) -> bool {
    /// 一条导入语句最多读取的字符数。
    const LINE_MAX: usize = 1024;
    let (_, col) = doc.text().pos_to_line_col(head);
    if doc.highlighter.language().id != "python" || col > LINE_MAX {
        return false;
    }
    let Some(line) = doc
        .text_range(head - col, head)
        .filter(|line| line.ends_with(' '))
    else {
        return false;
    };
    let mut parts = line.trim_start().splitn(3, ' ');
    let (Some("from"), Some(_), Some(rest)) = (parts.next(), parts.next(), parts.next()) else {
        return false;
    };
    (rest.trim_start().strip_prefix("import"))
        .filter(|names| names.starts_with([' ', '(']))
        .is_some_and(|names| matches!(names.trim_end().chars().last(), None | Some(',' | '(')))
}
