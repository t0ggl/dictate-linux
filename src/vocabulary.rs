use std::path::Path;

use thiserror::Error;

pub const STARTER_VOCABULARY: &str = "\
# One term per line. After a colon, the ways it gets misheard, separated by commas.
# Only add words the models actually get wrong. Misheard spellings after the colon
# are replaced with the term, whole words only, any case.
# Run `dictate reload-vocab` after editing (or restart the daemon).
Claude Code: clawed code, cloud code
PostHog: post hog
tmux: tumux, tamux, t mux, tomax, tee mux
htmx: h t m x
Hono
";

#[derive(Debug, Error)]
pub enum VocabError {
    #[error("failed to read vocabulary file: {0}")]
    Read(#[from] std::io::Error),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VocabEntry {
    pub term: String,
    pub aliases: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Vocabulary {
    pub entries: Vec<VocabEntry>,
}

impl Vocabulary {
    pub fn new(entries: Vec<VocabEntry>) -> Self {
        Self { entries }
    }

    /// Parses `vocabulary.txt` contents, ignoring blank lines and `#` comments.
    pub fn parse(raw: &str) -> Self {
        let entries = raw
            .lines()
            .filter_map(|raw_line| {
                let line = raw_line.trim();
                if line.is_empty() || line.starts_with('#') {
                    return None;
                }
                let (term, rest) = match line.split_once(':') {
                    Some((t, r)) => (t.trim(), Some(r)),
                    None => (line, None),
                };
                if term.is_empty() {
                    return None;
                }
                let aliases = rest
                    .map(|r| {
                        r.split(',')
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(ToOwned::to_owned)
                            .collect()
                    })
                    .unwrap_or_default();
                Some(VocabEntry {
                    term: term.to_owned(),
                    aliases,
                })
            })
            .collect();
        Self { entries }
    }

    /// Loads `path`, creating it with `STARTER_VOCABULARY` if it does not yet exist.
    pub fn load_or_create(path: &Path) -> Result<Self, VocabError> {
        if !path.exists() {
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::write(path, STARTER_VOCABULARY)?;
        }
        let raw = std::fs::read_to_string(path)?;
        Ok(Self::parse(&raw))
    }

    /// Loads `path` if present, otherwise returns an empty vocabulary.
    pub fn load(path: &Path) -> Result<Self, VocabError> {
        if !path.exists() {
            return Ok(Self::default());
        }
        let raw = std::fs::read_to_string(path)?;
        Ok(Self::parse(&raw))
    }

    /// Applies plain-text, case-insensitive, whole-word alias swaps.
    ///
    /// Aliases are checked longest-first across all entries so multi-word or more
    /// specific aliases always win over shorter substrings.
    pub fn apply_aliases(&self, text: &str) -> String {
        if self.entries.is_empty() || text.is_empty() {
            return text.to_owned();
        }

        // Flatten and sort longest alias first (by char count, then byte len).
        let mut pairs: Vec<(Vec<char>, &str)> = self
            .entries
            .iter()
            .flat_map(|e| {
                e.aliases.iter().map(|a| {
                    (
                        a.chars().flat_map(char::to_lowercase).collect(),
                        e.term.as_str(),
                    )
                })
            })
            .collect();
        pairs.sort_by(|a, b| b.0.len().cmp(&a.0.len()));
        pairs.retain(|(alias, _)| !alias.is_empty());

        if pairs.is_empty() {
            return text.to_owned();
        }

        let chars: Vec<char> = text.chars().collect();
        let mut out = String::with_capacity(text.len());
        let mut i = 0;

        while i < chars.len() {
            let left_ok = i == 0 || !is_word_char(chars[i - 1]);
            let mut replaced = false;

            if left_ok {
                for (alias_lower, term) in &pairs {
                    if let Some(end) = match_case_insensitive(&chars, i, alias_lower) {
                        let right_ok = end == chars.len() || !is_word_char(chars[end]);
                        if right_ok {
                            out.push_str(term);
                            i = end;
                            replaced = true;
                            break;
                        }
                    }
                }
            }

            if !replaced {
                out.push(chars[i]);
                i += 1;
            }
        }

        out
    }
}

fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn match_case_insensitive(haystack: &[char], start: usize, needle_lower: &[char]) -> Option<usize> {
    let mut hi = start;
    let mut ni = 0;
    while ni < needle_lower.len() {
        if hi >= haystack.len() {
            return None;
        }
        for lc in haystack[hi].to_lowercase() {
            if ni >= needle_lower.len() || lc != needle_lower[ni] {
                return None;
            }
            ni += 1;
        }
        hi += 1;
    }
    Some(hi)
}
