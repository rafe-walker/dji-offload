//! Built-in help: one plain-language page per feature (`docs/help/<id>.md`),
//! shown in the menu-bar app's Help window, printed by `dji-offload how`, and
//! checked by tests so a feature cannot ship without its page.
//!
//! The pages are embedded at build time (`build.rs` writes the table), so the
//! app needs no files on disk. Page format: see CONTRIBUTING.md.

#![cfg_attr(not(target_os = "macos"), allow(dead_code))] // the windows are macOS-only; the pages are tested everywhere

pub mod licences;
pub mod md;

include!(concat!(env!("OUT_DIR"), "/help_pages.rs"));

const CSS: &str = include_str!("../../assets/ui/ui.css");
const UI_JS: &str = include_str!("../../assets/ui/ui.js");
const HELP_HTML: &str = include_str!("../../assets/ui/help.html");
const ABOUT_HTML: &str = include_str!("../../assets/ui/about.html");

/// Sections every page must have, in this order.
#[cfg_attr(not(test), allow(dead_code))] // checked by the tests
pub const REQUIRED_SECTIONS: [&str; 3] =
    ["How to do it", "What you'll see", "If something goes wrong"];

/// Links the About window can open. The web view sends only the key; the
/// address never comes from the page.
pub const LINKS: &[(&str, &str)] = &[
    ("project", "https://github.com/rafe-walker/dji-offload"),
    ("stronghold", "https://strongholdprecisionaerials.com"),
];

pub fn link_url(which: &str) -> Option<&'static str> {
    LINKS.iter().find(|(k, _)| *k == which).map(|(_, u)| *u)
}

#[derive(Debug, Clone)]
#[cfg_attr(not(test), allow(dead_code))] // `commands` and `menu` are read by the tests
pub struct Page {
    pub id: String,
    pub title: String,
    pub group: String,
    pub order: u32,
    /// CLI subcommands this page covers, as typed (`logs pull`).
    pub commands: Vec<String>,
    /// Tray menu item ids this page covers.
    pub menu: Vec<String>,
    /// Markdown after the front matter.
    pub body: &'static str,
}

fn list(v: &str) -> Vec<String> {
    let v = v.trim();
    let v = v
        .strip_prefix('[')
        .and_then(|v| v.strip_suffix(']'))
        .unwrap_or(v);
    v.split(',')
        .map(|s| s.trim().trim_matches('"').trim_matches('\'').to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

/// Parse one page. `stem` is the file name without `.md`.
pub fn parse(stem: &str, md: &'static str) -> Result<Page, String> {
    let (front, body) = md::split_front_matter(md);
    if front.is_empty() {
        return Err(format!(
            "docs/help/{stem}.md: missing front matter (--- id, title, group, order, commands, menu ---)"
        ));
    }
    let (mut id, mut title, mut group, mut order, mut commands, mut menu) =
        (None, None, None, None, None, None);
    for l in front.lines().filter(|l| !l.trim().is_empty()) {
        let (k, v) = l
            .split_once(':')
            .ok_or_else(|| format!("docs/help/{stem}.md: bad front-matter line `{l}`"))?;
        let v = v.split(" #").next().unwrap_or("").trim();
        match k.trim() {
            "id" => id = Some(v.to_string()),
            "title" => title = Some(v.to_string()),
            "group" => group = Some(v.to_string()),
            "order" => {
                order = Some(
                    v.parse::<u32>()
                        .map_err(|_| format!("docs/help/{stem}.md: `order` must be a number"))?,
                )
            }
            "commands" => commands = Some(list(v)),
            "menu" => menu = Some(list(v)),
            other => {
                return Err(format!(
                    "docs/help/{stem}.md: unknown front-matter key `{other}`"
                ));
            }
        }
    }
    let need = |what: &str| format!("docs/help/{stem}.md: front matter needs `{what}`");
    let id = id.ok_or_else(|| need("id"))?;
    if id != stem {
        return Err(format!(
            "docs/help/{stem}.md: `id: {id}` must match the file name"
        ));
    }
    if !id
        .chars()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
    {
        return Err(format!(
            "docs/help/{stem}.md: id may only use a-z, 0-9 and -"
        ));
    }
    Ok(Page {
        id,
        title: title
            .filter(|t| !t.is_empty())
            .ok_or_else(|| need("title"))?,
        group: group
            .filter(|t| !t.is_empty())
            .ok_or_else(|| need("group"))?,
        order: order.ok_or_else(|| need("order"))?,
        commands: commands.ok_or_else(|| need("commands: [..]"))?,
        menu: menu.ok_or_else(|| need("menu: [..]"))?,
        body,
    })
}

/// Every page, in display order (by `order`, then title). A page that does not
/// parse is skipped here; the tests fail on it.
pub fn pages() -> Vec<Page> {
    let mut v: Vec<Page> = PAGES
        .iter()
        .filter_map(|(stem, md)| parse(stem, md).ok())
        .collect();
    v.sort_by(|a, b| (a.order, &a.title).cmp(&(b.order, &b.title)));
    v
}

/// A page by id, else the single page whose id or title contains `q`.
pub fn find(q: &str) -> Result<Page, Vec<Page>> {
    let q = q.trim().to_lowercase().replace([' ', '_'], "-");
    let all = pages();
    if let Some(p) = all.iter().find(|p| p.id == q) {
        return Ok(p.clone());
    }
    let hits: Vec<Page> = all
        .iter()
        .filter(|p| p.id.contains(&q) || p.title.to_lowercase().contains(&q.replace('-', " ")))
        .cloned()
        .collect();
    match hits.len() {
        1 => Ok(hits.into_iter().next().unwrap()),
        0 => Err(all),
        _ => Err(hits),
    }
}

/// `dji-offload help-topics`.
pub fn topics_text() -> String {
    let all = pages();
    let w = all.iter().map(|p| p.id.len()).max().unwrap_or(0);
    let mut out = String::new();
    let mut group = "";
    for p in &all {
        if p.group != group {
            if !out.is_empty() {
                out.push('\n');
            }
            out.push_str(&format!("{}\n", p.group));
            group = &p.group;
        }
        out.push_str(&format!("  {:w$}  {}\n", p.id, p.title));
    }
    out.push_str("\nRead one with: dji-offload how <topic>\n");
    out
}

/// `dji-offload how <topic>`.
pub fn how_text(q: &str) -> anyhow::Result<String> {
    match find(q) {
        Ok(p) => Ok(md::to_text(p.body)),
        Err(options) => {
            let names: Vec<String> = options.iter().map(|p| p.id.clone()).collect();
            anyhow::bail!(
                "no single help topic matches `{q}`. Topics: {}. List them with: dji-offload help-topics",
                names.join(", ")
            )
        }
    }
}

fn fill(tpl: &str, brand_css: &str) -> String {
    tpl.replace("/*CSS*/", CSS)
        .replace("/*BRAND*/", brand_css)
        .replace("/*UIJS*/", UI_JS)
}

/// The Help window's page: a searchable topic list and every page, already
/// rendered to escaped HTML. `brand_css` is the `:root{..}` colour rule.
pub fn help_page(brand_css: &str) -> String {
    let all = pages();
    let mut list = String::new();
    let mut group = "";
    for p in &all {
        if p.group != group {
            list.push_str(&format!(
                "<div class=\"cap grp\">{}</div>",
                md::escape(&p.group.to_uppercase())
            ));
            group = &p.group;
        }
        list.push_str(&format!(
            "<button type=\"button\" class=\"topic\" data-id=\"{}\">{}</button>",
            md::escape(&p.id),
            md::escape(&p.title)
        ));
    }
    let mut arts = String::new();
    for p in &all {
        arts.push_str(&format!(
            "<article id=\"a-{}\" hidden>\n{}</article>\n",
            md::escape(&p.id),
            md::render(p.body)
        ));
    }
    fill(HELP_HTML, brand_css)
        .replace("<!--LIST-->", &list)
        .replace("<!--ARTICLES-->", &arts)
}

/// "Version 0.4.0 (build abc1234)".
pub fn version_line() -> String {
    version_line_of(env!("CARGO_PKG_VERSION"), env!("DJI_OFFLOAD_GIT_HASH"))
}

fn version_line_of(version: &str, hash: &str) -> String {
    let hash = if hash.trim().is_empty() {
        "unknown"
    } else {
        hash.trim()
    };
    format!("Version {version} (build {hash})")
}

/// The About window's page.
pub fn about_page(brand_css: &str) -> String {
    let row = |a: &str, b: &str| {
        format!(
            "<div class=\"r\"><span>{}</span><span>{}</span></div>",
            md::escape(a),
            md::escape(b)
        )
    };
    let lic: String = licences::THIRD_PARTY
        .iter()
        .chain(licences::BUNDLED)
        .map(|(n, l)| row(n, l))
        .collect();
    fill(ABOUT_HTML, brand_css)
        .replace("<!--VERSION-->", &md::escape(&version_line()))
        .replace("<!--LICENCES-->", &lic)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Cli, menu_ids};
    use clap::CommandFactory;
    use std::collections::BTreeSet;

    /// All `commands` and `menu` entries of the pages, for the tests.
    fn covered() -> (BTreeSet<String>, BTreeSet<String>) {
        let all = pages();
        (
            all.iter().flat_map(|p| p.commands.clone()).collect(),
            all.iter().flat_map(|p| p.menu.clone()).collect(),
        )
    }

    const HOWTO: &str = "Add docs/help/<id>.md (copy a neighbour) or list it under `commands:` / `menu:` of the page that explains it. Every feature ships with its plain-language help page (see CONTRIBUTING.md).";

    /// Every subcommand path, `logs pull` style: (path, has_children).
    fn clap_paths() -> Vec<(String, bool)> {
        fn walk(cmd: &clap::Command, prefix: &str, out: &mut Vec<(String, bool)>) {
            for sub in cmd.get_subcommands().filter(|s| s.get_name() != "help") {
                let path = if prefix.is_empty() {
                    sub.get_name().to_string()
                } else {
                    format!("{prefix} {}", sub.get_name())
                };
                let has_kids = sub.get_subcommands().any(|s| s.get_name() != "help");
                out.push((path.clone(), has_kids));
                walk(sub, &path, out);
            }
        }
        let mut out = Vec::new();
        walk(&Cli::command(), "", &mut out);
        out
    }

    #[test]
    fn every_page_parses_and_has_the_required_sections() {
        let mut problems = Vec::new();
        for (stem, md) in PAGES {
            let page = match parse(stem, md) {
                Ok(p) => p,
                Err(e) => {
                    problems.push(e);
                    continue;
                }
            };
            let body = page.body;
            if !body.trim_start().starts_with("# ") {
                problems.push(format!("docs/help/{stem}.md: the page must start with a `# ` heading after the front matter"));
            }
            // Section text between "## X" and the next "## ".
            let mut at = 0;
            for want in REQUIRED_SECTIONS {
                let head = format!("\n## {want}\n");
                match body[at..].find(&head) {
                    None => problems.push(format!("docs/help/{stem}.md: missing the section `## {want}` (sections, in order: {})", REQUIRED_SECTIONS.join(", "))),
                    Some(i) => {
                        let start = at + i + head.len();
                        let end = body[start..].find("\n## ").map_or(body.len(), |e| start + e);
                        if body[start..end].trim().is_empty() {
                            problems.push(format!("docs/help/{stem}.md: the section `## {want}` is empty"));
                        }
                        at = start;
                    }
                }
            }
            // The plain intro between the title and the first section.
            let intro_end = body.find("\n## ").unwrap_or(body.len());
            if body[..intro_end]
                .lines()
                .skip(1)
                .all(|l| l.trim().is_empty())
            {
                problems.push(format!(
                    "docs/help/{stem}.md: write a short plain-words intro under the title"
                ));
            }
        }
        assert!(
            problems.is_empty(),
            "help pages are incomplete:\n  {}",
            problems.join("\n  ")
        );
        assert!(!PAGES.is_empty(), "docs/help has no pages");
    }

    #[test]
    fn page_ids_and_titles_are_unique() {
        let all = pages();
        let ids: BTreeSet<_> = all.iter().map(|p| &p.id).collect();
        let titles: BTreeSet<_> = all.iter().map(|p| &p.title).collect();
        assert_eq!(ids.len(), all.len(), "duplicate page id");
        assert_eq!(titles.len(), all.len(), "duplicate page title");
        assert_eq!(all.len(), PAGES.len(), "a page failed to parse");
    }

    // (a) every CLI subcommand is described by a page
    #[test]
    fn every_cli_subcommand_has_a_help_page() {
        let (cmds, _) = covered();
        let missing: Vec<String> = clap_paths()
            .into_iter()
            .filter(|(_, kids)| !kids)
            .map(|(p, _)| p)
            .filter(|p| !cmds.contains(p))
            .collect();
        assert!(
            missing.is_empty(),
            "CLI subcommands with no help page: {}.\n{HOWTO}",
            missing
                .iter()
                .map(|m| format!("`dji-offload {m}`"))
                .collect::<Vec<_>>()
                .join(", ")
        );
    }

    // (b) every tray menu item is described by a page
    #[test]
    fn every_menu_item_has_a_help_page() {
        let (_, menu) = covered();
        let missing: Vec<&str> = menu_ids::MENU_IDS
            .iter()
            .copied()
            .filter(|id| !menu.contains(*id))
            .collect();
        assert!(
            missing.is_empty(),
            "menu-bar menu items with no help page: {missing:?}.\n{HOWTO}"
        );
    }

    // (c) pages must not point at things that no longer exist
    #[test]
    fn pages_only_name_commands_and_menu_items_that_exist() {
        let paths: BTreeSet<String> = clap_paths().into_iter().map(|(p, _)| p).collect();
        let ids: BTreeSet<&str> = menu_ids::MENU_IDS.iter().copied().collect();
        let mut stale = Vec::new();
        for p in pages() {
            for c in &p.commands {
                if !paths.contains(c) {
                    stale.push(format!(
                        "docs/help/{}.md lists command `{c}`, which no longer exists",
                        p.id
                    ));
                }
            }
            for m in &p.menu {
                if !ids.contains(m.as_str()) {
                    stale.push(format!(
                        "docs/help/{}.md lists menu item `{m}`, which is not in src/menu_ids.rs",
                        p.id
                    ));
                }
            }
        }
        assert!(
            stale.is_empty(),
            "stale help references:\n  {}\nUpdate or remove them in docs/help.",
            stale.join("\n  ")
        );
    }

    #[test]
    fn help_page_text_has_no_links_or_html_and_names_real_commands() {
        let known: BTreeSet<String> = clap_paths()
            .into_iter()
            .map(|(p, _)| p.split(' ').next().unwrap().to_string())
            .collect();
        for p in pages() {
            for bad in ["http://", "https://", "<script", "<img", "</"] {
                assert!(
                    !p.body.contains(bad),
                    "docs/help/{}.md contains {bad}; help pages are plain Markdown with no links or HTML",
                    p.id
                );
            }
            // `dji-offload <word>` in a page must be a real subcommand.
            for line in p.body.lines() {
                let mut rest = line;
                while let Some(i) = rest.find("dji-offload ") {
                    rest = &rest[i + "dji-offload ".len()..];
                    let word: String = rest
                        .chars()
                        .take_while(|c| c.is_ascii_lowercase() || *c == '-')
                        .collect();
                    if word.is_empty() || word.starts_with('-') {
                        continue;
                    }
                    assert!(
                        known.contains(&word),
                        "docs/help/{}.md runs `dji-offload {word}`, which is not a command",
                        p.id
                    );
                }
            }
        }
    }

    #[test]
    fn the_help_window_is_complete_offline_and_escaped() {
        let html = help_page(":root{--bg:#0C0F0A}");
        assert!(
            !html.contains("/*CSS*/")
                && !html.contains("/*BRAND*/")
                && !html.contains("<!--LIST-->")
                && !html.contains("<!--ARTICLES-->")
        );
        for bad in ["http://", "https://", "innerHTML", "<link", "src=\""] {
            let hits: Vec<_> = html
                .lines()
                .filter(|l| l.contains(bad) && !l.contains("www.w3.org"))
                .collect();
            assert!(hits.is_empty(), "help window has {bad}: {hits:?}");
        }
        assert!(html.contains("Content-Security-Policy"));
        for p in pages() {
            assert!(
                html.contains(&format!("id=\"a-{}\"", p.id))
                    && html.contains(&format!("data-id=\"{}\"", p.id))
            );
        }
    }

    #[test]
    fn the_about_window_states_who_what_and_which_licence() {
        let html = about_page(":root{--bg:#0C0F0A}");
        for ph in [
            "/*CSS*/",
            "/*BRAND*/",
            "/*UIJS*/",
            "<!--VERSION-->",
            "<!--LICENCES-->",
        ] {
            assert!(!html.contains(ph), "placeholder {ph} left in the page");
        }
        assert!(html.contains(&format!("Version {}", env!("CARGO_PKG_VERSION"))));
        assert!(
            html.contains("Stormhaven Enterprises LLC")
                && html.contains("Apache License, Version 2.0")
        );
        for bad in ["http://", "https://", "innerHTML"] {
            assert!(
                !html
                    .lines()
                    .any(|l| l.contains(bad) && !l.contains("www.w3.org")),
                "about window has {bad}"
            );
        }
        for (k, url) in LINKS {
            assert!(html.contains(&format!("data-link=\"{k}\"")) && url.starts_with("https://"));
        }
        assert_eq!(
            link_url("project"),
            Some("https://github.com/rafe-walker/dji-offload")
        );
        assert_eq!(link_url("evil"), None);
        // Licence statement matches the repository's LICENSE.
        let lic = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/LICENSE")).unwrap();
        assert!(lic.contains("Apache License") && lic.contains("Version 2.0"));
        assert_eq!(env!("CARGO_PKG_LICENSE"), "Apache-2.0");
    }

    #[test]
    fn version_falls_back_to_unknown() {
        assert_eq!(
            version_line_of("1.2.3", "abc1234"),
            "Version 1.2.3 (build abc1234)"
        );
        assert_eq!(
            version_line_of("1.2.3", ""),
            "Version 1.2.3 (build unknown)"
        );
        assert!(!version_line().contains("(build )"));
    }

    #[test]
    fn every_direct_dependency_has_its_licence_listed() {
        let manifest =
            std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml")).unwrap();
        let v: toml::Value = toml::from_str(&manifest).unwrap();
        let mut deps: BTreeSet<String> = v["dependencies"]
            .as_table()
            .unwrap()
            .keys()
            .cloned()
            .collect();
        if let Some(t) = v.get("target").and_then(|t| t.as_table()) {
            for cfg in t.values() {
                if let Some(d) = cfg.get("dependencies").and_then(|d| d.as_table()) {
                    deps.extend(d.keys().cloned());
                }
            }
        }
        let listed: BTreeSet<&str> = licences::THIRD_PARTY.iter().map(|(n, _)| *n).collect();
        let missing: Vec<&String> = deps
            .iter()
            .filter(|d| !listed.contains(d.as_str()))
            .collect();
        assert!(
            missing.is_empty(),
            "add these dependencies to src/help/licences.rs (check `cargo metadata` for the licence): {missing:?}"
        );
        let stale: Vec<&&str> = listed.iter().filter(|d| !deps.contains(**d)).collect();
        assert!(
            stale.is_empty(),
            "src/help/licences.rs lists dependencies that are gone: {stale:?}"
        );
    }

    #[test]
    fn how_and_topics_work() {
        let t = topics_text();
        assert!(t.contains("offload") && t.contains("dji-offload how"));
        assert!(how_text("offload").unwrap().contains("How to do it"));
        assert!(
            how_text("clear controller logs").is_ok(),
            "spaces and underscores find a topic"
        );
        assert!(how_text("zzz-nothing").is_err());
    }
}
