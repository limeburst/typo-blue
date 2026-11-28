//! HTML and text: sanitising what posts and remote servers write, plain text
//! for previews and emails, and the small checks forms make.

use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

/// Post content is stored as the editor sent it, so it is sanitised
/// wherever it is shown as HTML: sanitize-html's default tags with images
/// added, and only `https` links, as before.
static POST_HTML: LazyLock<ammonia::Builder<'static>> = LazyLock::new(|| {
    let tags: HashSet<&str> = [
        "address",
        "article",
        "aside",
        "footer",
        "header",
        "h1",
        "h2",
        "h3",
        "h4",
        "h5",
        "h6",
        "hgroup",
        "main",
        "nav",
        "section",
        "blockquote",
        "dd",
        "div",
        "dl",
        "dt",
        "figcaption",
        "figure",
        "hr",
        "li",
        "ol",
        "p",
        "pre",
        "ul",
        "a",
        "abbr",
        "b",
        "bdi",
        "bdo",
        "br",
        "cite",
        "code",
        "data",
        "dfn",
        "em",
        "i",
        "kbd",
        "mark",
        "q",
        "rb",
        "rp",
        "rt",
        "rtc",
        "ruby",
        "s",
        "samp",
        "small",
        "span",
        "strong",
        "sub",
        "sup",
        "time",
        "u",
        "var",
        "wbr",
        "caption",
        "col",
        "colgroup",
        "table",
        "tbody",
        "td",
        "tfoot",
        "th",
        "thead",
        "tr",
        "img",
    ]
    .into_iter()
    .collect();
    let mut attributes: HashMap<&str, HashSet<&str>> = HashMap::new();
    attributes.insert("a", ["href", "name", "target"].into_iter().collect());
    attributes.insert(
        "img",
        ["src", "alt", "title", "width", "height", "loading"]
            .into_iter()
            .collect(),
    );
    let mut builder = ammonia::Builder::empty();
    builder
        .tags(tags)
        .tag_attributes(attributes)
        .url_schemes(["https"].into_iter().collect())
        .link_rel(Some("noopener noreferrer"));
    builder
});

pub fn sanitize_post_html(html: &str) -> String {
    POST_HTML.clean(html).to_string()
}

/// What remote servers write in a reply or a quote, for the notifications
/// page: ammonia's defaults, which keep links and simple formatting.
pub fn sanitize_remote_html(html: &str) -> String {
    ammonia::clean(html)
}

pub fn escape_html(text: &str) -> String {
    html_escape::encode_quoted_attribute(text).into_owned()
}

/// The text of `html`, its tags removed and its entities decoded, with
/// block elements and line breaks as line breaks. Images are left out.
pub fn html_to_text(html: &str) -> String {
    let mut text = String::with_capacity(html.len());
    let mut chars = html.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '<' {
            text.push(c);
            continue;
        }
        let mut tag = String::new();
        for c in chars.by_ref() {
            if c == '>' {
                break;
            }
            tag.push(c);
        }
        let name: String = tag
            .trim_start_matches('/')
            .chars()
            .take_while(char::is_ascii_alphanumeric)
            .collect::<String>()
            .to_ascii_lowercase();
        let block = matches!(
            name.as_str(),
            "p" | "br"
                | "div"
                | "li"
                | "h1"
                | "h2"
                | "h3"
                | "h4"
                | "h5"
                | "h6"
                | "blockquote"
                | "pre"
                | "tr"
                | "ul"
                | "ol"
                | "hr"
                | "figure"
        );
        if block {
            text.push('\n');
        }
    }
    let decoded = html_escape::decode_html_entities(&text);
    let lines: Vec<String> = decoded
        .lines()
        .map(|line| line.split_whitespace().collect::<Vec<_>>().join(" "))
        .collect();
    let mut out = String::new();
    let mut blank = true;
    for line in lines {
        if line.is_empty() {
            if !blank {
                out.push('\n');
            }
            blank = true;
        } else {
            out.push_str(&line);
            out.push('\n');
            blank = false;
        }
    }
    out.trim().to_owned()
}

/// The text of `html` on one line.
pub fn html_to_line(html: &str) -> String {
    html_to_text(html)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// The first sentence of a post as plain text, or `None` when it has no
/// text, for the front page.
pub fn preview(content: Option<&str>) -> Option<String> {
    let text = html_to_line(content?);
    if text.is_empty() {
        return None;
    }
    // Up to and including the first `.`, `!` or `?` that ends a word.
    let mut end = None;
    let mut iter = text.char_indices().peekable();
    while let Some((i, c)) = iter.next() {
        if matches!(c, '.' | '!' | '?') && iter.peek().is_none_or(|(_, next)| next.is_whitespace())
        {
            end = Some(i + c.len_utf8());
            break;
        }
    }
    if let Some(end) = end {
        let sentence = &text[..end];
        return Some(if end < text.len() {
            format!("{sentence} ...")
        } else {
            sentence.to_owned()
        });
    }
    if text.chars().count() <= 100 {
        return Some(text);
    }
    let mut truncated: String = text.chars().take(80).collect();
    if let Some(space) = truncated.rfind(' ')
        && truncated[..space].chars().count() > 40
    {
        truncated.truncate(space);
    }
    Some(format!("{truncated} ..."))
}

/// The first `n` characters of `text`, and `...` when there were more.
pub fn truncate(text: &str, n: usize) -> String {
    if text.chars().count() > n {
        format!("{}...", text.chars().take(n).collect::<String>())
    } else {
        text.to_owned()
    }
}

/// Emails are stored and compared in this form.
pub fn normalize_email(email: &str) -> String {
    email.trim().to_lowercase()
}

pub fn is_valid_email(email: &str) -> bool {
    if email.len() > 254 || email.chars().any(char::is_whitespace) {
        return false;
    }
    let Some((local, domain)) = email.split_once('@') else {
        return false;
    };
    !local.is_empty()
        && !domain.contains('@')
        && domain
            .split_once('.')
            .is_some_and(|(a, b)| !a.is_empty() && !b.is_empty() && !b.ends_with('.'))
}

/// `n` random characters from `alphabet`, from the operating system's
/// random number generator.
pub fn random_string(n: usize, alphabet: &[u8]) -> String {
    let mut out = String::with_capacity(n);
    // Rejection sampling, so every character is equally likely.
    let limit = 256 - 256 % alphabet.len();
    while out.len() < n {
        let mut bytes = [0u8; 64];
        getrandom::fill(&mut bytes).expect("the system has randomness");
        for byte in bytes {
            if (byte as usize) < limit && out.len() < n {
                out.push(alphabet[byte as usize % alphabet.len()] as char);
            }
        }
    }
    out
}

pub const DIGITS: &[u8] = b"0123456789";
pub const ALPHANUMERIC: &[u8] = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";

/// Compares in time that does not depend on where the two differ.
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn previews_take_the_first_sentence() {
        assert_eq!(
            preview(Some("<p>Hello there. More text.</p>")).as_deref(),
            Some("Hello there. ...")
        );
        assert_eq!(preview(Some("<p>Short</p>")).as_deref(), Some("Short"));
        assert_eq!(preview(Some("<p><img src=\"x\"></p>")), None);
        assert_eq!(
            preview(Some("<p>v1.2 works!</p>")).as_deref(),
            Some("v1.2 works!")
        );
    }

    #[test]
    fn text_keeps_paragraphs() {
        assert_eq!(
            html_to_text("<p>a &amp; b</p><p>c<br>d</p>"),
            "a & b\n\nc\nd"
        );
    }

    #[test]
    fn sanitizing_drops_scripts_and_http_links() {
        let html = sanitize_post_html(
            r#"<p onclick="x">hi<script>alert(1)</script><a href="javascript:x">j</a><img src="https://r2/x.png" onerror="y"></p>"#,
        );
        assert!(!html.contains("script"));
        assert!(!html.contains("onclick"));
        assert!(!html.contains("javascript"));
        assert!(html.contains(r#"<img src="https://r2/x.png">"#));
    }

    #[test]
    fn emails() {
        assert!(is_valid_email("a@b.co"));
        assert!(!is_valid_email("a@b"));
        assert!(!is_valid_email("a b@c.d"));
        assert_eq!(normalize_email(" A@B.Co "), "a@b.co");
    }

    #[test]
    fn random_strings_use_the_alphabet() {
        let code = random_string(6, DIGITS);
        assert_eq!(code.len(), 6);
        assert!(code.chars().all(|c| c.is_ascii_digit()));
    }
}
