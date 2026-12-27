//! Markdown from the vault as HTML that is safe to put in a page.
//!
//! The text can come from GitHub, so its own HTML is shown as text, only links to the web and to
//! mail work, and an image is a link rather than something the page loads.

use pulldown_cmark::{
    Alignment, CowStr, Event, HeadingLevel, LinkType, Options, Parser, Tag, TagEnd,
};

/// `text` as HTML.
pub(super) fn html(text: &str) -> String {
    let options =
        Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS;
    let mut events = Vec::new();
    let mut open = Vec::new();
    for event in Parser::new_ext(text, options) {
        push_safe(&mut events, &mut open, event);
    }
    let mut out = String::new();
    pulldown_cmark::html::push_html(&mut out, events.into_iter());
    out
}

/// Whether a link to `address` works: an absolute `http` or `https` one, or a `mailto`.
pub(super) fn is_allowed(address: &str) -> bool {
    let address = address.to_ascii_lowercase();
    ["http://", "https://", "mailto:"]
        .iter()
        .any(|scheme| address.starts_with(scheme))
}

/// A link or image whose end has not been reached.
struct Open<'a> {
    /// Whether it became an `<a>`.
    linked: bool,
    /// An image's address, until some alt text is seen.
    untold: Option<CowStr<'a>>,
}

/// Adds what `event` may put on a page to `events`. `open` holds the links and images around it.
fn push_safe<'a>(events: &mut Vec<Event<'a>>, open: &mut Vec<Open<'a>>, event: Event<'a>) {
    if matches!(
        event,
        Event::Text(_) | Event::Code(_) | Event::InlineHtml(_)
    ) {
        open.iter_mut().for_each(|o| o.untold = None);
    }
    match event {
        Event::Html(text) | Event::InlineHtml(text) => events.push(Event::Text(text)),
        Event::Start(Tag::HtmlBlock) => events.push(Event::Start(Tag::Paragraph)),
        Event::End(TagEnd::HtmlBlock) => events.push(Event::End(TagEnd::Paragraph)),
        Event::Start(Tag::Heading {
            level,
            id,
            classes,
            attrs,
        }) => events.push(Event::Start(Tag::Heading {
            level: below_section(level),
            id,
            classes,
            attrs,
        })),
        Event::End(TagEnd::Heading(level)) => {
            events.push(Event::End(TagEnd::Heading(below_section(level))));
        }
        // Alignment is written as an inline style, which the page's CSP refuses.
        Event::Start(Tag::Table(columns)) => {
            let columns = vec![Alignment::None; columns.len()];
            events.push(Event::Start(Tag::Table(columns)));
        }
        Event::Start(Tag::Link {
            link_type,
            dest_url,
            title,
            id,
        }) => {
            // An email autolink's address has no scheme; the writer adds `mailto:`.
            let allowed = link_type == LinkType::Email || is_allowed(&dest_url);
            let link = Tag::Link {
                link_type,
                dest_url,
                title,
                id,
            };
            start_link(events, open, link, allowed, None);
        }
        Event::Start(Tag::Image {
            dest_url,
            title,
            id,
            ..
        }) => {
            let allowed = is_allowed(&dest_url);
            let untold = Some(dest_url.clone());
            let link = Tag::Link {
                link_type: LinkType::Inline,
                dest_url,
                title,
                id,
            };
            start_link(events, open, link, allowed, untold);
        }
        Event::End(TagEnd::Link | TagEnd::Image) => {
            let Some(closed) = open.pop() else { return };
            // Without alt text the address is all there is to show.
            events.extend(closed.untold.map(Event::Text));
            if closed.linked {
                events.push(Event::End(TagEnd::Link));
            }
        }
        other => events.push(other),
    }
}

/// The level a heading gets on a page, where the text sits in a section headed by an `h2`.
fn below_section(level: HeadingLevel) -> HeadingLevel {
    match level {
        HeadingLevel::H1 => HeadingLevel::H3,
        HeadingLevel::H2 => HeadingLevel::H4,
        HeadingLevel::H3 => HeadingLevel::H5,
        _ => HeadingLevel::H6,
    }
}

/// Starts `link` when it is allowed and not inside another, since HTML links cannot nest.
fn start_link<'a>(
    events: &mut Vec<Event<'a>>,
    open: &mut Vec<Open<'a>>,
    link: Tag<'a>,
    allowed: bool,
    untold: Option<CowStr<'a>>,
) {
    let linked = allowed && !open.iter().any(|o| o.linked);
    open.push(Open { linked, untold });
    if linked {
        events.push(Event::Start(link));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Fails unless rendering each input gives exactly its output, ignoring the final newline.
    fn assert_renders(cases: &[(&str, &str)]) {
        for (text, expected) in cases {
            assert_eq!(html(text).trim_end(), *expected, "from {text:?}");
        }
    }

    #[test]
    fn html_in_the_text_is_shown_as_text() {
        assert_renders(&[
            (
                "a <script>alert(1)</script> b",
                "<p>a &lt;script&gt;alert(1)&lt;/script&gt; b</p>",
            ),
            (
                "<script>\nalert(1)\n</script>\n",
                "<p>&lt;script&gt;\nalert(1)\n&lt;/script&gt;\n</p>",
            ),
            (
                "<img src=x onerror=alert(1)>",
                "<p>&lt;img src=x onerror=alert(1)&gt;</p>",
            ),
        ]);
    }

    #[test]
    fn links_to_the_web_and_to_mail_work() {
        assert_renders(&[
            (
                "[a](https://example.com/?a=1&b=2)",
                "<p><a href=\"https://example.com/?a=1&amp;b=2\">a</a></p>",
            ),
            (
                "[a](HTTP://example.com)",
                "<p><a href=\"HTTP://example.com\">a</a></p>",
            ),
            (
                "[a](mailto:a@example.com)",
                "<p><a href=\"mailto:a@example.com\">a</a></p>",
            ),
            (
                "<a@example.com>",
                "<p><a href=\"mailto:a@example.com\">a@example.com</a></p>",
            ),
        ]);
    }

    #[test]
    fn any_other_link_shows_its_text_only() {
        for address in [
            "javascript:alert(1)",
            "JavaScript:alert(1)",
            "java&#115;cript:alert(1)",
            "data:text/html,x",
            "file:///etc/passwd",
            "//example.com",
            "http:/plans",
            "/plans",
            "docs/a.md",
            "#part",
        ] {
            assert_renders(&[(&format!("[*a* b]({address})"), "<p><em>a</em> b</p>")]);
        }
        assert_renders(&[("<javascript:alert(1)>", "<p>javascript:alert(1)</p>")]);
    }

    #[test]
    fn an_image_becomes_a_link_with_its_alt_text() {
        assert_renders(&[
            (
                "![a *cat*](https://example.com/cat.png)",
                "<p><a href=\"https://example.com/cat.png\">a <em>cat</em></a></p>",
            ),
            ("![a cat](cat.png)", "<p>a cat</p>"),
            ("![a cat](javascript:alert(1))", "<p>a cat</p>"),
            (
                "![](https://example.com/cat.png)",
                "<p><a href=\"https://example.com/cat.png\">https://example.com/cat.png</a></p>",
            ),
        ]);
    }

    #[test]
    fn a_link_never_holds_another_link() {
        assert_renders(&[
            (
                "[![CI](https://example.com/ci.svg)](https://example.com/ci)",
                "<p><a href=\"https://example.com/ci\">CI</a></p>",
            ),
            (
                "[![CI](https://example.com/ci.svg)](/ci)",
                "<p><a href=\"https://example.com/ci.svg\">CI</a></p>",
            ),
            (
                "![a [b](https://example.com/b)](https://example.com/a.png) c",
                "<p><a href=\"https://example.com/a.png\">a b</a> c</p>",
            ),
        ]);
    }

    #[test]
    fn headings_start_below_the_heading_of_their_section() {
        assert_renders(&[
            ("# a", "<h3>a</h3>"),
            ("## a", "<h4>a</h4>"),
            ("### a", "<h5>a</h5>"),
            ("#### a", "<h6>a</h6>"),
            ("##### a", "<h6>a</h6>"),
            ("###### a", "<h6>a</h6>"),
            ("a\n===", "<h3>a</h3>"),
        ]);
    }

    #[test]
    fn tables_strikethrough_and_task_lists_are_on() {
        let page = html("| a | b |\n|--:|---|\n| 1 | 2 |\n\n~~no~~\n\n- [x] done\n- [ ] open\n");

        assert!(page.contains("<td>2</td>"), "{page}");
        assert!(page.contains("<del>no</del>"), "{page}");
        assert!(page.contains("type=\"checkbox\" checked"), "{page}");
        // The page's CSP refuses inline styles.
        assert!(!page.contains("style="), "{page}");
    }
}
