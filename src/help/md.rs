//! A tiny, safe Markdown renderer for the help pages.
//!
//! Supported: `#`/`##`/`###` headings, paragraphs, `-` lists, `1.` lists,
//! fenced code blocks, `>` quotes, and inside text `` `code` `` and `**bold**`.
//! Nothing else is interpreted. Every character of the source is HTML-escaped
//! first, so raw HTML in a page can only ever show up as visible text.

/// Escape the five characters that matter in HTML text and attributes.
pub fn escape(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => o.push_str("&amp;"),
            '<' => o.push_str("&lt;"),
            '>' => o.push_str("&gt;"),
            '"' => o.push_str("&quot;"),
            '\'' => o.push_str("&#39;"),
            c => o.push(c),
        }
    }
    o
}

/// `` `code` `` and `**bold**` inside one line of text.
fn inline(s: &str) -> String {
    let e = escape(s);
    let mut out = String::new();
    let mut rest = e.as_str();
    while !rest.is_empty() {
        if let Some(r) = rest.strip_prefix('`')
            && let Some(end) = r.find('`')
        {
            out.push_str("<code>");
            out.push_str(&r[..end]);
            out.push_str("</code>");
            rest = &r[end + 1..];
        } else if let Some(r) = rest.strip_prefix("**")
            && let Some(end) = r.find("**")
            && end > 0
            && !r[..end].contains('`')
        {
            out.push_str("<strong>");
            out.push_str(&r[..end]);
            out.push_str("</strong>");
            rest = &r[end + 2..];
        } else {
            let c = rest.chars().next().unwrap();
            out.push(c);
            rest = &rest[c.len_utf8()..];
        }
    }
    out
}

fn ordered_item(line: &str) -> Option<&str> {
    let digits = line.chars().take_while(|c| c.is_ascii_digit()).count();
    if digits == 0 {
        return None;
    }
    line[digits..].strip_prefix(". ")
}

fn unordered_item(line: &str) -> Option<&str> {
    line.strip_prefix("- ").or_else(|| line.strip_prefix("* "))
}

/// Split `---` front matter from the page. Returns (front matter, body).
pub fn split_front_matter(md: &str) -> (&str, &str) {
    let md = md.strip_prefix('\u{feff}').unwrap_or(md);
    let Some(rest) = md.strip_prefix("---\n") else {
        return ("", md);
    };
    match rest.find("\n---\n") {
        Some(i) => (&rest[..i], &rest[i + 5..]),
        None => ("", md),
    }
}

/// The body of a page as HTML.
pub fn render(body: &str) -> String {
    let mut out = String::new();
    let mut para: Vec<&str> = Vec::new();
    let mut list: Option<(bool, Vec<String>)> = None; // (ordered, items)
    let mut quote: Vec<&str> = Vec::new();
    let mut code: Option<Vec<&str>> = None;

    fn flush_para(out: &mut String, para: &mut Vec<&str>) {
        if !para.is_empty() {
            out.push_str("<p>");
            out.push_str(&inline(&para.join(" ")));
            out.push_str("</p>\n");
            para.clear();
        }
    }
    fn flush_list(out: &mut String, list: &mut Option<(bool, Vec<String>)>) {
        if let Some((ordered, items)) = list.take() {
            let tag = if ordered { "ol" } else { "ul" };
            out.push_str(&format!("<{tag}>"));
            for i in items {
                out.push_str(&format!("<li>{}</li>", inline(&i)));
            }
            out.push_str(&format!("</{tag}>\n"));
        }
    }
    fn flush_quote(out: &mut String, quote: &mut Vec<&str>) {
        if !quote.is_empty() {
            out.push_str(&format!(
                "<blockquote>{}</blockquote>\n",
                inline(&quote.join(" "))
            ));
            quote.clear();
        }
    }

    for raw in body.lines() {
        let line = raw.trim_end();
        if let Some(buf) = &mut code {
            if line.trim_start().starts_with("```") {
                out.push_str(&format!(
                    "<pre><code>{}</code></pre>\n",
                    escape(&buf.join("\n"))
                ));
                code = None;
            } else {
                buf.push(line);
            }
            continue;
        }
        let t = line.trim_start();
        if t.starts_with("```") {
            flush_para(&mut out, &mut para);
            flush_list(&mut out, &mut list);
            flush_quote(&mut out, &mut quote);
            code = Some(Vec::new());
        } else if t.is_empty() {
            flush_para(&mut out, &mut para);
            flush_list(&mut out, &mut list);
            flush_quote(&mut out, &mut quote);
        } else if let Some(h) = ["### ", "## ", "# "].iter().find(|p| t.starts_with(**p)) {
            flush_para(&mut out, &mut para);
            flush_list(&mut out, &mut list);
            flush_quote(&mut out, &mut quote);
            let n = h.len() - 1;
            out.push_str(&format!("<h{n}>{}</h{n}>\n", inline(t[h.len()..].trim())));
        } else if let Some(q) = t.strip_prefix('>') {
            flush_para(&mut out, &mut para);
            flush_list(&mut out, &mut list);
            quote.push(q.trim());
        } else if let Some(item) = unordered_item(t)
            .map(|i| (false, i))
            .or_else(|| ordered_item(t).map(|i| (true, i)))
        {
            flush_para(&mut out, &mut para);
            flush_quote(&mut out, &mut quote);
            match &mut list {
                Some((ordered, items)) if *ordered == item.0 => {
                    items.push(item.1.trim().to_string())
                }
                _ => {
                    flush_list(&mut out, &mut list);
                    list = Some((item.0, vec![item.1.trim().to_string()]));
                }
            }
        } else if line.starts_with("  ") && list.as_ref().is_some_and(|(_, v)| !v.is_empty()) {
            // A wrapped line of the previous list item.
            if let Some((_, items)) = &mut list {
                let last = items.last_mut().unwrap();
                last.push(' ');
                last.push_str(t);
            }
        } else {
            flush_list(&mut out, &mut list);
            flush_quote(&mut out, &mut quote);
            para.push(t);
        }
    }
    // An unterminated fence still shows what was written.
    if let Some(buf) = code {
        out.push_str(&format!(
            "<pre><code>{}</code></pre>\n",
            escape(&buf.join("\n"))
        ));
    }
    flush_para(&mut out, &mut para);
    flush_list(&mut out, &mut list);
    flush_quote(&mut out, &mut quote);
    out
}

/// The body as plain text for the terminal (`dji-offload how`).
pub fn to_text(body: &str) -> String {
    let mut out = String::new();
    let mut in_code = false;
    for line in body.lines() {
        let t = line.trim_end();
        if t.trim_start().starts_with("```") {
            in_code = !in_code;
            continue;
        }
        if in_code {
            out.push_str(&format!("    {t}\n"));
        } else if let Some(h) = t.strip_prefix("# ") {
            out.push_str(&format!("{h}\n{}\n", "=".repeat(h.chars().count())));
        } else if let Some(h) = t.strip_prefix("## ") {
            out.push_str(&format!("\n{h}\n{}\n", "-".repeat(h.chars().count())));
        } else if let Some(h) = t.strip_prefix("### ") {
            out.push_str(&format!("\n{h}\n"));
        } else if let Some(q) = t.strip_prefix('>') {
            out.push_str(&format!("  | {}\n", q.trim().replace("**", "")));
        } else {
            out.push_str(&t.replace("**", ""));
            out.push('\n');
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn raw_html_is_only_ever_text() {
        let h = render(
            "# <script>alert(1)</script>\n\nhello <img src=x onerror=y> & \"q\" 'a'\n\n- <b>one</b>\n\n```\n<div>&</div>\n```\n\n> <i>tip</i>",
        );
        for bad in ["<script", "<img", "<b>", "<div>", "<i>"] {
            assert!(!h.contains(bad), "{bad} leaked: {h}");
        }
        assert!(
            h.contains("&lt;script&gt;")
                && h.contains("&amp;")
                && h.contains("&quot;q&quot;")
                && h.contains("&#39;a&#39;")
        );
    }

    #[test]
    fn handles_the_supported_shapes() {
        let h = render(
            "# T\n\nsome **bold** and `a <b>` code\nsecond line\n\n1. one\n2. two\n   wrapped\n\n- x\n- y\n\n## Next\n",
        );
        assert!(h.contains("<h1>T</h1>"));
        assert!(h.contains(
            "<p>some <strong>bold</strong> and <code>a &lt;b&gt;</code> code second line</p>"
        ));
        assert!(h.contains("<ol><li>one</li><li>two wrapped</li></ol>"));
        assert!(h.contains("<ul><li>x</li><li>y</li></ul>"));
        assert!(h.contains("<h2>Next</h2>"));
    }

    #[test]
    fn unbalanced_markers_stay_text() {
        let h = render("a ** b ` c");
        assert_eq!(h, "<p>a ** b ` c</p>\n");
    }

    #[test]
    fn front_matter_is_split_off() {
        let (f, b) = split_front_matter("---\nid: x\n---\n# T\n");
        assert_eq!((f, b), ("id: x", "# T\n"));
        assert_eq!(split_front_matter("# T").0, "");
    }

    #[test]
    fn terminal_text_is_plain() {
        let t = to_text("# Title\n\n**Hi** there\n\n## Sec\n\n```\ndji-offload run\n```\n");
        assert!(t.starts_with("Title\n=====\n"));
        assert!(t.contains("\nSec\n---\n"));
        assert!(t.contains("    dji-offload run\n"));
        assert!(!t.contains("**"));
    }
}
