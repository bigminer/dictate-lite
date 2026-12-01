//! Transcript clean-up, the "send it" voice command, and injection pacing.

use unicode_normalization::UnicodeNormalization;

/// Replace control characters with spaces, NFKC-normalize, collapse whitespace.
pub fn sanitize(raw: &str) -> String {
    let cleaned: String = raw
        .nfkc()
        .map(|c| if c.is_control() || is_format_char(c) { ' ' } else { c })
        .collect();
    cleaned.split_whitespace().collect::<Vec<_>>().join(" ")
}

// Zero-width and bidi format characters (Unicode category Cf) that
// `char::is_control` does not cover.
fn is_format_char(c: char) -> bool {
    matches!(c, '\u{00AD}' | '\u{200B}'..='\u{200F}' | '\u{2028}'..='\u{202E}' | '\u{2060}'..='\u{2064}' | '\u{FEFF}')
}

/// Cap at `max_chars` characters, trimming trailing whitespace.
pub fn truncate(text: &str, max_chars: usize) -> &str {
    match text.char_indices().nth(max_chars) {
        Some((idx, _)) => text[..idx].trim_end(),
        None => text,
    }
}

/// Strip a trailing "send it" command. Returns the remaining text and
/// whether Enter should be pressed after it.
pub fn split_send_it(text: &str) -> (&str, bool) {
    // Whisper ends the phrase with whatever punctuation it fancies.
    let trimmed = text.trim_end_matches(|c: char| matches!(c, '.' | ',' | '!' | '?') || c.is_whitespace());
    let lower = trimmed.to_lowercase();
    if !lower.ends_with("send it") || lower.len() != trimmed.len() {
        return (text, false);
    }
    let head = &trimmed[..trimmed.len() - "send it".len()];
    // "send it" must be its own word, not the tail of e.g. "resend it".
    if head.chars().next_back().is_some_and(|c| c.is_alphanumeric()) {
        return (text, false);
    }
    (head.trim_end_matches(|c: char| c == ',' || c == '.' || c.is_whitespace()), true)
}

/// Split text into bursts of at most `chunk_chars` characters.
/// `chunk_chars == 0` yields one char per chunk (legacy flat throttle).
pub fn chunks(text: &str, chunk_chars: usize) -> Vec<&str> {
    let size = chunk_chars.max(1);
    let mut out = Vec::new();
    let mut start = 0;
    let mut count = 0;
    for (idx, _) in text.char_indices() {
        if count == size {
            out.push(&text[start..idx]);
            start = idx;
            count = 0;
        }
        count += 1;
    }
    if start < text.len() {
        out.push(&text[start..]);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_strips_controls_and_collapses_whitespace() {
        assert_eq!(sanitize("  hello\tworld\r\n\u{7}ok  "), "hello world ok");
        assert_eq!(sanitize("a\u{200B}b"), "a b");
        assert_eq!(sanitize("ﬁne"), "fine");
        assert_eq!(sanitize(""), "");
    }

    #[test]
    fn truncate_counts_chars_not_bytes() {
        assert_eq!(truncate("héllo wörld", 6), "héllo");
        assert_eq!(truncate("short", 100), "short");
    }

    #[test]
    fn send_it_detected_and_stripped() {
        assert_eq!(split_send_it("fix the bug, send it."), ("fix the bug", true));
        assert_eq!(split_send_it("Send it!"), ("", true));
        assert_eq!(split_send_it("Please fix the failing test, send it,"), ("Please fix the failing test", true));
        assert_eq!(split_send_it("deploy now Send It"), ("deploy now", true));
    }

    #[test]
    fn send_it_not_detected_inside_text() {
        assert_eq!(split_send_it("send it to Bob"), ("send it to Bob", false));
        assert_eq!(split_send_it("please resend it"), ("please resend it", false));
        assert_eq!(split_send_it("hello"), ("hello", false));
    }

    #[test]
    fn chunks_split_on_char_boundaries() {
        assert_eq!(chunks("abcdefg", 3), vec!["abc", "def", "g"]);
        assert_eq!(chunks("héé", 2), vec!["hé", "é"]);
        assert_eq!(chunks("ab", 0), vec!["a", "b"]);
        assert!(chunks("", 4).is_empty());
    }
}
