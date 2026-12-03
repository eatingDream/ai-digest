use std::{collections::BTreeMap, sync::LazyLock};

use anyhow::Result;
use html5gum::Token;
use regex::Regex;

use crate::{
    i18n::{self, Lang},
    model::{
        clean_text, html_tokens, ParsedIssue, ParsedItem, ParsedMust, ParsedSection, ThemeItem,
    },
};

#[derive(Default)]
struct Node {
    name: String,
    attrs: BTreeMap<String, String>,
    children: Vec<usize>,
    text: String,
}

impl Node {
    fn attr(&self, key: &str) -> &str {
        self.attrs.get(key).map_or("", String::as_str)
    }
    fn class(&self, class: &str) -> bool {
        self.attr("class")
            .split_ascii_whitespace()
            .any(|s| s == class)
    }
    fn secondary(&self) -> bool {
        self.class("lang-pane")
            && (self.class("lang-en") || self.attr("data-lang").eq_ignore_ascii_case("en"))
    }
}

const VOID: &[&str] = &[
    "area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "param", "source",
    "track", "wbr",
];

struct Tree(Vec<Node>);

impl Tree {
    fn parse(html: &str) -> Self {
        let mut nodes = vec![Node::default()];
        let mut stack = vec![0usize];
        for token in html_tokens(html) {
            let parent = *stack.last().unwrap();
            let node = match token {
                Token::StartTag(tag) => Node {
                    name: String::from_utf8_lossy(&tag.name.0).into_owned(),
                    attrs: tag
                        .attributes
                        .into_iter()
                        .map(|(k, v)| {
                            (
                                String::from_utf8_lossy(&k.0).into_owned(),
                                String::from_utf8_lossy(&v.0).into_owned(),
                            )
                        })
                        .collect(),
                    ..Node::default()
                },
                Token::String(s) => Node {
                    text: String::from_utf8_lossy(&s.0).into_owned(),
                    ..Node::default()
                },
                Token::EndTag(tag) => {
                    let name = String::from_utf8_lossy(&tag.name.0);
                    if let Some(i) = stack.iter().rposition(|&i| nodes[i].name == name) {
                        stack.truncate(i);
                    }
                    continue;
                }
                _ => continue,
            };
            let idx = nodes.len();
            let svg_void = matches!(node.name.as_str(), "path" | "use" | "circle" | "rect")
                && stack.iter().any(|&i| nodes[i].name == "svg");
            if !node.name.is_empty() && !VOID.contains(&node.name.as_str()) && !svg_void {
                stack.push(idx);
            }
            nodes[parent].children.push(idx);
            nodes.push(node);
        }
        Self(nodes)
    }

    fn descendants(&self, root: usize) -> impl Iterator<Item = usize> + '_ {
        let mut stack = self.0[root]
            .children
            .iter()
            .rev()
            .copied()
            .collect::<Vec<_>>();
        std::iter::from_fn(move || {
            while let Some(i) = stack.pop() {
                let node = &self.0[i];
                if node.secondary()
                    || matches!(
                        node.name.as_str(),
                        "style" | "script" | "svg" | "button" | "template"
                    )
                {
                    continue;
                }
                stack.extend(node.children.iter().rev().copied());
                return Some(i);
            }
            None
        })
    }

    fn first(&self, root: usize, pred: impl Fn(&Node) -> bool) -> Option<usize> {
        self.descendants(root).find(|&i| pred(&self.0[i]))
    }

    fn text_of(&self, root: usize, omit: &[&str], paragraphs: bool) -> String {
        let mut out = String::new();
        let mut stack = vec![root];
        while let Some(i) = stack.pop() {
            let n = &self.0[i];
            if n.secondary()
                || matches!(
                    n.name.as_str(),
                    "script" | "style" | "svg" | "button" | "template"
                )
                || omit.iter().any(|class| n.class(class))
            {
                continue;
            }
            if n.class("math") && !n.attr("aria-label").is_empty() {
                out.push('$');
                out.push_str(n.attr("aria-label"));
                out.push('$');
                continue;
            }
            if paragraphs && (matches!(n.name.as_str(), "p" | "li" | "pre") || n.name == "br") {
                out.push_str("\n\n");
            }
            out.push_str(&n.text);
            stack.extend(n.children.iter().rev().copied());
        }
        if paragraphs {
            out.split("\n\n")
                .map(clean_text)
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join("\n\n")
        } else {
            clean_text(&out)
        }
    }

    fn text(&self, root: usize) -> String {
        self.text_of(root, &[], false)
    }
    fn first_class_text(&self, root: usize, class: &str) -> String {
        self.first(root, |n| n.class(class))
            .map_or_else(String::new, |i| self.text(i))
    }
}

pub fn parse_digest_html(html: &str) -> Result<ParsedIssue> {
    parse_digest_html_with_lang(html, None)
}

pub fn parse_digest_html_with_lang(html: &str, lang: Option<Lang>) -> Result<ParsedIssue> {
    let tree = Tree::parse(html);
    let lang = lang.unwrap_or_else(|| {
        tree.first(0, |n| n.name == "html")
            .and_then(|i| i18n::normalize_lang(tree.0[i].attr("lang")).ok())
            .unwrap_or_default()
    });
    let title = tree
        .descendants(0)
        .filter_map(|i| {
            let n = &tree.0[i];
            (n.name == "meta" && n.attr("name").eq_ignore_ascii_case("digest-title"))
                .then(|| clean_text(n.attr("content")))
        })
        .filter(|s| !s.is_empty())
        .last()
        .or_else(|| tree.first(0, |n| n.name == "title").map(|i| tree.text(i)))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "AI Digest".into());
    let mut issue = ParsedIssue {
        lang,
        title,
        edition: tree.first_class_text(0, "edition"),
        ..ParsedIssue::default()
    };
    if let Some(i) = tree.first(0, |n| n.class("mast-meta")) {
        for &child in &tree.0[i].children {
            let n = &tree.0[child];
            if n.name != "span" {
                continue;
            }
            let text = tree.text(child);
            if n.class("motto") {
                issue.motto = text;
            } else if !text.is_empty() {
                issue.meta_spans.push(text);
            }
        }
        issue.period_line = issue.meta_spans.first().cloned().unwrap_or_default();
        issue.stats_line = issue.meta_spans.get(1).cloned().unwrap_or_default();
    }
    if let Some(list) = tree.first(0, |n| n.name == "ol" && n.class("must-list")) {
        for i in tree.0[list]
            .children
            .iter()
            .copied()
            .filter(|&i| tree.0[i].name == "li")
        {
            let Some(title_node) = tree.first(i, |n| n.class("must-title")) else {
                continue;
            };
            let title = tree.text(title_node);
            if title.is_empty() {
                continue;
            }
            let n = &tree.0[title_node];
            let anchor = if n.name == "a" {
                n.attr("href").into()
            } else {
                String::new()
            };
            issue.must.push(ParsedMust {
                title,
                dek: tree.first_class_text(i, "must-dek"),
                anchor,
            });
        }
    }
    let opus = tree
        .first(0, |n| n.name == "header" && n.class("folio"))
        .is_some();
    if opus {
        for i in tree
            .descendants(0)
            .filter(|&i| tree.0[i].class("theme-item"))
        {
            let title = tree
                .first(i, |n| n.name == "h4")
                .map_or_else(String::new, |node| tree.text(node));
            let body = tree.text_of(i, &["theme-title"], true);
            issue.themes.push(ThemeItem { title, body });
        }
    }
    let mut story_sections = BTreeMap::new();
    for i in tree
        .descendants(0)
        .filter(|&i| tree.0[i].name == "section" && tree.0[i].class("sec"))
    {
        let title = tree
            .first(i, |n| n.name == "h2")
            .map_or_else(String::new, |h| tree.text_of(h, &["sec-no"], false));
        for story in tree.descendants(i).filter(|&j| is_story(&tree.0[j])) {
            story_sections.insert(story, issue.sections.len());
        }
        issue.sections.push(ParsedSection {
            id: tree.0[i].attr("id").into(),
            title,
            items: Vec::new(),
        });
    }
    let mut counts = BTreeMap::<String, usize>::new();
    for i in tree.descendants(0).filter(|&i| is_story(&tree.0[i])) {
        let section = story_sections.get(&i).copied();
        let item = parse_story(
            &tree,
            i,
            section.map_or("", |idx| &issue.sections[idx].title),
            opus,
        );
        if item.title.is_empty() {
            continue;
        }
        for tag in &item.tags {
            *counts.entry(tag.clone()).or_default() += 1;
        }
        if let Some(idx) = section {
            issue.sections[idx].items.push(item.clone());
        }
        issue.items.push(item);
    }
    let mut counts: Vec<_> = counts.into_iter().collect();
    counts.sort_by(|(a, ac), (b, bc)| bc.cmp(ac).then_with(|| a.cmp(b)));
    issue.top_tags = counts.into_iter().take(10).map(|(tag, _)| tag).collect();
    issue.items_count = issue.items.len();
    issue.summary = tree
        .first_class_text(0, "summary-lead")
        .replace('\u{2011}', "-");
    issue.description = issue_description(&issue);
    Ok(issue)
}

fn is_story(n: &Node) -> bool {
    n.name == "article" && n.class("story")
}

fn parse_story(tree: &Tree, i: usize, section: &str, opus: bool) -> ParsedItem {
    static TITLE_NO: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\s*\d+\.\s*").unwrap());
    let title = tree
        .first(i, |n| n.name == "h3")
        .map(|h| {
            TITLE_NO
                .replace(&tree.text_of(h, &["story-no"], false), "")
                .trim()
                .to_owned()
        })
        .unwrap_or_default();
    let field = |key, label| {
        tree.descendants(i)
            .filter(|&j| tree.0[j].class(key))
            .map(|j| tree.text_of(j, &[label], opus))
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(if opus { "\n\n" } else { " " })
    };
    let mut links = Vec::new();
    for root in tree
        .descendants(i)
        .filter(|&j| tree.0[j].class("story-links"))
    {
        for a in tree.descendants(root).filter(|&j| tree.0[j].name == "a") {
            let label = tree.text(a);
            let url = tree.0[a].attr("href");
            if !label.is_empty() && !url.is_empty() {
                links.push((label, url.into()));
            }
        }
    }
    ParsedItem {
        id: tree.0[i].attr("id").into(),
        number: tree
            .first_class_text(i, "story-no")
            .trim_end_matches('.')
            .into(),
        title,
        source: tree.first_class_text(i, "source"),
        when: tree.first_class_text(i, "when"),
        tags: tree.0[i]
            .attr("data-tags")
            .split('|')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from)
            .collect(),
        dek: field("dek", ""),
        look: field("look", "look-k"),
        detail: field("detail", "detail-k"),
        extra: field("extra", "extra-k"),
        links,
        section: section.into(),
    }
}

fn issue_description(issue: &ParsedIssue) -> String {
    let limit = issue.lang.choose(158, 88);
    if !issue.summary.is_empty() {
        return truncate_meta(&issue.summary, limit, issue.lang);
    }
    let clean_title = issue.title.replace('\u{2011}', "-");
    let leads: Vec<String> = if !issue.must.is_empty() {
        issue
            .must
            .iter()
            .take(3)
            .map(|m| m.title.replace('\u{2011}', "-"))
            .collect()
    } else {
        issue
            .items
            .iter()
            .take(3)
            .map(|it| it.title.replace('\u{2011}', "-"))
            .collect()
    };
    if leads.is_empty() {
        return truncate_meta(&clean_title, limit, issue.lang);
    }
    if leads.len() == 1 {
        if let Some(dek) = issue
            .items
            .first()
            .map(|it| it.dek.replace('\u{2011}', "-"))
            .filter(|s| !s.is_empty())
        {
            let combined = format!("{}: {dek}", leads[0]);
            return truncate_meta(&combined, limit, issue.lang);
        }
    }
    let prefix = match (issue.lang, issue.period_line.is_empty()) {
        (Lang::En, true) => format!("{clean_title}: "),
        (Lang::En, false) => format!(
            "{clean_title} ({}, {} items): ",
            issue.period_line, issue.items_count
        ),
        (Lang::ZhCn, true) => format!("{clean_title}："),
        (Lang::ZhCn, false) => format!("{clean_title}（共 {} 条）：", issue.items_count),
    };
    truncate_meta(
        &(prefix + &leads.join(issue.lang.choose("; ", "；"))),
        limit,
        issue.lang,
    )
}

fn truncate_meta(s: &str, limit: usize, lang: Lang) -> String {
    let cleaned = clean_text(&s.replace('\u{2011}', "-"));
    if cleaned.chars().count() <= limit {
        return cleaned;
    }
    let mut cut: String = cleaned.chars().take(limit.saturating_sub(1)).collect();
    if lang == Lang::En {
        let next_char = cleaned.chars().nth(limit.saturating_sub(1));
        if next_char.is_some_and(char::is_alphanumeric) {
            if let Some(space) = cut.rfind(' ') {
                if space >= cut.len() * 7 / 10 {
                    cut.truncate(space);
                }
            }
        }
    }
    let cut = cut.trim_end_matches([
        ' ', ',', ';', ':', '·', '|', '—', '-', '，', '；', '：', '、', '。', '.',
    ]);
    format!("{cut}…")
}
