/// Tidies a transcript before it is inserted.
///
/// Mirrors the behavior of `TextCleanup.swift`:
/// - Drops `um`/`uh`/`erm`/`er`/`ah`/`hmm`/`mm` style fillers (and any comma or ellipsis
///   hanging directly off them), leaving words like `umbrella`, `ahead`, `hmm-style`,
///   and filenames like `server.ts` intact.
/// - Mends duplicated or dangling punctuation left behind.
/// - Capitalizes the start of the text and letters following `. `, `! `, or `? `.
pub fn remove_fillers(text: &str) -> String {
    let stripped = strip_filler_tokens(text);
    let mended = mend_punctuation(&stripped);
    let trimmed = mended.trim_matches(|c: char| c.is_whitespace() || c == ',');
    if !trimmed.chars().any(char::is_alphanumeric) {
        return String::new();
    }
    capitalise_sentences(trimmed)
}

fn is_filler_boundary(c: char) -> bool {
    c.is_alphanumeric() || c == '_' || c == '\'' || c == '-'
}

/// Checks if `s[pos..]` starts with one of: `um+`, `uh+`, `erm+`, `er`, `ah+`, `hmm+`, `mm+`
/// (case-insensitive ASCII). Returns byte length of the matched filler token.
fn match_filler_at(s: &str, pos: usize) -> Option<usize> {
    let rest = &s[pos..];
    let lower_bytes = rest.as_bytes();
    let len = lower_bytes.len();
    if len < 2 {
        return None;
    }

    let b = |i: usize| lower_bytes[i].to_ascii_lowercase();

    let count_run = |start: usize, ch: u8| -> usize {
        let mut i = start;
        while i < len && lower_bytes[i].to_ascii_lowercase() == ch {
            i += 1;
        }
        i - start
    };

    let matched_len = match b(0) {
        b'u' => match b(1) {
            b'm' => Some(1 + count_run(1, b'm')),
            b'h' => Some(1 + count_run(1, b'h')),
            _ => None,
        },
        b'e' if b(1) == b'r' => {
            let m_count = count_run(2, b'm');
            Some(2 + m_count)
        }
        b'a' if b(1) == b'h' => Some(1 + count_run(1, b'h')),
        b'h' if b(1) == b'm' => {
            let m_count = count_run(1, b'm');
            if m_count >= 2 {
                Some(1 + m_count)
            } else {
                None
            }
        }
        b'm' if b(1) == b'm' => Some(count_run(0, b'm')),
        _ => None,
    }?;

    // Check right boundary: must not be followed by [\w'-].
    if let Some(next) = s[pos + matched_len..].chars().next()
        && is_filler_boundary(next)
    {
        return None;
    }

    Some(matched_len)
}

fn strip_filler_tokens(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut idx = 0;
    let mut prev_char: Option<char> = None;

    while idx < text.len() {
        let at_valid_left = prev_char.is_none_or(|c| !is_filler_boundary(c));
        if at_valid_left && let Some(token_len) = match_filler_at(text, idx) {
            let mut end = idx + token_len;
            // Consume optional whitespace + trailing comma, "...", or "…".
            let after = &text[end..];
            let ws_len: usize = after
                .chars()
                .take_while(|c| c.is_whitespace())
                .map(char::len_utf8)
                .sum();
            let after_ws = &after[ws_len..];
            if after_ws.starts_with(',') {
                end += ws_len + 1;
            } else if after_ws.starts_with("...") {
                end += ws_len + 3;
            } else if after_ws.starts_with('…') {
                end += ws_len + '…'.len_utf8();
            }
            // Match Swift's behavior: `prev_char` stays what preceded the removed token.
            idx = end;
            continue;
        }

        let ch = text[idx..].chars().next().unwrap();
        out.push(ch);
        prev_char = Some(ch);
        idx += ch.len_utf8();
    }

    out
}

/// Applies:
/// 1. `,\s*(?=[,.!?])` -> ""
/// 2. `\s+([,.!?])` -> "$1"
/// 3. `\s{2,}` -> " "
fn mend_punctuation(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut step1 = String::with_capacity(text.len());
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == ',' {
            let mut j = i + 1;
            while j < chars.len() && chars[j].is_whitespace() {
                j += 1;
            }
            if j < chars.len() && matches!(chars[j], ',' | '.' | '!' | '?') {
                // Drop the comma and whitespace before the next punctuation mark.
                i = j;
                continue;
            }
        }
        step1.push(chars[i]);
        i += 1;
    }

    // Collapse runs of whitespace; omit whitespace immediately preceding [,.!?].
    let mut out = String::with_capacity(step1.len());
    let mut pending_ws = false;
    for ch in step1.chars() {
        if ch.is_whitespace() {
            if !out.is_empty() {
                pending_ws = true;
            }
            continue;
        }
        if pending_ws && !matches!(ch, ',' | '.' | '!' | '?') {
            out.push(' ');
        }
        pending_ws = false;
        out.push(ch);
    }

    out
}

/// Capital letter at the start and after `. `, `! `, `? `.
/// Requires whitespace after sentence-ending punctuation so `server.ts` stays lowercase.
pub fn capitalise_sentences(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut cap_next = true;
    let mut saw_end = false;
    for ch in text.chars() {
        if cap_next && ch.is_alphabetic() {
            for upper in ch.to_uppercase() {
                out.push(upper);
            }
            cap_next = false;
            continue;
        }
        out.push(ch);
        if matches!(ch, '.' | '!' | '?') {
            saw_end = true;
        } else if ch.is_whitespace() {
            if saw_end {
                cap_next = true;
            }
            saw_end = false;
        } else {
            saw_end = false;
            cap_next = false;
        }
    }
    out
}
