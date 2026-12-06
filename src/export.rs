use crate::highlight::CodeHighlighter;
use crate::io::{atomic_write, path_to_file_uri};
use crate::theme::{color_to_css, ThemePalette};
use pulldown_cmark::{html, CodeBlockKind, Event, Options, Parser, Tag, TagEnd};
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};
use syntect::html::highlighted_html_for_string;

static EXPORT_NONCE: AtomicU64 = AtomicU64::new(0);

pub enum ExportTheme {
    PrintPaper,
    CurrentTheme,
}

/// Converts Markdown to a strictly sanitized, self-contained HTML5 document
/// with syntax-highlighted code blocks and offline-safe image/style sanitization.
pub fn markdown_to_safe_html(
    markdown: &str,
    title: &str,
    highlighter: &CodeHighlighter,
    palette: &ThemePalette,
    mode: ExportTheme,
) -> String {
    markdown_to_safe_html_with_base(markdown, title, None, highlighter, palette, mode)
}

fn markdown_to_safe_html_with_base(
    markdown: &str,
    title: &str,
    base_href: Option<&str>,
    highlighter: &CodeHighlighter,
    palette: &ThemePalette,
    mode: ExportTheme,
) -> String {
    let mut options = Options::empty();
    options.insert(Options::ENABLE_TABLES);
    options.insert(Options::ENABLE_STRIKETHROUGH);
    options.insert(Options::ENABLE_TASKLISTS);

    let use_dark_syntax = matches!(mode, ExportTheme::CurrentTheme) && palette.is_dark;
    let syn_theme = &highlighter.theme_set.themes[highlighter.theme_name(use_dark_syntax)];

    let nonce = format!(
        "{}-{}",
        std::process::id(),
        EXPORT_NONCE.fetch_add(1, Ordering::Relaxed)
    );
    let mut trusted_code_blocks: Vec<(String, String)> = Vec::new();

    // Render fenced code blocks with syntect into a side table and insert opaque placeholders
    // so `ammonia` can strip all user `style` attributes without mangling syntect output.
    let parser = Parser::new_ext(markdown, options);
    let mut events: Vec<Event<'_>> = Vec::new();
    let mut in_code: Option<(String, String)> = None;

    for ev in parser {
        match ev {
            Event::Start(Tag::CodeBlock(kind)) => {
                let lang = match kind {
                    CodeBlockKind::Fenced(info) => {
                        info.split_whitespace().next().unwrap_or("").to_string()
                    }
                    CodeBlockKind::Indented => String::new(),
                };
                in_code = Some((lang, String::new()));
            }
            Event::End(TagEnd::CodeBlock) => {
                if let Some((lang, code)) = in_code.take() {
                    let syntax = if lang.is_empty() {
                        highlighter.syntax_set.find_syntax_plain_text()
                    } else {
                        highlighter
                            .syntax_set
                            .find_syntax_by_token(&lang)
                            .or_else(|| highlighter.syntax_set.find_syntax_by_extension(&lang))
                            .unwrap_or_else(|| highlighter.syntax_set.find_syntax_plain_text())
                    };
                    let rendered = highlighted_html_for_string(
                        &code,
                        &highlighter.syntax_set,
                        syntax,
                        syn_theme,
                    )
                    .unwrap_or_else(|_| {
                        format!("<pre><code>{}</code></pre>", html_escape(&code))
                    });
                    let idx = trusted_code_blocks.len();
                    let token = format!("VELLUMTRUSTEDCODE{nonce}IDX{idx}END");
                    trusted_code_blocks.push((token.clone(), rendered));
                    events.push(Event::Html(format!("<p>{token}</p>\n").into()));
                }
            }
            Event::Text(t) if in_code.is_some() => {
                if let Some((_, buf)) = &mut in_code {
                    buf.push_str(&t);
                }
            }
            other => events.push(other),
        }
    }

    let mut raw_html = String::new();
    html::push_html(&mut raw_html, events.into_iter());

    // Strict XSS + offline sanitization via ammonia:
    // - No `style` attributes allowed anywhere (blocks CSS `url(https://...)` / `url(file://...)`
    //   exfiltration in WeasyPrint, which ignores HTML CSP meta tags).
    // - `<img src>` restricted to safe relative local paths only (blocks http/https/file/data/..).
    let mut sanitizer = ammonia::Builder::default();
    sanitizer.add_tags(["input"]);
    let mut tag_attrs: HashMap<&str, HashSet<&str>> = HashMap::new();
    tag_attrs.insert("input", HashSet::from(["type", "disabled", "checked"]));
    tag_attrs.insert("code", HashSet::from(["class"]));
    for (tag, attrs) in tag_attrs {
        sanitizer.add_tag_attributes(tag, attrs);
    }
    sanitizer.url_schemes(HashSet::from(["http", "https", "mailto"]));
    sanitizer.attribute_filter(|element, attribute, value| {
        if element == "img" && attribute == "src" {
            if is_safe_offline_img_src(value) {
                Some(Cow::Borrowed(value))
            } else {
                None
            }
        } else {
            Some(Cow::Borrowed(value))
        }
    });
    let mut safe_body = sanitizer.clean(&raw_html).to_string();

    for (token, rendered) in trusted_code_blocks {
        let wrapped = format!("<p>{token}</p>");
        if safe_body.contains(&wrapped) {
            safe_body = safe_body.replacen(&wrapped, &rendered, 1);
        } else {
            safe_body = safe_body.replacen(&token, &rendered, 1);
        }
    }

    let css = build_css(palette, mode);
    let escaped_title = html_escape(title);
    let base_tag = base_href
        .map(|href| format!("<base href=\"{}\">\n", html_escape(href)))
        .unwrap_or_default();

    format!(
        r#"<!DOCTYPE html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<meta http-equiv="Content-Security-Policy" content="default-src 'none'; img-src 'self' data:; style-src 'unsafe-inline';">
{base_tag}<title>{escaped_title}</title>
<style>
{css}
</style>
</head>
<body>
<main class="document">
{safe_body}
</main>
</body>
</html>
"#
    )
}

/// Permits only clean relative local image paths for offline HTML/PDF exports.
/// Rejects remote URLs, protocol-relative URLs, `file://`, `data:`, absolute paths,
/// and parent-directory traversal (`..`).
fn is_safe_offline_img_src(src: &str) -> bool {
    let trimmed = src.trim();
    if trimmed.is_empty() || trimmed.starts_with('/') || trimmed.starts_with('\\') {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("http:")
        || lower.starts_with("https:")
        || lower.starts_with("file:")
        || lower.starts_with("ftp:")
        || lower.starts_with("data:")
        || lower.starts_with("javascript:")
        || lower.contains("://")
    {
        return false;
    }
    for segment in trimmed.split(['/', '\\']) {
        if segment == ".." {
            return false;
        }
    }
    true
}

pub fn export_html_file(
    target: &Path,
    markdown: &str,
    title: &str,
    highlighter: &CodeHighlighter,
    palette: &ThemePalette,
) -> Result<(), String> {
    let html = markdown_to_safe_html(
        markdown,
        title,
        highlighter,
        palette,
        ExportTheme::CurrentTheme,
    );
    atomic_write(target, &html)?;
    Ok(())
}

pub fn export_pdf_file(
    target: &Path,
    markdown: &str,
    title: &str,
    base_dir: Option<&Path>,
    highlighter: &CodeHighlighter,
    palette: &ThemePalette,
) -> Result<(), String> {
    let base_href = base_dir.and_then(|dir| {
        let abs = fs::canonicalize(dir).ok()?;
        let mut uri = path_to_file_uri(&abs);
        if !uri.ends_with('/') {
            uri.push('/');
        }
        Some(uri)
    });

    let html = markdown_to_safe_html_with_base(
        markdown,
        title,
        base_href.as_deref(),
        highlighter,
        palette,
        ExportTheme::PrintPaper,
    );

    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let pid = std::process::id();
    let seq = EXPORT_NONCE.fetch_add(1, Ordering::Relaxed);
    let tmp_root = dirs::runtime_dir().unwrap_or_else(std::env::temp_dir);
    let tmp_dir = tmp_root.join(format!("vellum-export-{pid}-{nanos}-{seq}"));
    fs::create_dir_all(&tmp_dir)
        .map_err(|e| format!("Failed creating private export dir: {e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&tmp_dir, fs::Permissions::from_mode(0o700));
    }
    let tmp_html = tmp_dir.join("document.html");
    atomic_write(&tmp_html, &html)?;

    // Prefer WeasyPrint (fast, crisp print CSS, offline local base URL).
    let weasy_res = run_weasyprint(&tmp_html, target, base_dir);
    let final_res = match weasy_res {
        Ok(()) => Ok(()),
        Err(weasy_err) => match run_chromium_pdf(&tmp_html, target) {
            Ok(()) => Ok(()),
            Err(chrome_err) => Err(format!(
                "PDF export failed.\nWeasyPrint: {weasy_err}\nChromium fallback: {chrome_err}"
            )),
        },
    };

    let _ = fs::remove_dir_all(&tmp_dir);
    final_res
}

fn run_weasyprint(html_path: &Path, pdf_path: &Path, base_dir: Option<&Path>) -> Result<(), String> {
    let mut cmd = Command::new("weasyprint");
    if let Some(dir) = base_dir.filter(|d| !d.as_os_str().is_empty()) {
        cmd.arg("--base-url").arg(dir);
    }
    cmd.arg("--").arg(html_path).arg(pdf_path);
    let out = cmd
        .output()
        .map_err(|e| format!("could not launch weasyprint: {e}"))?;
    if out.status.success() {
        Ok(())
    } else {
        let stderr = String::from_utf8_lossy(&out.stderr);
        Err(stderr.trim().to_string())
    }
}

fn run_chromium_pdf(html_path: &Path, pdf_path: &Path) -> Result<(), String> {
    let abs_html = fs::canonicalize(html_path).unwrap_or_else(|_| html_path.to_path_buf());
    let url = path_to_file_uri(&abs_html);
    let out = Command::new("chromium")
        .args([
            "--headless=new",
            "--disable-gpu",
            "--no-pdf-header-footer",
            "--proxy-server=http://127.0.0.1:0",
            "--host-resolver-rules=MAP * ~NOTFOUND",
            &format!("--print-to-pdf={}", pdf_path.display()),
            &url,
        ])
        .output()
        .map_err(|e| format!("could not launch chromium: {e}"))?;
    if out.status.success() {
        Ok(())
    } else {
        let stderr = String::from_utf8_lossy(&out.stderr);
        Err(stderr.trim().to_string())
    }
}

fn build_css(palette: &ThemePalette, mode: ExportTheme) -> String {
    let (bg, fg, fg_bright, muted, accent, code_bg, border) = match mode {
        ExportTheme::PrintPaper => (
            "#ffffff".to_string(),
            "#24292f".to_string(),
            "#111827".to_string(),
            "#57606a".to_string(),
            "#2563eb".to_string(),
            "#f6f8fa".to_string(),
            "#d0d7de".to_string(),
        ),
        ExportTheme::CurrentTheme => (
            color_to_css(palette.bg),
            color_to_css(palette.fg),
            color_to_css(palette.fg_bright),
            color_to_css(palette.fg_dim),
            color_to_css(palette.accent),
            color_to_css(palette.bg_dark),
            color_to_css(palette.muted),
        ),
    };

    format!(
        r#"@page {{
  size: A4;
  margin: 20mm 18mm;
}}
* {{ box-sizing: border-box; }}
body {{
  margin: 0;
  padding: 2rem 1.5rem;
  background: {bg};
  color: {fg};
  font-family: "Noto Sans", "Liberation Sans", system-ui, sans-serif;
  font-size: 15.5px;
  line-height: 1.68;
}}
.document {{
  max-width: 780px;
  margin: 0 auto;
}}
h1, h2, h3, h4, h5, h6 {{
  color: {fg_bright};
  margin-top: 1.5em;
  margin-bottom: 0.55em;
  line-height: 1.25;
  font-weight: 700;
}}
h1 {{ font-size: 2em; padding-bottom: 0.25em; border-bottom: 1px solid {border}; }}
h2 {{ font-size: 1.5em; padding-bottom: 0.2em; border-bottom: 1px solid {border}; }}
h3 {{ font-size: 1.25em; }}
p {{ margin: 0.7em 0; }}
a {{ color: {accent}; text-decoration: underline; }}
code {{
  font-family: "JetBrainsMono Nerd Font", "Liberation Mono", monospace;
  font-size: 0.9em;
  background: {code_bg};
  padding: 0.15em 0.35em;
  border-radius: 3px;
}}
pre {{
  background: {code_bg} !important;
  border: 1px solid {border};
  border-radius: 4px;
  padding: 0.9rem 1rem;
  overflow-x: auto;
  line-height: 1.48;
  page-break-inside: avoid;
}}
pre code {{
  background: transparent;
  padding: 0;
}}
blockquote {{
  margin: 1em 0;
  padding: 0.45em 1em;
  border-left: 3.5px solid {accent};
  background: {code_bg};
  color: {muted};
}}
table {{
  border-collapse: collapse;
  width: 100%;
  margin: 1em 0;
  page-break-inside: avoid;
}}
th, td {{
  border: 1px solid {border};
  padding: 0.45em 0.75em;
  text-align: left;
}}
th {{
  background: {code_bg};
  color: {fg_bright};
  font-weight: 700;
}}
hr {{
  border: 0;
  border-top: 1px solid {border};
  margin: 1.6em 0;
}}
img {{
  max-width: 100%;
  height: auto;
  display: block;
  margin: 1em auto;
}}
ul, ol {{ padding-left: 1.6em; }}
li {{ margin: 0.25em 0; }}
"#
    )
}

fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn html_export_sanitizes_xss_payloads() {
        let hl = CodeHighlighter::new();
        let palette = ThemePalette::default();
        let malicious = "# Safe Title\n\n<script>alert('xss')</script>\n\n<img src=\"x\" onerror=\"alert(1)\">\n\n[click](javascript:alert(1))\n";
        let html = markdown_to_safe_html(malicious, "Test", &hl, &palette, ExportTheme::PrintPaper);
        assert!(!html.contains("<script"));
        assert!(!html.contains("onerror"));
        assert!(!html.contains("javascript:"));
        assert!(html.contains("Safe Title"));
        assert!(html.contains("Content-Security-Policy"));
    }

    #[test]
    fn html_export_blocks_offline_leaks_in_images_and_inline_styles() {
        let hl = CodeHighlighter::new();
        let palette = ThemePalette::default();
        let md = r#"
![tracker](https://attacker.example/pixel.png)
![secret](file:///etc/passwd)
![traversal](../../etc/passwd)
![local](images/diagram.png)
<span style="background-image:url(https://attacker.example/css-leak)">x</span>
[ok link](https://example.com)

```rust
let x = 42;
```
"#;
        let html = markdown_to_safe_html(md, "Offline", &hl, &palette, ExportTheme::PrintPaper);
        assert!(!html.contains("attacker.example"), "remote URL leaked: {html}");
        assert!(!html.contains("etc/passwd"), "local traversal leaked: {html}");
        assert!(html.contains("src=\"images/diagram.png\""));
        assert!(html.contains("href=\"https://example.com\""));
        assert!(html.contains("42"));
    }
}
