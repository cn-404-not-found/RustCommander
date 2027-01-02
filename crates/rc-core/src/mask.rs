//! Wildcard mask matching reused by mask selection (`Num+`/`Num-`) and transfer filtering.
//!
//! Syntax:
//! - Semicolon-separated patterns (`*.rs;*.toml`)
//! - Optional exclusion list after a pipe (`*.rs;*.toml | test_*;*.bak`)
//! - `*` matches zero or more characters; `?` matches any single character
//! - A trailing `/` or `\` on a pattern restricts it to directories (stripped when matching)

#[derive(Debug, Clone, PartialEq, Eq)]
struct CompiledPattern {
    chars: Vec<char>,
    dirs_only: bool,
}

impl CompiledPattern {
    fn new(raw: &str, case_sensitive: bool) -> Option<Self> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return None;
        }
        let (pattern, dirs_only) = if let Some(s) = trimmed.strip_suffix(['/', '\\']) {
            (s.trim(), true)
        } else {
            (trimmed, false)
        };
        if pattern.is_empty() {
            return None;
        }
        let chars = if case_sensitive {
            pattern.chars().collect()
        } else {
            pattern.chars().flat_map(char::to_lowercase).collect()
        };
        Some(Self { chars, dirs_only })
    }

    fn matches(&self, name: &str, is_dir: bool, case_sensitive: bool) -> bool {
        if self.dirs_only && !is_dir {
            return false;
        }
        let text: Vec<char> = if case_sensitive {
            name.chars().collect()
        } else {
            name.chars().flat_map(char::to_lowercase).collect()
        };
        wildcard_match(&self.chars, &text)
    }
}

/// Iterative two-pointer wildcard matcher (`*` and `?`) with O(n*m) worst-case, zero recursion.
fn wildcard_match(pattern: &[char], text: &[char]) -> bool {
    let (mut pi, mut ti) = (0usize, 0usize);
    let mut star_idx: Option<usize> = None;
    let mut match_idx = 0usize;

    while ti < text.len() {
        if pi < pattern.len() && (pattern[pi] == '?' || pattern[pi] == text[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < pattern.len() && pattern[pi] == '*' {
            star_idx = Some(pi);
            match_idx = ti;
            pi += 1;
        } else if let Some(si) = star_idx {
            pi = si + 1;
            match_idx += 1;
            ti = match_idx;
        } else {
            return false;
        }
    }
    while pi < pattern.len() && pattern[pi] == '*' {
        pi += 1;
    }
    pi == pattern.len()
}

#[derive(Debug, Clone)]
pub struct MaskFilter {
    includes: Vec<CompiledPattern>,
    excludes: Vec<CompiledPattern>,
    case_sensitive: bool,
}

impl MaskFilter {
    pub fn parse(spec: &str) -> Self {
        Self::parse_with_case(spec, false)
    }

    pub fn parse_with_case(spec: &str, case_sensitive: bool) -> Self {
        let (inc_part, exc_part) = match spec.split_once('|') {
            Some((a, b)) => (a, Some(b)),
            None => (spec, None),
        };
        let includes: Vec<CompiledPattern> = inc_part
            .split([';', ','])
            .filter_map(|p| CompiledPattern::new(p, case_sensitive))
            .collect();
        let excludes: Vec<CompiledPattern> = exc_part
            .into_iter()
            .flat_map(|s| s.split([';', ',']))
            .filter_map(|p| CompiledPattern::new(p, case_sensitive))
            .collect();
        Self {
            includes,
            excludes,
            case_sensitive,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.includes.is_empty() && self.excludes.is_empty()
    }

    pub fn matches(&self, name: &str, is_dir: bool) -> bool {
        if self
            .excludes
            .iter()
            .any(|p| p.matches(name, is_dir, self.case_sensitive))
        {
            return false;
        }
        if self.includes.is_empty() {
            return true;
        }
        self.includes
            .iter()
            .any(|p| p.matches(name, is_dir, self.case_sensitive))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wildcard_include_and_exclude_patterns() {
        let filter = MaskFilter::parse("*.rs;*.toml | test_*;*.bak");
        assert!(filter.matches("main.rs", false));
        assert!(filter.matches("CARGO.TOML", false));
        assert!(!filter.matches("test_main.rs", false));
        assert!(!filter.matches("notes.txt", false));
        assert!(!filter.matches("a.bak", false));
    }

    #[test]
    fn exclude_only_matches_everything_else() {
        let filter = MaskFilter::parse("| *.tmp;target/");
        assert!(filter.matches("src", true));
        assert!(!filter.matches("target", true));
        assert!(filter.matches("target", false));
        assert!(!filter.matches("cache.tmp", false));
    }

    #[test]
    fn question_mark_and_empty_spec() {
        let f = MaskFilter::parse("file?.log");
        assert!(f.matches("file1.log", false));
        assert!(f.matches("fileA.log", false));
        assert!(!f.matches("file12.log", false));
        assert!(!f.matches("file.log", false));

        let empty = MaskFilter::parse("   ");
        assert!(empty.is_empty());
        assert!(empty.matches("anything.xyz", false));
    }

    #[test]
    fn unicode_and_case_sensitive_matching() {
        let f = MaskFilter::parse_with_case("报告*.pdf", true);
        assert!(f.matches("报告2027.pdf", false));
        assert!(!f.matches("报告2027.PDF", false));
    }
}
