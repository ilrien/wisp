//! Shared `@username` mention handling for the mention-based adapters
//! (`docs/design/channels-v1.md`, `docs/design/channels-v2.md`):
//! Telegram group messages, GitHub issue/PR comments, and Linear issue
//! comments all address a bot by an `@username` token.
//!
//! Matching is ASCII case-insensitive and requires a token boundary on
//! both sides, so `a@bot.example` and `@bot_extra` do not address `bot`.
//! Replacing a mention with a space and trimming keeps the prompt's
//! other whitespace intact.
pub fn strip_at_mention(text: &str, username: &str) -> (String, bool) {
    let clean = username.trim().trim_start_matches('@');
    if clean.is_empty() {
        return (text.trim().to_string(), false);
    }
    let needle = format!("@{}", clean.to_ascii_lowercase());
    // Lowercasing only ASCII leaves every byte position and UTF-8 boundary
    // unchanged, so offsets found here slice the original text safely.
    let haystack = text.to_ascii_lowercase();
    let mut out = String::with_capacity(text.len());
    let mut cursor = 0;
    let mut found = false;
    while let Some(offset) = haystack[cursor..].find(&needle) {
        let start = cursor + offset;
        let end = start + needle.len();
        if at_boundary(&haystack, start, end) {
            out.push_str(&text[cursor..start]);
            out.push(' ');
            cursor = end;
            found = true;
        } else {
            out.push_str(&text[cursor..end]);
            cursor = end;
        }
    }
    out.push_str(&text[cursor..]);
    (out.trim().to_string(), found)
}

fn at_boundary(haystack: &str, start: usize, end: usize) -> bool {
    let before = haystack[..start]
        .chars()
        .next_back()
        .map(|character| !is_word_char(character))
        .unwrap_or(true);
    let after = haystack[end..]
        .chars()
        .next()
        .map(|character| !is_word_char(character))
        .unwrap_or(true);
    before && after
}

fn is_word_char(character: char) -> bool {
    character.is_ascii_alphanumeric() || character == '_' || character == '-'
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_mention_is_stripped_case_insensitively_and_trimmed() {
        assert_eq!(
            strip_at_mention("@wisp_bot run the tests", "wisp_bot"),
            ("run the tests".to_string(), true)
        );
        assert_eq!(
            strip_at_mention("please @Wisp_Bot check this", "@wisp_bot"),
            ("please   check this".to_string(), true)
        );
        assert_eq!(
            strip_at_mention("@wisp_bot", "wisp_bot"),
            (String::new(), true)
        );
        assert_eq!(
            strip_at_mention("@wisp_bot @wisp_bot go", "wisp_bot"),
            ("go".to_string(), true)
        );
    }

    #[test]
    fn a_mention_needs_token_boundaries_and_a_usable_username() {
        let cases = [
            ("plain text", "wisp_bot"),
            ("mail a@wisp_bot.example", "wisp_bot"),
            ("@wisp_bot_extra hi", "wisp_bot"),
            ("@wisp-bot hi", "wisp_bot"),
            ("hi", ""),
            ("@wisp_bot hi", "@"),
        ];
        for (text, username) in cases {
            let (stripped, found) = strip_at_mention(text, username);
            assert!(!found, "{text:?} with {username:?} must not match");
            assert_eq!(stripped, text.trim());
        }
        assert_eq!(
            strip_at_mention("  spaces  ", ""),
            ("spaces".to_string(), false)
        );
        assert_eq!(
            strip_at_mention("(@wisp_bot) hi", "wisp_bot"),
            ("( ) hi".to_string(), true)
        );
    }
}
