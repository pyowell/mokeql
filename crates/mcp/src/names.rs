//! Tool and argument names, and description cutting.

use std::borrow::Cow;

/// The longest tool name MCP allows.
pub(crate) const MAX_TOOL_NAME: usize = 128;

/// `name` in snake_case, for tool names and the flat arguments: ASCII letters
/// and digits, lowercase, words split at case changes and at anything else
/// (`TrackId_opendd` is `track_id_opendd`, `ArtistByID` is `artist_by_id`).
pub(crate) fn snake_case(name: &str) -> String {
    let chars: Vec<char> = name.chars().collect();
    let mut out = String::with_capacity(name.len() + 4);
    for (i, &c) in chars.iter().enumerate() {
        if c.is_ascii_alphanumeric() {
            if c.is_ascii_uppercase() && i > 0 && !out.is_empty() && !out.ends_with('_') {
                let previous = chars[i - 1];
                let next_is_lower = chars.get(i + 1).is_some_and(char::is_ascii_lowercase);
                if previous.is_ascii_lowercase()
                    || previous.is_ascii_digit()
                    || (previous.is_ascii_uppercase() && next_is_lower)
                {
                    out.push('_');
                }
            }
            out.push(c.to_ascii_lowercase());
        } else if !out.is_empty() && !out.ends_with('_') {
            out.push('_');
        }
    }
    while out.ends_with('_') {
        out.pop();
    }
    out
}

/// `text` cut to at most `max` characters, on a character (so UTF-8) boundary.
/// `Cow::Owned` when it was cut.
pub(crate) fn cut(text: &str, max: usize) -> Cow<'_, str> {
    match text.char_indices().nth(max) {
        Some((end, _)) => Cow::Owned(text[..end].to_owned()),
        None => Cow::Borrowed(text),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snake_case_splits_words() {
        for (name, snake) in [
            ("Albums", "albums"),
            ("TrackId_opendd", "track_id_opendd"),
            ("ArtistByID", "artist_by_id"),
            ("HTTPServer", "http_server"),
            ("already_snake", "already_snake"),
            ("Album2Id", "album2_id"),
            ("weird--Name!", "weird_name"),
            ("__x", "x"),
        ] {
            assert_eq!(snake_case(name), snake, "{name}");
        }
    }

    #[test]
    fn cut_keeps_whole_characters() {
        assert_eq!(cut("abc", 3), "abc");
        assert!(matches!(cut("abc", 3), Cow::Borrowed(_)));
        assert_eq!(cut("abcd", 3), "abc");
        // Three characters of six bytes: the cut never splits one.
        assert_eq!(cut("€€€€", 3), "€€€");
        assert_eq!(cut("é", 0), "");
    }
}
