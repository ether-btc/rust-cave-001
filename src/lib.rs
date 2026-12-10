use lz4::block::{self, CompressionMode};
use pyo3::exceptions;
use pyo3::prelude::*;
use pyo3::wrap_pyfunction;
use regex::Regex;

mod classifier;

mod verb_maps;

mod error;

use std::collections::HashSet;
use std::sync::OnceLock;
#[pyfunction]
#[pyo3(signature = (data, level = 9))]
/// Compress data using LZ4 algorithm.
/// SEC-3 fix: validates input size to prevent compression DoS.
///
/// # Errors
///
/// Returns `PyOSError` if:
/// - Input exceeds 256 MiB compression limit (DoS prevention)
/// - The LZ4 compressor fails to process the input
///   (e.g. allocation failure, input larger than LZ4's max block size).
pub fn my_compress(data: &[u8], level: i32) -> PyResult<Vec<u8>> {
    // SEC-3 fix: Limit input size to prevent memory exhaustion attacks
    const MAX_COMPRESS_SIZE: usize = 256 * 1024 * 1024; // 256 MiB
    if data.len() > MAX_COMPRESS_SIZE {
        return Err(exceptions::PyOSError::new_err(format!(
            "Input too large: {} bytes exceeds maximum {} bytes (256 MiB)",
            data.len(),
            MAX_COMPRESS_SIZE
        )));
    }

    let mode = CompressionMode::HIGHCOMPRESSION(level);
    let compressed = block::compress(data, Some(mode), true)
        .map_err(|e| exceptions::PyOSError::new_err(e.to_string()))?;
    Ok(compressed)
}

#[pyfunction]
/// Decompress data using LZ4 algorithm.
/// SEC-1 fix: validates input size to prevent decompression bombs.
/// SEC-2 fix: validates header format and prevents integer overflow.
/// The lz4 crate's `block::compress(..., prepend_size=true)` writes the
/// uncompressed size as the first 4 bytes of the output (little-endian u32),
/// which the matching `block::decompress(data, None)` reads back from src[0..4].
/// The size prefix is at the START, not the end (the end is the last bytes
/// of the literal/match stream).
///
/// # Errors
///
/// Returns `PyOSError` if:
/// - Input is shorter than 4 bytes (missing LZ4 size prefix)
/// - The declared uncompressed size exceeds 256 MiB bomb-prevention cap
/// - The compressed data length is inconsistent with header (non-zero size needs data)
/// - The LZ4 decompressor fails (corrupt input, mismatched size)
pub fn decompress(data: &[u8]) -> PyResult<Vec<u8>> {
    // Validate: block data needs at least 4 bytes header
    if data.len() < 4 {
        return Err(exceptions::PyOSError::new_err(
            "Input too short: LZ4 data must be at least 4 bytes".to_string(),
        ));
    }

    // Read uncompressed size from LZ4 block format (first 4 bytes, little-endian u32).
    let uncompressed_size = u32::from_le_bytes([data[0], data[1], data[2], data[3]]);

    // SEC-2 fix: validate against bomb-prevention cap.
    // Zero size IS valid — it represents genuinely empty input (e.g. my_compress(b"")).
    // Use explicit constant to avoid shift calculation errors.
    const MAX_DECOMPRESS_SIZE: u32 = 256 * 1024 * 1024; // 256 MiB
    if uncompressed_size > MAX_DECOMPRESS_SIZE {
        return Err(exceptions::PyOSError::new_err(format!(
            "Decompression size limit exceeded: declared size {uncompressed_size} bytes exceeds maximum {MAX_DECOMPRESS_SIZE} bytes (256 MiB)"
        )));
    }

    // For non-zero sizes, ensure compressed data has at least some content
    // (header + at least 1 byte of compressed data is reasonable minimum).
    // Zero-size (empty input round-trip) is allowed with just the 4-byte header.
    if uncompressed_size > 0 && data.len() < 5 {
        return Err(exceptions::PyOSError::new_err(
            "Invalid LZ4 block: missing compressed data after header".to_string(),
        ));
    }

    let decompressed =
        block::decompress(data, None).map_err(|e| exceptions::PyOSError::new_err(e.to_string()))?;
    Ok(decompressed)
}

#[pyfunction]
/// Estimate token count using regex pattern.
/// Cached via `OnceLock` to avoid per-call regex compilation.
///
/// # Errors
///
/// Currently infallible — the underlying `re.find_iter` cannot fail.
/// The `Result` return is kept for forward compatibility with future
/// error paths (e.g. metrics collection).
///
/// # Panics
///
/// Panics if the token regex fails to compile. The pattern `\b\w+\b`
/// is a constant and the panic should never occur in practice.
pub fn estimate_tokens(text: &str) -> PyResult<usize> {
    static TOKEN_PATTERN: OnceLock<Regex> = OnceLock::new();
    let re =
        TOKEN_PATTERN.get_or_init(|| Regex::new(r"\b\w+\b").expect("token regex should compile"));
    let count = re.find_iter(text).count();
    Ok(count)
}

#[pyfunction]
/// Get compression statistics.
///
/// Returns a dict with `original_size`, `compressed_size`, `ratio`,
/// `saved_bytes`, `saved_percent`.
///
/// # Errors
///
/// Returns `PyValueError` if the Python dict conversion fails.
#[allow(clippy::cast_precision_loss)] // byte sizes fit in 52-bit mantissa up to ~9 PB
pub fn get_stats(compressed: &[u8], original: &[u8]) -> PyResult<Py<PyAny>> {
    let original_size = original.len() as f64;
    let compressed_size = compressed.len() as f64;
    // F8: zero denominators must yield finite 0.0, not NaN / -Infinity
    // (downstream json.dumps(..., allow_nan=False) would raise on them).
    let ratio = if compressed_size > 0.0 {
        original_size / compressed_size
    } else {
        0.0
    };
    let saved = original_size - compressed_size;
    let percentage = if original_size > 0.0 {
        (saved / original_size) * 100.0
    } else {
        0.0
    };

    Python::attach(|py| {
        let dict = pyo3::types::PyDict::new(py);
        dict.set_item("original_size", original_size)?;
        dict.set_item("compressed_size", compressed_size)?;
        dict.set_item("ratio", ratio)?;
        dict.set_item("saved_bytes", saved)?;
        dict.set_item("saved_percent", percentage)?;
        Ok(dict.into())
    })
}

#[pyfunction]
#[pyo3(signature = (serialized_data, level = 9))]
/// Compress already-serialized data.
///
/// Thin wrapper over [`my_compress`] for naming symmetry with
/// [`deserialize_compressed`].
///
/// # Errors
///
/// Propagates any `PyOSError` from [`my_compress`] (allocation failure,
/// input too large for LZ4 block format).
pub fn serialize_compressed(serialized_data: &[u8], level: i32) -> PyResult<Vec<u8>> {
    my_compress(serialized_data, level)
}

#[pyfunction]
/// Decompress data back to serialized form.
///
/// Thin wrapper over [`decompress`] for naming symmetry with
/// [`serialize_compressed`].
///
/// # Errors
///
/// Propagates any `PyOSError` from [`decompress`] (input < 4 bytes,
/// declared size > 256 MiB, LZ4 decompression failure).
pub fn deserialize_compressed(data: &[u8]) -> PyResult<Vec<u8>> {
    decompress(data)
}

/// Convert passive voice to active voice using regex patterns.
/// Handles three passive constructions:
///   - "The X was V-ed by Z"   → "Z V-ed the X"     (singular, simple past)
///   - "The X were V-ed by Z"  → "Z V-ed the X"     (plural, simple past)
///   - "The X had been V-ed by Z" → "Z had V-ed the X" (past perfect)
///
/// `unnecessary_wraps` allowed: callers expect `PyResult` for uniform
/// error propagation via `?`, even though the regex patterns are
/// compile-time constants that cannot fail at runtime.
/// `items_after_statements` allowed: grouping each `static` regex with
/// its `get_or_init` call keeps the three patterns visually colocated
/// (Pattern 1, Pattern 2, Pattern 3), which is more readable than
/// collecting all statics at the function top.
#[pyfunction]
#[allow(clippy::unnecessary_wraps, clippy::items_after_statements)]
fn transform_active_voice(text: &str) -> PyResult<String> {
    use std::sync::OnceLock;

    // Map of past participles to simple past forms (irregular verbs)
    // Uses the expanded verb_maps module (192 entries, v0.3.0)
    // Cached via OnceLock — built once, reused for all sentences.
    let verb_conjugations = verb_maps::verb_conjugation_map();

    // Helper: look up past-participle → simple past, with regular-verb fallback
    let resolve_verb = |verb_pp: &str| -> String {
        verb_conjugations.get(verb_pp).map_or_else(
            || {
                if verb_pp.ends_with("ed") && verb_pp.len() > 2 {
                    verb_pp[..verb_pp.len() - 2].to_string()
                } else {
                    verb_pp.to_string()
                }
            },
            std::string::ToString::to_string,
        )
    };

    // --- Pattern 1: "had been V-ed by" (past-perfect passive) — must run FIRST ---
    // "The documents had been signed by the manager" → "the manager had signed the documents"
    // M-2 fix: Extended to capture 2-3 word verb phrases (e.g., "carried out", "set up")
    static PATTERN_HAD_BEEN: OnceLock<Regex> = OnceLock::new();
    let had_been = PATTERN_HAD_BEEN.get_or_init(|| {
        Regex::new(r"(?i)\bThe\s+(.+?)\s+had\s+been\s+([\w\s]+?)\s+by\s+(.+)")
            .expect("PATTERN_HAD_BEEN regex should compile")
    });

    let text = had_been.replace_all(text, |caps: &regex::Captures| {
        let subject = &caps[1];
        let verb_pp = &caps[2].to_lowercase().trim().to_string();
        let agent = &caps[3];
        let verb_past = resolve_verb(verb_pp.as_str());
        let agent_trimmed = agent.trim_end_matches(['.', '!', '?']);
        format!("{agent_trimmed} had {verb_past} the {subject}")
    });

    // --- Pattern 2: "were V-ed by" (plural simple-past passive) ---
    // "The balls were thrown by John" → "John threw the balls"
    // M-2 fix: Extended to capture 2-3 word verb phrases
    static PATTERN_WERE: OnceLock<Regex> = OnceLock::new();
    let were_passive = PATTERN_WERE.get_or_init(|| {
        Regex::new(r"(?i)\bThe\s+(.+?)\s+were\s+([\w\s]+?)\s+by\s+(.+)")
            .expect("PATTERN_WERE regex should compile")
    });

    let text = were_passive.replace_all(&text, |caps: &regex::Captures| {
        let subject = &caps[1];
        let verb_pp = &caps[2].to_lowercase();
        let agent = &caps[3];
        let verb_past = resolve_verb(verb_pp.as_str());
        let agent_trimmed = agent.trim_end_matches(['.', '!', '?']);
        format!("{agent_trimmed} {verb_past} the {subject}")
    });

    // --- Pattern 3: "was V-ed by" (singular simple-past passive, original) ---
    // "The ball was thrown by John" → "John threw the ball"
    // M-2 fix: Extended to capture 2-3 word verb phrases
    static PATTERN_WAS: OnceLock<Regex> = OnceLock::new();
    let was_passive = PATTERN_WAS
        .get_or_init(|| Regex::new(r"(?i)\bThe\s+(.+?)\s+was\s+([\w\s]+?)\s+by\s+(.+)").unwrap());

    let result = was_passive.replace_all(&text, |caps: &regex::Captures| {
        let subject = &caps[1];
        let verb_pp = &caps[2].to_lowercase();
        let agent = &caps[3];
        let verb_past = resolve_verb(verb_pp.as_str());
        let agent_trimmed = agent.trim_end_matches(['.', '!', '?']);
        format!("{agent_trimmed} {verb_past} the {subject}")
    });

    Ok(result.to_string())
}

/// Normalize past-tense verbs to present tense.
///
/// `unnecessary_wraps` allowed: callers expect `PyResult` for uniform
/// error propagation via `?`, even though the regex patterns are
/// compile-time constants that cannot fail at runtime.
/// `items_after_statements` allowed: the `static` regex is colocated
/// with its `get_or_init` call for readability.
#[pyfunction]
#[allow(clippy::unnecessary_wraps, clippy::items_after_statements)]
fn normalize_present_tense(text: &str) -> PyResult<String> {
    use std::sync::OnceLock;

    // Map of simple past → present base form (reverse of the conjugation map)
    // Uses the expanded verb_maps module (220 entries, v0.3.0)
    // Cached via OnceLock — built once, reused for all sentences.
    let present_tense_map = verb_maps::present_tense_map();

    static WORD_PATTERN: OnceLock<Regex> = OnceLock::new();
    let word_pattern = WORD_PATTERN.get_or_init(|| Regex::new(r"\b(\w+)\b").unwrap());

    let result = word_pattern.replace_all(text, |caps: &regex::Captures| {
        let word = &caps[1];
        let lower = word.to_lowercase();

        // Check the present tense map (case-insensitive lookup)
        if let Some(&present) = present_tense_map.get(lower.as_str()) {
            // Preserve original capitalization
            if word.starts_with(|c: char| c.is_uppercase())
                && !lower.chars().all(char::is_uppercase)
            {
                let mut capitalized = String::with_capacity(present.len());
                let mut chars = present.chars();
                if let Some(first) = chars.next() {
                    capitalized.push(first.to_uppercase().next().unwrap_or(first));
                    capitalized.push_str(chars.as_str());
                }
                return capitalized;
            }
            return present.to_string();
        }

        // For regular verbs ending in "ed": try stripping "ed"
        // Guard: don't strip if remaining word < 3 chars (e.g., "ed" → ""),
        // or if the word ends in "eed" with stem < 4 chars (e.g., "speed" → not "spe")
        if lower.ends_with("ed") && lower.len() > 3 {
            let stem = &lower[..lower.len() - 2];
            if stem.len() >= 2 {
                // Handle "eed" words: only strip if stem is long enough (e.g., "agreed" → "agree")
                let skip_eed = lower.ends_with("eed") && stem.len() < 4;
                if !skip_eed {
                    // F5: regular "-ied" pasts restore to "-y" ("classified" →
                    // "classify", "studied" → "study"). The stem must keep >= 3
                    // chars so "tied"/"died"/"lied" (bases end in "-ie") keep
                    // the pre-existing pass-through behavior.
                    if lower.ends_with("ied") && stem.chars().count() >= 3 {
                        let base = &stem[..stem.len() - 1];
                        return format!("{base}y");
                    }

                    // For words like "included", "provided", "decided":
                    // The base form ends in "e" (include, provide, decide).
                    // Stripping "ed" loses too much ("includ"). Try stripping "d" instead.
                    // Only apply when the letter before "ded"/"ted" is a vowel.
                    // This correctly handles "sorted" → "sort" (r is consonant → skip)
                    // while handling "included" → "include" (u is vowel → strip d).
                    let second_last = if lower.len() >= 4 {
                        lower.as_bytes()[lower.len() - 4] as char
                    } else {
                        ' ' // not enough chars
                    };
                    let is_vowel = |c: char| -> bool { matches!(c, 'a' | 'e' | 'i' | 'o' | 'u') };

                    // F5: stems ending in "-eed" ("succeeded", "proceeded",
                    // "exceeded") have a base ending in "-d" that takes "-ed",
                    // so the full "ed" strip is already correct — do NOT take
                    // the ded-vowel path, which would leave "...ede".
                    let stem_is_eed = stem.ends_with("eed");
                    if !stem_is_eed
                        && ((lower.ends_with("ded") && is_vowel(second_last))
                            || (lower.ends_with("ted") && is_vowel(second_last)))
                    {
                        let e_stem = &lower[..lower.len() - 1]; // strip "d" not "ed"
                        if e_stem.len() >= 2 {
                            return e_stem.to_string();
                        }
                    }

                    // Default: simple "ed" → "" stripping
                    // Handle doubled consonants: "stopped" → "stop", "slipped" → "slip"
                    // Not doubled: "worked" → "work" (no change needed)
                    // Check for doubled consonant before "ed": stopped, slipped, grabbed
                    // Pattern: [consonant][same-consonant]ed → remove one consonant
                    // F2: guard on CHAR count, not byte length — a stem of one
                    // multibyte char (e.g. "éed" → stem "é") has byte len >= 2
                    // but only 1 char, and nth_back(1) below would unwrap None.
                    if stem.chars().count() >= 2 {
                        let last = stem.chars().last().unwrap();
                        let second_last = stem.chars().nth_back(1).unwrap();
                        // If last two chars are same consonant, remove one
                        // ("stopped" -> "stop").
                        if last == second_last
                            && last.is_ascii_lowercase()
                            && !matches!(last, 'a' | 'e' | 'i' | 'o' | 'u')
                        {
                            let base = &stem[..stem.len() - 1];
                            // F5b: "ssed"/"zzed" is ambiguous from the surface
                            // form alone: "missed" = miss + ed, but "gassed" =
                            // gas + sed; "fizzed" = fizz + ed, but "quizzed" =
                            // quiz + zed. Default to keeping the doubled stem
                            // (right for miss/cross/pass/buzz/fizz/...); only
                            // these short CVC bases really double a single s/z.
                            if matches!(last, 's' | 'z') && !matches!(base, "gas" | "quiz") {
                                return stem.to_string();
                            }
                            return base.to_string();
                        }
                    }
                    return stem.to_string();
                }
            }
        }

        word.to_string()
    });

    Ok(result.to_string())
}

/// Check logical completeness
fn is_logically_complete(text: &str) -> bool {
    use std::sync::OnceLock;
    // Simplified check: at least two words
    static PATTERN: OnceLock<Regex> = OnceLock::new();
    let pattern = PATTERN.get_or_init(|| Regex::new(r"\b\w+\b\s+\b\w+\b").unwrap());
    pattern.is_match(text)
}

// Split text into sentences based on punctuation (. ! ?)
// With basic abbreviation protection to avoid splitting on "Dr.", "U.S.A.", etc.
// Uses OnceLock to compile the abbreviation regex once.
fn split_into_sentences(text: &str) -> Vec<String> {
    use std::sync::OnceLock;

    static ABBREVIATION_PATTERN: OnceLock<Regex> = OnceLock::new();
    let abbr_re = ABBREVIATION_PATTERN.get_or_init(|| {
        Regex::new(
            r"(?i)\b(dr|mr|mrs|ms|prof|sr|jr|st|ave|blvd|etc|vs|inc|ltd|co|dept|est|govt|jan|feb|mar|apr|jun|jul|aug|sep|oct|nov|dec|u\.s\.?a?|e\.g|i\.e|al)\.$"
        ).unwrap()
    });

    let mut sentences = Vec::new();
    let mut current = String::new();
    let mut chars = text.chars().peekable();

    while let Some(c) = chars.next() {
        current.push(c);

        // Check for sentence-ending punctuation followed by space or end of string
        if c == '.' || c == '!' || c == '?' {
            // Abbreviation check: if the word before '.' is a known abbreviation, don't split
            if c == '.' {
                let trimmed = current.trim();
                if abbr_re.is_match(trimmed) {
                    continue; // Not a sentence boundary
                }
            }

            // Look ahead: if next char is whitespace/end, this is a sentence boundary
            match chars.peek() {
                Some(&next) if next.is_whitespace() => {
                    let trimmed = current.trim();
                    // If sentence ends with "..." followed by more text, treat as
                    // mid-ellipsis and don't split (e.g. "Hello... This" → one sentence)
                    if trimmed.ends_with("...") {
                        continue; // keep accumulating — ellipsis is not a terminal boundary
                    }
                    sentences.push(trimmed.to_string());
                    current.clear();
                    while let Some(_ws) = chars.next_if(|c| c.is_whitespace()) {}
                }
                None => {
                    sentences.push(current.trim().to_string());
                    current.clear();
                }
                _ => {
                    // Not a boundary (e.g., part of "..." or decimal number)
                }
            }
        }
    }

    // Add any remaining text as a sentence
    if !current.trim().is_empty() {
        sentences.push(current.trim().to_string());
    }

    sentences
}

// Remove articles (the, a, an) from text
// Short sentences where removal would produce <3 words are preserved unchanged
fn remove_articles(text: &str) -> String {
    use std::sync::OnceLock;

    static ARTICLE_PATTERN: OnceLock<Regex> = OnceLock::new();
    static SPACE_PATTERN: OnceLock<Regex> = OnceLock::new();
    let pattern = ARTICLE_PATTERN.get_or_init(|| Regex::new(r"(?i)\b(this|the|a|an)\b").unwrap());
    let collapse_spaces = SPACE_PATTERN.get_or_init(|| Regex::new(r"\s+").unwrap());

    // Split into words to check length
    let words: Vec<&str> = text.split_whitespace().collect();
    let word_count = words.len();

    // Count articles that would be removed
    let article_count = words.iter().filter(|w| pattern.is_match(w)).count();

    // If removal would leave less than 3 words, preserve unchanged
    if word_count - article_count < 3 {
        return text.to_string();
    }

    // Apply article removal with acronym guard
    let result = pattern
        .replace_all(text, |caps: &regex::Captures| {
            let word = caps.get(0).unwrap().as_str();
            // Acronym protection: skip removal if word is fully uppercase (e.g., "THE" in "THE API")
            if word.chars().all(char::is_uppercase) {
                word.to_string()
            } else {
                String::new()
            }
        })
        .to_string();

    // Collapse multiple spaces into single space
    let result = collapse_spaces.replace_all(&result, " ").to_string();

    // Trim extra spaces left by removal
    result.trim().to_string()
}

// Expand English contractions into full forms (e.g., "don't" → "do not").
// Must run early so downstream rules can process the expanded forms.
// Uses OnceLock static cache to compile regexes once (not 63× per call).
fn expand_contractions(text: &str) -> String {
    use std::sync::OnceLock;

    static CONTRACTION_REGEXES: OnceLock<Vec<(regex::Regex, &'static str)>> = OnceLock::new();
    let regexes = CONTRACTION_REGEXES.get_or_init(|| {
        const PAIRS: &[(&str, &str)] = &[
            // ── n't contractions ──
            ("don't", "do not"),
            ("doesn't", "does not"),
            ("didn't", "did not"),
            ("won't", "will not"),
            ("wouldn't", "would not"),
            ("can't", "cannot"),
            ("couldn't", "could not"),
            ("shouldn't", "should not"),
            ("mightn't", "might not"),
            ("mustn't", "must not"),
            ("isn't", "is not"),
            ("aren't", "are not"),
            ("wasn't", "was not"),
            ("weren't", "were not"),
            ("hasn't", "has not"),
            ("haven't", "have not"),
            ("hadn't", "had not"),
            ("needn't", "need not"),
            ("daren't", "dare not"),
            // ── 's contractions ──
            ("it's", "it is"),
            ("he's", "he is"),
            ("she's", "she is"),
            ("that's", "that is"),
            ("what's", "what is"),
            ("there's", "there is"),
            ("who's", "who is"),
            ("here's", "here is"),
            ("where's", "where is"),
            ("how's", "how is"),
            ("let's", "let us"),
            // ── 'm / 're / 've ──
            ("i'm", "i am"),
            ("we're", "we are"),
            ("they're", "they are"),
            ("you're", "you are"),
            ("i've", "i have"),
            ("we've", "we have"),
            ("they've", "they have"),
            ("you've", "you have"),
            // ── 'll ──
            ("i'll", "i will"),
            ("we'll", "we will"),
            ("they'll", "they will"),
            ("you'll", "you will"),
            ("he'll", "he will"),
            ("she'll", "she will"),
            ("it'll", "it will"),
            ("that'll", "that will"),
            // ── 'd ──
            ("i'd", "i would"),
            ("we'd", "we would"),
            ("they'd", "they would"),
            ("you'd", "you would"),
            ("he'd", "he would"),
            ("she'd", "she would"),
            ("it'd", "it would"),
            // ── Informal ──
            ("gonna", "going to"),
            ("wanna", "want to"),
            ("gotta", "got to"),
            ("kinda", "kind of"),
            ("sorta", "sort of"),
            ("outta", "out of"),
            ("oughta", "ought to"),
            ("lemme", "let me"),
            ("gimme", "give me"),
            ("dunno", "do not know"),
            ("cmon", "come on"),
            // F6: ("cos", "because") removed — "cos" is the cosine function
            // in math text; expanding it to "because" made
            // eliminate_connectives delete it entirely.
        ];
        PAIRS
            .iter()
            .map(|(c, e)| {
                let pattern = format!(r"(?i)\b{}\b", regex::escape(c));
                (regex::Regex::new(&pattern).unwrap(), *e)
            })
            .collect()
    });

    let mut result = text.to_string();
    for (re, expansion) in regexes {
        result = re.replace_all(&result, *expansion).to_string();
    }
    result
}

// Remove copular "be" verbs (is, are, was, were, am, be, been, being) from text
fn remove_copular_be(text: &str) -> String {
    use std::sync::OnceLock;

    static BE_PATTERN: OnceLock<Regex> = OnceLock::new();
    static SPACE_PATTERN: OnceLock<Regex> = OnceLock::new();
    let be_verb_pattern = BE_PATTERN
        .get_or_init(|| Regex::new(r"(?i)\b(is|are|was|were|am|be|been|being)\b").unwrap());
    let re_spaces = SPACE_PATTERN.get_or_init(|| Regex::new(r"\s+").unwrap());

    let words: Vec<&str> = text.split_whitespace().collect();
    let word_count = words.len();

    // Count "be" verbs that would be removed
    let be_count = words.iter().filter(|w| be_verb_pattern.is_match(w)).count();

    // If removal would leave less than 2 words, preserve unchanged
    if word_count - be_count < 2 {
        return text.to_string();
    }

    let result = be_verb_pattern
        .replace_all(text, |caps: &regex::Captures| {
            let word = caps.get(0).unwrap().as_str();
            // Acronym protection: skip removal if word is fully uppercase (e.g., IS, BE, AM)
            if word.chars().all(char::is_uppercase) {
                return word.to_string();
            }
            String::new()
        })
        .to_string();
    // Collapse multiple spaces
    re_spaces.replace_all(&result, " ").trim().to_string()
}

// Remove intensifiers (very, extremely, quite, rather, really, somewhat)
// Short sentences where removal would produce <3 words are preserved unchanged
fn remove_intensifiers(text: &str) -> String {
    use std::sync::OnceLock;

    static INTENSIFIER_PATTERN: OnceLock<Regex> = OnceLock::new();
    static SPACE_PATTERN: OnceLock<Regex> = OnceLock::new();
    let pattern = INTENSIFIER_PATTERN.get_or_init(|| {
        Regex::new(r"(?i)\b(very|extremely|quite|rather|really|somewhat)\b").unwrap()
    });
    let collapse_spaces = SPACE_PATTERN.get_or_init(|| Regex::new(r"\s+").unwrap());

    // Split into words to check length
    let words: Vec<&str> = text.split_whitespace().collect();
    let word_count = words.len();

    // Count intensifiers that would be removed
    let intensifier_count = words.iter().filter(|w| pattern.is_match(w)).count();

    // If removal would leave less than 3 words, preserve unchanged
    if word_count - intensifier_count < 3 {
        return text.to_string();
    }

    // Apply intensifier removal with acronym guard
    let result = pattern
        .replace_all(text, |caps: &regex::Captures| {
            let word = caps.get(0).unwrap().as_str();
            // Acronym protection: skip removal if word is fully uppercase
            if word.chars().all(char::is_uppercase) {
                word.to_string()
            } else {
                String::new()
            }
        })
        .to_string();

    // Collapse multiple spaces into single space
    let result = collapse_spaces.replace_all(&result, " ").to_string();

    // Trim extra spaces
    result.trim().to_string()
}

// Remove connectives (coordinating/subordinating conjunctions and transition words)
// Replaces with space to prevent word merging (case-insensitive)
// Covers: because, however, therefore, but, and, or, although, since, unless, while, whereas, then, thus
fn eliminate_connectives(text: &str) -> String {
    use std::sync::OnceLock;

    static CONNECTIVE_PATTERN: OnceLock<Regex> = OnceLock::new();
    static SPACE_PATTERN: OnceLock<Regex> = OnceLock::new();
    let pattern = CONNECTIVE_PATTERN.get_or_init(|| {
        Regex::new(r"(?i)\s*\b(because|however|therefore|but|and|or|although|since|unless|while|whereas|then|thus)\b,?\s*").unwrap()
    });
    let collapse_spaces = SPACE_PATTERN.get_or_init(|| Regex::new(r"\s+").unwrap());

    // I-7 (Cycle 2) fix: the non-guard branch was returning "" (removing the
    // connective AND its surrounding spaces), which CAUSED word merging:
    //   "Use index because query slow" → "Use indexquery slow"
    //   "However the system is slow"   → "system slow"  (lost word "However")
    //   "query runs fast but uses mem" → "query runs fastuses memory"
    // The function's stated purpose is to PREVENT word merging, so the
    // non-guard path must preserve word boundaries. Fix: return a single
    // space, then collapse runs of whitespace via SPACE_PATTERN.
    //
    // BUG-C1 fix (still in place): the acronym guard returns the FULL original
    // match (including surrounding whitespace) when the guard fires, so
    // uppercase connectives like "AND" in "FOO AND BAR" are preserved verbatim
    // and the surrounding spaces survive intact.
    //
    // I-8 (Cycle 4 / 2026-06-05) fix: the acronym guard previously did
    // `word.chars().all(|c| c.is_uppercase())` on the trimmed match. When
    // the regex captured a trailing comma (the `,?` in the pattern), the
    // trimmed word was "AND," — and `,` is not uppercase, so the guard did
    // NOT fire and the uppercase connective was stripped:
    //   "AND,"      → ""      (E43)
    //   "AND,but"   → ""      (E38)
    //   "FOO AND, BAR" → "FOO BAR"  (E47)
    // Fix: check uppercase only on the ALPHABETIC portion of the word.
    // This makes the guard robust against any trailing/embedded punctuation
    // the `,?` or surrounding `\s*` might capture.
    let result = pattern
        .replace_all(text, |caps: &regex::Captures| {
            let full_match = caps.get(0).unwrap().as_str();
            let word = full_match.trim();
            // Acronym protection: skip removal if the alphabetic portion of
            // the word is fully uppercase (e.g., "AND" in "FOO AND BAR" or
            // "AND," in "FOO AND, BAR").
            let alpha: String = word.chars().filter(|c| c.is_alphabetic()).collect();
            if !alpha.is_empty() && alpha.chars().all(char::is_uppercase) {
                full_match.to_string()
            } else {
                " ".to_string()
            }
        })
        .to_string();

    collapse_spaces.replace_all(&result, " ").trim().to_string()
}

// Enforce word limit (2-5 words)
// Truncate sentences longer than 5 words by splitting on commas
fn enforce_word_limit(text: &str) -> String {
    let words: Vec<&str> = text.split_whitespace().collect();
    let word_count = words.len();

    // If already within limit, return as is
    if word_count <= 5 {
        return text.to_string();
    }

    // F4: a truncated sentence loses the terminal punctuation (it was
    // attached to a dropped word), which merges two sentences into a run-on
    // at the join. Remember it and re-attach it to the truncated result.
    let terminal = text
        .trim_end()
        .chars()
        .last()
        .filter(|c| matches!(c, '.' | '!' | '?'));
    let with_terminal = |s: &str| -> String {
        match terminal {
            Some(c) if !s.ends_with(c) => format!("{s}{c}"),
            _ => s.to_string(),
        }
    };

    // Try to split on commas first
    if text.contains(',') {
        // Take the first clause (before the first comma)
        if let Some((first_part, _)) = text.split_once(',') {
            let first_words: Vec<&str> = first_part.split_whitespace().collect();
            if first_words.len() >= 2 && first_words.len() <= 5 {
                return with_terminal(first_part.trim());
            }
        }
    }

    // If no comma or comma split didn't give good length, take first 5 words
    let mut result_words = Vec::new();
    for word in words {
        if result_words.len() < 5 {
            result_words.push(word);
        } else {
            break;
        }
    }

    with_terminal(&result_words.join(" "))
}

/// Handle pronoun ambiguity (SPEC Rule 8)
/// Keeps short pronouns when unambiguous; replaces with preceding noun when ambiguous.
/// Simplified v1: handles "it" — if previous sentence has 2+ noun-like words (>3 chars),
/// replace "it" with the most recent one.
fn resolve_pronouns(sentences: &mut [String]) {
    let pronouns = ["it", "they", "them", "this", "that"];
    let stop_words = [
        "the",
        "a",
        "an",
        "this",
        "that",
        "these",
        "those",
        "is",
        "was",
        "are",
        "were",
        "be",
        "been",
        "being",
        "have",
        "has",
        "had",
        "do",
        "does",
        "did",
        "will",
        "would",
        "could",
        "should",
        "may",
        "might",
        "can",
        "shall",
        "not",
        "no",
        "nor",
        "but",
        "if",
        "or",
        "and",
        "because",
        "however",
        "therefore",
        "very",
        "extremely",
        "quite",
        "rather",
        "really",
        "somewhat",
    ];

    let is_noun = |word: &str| -> bool {
        let lower = word.trim_end_matches(['.', ',', '!', '?']).to_lowercase();
        lower.len() > 3 && !stop_words.contains(&lower.as_str())
    };

    for i in 1..sentences.len() {
        let prev_words: Vec<&str> = sentences[i - 1].split_whitespace().collect();
        let current_sentence = sentences[i].clone();
        let current_words: Vec<&str> = current_sentence.split_whitespace().collect();

        // Find nouns in previous sentence (candidates for pronoun reference)
        let noun_candidates: Vec<&str> =
            prev_words.iter().filter(|w| is_noun(w)).copied().collect();

        // Collect ALL pronoun positions that need replacement (BUG-2 fix: was only first)
        let pronoun_indices: Vec<usize> = current_words
            .iter()
            .enumerate()
            .filter(|(_, word)| {
                let clean = (*word)
                    .trim_end_matches(['.', ',', '!', '?'])
                    .to_lowercase();
                pronouns.contains(&clean.as_str()) && noun_candidates.len() >= 2
            })
            .map(|(j, _)| j)
            .collect();

        if !pronoun_indices.is_empty() {
            if let Some(last_noun) = noun_candidates.last() {
                let replacement = last_noun.trim_end_matches(['.', ',', '!', '?']);
                let new_words: Vec<String> = current_words
                    .iter()
                    .enumerate()
                    .map(|(j, w)| {
                        if pronoun_indices.contains(&j) {
                            replacement.to_string()
                        } else {
                            w.to_string()
                        }
                    })
                    .collect();
                sentences[i] = new_words.join(" ");
            }
        }
    }
}

// Apply selected Caveman compression rules based on strategy.
// When strategy is None, applies ALL rules (full pipeline).
fn apply_caveman_rules(text: &str, strategy: Option<&HashSet<&str>>) -> PyResult<String> {
    // 1. Split into sentences (if multiple)
    let sentences = split_into_sentences(text);
    // Resolve pronoun ambiguity — operates on sentence list before loop
    let mut sentences = sentences;
    if strategy.is_none_or(|s| s.contains("resolve_pronouns")) {
        resolve_pronouns(&mut sentences);
    }
    let mut processed_sentences = Vec::new();

    for sentence in &sentences {
        let mut result = sentence.clone();

        // Contraction expansion — runs first so pipeline processes full forms
        if strategy.is_none_or(|s| s.contains("expand_contractions")) {
            result = expand_contractions(&result);
        }

        // Active voice transformation
        if strategy.is_none_or(|s| s.contains("active_voice")) {
            result = transform_active_voice(&result)?;
        }

        // Present tense normalization
        if strategy.is_none_or(|s| s.contains("present_tense")) {
            result = normalize_present_tense(&result)?;
        }

        // Remove articles — runs first (highest min-word guard: 3)
        if strategy.is_none_or(|s| s.contains("remove_articles")) {
            result = remove_articles(&result);
        }

        // Remove intensifiers — runs before be_removal (min-word guard: 3)
        if strategy.is_none_or(|s| s.contains("remove_intensifiers")) {
            result = remove_intensifiers(&result);
        }

        // Remove copular "be" verbs (is, are, was, were, am, be, been, being)
        // Runs after articles+intensifiers so higher-guard rules fire when word count is highest
        if strategy.is_none_or(|s| s.contains("remove_copular_be")) {
            result = remove_copular_be(&result);
        }

        // Remove connectives
        if strategy.is_none_or(|s| s.contains("eliminate_connectives")) {
            result = eliminate_connectives(&result);
        }

        // Enforce word limit
        if strategy.is_none_or(|s| s.contains("word_limit_5")) {
            result = enforce_word_limit(&result);
        }

        // F1: a sentence that compresses to fewer than 2 words (a heading,
        // "Go.", an emoji-only line) passes through instead of aborting the
        // whole call. F1b: a sentence that compresses to NOTHING keeps its
        // original text instead of being dropped (dropping it lost content
        // and could even make the whole-document check below raise).
        if result.trim().is_empty() {
            processed_sentences.push(sentence.clone());
        } else {
            processed_sentences.push(result);
        }
    }

    // Join sentences back together
    let joined = processed_sentences.join(" ");

    // Check logical completeness (at least 2 words) on the WHOLE result:
    // a too-short WHOLE document still raises as before, but a single short
    // sentence inside a larger document no longer aborts the call (F1).
    let min_words = 2;
    let word_count = joined.split_whitespace().count();
    if word_count < min_words {
        return Err(crate::error::CompressionError::TooShort(joined).into_pyerr());
    }

    Ok(joined)
}

/// Full-pipeline compress — all 9 rules (default, unchanged behavior).
///
/// # Errors
///
/// Returns `CompressionError::TooShort` (as `PyValueError`) if the
/// compressed result has fewer than 2 words (logical-completeness check).
/// Active-voice transform errors propagate as `PyValueError` if the
/// regex fails to match expected passive patterns.
#[pyfunction]
#[pyo3(signature = (text))]
pub fn compress(text: &str) -> PyResult<String> {
    apply_caveman_rules(text, None)
}

/// Adaptive compress — auto-classifies text and selects optimal rule subset.
///
/// Same error contract as [`compress`].
///
/// # Errors
///
/// Returns `CompressionError::TooShort` (as `PyValueError`) if the
/// compressed result has fewer than 2 words.
#[pyfunction]
#[pyo3(signature = (text))]
pub fn compress_adaptive(text: &str) -> PyResult<String> {
    use crate::classifier::{classify, recommended_strategy};
    let text_type = classify(text);
    let strategy_names = recommended_strategy(text_type);
    let strategy: HashSet<&str> = strategy_names.iter().copied().collect();
    apply_caveman_rules(text, Some(&strategy))
}

/// Preprocess text by applying active voice, present tense, and logical completeness checks.
///
/// # Errors
///
/// Returns `CompressionError::TooShort` (as `PyValueError`) if the result
/// fails the logical-completeness check (fewer than 2 words after transform).
/// Active-voice transform errors propagate as `PyValueError`.
#[pyfunction]
#[pyo3(signature = (text))]
pub fn preprocess_text(text: &str) -> PyResult<String> {
    let mut result = String::from(text);

    // Transform to active voice (agent verb_past the subject)
    result = transform_active_voice(&result)?;

    // Check logical completeness
    if !is_logically_complete(&result) {
        return Err(crate::error::CompressionError::TooShort(result).into_pyerr());
    }

    Ok(result)
}

#[pymodule]
fn rust_cave_001(
    _py: Python,
    module: &pyo3::prelude::Bound<'_, pyo3::types::PyModule>,
) -> PyResult<()> {
    use crate::{
        compress, decompress, deserialize_compressed, estimate_tokens, get_stats, my_compress,
        preprocess_text, serialize_compressed,
    };
    module.add_function(wrap_pyfunction!(my_compress, module)?)?;
    module.add_function(wrap_pyfunction!(decompress, module)?)?;
    module.add_function(wrap_pyfunction!(estimate_tokens, module)?)?;
    module.add_function(wrap_pyfunction!(get_stats, module)?)?;
    module.add_function(wrap_pyfunction!(serialize_compressed, module)?)?;
    module.add_function(wrap_pyfunction!(deserialize_compressed, module)?)?;
    module.add_function(wrap_pyfunction!(preprocess_text, module)?)?;
    module.add_function(wrap_pyfunction!(compress, module)?)?;
    module.add_function(wrap_pyfunction!(compress_adaptive, module)?)?;
    module.add_function(wrap_pyfunction!(normalize_present_tense, module)?)?;
    module.add_function(wrap_pyfunction!(classifier::classify_text, module)?)?;
    module.add_function(wrap_pyfunction!(
        classifier::recommended_strategy_for_text,
        module
    )?)?;
    module.add("__version__", env!("CARGO_PKG_VERSION"))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_is_logically_complete() {
        assert!(is_logically_complete("Hello world"));
        assert!(!is_logically_complete(""));
        assert!(!is_logically_complete("Hello"));
        assert!(!is_logically_complete("a"));
        assert!(is_logically_complete("Testing logical completeness here"));
    }

    #[test]
    fn test_remove_articles() {
        let result1 = remove_articles("The database needs an index");
        assert!(!result1.to_lowercase().contains("the"));

        let result2 = remove_articles("An apple a day");
        assert!(!result2.contains("an "));
        assert!(result2.contains("a day"));

        let result3 = remove_articles("A test");
        assert_eq!(result3, "A test");

        let result4 = remove_articles("A big apple a day keeps the doctor");
        assert!(!result4.contains(" a "));
        assert!(!result4.contains(" A "));
        assert!(!result4.contains(" the "));
    }

    #[test]
    fn test_remove_articles_acronym_guard() {
        // Uppercase "THE" (acronym) must NOT be stripped
        let r1 = remove_articles("THE API handles requests efficiently");
        assert!(
            r1.contains("THE"),
            "uppercase THE should be preserved: {r1}"
        );
        assert!(r1.contains("API"));

        // Mixed-case "The" (article) should still be stripped
        let r2 = remove_articles("The ball was thrown by John");
        assert!(!r2.to_lowercase().contains("the "));

        // Lowercase articles still stripped normally
        let r3 = remove_articles("the quick brown fox");
        assert!(!r3.contains("the"));
    }

    #[test]
    fn test_remove_intensifiers_acronym_guard() {
        // Uppercase intensifiers should be preserved (no false positive)
        let r1 = remove_intensifiers("This is VERY important");
        assert!(
            r1.contains("VERY"),
            "uppercase VERY should be preserved: {r1}"
        );
        assert!(r1.contains("important"));

        // Lowercase still stripped
        let r2 = remove_intensifiers("The extremely fast query");
        assert!(!r2.contains("extremely"));
    }

    #[test]
    fn test_eliminate_connectives_acronym_guard() {
        // Uppercase "AND" (acronym like ANDROID) should NOT be stripped
        let r1 = eliminate_connectives("ANDROID is the OS");
        assert!(r1.contains("ANDROID"), "ANDROID should be preserved: {r1}");

        // Uppercase "OR" (acronym) should NOT be stripped
        let r2 = eliminate_connectives("XOR is bitwise or");
        assert!(r2.contains("XOR"), "XOR should be preserved: {r2}");

        // Lowercase connectives still stripped
        let r3 = eliminate_connectives("Use index because query slow");
        assert!(!r3.contains("because"));

        // BUG-C1 regression: uppercase connective "AND" (surrounded by spaces)
        // must NOT be stripped AND must NOT collapse the surrounding whitespace.
        // Previous bug: the acronym guard called `.trim()` on the matched span
        // and returned the trimmed word, losing the leading/trailing spaces
        // and producing "FOOANDBAR" instead of preserving "FOO AND BAR".
        let r4 = eliminate_connectives("FOO AND BAR");
        assert_eq!(r4, "FOO AND BAR", "uppercase AND must preserve spacing");

        let r5 = eliminate_connectives("XOR BUT Y"); // mix of upper & upper
        assert_eq!(r5, "XOR BUT Y", "uppercase BUT must preserve spacing");
    }

    #[test]
    fn test_transform_active_voice() {
        let result = transform_active_voice("The ball was thrown by John").unwrap();
        assert!(result.contains("John"));
        assert!(result.contains("threw"));
        assert!(result.contains("the"));
    }

    #[test]
    fn test_transform_active_voice_were() {
        // Plural passive: "The balls were thrown by John" → "John threw the balls"
        let result = transform_active_voice("The balls were thrown by John").unwrap();
        assert!(result.contains("John"), "agent should appear: {result}");
        assert!(
            result.contains("threw"),
            "verb should be conjugated: {result}"
        );
        assert!(
            result.contains("the balls"),
            "plural subject preserved: {result}"
        );
    }

    #[test]
    fn test_transform_active_voice_had_been() {
        // Past-perfect passive: "The documents had been signed by the manager" → "the manager had sign the documents"
        // Note: resolve_verb returns the base/present form ("sign" from "signed"), not past tense
        let result =
            transform_active_voice("The documents had been signed by the manager").unwrap();
        assert!(result.contains("manager"), "agent should appear: {result}");
        assert!(
            result.contains("had sign"),
            "should use past perfect with base verb: {result}"
        );
        assert!(
            result.contains("the documents"),
            "subject preserved: {result}"
        );
    }

    #[test]
    fn test_transform_active_voice_were_irregular() {
        // Irregular verb: "The songs were sung by the choir" → "the choir sang the songs"
        let result = transform_active_voice("The songs were sung by the choir").unwrap();
        assert!(result.contains("choir"), "agent should appear: {result}");
        assert!(
            result.contains("sang"),
            "irregular verb should be conjugated: {result}"
        );
    }

    #[test]
    fn test_transform_active_voice_had_been_irregular() {
        // Irregular past-perfect: "The city had been built by the emperor" → "the emperor had built the city"
        // verb_conjugation_map maps pp→simple-past: "built" → "built"
        let result = transform_active_voice("The city had been built by the emperor").unwrap();
        assert!(result.contains("emperor"), "agent should appear: {result}");
        assert!(
            result.contains("had built"),
            "should use past perfect with simple past verb: {result}"
        );
    }

    /// Diagnostic test for the shrunk PP→SP data fix.
    /// With the fix at `verb_maps.rs:182` ("shrunk" → "shrank"), this should
    /// transform "was shrunk by" → "shrank" in the active voice output.
    /// Pre-fix the output would contain "shrunk" (self-map).
    #[test]
    fn test_transform_active_voice_shrunk_diagnostic() {
        let result = transform_active_voice("The package was shrunk by the cold").unwrap();
        eprintln!("transform_active_voice('The package was shrunk by the cold') = {result:?}");
        assert!(
            result.contains("shrank"),
            "Expected 'shrank' in result (post-fix), got: {result}"
        );
    }

    #[test]
    fn test_expand_contractions() {
        assert_eq!(expand_contractions("don't"), "do not");
        assert_eq!(expand_contractions("can't"), "cannot");
        assert_eq!(expand_contractions("won't"), "will not");
        assert_eq!(expand_contractions("it's"), "it is");
        assert_eq!(expand_contractions("i'm"), "i am");
        assert_eq!(expand_contractions("they're"), "they are");
        assert_eq!(expand_contractions("i've"), "i have");
        assert_eq!(expand_contractions("he'll"), "he will");
        assert_eq!(expand_contractions("she'd"), "she would");
        assert_eq!(expand_contractions("we'd have"), "we would have");
        // No-op for regular text
        assert_eq!(expand_contractions("hello world"), "hello world");
        // Case handling — lowercase match (function is case-sensitive)
        assert_eq!(expand_contractions("Don't"), "do not");
        assert_eq!(expand_contractions("I'm here"), "i am here");
    }

    #[test]
    fn test_expand_contractions_edge_cases() {
        // Unicode — accented chars: function uses ASCII patterns, they pass through
        assert_eq!(expand_contractions("café's good"), "café's good"); // no ASCII match
                                                                       // Possessive 's — correctly NOT matched (only specific forms listed)
        assert_eq!(expand_contractions("cat's tail"), "cat's tail");
        // Multi-contraction sentence
        assert_eq!(
            expand_contractions("I don't think it's working"),
            "I do not think it is working"
        );
        // Empty/near-empty
        assert_eq!(expand_contractions(""), "");
        assert_eq!(expand_contractions("x"), "x");
        // Numbers with apostrophes
        assert_eq!(expand_contractions("'80s"), "'80s"); // no match
                                                         // Already expanded
        assert_eq!(expand_contractions("do not"), "do not");
    }

    #[test]
    fn test_remove_intensifiers() {
        let result = remove_intensifiers("The extremely fast query");
        assert!(!result.contains("extremely"));

        // Short sentence protection
        assert_eq!(remove_intensifiers("very fast"), "very fast");

        // Normal removal in long sentence
        let result2 = remove_intensifiers("This is a really fast system indeed");
        assert!(!result2.contains("really"));
    }

    #[test]
    fn test_eliminate_connectives() {
        assert!(!eliminate_connectives("Use index because query slow").contains("because"));
        assert!(!eliminate_connectives("However the system is slow.").contains("however"));
        assert!(!eliminate_connectives("Query slow therefore use index").contains("therefore"));
        assert!(!eliminate_connectives("Index helps but uses space").contains("but"));
        // No word merging
        assert!(!eliminate_connectives("raining therefore we").contains("rainingtherefore"));
    }

    /// I-7 (Cycle 2) regression: removing a lowercase connective must NOT
    /// cause word merging. The function's stated purpose is to PREVENT word
    /// merging. Pre-fix behaviour returned "" for the non-guard branch,
    /// which also stripped the leading/trailing spaces:
    ///   "Use index because query slow" → "Use indexquery slow"   (BUG)
    ///   "However the system is slow"   → "system slow"            (BUG)
    ///   "query runs fast but uses mem" → "query runs fastuses memory"  (BUG)
    /// Post-fix: a single space is substituted, then runs of whitespace
    /// are collapsed. Word boundaries are preserved.
    #[test]
    fn test_eliminate_connectives_no_word_merging() {
        // Original bug case: "because" removal must leave a space between
        // "index" and "query".
        let r1 = eliminate_connectives("Use index because query slow");
        assert!(
            !r1.contains("indexquery"),
            "Word merging on 'because' removal: {r1:?}"
        );
        assert_eq!(r1, "Use index query slow");

        // "However" at the start: leading space before the first word must
        // not be eaten entirely.
        let r2 = eliminate_connectives("However the system is slow");
        assert!(
            !r2.starts_with("system"),
            "Lost the first word to leading-space stripping: {r2:?}"
        );
        assert_eq!(r2, "the system is slow");

        // Mid-sentence "but" must not glue "fast" and "uses".
        let r3 = eliminate_connectives("query runs fast but uses memory");
        assert!(
            !r3.contains("fastuses"),
            "Word merging on 'but' removal: {r3:?}"
        );
        assert_eq!(r3, "query runs fast uses memory");

        // Multiple connectives, with a trailing comma.
        let r4 = eliminate_connectives("Index helps, but uses space, therefore is slow");
        assert!(!r4.contains("but"));
        assert!(!r4.contains("therefore"));
        // Note: the regex `,?` only strips a comma that comes RIGHT AFTER the
        // connective (so ", but" → " "), not standalone commas. That's a
        // separate function's job; eliminate_connectives shouldn't claim it.
        assert!(!r4.contains("  "), "Double space left behind: {r4:?}");
        assert_eq!(r4, "Index helps, uses space, is slow");
    }

    // I-8 regression: an uppercase connective followed by a comma (the
    // regex's `,?` captures the comma as part of the match) must still
    // trigger the acronym guard. Pre-fix: `word.chars().all(is_uppercase)`
    // on "AND," failed because `,` is not uppercase, so the guard did NOT
    // fire and "AND" was stripped.
    #[test]
    fn test_eliminate_connectives_acronym_with_trailing_comma() {
        // E43: standalone "AND," must round-trip unchanged.
        let r1 = eliminate_connectives("AND,");
        assert_eq!(r1, "AND,", "uppercase AND, must survive (E43)");

        // E38: "AND,but" — AND, preserved (acronym), but stripped (lowercase).
        let r2 = eliminate_connectives("AND,but");
        assert_eq!(r2, "AND,", "AND, survives, but is stripped (E38)");

        // E47: "FOO AND, BAR" must preserve "AND," intact.
        let r3 = eliminate_connectives("FOO AND, BAR");
        assert_eq!(
            r3, "FOO AND, BAR",
            "uppercase AND, in mid-sentence must survive (E47)"
        );

        // Lowercase "and," must still be stripped (no acronym guard).
        let r4 = eliminate_connectives("foo and, bar");
        assert!(!r4.contains("and,"), "lowercase and, must be stripped");
        assert!(!r4.contains("  "), "no double spaces: {r4:?}");
        assert_eq!(r4, "foo bar");
    }

    #[test]
    fn test_enforce_word_limit() {
        assert_eq!(enforce_word_limit("short text"), "short text");
        let truncated = enforce_word_limit("This is a very long sentence that should be truncated");
        assert!(truncated.split_whitespace().count() <= 5);
        // Comma split
        let result = enforce_word_limit("Take first clause, discard the rest of this sentence");
        assert!(result.len() < 30);
    }

    #[test]
    fn test_split_into_sentences() {
        let result = split_into_sentences("Hello world. This is a test.");
        assert_eq!(result.len(), 2);
        assert_eq!(result[0], "Hello world.");
        assert_eq!(result[1], "This is a test.");

        let single = split_into_sentences("Just one sentence");
        assert_eq!(single.len(), 1);

        let empty = split_into_sentences("");
        assert!(empty.is_empty());
    }

    #[test]
    fn test_split_abbreviation_protection() {
        // Abbreviation "Dr." should NOT cause a split
        let result = split_into_sentences("Dr. Smith went to the store.");
        assert_eq!(
            result.len(),
            1,
            "Abbreviation 'Dr.' should not split: {result:?}"
        );

        // "U.S.A." should not cause splits
        let result2 = split_into_sentences("The U.S.A. is a country.");
        assert_eq!(result2.len(), 1, "'U.S.A.' should not split: {result2:?}");

        // "e.g." and "i.e." should not cause splits
        let result3 = split_into_sentences("Use tools e.g. hammers.");
        assert_eq!(result3.len(), 1, "'e.g.' should not split: {result3:?}");

        // Normal sentences still split correctly
        let result4 = split_into_sentences("First sentence. Second sentence.");
        assert_eq!(
            result4.len(),
            2,
            "Normal sentences should split: {result4:?}"
        );
    }

    // SEC-2 regression: decompress() handles empty-input round-trip correctly
    #[test]
    fn test_decompress_zero_size_roundtrip() {
        // Zero-size header from legitimate empty input should round-trip
        let compressed = my_compress(b"", 9).unwrap();
        assert!(compressed.len() >= 4, "Compressed empty should have header");
        let result = decompress(&compressed);
        assert!(
            result.is_ok(),
            "Empty round-trip should succeed: {:?}",
            result
        );
        assert!(result.unwrap().is_empty(), "Should return empty bytes");
    }

    #[test]
    fn test_decompress_malicious_huge_size_header() {
        // Craft a header claiming 300MB size (exceeds 256MB limit) - should be rejected
        let huge_size = 300u32 * 1024 * 1024; // 300 MB
        let mut malicious = huge_size.to_le_bytes().to_vec();
        malicious.push(0x00); // Add one byte of "compressed data"
        let result = decompress(&malicious);
        assert!(result.is_err(), "Huge size header should be rejected");
        let err_msg = result.unwrap_err().to_string();
        assert!(
            err_msg.contains("exceeds maximum"),
            "Error should mention size limit: {err_msg}"
        );
    }

    #[test]
    fn test_decompress_missing_compressed_data() {
        // Header with valid size but no compressed data after it
        let valid_size = 100u32.to_le_bytes().to_vec();
        let result = decompress(&valid_size);
        assert!(
            result.is_err(),
            "Missing compressed data should be rejected"
        );
        let err_msg = result.unwrap_err().to_string();
        assert!(
            err_msg.contains("missing compressed data"),
            "Error should mention missing data: {err_msg}"
        );
    }

    #[test]
    fn test_decompress_too_short_input() {
        // Input shorter than 4 bytes - should fail immediately
        let short = vec![0x00, 0x01, 0x02];
        let result = decompress(&short);
        assert!(result.is_err(), "Too short input should be rejected");
        let err_msg = result.unwrap_err().to_string();
        assert!(
            err_msg.contains("at least 4 bytes"),
            "Error should mention minimum length: {err_msg}"
        );
    }

    // SEC-3 regression: compress() must reject oversized input
    #[test]
    fn test_compress_input_size_limit() {
        // Create input larger than 256 MiB - should be rejected
        // Use a sparse allocation to avoid actually using 257MB of RAM
        let large_size = 257 * 1024 * 1024;
        let large_input = vec![0u8; large_size];
        assert_eq!(large_input.len(), large_size, "Test setup verification");

        let result = my_compress(&large_input, 9);
        assert!(result.is_err(), "Oversized input should be rejected");
        let err_msg = result.unwrap_err().to_string();
        assert!(
            err_msg.contains("Input too large"),
            "Error should mention size limit: {err_msg}"
        );
    }

    // F1 regression: a short sentence (heading, one-word line, emoji line)
    // must NOT abort the whole call. WP2 audit RED test.
    #[test]
    fn test_compress_short_headline_preserved() {
        let doc = "Overview. The database needs an index because the queries are too slow.";
        let out =
            compress(doc).expect("a one-word headline inside a document must not abort compress");
        assert!(
            out.to_lowercase().contains("overview"),
            "headline content must survive: {out:?}"
        );
        assert!(
            out.to_lowercase().contains("database"),
            "body content must survive: {out:?}"
        );

        // Same contract for the adaptive entry point (shared pipeline).
        let out_adaptive =
            compress_adaptive(doc).expect("a one-word headline must not abort compress_adaptive");
        assert!(
            out_adaptive.to_lowercase().contains("database"),
            "body content must survive adaptive path: {out_adaptive:?}"
        );
    }

    // F1 scope guard: a too-short WHOLE document still raises TooShort.
    #[test]
    fn test_compress_whole_document_too_short_still_raises() {
        let result = compress("Go.");
        assert!(result.is_err(), "single-word document must still raise");
        let err_msg = result.unwrap_err().to_string();
        assert!(
            err_msg.contains("too short"),
            "Error should mention short text: {err_msg}"
        );
    }

    // F2 regression: a word whose "ed"-stripped stem is a single multibyte
    // char (byte-len >= 2 but char count 1) must not panic. Pre-fix this
    // panicked at `stem.chars().nth_back(1).unwrap()` (WP2 audit RED test).
    #[test]
    fn test_normalize_present_tense_multibyte_stem() {
        let out =
            normalize_present_tense("éed").expect("single-multibyte-char stem must not panic");
        assert_eq!(
            out, "é",
            "stem shorter than 2 chars must pass through unchanged"
        );

        // Entry-point level: the full pipeline must not panic either.
        let doc = compress("The report was finished. éed status unknown")
            .expect("document containing a multibyte-stem word must not panic");
        assert!(!doc.is_empty(), "expected non-empty compressed output");
    }

    // F4 regression: word-limit truncation must keep the truncated sentence's
    // terminal punctuation; pre-fix it was attached to a dropped word and two
    // sentences merged into a run-on at the join. WP2 audit RED test.
    #[test]
    fn test_word_limit_preserves_sentence_boundary() {
        let out = compress("The 404 error appears on 3 endpoints. Fix it now.")
            .expect("compress must succeed on this document");
        let terminators = out.chars().filter(|c| matches!(c, '.' | '!' | '?')).count();
        assert_eq!(
            terminators, 2,
            "expected exactly 2 sentence terminators, got {terminators} in {out:?}"
        );
        // F4b: assert CONTENT survives, not only the terminators. The
        // pronoun "it" is deliberately not asserted: F7 (pronoun resolution)
        // is out of scope.
        for word in ["404", "error", "appears", "endpoints", "Fix", "now"] {
            assert!(out.contains(word), "{word:?} must survive: {out:?}");
        }
        let first = out.find("404").expect("404 present");
        let second = out.find("Fix").expect("Fix present");
        assert!(first < second, "sentence order must be preserved: {out:?}");
    }

    // F5 regression: the regular-verb stem heuristics must not corrupt words.
    // Pre-fix: classified->classifi, missed->mis, crossed->cros,
    // succeeded->succeede (WP2 audit RED test).
    #[test]
    fn test_regular_verb_base_forms_preserved() {
        // Single-word round-trips to the base form.
        for (past, base) in [
            ("classified", "classify"),
            ("succeeded", "succeed"),
            // F5b: double s/z is ambiguous from the surface form alone.
            ("missed", "miss"),
            ("crossed", "cross"),
            ("passed", "pass"),
            ("buzzed", "buzz"),
            ("fizzed", "fizz"),
            ("gassed", "gas"),
            ("quizzed", "quiz"),
        ] {
            let out = normalize_present_tense(past)
                .unwrap_or_else(|e| panic!("normalize_present_tense({past}) failed: {e}"));
            assert_eq!(out, base, "npt({past}) = {out:?} (expected {base:?})");
        }

        // Sentence level, mirroring the WP2 probe.
        let out = normalize_present_tense("The tool classified the document.")
            .expect("normalize must not fail");
        assert!(
            out.contains("classify"),
            "classified must not corrupt to classifi: {out:?}"
        );
    }

    // F6 regression: the informal "cos" must not expand to "because" —
    // eliminate_connectives then deletes it, silently removing the cosine
    // function from math text. WP2 audit RED test.
    #[test]
    fn test_compress_preserves_cos() {
        // Unit level: expand_contractions must leave the word untouched.
        assert_eq!(
            expand_contractions("Compute cos of theta"),
            "Compute cos of theta",
            "cos must not expand to because"
        );

        // Pipeline level: the cosine function must survive compression.
        let out = compress_adaptive("Compute cos of theta. The function is fast.")
            .expect("compress_adaptive must not fail");
        assert!(out.contains("cos"), "cosine must survive, got {out:?}");
    }

    // F8 regression: get_stats must return FINITE values when a denominator
    // is zero; pre-fix ratio/saved_percent were NaN or -Infinity, which
    // json.dumps(..., allow_nan=False) downstream would reject. WP2 audit
    // RED test.
    #[test]
    fn test_get_stats_empty_inputs() {
        Python::attach(|py| {
            // Both empty: ratio and saved_percent were NaN pre-fix.
            let stats = get_stats(b"", b"").expect("get_stats must not fail");
            let ratio: f64 = stats
                .bind(py)
                .get_item("ratio")
                .expect("ratio key present")
                .extract()
                .expect("ratio is f64");
            let saved_percent: f64 = stats
                .bind(py)
                .get_item("saved_percent")
                .expect("saved_percent key present")
                .extract()
                .expect("saved_percent is f64");
            assert!(ratio.is_finite(), "ratio must be finite, got {ratio}");
            assert!(
                saved_percent.is_finite(),
                "saved_percent must be finite, got {saved_percent}"
            );

            // Non-empty compressed, empty original: saved_percent was
            // -Infinity pre-fix.
            let stats = get_stats(b"abc", b"").expect("get_stats must not fail");
            let saved_percent: f64 = stats
                .bind(py)
                .get_item("saved_percent")
                .expect("saved_percent key present")
                .extract()
                .expect("saved_percent is f64");
            assert!(
                saved_percent.is_finite(),
                "saved_percent must be finite, got {saved_percent}"
            );
        });
    }

    // F1b regression: a sentence that compresses to an EMPTY string must keep
    // its original text. Pre-fix it was dropped, losing content and even
    // making the whole-document TooShort check raise for a valid document.
    #[test]
    fn test_compress_empty_sentence_keeps_original() {
        let out = compress("Hello. and or but")
            .expect("preserving the empty-compressed sentence must prevent TooShort");
        assert!(
            out.contains("and or but"),
            "original sentence text must survive: {out:?}"
        );
        assert!(
            out.contains("Hello"),
            "first sentence must survive: {out:?}"
        );
    }
}
