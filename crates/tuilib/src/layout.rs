//! Region geometry: every rectangle is a pure function of view state
//! and area, recomputed from scratch each frame.
//!
//! Nothing here draws or reads I/O, so every layout rule below is
//! assertable without a terminal — which is the point, because the rules
//! that matter (input keeps its rows when the transcript is squeezed,
//! the permission hint survives a narrow window) are exactly the ones
//! that are painful to check by eye over ssh.

use frontend::view::{ChatLine, Role, SessionView};
use ratatui::layout::Rect;
use unicode_width::UnicodeWidthStr;

/// The transcript's share is whatever is left; the rest are measured.
///
/// Every region is present on every frame. A hidden region is a
/// zero-height rectangle rather than an `Option`, so a renderer cannot
/// accidentally draw into a region that does not exist.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Regions {
    pub transcript: Rect,
    pub tools: Rect,
    pub permission: Rect,
    pub banner: Rect,
    /// One row for the operator's own messages waiting for the running
    /// turn, directly above the composer.
    ///
    /// Zero rows when nothing is waiting: the row is the queue, and an
    /// empty queue is no row at all. It sits directly above the
    /// composer, because it is the operator's words waiting for
    /// their own turn, and the operator's eye is at the composer.
    pub queued: Rect,
    pub input: Rect,
    /// The completion list's own rows, directly below the composer.
    ///
    /// Zero rows when the list is closed. The list never covers the
    /// transcript: when it is open it takes its rows out of the
    /// transcript's share, and the transcript shrinks to make room. A
    /// list drawn over the conversation hides the lines the operator
    /// was reading, and the lines they were reading are why they
    /// opened the list.
    pub completion: Rect,
    /// The status strip at the very bottom when the session published a
    /// snapshot, zero rows otherwise: one row for the identity line,
    /// and a second for the state line when the state has a fact to
    /// say. It is first from the bottom so the composer keeps its
    /// anchor above the strip.
    pub status: Rect,
}

impl Regions {
    /// Total rows accounted for, including any the transcript gave up.
    pub fn rows(&self) -> u16 {
        self.transcript.height
            + self.tools.height
            + self.permission.height
            + self.banner.height
            + self.queued.height
            + self.input.height
            + self.completion.height
            + self.status.height
    }
}

/// The rows the completion list takes, border included.
///
/// One function for the layout and the renderer: the layout hands the
/// list its rows and the renderer fills them, and two copies of this
/// number would drift into a list that draws outside its own region —
/// over the composer, or over the transcript it was promised not to
/// cover.
///
/// The height itself is the operator's setting (`ui.completion_rows`),
/// carried in the view so every renderer draws the same list.
///
/// Zero when the list is closed. A closed list is not a list with no
/// candidates; it is no list, and it costs the transcript nothing.
pub fn completion_list_height(view: &SessionView) -> u16 {
    if !view.completion_is_open() {
        return 0;
    }
    // A list that matched nothing has one row to say so, and a list
    // that matched something has a row per candidate.
    let rows = if view.completion_is_no_match() {
        1
    } else {
        view.completion_candidates()
            .len()
            .min(view.completion_rows())
    };
    u16::try_from(rows.saturating_add(2)).unwrap_or(u16::MAX)
}

/// Input is bordered, so it needs at least three rows to be legible:
/// one of draft, two of border.
pub const INPUT_MIN_ROWS: u16 = 3;

/// The named terminal sizes the layout contract is asserted at.
///
/// Named rather than swept: a sweep proves the arithmetic, and a name is
/// what a bug report carries. A reader who resized to 20x5 can look up
/// what the frame owes them. Both suites in this crate use this one list,
/// so a size cannot be asserted in the geometry and forgotten in the
/// drawing.
#[cfg(test)]
pub(crate) const NAMED_TERMINAL_SIZES: &[(u16, u16)] = &[
    (80, 24),
    (60, 14),
    (40, 10),
    (20, 5),
    (13, 7),
    (3, 3),
    (2, 3),
    (1, 1),
    (1, 0),
    (0, 24),
    (0, 0),
    (200, 60),
];

/// The width of a line's text, in terminal columns.
///
/// Wrapping, the cursor and the height count all go through this, so
/// they cannot disagree about how wide a string is. A wide character
/// counts as two columns and a combining mark as none.
pub fn display_width(text: &str) -> usize {
    UnicodeWidthStr::width(text)
}

/// The rows `text` occupies at `width` columns, in draw order, as the
/// exact text of each row.
///
/// This is the *one* wrap engine: [`wrapped_rows`] counts what it
/// returns and `render` draws it, so the composer's height, the
/// transcript's rows and the caret's column cannot disagree about where
/// a break falls.
///
/// They did disagree once, because they were two algorithms written
/// from the same prose. A word too wide for the window is broken at a
/// *character* boundary — a two-column glyph cannot straddle the edge,
/// so the row it leaves behind can be one column short of the window —
/// and the counting version instead did the break in arithmetic that
/// assumed any column would do. On an odd width with wide text it
/// therefore reserved one row fewer than the renderer drew.
///
/// `first_width` is the columns the text itself may use on row one (a
/// role tag takes some); every later row gets `width`.
pub fn wrap_row_text(text: &str, first_width: usize, width: usize) -> Vec<String> {
    wrap_row_text_with_caret(text, first_width, width, None).0
}

/// The rows `text` occupies, and where a caret at `caret` lands in them:
/// `(row index, column in display columns)`.
///
/// The caret is a **char index** into `text` — the view's index, which is
/// never a byte index — and the column is *display* columns, because
/// that is what a terminal has: a two-column glyph moves the caret two
/// columns and a combining mark moves it none. Counting bytes or `chars`
/// for the column puts the caret inside a wide glyph and after a
/// combining mark's base, which is where an operator cannot type.
///
/// Every row is a **verbatim slice** of `text` — the characters the
/// reader sees, in the order they were written, gaps and all — and the
/// caret's column is the width of that slice up to the caret. One string
/// serves both jobs, so the caret cannot land where the drawing does not
/// go.
///
/// That is the whole reason rows are slices and not word lists. Words
/// were joined with a single space to build each row, and the caret's
/// column was then re-derived from those words; a caret whose index
/// pointed at the gap after a word fell through to the *next* word's
/// column and covered its first glyph, and a row built from a join drew
/// one space where the operator had typed two. Both are the same mistake:
/// the column was computed from something other than the text that gets
/// drawn.
///
/// The position comes out of the same pass that builds the rows. Asking
/// the caret's place separately would be a second wrap algorithm, and the
/// two would disagree exactly where this engine is subtle: at a row
/// break, inside a word broken mid-glyph, and at the end of the text.
///
/// `None` asks for the rows only, and the rows are the ones
/// [`wrap_row_text`] returns.
pub fn wrap_row_text_with_caret(
    text: &str,
    first_width: usize,
    width: usize,
    caret: Option<usize>,
) -> (Vec<String>, Option<(usize, usize)>) {
    let (rows, caret_at) = place_rows(text, first_width, width, caret);
    let rows = rows.iter().map(|placed| placed.text.to_string()).collect();
    (rows, caret_at)
}

/// The rows `text` occupies, each as the char range it covers in `text`.
///
/// The ranges come out of the same pass that places the rows, so they
/// cannot disagree with the slices: asking a second question of the text
/// afterwards is how a style run ends up covering a row boundary the
/// wrap never made. One walk, two answers.
pub fn wrap_row_text_ranges(text: &str, first_width: usize, width: usize) -> Vec<(usize, usize)> {
    place_rows(text, first_width, width, None)
        .0
        .iter()
        .map(|placed| (placed.start, placed.end))
        .collect()
}

/// The one wrap pass: rows placed, plus where a caret at `caret` lands
/// in them as `(row index, column in display columns)`.
///
/// `Placed` already carries each row's char range in the whole text, so
/// callers that need the ranges and callers that need the text are
/// reading the same placement rather than re-deriving it.
fn place_rows(
    text: &str,
    first_width: usize,
    width: usize,
    caret: Option<usize>,
) -> (Vec<Placed<'_>>, Option<(usize, usize)>) {
    let mut wrap = Wrap {
        source: "",
        row_width: first_width.max(1),
        width: width.max(1),
        used: 0,
        started: false,
        byte_start: 0,
        byte_end: 0,
        start: 0,
        end: 0,
        rows: Vec::new(),
        caret,
    };

    for (paragraph, offset) in paragraphs(text) {
        wrap.source = paragraph;
        let mut words_here = 0usize;
        for word in words(paragraph, offset) {
            words_here += 1;
            let mut piece = word;
            loop {
                let piece_width = display_width(piece.text);
                // A word too wide for the row is broken rather than
                // clipped, so it only forces a new row when not even the
                // columns it would keep would fit.
                if !wrap.is_empty()
                    && wrap.used + wrap.gap_to(piece.byte) + piece_width.min(wrap.row_width)
                        > wrap.row_width
                {
                    wrap.flush();
                }
                if piece_width <= wrap.row_width {
                    wrap.take(&piece);
                    break;
                }
                let Some(split) = break_at_columns(piece.text, wrap.row_width) else {
                    // Nothing can be broken off the front — not even one
                    // character — so this row overflows rather than
                    // looping forever on a word it cannot shorten.
                    wrap.take(&piece);
                    break;
                };
                let head = piece.head(split);
                wrap.take(&head);
                wrap.flush();
                piece = piece.advance(split);
            }
        }
        // A paragraph with no words is a blank line, and a reader sees a
        // blank line. It carries no characters, so the caret rule below
        // steps over it — a caret belongs to the row holding the
        // character after it.
        if words_here == 0 {
            wrap.blank(offset);
        }
        wrap.flush();
    }
    if wrap.rows.is_empty() {
        // Empty text still has a row: the cursor has to have somewhere to
        // sit.
        wrap.rows.push(Placed {
            text: "",
            start: 0,
            end: 0,
        });
    }
    let caret_at = wrap.caret.map(|caret| wrap.caret_place(caret));
    (wrap.rows, caret_at)
}

/// One row that has been laid out: its exact text, and the char indices
/// it spans in the whole text.
struct Placed<'a> {
    text: &'a str,
    /// The char index `text` starts at in the whole text.
    start: usize,
    /// One past `text`'s last char index in the whole text.
    end: usize,
}

/// One word of a paragraph: where it starts, in the whole text's
/// characters and in its paragraph's bytes, and what it says.
///
/// The byte offset is what makes a row a *slice*: `text` can be cut out
/// of the paragraph the reader typed, so a row is exactly what was
/// written rather than a re-joined copy of it.
struct Word<'a> {
    start: usize,
    byte: usize,
    text: &'a str,
}

impl<'a> Word<'a> {
    /// This word's first `split` bytes: the piece of it that fits a row.
    fn head(&self, split: usize) -> Word<'a> {
        Word {
            start: self.start,
            byte: self.byte,
            text: &self.text[..split],
        }
    }

    /// This word without its first `split` bytes, for the row that takes
    /// what is left of it.
    fn advance(self, split: usize) -> Word<'a> {
        Word {
            start: self.start + self.text[..split].chars().count(),
            byte: self.byte + split,
            text: &self.text[split..],
        }
    }
}

/// The rows built so far, and the row in progress.
struct Wrap<'a> {
    /// The paragraph the row in progress is a slice of.
    source: &'a str,
    /// Columns the row in progress may use; row one can be narrower.
    row_width: usize,
    width: usize,
    used: usize,
    started: bool,
    byte_start: usize,
    byte_end: usize,
    start: usize,
    end: usize,
    rows: Vec<Placed<'a>>,
    caret: Option<usize>,
}

impl<'a> Wrap<'a> {
    fn is_empty(&self) -> bool {
        !self.started
    }

    /// The columns between this row's last word and a word starting at
    /// `byte` — the gap a row keeps, measured as the gap *is*.
    ///
    /// Counting it as one column (the width of the space a join would
    /// use) undercounts a run of spaces or a tab, so a row built that way
    /// claims to fit when its own text does not, and the terminal wraps
    /// it into a row the count never knew about.
    fn gap_to(&self, byte: usize) -> usize {
        if self.is_empty() {
            return 0;
        }
        display_width(&self.source[self.byte_end..byte])
    }

    /// Adds a word's text to the row in progress.
    fn take(&mut self, piece: &Word<'a>) {
        let gap = self.gap_to(piece.byte);
        if self.is_empty() {
            self.started = true;
            self.byte_start = piece.byte;
            self.start = piece.start;
        }
        self.byte_end = piece.byte + piece.text.len();
        self.end = piece.start + piece.text.chars().count();
        self.used += gap + display_width(piece.text);
    }

    /// Ends the current row and starts a full-width one.
    fn flush(&mut self) {
        if self.is_empty() {
            return;
        }
        self.rows.push(Placed {
            text: &self.source[self.byte_start..self.byte_end],
            start: self.start,
            end: self.end,
        });
        self.started = false;
        self.used = 0;
        self.row_width = self.width;
    }

    /// Records the blank line a wordless paragraph draws.
    fn blank(&mut self, offset: usize) {
        if self.rows.is_empty() {
            // Nothing has been drawn, so there is no line above this one
            // to be blank against: a leading empty paragraph is the
            // start of the text, not a line of its own.
            return;
        }
        self.rows.push(Placed {
            text: "",
            start: offset,
            end: offset,
        });
    }

    /// Where the caret sits: in the row that draws the character it is
    /// before, or at the end of the last row when it is past the text.
    ///
    /// A row spans `[start, end)`, so a caret belongs to the first row
    /// that has a character at or after it. At a row break that is the
    /// *next* row's start — which is where the operator's hand is, since
    /// typing there puts the character on the row that begins there — and
    /// not the previous row's edge. A caret inside a gap the break
    /// consumed lands at the continuation row's start, because the gap
    /// is in no row at all.
    fn caret_place(&self, caret: usize) -> (usize, usize) {
        for (index, placed) in self.rows.iter().enumerate() {
            if caret < placed.end {
                return (index, column_in(placed, caret));
            }
        }
        let last = self.rows.len().saturating_sub(1);
        (last, column_in(&self.rows[last], usize::MAX))
    }
}

/// The display column a caret sits at inside one laid-out row: the width
/// of that row's text before the caret, which is the same measurement the
/// terminal made when it drew the row.
fn column_in(placed: &Placed<'_>, caret: usize) -> usize {
    let chars = placed.text.chars().count();
    let into = caret.saturating_sub(placed.start).min(chars);
    if into == 0 {
        return 0;
    }
    let byte = placed
        .text
        .char_indices()
        .nth(into)
        .map_or(placed.text.len(), |(byte, _)| byte);
    display_width(&placed.text[..byte])
}

/// `text`'s newline-separated paragraphs with the char index each starts
/// at, so a caret in the text can be located in a row.
fn paragraphs(text: &str) -> Vec<(&str, usize)> {
    let mut out = Vec::new();
    let mut offset = 0;
    for paragraph in text.split('\n') {
        out.push((paragraph, offset));
        offset += paragraph.chars().count() + 1;
    }
    out
}

/// One paragraph's whitespace-separated words, each with the char index
/// it starts at in the whole text and the byte offset it starts at in
/// this paragraph.
///
/// `split_whitespace` on its own loses both: a char index cannot be
/// counted out of a byte index without walking the prefix, and without
/// the byte offset a row cannot be a slice of what was typed — only a
/// copy of it. So the walk is by `char_indices`, which has both.
fn words(paragraph: &str, offset: usize) -> Vec<Word<'_>> {
    let mut out: Vec<Word<'_>> = Vec::new();
    let mut word: Option<(usize, usize)> = None;
    for (char_pos, (byte, character)) in paragraph.char_indices().enumerate() {
        if character.is_whitespace() {
            if let Some((start, start_byte)) = word.take() {
                out.push(Word {
                    start: offset + start,
                    byte: start_byte,
                    text: &paragraph[start_byte..byte],
                });
            }
        } else if word.is_none() {
            word = Some((char_pos, byte));
        }
    }
    if let Some((start, start_byte)) = word {
        out.push(Word {
            start: offset + start,
            byte: start_byte,
            text: &paragraph[start_byte..],
        });
    }
    out
}

/// Where `word` breaks at `width` columns: the byte offset of the first
/// character that would straddle the edge, or `None` when there is
/// nothing to carry to the next row.
///
/// The break is at a character boundary by definition — splitting a
/// wide glyph would draw half of it.
fn break_at_columns(word: &str, width: usize) -> Option<usize> {
    let mut taken: usize = 0;
    for (offset, character) in word.char_indices() {
        taken += display_width(&character.to_string());
        if taken > width {
            return (offset > 0).then_some(offset);
        }
    }
    // Everything fit after all: `display_width` of the whole string can
    // be narrower than the sum of its characters (an emoji ZWJ sequence
    // is two columns as a string, several characters wide apart).
    None
}

/// How many rows `text` occupies at `width` columns.
///
/// Counts [`wrap_row_text`], so it is the number of rows the renderer
/// will actually draw. Greedy and word-aware: a word longer than the
/// window is broken rather than allowed to run off it, and empty text is
/// still one row (the cursor has to have somewhere to sit). Explicit
/// newlines split.
pub fn wrapped_rows(text: &str, width: usize) -> u16 {
    wrapped_rows_at(text, width, width)
}

/// How many rows `text` occupies when its first row may use only
/// `first_width` columns.
///
/// This is the count for anything drawn through a role tag: the tag
/// narrows row one and nothing else. Counting those rows at `width`
/// instead is not an approximation — it is a different number, because a
/// line too wide for the tag but narrower than the window becomes two
/// rows under that count and one under the drawing. A scroll clamp built
/// on it reaches past the history it was measuring and empties the
/// window at the top, so the count takes the same two widths the rows
/// are built with.
pub fn wrapped_rows_at(text: &str, first_width: usize, width: usize) -> u16 {
    let rows = wrap_row_text(text, first_width, width).len();
    // A frame is `u16` rows tall at most, and never zero: a terminal
    // with no window size must not be able to overflow this.
    u16::try_from(rows).unwrap_or(u16::MAX).max(1)
}

/// The role tag a row carries, or `None` for a row that carries none.
///
/// The tag is a conversation label — who is speaking. A tool call and
/// an approval are not speakers: they are facts about what ran and what
/// the gate decided, drawn in the turn's order. The wire tags (`call:`,
/// `sys:`) would label the record as if it were machinery prose; the
/// row's own text and styling say what it is. The line CLI keeps its
/// tags — its bytes are a contract — so this rule lives here, in the
/// surface that draws, and both the draw and the row count read it.
pub(crate) fn tag_for(entry: &ChatLine) -> Option<&'static str> {
    match entry.role {
        Role::User => Some("you:"),
        Role::Assistant => Some("wisp:"),
        Role::Call => None,
        // System lines are chrome, not a speaker: they read as subtle
        // untagged notes (the fold boundary, a restore notice) rather
        // than machinery prose labelled `sys:`. The line CLI keeps its
        // tags — its bytes are a contract.
        Role::System => None,
    }
}

/// The columns one entry's text may use on its first row: the window
/// less the role tag.
///
/// The rows and the row count must agree on this, or a scroll clamps at
/// a boundary the drawing never had.
pub(crate) fn entry_text_width(entry: &ChatLine, width: usize) -> usize {
    let indent = tag_for(entry).map_or(0, |tag| display_width(tag) + 1);
    width.saturating_sub(indent).max(1)
}

/// Rows `entry` occupies at `width`, counted rather than built.
///
/// The count takes the tag-narrowed first row the rows are built with
/// (`wrapped_rows_at`), not the plain window width: a line that fits a
/// continuation row but not the tagged first row is one drawn row and
/// two counted rows, and a clamp sized from that count reaches past the
/// history and blanks the window at the top.
///
/// It counts [`entry_display_text`] — the text the renderer actually
/// draws — and not `entry.text`. Markers being stripped changes how many
/// wrapped rows a line occupies, so counting the raw text over-reports,
/// and every consumer of this number inherits the error: `max_scroll`
/// grows, the top of the history is scrolled past the end of the real
/// rows, and a window that should show the start of an answer shows blank.
/// An assistant answer of markdown paragraphs could scroll to the top of
/// its own history and find nothing there.
///
/// Both paths therefore go through one function. Two answers to "what
/// text does this entry draw" is one too many.
/// Wrapped rows one transcript line occupies at `width`, first row
/// with its role tag and the rest bare.
///
/// `pub` for the session open path, which estimates replayed rows to
/// decide the `/compact` nudge before any frame exists (same wrap
/// engine the renderer draws with, so the estimate cannot disagree
/// with the paint).
pub fn entry_row_count(entry: &ChatLine, width: usize) -> u16 {
    // Test-only: the fixture measures whether a frame counts the whole
    // session or only the lines it draws. Named here rather than in the
    // renderer because this is the function that wraps, and both the
    // cached fill and the uncached fallback route through it.
    #[cfg(test)]
    crate::test_counting::note_count();
    if empty_assistant_entry(entry) {
        return 0;
    }
    wrapped_rows_at(
        &entry_display_text(entry),
        entry_text_width(entry, width),
        width,
    )
}

pub(crate) fn empty_assistant_entry(entry: &ChatLine) -> bool {
    entry.role == Role::Assistant && entry.text.is_empty()
}

/// The text `entry` is drawn and measured as.
///
/// The assistant subset is applied here and only here, so the renderer
/// and the row counter cannot disagree about it. The markers an
/// interpreted line loses are the same characters that made its raw form
/// wrap one row longer.
pub(crate) fn entry_display_text(entry: &ChatLine) -> String {
    match entry.role {
        Role::Assistant => crate::markdown::interpret(&entry.text).text,
        _ => entry.text.clone(),
    }
}

/// The rows each line occupies at `width`, counted now.
fn count_every_line(view: &SessionView, width: usize) -> Vec<u16> {
    view.lines()
        .iter()
        .map(|entry| entry_row_count(entry, width))
        .collect()
}

/// Cell columns one attached image spans: the transcript width
/// capped, so a wide window does not stretch a picture past
/// reading. The renderer sites the placement with this same
/// number — one function, so the counter and the paint cannot
/// disagree about an image's width either.
pub fn image_block_cols(area_width: u16) -> u16 {
    area_width.clamp(1, 72)
}

/// Rows one attached image's block occupies: the text row always,
/// plus spacers the picture covers when inline is on. The renderer
/// builds exactly this many rows, so the scroll math and the paint
/// cannot disagree about an image's height.
pub fn image_block_rows(
    width_px: Option<u32>,
    height_px: Option<u32>,
    inline: bool,
    area_width: u16,
) -> u16 {
    if !inline {
        return 1;
    }
    let spacers = match (width_px, height_px) {
        (Some(width), Some(height)) if width > 0 && height > 0 => {
            // Rows by aspect over the 1:2 cell every terminal
            // approximates. Clamped: a block taller than the
            // window could never draw whole, and blocks draw whole
            // or not at all.
            let cols = u64::from(image_block_cols(area_width));
            let rows = cols * u64::from(height) / u64::from(width) / 2;
            rows.clamp(2, 10) as u16
        }
        // Unknown dimensions reserve a modest block rather than
        // guessing the picture's shape.
        _ => 6,
    };
    1 + spacers
}

/// Every attached image's rows at this width: what the scroll math
/// adds beside the transcript lines. Images are few and the count
/// is arithmetic, so this stays outside the row-count cache.
pub fn image_rows_total(view: &SessionView, width: u16) -> u16 {
    let inline = view.inline_images();
    view.images()
        .iter()
        .map(|image| image_block_rows(image.width, image.height, inline, width))
        .fold(0u16, |total, rows| total.saturating_add(rows))
}

/// Every row the transcript occupies at `width` columns, counted now.
///
/// This is the whole-transcript cost, and it is what the cache exists to
/// avoid: every line is wrapped, and every assistant line is run through
/// the markdown subset first. On a session of tens of thousands of lines
/// that is the frame's dominant work, and it is repeated for a frame
/// that draws the newest two dozen rows.
pub fn count_transcript_rows(view: &SessionView, width: u16) -> u16 {
    let lines = saturating_total(&count_every_line(view, usize::from(width)));
    start_card_rows(view, width)
        .saturating_add(lines)
        .saturating_add(image_rows_total(view, width))
        .max(1)
}

/// The start card's rows, if the session opened with one.
///
/// The card is the oldest content of the frame, so its rows are part
/// of what the transcript reaches back to: a scroll bound that forgot
/// them would let the operator scroll past the end of the history.
fn start_card_rows(view: &SessionView, width: u16) -> u16 {
    view.start()
        .map_or(0, |block| crate::start::card_height(block, width))
}

/// Rows summed without overflowing. A transcript longer than a frame
/// cannot scroll further in any case, and an offset is a `u16`; `.max(1)`
/// so an empty transcript is still one row rather than no rows at all.
fn saturating_total(rows: &[u16]) -> u16 {
    rows.iter()
        .fold(0u16, |total, rows| total.saturating_add(*rows))
}

/// [`count_transcript_rows`], remembered per width until the transcript
/// changes.
///
/// Width-keyed because the count is the only input, and remembered
/// because the transcript changes on every streamed chunk while the
/// terminal's width does not.
///
/// Only the tail is re-counted. A stream of chunks appends to the last
/// line, so the lowest changed line names one line and the counts for
/// everything before it survive — a cache that dropped to zero on each
/// chunk would re-wrap the whole history once per chunk, which is the
/// cost this exists to remove.
///
/// The watermark comes from **this width's own** cache entry, not from
/// the view. Re-counting one width absorbs only that width's pending
/// changes, so a shared watermark would let whichever width revalidates
/// first erase the record for every other: the next width would read
/// "nothing has changed", keep its stale prefix, and re-stamp it as
/// fresh. The session would then carry a scroll bound computed from
/// counts that stopped describing it, growing more wrong with every
/// chunk — the defect `the_counts_of_every_width_survive_each_other`
/// pins.
pub fn transcript_rows(view: &mut SessionView, width: u16) -> u16 {
    let card = start_card_rows(view, width);
    if let Some(total) = view.row_counts().total(width) {
        return total
            .saturating_add(card)
            .saturating_add(image_rows_total(view, width))
            .max(1);
    }
    let lines = view.lines().len();
    // The counts are moved out rather than read in place: the view
    // cannot lend its counts and its transcript at the same time, and
    // filling the tail needs both.
    let (valid, mut rows, pending) = view
        .row_counts_mut()
        .take(width)
        .map_or((0, Vec::new(), 0), |(valid, rows, pending)| {
            (valid, rows, pending)
        });
    // Good as far as the entry knew, and no further than what has since
    // changed: below either boundary the counts are stale.
    rows.truncate(valid.min(lines).min(pending));
    let width = usize::from(width);
    rows.reserve(lines.saturating_sub(rows.len()));
    for index in rows.len()..lines {
        rows.push(entry_row_count(&view.lines()[index], width));
    }
    let total = saturating_total(&rows);
    view.row_counts_mut().set(width as u16, rows, lines);
    total
        .saturating_add(card)
        .saturating_add(image_rows_total(view, width as u16))
        .max(1)
}
/// The rows at `width`, from the cache when it is fresh and counted when
/// it is not, without taking a mutable borrow.
///
/// The renderer reads the count to clamp a scroll offset, and a clamp
/// that needs `&mut` would force every drawing frame to take one. A
/// stale cache is counted on the spot instead of written back, so a frame
/// that draws without fitting first — which is what the buffer fixtures
/// do — is still correct, only not faster.
pub(crate) fn transcript_rows_readonly(view: &SessionView, width: u16) -> u16 {
    match view.row_counts().total(width) {
        Some(total) => total
            .saturating_add(start_card_rows(view, width))
            .saturating_add(image_rows_total(view, width))
            .max(1),
        None => count_transcript_rows(view, width),
    }
}

/// The geometry of one frame, told to the view in the same call.
///
/// The view answers navigation keys with a scroll offset and needs two
/// numbers to make that offset mean anything: how tall the transcript
/// region is, because that is what a page is, and how many rows the
/// history reaches back above it. Both come from here — the regions from
/// [`regions`], the rows from [`transcript_rows`] with the same wrap
/// engine the renderer draws with — so a surface cannot set one and guess
/// the other, and a caller never re-derives either by hand.
///
/// Pure geometry: nothing is drawn and nothing is read. It costs one
/// count of the transcript's rows the first time it is asked at a width,
/// and a lookup after that; the renderer asks for the same number for
/// its own clamp and reads the same cache, so a frame pays for the count
/// once and a frame that does not change the transcript pays for
/// nothing.
pub fn fit_scroll(view: &mut SessionView, area: Rect) -> Regions {
    let regions = regions(area, view);
    view.set_viewport_height(regions.transcript.height);
    view.set_viewport_width(regions.transcript.width);
    let height = regions.transcript.height;
    let width = regions.transcript.width;
    let total = transcript_rows(view, width);
    view.set_max_scroll(total.saturating_sub(height));
    regions
}

/// The body height of an overlay panel drawn in a region `height` rows tall.
///
/// An overlay draws a border, so its body is two rows shorter than the
/// region it covers.
///
/// This exists because two things need the number and must agree on it:
/// the driver, which bounds a scrolling overlay's offset, and the panel,
/// which draws the rows. When they disagree by the two border rows the
/// bound is computed against a taller window than the one being filled,
/// and the last page of a long list is unreachable — the overlay scrolls
/// as far as the driver allows and stops two rows short of its own end.
///
/// One function rather than the rule written twice, which is the same
/// lesson the transcript's row count taught.
pub const fn overlay_body_height(height: u16) -> u16 {
    height.saturating_sub(2)
}

/// Splits the full-width frame into the regions the surface draws: the status
/// strip first when a snapshot is published, then the completion list
/// when one is open, then input, then the permission hint, then the
/// banner, then the tool strip, and the transcript takes what is left
/// over.
///
/// The heights are decided in the contract's priority order — strip,
/// composer, queue, approval, banner, tool strip, transcript
/// —
/// and then placed in the order the frame stacks them. The two orders
/// are not the same, and the difference is the completion list: it
/// sits directly below the composer, the way the reference
/// implementation's editor draws its own list after its bottom border,
/// but it wins its rows last. Under pressure the transcript is what
/// gives way — never the actionable words, and never the composer the
/// list is a list for.
pub fn regions(area: Rect, view: &SessionView) -> Regions {
    // Bottom-up: the composer is the last thing on screen and the
    // transcript the first, so the cursor is where the operator's hand
    // already is.
    let mut remaining = area.height;

    // The status strip is the bottom-most row and only exists while a
    // snapshot is published: popping it first keeps the composer
    // anchored in the same place whether the strip is there or not,
    // and a quiet view keeps every row for the transcript. The strip
    // takes a second row for its state line only when the state has a
    // fact to say — an empty state line must not cost the transcript a
    // row.
    let status_rows = u16::from(u8::from(view.status().is_some()))
        + u16::from(u8::from(
            view.status().is_some_and(|status| !status.state.is_empty()),
        ));
    let status_height = status_rows.min(remaining);
    remaining -= status_height;

    // Input grows with a wrapped draft; it is never truncated while the
    // transcript still has rows to yield.
    let inner = usize::from(area.width.saturating_sub(2)).max(1);
    let wanted = wrapped_rows(view.input(), inner)
        .saturating_add(2)
        .max(INPUT_MIN_ROWS);
    let input_height = wanted.min(remaining);
    remaining -= input_height;

    // The run's live state costs no row: it lives in the composer's
    // top border, where it moves without taking a row from the
    // transcript.

    // The operator's own messages waiting for the turn take one row
    // directly above the composer: a queue the operator
    // cannot see is a queue they cannot trust, and this one is theirs —
    // the chord takes it back.
    let queued_height = u16::from(u8::from(!view.queued().is_empty())).min(remaining);
    remaining -= queued_height;

    // The approval question takes the rows it needs: a question cut off
    // before its risk marker says the opposite of what it means, and
    // the detail is the part that may be long. The region's height is
    // the same wrap the renderer draws with, so the rows the operator
    // reads are the rows that were counted for.
    let prompt_text = view
        .question()
        .map(|question| question.ask())
        .or_else(|| view.permission().map(|prompt| prompt.ask()));
    let permission_height = match prompt_text {
        Some(text) => {
            let rows = wrapped_rows(&text, usize::from(area.width));
            rows.min(remaining)
        }
        None => 0,
    };
    remaining -= permission_height;

    let banner_height = u16::from(u8::from(view.banner().is_some())).min(remaining);
    remaining -= banner_height;

    // Keep recent tool activity above the composer. While the
    // start hero is up the session is at rest: the restored last turn's
    // settled calls are history, not live activity, so they must not
    // stack lines above the composer. The strip returns once the hero
    // dismisses and a run is live.
    let tool_rows = if view.hero() && view.scroll_offset() == 0 {
        0
    } else {
        view.tools().len().min(3) as u16
    };
    let tools_height = tool_rows.min(remaining);
    remaining -= tools_height;

    // What is left is the transcript's share, and the completion list
    // takes its rows out of that share. The list is the one region
    // that comes and goes with the operator's typing, so it is the
    // first thing to go when the frame is small — and the only thing
    // that may take a row from the conversation.
    let completion_space = if area.height < 20 {
        remaining.saturating_sub(4)
    } else {
        remaining
    };
    let completion_height = completion_list_height(view).min(completion_space);
    // A bordered list with no visible choice would just obscure the draft.
    let completion_height = if completion_height >= 3 {
        completion_height
    } else {
        0
    };
    remaining -= completion_height;

    // Now place, bottom-up, in the order the frame stacks them.
    let mut row = area.y + area.height;

    row -= status_height;
    let status = Rect {
        x: area.x,
        y: row,
        width: area.width,
        height: status_height,
    };

    row -= completion_height;
    let completion = Rect {
        x: area.x,
        y: row,
        width: area.width,
        height: completion_height,
    };

    row -= input_height;
    let input = Rect {
        x: area.x,
        y: row,
        width: area.width,
        height: input_height,
    };

    // The operator's own messages waiting for the turn take the row
    // directly above the composer: they are the operator's words waiting
    // for their own turn, and the operator's eye is at the composer.
    row -= queued_height;
    let queued = Rect {
        x: area.x,
        y: row,
        width: area.width,
        height: queued_height,
    };

    row -= permission_height;
    let permission = Rect {
        x: area.x,
        y: row,
        width: area.width,
        height: permission_height,
    };

    row -= banner_height;
    let banner = Rect {
        x: area.x,
        y: row,
        width: area.width,
        height: banner_height,
    };

    row -= tools_height;
    let tools = Rect {
        x: area.x,
        y: row,
        width: area.width,
        height: tools_height,
    };

    let transcript = Rect {
        x: area.x,
        y: area.y,
        width: area.width,
        height: remaining,
    };

    Regions {
        transcript,
        tools,
        permission,
        banner,
        queued,
        input,
        completion,
        status,
    }
}

/// Whether two rectangles have a cell in common.
///
/// A zero-height or zero-width rectangle has no cells at all, so it
/// cannot overlap anything — which is what lets a degenerate frame carry
/// regions that are present but invisible.
///
/// One predicate for the whole crate: the geometry suite and the drawing
/// suite both ask this question, and two copies of the answer would
/// eventually disagree about the degenerate case, which is exactly where a
/// disagreement would be invisible.
#[cfg(test)]
pub(crate) fn shares_a_cell(one: Rect, other: Rect) -> bool {
    if one.width == 0 || one.height == 0 || other.width == 0 || other.height == 0 {
        return false;
    }
    let columns = one.x < other.x + other.width && other.x < one.x + one.width;
    let rows = one.y < other.y + other.height && other.y < one.y + one.height;
    columns && rows
}

#[cfg(test)]
mod tests {
    use super::*;
    use frontend::view::{
        ActivityPhase, CompletionCandidate, StatusSnapshot, StripState, ToolStatus,
    };

    fn area(height: u16) -> Rect {
        Rect {
            x: 0,
            y: 0,
            width: 80,
            height,
        }
    }

    fn view_with_everything() -> SessionView {
        let mut view = SessionView::new();
        view.push_user("hello");
        view.begin_assistant();
        view.append_chunk("hi");
        view.set_tool("bash", ToolStatus::Running);
        view.show_error("tool execution failed");
        view.show_permission("shell", "rm -rf /tmp/x", true, true);
        view
    }

    /// Every region in play at once, the completion list open among
    /// them — the only view in which the list's own rows exist.
    fn view_with_everything_and_a_list() -> SessionView {
        let mut view = view_with_everything();
        view.insert_char('/');
        view.set_completion_candidates(vec![
            CompletionCandidate::new("/model", "switch the live model"),
            CompletionCandidate::new("/models", "list the cached catalogs"),
        ]);
        view
    }

    #[test]
    fn a_quiet_view_gives_the_transcript_everything_but_the_input() {
        let view = SessionView::new();
        let regions = regions(area(24), &view);
        assert_eq!(regions.input.height, INPUT_MIN_ROWS);
        assert_eq!(
            regions.transcript.height, 21,
            "the transcript is the flex region"
        );
        assert_eq!(regions.banner.height, 0, "no banner, no row");
        assert_eq!(regions.permission.height, 0, "no approval, no row");
        assert_eq!(regions.tools.height, 0, "no tool calls, no strip");
        assert_eq!(regions.rows(), 24, "and nothing overlaps or is lost");
    }

    #[test]
    fn every_region_gets_its_row_when_the_view_has_all_of_them() {
        let mut view = view_with_everything();
        view.set_queued(vec!["and now the integration tests".to_string()]);
        let regions = regions(area(24), &view);
        assert_eq!(regions.tools.height, 1);
        assert_eq!(regions.permission.height, 1);
        assert_eq!(regions.banner.height, 1);
        assert_eq!(regions.queued.height, 1);
        assert_eq!(regions.input.height, INPUT_MIN_ROWS);
        assert_eq!(regions.rows(), 24);
        // Bottom-up: input last on screen, transcript first. The queue
        // is directly above the composer.
        assert_eq!(regions.input.y, 21);
        assert_eq!(regions.queued.y, 20);
        assert_eq!(regions.permission.y, 19);
        assert_eq!(regions.banner.y, 18);
        assert_eq!(regions.tools.y, 17);
        assert_eq!(regions.transcript.y, 0);
    }

    /// The operator's queued messages take one row directly above the
    /// composer — and nothing at all when the queue is empty.
    ///
    /// The row is the queue: a queue the operator cannot see is a queue
    /// they cannot trust. It comes out of the transcript's share, like
    /// every other row the frame takes, and the composer keeps its
    /// place.
    #[test]
    fn the_queued_row_sits_directly_above_the_composer() {
        let mut view = SessionView::new();
        let quiet = regions(area(24), &view);
        assert_eq!(quiet.queued.height, 0, "an empty queue is no row");

        view.set_queued(vec!["and now the integration tests".to_string()]);
        let busy = regions(area(24), &view);
        assert_eq!(busy.queued.height, 1, "a waiting message takes one row");
        assert_eq!(
            busy.queued.y,
            busy.input.y - 1,
            "the row is directly above the composer"
        );
        assert_eq!(
            busy.transcript.height,
            quiet.transcript.height - 1,
            "the row comes out of the transcript's share"
        );
        assert_eq!(busy.rows(), 24, "and nothing overlaps or is lost");

        // With a live state on screen the queue is still directly
        // above the composer, and the live state costs no row: it
        // lives in the composer's top border.
        view.set_activity(ActivityPhase::Running, Some("bash/run".to_string()));
        let running = regions(area(24), &view);
        assert_eq!(
            running.queued.y,
            running.input.y - 1,
            "the queue is still directly above the composer"
        );
        assert_eq!(
            running.transcript.height, busy.transcript.height,
            "the live state takes no row from the transcript"
        );
        assert_eq!(running.rows(), 24, "and still nothing overlaps or is lost");
    }

    /// The strip takes a second row for its state line — and only
    /// when the state has a fact to say. An empty state line must not
    /// cost the transcript a row.
    #[test]
    fn the_strip_takes_a_second_row_only_for_a_state_that_says_something() {
        let mut view = SessionView::new();
        view.set_status(StatusSnapshot {
            provider: "openai".into(),
            model: "gpt-4o".into(),
            ..StatusSnapshot::default()
        });
        let quiet = regions(area(24), &view);
        assert_eq!(
            quiet.status.height, 1,
            "a snapshot with no state is still one row"
        );
        assert_eq!(quiet.transcript.height, 20);

        view.set_status(StatusSnapshot {
            provider: "openai".into(),
            model: "gpt-4o".into(),
            state: StripState {
                folder: "~/Dev/wisp".into(),
                ..StripState::default()
            },
            ..StatusSnapshot::default()
        });
        let loud = regions(area(24), &view);
        assert_eq!(
            loud.status.height, 2,
            "a state with a fact takes the strip's second row"
        );
        assert_eq!(loud.status.y, 22, "the strip is still the bottom two rows");
        assert_eq!(
            loud.transcript.height, 19,
            "the transcript gives up the row the state line took"
        );
        assert_eq!(loud.rows(), 24, "and nothing overlaps or is lost");
    }

    #[test]
    fn a_tall_draft_grows_the_input_and_takes_from_the_transcript() {
        let mut view = SessionView::new();
        view.insert_char('x');
        let draft =
            "a long draft that will not fit on one row of an eighty column window and has to wrap";
        for character in draft.chars() {
            view.insert_char(character);
        }
        let regions = regions(area(24), &view);
        assert!(
            regions.input.height > INPUT_MIN_ROWS,
            "the input grows with its draft: {:?}",
            regions.input
        );
        assert!(
            regions.input.height <= 24,
            "and is clamped to the window: {:?}",
            regions.input
        );
        assert_eq!(regions.rows(), 24, "the transcript made room");
    }

    #[test]
    fn under_pressure_the_transcript_gives_way_never_the_actionable_words() {
        // Five rows, a tool strip, a banner and an approval prompt all
        // asking for space at once.
        let regions = regions(area(5), &view_with_everything());
        assert_eq!(regions.input.height, INPUT_MIN_ROWS, "input keeps its rows");
        assert_eq!(regions.rows(), 5, "the frame is accounted for");
        assert_eq!(
            regions.transcript.height, 0,
            "the transcript is what yields when everything does not fit"
        );
    }

    #[test]
    fn degenerate_areas_never_panic_or_oversubscribe() {
        for height in 0..=4u16 {
            for width in [0u16, 1, 2, 79, 80, 200] {
                let region = Rect {
                    x: 0,
                    y: 0,
                    width,
                    height,
                };
                let regions = regions(region, &view_with_everything());
                assert_eq!(
                    regions.rows(),
                    height,
                    "every row is claimed exactly once at {width}x{height}"
                );
                for rect in [
                    regions.transcript,
                    regions.tools,
                    regions.permission,
                    regions.banner,
                    regions.input,
                ] {
                    assert_eq!(rect.x, 0);
                    assert_eq!(rect.width, width);
                    assert!(rect.height <= height);
                }
            }
        }
    }

    /// No two regions share a cell, at any size.
    ///
    /// The row total already says the frame is accounted for, and that
    /// is not the same claim: two one-row regions drawn on the *same*
    /// row still sum to the frame's height, and the row they both claim
    /// is a row neither of the others has. Regions are stacked bottom-up
    /// from a moving row, so this is an invariant of the layout and not
    /// an accident — and it has to be said, because "accounted for" and
    /// "disjoint" are different properties and only one of them is
    /// implied by the other.
    #[test]
    fn no_two_regions_share_a_cell_at_any_size() {
        let view = view_with_everything_and_a_list();
        for height in 0..=8u16 {
            for width in [0u16, 1, 2, 3, 79, 80, 200] {
                // A non-zero origin too: a layout that computed rows
                // relative to the origin instead of the area would sum
                // correctly here and draw off the frame.
                for x in [0u16, 4] {
                    for y in [0u16, 2] {
                        let area = Rect {
                            x,
                            y,
                            width,
                            height,
                        };
                        let found = regions(area, &view);
                        let all = [
                            ("transcript", found.transcript),
                            ("tools", found.tools),
                            ("permission", found.permission),
                            ("banner", found.banner),
                            ("input", found.input),
                            ("completion", found.completion),
                            ("status", found.status),
                        ];
                        for (name, rect) in &all {
                            assert!(
                                rect.x >= area.x
                                    && rect.y >= area.y
                                    && rect.x + rect.width <= area.x + area.width
                                    && rect.y + rect.height <= area.y + area.height,
                                "{name} {rect:?} leaves the frame {area:?} at {x},{y} {width}x{height}"
                            );
                        }
                        for (index, (name, rect)) in all.iter().enumerate() {
                            for (other_name, other) in &all[index + 1..] {
                                assert!(
                                    !shares_a_cell(*rect, *other),
                                    "{name} {rect:?} and {other_name} {other:?} share a cell \
                                     at {x},{y} {width}x{height}"
                                );
                            }
                        }
                    }
                }
            }
        }
    }

    /// The completion list takes its rows out of the transcript and
    /// never out of the words above it.
    ///
    /// The list used to be drawn over the transcript's last rows, so the
    /// lines the operator was reading disappeared exactly when they
    /// were worth reading. It has rows of its own now, directly below
    /// the composer, and the transcript shrinks to make room — while
    /// the composer, the live state, the approval question, the banner
    /// and the tool strip keep theirs.
    #[test]
    fn the_completion_list_takes_its_rows_from_the_transcript() {
        let mut view = view_with_everything();
        let without = regions(area(24), &view);
        view.insert_char('/');
        view.set_completion_candidates(vec![
            CompletionCandidate::new("/model", "switch the live model"),
            CompletionCandidate::new("/models", "list the cached catalogs"),
        ]);
        let with = regions(area(24), &view);
        assert_eq!(
            with.completion.height, 4,
            "two candidates and the list's two border rows"
        );
        assert_eq!(
            with.transcript.height + with.completion.height,
            without.transcript.height,
            "the transcript gave exactly the rows the list took"
        );
        assert_eq!(
            with.input.y + with.input.height,
            with.completion.y,
            "the list sits directly below the composer"
        );
        assert_eq!(
            with.input.height, without.input.height,
            "the composer keeps its rows"
        );
        assert_eq!(
            with.permission.height, without.permission.height,
            "and the approval question"
        );
        assert_eq!(with.banner.height, without.banner.height, "and the banner");
        assert_eq!(
            with.tools.height, without.tools.height,
            "and the tool strip"
        );
        assert_eq!(with.rows(), 24, "and nothing overlaps or is lost");
    }

    /// The completion list's height is the operator's setting.
    ///
    /// A list longer than the screen is a list nobody reads, and a
    /// list that promises more rows than the surface can draw is a
    /// list that covers the transcript. So the setting is clamped, and
    /// the clamp is the surface's last word.
    #[test]
    fn the_completion_list_height_follows_the_setting() {
        let mut view = view_with_everything();
        view.insert_char('/');
        view.set_completion_candidates(
            (0..12)
                .map(|index| CompletionCandidate::new(format!("/c{index}"), "a candidate"))
                .collect(),
        );
        assert_eq!(
            regions(area(24), &view).completion.height,
            10,
            "the default height: eight rows and the list's two border rows"
        );
        view.set_completion_rows(4);
        assert_eq!(
            regions(area(24), &view).completion.height,
            6,
            "four rows and the list's two border rows"
        );
        view.set_completion_rows(20);
        assert_eq!(
            regions(area(24), &view).completion.height,
            14,
            "twelve candidates, twelve rows, and the two border rows"
        );
        view.set_completion_rows(100);
        assert_eq!(
            regions(area(24), &view).completion.height,
            14,
            "a height past the clamp is clamped, not drawn"
        );
        view.set_completion_rows(1);
        assert_eq!(
            regions(area(24), &view).completion.height,
            5,
            "a height under the clamp is clamped too: three rows and two borders"
        );
    }

    /// A closed list costs the transcript nothing.
    #[test]
    fn a_closed_completion_list_takes_no_rows() {
        let mut view = view_with_everything();
        let without = regions(area(24), &view);
        view.insert_char('/');
        let with = regions(area(24), &view);
        assert_eq!(with.completion.height, 0, "no candidates, no list");
        assert_eq!(
            with.transcript.height, without.transcript.height,
            "and the transcript keeps every row"
        );
    }

    /// The transcript's scroll bound follows the list.
    ///
    /// The window is shorter while the list is open, so the history
    /// reaches back further for the same conversation — the bound is
    /// measured against the rows the transcript actually has, and the
    /// list's rows are not the transcript's rows.
    #[test]
    fn the_scroll_bound_follows_the_list() {
        // A conversation longer than the window, or the bound is zero
        // either way and the assertion would pass for the wrong
        // reason.
        let mut view = SessionView::new();
        for turn in 0..40 {
            view.push_user(&format!("question {turn}"));
            view.begin_assistant();
            view.append_chunk(&format!("answer {turn}"));
        }
        let without = fit_scroll(&mut view, area(24));
        let bound_without = view.max_scroll();
        assert!(
            bound_without > 0,
            "the history reaches back at all: {bound_without}"
        );
        view.insert_char('/');
        view.set_completion_candidates(vec![
            CompletionCandidate::new("/model", "switch the live model"),
            CompletionCandidate::new("/models", "list the cached catalogs"),
        ]);
        let with = fit_scroll(&mut view, area(24));
        assert!(
            with.transcript.height < without.transcript.height,
            "the window is shorter while the list is open"
        );
        assert!(
            view.max_scroll() > bound_without,
            "and the history reaches further back for it: {} against {}",
            view.max_scroll(),
            bound_without
        );
    }

    /// The input and the banner keep their rows; the transcript is what
    /// gives way.
    ///
    /// The contract states the priority order — input > permission >
    /// banner > tools > transcript — and "under pressure the transcript
    /// is what gives way, never the actionable words". That is a claim
    /// about *which* region shrinks, so it needs a test that squeezes the
    /// frame until something has to go and checks that it was the
    /// transcript. Asserting the input's minimum height alone would pass
    /// a layout that took the banner's row to buy it.
    #[test]
    fn the_input_and_the_banner_keep_their_rows_under_pressure() {
        let mut view = view_with_everything();
        // A draft long enough to want more rows than the minimum, so the
        // input and the banner are genuinely competing for the frame.
        for character in "word ".repeat(40).chars() {
            view.insert_char(character);
        }
        // The rows the composer asks for at this width, written out
        // rather than recomputed from the wrap engine the layout itself
        // calls: `"word "` forty times is 200 characters and fifteen
        // words fit in each of 78 columns, so it is three rows — plus its
        // border, and never fewer than the legible minimum. An
        // expectation taken from `wrapped_rows` would move with the code
        // it is checking.
        let wanted_input = 5u16;
        assert_eq!(
            wrapped_rows(view.input(), 78),
            3,
            "the fixture is 200 characters of \"word \": three rows at 78 columns"
        );
        assert!(
            wanted_input > INPUT_MIN_ROWS,
            "the fixture's draft is meant to wrap, so the input wants more than the \
             minimum: {wanted_input} rows"
        );
        // The rows the draft asks for at each named width, stated out.
        //
        // The draft is `"word "` forty times: five columns per word, so a
        // row holds `inner / 5` words and the draft needs
        // `ceil(40 / words_per_row)` rows — plus the border, and never
        // fewer than the legible minimum. Taking this from `wrapped_rows`
        // instead would move with the engine it is checking: a break in
        // the wrap engine would change both sides of the comparison.
        fn wants_at(width: u16) -> u16 {
            let inner = usize::from(width.saturating_sub(2)).max(1);
            let per_row = inner / 5;
            let rows = if per_row == 0 {
                40
            } else {
                40usize.div_ceil(per_row)
            };
            u16::try_from(rows.saturating_add(2).max(usize::from(INPUT_MIN_ROWS)))
                .expect("a small window")
        }
        assert_eq!(
            wants_at(80),
            5,
            "three rows of the draft at 78 columns, plus its border"
        );
        assert_eq!(wants_at(200), 4, "two rows at 198 columns, plus its border");

        let tool_rows = u16::try_from(view.tools().len()).expect("a small tool count");
        // Everything except the transcript, at the widest window.
        let wanted = wanted_input + 1 + 1 + tool_rows;

        for height in 0..=12u16 {
            let area = Rect {
                x: 0,
                y: 0,
                width: 80,
                height,
            };
            let found = regions(area, &view);
            assert_eq!(
                found.input.height,
                wanted_input.min(height),
                "the input keeps its rows at height {height}"
            );
            if height > wanted_input {
                // The approval takes the rows its question needs: a
                // question cut off before its risk marker says the
                // opposite of what it means.
                let asked = wrapped_rows(&view.permission().expect("a prompt").ask(), 80);
                assert_eq!(
                    found.permission.height,
                    asked.min(height - wanted_input),
                    "the approval keeps its rows at {height}"
                );
                assert!(
                    found.permission.height >= 1,
                    "the approval keeps at least one row at {height}"
                );
            }
            if height >= wanted_input + 2 {
                assert_eq!(
                    found.banner.height, 1,
                    "the banner keeps its row at {height}"
                );
            }
            if height >= wanted_input + 2 + tool_rows {
                assert_eq!(
                    found.tools.height, tool_rows,
                    "every tool row is kept at {height}"
                );
            }
            if height >= wanted {
                assert_eq!(
                    found.transcript.height,
                    height - wanted,
                    "the transcript takes exactly what is left at {height}"
                );
            } else {
                assert_eq!(
                    found.transcript.height, 0,
                    "the transcript is the region that gives way, at {height}"
                );
            }
        }

        // And the same at every named window, where the draft wraps
        // differently because the width is different.
        for &(width, height) in NAMED_TERMINAL_SIZES {
            let area = Rect {
                x: 0,
                y: 0,
                width,
                height,
            };
            let found = regions(area, &view);
            // The rows the draft needs at *this* width — a narrower
            // window wraps it onto more rows, so the input asks for more.
            assert_eq!(
                found.input.height,
                wants_at(width).min(height),
                "the input gets the rows it asks for at {width}x{height}: {found:?}"
            );

            // The whole priority order, at this width too: whatever the
            // input takes, the approval and the banner keep their row
            // next, the tool rows after them, and the transcript is
            // whatever is left. Priority asserted only at width 80 is a
            // claim about one window.
            // The approval is served right after the input, and it
            // takes the rows its question needs: one row when the
            // question fits, more when it does not.
            let asked = wrapped_rows(
                &view.permission().expect("a prompt").ask(),
                usize::from(width),
            );
            let room = height.saturating_sub(found.input.height);
            assert_eq!(
                found.permission.height,
                asked.min(room),
                "the approval is served right after the input at {width}x{height}"
            );
            let after_input = found.input.height + found.permission.height;
            assert_eq!(
                found.banner.height,
                u16::from(u8::from(after_input < height)),
                "the banner right after that at {width}x{height}"
            );
            let after_banner = after_input + found.banner.height;
            assert_eq!(
                found.tools.height,
                tool_rows.min(height.saturating_sub(after_banner)),
                "then the tool rows at {width}x{height}"
            );
            assert_eq!(
                found.transcript.height,
                height
                    - found.input.height
                    - found.permission.height
                    - found.banner.height
                    - found.tools.height,
                "and the transcript takes exactly what is left at {width}x{height}"
            );
        }
    }

    #[test]
    fn display_width_is_columns_not_bytes_or_chars() {
        assert_eq!(display_width("abc"), 3);
        assert_eq!(
            display_width("e\u{301}"),
            1,
            "a combining mark is zero-width"
        );
        assert_eq!(display_width("\u{754c}"), 2, "a wide character is two");
        assert_eq!(display_width(""), 0);
    }

    #[test]
    fn wrapping_counts_rows_the_way_the_renderer_will_draw_them() {
        assert_eq!(wrapped_rows("", 80), 1, "an empty draft still has a row");
        assert_eq!(wrapped_rows("short", 80), 1);
        assert_eq!(wrapped_rows("aaa bbb ccc", 7), 2, "one word must wrap");
        assert_eq!(wrapped_rows("aaa\nbbb", 80), 2, "newlines split");
        // A word wider than the window is broken rather than clipped.
        assert_eq!(wrapped_rows("abcdefgh", 4), 2);
        // Wide characters are counted in columns.
        assert_eq!(wrapped_rows("\u{754c}\u{754c}\u{754c}", 4), 2);
        // A wide word too long for the window leaves its last row short
        // by a column — a two-column glyph cannot straddle the edge —
        // which pushes the word after it onto a row of its own. Counting
        // that remainder in arithmetic instead cost a row here.
        let wide = "\u{754c}".repeat(26);
        assert_eq!(
            wrapped_rows(&format!("{wide} {}", "a".repeat(25)), 39),
            3,
            "an odd width with wide text still counts every row drawn"
        );
        // A window narrower than one glyph: nothing can be broken off
        // the front, so the row overflows. Re-deriving the remainder
        // from the same word used to spin here forever and then panic on
        // the `u16` row count.
        assert_eq!(wrapped_rows(&"\u{754c}".repeat(4), 1), 1);
    }

    /// Counting a tagged first row counts it *narrower*, which is not a
    /// rounding of the same number.
    ///
    /// Anything drawn behind a role tag wraps row one against the tag's
    /// columns and every later row against the window. Counting those
    /// rows at the window width instead gave a line that fits a
    /// continuation row but not the tagged first row two rows instead of
    /// one — a clamp sized from that count reaches past the history it
    /// measured, and the transcript's top scrolls to nothing.
    /// A caret lands where the operator's hand is, in columns and not
    /// in bytes or characters.
    ///
    /// The column is *display* width: a two-column glyph advances it by
    /// two and a combining mark by none. Counting `chars()` puts the
    /// caret inside a wide glyph — half a character past the edge of what
    /// is drawn — and counting bytes puts it further still.
    #[test]
    fn a_caret_lands_in_display_columns() {
        // ASCII: one column per character, exactly.
        assert_eq!(
            wrap_row_text_with_caret("hello", 20, 20, Some(3)),
            (vec!["hello".to_string()], Some((0, 3)))
        );
        assert_eq!(
            wrap_row_text_with_caret("hello", 20, 20, Some(5)),
            (vec!["hello".to_string()], Some((0, 5))),
            "a caret at the end of the text sits after the last character"
        );

        // Wide: each glyph is two columns, so the caret after three
        // characters is six columns along, not three.
        let wide = "\u{754c}\u{754c}\u{754c}";
        assert_eq!(
            wrap_row_text_with_caret(wide, 20, 20, Some(1)),
            (vec![wide.to_string()], Some((0, 2))),
            "a wide glyph is two columns"
        );

        // Combining: the mark adds no column, so the caret after the base
        // character and after the mark are the same place.
        let combining = "e\u{301}x";
        assert_eq!(display_width(combining), 2);
        assert_eq!(
            wrap_row_text_with_caret(combining, 20, 20, Some(1)),
            (vec![combining.to_string()], Some((0, 1))),
            "a combining mark is not a column"
        );
        assert_eq!(
            wrap_row_text_with_caret(combining, 20, 20, Some(2)),
            (vec![combining.to_string()], Some((0, 1))),
            "and the character after it is at the same column"
        );

        // Mixed: ASCII, wide, combining, ASCII — the case a byte index
        // gets wrong three times in four characters.
        let mixed = "a\u{754c}e\u{301}b";
        assert_eq!(display_width(mixed), 5);
        for (caret, column) in [(0, 0), (1, 1), (2, 3), (3, 4), (4, 4)] {
            assert_eq!(
                wrap_row_text_with_caret(mixed, 20, 20, Some(caret)).1,
                Some((0, column)),
                "char {caret} of {mixed:?} is at display column {column}"
            );
        }
    }

    /// Every caret index of a draft with words in it lands on the column
    /// of the character it is before.
    ///
    /// A caret is an *insertion* index: it names a character, and the
    /// block belongs on that character's cell. Deriving the column from
    /// the row's words rather than from its text got this wrong at every
    /// index that followed a word — the caret fell through to the next
    /// word's column and covered its first glyph, so `echo hi` at index 4
    /// and index 5 drew the identical cell and two different keystrokes
    /// looked like the same caret.
    #[test]
    fn a_caret_before_a_separator_lands_on_that_separator() {
        // The hand-computed columns of "echo hi" — one column per
        // character, because every one of them is one column wide.
        assert_eq!(
            (0..=7)
                .map(|caret| wrap_row_text_with_caret("echo hi", 20, 20, Some(caret)).1)
                .collect::<Vec<_>>(),
            vec![
                Some((0, 0)),
                Some((0, 1)),
                Some((0, 2)),
                Some((0, 3)),
                Some((0, 4)),
                Some((0, 5)),
                Some((0, 6)),
                Some((0, 7))
            ]
        );

        // The separator itself: index 4 of "echo hi" is the space, drawn
        // in column 4, and index 5 is the `h` in column 5.
        assert_eq!(
            wrap_row_text_with_caret("echo hi", 20, 20, Some(4)).1,
            Some((0, 4)),
            "the space is a cell the caret can be on"
        );

        // A wide glyph after a separator: index 1 of "a 界b" is the
        // space in column 1, and index 2 is the glyph in columns 2 and 3.
        assert_eq!(
            wrap_row_text_with_caret("a 界b", 20, 20, Some(1)).1,
            Some((0, 1))
        );
        assert_eq!(
            wrap_row_text_with_caret("a 界b", 20, 20, Some(2)).1,
            Some((0, 2))
        );
    }

    /// A row is the text that was typed, gaps and all.
    ///
    /// Rows used to be built by joining their words with a single space,
    /// which is a re-spelling of the draft: two typed spaces came out as
    /// one, and the width a row claimed was not the width it drew. A
    /// composer that quietly rewrites what was typed is a lie about the
    /// input, and the caret in such a row is measured on the rewrite.
    #[test]
    fn a_row_is_what_was_typed_and_nothing_else() {
        assert_eq!(
            wrap_row_text("a  b", 20, 20),
            vec!["a  b".to_string()],
            "a run of spaces is drawn as the run that was typed"
        );
        assert_eq!(
            wrap_row_text("a  b", 4, 4),
            vec!["a  b".to_string()],
            "and it fits at four columns, because it is four columns wide"
        );
        assert_eq!(
            wrap_row_text("a  b", 3, 3),
            vec!["a".to_string(), "b".to_string()],
            "at three columns the break consumes the gap, as a soft break does"
        );
        assert_eq!(display_width("a  b"), 4);
        assert_eq!(
            wrap_row_text("a\tb", 20, 20),
            vec!["a\tb".to_string()],
            "a tab is drawn as a tab"
        );

        // The caret measures the same text: each gap has its own column.
        for (caret, column) in [(0, 0), (1, 1), (2, 2), (3, 3), (4, 4)] {
            assert_eq!(
                wrap_row_text_with_caret("a  b", 20, 20, Some(caret)).1,
                Some((0, column)),
                "caret at char {caret} of \"a  b\" is column {column}"
            );
        }
    }

    /// The caret follows the text onto the next row at a break, and to
    /// the end of a row that a too-long word was broken across.
    #[test]
    fn a_caret_follows_the_rows_it_wraps_onto() {
        // "aa bb cc" at six columns: "aa bb" then "cc".
        assert_eq!(
            wrap_row_text_with_caret("aa bb cc", 6, 6, Some(0)).0,
            vec!["aa bb".to_string(), "cc".to_string()]
        );
        assert_eq!(
            wrap_row_text_with_caret("aa bb cc", 6, 6, Some(3)),
            (vec!["aa bb".to_string(), "cc".to_string()], Some((0, 3))),
            "immediately before the `b`, which is drawn in column 3"
        );
        assert_eq!(
            wrap_row_text_with_caret("aa bb cc", 6, 6, Some(5)),
            (vec!["aa bb".to_string(), "cc".to_string()], Some((1, 0))),
            "and in the gap the break consumed: no row draws that space, so\
             the caret is where the next character that *is* drawn starts"
        );
        assert_eq!(
            wrap_row_text_with_caret("aa bb cc", 6, 6, Some(6)).1,
            Some((1, 0)),
            "the first character of the second row"
        );
        assert_eq!(
            wrap_row_text_with_caret("aa bb cc", 6, 6, Some(8)).1,
            Some((1, 2)),
            "and the end of the text"
        );

        // A word longer than the window is broken by the engine; the
        // caret inside the piece that went to the next row is there, not
        // in the truncated first half.
        let long = "abcdefgh";
        assert_eq!(
            wrap_row_text_with_caret(long, 4, 4, Some(2)).1,
            Some((0, 2)),
            "inside the piece that stayed"
        );
        assert_eq!(
            wrap_row_text_with_caret(long, 4, 4, Some(6)).1,
            Some((1, 2)),
            "inside the piece that was carried over"
        );

        // An empty draft has a row, and the caret is at its start.
        assert_eq!(
            wrap_row_text_with_caret("", 20, 20, Some(0)),
            (vec![String::new()], Some((0, 0)))
        );

        // A *wrapped* row carrying a wide glyph: the second row's column
        // is measured from that row's own start, and the row's end is a
        // display width. Counting characters instead is a column short
        // for every wide glyph already behind the caret.
        let mixed = "aa \u{754c} bb";
        assert_eq!(
            wrap_row_text_with_caret(mixed, 6, 6, Some(5)).0,
            vec!["aa \u{754c}".to_string(), "bb".to_string()]
        );
        // chars: a(0) a(1) space(2) \u{754c}(3) space(4) b(5) b(6)
        // The space at char 4 is the one the break consumed, so the
        // caret there is the continuation row's start — the row that does
        // draw the character after it.
        for (caret, row, column) in [(3, 0, 3), (4, 1, 0), (5, 1, 0), (6, 1, 1), (7, 1, 2)] {
            assert_eq!(
                wrap_row_text_with_caret(mixed, 6, 6, Some(caret)).1,
                Some((row, column)),
                "caret at char {caret} of {mixed:?} is row {row}, column {column}"
            );
        }

        // A combining mark moves the caret not at all, on a wrapped row
        // either: chars a(0) a(1) sp(2) e(3) mark(4) sp(5) b(6) b(7),
        // and the space at char 5 is the break's gap.
        let combining = "aa e\u{301} bb";
        assert_eq!(
            wrap_row_text_with_caret(combining, 6, 6, Some(3)).1,
            Some((0, 3)),
            "the base character is drawn in column 3"
        );
        assert_eq!(
            wrap_row_text_with_caret(combining, 6, 6, Some(4)).1,
            Some((0, 4)),
            "and the mark after it is drawn in no column of its own"
        );
        assert_eq!(
            wrap_row_text_with_caret(combining, 6, 6, Some(5)).1,
            Some((1, 0)),
            "the space the break consumed is in no row"
        );
    }

    #[test]
    fn a_narrowed_first_row_is_counted_at_its_own_width() {
        for text in [
            "",
            "short",
            "a b c d e f g h i j k l",
            "one\ntwo two two\nthree three",
            &"x".repeat(40),
            &"\u{754c}".repeat(30),
        ] {
            for first_width in 1..=40usize {
                for width in 1..=40usize {
                    assert_eq!(
                        usize::from(wrapped_rows_at(text, first_width, width)),
                        wrap_row_text(text, first_width, width).len(),
                        "counted rows must equal drawn rows for {text:?} with \
                         a first row of {first_width} and a window of {width}"
                    );
                }
            }
        }
        // The disagreement this exists for, as numbers. A short first
        // line takes the tag, and every line after it is drawn at the
        // 40-column window — where 36 columns fits — so this text is
        // three drawn rows. Counted at 35 columns for every row it is
        // five, which is the two-row-per-line over-count that scrolled
        // the transcript's top to nothing.
        let text = format!("done\n{}\n{}", "x".repeat(36), "x".repeat(36));
        assert_eq!(wrap_row_text(&text, 35, 40).len(), 3);
        assert_eq!(usize::from(wrapped_rows_at(&text, 35, 40)), 3);
        assert_eq!(usize::from(wrapped_rows(&text, 35)), 5);
    }

    /// Where the break falls, asserted against an oracle that is not the
    /// engine: `count` glyphs of two columns each, split into rows of
    /// `width / 2` whole glyphs. A break that ignored the glyph width
    /// would still fill a row — just with twice the columns, and one
    /// row fewer than the glyphs need.
    #[test]
    fn an_oversized_wide_word_breaks_at_the_last_glyph_that_fits() {
        for count in 1..=24usize {
            let word = "\u{754c}".repeat(count);
            for width in 2..=40usize {
                let rows = wrap_row_text(&word, width, width);
                let per_row = width / 2;
                let expected = count.div_ceil(per_row);
                assert_eq!(
                    rows.len(),
                    expected,
                    "{count} glyphs at {width} columns: {rows:?}"
                );
                for (index, row) in rows.iter().enumerate() {
                    let glyphs = row.chars().count();
                    let want = if index + 1 == expected {
                        count - per_row * (expected - 1)
                    } else {
                        per_row
                    };
                    assert_eq!(
                        glyphs,
                        want,
                        "row {index} of {count} glyphs at {width} columns: \
                         {row:?} ({} columns)",
                        display_width(row)
                    );
                }
            }
        }
    }

    /// The sizes `scripts/resize-matrix.sh` walks, read out of the
    /// script's own array.
    ///
    /// The script's comment used to say the two lists are "kept in step
    /// with it by hand; a size added there belongs here too" — a promise
    /// nothing checked, and the lists had already drifted: the script
    /// carried eight of the twelve, and the four it left out were the
    /// degenerate ones the contract says the script survives. So the
    /// script's array is parsed here, the way the shell would read it,
    /// and a size that is added to one list and not the other fails this
    /// rather than the person who reads the doc.
    ///
    /// A script that stops carrying a `sizes=(…)` line this can read is
    /// not a pass: the fixture has to be held to whatever shape takes its
    /// place, or the two lists go on drifting apart silently.
    fn sizes_the_live_matrix_walks() -> Vec<String> {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../scripts/resize-matrix.sh"
        );
        let text = std::fs::read_to_string(path)
            .unwrap_or_else(|error| panic!("{} is readable: {error}", path));
        let line = text
            .lines()
            .find(|line| line.trim_start().starts_with("sizes=("))
            .unwrap_or_else(|| {
                panic!(
                    "{} carries no `sizes=(...)` line this fixture can read. If the \
                     script changed shape, hold the new shape here — a fixture that \
                     cannot see the list cannot hold it",
                    path
                )
            });
        let inside = line
            .trim_start()
            .trim_start_matches("sizes=(")
            .trim_end()
            .trim_end_matches(')');
        let sizes: Vec<String> = inside
            .split_whitespace()
            .map(|size| size.to_string())
            .collect();
        assert!(
            !sizes.is_empty(),
            "the script's size line is empty, so the live matrix walks nothing"
        );
        for size in &sizes {
            assert!(
                size.split_once('x').is_some_and(|(w, h)| {
                    !w.is_empty()
                        && !h.is_empty()
                        && w.chars().all(|c| c.is_ascii_digit())
                        && h.chars().all(|c| c.is_ascii_digit())
                }),
                "the script lists {size:?}, which is not a WxH size this fixture can \
                 compare with the Rust list; hold the new shape here rather than \
                 letting the comparison go quiet"
            );
        }
        sizes
    }

    #[test]
    fn the_live_resize_matrix_walks_every_named_size() {
        let named: Vec<String> = NAMED_TERMINAL_SIZES
            .iter()
            .map(|(width, height)| format!("{width}x{height}"))
            .collect();
        let live = sizes_the_live_matrix_walks();
        assert_eq!(
            live, named,
            "`scripts/resize-matrix.sh` and NAMED_TERMINAL_SIZES are one list, and \
             the contract doc says the script resizes a real terminal through the \
             named sizes. A size in one and not the other makes the doc a claim \
             nothing walks"
        );
    }
}
