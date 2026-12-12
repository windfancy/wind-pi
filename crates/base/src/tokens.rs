//! Rough token counts for the budgets that are expressed in tokens.
//!
//! Prompt budgets used to be counted in characters with a "four characters per
//! token" rule baked in. That is right for English and wrong for Chinese: one
//! CJK character costs about one token, so a Chinese memory store measured in
//! characters looked roughly four times smaller than the context it really
//! took, and the section overflowed the window it was supposed to fit.
//!
//! The estimate is deliberately crude. It has to be cheap (it runs on every
//! prompt build), has to be monotone, and must never underestimate CJK: being a
//! little pessimistic only costs a few bytes of budget, being optimistic is
//! what produced the bug.

/// Estimated tokens in `text`.
pub fn estimate(text: &str) -> usize {
    let mut wide = 0usize;
    let mut narrow = 0usize;
    for character in text.chars() {
        if is_wide(character) {
            wide += 1;
        } else {
            narrow += 1;
        }
    }
    // Four ASCII bytes per token, rounded up so a short string never counts as
    // free; one wide character per token.
    wide + narrow.div_ceil(4)
}

/// Whether one character costs about a token rather than a quarter of one.
///
/// CJK, Hangul, kana, full-width forms and emoji. Everything else — Latin,
/// digits, punctuation, box drawing — is counted at four per token.
pub fn is_wide(character: char) -> bool {
    matches!(
        character as u32,
        0x1100..=0x115F      // Hangul Jamo
        | 0x2E80..=0x303E    // CJK radicals, punctuation, kana
        | 0x3041..=0x33FF    // kana, CJK compatibility
        | 0x3400..=0x4DBF    // CJK extension A
        | 0x4E00..=0x9FFF    // CJK unified ideographs
        | 0xA000..=0xA4CF    // Yi
        | 0xA960..=0xA97F    // Hangul Jamo extended A
        | 0xAC00..=0xD7A3    // Hangul syllables
        | 0xF900..=0xFAFF    // CJK compatibility ideographs
        | 0xFE10..=0xFE19    // vertical forms
        | 0xFE30..=0xFE6F    // CJK compatibility forms
        | 0xFF00..=0xFF60    // full-width forms
        | 0xFFE0..=0xFFE6    // full-width signs
        | 0x1F300..=0x1F64F  // emoji
        | 0x1F900..=0x1F9FF
        | 0x20000..=0x3FFFD  // CJK extensions B and beyond
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn english_costs_a_quarter_of_its_characters() {
        assert_eq!(estimate("abcd"), 1);
        assert_eq!(estimate("ab"), 1, "a short string is not free");
        assert_eq!(estimate(&"a".repeat(400)), 100);
    }

    #[test]
    fn chinese_costs_one_token_per_character() {
        assert_eq!(estimate("中文"), 2);
        assert_eq!(estimate(&"记".repeat(400)), 400);
        // A mixed line is the sum of its halves, not one or the other.
        assert_eq!(estimate("abcd中文"), 1 + 2);
    }

    #[test]
    fn wide_punctuation_is_not_cheap() {
        // Full-width comma and the ideographic full stop appear in every
        // Chinese sentence; counting them as ASCII would understate the cost.
        assert_eq!(estimate("，。"), 2);
        assert!(!is_wide('a'));
        assert!(is_wide('中'));
    }

    #[test]
    fn the_estimate_never_undercuts_the_old_character_rule() {
        // The old rule counted a CJK string as len/4 of its characters. The new
        // one must be at least as large, or the fix would be a regression.
        for text in ["中文记忆", "abc 中文 def", "本仓库测试用 cargo test --lib"] {
            let characters = text.chars().count();
            assert!(
                estimate(text) >= characters / 4,
                "{text}: {} vs {}",
                estimate(text),
                characters / 4
            );
        }
    }
}
