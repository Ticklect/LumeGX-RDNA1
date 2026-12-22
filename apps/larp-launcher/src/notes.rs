//! A release's notes as GitHub has them (Markdown), made into lines the window can show: headings,
//! list items and paragraphs, with their bold, code and links.

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum Kind {
    Head,
    /// A list item: its mark ("•", "1.") is in the text's place on the left, `depth` levels in.
    Item { depth: u8, number: Option<u32> },
    Text,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Bit<'a> {
    Text(&'a str),
    Bold(&'a str),
    Code(&'a str),
    Link(&'a str, &'a str),
}

/// The part in the player's language: our notes have a "## Português" and a "## English" one, under
/// a title and links between them. Notes with no such parts are shown whole.
pub fn part(body: &str, portuguese: bool) -> &str {
    let (pt, en) = (heading(body, "## Portugu"), heading(body, "## English"));
    let part = match (portuguese, pt, en) {
        (true, Some((_, from)), Some((end, _))) if from <= end => &body[from..end],
        (true, Some((_, from)), _) => &body[from..],
        (true, None, Some((end, _))) => &body[..end],
        (false, Some((start, _)), Some((_, from))) if from <= start => &body[from..start],
        (false, _, Some((_, from))) => &body[from..],
        _ => body,
    };
    if part.trim().is_empty() { body } else { part }
}

/// Where the line that starts with `with` starts, and where the one after it does.
fn heading(body: &str, with: &str) -> Option<(usize, usize)> {
    let start = if body.starts_with(with) { 0 } else { body.find(&format!("\n{with}"))? + 1 };
    Some((start, body[start..].find('\n').map_or(body.len(), |n| start + n + 1)))
}

pub fn lines(body: &str) -> Vec<(Kind, &str)> {
    let mut code = false;
    body.lines()
        .filter_map(|raw| {
            let line = raw.trim();
            if line.starts_with("```") {
                code = !code;
                return None;
            }
            if line.is_empty() || line.starts_with("<!--") || line.starts_with("![") {
                return None;
            }
            if code {
                return Some((Kind::Text, line));
            }
            if line.len() >= 3 && ["-", "*", "_"].iter().any(|c| line.replace(c, "").trim().is_empty()) {
                return None;
            }
            let head = line.trim_start_matches('#');
            if head.len() < line.len() && head.starts_with(' ') {
                return Some((Kind::Head, head.trim()));
            }
            let depth = ((raw.len() - raw.trim_start().len()) / 2).min(3) as u8;
            if let Some(item) = ["- ", "* ", "+ "].iter().find_map(|m| line.strip_prefix(m)) {
                return Some((Kind::Item { depth, number: None }, item.trim()));
            }
            if let Some((n, item)) = line.split_once(". ")
                && n.len() <= 3
                && let Ok(n) = n.parse()
            {
                return Some((Kind::Item { depth, number: Some(n) }, item.trim()));
            }
            Some((Kind::Text, line.trim_start_matches('>').trim()))
        })
        .collect()
}

pub fn bits(line: &str) -> Vec<Bit<'_>> {
    let mut out = Vec::new();
    let (mut from, mut at) = (0, 0);
    while let Some(c) = line[at..].chars().next() {
        let rest = &line[at..];
        let found = if let Some(r) = rest.strip_prefix("**") {
            r.find("**").filter(|&n| n > 0).map(|n| {
                // A link in bold (a credit): the link.
                match bits(&r[..n]).as_slice() {
                    [Bit::Link(t, u)] => (Bit::Link(t, u), n + 4),
                    _ => (Bit::Bold(&r[..n]), n + 4),
                }
            })
        } else if let Some(r) = rest.strip_prefix('`') {
            r.find('`').filter(|&n| n > 0).map(|n| (Bit::Code(&r[..n]), n + 2))
        } else if let Some(r) = rest.strip_prefix('[') {
            r.find("](").and_then(|n| {
                let url = &r[n + 2..];
                url.find(')').map(|m| {
                    let url = &url[..m];
                    // A link within the page itself leads nowhere here.
                    (if url.starts_with("https://") { Bit::Link(&r[..n], url) } else { Bit::Text(&r[..n]) }, n + m + 4)
                })
            })
        } else {
            None
        };
        match found {
            Some((bit, len)) => {
                if from < at {
                    out.push(Bit::Text(&line[from..at]));
                }
                out.push(bit);
                at += len;
                from = at;
            }
            None => at += c.len_utf8(),
        }
    }
    if from < line.len() {
        out.push(Bit::Text(&line[from..]));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const BODY: &str = "# LumeGX\n\n[Português](#português) · [English](#english)\n\n## Português (Brasil)\n\nOlá.\n\n## English\n\nHello.\n";

    #[test]
    fn each_language_reads_its_own_part() {
        assert_eq!(part(BODY, true).trim(), "Olá.");
        assert_eq!(part(BODY, false).trim(), "Hello.");
        assert_eq!(part("- fixes\n", true), "- fixes\n");
        assert_eq!(part("Olá\n## English\nHi", true).trim(), "Olá");
        assert_eq!(part("## English\r\nHi\r\n## Português\r\nOi", false).trim(), "Hi");
    }

    #[test]
    fn lines_have_their_kind_and_no_marks() {
        let got = lines("### New\n---\n- one\n  - two\n12. three\n<!-- x -->\ntext 1.0. more\n```\nx = 1\n```\n#131 is fixed");
        let item = |depth, number| Kind::Item { depth, number };
        assert_eq!(
            got,
            [(Kind::Head, "New"), (item(0, None), "one"), (item(1, None), "two"), (item(0, Some(12)), "three"), (Kind::Text, "text 1.0. more"), (Kind::Text, "x = 1"), (Kind::Text, "#131 is fixed")]
        );
    }

    #[test]
    fn bold_code_and_links_are_told_apart_and_broken_ones_stay_text() {
        use Bit::*;
        assert_eq!(
            bits("**Já.** use `a=1` em [docs](https://x.y/z), [aqui](#a)"),
            [Bold("Já."), Text(" use "), Code("a=1"), Text(" em "), Link("docs", "https://x.y/z"), Text(", "), Text("aqui")]
        );
        assert_eq!(bits("**[a](https://b)**"), [Link("a", "https://b")]);
        assert_eq!(bits("2 ** 3 [x] ` é"), [Text("2 ** 3 [x] ` é")]);
        assert_eq!(bits("[x](file:///c:/a.exe)"), [Text("x")]);
        assert!(bits("").is_empty());
    }
}
