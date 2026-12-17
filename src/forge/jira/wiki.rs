//! Jira wiki markup to Markdown, for the text of Jira issues.
//!
//! Jira's REST API (version 2) gives descriptions and comments in wiki
//! markup, while the prompts and the ticket page read Markdown. This turns
//! the common constructs into Markdown and leaves anything else as it is:
//! markup the reader can still make out is better than a lossy guess. The
//! content of `{code}` and `{noformat}` blocks, and of `{{inline}}` code, is
//! never changed.
//!
//! Jira text also holds Markdown: Amaru's own comments (see `to_wiki`) and
//! what people paste. Jira gives Markdown code fences and table separator
//! rows no meaning, so they are kept as they are, and so is the code
//! inside the fences.

/// Turn Jira wiki markup into Markdown.
pub fn from_wiki(wiki: &str) -> String {
    let wiki = wiki.replace("\r\n", "\n");
    let mut doc = Doc::default();
    let mut rest = wiki.as_str();
    while let Some(block) = next_block(rest) {
        doc.text(&rest[..block.start]);
        doc.code(&block);
        rest = &rest[block.end..];
    }
    doc.text(rest);
    doc.lines.join("\n")
}

/// A `{code}` or `{noformat}` block, or a Markdown code fence, found in
/// the text.
struct Block<'a> {
    /// Where its opening tag starts.
    start: usize,
    /// Where its closing tag ends.
    end: usize,
    language: &'a str,
    /// The `title` parameter, which often names the file.
    title: &'a str,
    content: &'a str,
    /// A Markdown fence: `content` holds it whole, fence lines included,
    /// and is copied as it is.
    verbatim: bool,
}

/// The first code block in `text`.
fn next_block(text: &str) -> Option<Block<'_>> {
    match (wiki_block(text), fence_block(text)) {
        (Some(wiki), Some(fence)) => Some(if fence.start < wiki.start {
            fence
        } else {
            wiki
        }),
        (wiki, fence) => wiki.or(fence),
    }
}

/// The first Markdown code fence in `text`: a line starting with three or
/// more backticks or tildes, up to the line that closes it with as many.
/// A fence that is never closed runs to the end, as in Markdown.
fn fence_block(text: &str) -> Option<Block<'_>> {
    let mut lines = line_offsets(text);
    let (start, fence) = lines.find_map(|(at, line)| fence_of(line).map(|f| (at, f)))?;
    let end = lines
        .find(|(_, line)| closes_fence(line, fence))
        .map_or(text.len(), |(at, line)| at + line.len());
    Some(Block {
        start,
        end,
        language: "",
        title: "",
        content: &text[start..end],
        verbatim: true,
    })
}

/// Each line of `text` with where it starts.
fn line_offsets(text: &str) -> impl Iterator<Item = (usize, &str)> {
    text.split('\n').scan(0, |at, line| {
        let start = *at;
        *at += line.len() + 1;
        Some((start, line))
    })
}

/// The fence a line opens: its run of backticks or tildes.
pub(super) fn fence_of(line: &str) -> Option<&str> {
    let line = line.trim_start();
    let c = line.chars().next().filter(|c| *c == '`' || *c == '~')?;
    let run = &line[..line.len() - line.trim_start_matches(c).len()];
    // Markdown takes a backtick in the info string for inline code.
    let info_ok = c == '~' || !line[run.len()..].contains('`');
    (run.len() >= 3 && info_ok).then_some(run)
}

/// Whether `line` closes `fence`: as many marks or more, then nothing.
pub(super) fn closes_fence(line: &str, fence: &str) -> bool {
    let line = line.trim();
    fence_of(line).is_some_and(|run| {
        run.starts_with(fence) && run.len() >= fence.len() && run.len() == line.len()
    })
}

/// The first `{code}` or `{noformat}` block in `text`. A block that is
/// never closed runs to the end, as Jira shows it.
fn wiki_block(text: &str) -> Option<Block<'_>> {
    let (start, name) = ["{code", "{noformat"]
        .iter()
        .filter_map(|tag| open_at(text, tag).map(|at| (at, &tag[1..])))
        .min_by_key(|(at, _)| *at)?;
    let tag_end = start + text[start..].find('}')? + 1;
    let params = text[start + 1 + name.len()..tag_end - 1].trim_start_matches(':');
    let close = format!("{{{name}}}");
    let (content_end, end) = text[tag_end..].find(&close).map_or_else(
        || (text.len(), text.len()),
        |at| (tag_end + at, tag_end + at + close.len()),
    );
    Some(Block {
        start,
        end,
        language: if name == "code" { language(params) } else { "" },
        title: param(params, "title"),
        content: &text[tag_end..content_end],
        verbatim: false,
    })
}

/// Where the opening tag `tag` (`{code` and the like) first starts in
/// `text`: followed by `}` or by `:` and parameters, and not inside
/// `{{inline}}` code, where `{{code}}` names the tag instead of opening a
/// block.
fn open_at(text: &str, tag: &str) -> Option<usize> {
    find_outside_code(text, tag, |at| {
        let after = &text[at + tag.len()..];
        // The parameters end on the tag's own line.
        let line = after.split('\n').next().unwrap_or_default();
        after.starts_with('}') || (after.starts_with(':') && line.contains('}'))
    })
}

/// The first `pattern` in `text` that is not inside `{{inline}}` code on
/// its line and that `accept` takes.
fn find_outside_code(text: &str, pattern: &str, accept: impl Fn(usize) -> bool) -> Option<usize> {
    let spans = code_spans(text);
    text.match_indices(pattern)
        .map(|(at, _)| at)
        .find(|&at| !spans.iter().any(|(start, end)| *start < at && at < *end) && accept(at))
}

/// Where each `{{inline}}` code span of `text` starts and ends. A span does
/// not cross a line end.
fn code_spans(text: &str) -> Vec<(usize, usize)> {
    let mut spans = Vec::new();
    let mut from = 0;
    while let Some(at) = text[from..].find("{{") {
        let start = from + at;
        let line_end = text[start..].find('\n').map_or(text.len(), |n| start + n);
        match code_end(&text[start + 2..line_end]) {
            Some(end) => {
                spans.push((start, start + 2 + end + 2));
                from = start + 2 + end + 2;
            }
            None => from = start + 2,
        }
    }
    spans
}

/// The `name=value` parameter of a `{code:...}` tag.
fn param<'a>(params: &'a str, name: &str) -> &'a str {
    params
        .split('|')
        .find_map(|p| p.split_once('=').filter(|(key, _)| key.trim() == name))
        .map_or("", |(_, value)| value.trim())
}

/// The language of `{code:java}` or `{code:title=A.java|language=java}`.
fn language(params: &str) -> &str {
    params
        .split('|')
        .find_map(|p| match p.split_once('=') {
            Some(("language" | "lang", value)) => Some(value.trim()),
            Some(_) => None,
            None => Some(p.trim()),
        })
        .unwrap_or_default()
}

/// The Markdown written so far, and the blocks that span lines.
#[derive(Default)]
struct Doc {
    lines: Vec<String>,
    /// Inside `{quote}`.
    quoting: bool,
    last: Last,
    /// Where the empty header line given to the table being written is.
    made_header: Option<usize>,
}

/// What the last line leaves open.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Last {
    #[default]
    Text,
    /// A table row: a row on the next line carries on the table.
    Row,
    /// The end of a quote or a table, which in Markdown would carry on into
    /// the next line unless a blank line follows.
    Break,
}

impl Doc {
    /// Add one line of Markdown, quoted inside `{quote}`.
    fn push(&mut self, line: &str) {
        if self.last == Last::Break && !line.trim().is_empty() {
            self.lines.push(String::new());
        }
        self.last = Last::Text;
        if self.quoting {
            self.lines.push(format!("> {line}").trim_end().to_owned());
        } else {
            self.lines.push(line.to_owned());
        }
    }

    /// Text between code blocks. A block that starts or ends inside a line
    /// gets lines of its own.
    fn text(&mut self, text: &str) {
        let text = text.strip_prefix('\n').unwrap_or(text);
        let text = text.strip_suffix('\n').unwrap_or(text);
        if text.is_empty() {
            return;
        }
        for line in text.split('\n') {
            self.line(line);
        }
    }

    fn code(&mut self, block: &Block<'_>) {
        self.end_table();
        if block.verbatim {
            for line in block.content.split('\n') {
                self.push(line);
            }
            return;
        }
        let content = block.content.strip_prefix('\n').unwrap_or(block.content);
        let content = content.strip_suffix('\n').unwrap_or(content);
        let fence = "`".repeat(longest_run(content, '`').max(2) + 1);
        if !block.title.is_empty() {
            self.push(&format!("{}:", block.title));
        }
        self.push(&format!("{fence}{}", block.language));
        for line in content.split('\n') {
            self.push(line);
        }
        self.push(&fence);
    }

    /// One line of text. Each `{quote}` tag in it starts or ends a quote,
    /// and the text on either side of a tag goes on a line of its own.
    fn line(&mut self, line: &str) {
        let mut rest = line;
        while let Some(at) = find_outside_code(rest, "{quote}", |_| true) {
            let before = rest[..at].trim_end();
            if !before.trim().is_empty() {
                self.block(before);
            }
            self.set_quoting(!self.quoting);
            rest = rest[at + "{quote}".len()..].trim_start();
        }
        if !rest.trim().is_empty() || rest.len() == line.len() {
            self.block(rest);
        }
    }

    fn set_quoting(&mut self, quoting: bool) {
        self.end_table();
        if self.quoting && !quoting {
            self.last = Last::Break;
        }
        self.quoting = quoting;
    }

    fn end_table(&mut self) {
        if self.last == Last::Row {
            self.last = Last::Break;
        }
    }

    /// One line, by what starts it: a heading, a quote, a list item or a
    /// table row.
    fn block(&mut self, line: &str) {
        let trimmed = line.trim_start();
        if trimmed.starts_with('|') {
            return self.row(trimmed);
        }
        self.end_table();
        if let Some((level, rest)) = heading(trimmed) {
            self.push(&format!("{} {}", "#".repeat(level), inline(rest)));
        } else if let Some(rest) = trimmed.strip_prefix("bq. ") {
            self.push(&format!("> {}", inline(rest)));
            self.last = Last::Break;
        } else if let Some((marker, rest)) = list_item(trimmed) {
            self.push(&format!("{marker}{}", inline(rest)));
        } else {
            self.push(&inline(line));
        }
    }

    /// A table row: `||head||head||` or `|cell|cell|`. A table without a
    /// header row gets an empty one, which Markdown needs.
    fn row(&mut self, line: &str) {
        if self.markdown_header(line) {
            return;
        }
        let header = line.starts_with("||");
        // A `|` in a cell, even in inline code, would split it in Markdown.
        let cells: Vec<String> = cells(line)
            .iter()
            .map(|c| inline(c.trim()).replace('|', "\\|"))
            .collect();
        let starts = self.last != Last::Row;
        let separator = format!("|{}", " --- |".repeat(cells.len()));
        if starts && !header {
            self.made_header = Some(self.lines.len());
            self.push(&format!("|{}", "  |".repeat(cells.len())));
            self.push(&separator);
        }
        self.push(&format!("| {} |", cells.join(" | ")));
        if starts && header {
            self.push(&separator);
        }
        self.last = Last::Row;
    }

    /// A Markdown separator row (`|---|:-:|`) right after the first row of
    /// a table: that table is Markdown, so its first row is the header.
    /// Takes back the empty header given to it and keeps the row.
    fn markdown_header(&mut self, line: &str) -> bool {
        let Some(at) = self.made_header.take() else {
            return false;
        };
        let first_row = self.last == Last::Row && self.lines.len() == at + 3;
        if !first_row || !is_separator_row(line) {
            return false;
        }
        self.lines.drain(at..at + 2);
        self.push(line.trim());
        self.last = Last::Row;
        true
    }
}

/// `|---|:-:|`: each cell is dashes, with an optional colon at either end.
fn is_separator_row(line: &str) -> bool {
    let cells = cells(line);
    !cells.is_empty()
        && cells.iter().all(|c| {
            let c = c.trim().trim_start_matches(':').trim_end_matches(':');
            !c.is_empty() && c.chars().all(|d| d == '-')
        })
}

/// The longest run of `c` in `text`.
fn longest_run(text: &str, c: char) -> usize {
    text.split(|other| other != c)
        .map(str::len)
        .max()
        .unwrap_or_default()
}

/// `h2. Cause` is a level 2 heading.
fn heading(line: &str) -> Option<(usize, &str)> {
    let rest = line.strip_prefix('h')?;
    let level = rest.chars().next()?.to_digit(10)?;
    let rest = rest[1..].strip_prefix(". ")?;
    (1..=6)
        .contains(&level)
        .then(|| (level as usize, rest.trim()))
}

/// A list item: `*`, `#` or a mix of them, one per level, or a single `-`,
/// then a space. Gives back the Markdown marker with its indentation.
fn list_item(line: &str) -> Option<(String, &str)> {
    let (markers, rest) = line.split_once(' ')?;
    let nested = !markers.is_empty() && markers.chars().all(|c| c == '*' || c == '#');
    if !nested && markers != "-" {
        return None;
    }
    let (parents, last) = markers.split_at(markers.len() - 1);
    // Markdown nests an item under the text of its parent: after `- ` or
    // `1. `.
    let indent: String = parents
        .chars()
        .map(|c| if c == '#' { "   " } else { "  " })
        .collect();
    let marker = if last == "#" { "1." } else { "-" };
    Some((format!("{indent}{marker} "), rest.trim_start()))
}

/// The cells of a table row. A `|` inside a link or inline code does not
/// split a cell.
fn cells(line: &str) -> Vec<String> {
    let mut cells = vec![String::new()];
    let mut depth = 0_usize;
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '[' | '{' => depth += 1,
            ']' | '}' => depth = depth.saturating_sub(1),
            '|' if depth == 0 => {
                if chars.peek() == Some(&'|') {
                    chars.next();
                }
                cells.push(String::new());
                continue;
            }
            _ => {}
        }
        if let Some(cell) = cells.last_mut() {
            cell.push(c);
        }
    }
    // The row starts with a separator, and most rows end with one too.
    cells.remove(0);
    if cells.len() > 1 && cells.last().is_some_and(|c| c.trim().is_empty()) {
        cells.pop();
    }
    cells
}

/// The first of the characters that stand for a token while effects are
/// applied: the start of a private use plane, which text does not hold.
const PLACEHOLDER: u32 = 0xF_0000;

fn is_placeholder(c: char) -> bool {
    u32::from(c) >= PLACEHOLDER
}

/// Inline markup of one line: `{{code}}`, links and text effects. Code,
/// links and URLs stand as one placeholder character while effects are
/// applied, so that an `_` or a `-` in them is not taken for an effect and
/// an effect can span them (`*Use {{x}} here*`).
fn inline(line: &str) -> String {
    // Text that already holds such characters keeps its tokens in place.
    let hold = !line.chars().any(is_placeholder);
    let mut text = String::new();
    let mut tokens = Vec::new();
    let mut rest = line;
    while let Some((start, end, markdown)) = next_token(rest) {
        text.push_str(&rest[..start]);
        let held = u32::try_from(tokens.len())
            .ok()
            .and_then(|i| char::from_u32(PLACEHOLDER + i))
            .filter(|_| hold);
        match held {
            Some(c) => {
                text.push(c);
                tokens.push(markdown);
            }
            None => text.push_str(&markdown),
        }
        rest = &rest[end..];
    }
    text.push_str(rest);
    effects(&text)
        .chars()
        .map(|c| match token(c, &tokens) {
            Some(markdown) => markdown.clone(),
            None => c.to_string(),
        })
        .collect()
}

/// The token a placeholder character stands for.
fn token(c: char, tokens: &[String]) -> Option<&String> {
    let index = u32::from(c).checked_sub(PLACEHOLDER)?;
    tokens.get(usize::try_from(index).ok()?)
}

/// The first inline code, link or bare URL in `text`: where it starts and
/// ends, and its Markdown.
fn next_token(text: &str) -> Option<(usize, usize, String)> {
    let mut from = 0;
    while from < text.len() {
        let at = from + text[from..].find(['{', '[', 'h'])?;
        let found = match text[at..].chars().next() {
            Some('{') => code_span(&text[at..]).or_else(|| braced_effect(&text[at..])),
            Some('[') => link(&text[at..]),
            _ => bare_url(text, at),
        };
        if let Some((len, markdown)) = found {
            return Some((at, at + len, markdown));
        }
        from = at + 1;
    }
    None
}

/// Where the code of a `{{` span ends in `inner`, the text after it: at
/// the first `}}`, moved on to the last of a longer run of braces, so that
/// `{{{quote}}}` holds `{quote}`.
fn code_end(inner: &str) -> Option<usize> {
    let end = inner.find("}}")?;
    let extra = inner[end + 2..].len() - inner[end + 2..].trim_start_matches('}').len();
    Some(end + extra)
}

/// `{{code}}` at the start of `text`: its length and its Markdown.
fn code_span(text: &str) -> Option<(usize, String)> {
    let inner = text.strip_prefix("{{")?;
    let end = code_end(inner)?;
    let code = &inner[..end];
    if code.is_empty() {
        return None;
    }
    let ticks = "`".repeat(longest_run(code, '`') + 1);
    let pad = if code.starts_with('`') || code.ends_with('`') {
        " "
    } else {
        ""
    };
    Some((end + 4, format!("{ticks}{pad}{code}{pad}{ticks}")))
}

/// `{*}bold{*}`, `{_}italic{_}` or `{-}struck{-}` at the start of `text`,
/// the form Jira uses for an effect inside a word.
fn braced_effect(text: &str) -> Option<(usize, String)> {
    let (tag, markdown) = [("{*}", "**"), ("{_}", "*"), ("{-}", "~~")]
        .into_iter()
        .find(|(tag, _)| text.starts_with(tag))?;
    let end = text[3..].find(tag)?;
    let inner = &text[3..3 + end];
    if inner.trim().is_empty() || inner.trim() != inner {
        return None;
    }
    Some((end + 6, format!("{markdown}{}{markdown}", inline(inner))))
}

/// `[text|url]` or `[url]` at the start of `text`. Other links (`[~user]`,
/// `[^attachment]`, `[#anchor]`) are left alone.
fn link(text: &str) -> Option<(usize, String)> {
    let end = text.find(']')?;
    let inner = &text[1..end];
    let markdown = match inner.split_once('|') {
        Some((label, target)) => {
            let target = target.split('|').next().unwrap_or_default().trim();
            is_url(target).then(|| format!("[{}]({target})", label.trim()))?
        }
        None => is_url(inner.trim()).then(|| format!("<{}>", inner.trim()))?,
    };
    Some((end + 1, markdown))
}

fn is_url(text: &str) -> bool {
    ["http://", "https://", "mailto:", "ftp://"]
        .iter()
        .any(|scheme| text.starts_with(scheme))
        && !text.contains(char::is_whitespace)
}

/// A bare URL starting at `at`, kept as it is.
fn bare_url(text: &str, at: usize) -> Option<(usize, String)> {
    let rest = &text[at..];
    if !rest.starts_with("http://") && !rest.starts_with("https://") {
        return None;
    }
    if text[..at]
        .chars()
        .next_back()
        .is_some_and(char::is_alphanumeric)
    {
        return None;
    }
    let len = rest.find(char::is_whitespace).unwrap_or(rest.len());
    Some((len, rest[..len].to_owned()))
}

/// Text effects: `*bold*`, `_italic_` and `-strike-`. The others
/// (`+underline+`, `^sup^`, `~sub~`, `??cite??`) have no Markdown and stay.
fn effects(text: &str) -> String {
    let text = effect(text, '*', "**");
    let text = effect(&text, '_', "*");
    effect(&text, '-', "~~")
}

/// Replace each `mark`…`mark` pair by `markdown`…`markdown`, where Jira
/// would see an effect: the opening mark starts a word and the closing one
/// ends it.
fn effect(text: &str, mark: char, markdown: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < chars.len() {
        if let Some(close) = opens(&chars, i, mark)
            .then(|| closing(&chars, i, mark))
            .flatten()
        {
            out.push_str(markdown);
            out.extend(&chars[i + 1..close]);
            out.push_str(markdown);
            i = close + 1;
        } else {
            out.push(chars[i]);
            i += 1;
        }
    }
    out
}

/// An opening mark starts a word: nothing or a space or punctuation
/// before it, and a word, a token or an opening quote or bracket after it.
/// That keeps globs (`*.java`, `**/*.xml`) and options as they are.
fn opens(chars: &[char], i: usize, mark: char) -> bool {
    let before = i.checked_sub(1).map(|b| chars[b]);
    let after = chars.get(i + 1);
    chars[i] == mark
        && before.is_none_or(|b| !b.is_alphanumeric() && b != mark && b != '\\')
        && after.is_some_and(|&a| a.is_alphanumeric() || is_placeholder(a) || "([\"'".contains(a))
}

/// The mark that closes the one at `open`, on the same line: it ends a
/// word, a token or a sentence, and no word follows it.
fn closing(chars: &[char], open: usize, mark: char) -> Option<usize> {
    (open + 2..chars.len()).find(|&k| {
        let before = chars[k - 1];
        chars[k] == mark
            && (before.is_alphanumeric() || is_placeholder(before) || ")]\"'.!?%".contains(before))
            && chars
                .get(k + 1)
                .is_none_or(|a| !a.is_alphanumeric() && *a != mark)
    })
}

#[cfg(test)]
mod tests;
