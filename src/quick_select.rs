//! Quick Select works on a frozen, local snapshot. No query or candidate is
//! a command, an OSC 8 target, a path to resolve, or a request to a provider.
use std::{
    collections::{HashSet, VecDeque},
    net::{IpAddr, SocketAddr},
    sync::Arc,
};

pub(crate) const MAX_BYTES: usize = 128 * 1024;
pub(crate) const MAX_QUERY_CHARS: usize = 2048;
const MAX_ITEMS: usize = 128;
const _: () = assert!(MAX_ITEMS <= u128::BITS as usize);
const MARK_HISTORY_LIMIT: usize = 32;
const MAX_VALUE: usize = 2048;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Origin {
    Grid = 1,
    History = 2,
}

pub(crate) struct Item {
    pub kind: &'static str,
    pub value: Arc<str>,
    search: String,
    origin: Origin,
    // Filename offsets and source lines are derived together on the first
    // file filter and reused across edits to the same frozen snapshot.
    file: Option<FileParts>,
}

impl Item {
    pub fn hint(&self, position: usize) -> String {
        let suffix = match self.origin {
            Origin::Grid => "",
            Origin::History => "  ·  History",
        };
        if position < 9 {
            format!("Alt+{}  ·  {}{suffix}", position + 1, self.kind)
        } else {
            format!("{}{suffix}", self.kind)
        }
    }
}

/// One logical line. Counting bytes while reading the cells also bounds
/// memory when a wrapped row contains thousands of multi-scalar clusters.
pub(crate) struct GridLine {
    text: String,
    remaining: usize,
}

impl GridLine {
    pub fn push(&mut self, text: &str) -> Option<()> {
        let Some(left) = self.remaining.checked_sub(text.len()) else {
            self.remaining = 0;
            return None;
        };
        self.remaining = left;
        self.text.push_str(text);
        Some(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FilterError {
    Unavailable,
    TooLong,
    Type,
    Source,
    Scheme,
    Host,
    Port,
    Phrase,
    Extension,
    Filename,
    Directory,
    DirectoryPath,
    Line,
    Column,
}

#[derive(Clone, Copy)]
enum Host<'a> {
    Ip(IpAddr),
    Name(&'a str),
}

fn port_number(text: &str) -> Option<u16> {
    text.parse().ok().filter(|_| !text.starts_with('+'))
}

// Percent-encoded credentials are data. Do not turn %40 into a second '@'.
fn valid_userinfo(text: &str) -> bool {
    let mut bytes = text.bytes();
    while let Some(b) = bytes.next() {
        if b == b'%' {
            if !(0..2).all(|_| bytes.next().is_some_and(|d| d.is_ascii_hexdigit())) {
                return false;
            }
        } else if !b.is_ascii_alphanumeric() && !b"-._~!$&'()*+,;=:".contains(&b) {
            return false;
        }
    }
    !text.is_empty()
}

impl<'a> Host<'a> {
    // Compare IPs by value, including compressed IPv6. Accept only ASCII
    // DNS labels and never decode escapes or resolve a name over the network.
    fn parse(text: &'a str) -> Option<Self> {
        if let Some(ip) = text.strip_prefix('[') {
            return Some(Self::Ip(IpAddr::V6(ip.strip_suffix(']')?.parse().ok()?)));
        }
        if let Ok(ip) = text.parse() {
            return Some(Self::Ip(ip));
        }
        let name = text.strip_suffix('.').unwrap_or(text);
        let last = name.rsplit('.').next()?;
        if name.len() > 253
            || last.bytes().all(|b| b.is_ascii_digit())
            || !name.split('.').all(|label| {
                (1..=63).contains(&label.len())
                    && !label.starts_with('-')
                    && !label.ends_with('-')
                    && label
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'-')
            })
        {
            return None;
        }
        Some(Self::Name(name))
    }
}

// Host and port constraints must use the same validated authority. Only
// retain an explicit port, even for a URL with a well-known default.
#[derive(Clone, Copy)]
struct Endpoint<'a> {
    host: Host<'a>,
    port: Option<u16>,
}

impl<'a> Endpoint<'a> {
    fn address(value: &str) -> Option<Self> {
        if let Ok(ip) = value.parse() {
            return Some(Self {
                host: Host::Ip(ip),
                port: None,
            });
        }
        if let Ok(socket) = value.parse::<SocketAddr>() {
            return Some(Self {
                host: Host::Ip(socket.ip()),
                port: Some(socket.port()),
            });
        }
        let (name, port) = value.split_once(':')?;
        if !name.eq_ignore_ascii_case("localhost") {
            return None;
        }
        Some(Self {
            host: Host::Name("localhost"),
            port: Some(port_number(port)?),
        })
    }

    fn url(value: &'a str) -> Option<Self> {
        let (scheme, rest) = value.split_once("://")?;
        let authority = rest.split(['/', '?', '#']).next()?;
        let file = scheme.eq_ignore_ascii_case("file");
        let server = if let Some((user, server)) = authority.split_once('@') {
            // One unambiguous userinfo field. In particular a backslash
            // before '@' can put the apparent host in a browser's path.
            if file || !valid_userinfo(user) {
                return None;
            }
            server
        } else {
            authority
        };
        // Colons inside bracketed IPv6 belong to the address. A bare IPv6
        // address is valid in a query or an Address row, never a URL.
        let (host, port) = if server.ends_with(']') {
            (server, None)
        } else if let Some((host, port)) = server.rsplit_once(':') {
            if file {
                return None;
            }
            (host, Some(port_number(port)?))
        } else {
            (server, None)
        };
        if host.contains(':') && !host.starts_with('[') {
            return None;
        }
        Some(Self {
            host: Host::parse(host)?,
            port,
        })
    }
}

struct HostGroup<'a> {
    exclude: bool,
    patterns: Vec<(Host<'a>, bool)>,
}

impl<'a> HostGroup<'a> {
    fn parse(list: &'a str, exclude: bool) -> Option<Self> {
        let mut patterns = Vec::new();
        for text in list.split([',', '，', '、']) {
            let suffix = text.strip_prefix("*.");
            let host = Host::parse(suffix.unwrap_or(text))?;
            if suffix.is_some() && matches!(host, Host::Ip(_)) {
                return None;
            }
            patterns.push((host, suffix.is_some()));
        }
        Some(Self { exclude, patterns })
    }

    fn matches(&self, host: Option<Host>) -> bool {
        let Some(host) = host else {
            return self.exclude;
        };
        self.patterns
            .iter()
            .any(|&(pattern, subdomains)| match (host, pattern) {
                (Host::Ip(ip), Host::Ip(expected)) => ip == expected,
                (Host::Name(name), Host::Name(expected)) if subdomains => {
                    let (prefix, suffix) = name.split_at(name.len().saturating_sub(expected.len()));
                    prefix.ends_with('.') && suffix.eq_ignore_ascii_case(expected)
                }
                (Host::Name(name), Host::Name(expected)) => name.eq_ignore_ascii_case(expected),
                _ => false,
            })
            != self.exclude
    }
}

struct PortGroup {
    exclude: bool,
    ranges: Vec<std::ops::RangeInclusive<u16>>,
}

impl PortGroup {
    fn parse(list: &str, exclude: bool) -> Option<Self> {
        let mut ranges = Vec::new();
        for part in list.split([',', '，', '、']) {
            let range = if let Some((start, end)) = part.split_once('-') {
                port_number(start)?..=port_number(end)?
            } else {
                let port = port_number(part)?;
                port..=port
            };
            if range.is_empty() {
                return None;
            }
            ranges.push(range);
        }
        Some(Self { exclude, ranges })
    }

    fn matches(&self, port: Option<u16>) -> bool {
        port.is_some_and(|p| self.ranges.iter().any(|range| range.contains(&p))) != self.exclude
    }
}

struct ExtensionGroup<'a> {
    exclude: bool,
    suffixes: Vec<&'a str>,
}

impl<'a> ExtensionGroup<'a> {
    fn parse(list: &'a str, exclude: bool) -> Option<Self> {
        let mut suffixes = Vec::new();
        for label in list.split([',', '，', '、']) {
            let suffix = label.strip_prefix('.').unwrap_or(label);
            // Lowercasing can add combining accents, including the dot of İ.
            if !suffix.split('.').all(|part| {
                part.chars().any(char::is_alphanumeric)
                    && part.chars().all(|ch| {
                        ch.is_alphanumeric()
                            || matches!(ch, '_' | '-' | '+' | '\u{0300}'..='\u{036f}')
                    })
            }) {
                return None;
            }
            suffixes.push(suffix);
        }
        Some(Self { exclude, suffixes })
    }

    fn matches(&self, leaf: &str) -> bool {
        // ".env" alone has no stem. "a.env" and ".local.env" do.
        self.suffixes.iter().any(|suffix| {
            leaf.strip_suffix(suffix)
                .is_some_and(|stem| stem.len() > 1 && stem.ends_with('.'))
        }) != self.exclude
    }
}

fn position(value: &str) -> Option<u32> {
    value
        .parse()
        .ok()
        .filter(|&n| n > 0 && !value.starts_with('+'))
}

#[derive(Clone, Copy)]
struct LineRange {
    first: u32,
    last: u32,
}

impl LineRange {
    fn single(line: u32) -> Self {
        Self {
            first: line,
            last: line,
        }
    }

    fn parse(text: &str) -> Option<Self> {
        let Some((first, last)) = text.split_once('-') else {
            return position(text).map(Self::single);
        };
        let (first, last) = (position(first)?, position(last)?);
        (first <= last).then_some(Self { first, last })
    }

    fn overlaps(self, other: Self) -> bool {
        self.first <= other.last && other.first <= self.last
    }
}

// A source link can cover multiple lines. Keep columns paired with their
// own line: a later line is allowed to end at a smaller column.
#[derive(Clone, Copy)]
struct SourceSpan {
    lines: LineRange,
    columns: Option<(u32, u32)>,
}

impl SourceSpan {
    fn point(line: u32, column: Option<u32>) -> Self {
        Self {
            lines: LineRange::single(line),
            columns: column.map(|c| (c, c)),
        }
    }

    // Accept #L7, #L7-9, #L7-L9, #L7C2 and #L7C2-L9C4. Both ends
    // of a column range must be complete. Never salvage a malformed prefix.
    fn anchor(fragment: &str) -> Option<Self> {
        fn endpoint(text: &str) -> Option<(u32, Option<u32>)> {
            match text.split_once(['C', 'c']) {
                Some((line, col)) => Some((position(line)?, Some(position(col)?))),
                None => Some((position(text)?, None)),
            }
        }
        let body = fragment.strip_prefix(['L', 'l'])?;
        let Some((start, end)) = body.split_once('-') else {
            let (line, column) = endpoint(body)?;
            return Some(Self::point(line, column));
        };
        let (first, start_column) = endpoint(start)?;
        let (last, end_column) = match end.strip_prefix(['L', 'l']) {
            Some(end) => endpoint(end)?,
            None => (position(end)?, None),
        };
        if last < first {
            return None;
        }
        let columns = match (start_column, end_column) {
            (None, None) => None,
            (Some(a), Some(b)) if first < last || a <= b => Some((a, b)),
            _ => return None,
        };
        Some(Self {
            lines: LineRange { first, last },
            columns,
        })
    }
}

struct PositionGroup {
    exclude: bool,
    ranges: Vec<LineRange>,
}

impl PositionGroup {
    fn parse(list: &str, exclude: bool) -> Option<Self> {
        let ranges = list
            .split([',', '，', '、'])
            .map(LineRange::parse)
            .collect::<Option<_>>()?;
        Some(Self { exclude, ranges })
    }

    fn overlaps(&self, span: LineRange) -> bool {
        self.ranges.iter().any(|range| range.overlaps(span))
    }
}

// Inspect only the lowercased search key. Never rewrite what gets copied.
#[derive(Default)]
struct FileParts {
    name: std::ops::Range<usize>,
    span: Option<SourceSpan>,
    directory: Option<String>,
    parent: Option<Box<str>>,
}

impl FileParts {
    // Filename filters also ignore certain malformed suffixes. Only a
    // validated location authorizes stripping one for path operations.
    fn path<'a>(&self, value: &'a str) -> &'a str {
        if self.span.is_some() {
            &value[..self.name.end]
        } else {
            value
        }
    }

    fn matches_position(&self, lines: &[PositionGroup], columns: &[PositionGroup]) -> bool {
        let matches_lines = |span: Option<LineRange>| {
            lines
                .iter()
                .all(|group| span.is_some_and(|s| group.overlaps(s)) != group.exclude)
        };
        if !matches_lines(self.span.map(|s| s.lines)) {
            return false;
        }
        if columns.is_empty() {
            return true;
        }
        let Some(SourceSpan {
            lines: span,
            columns: Some((a, b)),
        }) = self.span
        else {
            return columns.iter().all(|group| group.exclude);
        };
        // Column filters see only explicit endpoints on matching lines.
        // #L7C2-L9C4 matches both "col:2 col:4" and "line:7 -col:4".
        // The interior line 8 has no explicit column.
        let included =
            |line| span.first == span.last || matches_lines(Some(LineRange::single(line)));
        let first = included(span.first);
        let last = included(span.last);
        // Separate line groups can each hit a different end of the span.
        // An exclusion must still apply to every explicitly requested end.
        let requested = |line| {
            lines
                .iter()
                .any(|g| !g.exclude && g.overlaps(LineRange::single(line)))
        };
        let check_first = first || requested(span.first);
        let check_last = last || requested(span.last);
        columns.iter().all(|g| {
            let (start, end) = if g.exclude {
                (check_first, check_last)
            } else {
                (first, last)
            };
            ((start && g.overlaps(LineRange::single(a)))
                || (end && g.overlaps(LineRange::single(b))))
                != g.exclude
        })
    }
}

fn file_parts(kind: &str, value: &str) -> FileParts {
    if kind == "URL" || (kind == "Path" && value.starts_with(crate::artifact_uri::PREFIX)) {
        // Only a complete fragment on a nonempty filename can supply a
        // location. Ports and numbers inside a query are not diagnostics.
        let (path, fragment) = value.split_once('#').unwrap_or((value, ""));
        let path = if kind == "URL" {
            let path = path.split_once('?').map_or(path, |(path, _)| path);
            if !path
                .split_once("://")
                .is_some_and(|(_, rest)| rest.contains('/'))
            {
                return FileParts::default();
            }
            path
        } else {
            path
        };
        let start = path.rfind('/').map_or(0, |slash| slash + 1);
        return FileParts {
            name: start..path.len(),
            span: SourceSpan::anchor(fragment).filter(|_| start < path.len()),
            ..FileParts::default()
        };
    }
    if kind != "Path" {
        return FileParts::default();
    }
    let leaf = value.rsplit(['/', '\\']).next().unwrap_or_default();
    let start = value.len() - leaf.len();
    let (name, span) = local_file_parts(leaf);
    FileParts {
        name: start..start + name.len(),
        span,
        ..FileParts::default()
    }
}

fn local_file_parts(mut leaf: &str) -> (&str, Option<SourceSpan>) {
    if let Some((name, fragment)) = leaf.split_once('#') {
        if let Some(span) = SourceSpan::anchor(fragment) {
            return (
                name,
                (!name.is_empty() && !name.contains([':', '?'])).then_some(span),
            );
        }
    }
    if let Some((name, line, column)) = diagnostic_location(leaf) {
        return (name, Some(SourceSpan::point(line, column)));
    }
    // Preserve the filename filter's treatment of numeric suffixes, even
    // for tools that report zero. Only complete, positive coordinates supply
    // a line. Never reinterpret a malformed column as the line number.
    let mut line = None;
    let mut column = None;
    let mut valid = true;
    for _ in 0..2 {
        let Some((name, number)) = leaf.rsplit_once(':') else {
            break;
        };
        if number.is_empty() || !number.bytes().all(|b| b.is_ascii_digit()) {
            break;
        }
        column = line;
        line = position(number);
        valid &= line.is_some();
        leaf = name;
    }
    if !valid || leaf.is_empty() || leaf.contains([':', '#', '?']) {
        return (leaf, None);
    }
    (leaf, line.map(|line| SourceSpan::point(line, column)))
}

struct PathComponents<'a> {
    parent: Option<&'a str>,
    name: &'a str,
}

// Logs can contain Windows and Unix paths side by side. Preserve their
// spelling on either host, without guessing a cwd or resolving components.
fn path_components(path: &str) -> Option<PathComponents<'_>> {
    let path = if path.starts_with(crate::artifact_uri::PREFIX) {
        // An artifact fragment can contain slashes unrelated to the path.
        path.split_once('#').map_or(path, |(name, _)| name)
    } else {
        path
    };
    // Bare source locations such as README.md#L7 have no explicit parent.
    let split = path.rsplit_once(['/', '\\']);
    let name = split.map_or(path, |(_, name)| name);
    if matches!(name, "" | "." | "..") {
        return None;
    }
    // A UNC share is already a root. Never copy a bare server name.
    if let Some(unc) = path.strip_prefix(r"\\").or_else(|| path.strip_prefix("//")) {
        let (server, rest) = unc.split_once(['/', '\\'])?;
        let (share, _) = rest.split_once(['/', '\\'])?;
        if server.is_empty() || share.is_empty() {
            return None;
        }
    }
    let parent = split.map(|(parent, _)| {
        // "/" and "C:\" include the separator. "C:" alone is drive-relative.
        if parent.is_empty() || matches!(parent.as_bytes(), [b'a'..=b'z' | b'A'..=b'Z', b':']) {
            &path[..parent.len() + 1]
        } else {
            parent
        }
    });
    Some(PathComponents { parent, name })
}

// Put a separator on both sides so "src" cannot match "src-old".
// Keep the displayed spelling, with no path resolution or URL decoding.
fn directory_pattern(pattern: &str) -> Option<String> {
    let pattern = pattern.strip_suffix(['/', '\\']).unwrap_or(pattern);
    if pattern.contains(['*', '?']) || pattern.split(['/', '\\']).any(str::is_empty) {
        return None;
    }
    Some(format!("/{}/", pattern.replace('\\', "/")))
}

// Unlike dir:, these compare the complete parent from Copy directories.
// Keep roots distinct and leave literal "." and ".." components untouched.
fn directory_path(pattern: &str) -> Option<String> {
    let mut path = pattern.replace('\\', "/");
    if path == "/" || matches!(path.as_bytes(), [b'a'..=b'z', b':', b'/']) {
        return Some(path);
    }
    if path.ends_with('/') {
        path.pop();
    }
    let components = if let Some(unc) = path.strip_prefix("//") {
        let (host, _) = unc.split_once('/')?;
        if matches!(host, "." | "..") || host.contains([':', ' ']) {
            return None;
        }
        unc
    } else {
        path.strip_prefix('/').unwrap_or(&path)
    };
    if path.contains(['*', '?'])
        || components.split('/').any(str::is_empty)
        || matches!(path.as_bytes(), [b'a'..=b'z', b':', ..] if !path[2..].starts_with('/'))
    {
        return None;
    }
    Some(path)
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum DirectoryScope {
    Segment,
    Parent,
    Tree,
}

impl DirectoryScope {
    fn matches(self, key: &str, file: &mut FileParts, kind: &str, value: &str) -> bool {
        if self == Self::Segment {
            return file
                .directory
                .get_or_insert_with(|| directory_key(kind, &value[..file.name.start]))
                .contains(key);
        }
        if kind != "Path" {
            return false;
        }
        let path = file.path(value);
        let parent: &str = file.parent.get_or_insert_with(|| {
            path_components(path)
                .and_then(|parts| parts.parent)
                .unwrap_or_default()
                .replace('\\', "/")
                .into_boxed_str()
        });
        if self == Self::Parent {
            return parent == key;
        }
        // A tree rooted at "/" excludes UNC paths. Drive roots already
        // include the separator, other prefixes must end at a component.
        if key == "/" {
            return parent.starts_with('/') && !parent.starts_with("//");
        }
        parent
            .strip_prefix(key)
            .is_some_and(|tail| tail.is_empty() || key.ends_with('/') || tail.starts_with('/'))
    }
}

// The parent slice stops before the filename. Strip network authorities
// (including UNC hosts) before normalizing local separators. Build this
// key only on the first directory query for the immutable item.
fn directory_key(kind: &str, parent: &str) -> String {
    let path = if kind == "URL" {
        parent
            .split_once("://")
            .and_then(|(_, rest)| rest.split_once('/'))
            .map_or("", |(_, path)| path)
    } else if let Some(rest) = parent.strip_prefix(r"\\") {
        rest.split_once('\\').map_or("", |(_, path)| path)
    } else {
        parent.strip_prefix("sandbox:").unwrap_or(parent)
    };
    if path.is_empty() {
        return String::new();
    }
    let mut key = String::with_capacity(path.len() + 1);
    key.push('/');
    if kind != "URL" && path.contains('\\') {
        key.extend(path.chars().map(|ch| if ch == '\\' { '/' } else { ch }));
    } else {
        key.push_str(path);
    }
    key
}

// Anchor both ends before consuming the middle fragments from left to
// right. '*' is the only metacharacter. No regex or backtracking is needed.
fn filename_matches(leaf: &str, pattern: &str) -> bool {
    if leaf.is_empty() {
        return false;
    }
    let Some((prefix, rest)) = pattern.split_once('*') else {
        return leaf == pattern;
    };
    let (middle, suffix) = rest.rsplit_once('*').unwrap_or(("", rest));
    let Some(mut text) = leaf
        .strip_prefix(prefix)
        .and_then(|s| s.strip_suffix(suffix))
    else {
        return false;
    };
    for fragment in middle.split('*').filter(|part| !part.is_empty()) {
        let Some((_, after)) = text.split_once(fragment) else {
            return false;
        };
        text = after;
    }
    true
}

// Both standalone phrases and name:"two words" consume one entire term.
fn quoted_term(text: &str) -> Option<(&str, &str)> {
    let first = text.chars().next()?;
    let close = crate::artifact_uri::closing_bracket(first).unwrap_or(first);
    let (phrase, after) = text[first.len_utf8()..].split_once(close)?;
    (!phrase.trim().is_empty() && (after.is_empty() || after.starts_with(char::is_whitespace)))
        .then_some((phrase, after.trim_start()))
}

/// Iterate stable snapshot indices in display order, skipping unset bits.
#[derive(Clone)]
pub(crate) struct RowMask(u128);

impl Iterator for RowMask {
    type Item = usize;

    fn next(&mut self) -> Option<usize> {
        if self.0 == 0 {
            return None;
        }
        let id = self.0.trailing_zeros() as usize;
        self.0 &= self.0 - 1;
        Some(id)
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let count = self.0.count_ones() as usize;
        (count, Some(count))
    }
}

impl ExactSizeIterator for RowMask {}

struct MarkEdit {
    changed: u128,
    // Swap with the current anchor on both undo and redo.
    anchor: Option<usize>,
}

pub(crate) struct QuickSelect {
    items: Vec<Item>,
    seen: HashSet<Arc<str>>,
    // One bit per stable snapshot row, independent of its visible position.
    visible: u128,
    marked: u128,
    // Only an explicit single-row check starts a range.
    range_anchor: Option<usize>,
    // An XOR mask reverses a whole gesture in either direction. Entries
    // before the cursor have been applied. No terminal text is retained.
    mark_history: VecDeque<MarkEdit>,
    mark_cursor: usize,
    remaining: usize,
    limited: bool,
    error: Option<FilterError>,
}

impl QuickSelect {
    pub fn new() -> Self {
        Self {
            items: Vec::new(),
            seen: HashSet::new(),
            visible: 0,
            marked: 0,
            range_anchor: None,
            mark_history: VecDeque::new(),
            mark_cursor: 0,
            remaining: MAX_BYTES,
            limited: false,
            error: None,
        }
    }

    /// A refresh that lost its displayed frame must not retain old copy
    /// targets or claim that a valid filter failed to match anything.
    pub fn unavailable() -> Self {
        Self {
            error: Some(FilterError::Unavailable),
            remaining: 0,
            ..Self::new()
        }
    }

    pub fn mark_limited(&mut self) {
        self.limited = true;
    }

    pub(crate) fn is_limited(&self) -> bool {
        self.limited
    }

    /// Visit complete logical lines, newest first. If part of a line is
    /// hidden or missing, discard the entire line, never a partial address.
    /// The grid and all later text sources share one byte budget.
    pub fn scan_grid(
        &mut self,
        rows: usize,
        wrapped: impl Fn(usize) -> bool,
        mut read: impl FnMut(usize, &mut GridLine) -> Option<()>,
    ) {
        let mut line = GridLine {
            text: String::new(),
            remaining: self.remaining,
        };
        let mut start = rows;
        while start > 0 {
            if line.remaining == 0 || self.items.len() == MAX_ITEMS {
                self.mark_limited();
                break;
            }
            let end = start;
            start -= 1;
            while start > 0 && wrapped(start - 1) {
                start -= 1;
            }
            line.text.clear();
            if wrapped(end - 1) || !(start..end).all(|row| read(row, &mut line).is_some()) {
                self.mark_limited();
                continue;
            }
            self.scan(&line.text);
        }
        self.remaining = line.remaining;
    }

    /// Sources are delivered most recent first. Never join separate commands,
    /// or offer a suffix of a value bisected by our snapshot budget.
    pub fn scan(&mut self, text: &str) {
        self.scan_source(text, std::iter::empty(), Origin::Grid);
    }

    /// The archive keeps styles in ascending UTF-8 byte order. Walk them
    /// backwards with the logical lines, in the original byte coordinates.
    /// Omitting an entire affected line also prevents matching either side of
    /// hidden text as a standalone path.
    pub fn scan_archive(
        &mut self,
        text: &str,
        hidden: impl DoubleEndedIterator<Item = std::ops::Range<usize>>,
    ) {
        self.scan_source(text, hidden, Origin::History);
    }

    // Visit the displayed grid first. When a value is repeated in older
    // output, the first admitted occurrence keeps its origin and position.
    fn scan_source(
        &mut self,
        text: &str,
        hidden: impl DoubleEndedIterator<Item = std::ops::Range<usize>>,
        origin: Origin,
    ) {
        let mut hidden = hidden.rev().peekable();
        let mut line_end = text.strip_suffix('\n').unwrap_or(text).len();
        if self.remaining == 0 || self.items.len() == MAX_ITEMS {
            self.limited |= !text.is_empty();
            return;
        }
        let start = text.len().saturating_sub(self.remaining);
        let text = if start == 0 {
            text
        } else {
            self.limited = true;
            let start = text.ceil_char_boundary(start);
            if text.as_bytes()[start - 1] == b'\n' {
                &text[start..]
            } else {
                text[start..].split_once('\n').map_or("", |(_, tail)| tail)
            }
        };
        self.remaining = if start == 0 {
            self.remaining - text.len()
        } else {
            0
        };
        for line in text.rsplit_terminator('\n') {
            let line_start = line_end - line.len();
            while hidden.next_if(|span| span.start >= line_end).is_some() {}
            line_end = line_start.saturating_sub(1);
            if hidden.peek().is_some_and(|span| span.end > line_start) {
                self.mark_limited();
                continue;
            }
            let line = line.strip_suffix('\r').unwrap_or(line);
            let mut rest = line;
            while !rest.is_empty() {
                if self.items.len() == MAX_ITEMS {
                    self.limited = true;
                    return;
                }
                let before = rest;
                rest = rest.trim_start_matches(separator);
                let Some(first) = rest.chars().next() else {
                    break;
                };
                if let Some(after) = skip_log_word(rest) {
                    rest = after;
                    continue;
                }
                // Preserve punctuation within visible artifacts. Generic word
                // splitting would truncate a name at e.g. a full-width '('.
                let prev = before[..before.len() - rest.len()].chars().next_back();
                let Some((value, kind, after)) =
                    next_token(rest, first, prev, before.len() == line.len())
                else {
                    break;
                };
                rest = after;
                if value.is_empty() || value.len() > MAX_VALUE {
                    self.limited |= value.len() > MAX_VALUE;
                    continue;
                }
                let Some(kind) = kind.or_else(|| classify(value)) else {
                    continue;
                };
                if self.seen.contains(value) || has_invisible_text(value) {
                    continue;
                }
                // Allocate the complete key once for ASCII paths and URLs.
                // Unicode lowercase mappings can expand, e.g. dotted I.
                let mut search = String::with_capacity(kind.len() + 1 + value.len());
                search.push_str(kind);
                search.push(' ');
                search.push_str(value);
                if search.is_ascii() {
                    search.make_ascii_lowercase();
                } else {
                    search = search.to_lowercase();
                }
                let value: Arc<str> = value.into();
                self.seen.insert(value.clone());
                self.visible |= 1 << self.items.len();
                self.items.push(Item {
                    kind,
                    origin,
                    search,
                    file: None,
                    value,
                });
            }
        }
    }

    /// Only the visible index changes when the user types. Pointer identity
    /// stays attached to the original item through filtering and navigation.
    /// Return whether the displayed rows or validation feedback changed.
    pub fn filter(&mut self, query: &str) -> bool {
        let previous = (self.visible, self.error);
        self.apply_filter(query);
        previous != (self.visible, self.error)
    }

    fn apply_filter(&mut self, query: &str) {
        self.visible = 0;
        if self.error == Some(FilterError::Unavailable) {
            return;
        }
        // Check the original character count before trimming or folding.
        // A truncated exclusion can still be valid, e.g. -scheme:http[s].
        if query.len() > MAX_QUERY_CHARS && query.chars().nth(MAX_QUERY_CHARS).is_some() {
            self.error = Some(FilterError::TooLong);
            return;
        }
        self.error = None;
        if query.trim().is_empty() {
            self.visible = if self.items.len() == u128::BITS as usize {
                u128::MAX
            } else {
                (1 << self.items.len()) - 1
            };
            return;
        }
        let mut original_tokens = query.split_whitespace();
        let lowercase;
        let query = if query.is_ascii() && !query.bytes().any(|b| b.is_ascii_uppercase()) {
            query
        } else {
            lowercase = query.to_lowercase();
            &lowercase
        };
        // Each term narrows the current set, including exclusions. Parse all
        // labels before complementing a group so a typo can never widen a copy.
        let mut allowed = ALL_KINDS;
        let mut origins = Origin::Grid as u16 | Origin::History as u16;
        let mut schemes = ALL_SCHEMES;
        let mut words = Vec::new();
        let mut phrases = Vec::new();
        let mut hosts = Vec::new();
        let mut ports = Vec::new();
        let mut extensions = Vec::new();
        let mut names = Vec::new();
        let mut directories = Vec::new();
        let mut lines = Vec::new();
        let mut columns = Vec::new();
        let mut rest = query.trim_start();
        let mut since_host = rest;
        while !rest.is_empty() {
            // A minus negates a quoted phrase or a recognized field only.
            // Keep it in plain search terms such as -v and --release.
            let after_minus = rest.strip_prefix('-');
            let exclude = after_minus.is_some();
            let term = after_minus.unwrap_or(rest);
            if term.starts_with(['"', '“', '「', '『']) {
                let Some((phrase, after)) = quoted_term(term) else {
                    self.error = Some(FilterError::Phrase);
                    return;
                };
                phrases.push((phrase, exclude));
                rest = after;
                continue;
            }
            let input = rest;
            let (token, after) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
            rest = after.trim_start();
            let Some((field, list)) = token
                .strip_prefix('-')
                .unwrap_or(token)
                .split_once([':', '：'])
            else {
                words.push(token);
                continue;
            };
            if matches!(field, "scheme" | "协议") {
                let Some(mask) = label_mask(list, exclude, scheme_bit) else {
                    self.error = Some(FilterError::Scheme);
                    return;
                };
                schemes &= mask;
                continue;
            }
            if matches!(field, "host" | "主机") {
                // Validate the original host before Unicode folding can turn
                // a non-ASCII label (e.g. K) into an ASCII one. Folding can
                // change byte offsets, but preserves token boundaries.
                let skipped = since_host[..since_host.len() - input.len()]
                    .split_whitespace()
                    .count();
                since_host = rest;
                let group = original_tokens
                    .nth(skipped)
                    .and_then(|token| token.split_once([':', '：']))
                    .and_then(|(_, value)| HostGroup::parse(value, exclude));
                let Some(group) = group else {
                    self.error = Some(FilterError::Host);
                    return;
                };
                hosts.push(group);
                continue;
            }
            if matches!(field, "port" | "端口") {
                let Some(group) = PortGroup::parse(list, exclude) else {
                    self.error = Some(FilterError::Port);
                    return;
                };
                ports.push(group);
                continue;
            }
            let directory = match field {
                "dir" | "目录" => Some(DirectoryScope::Segment),
                "parent" | "父目录" => Some(DirectoryScope::Parent),
                "tree" | "目录树" => Some(DirectoryScope::Tree),
                _ => None,
            };
            if directory.is_some() || matches!(field, "name" | "文件名") {
                let error = match directory {
                    Some(DirectoryScope::Segment) => FilterError::Directory,
                    Some(_) => FilterError::DirectoryPath,
                    None => FilterError::Filename,
                };
                let pattern = if list.starts_with(['"', '“', '「', '『']) {
                    let Some((pattern, tail)) = quoted_term(&input[token.len() - list.len()..])
                    else {
                        self.error = Some(error);
                        return;
                    };
                    rest = tail;
                    pattern
                } else {
                    list
                };
                if pattern.is_empty() || pattern.contains(['"', '“', '”', '「', '」', '『', '』'])
                {
                    self.error = Some(error);
                    return;
                }
                if let Some(scope) = directory {
                    let key = match scope {
                        DirectoryScope::Segment => directory_pattern(pattern),
                        DirectoryScope::Parent | DirectoryScope::Tree => directory_path(pattern),
                    };
                    let Some(key) = key else {
                        self.error = Some(error);
                        return;
                    };
                    directories.push((scope, key, exclude));
                } else if pattern.contains(['/', '\\', '?']) {
                    self.error = Some(error);
                    return;
                } else {
                    names.push((pattern, exclude));
                }
                continue;
            }
            let column = matches!(field, "col" | "column" | "列号");
            if column || matches!(field, "line" | "行号") {
                let Some(group) = PositionGroup::parse(list, exclude) else {
                    self.error = Some(if column {
                        FilterError::Column
                    } else {
                        FilterError::Line
                    });
                    return;
                };
                if column {
                    columns.push(group);
                } else {
                    lines.push(group);
                }
                continue;
            }
            if matches!(field, "ext" | "后缀" | "扩展名") {
                let Some(group) = ExtensionGroup::parse(list, exclude) else {
                    self.error = Some(FilterError::Extension);
                    return;
                };
                extensions.push(group);
                continue;
            }
            if matches!(field, "source" | "来源") {
                let Some(mask) = label_mask(list, exclude, origin_bit) else {
                    self.error = Some(FilterError::Source);
                    return;
                };
                origins &= mask;
                continue;
            }
            if !matches!(field, "type" | "类型") {
                words.push(token);
                continue;
            }
            let Some(mask) = label_mask(list, exclude, kind_bit) else {
                self.error = Some(FilterError::Type);
                return;
            };
            allowed &= mask;
        }
        if allowed == 0 || origins == 0 || schemes == 0 {
            return;
        }
        words.sort_unstable();
        words.dedup();
        phrases.sort_unstable();
        phrases.dedup();
        directories.sort_unstable();
        directories.dedup();
        let inspect_file = !extensions.is_empty()
            || !names.is_empty()
            || !lines.is_empty()
            || !columns.is_empty()
            || !directories.is_empty();
        self.visible = self
            .items
            .iter_mut()
            .enumerate()
            .filter_map(|(id, item)| {
                if origins & item.origin as u16 == 0
                    || (allowed != ALL_KINDS
                        && kind_bit(item.kind).is_none_or(|bit| allowed & bit == 0))
                {
                    return None;
                }
                if schemes != ALL_SCHEMES {
                    let bit = if item.kind == "URL" {
                        scheme_bit(item.value.split_once("://")?.0)?
                    } else {
                        NON_URL
                    };
                    if schemes & bit == 0 {
                        return None;
                    }
                }
                if !hosts.is_empty() || !ports.is_empty() {
                    // Validate the original authority before any Unicode case folding.
                    let endpoint = match item.kind {
                        "URL" => Endpoint::url(&item.value),
                        "Address" => Endpoint::address(&item.value),
                        _ => None,
                    };
                    let host = endpoint.map(|e| e.host);
                    let port = endpoint.and_then(|e| e.port);
                    if !hosts.iter().all(|group| group.matches(host))
                        || !ports.iter().all(|group| group.matches(port))
                    {
                        return None;
                    }
                }
                // The search key starts with the ASCII category and a space.
                // Quoted terms match only text that would reach the clipboard.
                let value = &item.search[item.kind.len() + 1..];
                if inspect_file {
                    let file = item
                        .file
                        .get_or_insert_with(|| file_parts(item.kind, value));
                    let leaf = &value[file.name.clone()];
                    if !file.matches_position(&lines, &columns)
                        || !extensions.iter().all(|group| group.matches(leaf))
                        || names
                            .iter()
                            .any(|&(pattern, exclude)| filename_matches(leaf, pattern) == exclude)
                    {
                        return None;
                    }
                    if directories.iter().any(|(scope, key, exclude)| {
                        scope.matches(key, file, item.kind, value) == *exclude
                    }) {
                        return None;
                    }
                }
                (words.iter().all(|word| item.search.contains(*word))
                    && phrases
                        .iter()
                        .all(|&(phrase, exclude)| value.contains(phrase) != exclude))
                .then_some(id)
            })
            .fold(0, |mask, id| mask | (1 << id));
    }

    /// Project the marked rows in snapshot order. Keep an empty review
    /// empty so clearing the last mark cannot broaden a batch copy.
    pub fn filter_marked(&mut self) {
        if self.error.is_some() {
            return;
        }
        self.visible = self.marked;
    }

    pub fn len(&self) -> usize {
        self.visible.count_ones() as usize
    }

    pub fn results(&self) -> impl ExactSizeIterator<Item = (usize, &Item)> {
        RowMask(self.visible).map(|id| (id, &self.items[id]))
    }

    fn is_visible(&self, id: usize) -> bool {
        id < self.items.len() && self.visible & (1 << id) != 0
    }

    pub fn is_marked(&self, id: usize) -> bool {
        id < self.items.len() && self.marked & (1 << id) != 0
    }

    pub fn set_marked(&mut self, id: usize, marked: bool) {
        if self.is_visible(id) && self.is_marked(id) != marked {
            self.toggle_marks(1 << id);
            if marked {
                self.range_anchor = Some(id);
            }
        }
    }

    fn toggle_marks(&mut self, changed: u128) -> RowMask {
        // An idempotent command must not consume a step or discard redo.
        if changed != 0 {
            self.mark_history.truncate(self.mark_cursor);
            if self.mark_history.len() == MARK_HISTORY_LIMIT {
                self.mark_history.pop_front();
            }
            self.mark_history.push_back(MarkEdit {
                changed,
                anchor: self.range_anchor,
            });
            self.mark_cursor = self.mark_history.len();
            self.marked ^= changed;
            self.range_anchor = self.range_anchor.filter(|&id| self.is_marked(id));
        }
        RowMask(changed)
    }

    pub fn can_undo_marks(&self) -> bool {
        self.error.is_none() && self.mark_cursor > 0
    }

    pub fn can_redo_marks(&self) -> bool {
        self.error.is_none() && self.mark_cursor < self.mark_history.len()
    }

    pub fn undo_marks(&mut self) -> RowMask {
        if !self.can_undo_marks() {
            return RowMask(0);
        }
        self.mark_cursor -= 1;
        self.replay_marks(self.mark_cursor)
    }

    pub fn redo_marks(&mut self) -> RowMask {
        if !self.can_redo_marks() {
            return RowMask(0);
        }
        self.mark_cursor += 1;
        self.replay_marks(self.mark_cursor - 1)
    }

    fn replay_marks(&mut self, index: usize) -> RowMask {
        let edit = &mut self.mark_history[index];
        std::mem::swap(&mut self.range_anchor, &mut edit.anchor);
        self.marked ^= edit.changed;
        RowMask(edit.changed)
    }

    fn range_additions(&self, target: usize) -> u128 {
        let Some(anchor) = self.range_anchor else {
            return 0;
        };
        if !self.is_visible(anchor) || !self.is_visible(target) {
            return 0;
        }
        // Both ends are inclusive. Never shift by 128 at the last row.
        let from = u128::MAX << anchor.min(target);
        let through = u128::MAX >> (u128::BITS as usize - 1 - anchor.max(target));
        from & through & self.visible & !self.marked
    }

    pub fn can_mark_range(&self, target: usize) -> bool {
        self.range_additions(target) != 0
    }

    pub fn mark_range(&mut self, target: usize) -> RowMask {
        self.toggle_marks(self.range_additions(target))
    }

    /// Add this filter's matches without losing marks from previous queries.
    pub fn mark_matches(&mut self) -> RowMask {
        self.toggle_marks(self.visible & !self.marked)
    }

    /// Remove only this filter's matches, keeping hidden marks in the batch.
    pub fn unmark_matches(&mut self) -> RowMask {
        self.toggle_marks(self.visible & self.marked)
    }

    /// Narrow the saved batch to the marked matches. Never drop the last
    /// mark here: an empty set would make batch copy include every match.
    pub fn keep_visible_marks(&mut self) -> RowMask {
        if self.visible_marked_len() == 0 {
            return RowMask(0);
        }
        self.toggle_marks(self.marked & !self.visible)
    }

    /// Toggle only the visible rows. A second inversion of the same
    /// filter restores the batch, including any marks hidden by it.
    pub fn invert_matches(&mut self) -> RowMask {
        self.toggle_marks(self.visible)
    }

    pub fn clear_marks(&mut self) -> RowMask {
        self.toggle_marks(self.marked)
    }

    pub fn marked_len(&self) -> usize {
        self.marked.count_ones() as usize
    }

    pub fn visible_marked_len(&self) -> usize {
        (self.marked & self.visible).count_ones() as usize
    }

    pub fn batch_len(&self) -> usize {
        self.batch_rows().len()
    }

    // Hidden marks still restrict bulk copy. Never fall back to copying
    // every match just because the current filter hides all marked rows.
    fn batch_rows(&self) -> RowMask {
        RowMask(if self.marked == 0 {
            self.visible
        } else {
            self.visible & self.marked
        })
    }

    fn batch_values(&self) -> impl Iterator<Item = &str> + Clone {
        self.batch_rows().map(|id| self.items[id].value.as_ref())
    }

    pub fn filter_error(&self) -> Option<&'static str> {
        match self.error? {
            FilterError::Unavailable => Some("Snapshot unavailable"),
            FilterError::TooLong => Some("Filter too long"),
            FilterError::Line => Some("Invalid line"),
            FilterError::Column => Some("Invalid column"),
            FilterError::Directory => Some("Invalid directory"),
            FilterError::DirectoryPath => Some("Invalid directory path"),
            FilterError::Filename => Some("Invalid filename"),
            FilterError::Type => Some("Invalid type"),
            FilterError::Source => Some("Invalid source"),
            FilterError::Scheme => Some("Invalid scheme"),
            FilterError::Host => Some("Invalid host"),
            FilterError::Port => Some("Invalid port"),
            FilterError::Phrase => Some("Invalid phrase"),
            FilterError::Extension => Some("Invalid extension"),
        }
    }

    pub fn filter_hint(&self) -> Option<&'static str> {
        match self.error? {
            FilterError::Unavailable => {
                Some("Cannot read the displayed terminal. Press F5 to retry.")
            }
            FilterError::TooLong => {
                Some("Shorten the filter to 2048 characters and check the last term.")
            }
            FilterError::Line => Some("Try line:7,12-20 or -行号：8-10"),
            FilterError::Column => Some("Try col:3,8-12 or -列号：2"),
            FilterError::Directory => Some("Try dir:src/ui or -目录：“生成 文件”"),
            FilterError::DirectoryPath => Some("Try parent:src or tree:./src -tree:./src/build"),
            FilterError::Filename => {
                Some("Try name:main.rs or -文件名：*.test.* · Only * is a wildcard")
            }
            FilterError::Type => Some("Try type:path,url or -类型：地址、哈希"),
            FilterError::Source => Some("Try source:grid, source:history or -来源：历史"),
            FilterError::Scheme => Some("Try scheme:https,wss or -协议：ssh、git+ssh"),
            FilterError::Host => Some("Try host:example.org,::1 or -主机：*.example.org"),
            FilterError::Port => Some("Try port:443,8000-8099 or -端口：22 · Range 0–65535"),
            FilterError::Extension => Some("Try ext:rs,md or -后缀：tar.gz"),
            FilterError::Phrase => Some("Use paired quotes, e.g. “年度 报告” or -“临时 文件”"),
        }
    }

    pub fn status(&self) -> String {
        use std::fmt::Write;
        let mut status = match self.filter_error() {
            Some(error) => error.to_owned(),
            None => format!("{} of {}", self.len(), self.items.len()),
        };
        if self.marked != 0 {
            let _ = write!(
                status,
                " · {}/{} marked",
                self.visible_marked_len(),
                self.marked_len()
            );
        }
        if self.is_limited() {
            status.push_str(" · Limited snapshot");
        }
        status
    }

    /// A named row must still belong to the filter. Bulk copy is explicit,
    /// bounded by the snapshot budget, and never adds a trailing newline.
    pub fn copy_row(&self, id: usize) -> Option<String> {
        self.is_visible(id)
            .then(|| self.items[id].value.to_string())
    }

    pub fn copy_at(&self, position: usize) -> Option<String> {
        self.results()
            .nth(position)
            .map(|(_, item)| item.value.to_string())
    }

    /// Keep snapshot order and exact spelling. Search keys may change UTF-8
    /// byte lengths, so parse the original text for this explicit projection.
    pub fn distinct_paths(&self) -> impl Iterator<Item = &str> {
        let mut seen = HashSet::new();
        self.batch_rows().filter_map(move |id| {
            let item = &self.items[id];
            if item.kind != "Path" {
                return None;
            }
            let value = item.value.as_ref();
            let file = file_parts(item.kind, value);
            let path = file.path(value);
            seen.insert(path).then_some(path)
        })
    }

    pub fn copy_paths(&self) -> Option<String> {
        let paths: Vec<_> = self.distinct_paths().collect();
        (!paths.is_empty()).then(|| paths.join("\n"))
    }

    /// Count all three menu actions in one pass over the source locations.
    pub fn path_counts(&self) -> (usize, usize, usize) {
        let mut paths = 0;
        let mut directories = HashSet::new();
        let mut names = HashSet::new();
        for path in self.distinct_paths() {
            paths += 1;
            if let Some(parts) = path_components(path) {
                directories.extend(parts.parent);
                names.insert(parts.name);
            }
        }
        (paths, directories.len(), names.len())
    }

    fn copy_components(&self, project: fn(PathComponents<'_>) -> Option<&str>) -> Option<String> {
        let mut seen = HashSet::new();
        let values: Vec<_> = self
            .distinct_paths()
            .filter_map(path_components)
            .filter_map(project)
            .filter(|&value| seen.insert(value))
            .collect();
        (!values.is_empty()).then(|| values.join("\n"))
    }

    pub fn copy_directories(&self) -> Option<String> {
        self.copy_components(|parts| parts.parent)
    }

    pub fn copy_file_names(&self) -> Option<String> {
        self.copy_components(|parts| Some(parts.name))
    }

    /// Only original, visible values belong in the JSON array. Do not
    /// overwrite the clipboard with [] while a filter is incomplete.
    pub fn copy_json(&self) -> Option<String> {
        let values: Vec<&str> = self.batch_values().collect();
        if values.is_empty() {
            return None;
        }
        serde_json::to_string(&values).ok()
    }

    pub fn copy_all(&self) -> Option<String> {
        let mut values = self.batch_values();
        let first = values.next()?;
        let bytes = first.len() + values.clone().map(|value| value.len() + 1).sum::<usize>();
        let mut text = String::with_capacity(bytes);
        text.push_str(first);
        for value in values {
            text.push('\n');
            text.push_str(value);
        }
        Some(text)
    }
}

// Validate the full list before applying an exclusion. A typo in the
// last label must never expose other values to a bulk copy.
fn label_mask(list: &str, exclude: bool, bit: impl Fn(&str) -> Option<u16>) -> Option<u16> {
    let mut group = 0;
    for label in list.split([',', '，', '、']) {
        group |= bit(label)?;
    }
    Some(if exclude { !group } else { group })
}

fn origin_bit(label: &str) -> Option<u16> {
    match label {
        "grid" | "screen" | "屏幕" | "网格" => Some(Origin::Grid as u16),
        "history" | "历史" => Some(Origin::History as u16),
        _ => None,
    }
}

// Share the scanner's exact allowlist. A separate bit lets exclusions
// preserve paths, addresses and identifiers that have no URL scheme.
const URL_SCHEMES: &[&str] = &[
    "https", "http", "ws", "wss", "ssh", "git", "git+ssh", "ftp", "sftp", "file",
];
const NON_URL: u16 = 1 << URL_SCHEMES.len();
const ALL_SCHEMES: u16 = NON_URL | (NON_URL - 1);

fn scheme_bit(label: &str) -> Option<u16> {
    URL_SCHEMES
        .iter()
        .position(|scheme| label.eq_ignore_ascii_case(scheme))
        .map(|index| 1 << index)
}

const ALL_KINDS: u16 = 0b11111;

fn kind_bit(label: &str) -> Option<u16> {
    match label {
        "Path" | "path" | "路径" => Some(1),
        "URL" | "url" | "网址" | "链接" => Some(2),
        "Address" | "address" | "地址" => Some(4),
        "Hash" | "hash" | "哈希" => Some(8),
        "UUID" | "uuid" | "标识符" => Some(16),
        _ => None,
    }
}

fn separator(ch: char) -> bool {
    matches!(
        ch,
        ' ' | '\t'
            | '<'
            | '>'
            | '|'
            | '，'
            | '。'
            | '；'
            | '、'
            | '：'
            | '（'
            | '）'
            | '【'
            | '】'
            | '“'
            | '”'
            | '「'
            | '」'
            | '《'
            | '》'
            | '『'
            | '』'
    )
}

fn quote(ch: char) -> bool {
    matches!(ch, '"' | '\'' | '\x60')
}

// A token that failed artifact validation must still consume its whole
// wrapper. The classifier below rejects the full invalid URI, without
// offering an apparent path from the middle of the destination.
fn next_token(
    text: &str,
    first: char,
    prev: Option<char>,
    line_start: bool,
) -> Option<(&str, Option<&'static str>, &str)> {
    use crate::artifact_uri::{take, visible_uri, wrapped_body};
    let diagnostic = line_start && prev.is_none_or(char::is_whitespace);
    if diagnostic {
        if let Some((path, after)) = windows_diagnostic(text) {
            return Some((path, Some("Path"), after));
        }
    }
    if let Some((uri, after)) = take(text, prev) {
        return Some((uri, Some("Path"), after));
    }
    if let Some((left, right, body)) = wrapped_body(text, prev) {
        let (target, after) = wrapped_target(body, left, right, true)?;
        let target = crate::artifact_uri::markdown_destination(target);
        if let Some(inner) = target.strip_prefix('<').and_then(|s| s.strip_suffix('>')) {
            let kind = (visible_uri(&body[1..], Some('<'), false) == Some(inner)).then_some("Path");
            return Some((inner, kind, after));
        }
        return Some((target, None, after));
    }
    if quote(first) {
        // An unterminated quote must not turn a prefix into a match.
        let (token, after) = text[first.len_utf8()..].split_once(first)?;
        let kind = diagnostic_kind(token, followed_by_colon(after));
        return Some((token, kind, after));
    }
    // The generic separator pass consumed an opening CJK quote. Treat
    // only path-led text as a single filename, leaving quoted prose and
    // Markdown to the normal tokenizer. Never fall back to a clipped name.
    if let Some(left @ ('“' | '「' | '『')) = prev {
        let right = crate::artifact_uri::closing_bracket(left)?;
        let head = text.split(separator).next()?;
        let windows = windows_path(head);
        if windows || path_tail(head).is_some() {
            // A Windows directory can end with a backslash before the quote.
            let (token, after) = wrapped_target(text, left, right, !windows)?;
            return Some((token, None, after));
        }
    }
    let (token, after) = text.split_at(word_end(text));
    if diagnostic {
        if let Some(location) = grep_location(token) {
            return Some((location, Some("Path"), &text[location.len() + 1..]));
        }
    }
    let value = unquote(token);
    let kind = diagnostic_kind(value, token.ends_with("):") || followed_by_colon(after));
    Some((value, kind, after))
}

fn followed_by_colon(after: &str) -> bool {
    after.trim_start().starts_with([':', '：'])
}

// A bare dotted call like console.log(1) is ambiguous. Require a diagnostic
// colon for sibling files. Leave absolute paths and URIs to classify.
fn diagnostic_kind(value: &str, colon: bool) -> Option<&'static str> {
    (value.ends_with(')')
        && !value.starts_with(r"\\")
        && !value.contains(['/', ':', '='])
        && (colon || value.contains('\\'))
        && diagnostic_location(value.rsplit('\\').next()?).is_some())
    .then_some("Path")
}

// Compilers often leave Windows paths with spaces unquoted. Only look
// ahead once, at the beginning of a line, up to the diagnostic colon.
fn windows_diagnostic(text: &str) -> Option<(&str, &str)> {
    // Parallel MSBuild jobs prefix each diagnostic with e.g. "12>".
    let text = text
        .trim_start_matches(|c: char| c.is_ascii_digit())
        .strip_prefix('>')
        .map_or(text, str::trim_start);
    if !windows_path(text) {
        return None;
    }
    let rest = text.get(2..)?;
    let (path, after) = text.split_at(2 + rest.find([':', '：'])?);
    let path = path.trim_end();
    // Prefer separate entries when the first word is already a file
    // or a complete location followed by a second diagnostic.
    if let Some((first, _)) = path.split_once(' ') {
        let leaf = first.rsplit(['/', '\\']).next()?;
        if leaf
            .rsplit_once('.')
            .is_some_and(|(stem, ext)| !stem.is_empty() && !ext.is_empty())
        {
            return None;
        }
    }
    if path.contains(['\t', '|', '"', '<', '>', '*', '?'])
        || [" /", " \\", " ./", " .\\", " ../", " ..\\", "\\ ", "/ "]
            .iter()
            .any(|s| path.contains(s))
    {
        return None;
    }
    diagnostic_location(path.rsplit(['/', '\\']).next()?)?;
    Some((path, after.strip_prefix([':', '：'])?))
}

// Consume one complete destination, leaving any adjacent link for the
// next iteration. Balanced parentheses and escaped delimiters are data.
fn wrapped_target(
    body: &str,
    left: char,
    right: char,
    backslash_escapes: bool,
) -> Option<(&str, &str)> {
    let mut depth = 0;
    let mut escaped = false;
    for (i, c) in body.char_indices() {
        if !escaped {
            if c == right {
                if depth == 0 {
                    return Some((&body[..i], &body[i + c.len_utf8()..]));
                }
                depth -= 1;
            } else if c == left {
                depth += 1;
            }
        }
        escaped = backslash_escapes && c == '\\' && !escaped;
    }
    None
}

/// Shell quoting is recognized at token boundaries. An apostrophe in
/// "can't open" or in a filename must not swallow the rest of the line.
fn word_end(text: &str) -> usize {
    let mut previous = '\0';
    let mut escaped = false;
    let mut path = false;
    let mut nested = Vec::new();
    for (offset, ch) in text.char_indices() {
        // Only scan a potential label at an unescaped opening bracket.
        // This keeps runs of escaped brackets linear in the input size.
        if offset > 0
            && !escaped
            && matches!(ch, '[' | '(')
            && (text[offset + 1..].starts_with(crate::artifact_uri::PREFIX)
                || (!path
                    && ch == '['
                    && crate::artifact_uri::markdown_body(&text[offset..]).is_some()))
        {
            return offset;
        }
        let in_word = ch == '\'' && !matches!(previous, '=' | ':' | '(' | '[' | '{' | ',');
        // After a directory separator, CJK brackets can be part of the
        // filename. Keep paired delimiters but stop at the outer prose wrapper.
        if path && !ch.is_ascii() && separator(ch) {
            if nested.last() == Some(&ch) {
                nested.pop();
            } else if let Some(close) = crate::artifact_uri::closing_bracket(ch) {
                if text[offset + ch.len_utf8()..].starts_with(crate::artifact_uri::PREFIX) {
                    return offset;
                }
                nested.push(close);
            } else {
                return offset;
            }
        } else if (separator(ch) && !(escaped && ch == ' ' && !windows_path(text)))
            || (quote(ch) && !in_word)
        {
            return offset;
        }
        path |= matches!(ch, '/' | '\\');
        escaped = ch == '\\' && !escaped;
        previous = ch;
    }
    text.len()
}

/// Strip prose and shell punctuation only at the boundary. An internal
/// query, anchor, balanced URL parentheses or IPv6 brackets are data.
fn unquote(token: &str) -> &str {
    let mut value = token.trim_start_matches(['(', '{']);
    if let Some((key, rhs)) = value.split_once('=') {
        if key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
        {
            value = rhs;
        }
    }
    value = value.trim_end_matches([',', ';', '}', '!']);
    if !value.ends_with("/..") && !value.ends_with("/.") {
        value = value.trim_end_matches('.');
    }
    if !value.ends_with("::") {
        value = value.strip_suffix(':').unwrap_or(value);
    }
    if value.ends_with(')') {
        let opens = value.matches('(').count();
        let closes = value.matches(')').count();
        let trim = closes
            .saturating_sub(opens)
            .min(value.len() - value.trim_end_matches(')').len());
        value = &value[..value.len() - trim];
    }
    if let Some(inner) = value.strip_prefix('[').and_then(|v| v.strip_suffix(']')) {
        return inner;
    }
    value
}

fn has_invisible_text(text: &str) -> bool {
    text.chars().any(|ch| {
        ch.is_control()
            || ch == '\u{fffd}'
            || jterm_core::review_input::is_terminal_visual_spoofing_character(ch)
    })
}

fn diagnostic_file(name: &str) -> bool {
    let Some((stem, extension)) = name.rsplit_once('.') else {
        return false;
    };
    !stem.is_empty()
        && !name.contains([':', '#', '?', '='])
        && extension.bytes().any(|b| b.is_ascii_alphabetic())
        && extension
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'+' | b'-'))
}

// rg -n and git grep can attach the match directly to the coordinates.
// Only separate an unquoted, line-leading path with a directory component:
// a dotted hostname and a port are otherwise indistinguishable from a file.
fn grep_location(token: &str) -> Option<&str> {
    let local = if token.as_bytes().get(1) == Some(&b':') && windows_path(token) {
        &token[2..]
    } else {
        token
    };
    let (path, fields) = local.split_once(':')?;
    let (line, body) = fields.split_once(':')?;
    position(line)?;
    let body = match body.split_once(':') {
        Some((column, rest)) if column.bytes().all(|b| b.is_ascii_digit()) => {
            // A bare IPv6 address may start with a plausible column. Never
            // split it into two different, independently copyable values.
            if body.parse::<std::net::Ipv6Addr>().is_ok() {
                return None;
            }
            position(column)?;
            rest
        }
        _ => body,
    };
    let first = *body.as_bytes().first()?;
    // Only accept a digit-led match when the entire payload can stand on
    // its own. Extra coordinates and invalid ports stay ambiguous.
    if (first.is_ascii_digit()
        && body.parse::<std::net::Ipv4Addr>().is_err()
        && body.parse::<std::net::SocketAddrV4>().is_err()
        && !(body.len() == 36 && uuid::Uuid::try_parse(body).is_ok()))
        || matches!(first, b':' | b'+' | b'-')
        || path.starts_with(['(', '[', '{'])
        || (path.starts_with(r"\\") && !windows_path(path))
        || path.contains(['=', '#', '?'])
        || !diagnostic_file(path.rsplit_once(['/', '\\'])?.1)
        // Do not turn either side of an inadmissible token into a match.
        || has_invisible_text(token)
    {
        return None;
    }
    Some(&token[..token.len() - body.len() - 1])
}

// MSVC, Roslyn and tsc print file.ext(line[,column]). Reject malformed
// positions as a whole so filename filters never strip a partial suffix.
fn diagnostic_location(leaf: &str) -> Option<(&str, u32, Option<u32>)> {
    let (name, location) = leaf.strip_suffix(')')?.rsplit_once('(')?;
    if !diagnostic_file(name) {
        return None;
    }
    let (line, column) = match location.split_once(',') {
        Some((line, column)) => (line, Some(position(column)?)),
        None => (location, None),
    };
    Some((name, position(line)?, column))
}

fn windows_path(value: &str) -> bool {
    if let Some(unc) = value.strip_prefix(r"\\") {
        return unc.split_once('\\').is_some_and(|(host, share)| {
            !host.is_empty()
                && !host.contains(['/', ':', ' ', '\t'])
                && !matches!(host, "?" | ".")
                && !share.is_empty()
                && !share.starts_with('\\')
        });
    }
    matches!(
        value.as_bytes(),
        [b'a'..=b'z' | b'A'..=b'Z', b':', b'\\' | b'/', ..]
    ) && value.as_bytes().get(1..4) != Some(b"://")
}

// Dates and fractions in prose are not path prefixes. A quoted directory
// prefix may end at the slash when the filename starts with a space.
fn path_tail(value: &str) -> Option<&str> {
    let (dir, tail) = value.split_once('/')?;
    (!dir.contains(['=', ':']) && !value.bytes().all(|b| b.is_ascii_digit() || b == b'/'))
        .then_some(tail)
}

// These whitespace-delimited log words lack the punctuation needed
// for paths, URLs or addresses. A hash or UUID can still be surrounded
// by parentheses or prose punctuation. Check its normal spelling before
// skipping it, and leave all oversized words to the regular limit check.
fn skip_log_word(text: &str) -> Option<&str> {
    let mut end = 0;
    let mut decorated = false;
    for byte in text.bytes().take(MAX_VALUE + 1) {
        match byte {
            b' ' | b'\t' => break,
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'_' | b'-' => {}
            b'+' | b'#' | b'!' | b';' | b',' | b'(' | b')' | b'{' | b'}' => decorated = true,
            _ => return None,
        }
        end += 1;
    }
    if end == 0 || end > MAX_VALUE {
        return None;
    }
    let word = &text[..end];
    if end >= 7 && identifier(if decorated { unquote(word) } else { word }).is_some() {
        return None;
    }
    Some(&text[end..])
}

fn identifier(value: &str) -> Option<&'static str> {
    if matches!(value.len(), 7..=40 | 64)
        && value.bytes().all(|b| b.is_ascii_hexdigit())
        && (value.len() >= 40 || value.bytes().any(|b| b.is_ascii_alphabetic()))
    {
        return Some("Hash");
    }
    if value.len() == 36 && uuid::Uuid::try_parse(value).is_ok() {
        return Some("UUID");
    }
    None
}

fn classify(value: &str) -> Option<&'static str> {
    // Device namespaces are not UNC file shares.
    if value.starts_with(r"\\.\") || value.starts_with(r"\\?\") {
        return None;
    }
    // Only the bounded URI parser above can admit an artifact. A broken
    // wrapper or invalid escape must never fall back to a shorter token.
    if value.starts_with(crate::artifact_uri::PREFIX) {
        return None;
    }
    if let Some((scheme, rest)) = value.split_once("://") {
        return (!rest.is_empty()
            && !value.contains(' ')
            && (!rest.starts_with('/') || scheme.eq_ignore_ascii_case("file"))
            && scheme_bit(scheme).is_some())
        .then_some("URL");
    }
    if let Some(kind) = identifier(value) {
        return Some(kind);
    }
    if (value.contains('.') || value.contains(':')) && Endpoint::address(value).is_some() {
        return Some("Address");
    }
    // Markdown source links often omit the directory for sibling files.
    // Keep the complete line anchor, without treating a bare #L42 as a path.
    if let Some((name, fragment)) = value.split_once('#') {
        if std::path::Path::new(name)
            .extension()
            .is_some_and(|ext| !ext.is_empty())
            && !name.contains([':', '=', '?'])
            && name.parse::<IpAddr>().is_err()
            && SourceSpan::anchor(fragment).is_some()
        {
            return Some("Path");
        }
    }
    let base = value
        .rsplit_once(':')
        .filter(|(_, suffix)| !suffix.is_empty() && suffix.bytes().all(|b| b.is_ascii_digit()));
    if base.is_some_and(|(path, _)| path.parse::<IpAddr>().is_ok()) {
        // An invalid port on an IP cannot be a source file line number.
        return None;
    }
    if base.is_some_and(|(path, _)| path.contains('.') && !path.starts_with(':'))
        || path_tail(value).is_some_and(|name| !name.is_empty())
        || windows_path(value)
    {
        return Some("Path");
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filter_changes_include_row_identity_and_errors_even_when_counts_agree() {
        let mut picker = QuickSelect::new();
        picker.scan("./one.rs:2 ./two.md:4");
        picker.set_marked(0, true);
        assert!(picker.filter("one"));
        assert!(!picker.filter("EXT:rs"));
        assert!(picker.filter("two"));
        assert!(!picker.filter("name:two.md"));
        assert_eq!(picker.copy_all(), None);
        assert!(picker.filter("no-match"));
        assert!(picker.filter("line:0"));
        assert!(!picker.filter("line:0-"));
        assert!(picker.filter("col:0"));
        assert!(picker.filter("no-match"));
        assert!(picker.filter("one"));
        assert_eq!(picker.copy_all().as_deref(), Some("./one.rs:2"));
    }

    #[test]
    fn scheme_filters_match_only_the_leading_scheme_of_scanned_urls() {
        let values = [
            "HTTPS://Api.Example.org:443/src/Main.rs#L7C2",
            "wss://chat.example.org:443/socket",
            "ssh://https@host/https?next=https://api.example.org:443/",
            "Git+SSH://git@example.org/project",
            "http://host/scheme:https#wss://other",
            "file:///tmp/说明.md",
            "127.0.0.1:443",
            "./https/cache",
            "sandbox:/mnt/data/https.md",
            "https://old.example.org/index",
        ];
        let mut picker = QuickSelect::new();
        picker.scan(&values[..9].join(" "));
        picker.scan_archive(values[9], std::iter::empty());
        assert_eq!(picker.copy_all(), Some(values.join("\n")));
        for (query, indices) in [
            ("ScHeMe:hTtPs,WSS", &[0, 1, 9][..]),
            ("协议：https、ssh", &[0, 2, 9]),
            ("scheme:ssh，git+ssh -协议：SSH", &[3]),
            ("scheme:https,ssh scheme:ssh,http", &[2]),
            ("scheme:wss scheme:ws", &[]),
            ("scheme:file ext:md", &[5]),
            ("type:address scheme:https", &[]),
            ("-scheme:https,wss", &[2, 3, 4, 5, 6, 7, 8]),
            ("type:url -scheme:https,wss", &[2, 3, 4, 5]),
            ("scheme:https host:*.example.org port:443 col:2", &[0]),
            ("来源：历史 协议：HTTPS", &[9]),
            ("「scheme:https」", &[4]),
        ] {
            picker.filter(query);
            assert_eq!(picker.filter_error(), None, "{query}");
            let hits: Vec<_> = indices.iter().map(|&i| values[i]).collect();
            assert_eq!(
                picker.copy_all(),
                (!hits.is_empty()).then(|| hits.join("\n")),
                "{query}"
            );
            assert_eq!(
                picker.copy_json(),
                (!hits.is_empty()).then(|| serde_json::to_string(&hits).unwrap()),
                "{query}"
            );
        }
    }

    #[test]
    fn all_supported_schemes_are_distinct_and_never_bypass_endpoint_validation() {
        let mut picker = QuickSelect::new();
        for scheme in URL_SCHEMES {
            picker.scan(&format!("{scheme}://host/path"));
        }
        picker.scan("unknown://host/path https:///broken ./file.rs");
        for scheme in URL_SCHEMES {
            picker.filter(&format!("scheme:{scheme}"));
            assert_eq!(picker.copy_all(), Some(format!("{scheme}://host/path")));
        }
        picker.filter(&format!("-scheme:{}", URL_SCHEMES.join(",")));
        assert_eq!(picker.copy_all().as_deref(), Some("./file.rs"));
        let mut picker = QuickSelect::new();
        picker.scan(concat!(
            "https://bad..example.org:443/ https://example.org:99999/ ",
            "https://a@b@example.org:443/ http://example.org:443/ ",
            "https://example.org/ https://example.org:443/"
        ));
        picker.filter("scheme:https host:example.org port:443");
        assert_eq!(
            picker.copy_all().as_deref(),
            Some("https://example.org:443/")
        );
    }

    #[test]
    fn overlong_filters_never_copy_or_mark_a_valid_prefix() {
        let mut picker = QuickSelect::new();
        picker.scan("http://first.test https://second.test");
        let exact = format!(
            "{}-scheme:https",
            "　".repeat(MAX_QUERY_CHARS - "-scheme:https".len())
        );
        picker.filter(&exact);
        assert_eq!(picker.copy_all().as_deref(), Some("http://first.test"));
        picker.mark_matches();

        // Removing the last character of the overlong input would instead
        // exclude HTTP and expose the HTTPS result.
        for query in [format!(" {exact}"), " ".repeat(MAX_QUERY_CHARS + 1)] {
            picker.filter(&query);
            assert_eq!(picker.filter_error(), Some("Filter too long"));
            assert_eq!(picker.copy_at(0), None);
            assert_eq!(picker.copy_row(0), None);
            assert_eq!(picker.copy_all(), None);
            assert_eq!(picker.copy_json(), None);
            picker.mark_matches();
            assert_eq!(picker.marked_len(), 1);
        }
        picker.filter(&exact);
        assert_eq!(picker.filter_error(), None);
        assert_eq!(
            picker.copy_json().as_deref(),
            Some(r#"["http://first.test"]"#)
        );
    }

    #[test]
    fn invalid_scheme_lists_block_every_copy_route_and_preserve_hidden_marks() {
        let mut picker = QuickSelect::new();
        picker.scan("https://example.org/ ./file.rs");
        picker.scan_archive("SFTP://Old.Example.org/file.rs", std::iter::empty());
        picker.set_marked(2, true);
        for invalid in [
            "",
            ",http",
            "ssh,",
            "http、，wss",
            "https://",
            "http:",
            "git++ssh",
            "https*",
            "htps",
            "mailto",
            "sandbox",
            "ſsh",
            "ＦＴＰ",
            "https/path",
        ] {
            for prefix in ["scheme:", "-协议：", "type:path -scheme:http,"] {
                let query = format!("{prefix}{invalid}");
                picker.filter(&query);
                assert_eq!(picker.filter_error(), Some("Invalid scheme"), "{query}");
                assert!(picker.filter_hint().unwrap().contains("scheme:"));
                assert_eq!(picker.copy_row(0), None);
                assert_eq!(picker.copy_at(0), None);
                assert_eq!(picker.copy_json(), None);
                assert_eq!(picker.copy_all(), None);
            }
        }
        picker.filter("scheme:https");
        assert_eq!(picker.copy_at(0).as_deref(), Some("https://example.org/"));
        assert_eq!(picker.batch_len(), 0);
        assert_eq!(picker.copy_all(), None);
        picker.filter("scheme:https,sftp");
        assert_eq!(picker.batch_len(), 1);
        assert_eq!(
            picker.copy_json().as_deref(),
            Some(r#"["SFTP://Old.Example.org/file.rs"]"#)
        );
    }

    #[test]
    fn host_filters_use_only_the_authority_and_copy_the_whole_value() {
        let values = [
            "HTTPS://Example.ORG:8443/src/Foo.rs#L7C2",
            "git+ssh://git@API.example.org:22/org/project",
            "wss://deep.api.EXAMPLE.org./chat",
            "https://example.org@other.test/example.org?next=example.org#example.org",
            "https://notexample.org/",
            "https://example.org.invalid/",
            "./example.org/code.rs",
            r"\\example.org\share\doc.md",
            "file:///example.org/Readme",
            "https://user%40team@old.example.org?a=1",
        ];
        let mut picker = QuickSelect::new();
        picker.scan(&values[..9].join(" "));
        picker.scan_archive(values[9], std::iter::empty());
        assert_eq!(picker.copy_all(), Some(values.join("\n")));
        for (query, indices) in [
            ("HoSt:exAmple.org", &[0][..]),
            ("主机：*.Example.org", &[1, 2, 9]),
            ("host:*.example.org -主机：*.api.example.org", &[1, 9]),
            ("host:*.example.org host:api.example.org", &[1]),
            ("host:example.org,*.example.org source:history", &[9]),
            ("host:example.org dir:src col:2", &[0]),
            ("host:other.test", &[3]),
            ("host:example.org host:other.test", &[]),
            ("-host:example.org、*.example.org", &[3, 4, 5, 6, 7, 8]),
        ] {
            picker.filter(query);
            assert_eq!(picker.filter_error(), None, "{query}");
            let hits: Vec<_> = indices.iter().map(|&i| values[i]).collect();
            assert_eq!(
                picker.copy_all(),
                (!hits.is_empty()).then(|| hits.join("\n")),
                "{query}"
            );
            assert_eq!(
                picker.copy_json(),
                (!hits.is_empty()).then(|| serde_json::to_string(&hits).unwrap()),
                "{query}"
            );
        }
    }

    #[test]
    fn host_filters_compare_ips_by_value_and_ignore_valid_ports() {
        let mut picker = QuickSelect::new();
        picker.scan(concat!(
            "192.0.2.1:22 192.0.2.10 192.0.2.1 http://192.0.2.1:80/ ",
            "2001:DB8::1 [2001:db8:0:0::1]:443 ssh://user@[2001:db8::1]:22/repo ",
            "LocalHost:3000 http://localhost:80#intro ::1 http://[::1] ",
            "https://other.test/host:localhost"
        ));
        for (query, expected) in [
            (
                "host:192.0.2.1",
                "192.0.2.1:22\n192.0.2.1\nhttp://192.0.2.1:80/",
            ),
            (
                "主机：2001:db8::1 type:address",
                "2001:DB8::1\n[2001:db8:0:0::1]:443",
            ),
            (
                "host:[2001:0db8::1] type:url",
                "ssh://user@[2001:db8::1]:22/repo",
            ),
            (
                "host:LOCALHOST，::1",
                "LocalHost:3000\nhttp://localhost:80#intro\n::1\nhttp://[::1]",
            ),
            ("host:localhost,[::1] -type:url", "LocalHost:3000\n::1"),
            ("「host:localhost」", "https://other.test/host:localhost"),
        ] {
            picker.filter(query);
            assert_eq!(picker.copy_all().as_deref(), Some(expected), "{query}");
        }
    }

    #[test]
    fn port_filters_share_the_host_authority_and_copy_original_values() {
        let values = [
            "HTTPS://API.Example.org:00443/src/Main.rs#L7C2",
            "ssh://git:443@api.example.org:22/repo",
            "https://api.example.org/port:443",
            "127.0.0.1:0",
            "LocalHost:8000",
            "[2001:DB8::1]:8099",
            "http://[2001:db8::1]:65535/",
            "192.0.2.3:443",
            "./file.rs:443",
            "wss://old.example.org:8098?port=443",
        ];
        let mut picker = QuickSelect::new();
        picker.scan(&values[..9].join(" "));
        picker.scan_archive(values[9], std::iter::empty());
        assert_eq!(picker.copy_all(), Some(values.join("\n")));
        for (query, indices) in [
            ("PoRt:443", &[0, 7][..]),
            ("host:*.example.org port:443,8000-8099", &[0, 9]),
            ("port:22 主机：api.example.org", &[1]),
            ("主机：api.example.org -端口：22、443", &[2]),
            ("端口：0、22，65535", &[1, 3, 6]),
            ("type:address port:8000-8099", &[4, 5]),
            ("host:2001:0db8::1 port:8099-65535", &[5, 6]),
            ("port:0-65535 -port:1-65534", &[3, 6]),
            ("port:443-443 port:00443 col:2", &[0]),
            ("port:22 port:443", &[]),
            ("source:history port:8098", &[9]),
            ("-port:0-65535", &[2, 8]),
            ("「port:443」", &[2]),
        ] {
            picker.filter(query);
            assert_eq!(picker.filter_error(), None, "{query}");
            let hits: Vec<_> = indices.iter().map(|&i| values[i]).collect();
            assert_eq!(
                picker.copy_all(),
                (!hits.is_empty()).then(|| hits.join("\n")),
                "{query}"
            );
            assert_eq!(
                picker.copy_json(),
                (!hits.is_empty()).then(|| serde_json::to_string(&hits).unwrap()),
                "{query}"
            );
        }
    }

    #[test]
    fn port_filters_ignore_non_authority_numbers_and_invalid_endpoints() {
        let mut picker = QuickSelect::new();
        picker.scan(concat!(
            "https://example.org/ http://example.org?next=http://host:80/ ",
            "https://example.org/path:443#L443 http://example.org#:443 ",
            "ssh://user:443@example.org/ http://[2001:db8::443]/ 2001:db8::443 ::1 ",
            "127.0.0.1 ./src.rs:443:1 Program.cs(443) example.org:443 ",
            "https://bad..host:443/ https://user@@example.org:443/ http://:443/ ",
            "https://host:80:443/ https://host:+443/ https://host:65536/ ",
            "https://2001:db8::1:443/ https://[::1]:443x/ file://host:443/x ",
            "127.0.0.1:65536 localhost:+443 [::1]:65536 https://ok.test:80/"
        ));
        picker.filter("port:0-65535");
        assert_eq!(picker.copy_all().as_deref(), Some("https://ok.test:80/"));
    }

    #[test]
    fn malformed_port_exclusions_block_all_copy_routes_and_recover() {
        let mut picker = QuickSelect::new();
        picker.scan("https://example.org:443/ ./other");
        for invalid in [
            "",
            ",80",
            "80,",
            "1、，2",
            "-1",
            "+80",
            "80-",
            "1--2",
            "2-1",
            "1-2-3",
            "65536",
            "0-65536",
            "0xffff",
            "４４３",
            "http",
            "80:90",
        ] {
            for prefix in ["port:", "-端口：", "type:path -port:22,"] {
                let query = format!("{prefix}{invalid}");
                picker.filter(&query);
                assert_eq!(picker.filter_error(), Some("Invalid port"), "{query}");
                assert!(picker.filter_hint().unwrap().contains("port:"));
                assert_eq!(picker.copy_row(0), None);
                assert_eq!(picker.copy_at(0), None);
                assert_eq!(picker.copy_all(), None);
                assert_eq!(picker.copy_json(), None);
            }
        }
        picker.filter("port:443");
        assert_eq!(
            picker.copy_row(0).as_deref(),
            Some("https://example.org:443/")
        );
        assert_eq!(picker.copy_row(1), None);
    }

    #[test]
    fn malformed_authorities_never_supply_a_host() {
        let mut picker = QuickSelect::new();
        picker.scan(concat!(
            "https://user@other.test@example.org/x https://@example.org/ ",
            "ssh://user%4@other.test/x ssh://user%ZZ@other.test/x ",
            r"https://other.test\@example.org/x https://example.org\@other.test/x ",
            "https://example.org:65536/ https://example.org:+1/ https://example.org:/ ",
            "https://example.org:80:81/ https://%65xample.org/ https://.example.org/ ",
            "http://bad..example.org/ http://-bad.example.org/ file://user@example.org/a ",
            "https://2001:db8::1/ https://[::1]:-1/ https://[::1]extra/ ",
            "https://[127.0.0.1]/ https://[example.org]/ http://K.example.org/ ",
            "https://?url=example.org https://#example.org example.org:443"
        ));
        assert!(picker.len() > 0);
        picker.filter("host:example.org,*.example.org,other.test,127.0.0.1,2001:db8::1,::1");
        assert_eq!(picker.filter_error(), None);
        assert_eq!(picker.copy_all(), None);
    }

    #[test]
    fn invalid_host_groups_block_every_copy_route_and_recover() {
        let mut picker = QuickSelect::new();
        picker.scan("https://example.org/ ./other");
        for invalid in [
            "",
            ",example.org",
            "example.org,",
            "example.org，、other.test",
            "*",
            "*.127.0.0.1",
            "e*.org",
            "*..org",
            ".org",
            "-bad.org",
            "bad-.org",
            "a..org",
            "a/b",
            "a@b",
            "example.org:80",
            "https://example.org",
            "127.0.0.256",
            "127.1",
            "1::2::3",
            "[::1]:443",
            "[::1",
            "[127.0.0.1]",
            "user?foo",
            "user#foo",
            "K.example.org",
            &"a".repeat(64),
        ] {
            for prefix in ["host:", "-主机：", "type:path -host:ok.test,"] {
                let query = format!("{prefix}{invalid}");
                picker.filter(&query);
                assert_eq!(picker.filter_error(), Some("Invalid host"), "{query}");
                assert!(picker.filter_hint().unwrap().contains("host:"));
                assert_eq!(picker.copy_row(0), None);
                assert_eq!(picker.copy_at(0), None);
                assert_eq!(picker.copy_all(), None);
                assert_eq!(picker.copy_json(), None);
            }
        }
        picker.filter("host:example.org");
        assert_eq!(picker.copy_row(0).as_deref(), Some("https://example.org/"));
        assert_eq!(picker.copy_row(1), None);
        // Multi-word terms can change length during case conversion.
        picker.filter("“İ test” 主机：Example.ORG dir:\"two words\" -host:K.example.org");
        assert_eq!(picker.filter_error(), Some("Invalid host"));
    }

    #[test]
    fn directory_filters_match_whole_components_and_preserve_visible_spelling() {
        let mut picker = QuickSelect::new();
        let values = [
            "./src/UI/views/Main.rs:7:2",
            "src-old/ui/other.rs:7:2",
            r"C:\My Project\src\ui\Main.cs(7,2)",
            r"\\src\share\lib\other.cs(7,2)",
            "https://src/docs/ui.rs?path=/src/ui/#L7",
            "https://example.test/src/ui/Main.rs#L7",
            "sandbox:/mnt/data/src/ui/说明.pdf#L7",
            "./docs/src",
            "./src/views/ui/next.rs",
            "./İtem/年度 报告/表.csv",
            "127.0.0.1:1234",
        ];
        for value in values {
            picker.scan(&format!("\"{value}\""));
        }
        assert_eq!(picker.copy_all(), Some(values.join("\n")));
        for (query, indices) in [
            ("dir:src", &[0, 2, 5, 6, 8][..]),
            ("目录：src/UI/", &[0, 2, 5, 6]),
            (r"DiR:src\ui -dir:views line:7", &[2, 5, 6]),
            ("type:path dir:src/ui col:2 ext:rs", &[0]),
            ("dir:ui dir:src -目录：src/ui", &[8]),
            ("目录：“my project/src” name:*.cs", &[2]),
            ("dir:share/lib", &[3]),
            ("dir:docs -type:path", &[4]),
            ("dir:mnt/data", &[6]),
            ("dir:i\u{307}tem 目录：「年度 报告」", &[9]),
            ("-dir:src", &[1, 3, 4, 7, 9, 10]),
            ("dir:example.test", &[]),
            ("dir:src dir:docs", &[]),
        ] {
            picker.filter(query);
            assert_eq!(picker.filter_error(), None, "{query}");
            let hits: Vec<_> = indices.iter().map(|&i| values[i]).collect();
            assert_eq!(
                picker.copy_all(),
                (!hits.is_empty()).then(|| hits.join("\n")),
                "{query}"
            );
            assert_eq!(
                picker.copy_json(),
                (!hits.is_empty()).then(|| serde_json::to_string(&hits).unwrap()),
                "{query}"
            );
        }
    }

    #[test]
    fn parent_and_tree_filters_use_the_whole_explicit_path_and_component_boundaries() {
        let mut picker = QuickSelect::new();
        let values = [
            "src/a.rs:7:2",
            "src/ui/B.rs#L8",
            "src/UI-old/c.rs:9",
            "src-old/d.rs",
            "./src/e.rs",
            "/src/f.rs",
            "/root.rs",
            "https://example.org/src/g.rs#L7",
            "README.md#L1",
            "./src/",
            "src/ui/sub/h.rs:8",
        ];
        picker.scan(&values[..10].join(" "));
        picker.scan_archive(values[10], std::iter::empty());
        assert_eq!(picker.copy_all(), Some(values.join("\n")));
        for (query, indices) in [
            ("Parent:SrC/ line:7 col:2", &[0][..]),
            ("tree:src", &[0, 1, 2, 10]),
            ("目录树：src -父目录：src -tree:src/ui", &[2]),
            (r"Tree:src\ui -parent:src/ui/", &[10]),
            ("tree:src dir:ui -source:history", &[1]),
            ("parent:./src", &[4]),
            ("tree:.", &[4]),
            ("tree:/", &[5, 6]),
            ("父目录：/", &[6]),
            ("tree:src -tree:src", &[]),
            ("-tree:src", &[3, 4, 5, 6, 7, 8, 9]),
            ("-parent:src type:url dir:src", &[7]),
        ] {
            picker.filter(query);
            assert_eq!(picker.filter_error(), None, "{query}");
            assert_eq!(
                picker.results().map(|(id, _)| id).collect::<Vec<_>>(),
                indices,
                "{query}"
            );
        }
        picker.filter("tree:src -parent:src");
        picker.mark_matches();
        picker.filter("parent:src");
        assert_eq!(picker.copy_paths(), None);
        assert_eq!(picker.copy_directories(), None);
        picker.filter("parent:src/ui");
        assert_eq!(picker.copy_paths().as_deref(), Some("src/ui/B.rs"));
        picker.filter_marked();
        assert_eq!(
            picker.copy_directories().as_deref(),
            Some("src/ui\nsrc/UI-old\nsrc/ui/sub")
        );
    }

    #[test]
    fn parent_and_tree_filters_preserve_roots_unc_hosts_and_artifact_paths() {
        let mut picker = QuickSelect::new();
        picker.scan(r#"C:\a.cs:2 "C:\My Project/src\case.cs(8,2)" D:/other.cs"#);
        picker.scan(
            r#"\\host\share\a.rs \\host\share\lib\b.rs \\host\share-old\c.rs \\other\share\d.rs"#,
        );
        picker.scan("sandbox:/mnt/data/图%20表/file.rs#ref/fragment /mnt/data/file.rs:1");
        picker.scan("「./İtem/年度 报告/表.csv:8」");
        assert_eq!(picker.len(), 10);
        for (query, indices) in [
            (r"parent:C:\", &[0][..]),
            ("tree:c:/", &[0, 1]),
            (r#"parent:"c:/My Project\src" col:2"#, &[1]),
            (r"父目录：\\HOST\share\", &[3]),
            ("tree://host/share", &[3, 4]),
            ("tree:/", &[8]),
            ("parent:sandbox:/mnt/data/图%20表", &[7]),
            (
                "目录树：sandbox:/mnt/data -tree:sandbox:/mnt/data/图%20表/file.rs#ref",
                &[7],
            ),
            ("父目录：「./i\u{307}tem/年度 报告」 line:8", &[9]),
        ] {
            picker.filter(query);
            assert_eq!(picker.filter_error(), None, "{query}");
            assert_eq!(
                picker.results().map(|(id, _)| id).collect::<Vec<_>>(),
                indices,
                "{query}"
            );
        }
        assert_eq!(
            picker.copy_directories().as_deref(),
            Some("./İtem/年度 报告")
        );
    }

    #[test]
    fn column_filters_require_explicit_valid_coordinates() {
        let mut picker = QuickSelect::new();
        picker.scan(concat!(
            "./ok.rs:7:003 Program.cs(7,2): Note ./x.rs:3 ./x.cs(3) ./x.rs#L2-L9 ",
            "./x.cs(3,0) ./x.cs(3,2,1) ./x.rs:0:2 ./x.rs:1:2:3 ./x.rs:7:0 ",
            "./x.rs:4294967296:2 ./x.rs:7:4294967296 https://host:3/a?col=2#L3 ",
            "./last.rs:1:4294967295 127.0.0.1:2"
        ));
        picker.scan_archive("src/历史.rs:7:2:match", std::iter::empty());
        for (query, expected) in [
            (
                "col:1-4294967295",
                "./ok.rs:7:003\nProgram.cs(7,2)\n./last.rs:1:4294967295\nsrc/历史.rs:7:2",
            ),
            ("COLUMN:2,3 -来源：历史", "./ok.rs:7:003\nProgram.cs(7,2)"),
            (
                "行号：7 列号：1、2-4 -col:3",
                "Program.cs(7,2)\nsrc/历史.rs:7:2",
            ),
            ("source:history dir:src col:2", "src/历史.rs:7:2"),
            ("line:7 -列号：2", "./ok.rs:7:003\n./x.rs#L2-L9"),
            ("column:4294967295", "./last.rs:1:4294967295"),
        ] {
            picker.filter(query);
            assert_eq!(picker.copy_all().as_deref(), Some(expected), "{query}");
        }
        picker.filter("col:1");
        assert_eq!(picker.len(), 0);
    }

    #[test]
    fn source_links_match_explicit_column_endpoints_and_preserve_spelling() {
        let values = [
            "Main.rs#L007C002",
            "./src/主.rs#L7C2-L9C4",
            "https://example.test/src/Lib.ts?rev=3#L7C8-L9C2",
            "sandbox:/mnt/data/n.md#L7-9",
            "./doc.rs#L7C2-L7C5",
            "src/Past.rs#l9c4294967295",
        ];
        let mut picker = QuickSelect::new();
        picker.scan(&format!(
            "[source]({}) {}",
            values[0],
            values[1..5].join(" ")
        ));
        picker.scan_archive(values[5], std::iter::empty());
        assert_eq!(picker.copy_all(), Some(values.join("\n")));
        for (query, indices) in [
            ("name:main.rs column:2", &[0][..]),
            ("dir:src line:7 col:2", &[1]),
            ("dir:src 行号：9 列号：2", &[2]),
            ("line:8", &[1, 2, 3]),
            ("line:8 col:2", &[]),
            ("col:2 col:4", &[1]),
            ("line:7 col:2 col:4", &[]),
            ("dir:src line:7 -col:4", &[1, 2]),
            ("line:7 -col:2", &[2, 3]),
            ("line:9 -col:2", &[1, 3, 5]),
            ("line:7 line:9 -col:2", &[3]),
            ("line:7 line:9 -col:4", &[2, 3]),
            ("line:7 line:9 col:2", &[]),
            ("line:7,9 col:2", &[0, 1, 2, 4]),
            ("line:7 col:5", &[4]),
            ("line:7 col:3", &[]),
            ("-line:8 col:2", &[0, 4]),
            ("source:history col:4294967295", &[5]),
            ("ext:md col:2", &[]),
        ] {
            picker.filter(query);
            assert_eq!(picker.filter_error(), None, "{query}");
            let hits: Vec<_> = indices.iter().map(|&i| values[i]).collect();
            assert_eq!(
                picker.copy_all(),
                (!hits.is_empty()).then(|| hits.join("\n")),
                "{query}"
            );
            assert_eq!(
                picker.copy_json(),
                (!hits.is_empty()).then(|| serde_json::to_string(&hits).unwrap()),
                "{query}"
            );
        }
    }

    #[test]
    fn incomplete_reversed_and_malformed_anchors_never_supply_partial_coordinates() {
        for fragment in [
            "L0C2",
            "L1C0",
            "L1C+2",
            "L1C",
            "L1C2-L3C",
            "L1C3-L1C1",
            "L2C1-L1C2",
            "L1C2-L3",
            "L1-L2C3",
            "L1C2-3C4",
            "L1C2#L3",
            "L1C2-L3C4foo",
            "L1C4294967296",
            "L3-1",
            "L1-4294967296",
        ] {
            let mut picker = QuickSelect::new();
            picker.scan(&format!("a.rs#{fragment}"));
            assert_eq!(picker.copy_all(), None, "{fragment}");
            picker.scan(&format!("./x.rs#{fragment} https://host/a.rs#{fragment} sandbox:/mnt/data/file.rs#{fragment}"));
            for query in ["line:1-4294967295", "col:1-4294967295"] {
                picker.filter(query);
                assert_eq!(picker.copy_all(), None, "{fragment} {query}");
            }
        }
    }

    #[test]
    fn broken_directory_and_column_exclusions_cannot_widen_a_copy() {
        let mut picker = QuickSelect::new();
        picker.scan("src/main.rs:7:2 ./other.rs:8");
        for (error, queries) in [
            (
                "Invalid directory",
                &[
                    "dir:",
                    "-目录：",
                    "dir:/",
                    "dir:/src",
                    "-dir:src//ui",
                    "dir:src/*",
                    "dir:src?",
                    "-目录：“未配对",
                    "dir:\"\"",
                    "dir:\"src\"other",
                    "dir:src”",
                ][..],
            ),
            (
                "Invalid directory path",
                &[
                    "parent:",
                    "-目录树：",
                    "-父目录：“未配对",
                    "tree:\"src\"tail",
                    "-tree:src/*",
                    "parent:src?",
                    "tree:/src//ui",
                    "parent:src//",
                    "-tree://",
                    r"parent:\\host",
                    "-parent:C:",
                    "tree:C:relative",
                    "-tree:https://host/src",
                ],
            ),
            (
                "Invalid column",
                &[
                    "col:",
                    "-列号：",
                    "-column:3-1",
                    "col:0",
                    "列号：7、",
                    "col:4294967296",
                    "line:7 -column:+2",
                    "type:url type:path -col:1-",
                ],
            ),
        ] {
            for query in queries {
                picker.filter(query);
                assert_eq!(picker.filter_error(), Some(error), "{query}");
                assert!(picker.filter_hint().is_some());
                assert_eq!(picker.copy_row(0), None);
                assert_eq!(picker.copy_at(0), None);
                assert_eq!(picker.copy_json(), None);
                assert_eq!(picker.copy_all(), None);
                assert_eq!(picker.copy_paths(), None);
                assert_eq!(picker.copy_directories(), None);
            }
        }
        picker.filter("dir:src col:2");
        assert_eq!(picker.copy_at(0).as_deref(), Some("src/main.rs:7:2"));
        assert_eq!(picker.copy_row(1), None);
    }

    #[test]
    fn source_filters_distinguish_older_output_and_keep_the_displayed_duplicate() {
        let mut picker = QuickSelect::new();
        picker.scan("./now.rs:42 ./shared.rs:42");
        picker.scan_archive(
            "./shared.rs:42 ./old.rs:42 https://example.test/a",
            std::iter::empty(),
        );
        picker.scan_archive("./old.rs:42 ./other.txt", std::iter::empty());
        let visible = "./now.rs:42\n./shared.rs:42";
        let older = "./old.rs:42\nhttps://example.test/a\n./other.txt";
        let all = format!("{visible}\n{older}");
        for query in [
            "source:grid",
            "SOURCE:SCREEN",
            "来源：屏幕",
            "来源:网格",
            "-source:history",
        ] {
            picker.filter(query);
            assert_eq!(picker.copy_all().as_deref(), Some(visible), "{query}");
            assert_eq!(picker.copy_row(2), None);
        }
        for query in [
            "来源：历史",
            "source:history",
            "-来源:屏幕",
            "source:grid、history -source:grid",
        ] {
            picker.filter(query);
            assert_eq!(picker.copy_all().as_deref(), Some(older), "{query}");
            assert_eq!(picker.copy_row(1), None);
            let (_, item) = picker.results().next().unwrap();
            assert_eq!(item.hint(0), "Alt+1  ·  Path  ·  History");
            assert_eq!(item.hint(9), "Path  ·  History");
        }
        picker.filter("来源：历史，屏幕");
        assert_eq!(picker.copy_all().as_deref(), Some(all.as_str()));
        picker.filter("source:history type:path line:42");
        assert_eq!(picker.copy_json().as_deref(), Some(r#"["./old.rs:42"]"#));
        picker.filter("source:grid source:history");
        assert_eq!(picker.len(), 0);
        assert!(picker.filter_error().is_none());
    }

    #[test]
    fn source_filter_never_expands_a_snapshot_or_revives_concealed_output() {
        let mut picker = QuickSelect::new();
        picker.scan("./visible");
        picker.scan_archive("./hidden ./other", std::iter::once(2..7));
        picker.filter("source:history");
        assert_eq!(picker.copy_at(0), None);
        picker.filter("source:grid");
        assert_eq!(picker.copy_at(0).as_deref(), Some("./visible"));
        for query in [
            "source:",
            "-source:history,",
            "来源：空",
            "source:grid -来源：屏幕、未知",
            "source:grid source:history -source:xx",
        ] {
            picker.filter(query);
            assert_eq!(picker.filter_error(), Some("Invalid source"), "{query}");
            assert_eq!(picker.copy_all(), None);
            assert_eq!(picker.copy_row(0), None);
            assert_eq!(picker.copy_json(), None);
        }
        picker.filter("type:path -source:history");
        assert_eq!(picker.copy_at(0).as_deref(), Some("./visible"));
        picker.filter(r#""source:grid""#);
        assert_eq!(picker.filter_error(), None);
        assert_eq!(picker.len(), 0);
    }

    #[test]
    fn unavailable_snapshot_never_enables_copy_after_a_query_edit() {
        let mut picker = QuickSelect::unavailable();
        for query in ["", "line:1", "line:", "/tmp"] {
            picker.filter(query);
            assert_eq!(picker.status(), "Snapshot unavailable");
            assert!(picker.filter_hint().unwrap().contains("F5"));
            assert_eq!(picker.copy_row(0), None);
            assert_eq!(picker.copy_at(0), None);
            assert_eq!(picker.copy_all(), None);
            assert_eq!(picker.copy_json(), None);
        }
    }

    #[test]
    fn line_filters_overlap_real_source_spans_and_copy_exact_values() {
        let values = [
            "src/İtem.RS:12:4",
            "README.md#L7-L12",
            "Program.cs(8,3)",
            r"C:\My Files\主程序.cs(21)",
            "https://host:12/src/Main.rs?x=3#L20-L30",
            "sandbox:/mnt/data/table.csv#L5",
            "127.0.0.1:12",
            "./test.rs",
            "./src/main.rs:0007",
            "./last.rs:4294967295:1",
            "./line:word",
        ];
        let mut picker = QuickSelect::new();
        picker.scan(r#"src/İtem.RS:12:4 README.md#L7-L12 Program.cs(8,3): error "C:\My Files\主程序.cs(21)" https://host:12/src/Main.rs?x=3#L20-L30 sandbox:/mnt/data/table.csv#L5 127.0.0.1:12 ./test.rs ./src/main.rs:0007 ./last.rs:4294967295:1 ./line:word"#);
        assert_eq!(picker.copy_all(), Some(values.join("\n")));
        for (query, indices) in [
            ("LiNe:12", &[0, 1][..]),
            ("行号：8", &[1, 2]),
            ("line:4-7,21 -类型：网址", &[1, 3, 5, 8]),
            ("行号：5、8-12，30 -line:10", &[0, 2, 4, 5]),
            ("line:20-25 line:28-31 ext:rs", &[4]),
            ("line:12 name:i\u{307}tem.rs", &[0]),
            ("type:path name:*.rs -行号：7-12", &[7, 9]),
            ("-line:1-4294967295", &[6, 7, 10]),
            ("line:4294967295", &[9]),
            ("line:007 ext:RS", &[8]),
            ("「line:word」", &[10]),
            ("line:3", &[]), // A column, port or query parameter is not a line.
            ("line:4", &[]),
            ("line:12 -line:12", &[]),
        ] {
            picker.filter(query);
            assert_eq!(picker.filter_error(), None, "{query}");
            let hits: Vec<_> = indices.iter().map(|&i| values[i]).collect();
            assert_eq!(
                picker.copy_all(),
                (!hits.is_empty()).then(|| hits.join("\n")),
                "{query}"
            );
            assert_eq!(
                picker.copy_json(),
                (!hits.is_empty()).then(|| serde_json::to_string(&hits).unwrap()),
                "{query}"
            );
        }
    }

    #[test]
    fn invalid_line_filters_block_every_copy_route_and_recover() {
        let mut picker = QuickSelect::new();
        picker.scan("./main.rs:7 ./other.rs:8");
        for bad in [
            "line:",
            "-行号：",
            "line:-5",
            "line:7-",
            "line:8-7",
            "line:0",
            "line:1-0",
            "line:+7",
            "line:1-+7",
            "-line:7,",
            "行号：7、、8",
            "-line:7-8-9",
            "line:7:2",
            "line:4294967296",
            "line:1-4294967296",
            "line:７",
            "type:url type:path -line:bad",
        ] {
            picker.filter(bad);
            assert_eq!(picker.filter_error(), Some("Invalid line"), "{bad}");
            assert!(picker.filter_hint().unwrap().contains("line:"));
            assert_eq!(picker.copy_row(0), None);
            assert_eq!(picker.copy_at(0), None);
            assert_eq!(picker.copy_json(), None);
            assert_eq!(picker.copy_all(), None);
        }
        picker.filter("line:8");
        assert_eq!(picker.filter_error(), None);
        assert_eq!(picker.copy_row(0), None);
        assert_eq!(picker.copy_at(0).as_deref(), Some("./other.rs:8"));
    }

    #[test]
    fn malformed_locations_and_unrelated_url_numbers_do_not_supply_lines() {
        let mut picker = QuickSelect::new();
        picker.scan(concat!(
            "./x.rs:0 ./x.rs:4:0 ./x.rs:0:5 ./x.rs:4:5:6 ./x.rs::5 ./x.rs:+4:5 ",
            "./x.rs:4294967296:5 ./x.rs:4:4294967296 ./x.rs#L0 ./x.rs#L7-L5 ",
            "./x.rs#L4294967296 ./x.rs#L8-L9-L10 ./x.rs#file:7 ./dir/:7 ",
            "./x.cs(0,7) ./x.cs(7,0) ./x.cs(1,2,3) https://host:7 https://host#L7 ",
            "https://host/?x=other.rs#L7 https://host/src.rs:7 https://host/a#page=7 ",
            "https://host/a?line=7 https://host/a#L1-L5?x=7 https://host/a#ref#L7 ",
            "sandbox:/mnt/data/table.csv#page=7 ./ok.rs:7:1",
        ));
        picker.filter("line:1-4294967295");
        assert_eq!(picker.copy_all().as_deref(), Some("./ok.rs:7:1"));
        picker.filter("name:x.rs ext:rs");
        assert_eq!(
            picker.copy_all().as_deref(),
            Some("./x.rs:0\n./x.rs:4:0\n./x.rs:0:5\n./x.rs:4294967296:5\n./x.rs:4:4294967296")
        );
    }

    #[test]
    fn plain_log_words_preserve_identifiers_and_the_snapshot_limit() {
        let hash = "1".repeat(40);
        let uuid = "550e8400-e29b-41d4-a716-446655440000";
        let text = format!(
            "build_tag warning -n 01234567 (abcdef0),\t{{{uuid}}} {hash}; abcdef0 ./ok {}",
            "x".repeat(MAX_VALUE + 1)
        );
        let mut picker = QuickSelect::new();
        picker.scan(&text);
        assert_eq!(
            picker.copy_all(),
            Some(format!("abcdef0\n{uuid}\n{hash}\n./ok"))
        );
        assert!(picker.limited);
    }

    #[test]
    fn ambiguous_coordinates_and_invalid_addresses_never_imply_a_column() {
        for token in [
            "src/log.ini:8:2001:db8::1",
            "src/log.ini:8:1:2:3:4:5:6:7:8",
            "src/log.ini:8:127.0.0.1:65536",
            "src/log.ini:8:0:127.0.0.1",
            "src/log.ini:8:3:127.0.0.256",
            "src/log.ini:8:3:1:2",
            "src/log.ini:8:1234567890123456789012345678901234567890",
        ] {
            assert_eq!(grep_location(token), None, "{token}");
        }
    }

    #[test]
    fn grep_lines_keep_the_location_and_scan_the_result_separately() {
        let cases = [
            (
                "src/库/reader_test.rs:25:let path = \"./a\";",
                "src/库/reader_test.rs:25\n./a",
            ),
            ("  ./src/lib.rs:32:9:fn helper() {}", "./src/lib.rs:32:9"),
            (
                "./src/lib.rs:41:https://example.test/x",
                "./src/lib.rs:41\nhttps://example.test/x",
            ),
            ("src/读取.rs:6:提示：完成", "src/读取.rs:6"),
            ("src/log.ini:8:127.0.0.1", "src/log.ini:8\n127.0.0.1"),
            (
                "src/log.ini:8:127.0.0.1:8000",
                "src/log.ini:8\n127.0.0.1:8000",
            ),
            (
                "src/log.ini:8:3:127.0.0.1:80",
                "src/log.ini:8:3\n127.0.0.1:80",
            ),
            (
                "src/list.txt:9:4:16fd2706-8baf-433b-82eb-8c7fada847da",
                "src/list.txt:9:4\n16fd2706-8baf-433b-82eb-8c7fada847da",
            ),
            (r"C:\src\mod.cpp:18:4:error: failed", r"C:\src\mod.cpp:18:4"),
            (
                "src/test.ts:14:./docs/ref.md#L1",
                "src/test.ts:14\n./docs/ref.md#L1",
            ),
        ];
        for (row, expected) in cases {
            let mut picker = QuickSelect::new();
            picker.scan(row);
            assert_eq!(picker.copy_all().as_deref(), Some(expected), "{row}");
            picker.filter("line:5-41 type:path");
            assert_eq!(
                picker.copy_all().as_deref(),
                expected.lines().next(),
                "{row}"
            );
        }
    }

    #[test]
    fn grep_never_salvages_part_of_a_token_with_invisible_bytes() {
        for row in [
            "src/x.rs:7:5:\u{fffd}",
            "src/x.rs:7:5:./other\0.txt",
            "src/\u{202e}x.rs:7:./other",
            "\0src/x.rs:7:./other",
            "src/x.rs:7:\u{200b}hidden",
        ] {
            let mut picker = QuickSelect::new();
            picker.scan(row);
            assert_eq!(picker.copy_all(), None, "{row:?}");
        }
    }

    #[test]
    fn grep_locations_never_repair_malformed_coordinates_or_split_literal_names() {
        for row in [
            "src/x.rs:0:fn",
            "src/x.rs:1:0:fn",
            "src/x.rs:1:2:3",
            "src/x.rs:1:2:3:fn",
            "src/x.rs:+7:fn",
            "src/x.rs:7:-3:fn",
            "src/x.rs:7:4294967296:fn",
            "src/x.rs:4294967296:fn",
            "src/x.rs::7:fn",
            "src/x.rs:7::name",
            "https://example.test/src/x.rs:7:fn",
            "https://example.test:7:fn",
            "127.0.0.1:8080:fn",
            "[::1]:8080:fn",
            "example.test:8080:fn",
            r"\\.\pipe\bad.cs:7:alert",
            r"\\?\UNC\srv\share\bad.cs:7:alert",
            "2026-12-26T14:07:22",
            "src/a.rs?x=5:7:fn",
            "other ./one.rs:5:value",
            "'./one.rs:5:value'",
            "「./one.rs:5:value」",
            "[x](./one.rs:5:value)",
        ] {
            let mut picker = QuickSelect::new();
            picker.scan(row);
            picker.filter("line:1-4294967295");
            assert_eq!(picker.copy_all(), None, "{row}");
        }
    }

    #[test]
    fn windows_diagnostics_keep_spaces_without_swallowing_neighbours() {
        let cases = [
            (
                r"12>C:\Program Files\src\foo.cs(3): error",
                r"C:\Program Files\src\foo.cs(3)",
            ),
            (
                r"C:\one.cs(1) Program.cs(8,3): error",
                "C:\\one.cs(1)\nProgram.cs(8,3)",
            ),
            (
                r"C:\file.txt src/next.rs(3): error",
                "C:\\file.txt\nsrc/next.rs(3)",
            ),
            (
                r"\\.\pipe\bad.cs:3 \\?\UNC/srv/share/bad.cs(7) ./ok",
                "./ok",
            ),
            (
                r"C:/Program Files/src/Foo.cs(12,7): error",
                "C:/Program Files/src/Foo.cs(12,7)",
            ),
            (
                r"  \\server\share\My Project\主程序.cs(8,3) : error",
                r"\\server\share\My Project\主程序.cs(8,3)",
            ),
            (
                r"C:\Program Files (x86)\App\main.cpp(42)：错误",
                r"C:\Program Files (x86)\App\main.cpp(42)",
            ),
            (
                r#" "src\My Lib.cs(3,1)" "Program.cs(8,3)": error"#,
                "src\\My Lib.cs(3,1)\nProgram.cs(8,3)",
            ),
            (
                r"\\server\share\ ./next C:\dir\ ./end",
                "\\\\server\\share\\\n./next\nC:\\dir\\\n./end",
            ),
            (
                r"C:\other ./src/next.rs(3): error",
                "C:\\other\n./src/next.rs(3)",
            ),
            (
                r"\\.\pipe\bad.cs(7) \\?\UNC\srv\share\bad.cs(7) ./ok",
                "./ok",
            ),
        ];
        for (text, expected) in cases {
            let mut picker = QuickSelect::new();
            picker.scan(text);
            assert_eq!(picker.copy_all().as_deref(), Some(expected), "{text}");
        }
    }

    #[test]
    fn compiler_locations_preserve_coordinates_and_require_a_valid_suffix() {
        let text = concat!(
            r"Program.cs(8,3): error index.ts(5,6) : note 主程序.cs(23)：错误 ",
            r"src\Lib.cs(3,1) C:/src/Main.cpp(42) 「C:/项目 甲/源.cpp(12,7)」 ",
            r"\\server\share\readme.txt console.log(1) Math.min(1,2) 192.0.2.1(8): ",
            r"bad.cs(0): bad.cs(1,0): bad.cs(+1): bad.cs(2,): bad.cs(1,2,3): ",
            r"bad.cs(4294967296): report(2026): .cs(7): c://invalid ",
            r"./x.cs(0) ./x.cs(2,3,4) ./x.cs(backup) https://host/x.cs(7) ./src/值.cs(4294967295,9)",
        );
        let expected = [
            "Program.cs(8,3)",
            "index.ts(5,6)",
            "主程序.cs(23)",
            r"src\Lib.cs(3,1)",
            "C:/src/Main.cpp(42)",
            "C:/项目 甲/源.cpp(12,7)",
            r"\\server\share\readme.txt",
            "./x.cs(0)",
            "./x.cs(2,3,4)",
            "./x.cs(backup)",
            "https://host/x.cs(7)",
            "./src/值.cs(4294967295,9)",
        ];
        let mut picker = QuickSelect::new();
        picker.scan(text);
        assert_eq!(picker.copy_all(), Some(expected.join("\n")));
        for (query, indices) in [
            ("name:main.cpp", &[4][..]),
            ("文件名：源.cpp", &[5]),
            ("ext:cs", &[0, 2, 3, 11]),
            ("后缀：cpp，ts", &[1, 4, 5]),
            ("name:x.cs(*)", &[7, 8, 9, 10]),
        ] {
            picker.filter(query);
            let values: Vec<_> = indices.iter().map(|&i| expected[i]).collect();
            assert_eq!(
                picker.copy_json(),
                Some(serde_json::to_string(&values).unwrap()),
                "{query}"
            );
        }
    }

    #[test]
    fn paired_cjk_quotes_keep_path_spaces_and_do_not_join_neighbors() {
        let text = concat!(
            r#"报告：“./本月 报告（终稿）.pdf”「src/示例 1.rs:9」『C:\My Files\图.png』，./next "#,
            r#"「C:\」 “C:\My Files\” ./later “2026/12/26 ./note” “说明 ./normal” "#,
            r#"“"./A B" ./last” “./坏� /tmp/leak” “./open suffix"#,
        );
        let expected = [
            "./本月 报告（终稿）.pdf",
            "src/示例 1.rs:9",
            r"C:\My Files\图.png",
            "./next",
            r"C:\",
            r"C:\My Files\",
            "./later",
            "./note",
            "./normal",
            "./A B",
            "./last",
        ];
        let mut picker = QuickSelect::new();
        picker.scan(text);
        assert_eq!(picker.copy_all().unwrap(), expected.join("\n"));
    }

    #[test]
    fn marks_follow_rows_across_filters_and_limit_only_batch_copy() {
        let mut picker = QuickSelect::new();
        let values = [
            "https://API.example.org:8443/x",
            "./src/one.rs:7",
            "./src/two.rs:8",
            r"C:\历史\old.rs",
        ];
        picker.scan(&values[..3].join(" "));
        picker.scan_archive(values[3], std::iter::empty());
        assert_eq!(picker.batch_len(), 4);
        assert_eq!(picker.marked_len(), 0);
        picker.set_marked(3, true);
        picker.set_marked(1, true);
        picker.set_marked(1, true);
        assert_eq!(picker.status(), "4 of 4 · 2/2 marked");
        let marked = [values[1], values[3]];
        assert_eq!(picker.copy_all(), Some(marked.join("\n")));
        assert_eq!(
            picker.copy_json(),
            Some(serde_json::to_string(&marked).unwrap())
        );
        assert_eq!(picker.copy_at(0).as_deref(), Some(values[0]));
        assert_eq!(picker.copy_row(2).as_deref(), Some(values[2]));

        picker.filter("dir:src");
        picker.set_marked(3, false); // Hidden marks cannot be toggled by stale row callbacks.
        picker.set_marked(0, true);
        assert!(picker.is_marked(3));
        assert!(!picker.is_marked(0));
        assert_eq!(picker.status(), "2 of 4 · 1/2 marked");
        assert_eq!(picker.batch_len(), 1);
        assert_eq!(picker.copy_all().as_deref(), Some(values[1]));
        assert_eq!(picker.copy_json().as_deref(), Some(r#"["./src/one.rs:7"]"#));
        assert_eq!(picker.copy_row(3), None);
        picker.set_marked(1, false);
        assert_eq!(picker.status(), "2 of 4 · 0/1 marked");
        assert_eq!(picker.batch_len(), 0);
        assert_eq!(picker.copy_all(), None);
        assert_eq!(picker.copy_json(), None);
        assert_eq!(picker.copy_at(1).as_deref(), Some(values[2]));

        picker.mark_limited();
        picker.filter("-port:443-");
        assert_eq!(
            picker.status(),
            "Invalid port · 0/1 marked · Limited snapshot"
        );
        assert_eq!(picker.batch_len(), 0);
        assert_eq!(picker.copy_all(), None);
        assert_eq!(picker.copy_json(), None);
        picker.filter("");
        assert_eq!(picker.status(), "4 of 4 · 1/1 marked · Limited snapshot");
        assert_eq!(picker.copy_all().as_deref(), Some(values[3]));
        picker.filter("source:grid");
        picker.clear_marks();
        assert_eq!(picker.status(), "3 of 4 · Limited snapshot");
        assert_eq!(picker.batch_len(), 3);
        assert_eq!(picker.copy_all(), Some(values[..3].join("\n")));
        picker.filter("");
        assert!(!picker.is_marked(3));
        assert_eq!(
            picker.copy_json(),
            Some(serde_json::to_string(&values).unwrap())
        );
    }

    #[test]
    fn mark_matches_unions_filters_and_never_marks_an_invalid_exclusion() {
        let mut picker = QuickSelect::new();
        picker.scan("https://example.org/a ./other.rs ssh://example.org/b");
        picker.scan_archive("https://example.org/c", std::iter::empty());
        picker.filter("scheme:https");
        picker.mark_matches();
        picker.mark_matches();
        assert_eq!(picker.status(), "2 of 4 · 2/2 marked");
        for query in ["-scheme:https,unknown", "no-such-needle"] {
            picker.filter(query);
            picker.mark_matches();
            assert_eq!(picker.marked_len(), 2);
            assert_eq!(picker.copy_json(), None);
        }
        picker.filter("协议：ssh");
        picker.mark_matches();
        assert_eq!(picker.status(), "1 of 4 · 1/3 marked");
        assert_eq!(picker.copy_all().unwrap(), "ssh://example.org/b");
        picker.filter("");
        assert_eq!(
            picker.copy_json().unwrap(),
            r#"["https://example.org/a","ssh://example.org/b","https://example.org/c"]"#
        );
    }

    #[test]
    fn unmark_matches_keeps_hidden_marks_and_blocks_empty_batch_copy() {
        let mut picker = QuickSelect::new();
        picker.scan("./one.rs ./two.rs ./three.md");
        picker.scan_archive("./old.rs", std::iter::empty());
        picker.filter("source:grid");
        picker.mark_matches();
        picker.filter("source:history");
        picker.mark_matches();
        assert_eq!(picker.marked_len(), 4);
        for query in ["-port:443-", "no-such-needle"] {
            picker.filter(query);
            picker.unmark_matches();
            assert_eq!(picker.marked_len(), 4);
        }

        picker.filter("ext:rs");
        picker.unmark_matches();
        picker.unmark_matches();
        assert_eq!(picker.status(), "3 of 4 · 0/1 marked");
        assert_eq!(picker.copy_all(), None);
        assert_eq!(picker.copy_json(), None);
        assert_eq!(picker.copy_at(0).as_deref(), Some("./one.rs"));

        picker.filter("");
        assert_eq!(picker.copy_all().as_deref(), Some("./three.md"));
        picker.unmark_matches();
        assert_eq!(picker.marked_len(), 0);
        assert_eq!(picker.batch_len(), 4);
    }

    #[test]
    fn inverting_matches_preserves_hidden_rows_and_snapshot_order() {
        let mut picker = QuickSelect::new();
        picker.scan("./one.rs ./note.md ./two.rs");
        picker.scan_archive("./old.rs", std::iter::empty());
        picker.set_marked(1, true);
        picker.set_marked(2, true);

        picker.filter("ext:rs");
        picker.invert_matches();
        assert_eq!(picker.status(), "3 of 4 · 2/3 marked");
        assert_eq!(picker.copy_all().as_deref(), Some("./one.rs\n./old.rs"));
        assert_eq!(picker.copy_at(1).as_deref(), Some("./two.rs"));
        for query in [
            "-port:443-",
            "no-such-needle",
            &"x".repeat(MAX_QUERY_CHARS + 1),
        ] {
            picker.filter(query);
            picker.invert_matches();
            assert_eq!(picker.marked_len(), 3);
            assert_eq!(picker.copy_json(), None);
        }

        picker.filter("ext:rs");
        picker.invert_matches();
        assert_eq!(picker.copy_all().as_deref(), Some("./two.rs"));
        picker.filter("");
        assert_eq!(
            picker.copy_json().as_deref(),
            Some(r#"["./note.md","./two.rs"]"#)
        );
    }

    #[test]
    fn keeping_visible_marks_prunes_the_batch_in_one_undoable_step() {
        let mut picker = QuickSelect::new();
        picker.scan("./one.rs ./two.md ./three.rs");
        picker.scan_archive("./old.rs", std::iter::empty());
        picker.set_marked(0, true);
        picker.set_marked(1, true);
        picker.set_marked(3, true);
        picker.filter("source:grid -ext:md");
        assert_eq!(picker.status(), "2 of 4 · 1/3 marked");
        assert_eq!(picker.keep_visible_marks().collect::<Vec<_>>(), [1, 3]);
        assert_eq!(picker.status(), "2 of 4 · 1/1 marked");
        assert_eq!(picker.copy_all().as_deref(), Some("./one.rs"));
        assert_eq!(picker.keep_visible_marks().len(), 0);
        picker.filter("");
        assert_eq!(picker.copy_paths().as_deref(), Some("./one.rs"));
        assert!(!picker.can_mark_range(0));
        assert_eq!(picker.undo_marks().collect::<Vec<_>>(), [1, 3]);
        assert!(picker.can_mark_range(0), "restore the hidden anchor");
        assert_eq!(
            picker.copy_all().as_deref(),
            Some("./one.rs\n./two.md\n./old.rs")
        );
        picker.filter_marked();
        assert_eq!(picker.keep_visible_marks().len(), 0);
        assert_eq!(picker.redo_marks().collect::<Vec<_>>(), [1, 3]);
        picker.filter_marked();
        assert_eq!(picker.len(), 1);
        assert_eq!(picker.copy_row(0).as_deref(), Some("./one.rs"));
    }

    #[test]
    fn keeping_visible_marks_never_widens_a_hidden_only_batch_or_discards_redo() {
        let mut picker = QuickSelect::new();
        picker.scan("./one.rs ./two.md");
        assert_eq!(picker.keep_visible_marks().len(), 0);
        assert!(!picker.can_undo_marks());
        picker.set_marked(0, true);
        picker.set_marked(1, true);
        picker.undo_marks();
        for query in ["ext:md", "no-such-result", "-line:1-"] {
            picker.filter(query);
            assert_eq!(picker.keep_visible_marks().len(), 0);
            assert_eq!(picker.marked_len(), 1);
            assert_eq!(picker.copy_all(), None);
            assert_eq!(picker.copy_json(), None);
            assert_eq!(picker.copy_paths(), None);
        }
        picker.filter("");
        assert_eq!(picker.redo_marks().collect::<Vec<_>>(), [1]);
    }

    #[test]
    fn reviewing_hidden_marks_never_widens_empty_or_invalid_copies() {
        let mut picker = QuickSelect::new();
        picker.scan("./one.rs ./two.md ./three.rs");
        picker.set_marked(2, true);
        picker.set_marked(0, true);
        picker.filter("ext:md");
        assert_eq!(picker.copy_all(), None);
        picker.filter_marked();
        assert_eq!(picker.copy_all().as_deref(), Some("./one.rs\n./three.rs"));
        assert_eq!(
            picker.copy_json().as_deref(),
            Some(r#"["./one.rs","./three.rs"]"#)
        );
        assert_eq!(picker.copy_row(1), None);
        picker.filter("-port:443-");
        picker.filter_marked();
        assert_eq!(picker.filter_error(), Some("Invalid port"));
        assert_eq!(picker.copy_all(), None);
        picker.filter("no-such-result");
        picker.filter_marked();
        picker.clear_marks();
        picker.filter_marked();
        assert_eq!(picker.copy_all(), None);
        assert_eq!(picker.copy_at(0), None);
        assert_eq!(picker.copy_json(), None);
    }

    #[test]
    fn path_copy_strips_only_valid_coordinates_and_preserves_original_spelling() {
        let mut picker = QuickSelect::new();
        picker.scan(r#"src/İtem.RS:12:4 src/İtem.RS#L7C2-L9C4 src/İtem.RS src/İtem.rs:8 README.md#L7-L12 Program.cs(8,3): error "C:\My Files\主程序.cs(21)" C:/src/demo.rs:9:1 sandbox:/mnt/data/report.pdf#L9"#);
        picker.scan_archive("src/İtem.RS:88 ./old.rs:4", std::iter::empty());
        let expected = [
            "src/İtem.RS",
            "src/İtem.rs",
            "README.md",
            "Program.cs",
            r"C:\My Files\主程序.cs",
            "C:/src/demo.rs",
            "sandbox:/mnt/data/report.pdf",
            "./old.rs",
        ];
        assert_eq!(picker.copy_paths(), Some(expected.join("\n")));
        assert_eq!(picker.copy_at(0).as_deref(), Some("src/İtem.RS:12:4"));
        picker.filter("line:88");
        assert_eq!(picker.copy_paths().as_deref(), Some("src/İtem.RS"));
        assert_eq!(picker.copy_all().as_deref(), Some("src/İtem.RS:88"));

        let mut picker = QuickSelect::new();
        let literal = [
            "./dir/file.rs:0",
            "./dir/file.rs:9:0",
            "./dir/file.rs:9:1:2",
            "./src/a.rs#L7-L2",
            "./src/file(2)",
            "./dir/notes:todo",
            "./dir/name(9).rs",
        ];
        picker.scan(&literal.join(" "));
        assert_eq!(picker.copy_paths(), Some(literal.join("\n")));
    }

    #[test]
    fn path_copy_never_widens_a_hidden_invalid_or_non_path_batch() {
        let mut picker = QuickSelect::new();
        picker.scan("./one.rs:1 ./two.rs:2 https://host/src/main.rs#L5 file:///tmp/test.rs:6 127.0.0.1:443 deadbeef");
        assert_eq!(picker.copy_paths().as_deref(), Some("./one.rs\n./two.rs"));
        picker.filter("type:url,address,hash");
        assert_eq!(picker.copy_paths(), None);
        picker.mark_matches();
        picker.filter("");
        assert_eq!(picker.copy_paths(), None);
        picker.set_marked(1, true);
        assert_eq!(picker.copy_paths().as_deref(), Some("./two.rs"));
        for query in ["line:1", "-type:typo", "line:1-", "no-such-path"] {
            picker.filter(query);
            assert_eq!(picker.copy_paths(), None, "{query}");
        }
        picker.filter_marked();
        assert_eq!(picker.copy_paths().as_deref(), Some("./two.rs"));
        picker.clear_marks();
        picker.filter_marked();
        assert_eq!(picker.copy_paths(), None);
    }

    #[test]
    fn file_name_copy_deduplicates_exact_names_after_stripping_valid_locations() {
        let mut picker = QuickSelect::new();
        picker.scan("src/İtem.RS:7:4 other/İtem.RS#L9 src/İtem.rs:2 README.md#L7");
        picker.scan(r#"Program.cs(8,3): error "D:\My Files\主 程序.cs(21)" C:/src/Program.cs:8"#);
        picker.scan(r#"\\host\share\sub\one.rs:2 //host/share/one.rs:9 C:\src/mixed.rs:3"#);
        picker.scan("sandbox:/mnt/data/图%20表.pdf#ref/another.rs ./file.rs:0 ./notes:todo");
        picker.scan_archive("lib/İtem.RS:8 old/.env", std::iter::empty());
        let names = [
            "İtem.RS",
            "İtem.rs",
            "README.md",
            "Program.cs",
            "主 程序.cs",
            "one.rs",
            "mixed.rs",
            "图%20表.pdf",
            "file.rs:0",
            "notes:todo",
            ".env",
        ];
        assert_eq!(picker.copy_file_names(), Some(names.join("\n")));
        assert_eq!(picker.path_counts().2, names.len());
        picker.filter("source:history");
        assert_eq!(picker.copy_file_names().as_deref(), Some("İtem.RS\n.env"));
    }

    #[test]
    fn file_name_copy_skips_roots_non_paths_and_hidden_or_invalid_batches() {
        let mut picker = QuickSelect::new();
        picker.scan(r#"C:\ C:/ \\host\share //host/share ./folder/ ./dir/.. C:\folder\ /"#);
        picker.scan("https://host/src/main.rs#L5 file:///tmp/test.rs:6 127.0.0.1:443 deadbeef");
        assert!(picker.copy_paths().is_some());
        assert_eq!(picker.path_counts().2, 0);
        assert_eq!(picker.copy_file_names(), None);
        let mut picker = QuickSelect::new();
        picker.scan("src/a.rs:5 tests/b.rs:6 elsewhere/a.rs:8 https://host/c.rs");
        picker.set_marked(1, true);
        picker.set_marked(3, true);
        assert_eq!(picker.copy_file_names().as_deref(), Some("b.rs"));
        for filter in ["line:5", "type:url", "-line:0", "no-such-match"] {
            picker.filter(filter);
            assert_eq!(picker.path_counts().2, 0, "{filter}");
            assert_eq!(picker.copy_file_names(), None, "{filter}");
        }
        picker.filter_marked();
        assert_eq!(picker.copy_file_names().as_deref(), Some("b.rs"));
        picker.clear_marks();
        picker.filter_marked();
        assert_eq!(picker.copy_file_names(), None);
    }

    #[test]
    fn directory_copy_keeps_explicit_parents_in_snapshot_order_across_platforms() {
        let mut picker = QuickSelect::new();
        picker.scan("src/main.rs:2 src/lib.rs:10 src/main.rs#L3 Src/x.rs:8 ./here.rs ../up.rs");
        picker.scan("/root.rs:1 /src/one.rs:4:3 ./src/two.rs ./src/../three.rs");
        picker.scan(r#"C:\one.cs:8 C:/two.cs:1 "D:\My Files\源.cs(8,2)" "#);
        picker.scan(r#"\\host\share\one.rs:2 \\host\share\sub\two.rs:1"#);
        picker.scan("sandbox:/mnt/data/图%20表/one.rs#L2 sandbox:/mnt/data/x.rs#ref/other");
        picker.scan_archive("src/again.rs:42 历史/旧.rs:4", std::iter::empty());
        let expected = [
            "src",
            "Src",
            ".",
            "..",
            "/",
            "/src",
            "./src",
            "./src/..",
            r"C:\",
            "C:/",
            r"D:\My Files",
            r"\\host\share",
            r"\\host\share\sub",
            "sandbox:/mnt/data/图%20表",
            "sandbox:/mnt/data",
            "历史",
        ];
        assert_eq!(picker.copy_directories(), Some(expected.join("\n")));
        assert_eq!(picker.path_counts(), (18, expected.len(), 14));
        assert_eq!(picker.copy_at(0).as_deref(), Some("src/main.rs:2"));
        picker.filter("source:history");
        assert_eq!(picker.copy_directories().as_deref(), Some("src\n历史"));
    }

    #[test]
    fn directory_copy_skips_roots_bare_names_urls_and_hidden_marks() {
        let mut picker = QuickSelect::new();
        picker.scan(r#"README.md#L9 C:\ \\host\share //host/share ./folder/ ./dir/.. /"#);
        picker.scan("https://example.org/src/a.rs#L9 file:///tmp/b.rs 127.0.0.1:22");
        assert!(picker.copy_paths().is_some());
        assert_eq!(picker.copy_directories(), None);
        assert_eq!(picker.path_counts().1, 0);

        let mut picker = QuickSelect::new();
        picker.scan("src/one.rs:7 tests/two.rs:9 elsewhere/three.rs:11");
        picker.set_marked(0, true);
        picker.set_marked(1, true);
        picker.filter("line:9");
        assert_eq!(picker.path_counts(), (1, 1, 1));
        assert_eq!(picker.copy_directories().as_deref(), Some("tests"));
        for query in ["line:11", "line:0", "no-match", "-\"unfinished"] {
            picker.filter(query);
            assert_eq!(picker.path_counts(), (0, 0, 0));
            assert_eq!(picker.copy_directories(), None, "{query}");
        }
        picker.filter_marked();
        assert_eq!(picker.copy_directories(), None);
        picker.filter("line:11");
        picker.filter_marked();
        assert_eq!(picker.copy_directories().as_deref(), Some("src\ntests"));
        picker.clear_marks();
        picker.filter_marked();
        assert_eq!(picker.copy_directories(), None);
    }

    #[test]
    fn mark_range_uses_visible_rows_in_either_direction_as_one_undo_step() {
        let mut picker = QuickSelect::new();
        picker.scan("./a.rs ./b.md ./c.rs ./d.md ./e.rs ./f.rs");
        assert!(!picker.can_mark_range(5));
        picker.set_marked(3, true);
        picker.set_marked(4, true);
        picker.filter("ext:rs");
        assert!(picker.can_mark_range(0));
        assert_eq!(picker.mark_range(0).collect::<Vec<_>>(), [0, 2]);
        assert!(!picker.is_marked(1) && picker.is_marked(3));
        assert_eq!(picker.copy_all().as_deref(), Some("./a.rs\n./c.rs\n./e.rs"));
        assert!(!picker.can_mark_range(0));
        assert_eq!(picker.undo_marks().collect::<Vec<_>>(), [0, 2]);
        assert_eq!(picker.copy_all().as_deref(), Some("./e.rs"));
        // No hidden or invalid endpoint can consume the pending redo.
        for target in [1, 4, usize::MAX] {
            assert_eq!(picker.mark_range(target).count(), 0);
        }
        for query in ["ext:md", "line:4-", "no-match"] {
            picker.filter(query);
            assert!(!picker.can_mark_range(1));
            assert_eq!(picker.mark_range(1).count(), 0);
        }
        picker.filter_marked();
        assert_eq!(picker.mark_range(3).count(), 0);
        picker.filter("");
        assert_eq!(picker.redo_marks().collect::<Vec<_>>(), [0, 2]);
        // The previous range did not move the anchor to row zero.
        assert_eq!(picker.mark_range(5).collect::<Vec<_>>(), [5]);
        assert!(!picker.is_marked(1));
    }

    #[test]
    fn range_anchor_tracks_manual_checks_and_their_undo_across_bulk_edits() {
        let mut picker = QuickSelect::new();
        for id in 0..MAX_ITEMS {
            picker.scan(&format!("./row/{id}"));
        }
        picker.set_marked(0, true);
        picker.set_marked(MAX_ITEMS - 1, true);
        picker.undo_marks();
        assert_eq!(picker.mark_range(MAX_ITEMS - 1).count(), MAX_ITEMS - 1);
        picker.undo_marks();
        picker.clear_marks();
        picker.undo_marks();
        assert!(picker.can_mark_range(1));
        picker.redo_marks();
        // A bulk recheck of the old anchor cannot start a new range.
        picker.filter("name:0");
        picker.mark_matches();
        picker.filter("");
        assert!(!picker.can_mark_range(1));
        picker.set_marked(MAX_ITEMS - 1, true);
        assert_eq!(picker.mark_range(0).count(), MAX_ITEMS - 2);
        assert_eq!(picker.marked_len(), MAX_ITEMS);
    }

    #[test]
    fn mark_history_reverses_whole_gestures_across_filters_without_retargeting_copy() {
        let mut picker = QuickSelect::new();
        picker.scan("./one.rs ./two.md ./three.rs");
        picker.scan_archive("./four.rs", std::iter::empty());
        assert!(!picker.can_undo_marks() && !picker.can_redo_marks());
        picker.set_marked(1, true);
        picker.filter("ext:rs");
        assert_eq!(picker.mark_matches().collect::<Vec<_>>(), [0, 2, 3]);
        picker.filter("source:history");
        assert_eq!(picker.invert_matches().collect::<Vec<_>>(), [3]);
        assert_eq!(picker.copy_all(), None);
        assert_eq!(picker.clear_marks().collect::<Vec<_>>(), [0, 1, 2]);

        picker.filter("no-such-match");
        assert_eq!(picker.undo_marks().collect::<Vec<_>>(), [0, 1, 2]);
        assert_eq!(picker.copy_all(), None);
        assert_eq!(picker.copy_at(0), None);
        picker.filter_marked();
        assert_eq!(
            picker.copy_all().as_deref(),
            Some("./one.rs\n./two.md\n./three.rs")
        );
        picker.redo_marks();
        picker.filter_marked();
        assert_eq!(picker.copy_json(), None);
        picker.undo_marks();
        picker.filter("source:history");
        assert_eq!(picker.copy_all(), None);
        assert_eq!(picker.undo_marks().collect::<Vec<_>>(), [3]);
        assert_eq!(picker.copy_all().as_deref(), Some("./four.rs"));
        assert_eq!(picker.undo_marks().collect::<Vec<_>>(), [0, 2, 3]);
        assert_eq!(picker.copy_all(), None);
        picker.filter("");
        assert_eq!(picker.copy_json().as_deref(), Some(r#"["./two.md"]"#));
        assert_eq!(picker.undo_marks().collect::<Vec<_>>(), [1]);
        assert!(!picker.can_undo_marks() && picker.can_redo_marks());
    }

    #[test]
    fn only_real_mark_edits_branch_history_and_invalid_filters_suspend_it() {
        let mut picker = QuickSelect::new();
        picker.scan("./one.rs ./two.md ./three.rs");
        picker.mark_matches();
        picker.filter("ext:rs");
        picker.unmark_matches();
        assert_eq!(picker.undo_marks().collect::<Vec<_>>(), [0, 2]);
        picker.set_marked(1, false); // Hidden.
        picker.set_marked(0, true); // Already marked.
        assert_eq!(picker.mark_matches().count(), 0);
        picker.filter("line:9-");
        assert!(!picker.can_undo_marks() && !picker.can_redo_marks());
        assert_eq!(picker.undo_marks().count(), 0);
        assert_eq!(picker.redo_marks().count(), 0);
        assert_eq!(picker.copy_all(), None);
        picker.filter("");
        assert!(picker.can_undo_marks() && picker.can_redo_marks());
        assert_eq!(picker.redo_marks().collect::<Vec<_>>(), [0, 2]);
        assert_eq!(picker.copy_all().as_deref(), Some("./two.md"));
        picker.undo_marks();
        picker.set_marked(1, false);
        assert!(!picker.can_redo_marks());
        assert_eq!(picker.redo_marks().count(), 0);
        assert_eq!(picker.copy_all().as_deref(), Some("./one.rs\n./three.rs"));
    }

    #[test]
    fn mark_history_evicts_only_the_oldest_gestures_and_covers_row_127() {
        let mut picker = QuickSelect::new();
        for id in 0..MAX_ITEMS {
            picker.scan(&format!("./row/{id}"));
            picker.set_marked(id, true);
        }
        for id in (MAX_ITEMS - MARK_HISTORY_LIMIT..MAX_ITEMS).rev() {
            assert_eq!(picker.undo_marks().collect::<Vec<_>>(), [id]);
            assert_eq!(picker.marked_len(), id);
        }
        assert!(!picker.can_undo_marks());
        assert_eq!(picker.undo_marks().count(), 0);
        for id in MAX_ITEMS - MARK_HISTORY_LIMIT..MAX_ITEMS {
            assert_eq!(picker.redo_marks().collect::<Vec<_>>(), [id]);
        }
        assert!(!picker.can_redo_marks());
        assert_eq!(picker.clear_marks().count(), MAX_ITEMS);
        assert_eq!(picker.undo_marks().count(), MAX_ITEMS);
        assert_eq!(picker.marked_len(), MAX_ITEMS);
    }

    #[test]
    fn marks_cover_the_full_snapshot_without_aliasing_out_of_bounds_ids() {
        let mut picker = QuickSelect::new();
        for id in 0..MAX_ITEMS {
            picker.scan(&format!("./row/{id}"));
            picker.set_marked(id, true);
        }
        assert_eq!(picker.marked_len(), MAX_ITEMS);
        assert_eq!(picker.batch_len(), MAX_ITEMS);
        picker.filter(&format!("name:{}", MAX_ITEMS - 1));
        assert_eq!(picker.results().len(), 1);
        assert_eq!(picker.copy_at(0), Some(format!("./row/{}", MAX_ITEMS - 1)));
        assert_eq!(picker.copy_row(0), None);
        picker.filter("");
        assert_eq!(picker.results().len(), MAX_ITEMS);
        assert_eq!(
            picker.copy_at(MAX_ITEMS - 1),
            picker.copy_row(MAX_ITEMS - 1)
        );
        for id in [MAX_ITEMS, usize::MAX] {
            picker.set_marked(id, false);
            assert!(!picker.is_marked(id));
            assert_eq!(picker.copy_row(id), None);
            assert_eq!(picker.copy_at(id), None);
        }
        assert!(picker.is_marked(0));
        assert!(picker.is_marked(MAX_ITEMS - 1));
        picker.invert_matches();
        assert_eq!(picker.marked_len(), 0);
        assert_eq!(picker.batch_len(), MAX_ITEMS);
        picker.invert_matches();
        assert_eq!(picker.marked_len(), MAX_ITEMS);
        for id in 0..MAX_ITEMS - 1 {
            picker.set_marked(id, false);
        }
        assert_eq!(picker.copy_all(), Some(format!("./row/{}", MAX_ITEMS - 1)));
        picker.set_marked(MAX_ITEMS - 1, false);
        assert_eq!(picker.marked_len(), 0);
        assert_eq!(picker.batch_len(), MAX_ITEMS);
    }

    #[test]
    fn json_copy_exports_only_filtered_originals_in_display_order() {
        let mut picker = QuickSelect::new();
        assert!(picker.copy_json().is_none());
        picker.scan(
            r#"“C:\My Files\工具.RS” ./lib.rs:12:4 https://site/x.rs?v=1 ./lib.rs:12:4 127.0.0.1"#,
        );
        picker.filter("类型：路径 文件名：*.rs");
        assert_eq!(
            picker.copy_json().as_deref(),
            Some(r#"["C:\\My Files\\工具.RS","./lib.rs:12:4"]"#)
        );
        assert_eq!(
            picker.copy_all().as_deref(),
            Some("C:\\My Files\\工具.RS\n./lib.rs:12:4")
        );
        picker.filter("type:url");
        assert_eq!(
            picker.copy_json().as_deref(),
            Some(r#"["https://site/x.rs?v=1"]"#)
        );
        for query in ["type:uuid", "type:", "name:?", "ext:*", "“unfinished"] {
            picker.filter(query);
            assert_eq!(picker.copy_json(), None, "{query}");
        }
    }

    #[test]
    fn json_copy_round_trips_a_full_snapshot_without_truncating_escapes() {
        let mut picker = QuickSelect::new();
        // A quoted filename in the grid may itself contain an ASCII quote.
        picker.scan("“./report \"final\" 计划.md”");
        assert_eq!(
            picker.copy_json().as_deref(),
            Some(r#"["./report \"final\" 计划.md"]"#)
        );
        for id in 0..MAX_ITEMS {
            picker.scan(&format!(r"C:\{}\{id}.rs", "a\\".repeat(250)));
        }
        assert_eq!(picker.len(), MAX_ITEMS);
        let encoded = picker.copy_json().unwrap();
        let values: Vec<String> = serde_json::from_str(&encoded).unwrap();
        assert_eq!(values.len(), MAX_ITEMS);
        assert_eq!(values.join("\n"), picker.copy_all().unwrap());
    }

    #[test]
    fn filename_filters_anchor_wildcards_and_copy_original_values() {
        let mut picker = QuickSelect::new();
        let source = r#"src/Main.RS:7:2 ./main.rs/sub.rs ./spec.test.rs README.md#L2-L7 “C:\My Files\年度 报告.PDF” https://主机/Main.rs?file=other.rs#L7 https://main.rs?file=/Main.rs sandbox:/mnt/data/年度.pdf#ref/other.rs ./Main.rs/ 127.0.0.1 deadbeef ./.env ./name:main.rs ./İ.rs"#;
        picker.scan(source);
        for (query, expected) in [
            (
                "NAME:main.rs",
                "src/Main.RS:7:2\nhttps://主机/Main.rs?file=other.rs#L7",
            ),
            ("name:main.rs -类型：链接", "src/Main.RS:7:2"),
            ("文件名：年* 报告 ext:pdf", r"C:\My Files\年度 报告.PDF"),
            ("文件名：“年度 报告.*”", r"C:\My Files\年度 报告.PDF"),
            (
                "name:\"年度 报告.pdf\" type:path",
                r"C:\My Files\年度 报告.PDF",
            ),
            (
                "name:年**度* -name:「* 报告*」",
                "sandbox:/mnt/data/年度.pdf#ref/other.rs",
            ),
            ("name:r*me*md", "README.md#L2-L7"),
            ("name:*ub* name:*.rs", "./main.rs/sub.rs"),
            ("name:.*", "./.env"),
            ("name:i\u{307}.*", "./İ.rs"),
            ("type:address,hash -name:*", "127.0.0.1\ndeadbeef"),
            ("「name:main.rs」", "./name:main.rs"),
        ] {
            picker.filter(query);
            assert_eq!(picker.copy_all().as_deref(), Some(expected), "{query}");
        }
        for query in [
            "name:main",
            "name:other.rs",
            "name:*.rs*rs",
            "name:main.rs*.rs",
            "name:deadbeef",
            "name:*.pdf -文件名：年*",
        ] {
            picker.filter(query);
            assert_eq!(picker.copy_all(), None, "{query}");
            assert_eq!(picker.filter_error(), None);
        }
    }

    #[test]
    fn invalid_filename_patterns_block_all_copy_paths_until_corrected() {
        let mut picker = QuickSelect::new();
        picker.scan("./main.rs ./spec.test.rs");
        for query in [
            "name:",
            "-文件名：",
            "name:「」",
            "-name:『  』",
            "name:src/*.rs",
            r"-name:a\b",
            "type:url -name:?",
            "name:\"foo",
            "-name:“年度 报告",
            "name:「x」rs",
            "name:foo”",
        ] {
            picker.filter(query);
            assert_eq!(picker.filter_error(), Some("Invalid filename"), "{query}");
            assert_eq!(picker.copy_row(0), None);
            assert_eq!(picker.copy_at(0), None);
            assert_eq!(picker.copy_all(), None);
        }
        picker.filter("ext:rs -name:*.test.*");
        assert_eq!(picker.copy_all().as_deref(), Some("./main.rs"));
    }

    #[test]
    fn extension_groups_use_the_leaf_but_copy_the_original_location() {
        let mut picker = QuickSelect::new();
        picker.scan(concat!(
            r#"src/main.RS:12:4 README.md#L2-L7 “C:\My Files\mod.rs” ./spec.test.rs "#,
            r#"https://host.rs/release/A.TAR.GZ?src=code.rs#L7 ./src.rs/other "#,
            r#"https://host.rs?src=/fake.rs ./.rs ./note.rs.bak 127.0.0.1 deadbeef "#,
            r#"sandbox:/mnt/data/table%201.CSV ./日志.记录 ./ext:rs "#,
            r#"./file.rs#not-a-line ./file.rs:next ./file.rs/ ./dir#part/a.rs"#,
        ));
        picker.filter("后缀：.RS、md -ext:test.rs");
        assert_eq!(
            picker.copy_all().unwrap(),
            "src/main.RS:12:4\nREADME.md#L2-L7\nC:\\My Files\\mod.rs\n./dir#part/a.rs"
        );
        picker.filter("ext:rs ext:test.rs,md");
        assert_eq!(picker.copy_at(0).as_deref(), Some("./spec.test.rs"));
        assert_eq!(picker.len(), 1);
        picker.filter("扩展名：tar.gz,CSV，记录 -类型：路径");
        assert_eq!(
            picker.copy_all().as_deref(),
            Some("https://host.rs/release/A.TAR.GZ?src=code.rs#L7")
        );
        picker.filter("ext:gz type:url");
        assert_eq!(picker.len(), 1);
        picker.filter("type:Path 扩展名:csv,记录");
        assert_eq!(
            picker.copy_all().as_deref(),
            Some("sandbox:/mnt/data/table%201.CSV\n./日志.记录")
        );
        picker.filter("type:address,hash -ext:1,rs");
        assert_eq!(picker.copy_all().as_deref(), Some("127.0.0.1\ndeadbeef"));
        picker.filter("ext:.rs “my files”");
        assert_eq!(picker.copy_all().as_deref(), Some(r"C:\My Files\mod.rs"));
        picker.filter("「ext:rs」");
        assert_eq!(picker.copy_all().as_deref(), Some("./ext:rs"));
    }

    #[test]
    fn artifact_fragments_neither_supply_nor_hide_an_extension() {
        let mut picker = QuickSelect::new();
        picker.scan("sandbox:/mnt/data/table.csv#ref/new.rs sandbox:/mnt/data/报告.pdf#page=3 ./dir#part/file.rs");
        picker.filter("ext:rs");
        assert_eq!(picker.copy_all().as_deref(), Some("./dir#part/file.rs"));
        picker.filter("ext:pdf,csv");
        assert_eq!(
            picker.copy_all().as_deref(),
            Some("sandbox:/mnt/data/table.csv#ref/new.rs\nsandbox:/mnt/data/报告.pdf#page=3")
        );
    }

    #[test]
    fn extension_filters_handle_combining_marks_and_only_valid_line_ranges() {
        let mut picker = QuickSelect::new();
        picker.scan(
            "./sample.İ ./note.e\u{301} ./x.rs#L0 ./x.rs#L5-L2 ./x.rs#L4294967296 ./x.rs#L2-L5",
        );
        picker.filter("ext:İ,e\u{301}");
        assert_eq!(
            picker.copy_all().as_deref(),
            Some("./sample.İ\n./note.e\u{301}")
        );
        picker.filter("ext:rs");
        assert_eq!(picker.copy_all().as_deref(), Some("./x.rs#L2-L5"));
    }

    #[test]
    fn folded_search_keys_never_change_the_copied_spelling() {
        let mut picker = QuickSelect::new();
        picker.scan("src/İSTANBUL.rs ./ΣΟΣ-1.RS https://EXAMPLE.TEST/MOD.RS");
        picker.filter("type:path ext:rs");
        assert_eq!(
            picker.copy_all().as_deref(),
            Some("src/İSTANBUL.rs\n./ΣΟΣ-1.RS")
        );
        for (query, expected) in [
            ("i\u{307}st", "src/İSTANBUL.rs"),
            ("“σος”", "./ΣΟΣ-1.RS"),
            ("url mod", "https://EXAMPLE.TEST/MOD.RS"),
        ] {
            picker.filter(query);
            assert_eq!(picker.copy_all().as_deref(), Some(expected));
        }
    }

    #[test]
    fn malformed_extension_exclusions_cannot_widen_a_copy() {
        let mut picker = QuickSelect::new();
        picker.scan("./src/main.rs ./tests/foo.test.rs ./main.c++");
        for invalid in [
            "ext:",
            "-后缀：",
            "ext:.",
            "-ext:rs,",
            "ext:rs..ts",
            "-ext:..rs",
            "ext:tar.gz、，gz",
            "-ext:*.ts",
            "ext:/rs",
            "type:url -扩展名：rs,",
            "ext:rs:42",
        ] {
            picker.filter(invalid);
            assert_eq!(
                picker.filter_error(),
                Some("Invalid extension"),
                "{invalid}"
            );
            assert_eq!(picker.copy_row(0), None);
            assert_eq!(picker.copy_at(0), None);
            assert_eq!(picker.copy_all(), None);
        }
        picker.filter("Ext:RS,c++ -后缀：test.rs");
        assert_eq!(
            picker.copy_all().as_deref(),
            Some("./src/main.rs\n./main.c++")
        );
        assert_eq!(picker.filter_error(), None);
    }

    #[test]
    fn quoted_filters_match_contiguous_values_and_never_copy_partial_queries() {
        let mut picker = QuickSelect::new();
        picker.scan(r#""./SRC/年度 报告 1.pdf" "./src/报告 年度.pdf" "./src/年度  报告.pdf" "./type:path" ./plain"#);
        picker.filter("类型：路径 “年度 报告” src");
        assert_eq!(picker.copy_all().as_deref(), Some("./SRC/年度 报告 1.pdf"));
        picker.filter(r#""src/年度" 「年度  报告」 -type:url"#);
        assert_eq!(picker.copy_all().as_deref(), Some("./src/年度  报告.pdf"));
        picker.filter(r#""type:path""#);
        assert_eq!(picker.copy_all().as_deref(), Some("./type:path"));
        picker.filter("「path ./plain」"); // A category label is not part of a value.
        assert_eq!(picker.copy_all(), None);
        picker.filter("报告 年度");
        assert_eq!(picker.len(), 3);
        for bad in [
            r#"""#,
            r#""""#,
            "类型：路径 “年度",
            "「报告”",
            "『  』",
            "“src”pdf",
        ] {
            picker.filter(bad);
            assert_eq!(picker.copy_row(0), None);
            assert_eq!(picker.copy_all(), None);
            assert!(picker.status().contains("Invalid phrase"));
        }
        picker.filter("『plain』");
        assert_eq!(picker.copy_at(0).as_deref(), Some("./plain"));
        assert!(!picker.status().contains("Invalid"));
    }

    #[test]
    fn excluded_phrases_match_only_literal_value_text_and_keep_plain_dashes() {
        let mut picker = QuickSelect::new();
        picker.scan(r#""./src/临时 文件.rs" "./src/临时  文件.rs" ./src/Generated.rs ./src/-v.rs https://example.org/src"#);
        picker.filter(r#"type:path "src" -“临时 文件” -"GENERATED" -「path」"#);
        assert_eq!(
            picker.copy_all().as_deref(),
            Some("./src/临时  文件.rs\n./src/-v.rs")
        );
        picker.filter("ext:rs -『临时』 -「generated」 -“GENERATED”");
        assert_eq!(picker.copy_all().as_deref(), Some("./src/-v.rs"));
        picker.filter(r#"-v -"*.rs""#);
        assert_eq!(picker.copy_all().as_deref(), Some("./src/-v.rs"));
        picker.filter(r#""src" -"src""#);
        assert_eq!(picker.len(), 0);
        assert_eq!(picker.filter_error(), None);
        // A multiword phrase and Unicode folding must not shift host validation.
        picker.filter(r#"-"İ host:elsewhere" host:example.org"#);
        assert_eq!(
            picker.copy_all().as_deref(),
            Some("https://example.org/src")
        );
        picker.filter(r#"-"İ host:elsewhere" host:K.example.org"#);
        assert_eq!(picker.filter_error(), Some("Invalid host"));
    }

    #[test]
    fn incomplete_phrase_exclusions_block_copy_and_preserve_hidden_marks() {
        let mut picker = QuickSelect::new();
        picker.scan("./src/main.rs:2 ./generated/lib.rs:8");
        picker.set_marked(1, true);
        for invalid in [
            "-\"",
            "-\"\"",
            "ext:rs -“generated",
            "type:path type:url -「 」",
            "-『generated」",
            "-\"generated\"word",
        ] {
            picker.filter(invalid);
            assert_eq!(picker.filter_error(), Some("Invalid phrase"), "{invalid}");
            picker.filter_marked();
            assert_eq!(picker.copy_at(0), None);
            assert_eq!(picker.copy_row(1), None);
            assert_eq!(picker.copy_all(), None);
            assert_eq!(picker.copy_json(), None);
            assert_eq!(picker.copy_paths(), None);
            assert_eq!(picker.undo_marks().len(), 0);
        }
        picker.filter("-“generated”");
        assert_eq!(picker.status(), "1 of 2 · 0/1 marked");
        assert_eq!(picker.copy_at(0).as_deref(), Some("./src/main.rs:2"));
        assert_eq!(picker.copy_paths(), None);
        picker.filter_marked();
        assert_eq!(picker.copy_paths().as_deref(), Some("./generated/lib.rs"));
    }

    #[test]
    fn markdown_label_limit_never_splits_later_paths_on_a_long_line() {
        for target in ["./intro.md", "sandbox:/mnt/data/intro.md"] {
            let link = format!("[说明]({target})");
            // The old label window ended inside 中, making "./src" copyable.
            let padding = " ".repeat(crate::artifact_uri::MAX_URI - link.len() - "./src".len());
            let line = format!("{link}{padding}./src中文.rs ./last");
            let mut picker = QuickSelect::new();
            picker.scan(&line);
            assert_eq!(
                picker.copy_all().unwrap(),
                format!("{target}\n./src中文.rs\n./last")
            );
            assert!(!picker.limited);
        }
    }

    #[test]
    fn inline_links_are_separate_even_inside_prose_and_invalid_targets_are_atomic() {
        let sample = "查看[报告](sandbox:/mnt/data/report v2.pdf \"下载报告\")或其他 [源码](./src/file name.rs#L1-L2)[索引](docs/info.md#L2) [link](sandbox:/mnt/data/bad%xx /tmp/real) ./safe sandbox:/mnt/data/a.pdf【sandbox:/mnt/data/b.pdf】 sandbox:/mnt/data/O'Brien.pdf [nested](./x(1)/a b.rs) [site](https://example.test/a_(b))";
        let expected = [
            "sandbox:/mnt/data/report v2.pdf",
            "./src/file name.rs#L1-L2",
            "docs/info.md#L2",
            "./safe",
            "sandbox:/mnt/data/a.pdf",
            "sandbox:/mnt/data/b.pdf",
            "sandbox:/mnt/data/O'Brien.pdf",
            "./x(1)/a b.rs",
            "https://example.test/a_(b)",
        ];
        let mut picker = QuickSelect::new();
        picker.scan(sample);
        assert_eq!(picker.copy_all().unwrap(), expected.join("\n"));
    }

    #[test]
    fn wrappers_consume_invalid_artifacts_without_leaking_inner_paths() {
        let sample = r"【sandbox:/mnt/data/bad%zz /tmp/false】 [docs](<./d/file one.md>) [artifact](<sandbox:/mnt/data/valid link.md>) ./src/file[1](2).rs [docs](https://docs.test/a 'help') 详见[节\[1\]](./section1.rs) ./ok";
        let expected = [
            "./d/file one.md",
            "sandbox:/mnt/data/valid link.md",
            "./src/file[1](2).rs",
            "https://docs.test/a",
            "./section1.rs",
            "./ok",
        ];
        let mut picker = QuickSelect::new();
        picker.scan(sample);
        assert_eq!(picker.copy_all().unwrap(), expected.join("\n"));
    }

    #[test]
    fn paths_keep_internal_brackets_and_bare_artifacts_stop_at_pipes() {
        let sample = r#"【./报告【终稿】.pdf】 https://x/a【b】.zip ./图“甲《乙》”.png sandbox:/mnt/data/a.txt|./next "sandbox:/mnt/data/one|two.csv""#;
        let expected = [
            "./报告【终稿】.pdf",
            "https://x/a【b】.zip",
            "./图“甲《乙》”.png",
            "sandbox:/mnt/data/a.txt",
            "./next",
            "sandbox:/mnt/data/one|two.csv",
        ];
        let mut picker = QuickSelect::new();
        picker.scan(sample);
        assert_eq!(picker.copy_all().unwrap(), expected.join("\n"));
    }

    #[test]
    fn artifact_tokens_match_hover_boundaries_and_reject_invisible_text() {
        let sample = "附件【sandbox:/mnt/data/报告（第 2 版）.pdf】 [report](sandbox:/mnt/data/report%201.pdf) sandbox:/mnt/data/表（甲）.csv,sandbox:/mnt/data/b.md sandbox:/mnt/data/%E2%80%AE.txt sandbox:/mnt/data/表（坏%zz）.csv \"sandbox:/mnt/data/note 2.txt\" ./next";
        let expected = [
            "sandbox:/mnt/data/报告（第 2 版）.pdf",
            "sandbox:/mnt/data/report%201.pdf",
            "sandbox:/mnt/data/表（甲）.csv",
            "sandbox:/mnt/data/b.md",
            "sandbox:/mnt/data/note 2.txt",
            "./next",
        ];
        let mut picker = QuickSelect::new();
        picker.scan(sample);
        assert_eq!(picker.copy_all().unwrap(), expected.join("\n"));
    }

    #[test]
    fn source_anchors_and_artifacts_keep_their_visible_spelling() {
        let sample = "[code](main.rs#L2-L5) README.md#L7 #L8 invalid.rs#L7-L .#L7 127.0.0.1#L7 main.rs#L7#L8 main.rs#L0 main.rs#L7-L2 (sandbox:/mnt/data/报告%201.pdf) sandbox:/mnt/data/ https://docs.test/a#L7";
        let expected = [
            "main.rs#L2-L5",
            "README.md#L7",
            "sandbox:/mnt/data/报告%201.pdf",
            "https://docs.test/a#L7",
        ];
        let mut picker = QuickSelect::new();
        picker.scan(sample);
        assert_eq!(picker.copy_all().unwrap(), expected.join("\n"));
        picker.filter("type:path");
        assert_eq!(picker.len(), 3);
    }

    #[test]
    fn all_words_and_exact_type_filter_the_same_snapshot_in_any_order() {
        let mut picker = QuickSelect::new();
        picker
            .scan("./src/中文.rs:9 ./src/a.rs:9 https://path.test/src/中文.rs:9 ./tests/中文.rs:9");
        picker.filter("  中文   :9  TyPe:Path\tSRC ");
        assert_eq!(picker.copy_all().as_deref(), Some("./src/中文.rs:9"));
        assert_eq!(picker.copy_row(2), None);
        picker.filter("src type:url");
        assert_eq!(
            picker.copy_at(0).as_deref(),
            Some("https://path.test/src/中文.rs:9")
        );
        picker.filter("type:url type:path");
        assert_eq!(picker.copy_all(), None);
        picker.filter("   ");
        assert_eq!(picker.len(), 4);
    }

    #[test]
    fn type_lists_preserve_snapshot_order_and_intersect_without_widening_on_a_typo() {
        let mut picker = QuickSelect::new();
        picker.scan("./src/中文 https://e.test/src ./src/b 127.0.0.1 deadbeef");
        picker.filter("TyPe:URL,Path,url src");
        assert_eq!(
            picker.copy_all().as_deref(),
            Some("./src/中文\nhttps://e.test/src\n./src/b")
        );
        picker.filter("type:address,path type:hash,address");
        assert_eq!(picker.copy_at(0).as_deref(), Some("127.0.0.1"));
        assert_eq!(picker.len(), 1);
        for query in ["type:path,", "type:,url", "type:path,,url", "type:url,typo"] {
            picker.filter(query);
            assert_eq!(picker.copy_all(), None);
        }
        picker.filter("");
        assert_eq!(picker.len(), 5);
    }

    #[test]
    fn localized_types_and_exclusions_narrow_the_original_snapshot() {
        let mut picker = QuickSelect::new();
        let uuid = "550e8400-e29b-41d4-a716-446655440000";
        picker.scan(&format!(
            "./src/-v https://e.test/src 127.0.0.1 deadbeef {uuid}"
        ));
        picker.filter("类型：路径，网址、URL src -type:Url");
        assert_eq!(picker.copy_all().as_deref(), Some("./src/-v"));
        assert_eq!(picker.copy_row(1), None);
        picker.filter("-类型:路径,链接 -type：哈希");
        assert_eq!(picker.copy_all().unwrap(), format!("127.0.0.1\n{uuid}"));
        picker.filter("type:地址、标识符 -类型：地址");
        assert_eq!(picker.copy_at(0).as_deref(), Some(uuid));
        picker.filter("-v");
        assert_eq!(picker.copy_all().as_deref(), Some("./src/-v"));
        picker.filter("-type:path type:path");
        assert_eq!(picker.copy_all(), None);
        assert_eq!(picker.filter_error(), None);
        for invalid in [
            "-type:",
            "-类型：地址，",
            "type:url -type:path,typo",
            "类型：、路径",
        ] {
            picker.filter(invalid);
            assert_eq!(picker.filter_error(), Some("Invalid type"));
            assert!(picker.status().contains("Invalid"));
            assert_eq!(picker.copy_row(1), None);
            assert_eq!(picker.copy_all(), None);
        }
        picker.filter("");
        assert_eq!(picker.len(), 5);
        assert_eq!(picker.filter_error(), None);
    }

    #[test]
    fn concealment_offsets_survive_utf8_newlines_and_a_bounded_tail() {
        for suffix in ["", "\n", "\r\n"] {
            let text = format!("./old\n./中文\n./secret-one\r\n./secret-two\n\n./new{suffix}");
            let a = text.find("one").unwrap();
            let b = text.find("two").unwrap();
            let mut picker = QuickSelect::new();
            picker.remaining = text.len() - 3;
            picker.scan_archive(&text, std::iter::once(a..b + 3));
            assert_eq!(picker.copy_all().as_deref(), Some("./new\n./中文"));
            assert_eq!(picker.remaining, 0);
            let mut picker = QuickSelect::new();
            picker.scan_archive(&text, [a..a + 3, b..b + 3].into_iter());
            assert_eq!(picker.copy_all().as_deref(), Some("./new\n./中文\n./old"));
        }
    }

    #[test]
    fn refuses_clipped_and_hidden_logical_lines_and_shares_the_budget() {
        let mut picker = QuickSelect::new();
        let data = [
            "./ok",
            "https://",
            "hidden/",
            "./next",
            "https://incomplete",
        ];
        picker.scan_grid(
            data.len(),
            |row| matches!(row, 1 | 4),
            |row, line| {
                (row != 2).then_some(())?;
                line.push(data[row])
            },
        );
        assert_eq!(picker.copy_all().as_deref(), Some("./next\n./ok"));
        assert!(picker.limited);
        let mut picker = QuickSelect::new();
        let text = "a".repeat(MAX_BYTES - 1);
        picker.scan_grid(
            2,
            |row| row == 0,
            |row, line| line.push(if row == 0 { &text } else { "汉" }),
        );
        picker.scan("./out-of-budget");
        assert!(picker.limited);
        assert!(picker.copy_all().is_none());
    }

    #[test]
    fn exact_values_newest_line_first_and_duplicates_keep_their_latest_spelling() {
        let mut picker = QuickSelect::new();
        picker.scan("a2bc124 ./old https://host/x\n  --> src/中文.rs:9:4: (https://host/a_(b)?x=1&y=2#f).\r\nhttps://host/x a2bc124");
        assert_eq!(
            picker.copy_all().as_deref(),
            Some("https://host/x\na2bc124\nsrc/中文.rs:9:4\nhttps://host/a_(b)?x=1&y=2#f\n./old")
        );
        picker.filter("PATH");
        assert_eq!(picker.copy_at(0).as_deref(), Some("src/中文.rs:9:4"));
        assert_eq!(picker.copy_row(0), None);
        picker.filter("中文");
        assert_eq!(picker.copy_all().as_deref(), Some("src/中文.rs:9:4"));
        picker.filter("?");
        assert_eq!(picker.len(), 1);
        picker.filter("no hits");
        assert_eq!(picker.copy_all(), None);
        assert_eq!(picker.copy_at(0), None);
        picker.filter("");
        assert_eq!(picker.len(), 5);
    }

    #[test]
    fn addresses_diagnostics_and_quoted_paths_are_atomic() {
        let mut picker = QuickSelect::new();
        picker.scan(r#"IP=127.0.0.1:8080 [2001:db8::1]:443 localhost:3000 "/tmp/a b.rs" "C:\Users\me\a.rs" tests.rs:12 550e8400-e29b-41d4-a716-446655440000 20261212 1/2"#);
        assert_eq!(picker.copy_all().as_deref(), Some(
            "127.0.0.1:8080\n[2001:db8::1]:443\nlocalhost:3000\n/tmp/a b.rs\nC:\\Users\\me\\a.rs\ntests.rs:12\n550e8400-e29b-41d4-a716-446655440000"));
    }

    #[test]
    fn prose_shell_and_markdown_delimiters_preserve_the_payload() {
        let mut picker = QuickSelect::new();
        picker.scan(r#"can't open ./O'Brien.rs:10:2. [docs](https://x/a_(b)#z) FILE='/tmp/b c' /tmp/some\ file /tmp/.. 192.0.2.1:65536 wss://example.test/chat https:///broken"#);
        assert_eq!(picker.copy_all().as_deref(), Some(
            "./O'Brien.rs:10:2\nhttps://x/a_(b)#z\n/tmp/b c\n/tmp/some\\ file\n/tmp/..\nwss://example.test/chat"));
    }

    #[test]
    fn exact_boundary_is_inclusive_and_unterminated_quotes_do_not_leak_a_prefix() {
        let mut picker = QuickSelect::new();
        let exact = format!("/{}", "x".repeat(MAX_VALUE - 1));
        picker.scan(&format!("{exact} '/tmp/missing end"));
        assert_eq!(picker.copy_at(0).as_deref(), Some(exact.as_str()));
        assert_eq!(picker.len(), 1);
        let mut picker = QuickSelect::new();
        picker.scan(&format!("ignored\n/ok\n{}", " ".repeat(MAX_BYTES - 4)));
        assert_eq!(picker.copy_all().as_deref(), Some("/ok"));
        assert!(picker.status().contains("Limited"));
    }

    #[test]
    fn hidden_or_oversized_values_never_become_copyable_prefixes() {
        let mut picker = QuickSelect::new();
        picker.scan(&format!("https://example.test/{} /tmp/a\u{202e}b /tmp/c\u{200b}d /tmp/e\u{fff9}f /tmp/g\u{fffd}h /bad\0path /tmp/ok", "a".repeat(MAX_VALUE)));
        assert_eq!(picker.copy_all().as_deref(), Some("/tmp/ok"));
        assert!(picker.status().contains("Limited"));
        let mut picker = QuickSelect::new();
        picker.scan(&format!(
            "https://x/{}a/b\n/tmp/end",
            "界".repeat(MAX_BYTES)
        ));
        picker.scan("https://earlier");
        assert_eq!(picker.copy_all().as_deref(), Some("/tmp/end"));
    }

    #[test]
    fn cap_and_filter_do_not_reorder_or_retarget_a_row() {
        let mut picker = QuickSelect::new();
        picker.scan(
            &(0..500)
                .map(|id| format!("/path/{id}\n"))
                .collect::<String>(),
        );
        assert_eq!(picker.len(), MAX_ITEMS);
        assert_eq!(picker.copy_at(0).as_deref(), Some("/path/499"));
        picker.filter("path/48");
        assert_eq!(picker.copy_row(0), None);
        assert_eq!(picker.copy_row(10).as_deref(), Some("/path/489"));
        assert_eq!(picker.results().next().unwrap().1.hint(0), "Alt+1  ·  Path");
        picker.mark_limited();
        assert_eq!(picker.status(), "10 of 128 · Limited snapshot");
    }
}
