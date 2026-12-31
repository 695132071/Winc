//! 主题按细分类别和语言单独指定的颜色与字体样式，即主题文件中的 `semanticTokenColors`。

use std::fmt::Write as _;

use winc_config::Json;
use winc_syntax::{LanguageKey, TokenKind, TokenScope, token_class};

use super::{Color, TokenStyle};

/// 一条规则：选择器及其指定的颜色和字体样式，两者至少有一项。
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Rule {
    selector: String,
    kind: TokenKind,
    scope: TokenScope,
    pub(super) color: Option<Color>,
    style: Option<TokenStyle>,
}

impl Rule {
    /// 解析选择器 `selector`：类别名，可以带一个修饰符，末尾可以用冒号限定语言。
    ///
    /// 不认识类别或修饰符时返回 `None`。
    pub(super) fn new(selector: &str, value: &Json) -> Option<Self> {
        let selector = selector.trim();
        let (name, language) = match selector.split_once(':') {
            Some((name, language)) if !language.trim().is_empty() => {
                (name, LanguageKey::of(language.trim()))
            }
            Some(_) => return None,
            None => (selector, LanguageKey::default()),
        };
        let (kind, scope) = token_class(name.trim())?;
        let (color, style) = paint(value).unwrap_or_default();
        Some(Self {
            selector: selector.to_owned(),
            kind,
            scope: scope.in_language(language),
            color,
            style,
        })
    }

    /// 规则是否没有给出有效的颜色和字体样式。
    pub(super) fn is_empty(&self) -> bool {
        self.color.is_none() && self.style.is_none()
    }

    /// 写成主题文件中的一项，`hex` 给出带引号的颜色值。
    pub(super) fn json(&self, hex: impl Fn(Color) -> String) -> String {
        let mut out = format!("{}: ", Json::String(self.selector.clone()).compact());
        let Some(style) = self.style else {
            out.extend(self.color.map(hex));
            return out;
        };
        out.push_str("{ ");
        if let Some(color) = self.color {
            let _ = write!(out, "\"foreground\": {}, ", hex(color));
        }
        let _ = write!(out, "\"fontStyle\": \"{}\" }}", style.flags());
        out
    }
}

/// 解析规则的值：颜色字符串，或带有 `foreground`、`fontStyle`、`bold`、`italic` 的对象。
///
/// 对象中的颜色无效，或值既没有颜色也没有字体样式时返回 `None`。
fn paint(value: &Json) -> Option<(Option<Color>, Option<TokenStyle>)> {
    let color = |value: &Json| value.as_str().and_then(super::custom::parse_color);
    if value.as_object().is_none() {
        return Some((Some(color(value)?), None));
    }
    let foreground = match value.get("foreground") {
        Some(value) => Some(color(value)?),
        None => None,
    };
    let mut style = value
        .get("fontStyle")
        .and_then(Json::as_str)
        .map(|text| TokenStyle::parse_flags(text).0);
    if let Some(bold) = value.get("bold").and_then(Json::as_bool) {
        style.get_or_insert_default().bold = bold;
    }
    if let Some(italic) = value.get("italic").and_then(Json::as_bool) {
        style.get_or_insert_default().italic = italic;
    }
    Some((foreground, style))
}

/// 一种类别的颜色和字体样式，没有规则指定的一项为 `None`。
#[derive(Debug, Clone, Copy, Default, PartialEq)]
struct Paint {
    color: Option<Color>,
    style: Option<TokenStyle>,
}

impl Paint {
    fn or(self, other: Self) -> Self {
        Self {
            color: self.color.or(other.color),
            style: self.style.or(other.style),
        }
    }
}

/// 一种语言中各类别的取值，按 [`TokenKind`] 和细分类别的序号排列。
#[derive(Debug, Clone, PartialEq)]
struct Table {
    language: LanguageKey,
    kinds: Vec<Paint>,
    scopes: Vec<Paint>,
}

/// 全部规则及由其算出的各语言取值。
#[derive(Debug, Clone, PartialEq)]
pub(super) struct SemanticColors {
    pub(super) rules: Vec<Rule>,
    /// 首项用于没有单独规则的语言。
    tables: Vec<Table>,
}

/// [`TokenKind`] 的数量。
const KIND_COUNT: usize = TokenKind::Separator as usize + 1;

impl SemanticColors {
    /// 由规则算出各语言的取值，没有规则时返回 `None`。
    pub(super) fn new(rules: Vec<Rule>) -> Option<Self> {
        if rules.is_empty() {
            return None;
        }
        let mut languages = vec![LanguageKey::default()];
        for rule in &rules {
            if !languages.contains(&rule.scope.language()) {
                languages.push(rule.scope.language());
            }
        }
        let tables = languages
            .into_iter()
            .map(|language| Table::new(&rules, language))
            .collect();
        Some(Self { rules, tables })
    }

    fn paint(&self, kind: TokenKind, scope: TokenScope) -> Paint {
        let table = self.tables[1..]
            .iter()
            .find(|table| table.language == scope.language())
            .unwrap_or(&self.tables[0]);
        table.scopes[scope.index()].or(table.kinds[kind as usize])
    }

    /// 返回规则为记号指定的颜色。
    pub(super) fn color(&self, kind: TokenKind, scope: TokenScope) -> Option<Color> {
        self.paint(kind, scope).color
    }

    /// 返回规则为记号指定的字体样式。
    pub(super) fn style(&self, kind: TokenKind, scope: TokenScope) -> Option<TokenStyle> {
        self.paint(kind, scope).style
    }
}

impl Table {
    /// 带修饰符的规则优先，其次是限定了语言的规则，最后较具体的类别优先于上级类别。
    fn new(rules: &[Rule], language: LanguageKey) -> Self {
        let mut kinds = vec![Paint::default(); KIND_COUNT];
        for from in [language, LanguageKey::default()] {
            for rule in rules {
                if rule.scope == TokenScope::PLAIN.in_language(from) {
                    let paint = &mut kinds[rule.kind as usize];
                    *paint = paint.or(rule.paint());
                }
            }
        }
        let scopes = TokenScope::all().map(|scope| {
            let mut found: Vec<_> = rules
                .iter()
                .filter_map(|rule| {
                    rule.scope.kind()?;
                    let own = rule.scope.language() == language;
                    if !own && rule.scope.language() != LanguageKey::default() {
                        return None;
                    }
                    let level = std::iter::successors(Some(scope), |scope| scope.parent())
                        .position(|at| at.index() == rule.scope.index())?;
                    Some(((!rule.scope.has_modifier(), !own, level), rule))
                })
                .collect();
            found.sort_by_key(|(order, _)| *order);
            let own = found
                .into_iter()
                .fold(Paint::default(), |paint, (_, rule)| paint.or(rule.paint()));
            own.or(scope
                .kind()
                .map_or_else(Paint::default, |kind| kinds[kind as usize]))
        });
        Self {
            language,
            scopes: scopes.collect(),
            kinds,
        }
    }
}

impl Rule {
    fn paint(&self) -> Paint {
        Paint {
            color: self.color,
            style: self.style,
        }
    }
}
