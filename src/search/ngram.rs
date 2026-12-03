//! Character n-grams for scripts written without spaces.
//!
//! Chinese, Japanese, Korean, Thai, Lao, Tibetan, Myanmar and Khmer do not delimit words
//! with spaces, so `unicode61` indexes a whole sentence as one token: `这是一个中文笔记`
//! is a single term and `中文` never matches it. Upstream 0.24.0 (#1294) fixed that by
//! indexing character **unigrams and bigrams** beside the ordinary word index.
//!
//! The port follows the same shape:
//!
//! - every run of unsegmented-script characters contributes its unigrams and bigrams;
//! - a run shorter than two characters contributes only its unigram, because a bigram of
//!   one character would be the same token;
//! - mixed text keeps its Latin words untouched, so `这是一个 English 笔记` indexes both
//!   `english` as a word and the CJK run as n-grams.
//!
//! Bigrams are what make the index usable: a unigram-only index matches any note
//! containing `中`, which is nearly every Chinese note. The bigram `中文` narrows it, and
//! a query for a longer phrase still works because the query side is expanded the same
//! way (see [`crate::search::query`]).

/// The scripts normally written without spaces between words.
///
/// The ranges are the same ones [`crate::search::relaxation`] uses for its word guard, so
/// the two features agree on what "unsegmented" means.
#[must_use]
pub fn is_unsegmented_script(character: char) -> bool {
    matches!(
        character as u32,
        0x0e00..=0x0e7f   // Thai
        | 0x0e80..=0x0eff // Lao
        | 0x0f00..=0x0fff // Tibetan
        | 0x1000..=0x109f // Myanmar
        | 0x1100..=0x11ff // Hangul Jamo
        | 0x1780..=0x17ff // Khmer
        | 0x19e0..=0x19ff // Khmer symbols
        | 0x3040..=0x30ff // Hiragana + Katakana
        | 0x3130..=0x318f // Hangul compatibility Jamo
        | 0x31f0..=0x31ff // Katakana phonetic extensions
        | 0x3400..=0x4dbf // CJK extension A
        | 0x4e00..=0x9fff // CJK unified ideographs
        | 0xa960..=0xa97f // Hangul Jamo extended A
        | 0xac00..=0xd7af // Hangul syllables
        | 0xd7b0..=0xd7ff // Hangul Jamo extended B
        | 0xf900..=0xfaff // CJK compatibility ideographs
        | 0xff65..=0xff9f // Halfwidth Katakana
    )
}

/// Whether `text` contains at least one character from an unsegmented script.
#[must_use]
pub fn contains_unsegmented_script(text: &str) -> bool {
    text.chars().any(is_unsegmented_script)
}

/// Separator inserted between script runs in the indexed column.
///
/// Reference `build_script_ngrams`: the marker is a searchable term, so a phrase query
/// for one run can never match bigrams assembled across a punctuation or Latin boundary.
pub const SCRIPT_BOUNDARY: &str = "bm_script_boundary";

/// Every unigram and bigram of `text`'s unsegmented runs, grouped per run.
///
/// Repeated grams are kept in occurrence order: the query side matches a run's bigrams
/// as one ordered FTS5 phrase, so deduplicating `哈哈哈哈` to `哈 哈哈` would remove the
/// adjacency that phrase needs.
#[must_use]
pub fn ngram_runs(text: &str) -> Vec<Vec<String>> {
    let mut runs = Vec::new();
    let mut run: Vec<char> = Vec::new();
    let flush = |run: &mut Vec<char>, runs: &mut Vec<Vec<String>>| {
        if run.is_empty() {
            return;
        }
        let mut grams = Vec::new();
        for window in 1..=2 {
            if run.len() < window {
                continue;
            }
            for start in 0..=(run.len() - window) {
                grams.push(run[start..start + window].iter().collect());
            }
        }
        runs.push(grams);
        run.clear();
    };
    for character in text.chars() {
        if is_unsegmented_script(character) {
            run.push(character);
        } else {
            flush(&mut run, &mut runs);
        }
    }
    flush(&mut run, &mut runs);
    runs
}

/// Every unigram and bigram in `text`'s unsegmented runs, in first-appearance order.
///
/// Runs are split on any character that is *not* part of an unsegmented script, so Latin
/// words, digits, punctuation and whitespace all act as boundaries.
#[must_use]
pub fn ngrams(text: &str) -> Vec<String> {
    ngram_runs(text).into_iter().flatten().collect()
}

/// The `cjk_grams` column text for one field: run terms joined by [`SCRIPT_BOUNDARY`].
#[must_use]
pub fn script_ngrams_text(text: &str) -> String {
    let mut output = String::new();
    let mut run = Vec::new();
    let mut has_run = false;
    let flush = |run: &mut Vec<char>, output: &mut String, has_run: &mut bool| {
        if run.is_empty() {
            return;
        }
        if *has_run {
            output.push(' ');
            output.push_str(SCRIPT_BOUNDARY);
            output.push(' ');
        }
        let mut first_gram = true;
        for window in 1..=2 {
            if run.len() < window {
                continue;
            }
            for start in 0..=(run.len() - window) {
                if !first_gram {
                    output.push(' ');
                }
                if window == 1 {
                    output.push(run[start]);
                } else {
                    output.push(run[start]);
                    output.push(run[start + 1]);
                }
                first_gram = false;
            }
        }
        *has_run = true;
        run.clear();
    };
    for character in text.chars() {
        if is_unsegmented_script(character) {
            run.push(character);
        } else {
            flush(&mut run, &mut output, &mut has_run);
        }
    }
    flush(&mut run, &mut output, &mut has_run);
    output
}

/// Append `text`'s n-grams to `parts`, preserving the ordinary words as well.
///
/// Called for every text field that reaches `content_stems`, so a note's title, body and
/// tags all gain n-grams.
pub fn extend_with_ngrams(parts: &mut Vec<String>, text: &str) {
    if !contains_unsegmented_script(text) {
        return;
    }
    parts.extend(ngrams(text));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_chinese_run_yields_unigrams_and_bigrams() {
        let grams = ngrams("中文笔记");
        // Four unigrams, three bigrams, all distinct.
        assert_eq!(grams.len(), 7, "{grams:?}");
        assert!(
            grams.contains(&"中".to_owned()),
            "a Chinese run contributes its unigrams"
        );
        assert!(
            grams.contains(&"中文".to_owned()),
            "the query side relies on this bigram being indexed"
        );
        assert!(
            grams.contains(&"文笔".to_owned()),
            "every adjacent pair is a bigram"
        );
        assert!(
            grams.contains(&"笔记".to_owned()),
            "the last bigram of the run is included"
        );
        assert!(
            !grams.contains(&"中笔".to_owned()),
            "no skip-grams: {grams:?}"
        );
    }

    #[test]
    fn a_single_character_run_has_only_its_unigram() {
        assert_eq!(ngrams("中"), vec!["中".to_owned()]);
    }

    #[test]
    fn latin_text_produces_no_ngrams() {
        assert!(
            ngrams("plain english text").is_empty(),
            "Latin text is left to the word index"
        );
        assert!(
            !contains_unsegmented_script("plain english"),
            "Latin text has no unsegmented script"
        );
    }

    #[test]
    fn mixed_text_splits_the_runs() {
        let grams = ngrams("这是 English 笔记");
        // The Latin word is a boundary, so no bigram spans it.
        assert!(grams.contains(&"这是".to_owned()), "{grams:?}");
        assert!(grams.contains(&"笔记".to_owned()), "{grams:?}");
        assert!(
            !grams.iter().any(|gram| gram.contains("English")),
            "{grams:?}"
        );
        assert!(
            !grams.contains(&"是 ".to_owned()) && !grams.contains(&" 笔".to_owned()),
            "whitespace must not join a run: {grams:?}"
        );
    }

    #[test]
    fn japanese_and_korean_are_unsegmented_too() {
        assert!(
            contains_unsegmented_script("これはテスト"),
            "Japanese is unsegmented"
        );
        assert!(
            contains_unsegmented_script("한국어"),
            "Korean is unsegmented"
        );
        assert!(
            ngrams("テスト").contains(&"テス".to_owned()),
            "Katakana yields bigrams"
        );
    }

    #[test]
    fn thai_lao_khmer_and_myanmar_are_unsegmented() {
        for sample in ["ภาษาไทย", "ພາສາລາວ", "ភាសាខ្មែរ", "မြန်မာ"]
        {
            assert!(contains_unsegmented_script(sample), "{sample}");
            assert!(!ngrams(sample).is_empty(), "{sample}");
        }
    }

    #[test]
    fn runs_stay_separate_for_ordered_phrases() {
        // The same character appearing in two runs must not collapse the second run's
        // bigrams: the indexed column keeps a boundary between runs so a phrase query
        // for the body still matches.
        let text = script_ngrams_text("中文。中文");
        assert_eq!(text.matches(SCRIPT_BOUNDARY).count(), 1, "{text}");
        assert!(text.starts_with("中 文 中文"), "{text}");
        assert!(text.ends_with("中 文 中文"), "{text}");
        let runs = ngram_runs("中文。中文");
        assert_eq!(runs.len(), 2);
        assert_eq!(runs[0], runs[1]);
    }

    #[test]
    fn repeated_grams_keep_their_positions() {
        // `哈哈哈哈` twice: the repeated bigram must stay adjacent for ordered phrase
        // matching (`哈哈哈` -> the phrase `"哈哈 哈哈"`).
        let grams = ngrams("哈哈哈哈");
        assert!(
            grams.iter().filter(|gram| *gram == "哈哈").count() >= 2,
            "{grams:?}"
        );
    }

    #[test]
    fn extend_adds_ngrams_only_when_a_run_exists() {
        let mut parts = vec!["title".to_owned()];
        extend_with_ngrams(&mut parts, "plain english");
        assert_eq!(parts, vec!["title".to_owned()]);

        let mut parts = vec!["title".to_owned()];
        extend_with_ngrams(&mut parts, "中文");
        assert!(parts.contains(&"中文".to_owned()), "{parts:?}");
    }

    #[test]
    fn a_cjk_sentence_indexes_every_bigram_of_it() {
        let grams = ngrams("这是一个中文笔记");
        // 8 characters: 8 unigrams + 7 bigrams.
        assert_eq!(grams.len(), 15, "{grams:?}");
        // The query side relies on this: `中文` is a term in the index.
        assert!(
            grams.contains(&"中文".to_owned()),
            "the query side relies on this bigram being indexed"
        );
    }
}
