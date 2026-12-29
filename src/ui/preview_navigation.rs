use std::fmt;

const MATCH_LIMIT: usize = 4096;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Occurrence {
    /// One-based source line and UTF-8 byte offsets within that line.
    pub line: usize,
    pub start: usize,
    pub end: usize,
}

#[derive(Default)]
pub(crate) struct SourceMatches {
    hits: Vec<Occurrence>,
    current: Option<usize>,
    truncated: bool,
}

fn is_word_char(c: char) -> bool {
    // Match the Unicode word class used by terminal Find, plus numeric
    // neighbours such as fractions and superscripts.
    regex_syntax::is_word_character(c) || c.is_numeric()
}

impl SourceMatches {
    #[allow(dead_code)]
    pub fn update(&mut self, source: &str, query: &str, match_case: bool) {
        self.update_with_options(source, query, match_case, false);
    }

    pub fn update_with_options(
        &mut self,
        source: &str,
        query: &str,
        match_case: bool,
        whole_word: bool,
    ) {
        let previous = self.active();
        self.hits.clear();
        self.clear_active();
        self.truncated = false;
        if query.is_empty() || query.contains('\n') {
            return;
        }
        // Search the contiguous snapshot once. Do not start the matcher for
        // every line or construct an index when the query finds nothing.
        let literal = memchr::memmem::Finder::new(query);
        let folded = if match_case {
            None
        } else {
            let Ok(pattern) = regex::RegexBuilder::new(&regex::escape(query))
                .case_insensitive(true)
                .build()
            else {
                return;
            };
            Some(pattern)
        };
        let next = |from: usize| {
            if let Some(pattern) = &folded {
                pattern.find_at(source, from).map(|m| m.range())
            } else {
                let start = from + literal.find(&source.as_bytes()[from..])?;
                Some(start..start + query.len())
            }
        };
        let check_left = whole_word && query.chars().next().is_some_and(is_word_char);
        let check_right = whole_word && query.chars().next_back().is_some_and(is_word_char);
        let can_overlap = (check_left || check_right) && query.chars().any(|c| !is_word_char(c));
        let (mut row, mut line_start, mut counted) = (1, 0, 0);
        let mut from = 0;
        while let Some(hit) = next(from) {
            from = hit.end;
            // Preserve str::lines semantics even for unnormalized CRLF input.
            if query.ends_with('\r') && source[hit.end..].starts_with('\n') {
                continue;
            }
            if (check_left
                && source[..hit.start]
                    .chars()
                    .next_back()
                    .is_some_and(is_word_char))
                || (check_right && source[hit.end..].chars().next().is_some_and(is_word_char))
            {
                // In "xfoo.foo.foo", the rejected first "foo.foo" contains
                // the start of a valid one. A plain identifier has no such
                // interior boundary. Accepted matches never overlap.
                if can_overlap {
                    from = source.ceil_char_boundary(hit.start + 1);
                }
                continue;
            }
            if self.hits.len() == MATCH_LIMIT {
                self.truncated = true;
                break;
            }
            let mut breaks = memchr::memchr_iter(b'\n', &source.as_bytes()[counted..hit.start]);
            if let Some(last) = breaks.next_back() {
                line_start = counted + last + 1;
                row += 1 + breaks.count();
            }
            counted = hit.end;
            self.hits.push(Occurrence {
                line: row,
                start: hit.start - line_start,
                end: hit.end - line_start,
            });
        }
        self.current = previous.and_then(|hit| self.hits.binary_search(&hit).ok());
    }

    pub fn hits(&self, line: Option<usize>) -> &[Occurrence] {
        let Some(line) = line else {
            return &self.hits;
        };
        let start = self.hits.partition_point(|hit| hit.line < line);
        let end = self.hits.partition_point(|hit| hit.line <= line);
        &self.hits[start..end]
    }

    pub fn active(&self) -> Option<Occurrence> {
        self.current.map(|index| self.hits[index])
    }

    pub fn clear_active(&mut self) {
        self.current = None;
    }

    pub fn is_empty(&self) -> bool {
        self.hits.is_empty()
    }

    pub fn step(&mut self, line: Option<usize>, previous: bool) -> Option<Occurrence> {
        let count = self.hits.len();
        if count == 0 {
            return None;
        }
        let index = match (self.current, previous) {
            (Some(index), true) => index.checked_sub(1).unwrap_or(count - 1),
            (Some(index), false) => (index + 1) % count,
            (None, true) => line
                .map_or(count, |line| {
                    self.hits.partition_point(|hit| hit.line <= line)
                })
                .checked_sub(1)
                .unwrap_or(count - 1),
            (None, false) => {
                line.map_or(0, |line| self.hits.partition_point(|hit| hit.line < line)) % count
            }
        };
        self.current = Some(index);
        self.active()
    }

    pub fn status(&self) -> String {
        let count = self.hits.len();
        let suffix = if self.truncated { "+" } else { "" };
        match (self.current, count) {
            (_, 0) => "No matches".into(),
            (Some(index), _) => format!("Match {} of {count}{suffix}", index + 1),
            (None, 1) => "1 match".into(),
            (None, _) => format!("{count}{suffix} matches"),
        }
    }
}

#[allow(dead_code)]
pub(crate) fn match_background(active: bool) -> [u8; 3] {
    match_background_themed(active, false)
}

#[allow(dead_code)]
pub(crate) fn match_background_themed(active: bool, light: bool) -> [u8; 3] {
    match (active, light) {
        (true, false) => [248, 169, 47],
        (false, false) => [246, 216, 126],
        (true, true) => [245, 158, 11],
        (false, true) => [253, 224, 130],
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub(crate) enum ImageZoom {
    #[default]
    Fit,
    Percent(u16),
}

impl ImageZoom {
    pub const OPTIONS: [Self; 9] = [
        Self::Fit,
        Self::Percent(25),
        Self::Percent(50),
        Self::Percent(75),
        Self::Percent(100),
        Self::Percent(125),
        Self::Percent(150),
        Self::Percent(200),
        Self::Percent(400),
    ];

    pub fn scale(self) -> Option<f32> {
        match self {
            Self::Fit => None,
            Self::Percent(percent) => Some(f32::from(percent) / 100.0),
        }
    }

    #[allow(dead_code)]
    pub fn index(self) -> usize {
        Self::OPTIONS
            .iter()
            .position(|option| *option == self)
            .unwrap_or(0)
    }

    pub fn zoom_in(self) -> Self {
        match self {
            Self::Fit => Self::Percent(100),
            Self::Percent(current) => Self::OPTIONS
                .iter()
                .copied()
                .find(|opt| matches!(opt, Self::Percent(p) if *p > current))
                .unwrap_or(Self::Percent(400)),
        }
    }

    pub fn zoom_out(self) -> Self {
        match self {
            Self::Fit => Self::Percent(75),
            Self::Percent(current) => Self::OPTIONS
                .iter()
                .rev()
                .copied()
                .find(|opt| matches!(opt, Self::Percent(p) if *p < current))
                .unwrap_or(Self::Fit),
        }
    }

    #[allow(dead_code)]
    pub fn toggle_fit_actual(self) -> Self {
        match self {
            Self::Fit => Self::Percent(100),
            Self::Percent(_) => Self::Fit,
        }
    }

    #[allow(dead_code)]
    pub fn is_pixelated(self) -> bool {
        matches!(self, Self::Percent(p) if p >= 200)
    }
}

impl fmt::Display for ImageZoom {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Fit => out.write_str("Fit image"),
            Self::Percent(100) => out.write_str("100% (actual size)"),
            Self::Percent(percent) => write!(out, "{percent}%"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn source_search_indexes_literal_unicode_occurrences_by_byte_range() {
        let mut matches = SourceMatches::default();
        let source = "Σ [word] σ [WORD]\r\n雪 [Word]\r\n";
        matches.update(source, "[word]", true);
        assert_eq!(matches.status(), "1 match");
        matches.update(source, "[word]", false);
        let first = Occurrence {
            line: 1,
            start: 3,
            end: 9,
        };
        let second = Occurrence {
            line: 1,
            start: 13,
            end: 19,
        };
        let third = Occurrence {
            line: 2,
            start: 4,
            end: 10,
        };
        assert_eq!(matches.hits(Some(1)), &[first, second]);
        assert_eq!(matches.step(None, false), Some(first));
        assert_eq!(matches.step(Some(1), false), Some(second));
        assert_eq!(matches.step(None, false), Some(third));
        assert_eq!(matches.step(None, false), Some(first));
        assert_eq!(matches.step(None, true), Some(third));
        matches.update(source, "[word]", false);
        assert_eq!(matches.active(), Some(third));
        assert_eq!(matches.status(), "Match 3 of 3");
        matches.clear_active();
        assert_eq!(matches.step(Some(1), true), Some(second));
        matches.update(source, "σ", false);
        assert_eq!(matches.hits(None).len(), 2);
        assert_eq!(matches.active(), None);
    }

    #[test]
    fn whole_word_search_respects_identifier_boundaries() {
        let mut matches = SourceMatches::default();
        let source = "cat catalog _cat cat-1";
        matches.update_with_options(source, "cat", true, false);
        assert_eq!(matches.hits(None).len(), 4);
        matches.update_with_options(source, "cat", true, true);
        assert_eq!(matches.hits(None).len(), 2);
        assert_eq!(matches.hits(None)[0].start, 0);
        assert_eq!(matches.hits(None)[1].start, 17);
    }

    #[test]
    fn whole_word_retries_an_overlapping_literal_after_rejecting_its_prefix() {
        let mut matches = SourceMatches::default();
        matches.update_with_options("xfoo.FOO.foo\nfoo.foo.foo", "foo.foo", false, true);
        assert_eq!(matches.hits(None).len(), 2);
        assert_eq!(matches.hits(Some(1))[0].start, 5);
        assert_eq!(matches.hits(Some(2))[0].start, 0);
        matches.update_with_options("甲雪.雪.雪", "雪.雪", true, true);
        assert_eq!(
            matches.hits(None),
            &[Occurrence {
                line: 1,
                start: 7,
                end: 14
            }]
        );
        matches.update_with_options("aaa aaaa", "aa", true, true);
        assert!(matches.is_empty());
    }

    #[test]
    fn whole_word_keeps_marks_connector_punctuation_and_numbers_with_their_base() {
        let mut matches = SourceMatches::default();
        let text = "e\u{301} e² e_ e号 e\u{203f} e\u{903} E";
        matches.update_with_options(text, "e", false, true);
        assert_eq!(
            matches.hits(None),
            &[Occurrence {
                line: 1,
                start: text.len() - 1,
                end: text.len()
            }]
        );
        matches.update_with_options("e\u{301}x e\u{301}", "e\u{301}", true, true);
        assert_eq!(
            matches.hits(None),
            &[Occurrence {
                line: 1,
                start: 5,
                end: 8
            }]
        );
    }

    #[test]
    fn sparse_search_preserves_line_offsets_and_never_matches_across_lines() {
        let mut matches = SourceMatches::default();
        let text = format!("\n{}🚀a.a.a\r\n\r\n雪A.A", "λ\n".repeat(50000));
        for case in [true, false] {
            matches.update(&text, "a.a", case);
            assert_eq!(
                matches.hits(Some(50002)),
                &[Occurrence {
                    line: 50002,
                    start: 4,
                    end: 7
                }]
            );
            assert_eq!(matches.hits(None).len(), if case { 1 } else { 2 });
            if !case {
                assert_eq!(
                    matches.hits(Some(50004)),
                    &[Occurrence {
                        line: 50004,
                        start: 3,
                        end: 6
                    }]
                );
            }
            for query in ["a\r", "\r\n", "\n雪", "\n", "absent"] {
                matches.update(&text, query, case);
                assert!(matches.is_empty(), "{query:?}");
            }
        }
    }

    #[test]
    fn broad_search_reports_the_retained_match_limit() {
        let mut matches = SourceMatches::default();
        matches.update(&"a".repeat(MATCH_LIMIT + 1), "a", true);
        assert_eq!(matches.hits(None).len(), MATCH_LIMIT);
        assert_eq!(matches.status(), format!("{MATCH_LIMIT}+ matches"));
        assert_eq!(matches.step(None, true).unwrap().end, MATCH_LIMIT);
        matches.update("a", "", true);
        assert!(matches.is_empty());
        assert_eq!(matches.step(None, false), None);
    }

    #[test]
    fn image_zoom_steps_and_toggles_cleanly() {
        assert_eq!(ImageZoom::Fit.zoom_in(), ImageZoom::Percent(100));
        assert_eq!(ImageZoom::Fit.zoom_out(), ImageZoom::Percent(75));
        assert_eq!(ImageZoom::Percent(25).zoom_out(), ImageZoom::Fit);
        assert_eq!(ImageZoom::Percent(400).zoom_in(), ImageZoom::Percent(400));
        assert_eq!(ImageZoom::Fit.toggle_fit_actual(), ImageZoom::Percent(100));
        assert_eq!(ImageZoom::Percent(150).toggle_fit_actual(), ImageZoom::Fit);
        assert!(!ImageZoom::Percent(150).is_pixelated());
        assert!(ImageZoom::Percent(200).is_pixelated());
    }
}
