use pulldown_cmark::{Event, Options, Parser, Tag, TextMergeStream};

fn markdown(s: &str) -> Parser<'_> {
    Parser::new_ext(
        s,
        Options::ENABLE_GFM
            | Options::ENABLE_TABLES
            | Options::ENABLE_FOOTNOTES
            | Options::ENABLE_TASKLISTS
            | Options::ENABLE_STRIKETHROUGH,
    )
}

// Compare structure and inline content. A soft line break renders as ordinary whitespace;
// a hard break, code span, HTML fragment, or link destination must still match exactly.
fn equivalent(a: &str, b: &str) -> bool {
    fn events(s: &str) -> impl Iterator<Item = Event<'_>> {
        TextMergeStream::new(markdown(s).map(|event| {
            if event == Event::SoftBreak {
                Event::Text(" ".into())
            } else {
                event
            }
        }))
        .map(|event| match event {
            Event::Text(s) => Event::Text(
                s.split_ascii_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ")
                    .into(),
            ),
            other => other,
        })
    }
    events(a).eq(events(b))
}

fn block_prefix(word: &str) -> bool {
    word.starts_with(['#', '>', '<', '|', '='])
        || matches!(word, "-" | "*" | "+")
        || ["```", "~~~", "___", "---", "***"]
            .iter()
            .any(|p| word.starts_with(p))
        || word
            .strip_suffix(['.', ')'])
            .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

fn paragraph(source: &str, width: usize) -> String {
    let protected: Vec<_> = markdown(source)
        .into_offset_iter()
        .filter_map(|(e, r)| match e {
            Event::Code(_)
            | Event::InlineHtml(_)
            | Event::Start(Tag::Link { .. } | Tag::Image { .. }) => Some(r),
            _ => None,
        })
        .collect();
    let mut result = String::new();
    let mut column = 0;
    // Only break between words outside syntax that can contain its own whitespace.
    let mut start = 0;
    for (i, c) in source
        .char_indices()
        .chain(std::iter::once((source.len(), ' ')))
    {
        if !matches!(c, ' ' | '\t' | '\n') || protected.iter().any(|r| r.contains(&i)) {
            continue;
        }
        if i > start {
            let token = source[start..i].replace('\n', " ");
            let len = token.chars().count();
            if column != 0 {
                if column + len + 1 > width && !block_prefix(&token) {
                    result.push('\n');
                    column = 0;
                } else {
                    result.push(' ');
                    column += 1;
                }
            }
            result.push_str(&token);
            column += len;
        }
        start = i + c.len_utf8();
    }
    result
}

pub(super) fn readme(text: &str, width: usize) -> String {
    let Some((head, rest)) = text.split_once("<!-- cargo-rdme start -->") else {
        return text.into();
    };
    let Some((body, tail)) = rest.split_once("<!-- cargo-rdme end -->") else {
        return text.into();
    };
    let normalized = body.replace("\r\n", "\n");
    let mut result = String::new();
    let mut pos = 0;
    let mut depth = 0;
    for (event, range) in markdown(&normalized).into_offset_iter() {
        if depth == 0 && event == Event::Start(Tag::Paragraph) {
            let original = normalized[range.clone()].trim_end();
            let wrapped = paragraph(original, width);
            if equivalent(original, &wrapped) {
                result.push_str(&normalized[pos..range.start]);
                result.push_str(&wrapped);
                pos = range.start + original.len();
            }
        }
        match event {
            Event::Start(_) => depth += 1,
            Event::End(_) => depth -= 1,
            _ => (),
        }
    }
    result.push_str(&normalized[pos..]);
    if result == normalized || !equivalent(&result, &normalized) {
        return text.into();
    }
    if body.contains("\r\n") {
        result = result.replace('\n', "\r\n");
    }
    format!("{head}<!-- cargo-rdme start -->{result}<!-- cargo-rdme end -->{tail}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wrap_generated_prose_without_changing_other_markdown() {
        let unchanged = "\n\n- a long list item\n\n```mermaid\na --> b\n```\n\nhard  \nbreak\n\n";
        let doc = format!("hand written header\n<!-- cargo-rdme start -->\n\none\ntwo `three four` five{unchanged}<!-- cargo-rdme end -->\nhand written footer\n").replace('\n', "\r\n");
        let expected = doc.replace(
            "one\r\ntwo `three four` five",
            "one two\r\n`three four`\r\nfive",
        );
        assert_eq!(readme(&doc, 11), expected);
        assert_eq!(readme(&expected, 11), expected);
    }
}
