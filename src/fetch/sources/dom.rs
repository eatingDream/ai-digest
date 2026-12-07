use std::collections::BTreeMap;

use anyhow::{bail, ensure, Context, Result};
use html5gum::Token;
use quick_xml::{
    events::{BytesStart, Event},
    Reader,
};

use crate::model::html_tokens;

pub const MAX_DOM_DEPTH: usize = 128;
pub const MAX_DOM_NODES: usize = 100_000;

#[derive(Default)]
pub(crate) struct Element {
    pub tag: String,
    pub attrs: BTreeMap<String, String>,
    pub parent: usize,
    pub text_start: usize,
    pub text_end: usize,
    pub raw_text: String,
}

impl Element {
    pub fn attr(&self, name: &str) -> &str {
        self.attrs.get(name).map_or("", String::as_str)
    }

    pub fn has_class(&self, class: &str) -> bool {
        self.attr("class").split_whitespace().any(|c| c == class)
    }
}

#[derive(Default)]
pub(crate) struct Document {
    pub nodes: Vec<Element>,
    pub text_buf: String,
}

impl Document {
    pub fn parse(html: &str) -> Self {
        Self::parse_inner(html, false).expect("non-strict HTML parse is infallible")
    }

    pub fn parse_strict(html: &str) -> Result<Self> {
        Self::parse_inner(html, true)
    }

    fn parse_inner(html: &str, strict: bool) -> Result<Self> {
        let mut doc = Self {
            nodes: vec![Element::default()],
            text_buf: String::new(),
        };
        let mut stack = vec![0];
        for token in html_tokens(html) {
            match token {
                Token::StartTag(tag) => {
                    let name = String::from_utf8_lossy(&tag.name).into_owned();
                    let void = matches!(
                        name.as_str(),
                        "area"
                            | "base"
                            | "br"
                            | "col"
                            | "embed"
                            | "hr"
                            | "img"
                            | "input"
                            | "link"
                            | "meta"
                            | "param"
                            | "source"
                            | "track"
                            | "wbr"
                    );
                    if matches!(name.as_str(), "a" | "p" | "li" | "dt" | "dd") {
                        close_html_element(&mut stack, &mut doc, &name);
                    }
                    if doc.nodes.len() > MAX_DOM_NODES {
                        if strict {
                            bail!("HTML node count exceeds {MAX_DOM_NODES} limit");
                        }
                        break;
                    }
                    if stack.len() > MAX_DOM_DEPTH {
                        if strict {
                            bail!("HTML nesting depth exceeds {MAX_DOM_DEPTH} limit");
                        }
                        continue;
                    }
                    let id = doc.nodes.len();
                    let text_pos = doc.text_buf.len();
                    doc.nodes.push(Element {
                        tag: name,
                        attrs: tag
                            .attributes
                            .into_iter()
                            .map(|(k, v)| {
                                (
                                    String::from_utf8_lossy(&k).into_owned(),
                                    String::from_utf8_lossy(&v).into_owned(),
                                )
                            })
                            .collect(),
                        parent: *stack.last().unwrap(),
                        text_start: text_pos,
                        text_end: text_pos,
                        raw_text: String::new(),
                    });
                    if !void && !tag.self_closing {
                        stack.push(id);
                    }
                }
                Token::EndTag(tag) => {
                    close_html_element(&mut stack, &mut doc, &String::from_utf8_lossy(&tag.name))
                }
                Token::String(s) => {
                    let text = String::from_utf8_lossy(&s);
                    if let Some(&id) = stack.last() {
                        if matches!(doc.nodes[id].tag.as_str(), "script" | "style") {
                            doc.nodes[id].raw_text.push_str(&text);
                            continue;
                        }
                    }
                    doc.text_buf.push_str(&text);
                }
                _ => {}
            }
        }
        let end = doc.text_buf.len();
        for &id in &stack {
            doc.nodes[id].text_end = end;
        }
        Ok(doc)
    }

    pub fn text(&self, id: usize) -> &str {
        let e = &self.nodes[id];
        if !e.raw_text.is_empty() || matches!(e.tag.as_str(), "script" | "style") {
            &e.raw_text
        } else {
            &self.text_buf[e.text_start..e.text_end]
        }
    }

    pub fn text_len(&self, id: usize) -> usize {
        self.text(id).len()
    }

    pub fn children(&self, parent: usize) -> impl Iterator<Item = (usize, &Element)> {
        self.nodes
            .iter()
            .enumerate()
            .skip(parent + 1)
            .filter(move |(_, e)| e.parent == parent)
    }

    pub fn descendants(&self, root: usize) -> impl Iterator<Item = (usize, &Element)> {
        self.nodes
            .iter()
            .enumerate()
            .skip(root + 1)
            .take_while(move |(_, e)| e.parent >= root)
    }

    pub fn meta(&self, names: &[&str]) -> Option<&str> {
        names.iter().find_map(|name| {
            self.nodes
                .iter()
                .find(|e| {
                    e.tag == "meta"
                        && ["name", "property", "itemprop"]
                            .iter()
                            .any(|key| e.attr(key).eq_ignore_ascii_case(name))
                        && !e.attr("content").trim().is_empty()
                })
                .map(|e| e.attr("content").trim())
        })
    }

    pub fn class_text(&self, name: &str) -> Option<&str> {
        self.nodes
            .iter()
            .enumerate()
            .find(|(_, e)| e.has_class(name))
            .map(|(id, _)| self.text(id))
    }
}

fn close_html_element(stack: &mut Vec<usize>, doc: &mut Document, name: &str) {
    if let Some(index) = stack.iter().rposition(|&id| {
        let tag = doc.nodes[id].tag.as_str();
        tag == name || (matches!(name, "dt" | "dd") && matches!(tag, "dt" | "dd"))
    }) {
        let end = doc.text_buf.len();
        for &id in &stack[index..] {
            doc.nodes[id].text_end = end;
        }
        stack.truncate(index);
    }
}

fn push_xml_element(
    doc: &mut Document,
    stack: &mut Vec<usize>,
    start: &BytesStart<'_>,
    reader: &Reader<&[u8]>,
    push_stack: bool,
) -> Result<()> {
    ensure!(
        doc.nodes.len() <= MAX_DOM_NODES,
        "XML node count exceeds {MAX_DOM_NODES} limit"
    );
    ensure!(
        stack.len() <= MAX_DOM_DEPTH,
        "XML nesting depth exceeds {MAX_DOM_DEPTH} limit"
    );
    let attrs = start
        .attributes()
        .with_checks(false)
        .map(|attr| {
            let attr = attr?;
            let name = String::from_utf8_lossy(attr.key.local_name().as_ref()).into_owned();
            Ok((
                name,
                attr.decode_and_unescape_value(reader.decoder())?
                    .into_owned(),
            ))
        })
        .collect::<Result<_>>()?;
    let text_pos = doc.text_buf.len();
    doc.nodes.push(Element {
        tag: String::from_utf8_lossy(start.local_name().as_ref()).into_owned(),
        attrs,
        parent: *stack.last().unwrap(),
        text_start: text_pos,
        text_end: text_pos,
        raw_text: String::new(),
    });
    if push_stack {
        stack.push(doc.nodes.len() - 1);
    }
    Ok(())
}

pub(super) fn parse_xml(bytes: &[u8]) -> Result<Document> {
    match parse_xml_bytes(bytes) {
        Ok(doc) => Ok(doc),
        Err(_) if std::str::from_utf8(bytes).is_err() => {
            let sanitized = String::from_utf8_lossy(bytes);
            parse_xml_bytes(sanitized.as_bytes())
        }
        Err(err) => Err(err),
    }
}

fn parse_xml_bytes(bytes: &[u8]) -> Result<Document> {
    let mut reader = Reader::from_reader(bytes);
    let mut doc = Document {
        nodes: vec![Element::default()],
        text_buf: String::new(),
    };
    let mut stack = vec![0];
    loop {
        match reader.read_event()? {
            Event::Start(node) => push_xml_element(&mut doc, &mut stack, &node, &reader, true)?,
            Event::Empty(node) => push_xml_element(&mut doc, &mut stack, &node, &reader, false)?,
            Event::End(_) => {
                let id = stack.pop().context("unexpected XML end tag")?;
                doc.nodes[id].text_end = doc.text_buf.len();
                ensure!(!stack.is_empty(), "unbalanced XML root end tag");
            }
            Event::Text(s) => {
                let text = s.unescape()?;
                doc.text_buf.push_str(&text);
            }
            Event::CData(s) => {
                let text = s.decode()?;
                doc.text_buf.push_str(&text);
            }
            Event::Eof => break,
            _ => {}
        }
    }
    doc.nodes[0].text_end = doc.text_buf.len();
    ensure!(stack.len() == 1 && doc.nodes.len() > 1, "not XML");
    Ok(doc)
}

#[cfg(test)]
mod parser_limit_tests {
    use super::*;

    #[test]
    fn html_and_xml_parsers_enforce_depth_node_limits_and_linear_text_storage() {
        let deep_open = "<div>".repeat(MAX_DOM_DEPTH + 10);
        let deep_close = "</div>".repeat(MAX_DOM_DEPTH + 10);
        let deep_html = format!("{deep_open}hello world{deep_close}");
        assert!(Document::parse_strict(&deep_html).is_err());

        // Non-strict parse must stay bounded and avoid O(depth) text duplication.
        let doc = Document::parse(&deep_html);
        assert!(doc.nodes.len() <= MAX_DOM_DEPTH + 2);
        assert_eq!(doc.text_buf, "hello world");

        let ok_open = "<div>".repeat(64);
        let ok_close = "</div>".repeat(64);
        let ok_html = format!("{ok_open}<p>linear text</p>{ok_close}");
        let doc = Document::parse_strict(&ok_html).unwrap();
        assert_eq!(doc.text_buf, "linear text");
        assert_eq!(doc.text(1), "linear text");

        let deep_xml = format!(
            "{}payload{}",
            "<a>".repeat(MAX_DOM_DEPTH + 5),
            "</a>".repeat(MAX_DOM_DEPTH + 5)
        );
        assert!(parse_xml(deep_xml.as_bytes()).is_err());

        let too_many_xml = format!("<r>{}</r>", "<x/>".repeat(MAX_DOM_NODES + 5));
        assert!(parse_xml(too_many_xml.as_bytes()).is_err());

        let too_many_html = "<span></span>".repeat(MAX_DOM_NODES + 5);
        assert!(Document::parse_strict(&too_many_html).is_err());
    }
}
