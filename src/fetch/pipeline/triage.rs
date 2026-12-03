use std::{collections::BTreeMap, fmt::Write, path::Path};

use anyhow::Result;

use super::{discovery, unlink, Seen};
use crate::fetch::sources::{
    arxiv_id, candidate_key, cross_references, fmt_label, format_published_short, is_hf_daily,
    paper_signals, short, status, CHANNELS,
};
use crate::i18n::{cnt_paren, ft, Lang};
use crate::model::{atomic_write_text, Cand};

pub(super) struct Triage<'a> {
    pub out: &'a Path,
    pub lang: Lang,
    pub start: &'a str,
    pub end: &'a str,
    pub day: &'a str,
    pub seen: &'a Seen,
    pub compact: bool,
    pub full: bool,
    pub fold: bool,
}

impl Triage<'_> {
    fn label(&self, key: &str, fields: &[(&str, &str)]) -> String {
        fmt_label(self.lang, key, fields)
    }

    fn title(&self, key: &str, n: usize) -> String {
        self.label(
            key,
            &[
                ("start", self.start),
                ("end", self.end),
                ("n", &n.to_string()),
            ],
        )
    }

    pub fn write(&self, rows: &[Cand]) -> Result<()> {
        let lang = self.lang;
        let mut out = format!(
            "{}\n\n{}{}\n\n",
            self.title("title_nonpaper", 0),
            ft(lang, "head_a"),
            if self.full {
                ".".into()
            } else {
                format!("{}{}", lang.choose("; ", "；"), ft(lang, "head_b"))
            }
        );
        for &ch in CHANNELS.iter().filter(|&&ch| ch != "paper") {
            let mut items: Vec<_> = rows.iter().filter(|c| c.channel == ch).collect();
            if items.is_empty() {
                continue;
            }
            items.sort_by(|a, b| {
                (std::cmp::Reverse(a.pref), &a.published, &a.title).cmp(&(
                    std::cmp::Reverse(b.pref),
                    &b.published,
                    &b.title,
                ))
            });
            writeln!(
                out,
                "## {}{}\n",
                ft(lang, &format!("sec_{ch}")),
                cnt_paren(lang, items.len())
            )?;
            let mut pushed = Vec::new();
            let mut repeated = Vec::new();
            for c in items {
                let id = short(&c.id, 6);
                let reference = format!("{} #{id}", c.title);
                if !self.full && status(c) == "pushed" {
                    pushed.push(reference);
                    continue;
                }
                if !self.full
                    && discovery(c)
                    && self
                        .seen
                        .get(&candidate_key(c))
                        .is_some_and(|d| d.as_str() < self.day)
                {
                    repeated.push(reference);
                    continue;
                }
                let star = star(c);
                let when = format_published_short(c);
                let extra = if c.also_in.is_empty() {
                    String::new()
                } else {
                    format!("(+{})", c.also_in.join(","))
                };
                let snip = matches!(ch, "news" | "news_zh" | "community" | "chips_infra");
                let rich = matches!(
                    ch,
                    "lab" | "tooling" | "policy" | "research_blog" | "newsletter" | "podcast"
                ) || matches!(c.kind.as_str(), "lab_post" | "essay" | "release")
                    || (c.pref >= 3 && !snip && !discovery(c));
                let limit = if self.full {
                    writeln!(out, "{}", full_line(c, 0))?;
                    if self.compact && (snip || matches!(ch, "repo" | "model")) {
                        0
                    } else if self.compact {
                        120
                    } else if matches!(ch, "repo" | "model" | "community") {
                        140
                    } else {
                        220
                    }
                } else if rich {
                    writeln!(
                        out,
                        "- {star}[{}] {} — `{}{} · {when}` {} #{id}",
                        c.pref,
                        c.title,
                        c.source,
                        if extra.is_empty() {
                            String::new()
                        } else {
                            format!(" {extra}")
                        },
                        c.url
                    )?;
                    160
                } else {
                    let weight = if c.pref == 0 {
                        String::new()
                    } else {
                        format!("[{}] ", c.pref)
                    };
                    writeln!(
                        out,
                        "- {star}{weight}{} — {}{extra} {when} {} #{id}",
                        c.title,
                        c.source,
                        c.topics[..c.topics.len().min(2)].join(",")
                    )?;
                    if snip && c.pref >= 3 {
                        100
                    } else {
                        0
                    }
                };
                if limit > 0 && !c.summary.is_empty() {
                    writeln!(out, "  - {}", short(&c.summary, limit))?;
                }
            }
            if !pushed.is_empty() {
                writeln!(out, "\n{}{}", ft(lang, "pushed_line"), pushed.join(" ｜ "))?;
            }
            if !repeated.is_empty() {
                writeln!(
                    out,
                    "\n{}{}",
                    self.label("rep_line", &[("n", &repeated.len().to_string())]),
                    repeated.join(" ｜ ")
                )?;
            }
            out.push('\n');
        }
        atomic_write_text(&self.out.join("triage.md"), &out)?;
        self.papers(rows)
    }

    fn papers(&self, rows: &[Cand]) -> Result<()> {
        let lang = self.lang;
        let mut papers: Vec<_> = rows.iter().filter(|c| c.channel == "paper").collect();
        papers.sort_by(|a, b| {
            (std::cmp::Reverse(a.pref), a.also_in.is_empty(), &a.title).cmp(&(
                std::cmp::Reverse(b.pref),
                b.also_in.is_empty(),
                &b.title,
            ))
        });
        let mut out = format!(
            "{}\n\n{}{}\n{}\n\n",
            self.title("title_papers", papers.len()),
            ft(lang, "head_a"),
            if self.full {
                "."
            } else {
                ft(lang, "papers_intro_tail")
            },
            ft(lang, "papers_group_note")
        );
        let preferred: Vec<_> = papers.iter().copied().filter(|c| c.pref >= 3).collect();
        if !preferred.is_empty() {
            writeln!(
                out,
                "## {}{}",
                ft(lang, "group_pref3"),
                cnt_paren(lang, preferred.len())
            )?;
            for c in preferred {
                let mut summary = if self.full { 220 } else { 180 };
                if self.compact && c.pref < 5 {
                    summary = 0;
                }
                if self.full {
                    writeln!(out, "{}", full_line(c, summary))?;
                } else {
                    writeln!(out, "{} [{}]", paper_line(c, summary), c.pref)?;
                }
            }
            out.push('\n');
        }
        let related: Vec<_> = papers
            .iter()
            .copied()
            .filter(|c| (1..=2).contains(&c.pref))
            .collect();
        if !related.is_empty() {
            writeln!(
                out,
                "## {}{}",
                ft(lang, "group_pref12"),
                cnt_paren(lang, related.len())
            )?;
            for weight in [2, 1] {
                if related.iter().any(|c| c.pref == weight) && !self.full {
                    writeln!(
                        out,
                        "### {}",
                        self.label("weight_n", &[("n", &weight.to_string())])
                    )?;
                }
                for c in related.iter().filter(|c| c.pref == weight) {
                    let line = if self.full {
                        full_line(c, 0)
                    } else {
                        paper_line(c, 0)
                    };
                    writeln!(out, "{line}")?;
                }
            }
            out.push('\n');
        }
        let rest: Vec<_> = papers.into_iter().filter(|c| c.pref < 1).collect();
        let rest_file = self.out.join("triage-papers-rest.md");
        if self.fold && !rest.is_empty() {
            let refs = cross_references(rows);
            let mut keep: Vec<_> = rest
                .iter()
                .filter_map(|c| {
                    let tags = paper_signals(c, &refs, lang);
                    (!tags.is_empty()).then_some((*c, tags))
                })
                .collect();
            let folded = rest.len() - keep.len();
            let mut all = format!(
                "{}\n\n",
                self.label(
                    "rest_full",
                    &[
                        ("n", &rest.len().to_string()),
                        ("k", &keep.len().to_string()),
                        ("f", &folded.to_string())
                    ]
                )
            );
            self.by_topic(&mut all, &rest)?;
            atomic_write_text(&rest_file, &all)?;
            if !keep.is_empty() {
                writeln!(
                    out,
                    "## {}",
                    self.label("rest_keep", &[("n", &keep.len().to_string())])
                )?;
                keep.sort_by(|a, b| {
                    (!a.1[0].starts_with("HF"), &a.0.title)
                        .cmp(&(!b.1[0].starts_with("HF"), &b.0.title))
                });
                for (c, tags) in keep {
                    writeln!(out, "{} 〔{}〕", paper_line(c, 0), tags.join("; "))?;
                }
                out.push('\n');
            }
            writeln!(
                out,
                "## {}\n{}",
                self.label("rest_fold", &[("n", &folded.to_string())]),
                self.label("fold_note", &[("path", &rest_file.to_string_lossy())])
            )?;
        } else {
            unlink(&rest_file)?;
            if !rest.is_empty() {
                writeln!(
                    out,
                    "## {}",
                    self.label("rest_plain", &[("n", &rest.len().to_string())])
                )?;
                self.by_topic(&mut out, &rest)?;
            }
        }
        atomic_write_text(&self.out.join("triage-papers.md"), &out)?;
        Ok(())
    }

    fn by_topic(&self, out: &mut String, papers: &[&Cand]) -> Result<()> {
        let mut groups = BTreeMap::<&str, Vec<&Cand>>::new();
        for p in papers {
            groups
                .entry(
                    p.topics
                        .first()
                        .map_or_else(|| ft(self.lang, "other"), String::as_str),
                )
                .or_default()
                .push(p);
        }
        let mut groups: Vec<_> = groups.into_iter().collect();
        groups.sort_by_key(|(_, group)| std::cmp::Reverse(group.len()));
        for (name, mut group) in groups {
            writeln!(out, "### {name}{}", cnt_paren(self.lang, group.len()))?;
            group.sort_by(|a, b| a.title.cmp(&b.title));
            for c in group {
                let line = if self.full {
                    full_line(c, 0)
                } else {
                    paper_line(c, 0)
                };
                writeln!(out, "{line}")?;
            }
        }
        Ok(())
    }
}

fn star(c: &Cand) -> &str {
    match status(c) {
        "pushed" => "★ ",
        "seen" => "☆ ",
        _ => "",
    }
}

fn paper_line(c: &Cand, summary: usize) -> String {
    let id = arxiv_id(c).unwrap_or(&c.url);
    let hf = if is_hf_daily(c) { " ·HF" } else { "" };
    let mut line = format!("- {id} {}{}{hf}", star(c), c.title);
    if summary > 0 && !c.summary.is_empty() {
        line.push_str(&format!("\n  - {}", short(&c.summary, summary)));
    }
    line
}

fn full_line(c: &Cand, summary: usize) -> String {
    let tops = c.topics[..c.topics.len().min(4)].join(",");
    let star = star(c);
    let details = if let Some(aid) = arxiv_id(c).filter(|_| c.channel == "paper") {
        let hf = if is_hf_daily(c) { " · HF" } else { "" };
        format!("`{aid}{hf} · {tops}`")
    } else {
        let when = format_published_short(c);
        let extra = if c.also_in.is_empty() {
            String::new()
        } else {
            format!(" (+{})", c.also_in.join(","))
        };
        format!("`{}{extra} · {when} · {tops}` {}", c.source, c.url)
    };
    let mut line = format!("- {star}[{}] {} — {details}", c.pref, c.title);
    if summary > 0 && !c.summary.is_empty() {
        line.push_str(&format!("\n  - {}", short(&c.summary, summary)));
    }
    line
}
