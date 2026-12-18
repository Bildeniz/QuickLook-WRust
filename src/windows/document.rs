use super::work::{decode_text, read_prefix};
use base64::{Engine, engine::general_purpose::STANDARD};
use std::{
    borrow::Cow,
    path::Path,
    sync::Arc,
    sync::atomic::{AtomicBool, AtomicUsize, Ordering},
};
pub const EXT: &[&str] = &[
    "html",
    "htm",
    "mht",
    "mhtml",
    "url",
    "md",
    "markdown",
    "mdx",
    "mmd",
    "mkd",
    "mdwn",
    "mdown",
    "mdc",
    "qmd",
    "rmd",
    "rmarkdown",
    "apib",
    "mdtxt",
    "mdtext",
    "ipynb",
    "asc",
    "ad",
    "adoc",
    "asciidoc",
    "rst",
    "restructuredtext",
    "mermaid",
];
pub fn matches(path: &Path, ext: &[&str]) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| ext.iter().any(|v| v.eq_ignore_ascii_case(e)))
}
pub enum Page {
    Markdown(String),
    Media(super::media::Player),
    Pdf(std::path::PathBuf),
    Html(String),
}
pub fn escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}
fn notebook(s: &str) -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(s).ok()?;
    let mut text = String::new();
    for cell in v["cells"].as_array()? {
        let source = |v: &serde_json::Value| match v.as_array() {
            Some(a) => a.iter().filter_map(|s| s.as_str()).collect::<String>(),
            None => v.as_str().unwrap_or("").into(),
        };
        let body = source(&cell["source"]);
        if cell["cell_type"] == "markdown" {
            text.push_str(&body)
        } else {
            text.push_str(&format!("<pre><code>{}</code></pre>", escape(&body)));
            for out in cell["outputs"].as_array().into_iter().flatten() {
                let v = out.get("text").unwrap_or(&out["data"]["text/plain"]);
                text.push_str(&format!("<pre>{}</pre>", escape(&source(v))));
            }
        }
        text.push_str("\n\n");
    }
    Some(text)
}
fn markdown(input: &str) -> String {
    use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd, html};
    let mut html = String::new();
    let mut toc = String::new();
    let mut heading = false;
    let mut i = 0;
    let mut body = input;
    if let Some(rest) = body.strip_prefix("---\n")
        && let Some((meta, rest)) = rest.split_once("\n---\n")
    {
        html.push_str(&format!(
            "<details><summary>Front matter</summary><pre>{}</pre></details>",
            escape(meta)
        ));
        body = rest;
    }
    let events = Parser::new_ext(
        body,
        Options::ENABLE_TABLES
            | Options::ENABLE_FOOTNOTES
            | Options::ENABLE_STRIKETHROUGH
            | Options::ENABLE_TASKLISTS,
    )
    .map(|e| match e {
        Event::Start(Tag::Heading { level, .. }) => {
            heading = true;
            i += 1;
            toc.push_str(&format!("<a href=\"#part{i}\">"));
            Event::Html(format!("<{level} id=\"part{i}\">").into())
        }
        Event::End(TagEnd::Heading(_)) => {
            heading = false;
            toc.push_str("</a><br>");
            e
        }
        Event::Text(ref t) | Event::Code(ref t) if heading => {
            toc.push_str(&escape(t));
            e
        }
        _ => e,
    });
    html::push_html(&mut html, events);
    if i > 0 {
        format!("<details><summary>Contents</summary>{toc}</details>{html}")
    } else {
        html
    }
}
fn asset(dir: &Path, v: &str, budget: &AtomicUsize, cancel: &AtomicBool) -> Option<String> {
    if v.contains([':', '\\', '%'])
        || !Path::new(v)
            .components()
            .all(|c| matches!(c, std::path::Component::Normal(_)))
        || !matches(Path::new(v), &["png", "jpg", "jpeg", "gif", "webp"])
        || budget.load(Ordering::Relaxed) == 0
    {
        return None;
    }
    let path = dir.join(v).canonicalize().ok()?;
    if !path.starts_with(dir) || !path.is_file() {
        return None;
    }
    let len = path.metadata().ok()?.len();
    if len > 512000 {
        return None;
    }
    #[allow(deprecated)] // Rust 1.88
    budget
        .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |b| {
            b.checked_sub(len as usize + 256)
        })
        .ok()?;
    let bytes = read_prefix(&path, len, cancel).ok()?;
    raster(&bytes)
}
fn raster(bytes: &[u8]) -> Option<String> {
    let mime = match image::guess_format(bytes).ok()? {
        image::ImageFormat::Png => "png",
        image::ImageFormat::Jpeg => "jpeg",
        image::ImageFormat::Gif => "gif",
        image::ImageFormat::WebP => "webp",
        _ => return None,
    };
    Some(format!(
        "data:image/{mime};base64,{}",
        STANDARD.encode(bytes)
    ))
}
type Assets = std::collections::HashMap<String, String>;
#[cfg(test)]
fn clean(raw: &str, path: &Path, cancel: Arc<AtomicBool>) -> String {
    sanitize(raw, path, cancel, Assets::new())
}
fn sanitize(raw: &str, path: &Path, cancel: Arc<AtomicBool>, assets: Assets) -> String {
    let dir = path.parent().and_then(|p| p.canonicalize().ok());
    let budget = AtomicUsize::new(650000);
    let mut b = ammonia::Builder::default();
    b.add_tags(["details", "summary"])
        .add_generic_attributes(["id"])
        .url_schemes(["http", "https", "cid"].into_iter().collect())
        .attribute_filter(move |tag, attr, value| {
            if tag == "img" && attr == "src" {
                if let Some(image) = assets.get(value) {
                    #[allow(deprecated)]
                    budget
                        .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |b| {
                            b.checked_sub(image.len())
                        })
                        .ok()?;
                    return Some(Cow::Owned(image.clone()));
                }
                return asset(dir.as_ref()?, value, &budget, &cancel).map(Cow::Owned);
            }
            if attr == "href"
                && !value.starts_with('#')
                && !url::Url::parse(value).is_ok_and(|u| matches!(u.scheme(), "https" | "http"))
            {
                return None;
            }
            Some(Cow::Borrowed(value))
        });
    let html = b.clean(raw);
    format!(
        r#"<!doctype html><meta charset="utf-8"><meta http-equiv="Content-Security-Policy" content="default-src 'none'; img-src data:; style-src 'unsafe-inline'; base-uri 'none'; form-action 'none'"><style>:root{{color-scheme:light dark;font:16px/1.6 'Segoe UI'}}body{{margin:24px auto;max-width:860px;padding:0 24px;overflow-wrap:anywhere}}img{{max-width:100%}}pre,details,blockquote{{background:#8882;padding:12px;border-radius:6px;overflow:auto}}table{{border-collapse:collapse}}th,td{{padding:5px 12px;border:1px solid #8888}}summary{{cursor:pointer}}a{{color:#448ddd}}</style>{html}"#
    )
}
pub fn load(
    path: &Path,
    len: u64,
    cancel: &Arc<AtomicBool>,
    fast: bool,
) -> Result<Page, &'static str> {
    let fail = "Cannot display this document. Reopen as Text to inspect the source.";
    if len > 1024 * 1024 {
        return Err("Document exceeds 1 MiB. Reopen as Text for a partial preview.");
    }
    let data = read_prefix(path, len, cancel).map_err(|_| fail)?;
    if cancel.load(Ordering::Relaxed) {
        return Err(fail);
    }
    let mut assets = Assets::new();
    let raw = if matches(path, &["mht", "mhtml"]) {
        use mail_parser::MimeHeaders;
        let message = mail_parser::MessageParser::default()
            .parse(&data)
            .ok_or(fail)?;
        for part in message.attachments().take(64) {
            if let Some(src) = raster(part.contents()) {
                if let Some(cid) = part.content_id() {
                    assets.insert(format!("cid:{cid}"), src.clone());
                }
                if let Some(url) = part.content_location() {
                    assets.insert(url.into(), src);
                }
            }
        }
        message.body_html(0).map(|s| s.into_owned()).ok_or(fail)?
    } else {
        let s = decode_text(&data, false).ok_or(fail)?.replace("\r\n", "\n");
        if matches(path, &["html", "htm"]) {
            s
        } else if matches(path, &["url"]) {
            let u = s
                .lines()
                .find_map(|l| l.strip_prefix("URL="))
                .and_then(|v| url::Url::parse(v).ok())
                .filter(|u| matches!(u.scheme(), "http" | "https"))
                .ok_or(fail)?;
            format!(
                "<h2>Internet shortcut</h2><a href=\"{0}\">{0}</a>",
                escape(u.as_str())
            )
        } else if matches(path, &["ipynb"]) {
            markdown(&notebook(&s).ok_or(fail)?)
        } else if matches(
            path,
            &["adoc", "asc", "asciidoc", "ad", "rst", "restructuredtext"],
        ) {
            markdown(&outline(&s, matches(path, &["rst", "restructuredtext"])))
        } else if matches(path, &["mermaid"]) || matches(path, &["mmd"]) && diagram_source(&s) {
            return Ok(Page::Html(diagram(&s)));
        } else {
            if fast && let Some(rtf) = super::preview::simple_markdown(&s) {
                return Ok(Page::Markdown(rtf));
            }
            markdown(&s)
        }
    };
    if raw.len() > 1900000 || cancel.load(Ordering::Relaxed) {
        return Err(fail);
    }
    let html = sanitize(&raw, path, cancel.clone(), assets);
    if html.len() > 1900000 {
        return Err(fail);
    }
    Ok(Page::Html(html))
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn offline() {
        let h = clean(
            "<script>bad()</script><a href='javascript:bad'>link</a><img src='https://example.org/a'><img src='../secret.jpg'><p onclick='bad()'>good",
            Path::new("a.html"),
            Arc::new(AtomicBool::new(false)),
        );
        assert!(!h.contains("bad") && !h.contains("secret") && !h.contains("example.org"));
        assert!(h.contains("good"));
    }
    #[test]
    fn markup() {
        let h = markdown("---\nx: 1\n---\n# Title\n\n~~~rust\nabc\n~~~\n");
        for t in ["Front matter", "#part1", "<pre>", "abc", "Title"] {
            assert!(h.contains(t))
        }
    }
    #[test]
    fn static_notebook() {
        assert!(notebook(r#"{"cells":[{"cell_type":"code","source":["<script>"],"outputs":[{"text":["OK"]}]}]}"#).unwrap().contains("&lt;script&gt;"));
        assert!(notebook("{}").is_none());
    }
}

#[test]
fn embedded_local_asset() {
    let path = std::env::temp_dir().join(format!("rusty-image-{}.png", std::process::id()));
    let mut file = std::fs::File::create_new(&path).unwrap();
    std::io::Write::write_all(&mut file, b"\x89PNG\r\n\x1a\n").unwrap();
    drop(file);
    let html = clean(
        &format!(
            "<img src='{}'>",
            path.file_name().unwrap().to_str().unwrap()
        ),
        &path,
        Arc::new(AtomicBool::new(false)),
    );
    std::fs::remove_file(path).unwrap();
    assert!(html.contains("data:image/png;base64,"));
}

/// Common headings, images and code blocks. No external directives execute.
fn outline(input: &str, rst: bool) -> String {
    use std::fmt::Write;
    let mut out = String::new();
    let mut lines = input.lines().peekable();
    let mut fence = false;
    while let Some(line) = lines.next() {
        if !rst && line == "----" {
            fence = !fence;
            out.push_str("\n~~~\n");
            continue;
        }
        if rst {
            if let Some(next) = lines.peek()
                && let Some(c) = next.chars().next()
                && "=-~^".contains(c)
                && next.len() >= 3
                && next.chars().all(|v| v == c)
                && !line.trim().is_empty()
            {
                let _ = writeln!(
                    out,
                    "{} {line}",
                    match c {
                        '=' => "#",
                        '-' => "##",
                        '~' => "###",
                        _ => "####",
                    }
                );
                lines.next();
                continue;
            }
            if let Some(lang) = line.strip_prefix(".. code-block::") {
                let _ = writeln!(out, "\n~~~{}", lang.trim());
                while let Some(v) = lines.next_if(|l| l.trim().is_empty() || l.starts_with(' ')) {
                    let _ = writeln!(out, "{}", v.strip_prefix("   ").unwrap_or(v));
                }
                out.push_str("~~~\n");
                continue;
            }
            if let Some(img) = line.strip_prefix(".. image:: ") {
                let _ = writeln!(out, "![]({img})");
                continue;
            }
        } else if !fence {
            if let Some((prefix, title)) = line.split_once(' ')
                && (1..=6).contains(&prefix.len())
                && prefix.bytes().all(|v| v == b'=')
            {
                let _ = writeln!(out, "{} {title}", "#".repeat(prefix.len()));
                continue;
            }
            if let Some(rest) = line.strip_prefix("image::")
                && let Some((src, _)) = rest.split_once('[')
            {
                let _ = writeln!(out, "![]({src})");
                continue;
            }
            if line.starts_with("[source,") && line.ends_with(']') {
                continue;
            }
        }
        let _ = writeln!(out, "{line}");
    }
    out
}
fn diagram_source(input: &str) -> bool {
    input
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty() && !l.starts_with("%%"))
        .is_some_and(|l| {
            [
                "graph ",
                "flowchart ",
                "sequenceDiagram",
                "classDiagram",
                "stateDiagram",
                "erDiagram",
                "gantt",
                "pie ",
                "mindmap",
                "journey",
                "gitGraph",
                "timeline",
                "quadrantChart",
            ]
            .iter()
            .any(|prefix| l.starts_with(prefix))
        })
}
fn diagram(s: &str) -> String {
    // Generated SVG is an image, never an active HTML document.
    let body = if s.len() <= 8192
        && s.lines().count() <= 128
        && s.matches('>').count() <= 200
        && let Ok(Ok(svg)) = std::panic::catch_unwind(|| mermaid_rs_renderer::render(s))
        && svg.len() <= 1024 * 1024
    {
        format!(
            "<img alt=\"Diagram\" style=\"max-width:100%\" src=\"data:image/svg+xml;base64,{}\">",
            STANDARD.encode(svg)
        )
    } else {
        format!(
            "<p>Diagram unavailable. Showing source.</p><pre>{}</pre>",
            escape(s)
        )
    };
    format!(
        "<!doctype html><meta charset=utf-8><meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'; img-src data:; style-src 'unsafe-inline'\">{body}"
    )
}
#[test]
fn document_dialects() {
    assert!(outline("== Notes\n----\nx\n----", false).contains("## Notes"));
    assert!(
        outline("Notes\n=====\n.. code-block:: rust\n   fn demo()", true)
            .contains("# Notes\n\n~~~rust")
    );
    assert!(!diagram_source("# Title"));
    let source = "flowchart LR\n A --> B";
    assert!(diagram_source(source));
    assert!(diagram(source).contains("data:image/svg+xml"));
}
