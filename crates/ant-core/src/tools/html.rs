//! A small HTML-to-text converter for `web_fetch`: keeps headings, lists,
//! links and code blocks readable as Markdown-ish text and drops scripts,
//! styles and markup. It is forgiving rather than spec-complete.

const SKIP: &[&str] = &["script", "style", "noscript", "svg", "template", "iframe", "head"];
const BLOCK: &[&str] = &[
    "p", "div", "section", "article", "main", "header", "footer", "nav", "aside", "ul", "ol",
    "table", "tr", "blockquote", "form", "figure", "figcaption", "dl", "dt", "dd", "details",
    "summary", "body", "html",
];

/// The page `<title>`, if any.
pub(crate) fn title(html: &str) -> Option<String> {
    let lower = html.to_ascii_lowercase();
    let start = lower.find("<title")?;
    let open_end = start + lower[start..].find('>')? + 1;
    let close = open_end + lower[open_end..].find("</title")?;
    let t = collapse_ws(&decode_entities(&html[open_end..close]));
    (!t.is_empty()).then_some(t)
}

pub(crate) fn to_text(html: &str) -> String {
    let mut out = String::with_capacity(html.len() / 3);
    let mut skip_depth: Option<String> = None;
    let mut pre = 0usize;
    let mut links: Vec<Option<String>> = Vec::new();
    let mut text = String::new();
    let mut rest = html;

    while !rest.is_empty() {
        let Some(lt) = rest.find('<') else {
            if skip_depth.is_none() {
                text.push_str(rest);
            }
            break;
        };
        if skip_depth.is_none() {
            text.push_str(&rest[..lt]);
        }
        rest = &rest[lt..];

        if let Some(after) = rest.strip_prefix("<!--") {
            rest = after.find("-->").map_or("", |i| &after[i + 3..]);
            continue;
        }
        let Some(gt) = rest.find('>') else {
            if skip_depth.is_none() {
                text.push_str(rest); // a stray `<`
            }
            break;
        };
        let tag = &rest[1..gt];
        rest = &rest[gt + 1..];
        let closing = tag.starts_with('/');
        let body = tag.trim_start_matches('/');
        let name: String = body
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric())
            .collect::<String>()
            .to_ascii_lowercase();
        if name.is_empty() {
            continue; // <!doctype>, <?xml?> and similar
        }

        if let Some(skipping) = &skip_depth {
            if closing && name == *skipping {
                skip_depth = None;
            }
            continue;
        }
        if !closing && SKIP.contains(&name.as_str()) && !body.ends_with('/') {
            flush(&mut out, &mut text, pre > 0);
            skip_depth = Some(name);
            continue;
        }

        flush(&mut out, &mut text, pre > 0);
        match (name.as_str(), closing) {
            ("br", _) => out.push('\n'),
            ("hr", _) => out.push_str("\n---\n"),
            (h, false) if is_heading(h) => {
                let level = h[1..].parse::<usize>().unwrap_or(1);
                newline(&mut out, 2);
                out.push_str(&"#".repeat(level));
                out.push(' ');
            }
            (h, true) if is_heading(h) => newline(&mut out, 2),
            ("li", false) => {
                newline(&mut out, 1);
                out.push_str("- ");
            }
            ("pre", false) => {
                newline(&mut out, 2);
                out.push_str("```\n");
                pre += 1;
            }
            ("pre", true) => {
                pre = pre.saturating_sub(1);
                newline(&mut out, 1);
                out.push_str("```\n");
            }
            ("code", _) if pre == 0 => out.push('`'),
            ("td" | "th", false) => out.push_str(" | "),
            ("a", false) => {
                let href = attr(body, "href").filter(|h| {
                    !h.is_empty() && !h.starts_with('#') && !h.starts_with("javascript:")
                });
                if href.is_some() {
                    out.push('[');
                }
                links.push(href);
            }
            ("a", true) => {
                if let Some(Some(href)) = links.pop() {
                    out.push_str(&format!("]({href})"));
                }
            }
            (b, _) if BLOCK.contains(&b) => newline(&mut out, 2),
            _ => {}
        }
    }
    flush(&mut out, &mut text, pre > 0);
    tidy(&out)
}

fn is_heading(name: &str) -> bool {
    name.len() == 2 && name.starts_with('h') && name.as_bytes()[1].is_ascii_digit()
}

/// Appends pending text: whitespace is collapsed outside `<pre>`.
fn flush(out: &mut String, text: &mut String, in_pre: bool) {
    if text.is_empty() {
        return;
    }
    let decoded = decode_entities(text);
    if in_pre {
        out.push_str(&decoded);
    } else {
        let collapsed = collapse_ws(&decoded);
        if !collapsed.is_empty() {
            let space_before = decoded.starts_with(char::is_whitespace);
            if space_before && !out.ends_with([' ', '\n', '[', '(']) && !out.is_empty() {
                out.push(' ');
            }
            out.push_str(&collapsed);
            if decoded.ends_with(char::is_whitespace) {
                out.push(' ');
            }
        }
    }
    text.clear();
}

/// Ensures `out` ends with at least `n` newlines (none at the very start).
fn newline(out: &mut String, n: usize) {
    while out.ends_with(' ') {
        out.pop();
    }
    if out.is_empty() {
        return;
    }
    let have = out.chars().rev().take_while(|&c| c == '\n').count();
    for _ in have..n {
        out.push('\n');
    }
}

fn collapse_ws(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Trims trailing spaces per line and squeezes blank lines.
fn tidy(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut blank = 0;
    for line in s.lines() {
        let line = line.trim_end();
        if line.trim().is_empty() {
            blank += 1;
            if blank > 1 {
                continue;
            }
        } else {
            blank = 0;
        }
        out.push_str(line);
        out.push('\n');
    }
    out.trim().to_owned()
}

/// Value of an attribute in a start tag's text (`a href="x" class=y`).
fn attr(tag: &str, name: &str) -> Option<String> {
    let lower = tag.to_ascii_lowercase();
    let mut from = 0;
    while let Some(i) = lower[from..].find(name) {
        let at = from + i;
        from = at + name.len();
        let before_ok = at == 0 || lower.as_bytes()[at - 1].is_ascii_whitespace();
        let rest = lower[from..].trim_start();
        if !before_ok || !rest.starts_with('=') {
            continue;
        }
        let value_start = tag.len() - rest.len() + 1;
        let raw = tag[value_start..].trim_start();
        let value = match raw.chars().next() {
            Some(q @ ('"' | '\'')) => raw[1..].split(q).next().unwrap_or(""),
            _ => raw.split(|c: char| c.is_whitespace() || c == '>').next().unwrap_or(""),
        };
        return Some(decode_entities(value));
    }
    None
}

pub(crate) fn decode_entities(s: &str) -> String {
    if !s.contains('&') {
        return s.to_owned();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        rest = &rest[amp..];
        let end = rest[..rest.len().min(12)].find(';');
        let decoded = end.and_then(|e| entity(&rest[1..e]).map(|c| (c, e)));
        match decoded {
            Some((c, e)) => {
                out.push(c);
                rest = &rest[e + 1..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

fn entity(name: &str) -> Option<char> {
    if let Some(num) = name.strip_prefix('#') {
        let code = match num.strip_prefix(['x', 'X']) {
            Some(hex) => u32::from_str_radix(hex, 16).ok()?,
            None => num.parse().ok()?,
        };
        return char::from_u32(code);
    }
    Some(match name {
        "amp" => '&',
        "lt" => '<',
        "gt" => '>',
        "quot" => '"',
        "apos" => '\'',
        "nbsp" => ' ',
        "ndash" => '–',
        "mdash" => '—',
        "hellip" => '…',
        "copy" => '©',
        "rsquo" => '\u{2019}',
        "lsquo" => '\u{2018}',
        "rdquo" => '\u{201d}',
        "ldquo" => '\u{201c}',
        "middot" => '·',
        "times" => '×',
        "rarr" => '→',
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_a_typical_page() {
        let html = r#"<!DOCTYPE html><html><head><title>Docs &amp; Guide</title>
            <style>body{color:red}</style><script>var x = "<p>no</p>";</script></head>
            <body><nav><a href="/">Home</a></nav>
            <h1>Getting   started</h1>
            <p>Install with <code>cargo add foo</code>. See <a href="https://x.dev/a?b=1&amp;c=2">the API</a>.</p>
            <ul><li>one</li><li>two &lt;3</li></ul>
            <pre>fn main() {
    println!("hi");
}</pre>
            <!-- hidden <b>comment</b> -->
            <table><tr><th>k</th><th>v</th></tr></table>
            <a href="javascript:void(0)">js</a> &#x41;&#66;&nbsp;end</body></html>"#;
        assert_eq!(title(html).as_deref(), Some("Docs & Guide"));
        let t = to_text(html);
        assert!(!t.contains("color:red") && !t.contains("var x") && !t.contains("comment"), "{t}");
        assert!(t.contains("# Getting started"), "{t}");
        assert!(t.contains("Install with `cargo add foo`. See [the API](https://x.dev/a?b=1&c=2)."), "{t}");
        assert!(t.contains("- one\n- two <3"), "{t}");
        assert!(t.contains("```\nfn main() {\n    println!(\"hi\");\n}\n```"), "{t}");
        assert!(t.contains("[Home](/)"), "{t}");
        assert!(t.contains("js AB end"), "{t}");
        assert!(!t.contains("\n\n\n"));
    }

    #[test]
    fn survives_broken_markup() {
        assert_eq!(to_text("a < b and <unclosed"), "a < b and <unclosed");
        assert_eq!(to_text("<p>x<script>never closed"), "x");
        assert_eq!(decode_entities("&bogus; & &#99999999;"), "&bogus; & &#99999999;");
    }
}
