//! Pure completion candidates and bounded prompt history for the
//! interactive prompt loop.
//!
//! No terminal handling lives here: the editor in `plain.rs` owns
//! input bytes, this module owns strings. Candidates are a pure
//! function of a [`CompletionContext`] snapshot plus the line and
//! cursor, so every source (commands, models, paths, sessions) is
//! unit-testable without a terminal. History is a bounded,
//! owner-only line file beside the credential store; it is never
//! journaled and never fed back to a provider.

use frontend::search::{fuzzy_match, transpositions, Match};
use std::path::PathBuf;

/// Cap on candidates handed to the editor for one Tab press. A
/// directory with thousands of entries must not turn one keystroke
/// into an unbounded allocation or a screen-filling list.
pub(crate) const MAX_CANDIDATES: usize = 64;

/// Directory entries inspected for one completion, before ranking.
const MAX_DIRECTORY_ENTRIES: usize = 8192;

/// How many candidate paths one Git ignore check covers. A picker
/// refresh in a large directory must stay one small number of Git
/// processes, not one process per offered file.
pub(crate) const IGNORE_BATCH_LIMIT: usize = 256;

/// How long one Git ignore batch may run before the picker treats the
/// paths as not ignored rather than freezing the keystroke.
const IGNORE_CHECK_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);

/// The longest token the completer will work on.
///
/// A completion target is a command, a path or an argument: none of
/// them is longer than a few hundred bytes, and a token that is
/// longer is a paste, not a word being typed. The cap is what keeps
/// the cost of a keystroke bounded: without it, matching a token
/// against every candidate costs the length of the draft, and a
/// draft of any size turns that into work per character that grows
/// with the draft.
pub(crate) const MAX_COMPLETION_TOKEN_BYTES: usize = 256;

/// The longest draft the completer will work on.
///
/// A prompt longer than this is a paste, and there is no word in a
/// paste worth completing. The cap is what keeps a keystroke's cost
/// bounded: the completer has to look at the line to know which
/// token the caret is in, and on a long line that look grows with the
/// line.
pub(crate) const MAX_COMPLETION_DRAFT_BYTES: usize = 4096;

/// History bounds. The entry cap and the byte cap both apply: the
/// byte cap is what a hostile or accidental paste hits first, the
/// entry cap is what normal use hits. A single line longer than
/// [`MAX_HISTORY_LINE_BYTES`] is not persisted at all.
pub(crate) const MAX_HISTORY_ENTRIES: usize = 500;
pub(crate) const MAX_HISTORY_BYTES: usize = 64 * 1024;
pub(crate) const MAX_HISTORY_LINE_BYTES: usize = 4096;

/// Env override for the history file location, mirroring
/// `WISP_CREDENTIALS_FILE` for the credential store.
pub(crate) const HISTORY_FILE_ENV: &str = "WISP_HISTORY_FILE";

/// The offset of the first whole line in `bytes` whose tail fits in
/// `limit` bytes.
///
/// The reader and the writer must agree on which end of the history
/// file is the one that gives way. The writer drops whole lines from
/// the front, so the newest entries are the ones it keeps; a reader
/// that cut at a byte offset instead kept the oldest ones and threw
/// the newest away, and the cut could land inside a multi-byte
/// character, which then went missing with no diagnostic.
fn whole_line_start(bytes: &[u8], limit: usize) -> usize {
    if bytes.len() <= limit {
        return 0;
    }
    let mut start = 0;
    while bytes.len() - start > limit {
        match bytes[start..].iter().position(|byte| *byte == b'\n') {
            Some(at) => start += at + 1,
            None => return bytes.len(),
        }
    }
    start
}

/// One thing the completer can offer: the text that replaces the
/// typed token, and one line about what it is.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct Candidate {
    /// The text that replaces the typed token.
    pub text: String,
    /// One line about what the candidate is.
    ///
    /// Not decoration. A popup that lists twenty providers with no
    /// word about them is a list the operator has to decode; "logged
    /// in" or "3 models" turns the same list into a decision, and
    /// the line costs one string per source.
    pub detail: String,
    /// The registry's compact argument hint, when the candidate is a
    /// command that takes one.
    ///
    /// Empty for every candidate that is not a command: a provider, a
    /// model, a path, a session. The hint belongs to the command and
    /// comes from the registry, so the list and the palette cannot
    /// disagree about what a command takes.
    pub argument_hint: String,
    /// Where the candidate came from, when that is not the default.
    ///
    /// Empty for the registry's own commands. A contributed command
    /// carries its scope, so a plugin's command is never mistaken for
    /// one of the built-ins.
    pub source: String,
}

impl Candidate {
    /// A candidate with nothing to say about itself.
    pub(crate) fn new(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            detail: String::new(),
            argument_hint: String::new(),
            source: String::new(),
        }
    }

    /// A candidate that says what it is.
    pub(crate) fn described(text: impl Into<String>, detail: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            detail: detail.into(),
            argument_hint: String::new(),
            source: String::new(),
        }
    }

    /// A candidate that also says what it takes and where it came
    /// from.
    pub(crate) fn sourced(
        text: impl Into<String>,
        detail: impl Into<String>,
        argument_hint: impl Into<String>,
        source: impl Into<String>,
    ) -> Self {
        Self {
            text: text.into(),
            detail: detail.into(),
            argument_hint: argument_hint.into(),
            source: source.into(),
        }
    }
}

impl From<&str> for Candidate {
    fn from(text: &str) -> Self {
        Self::new(text)
    }
}

/// Everything one Tab press may draw on, snapshotted by the session
/// at press time so a mid-session `/model` switch or `/checkpoint`
/// is reflected by the next line.
#[derive(Debug, Default, Clone)]
pub(crate) struct CompletionContext {
    /// Session-surface command names (canonical plus aliases), no `/`,
    /// each with the registry's one-line summary.
    pub commands: Vec<Candidate>,
    /// Contributed `owner/command` names the trust standing permits.
    pub contrib: Vec<Candidate>,
    /// Provider names a `/model` switch may name.
    pub providers: Vec<Candidate>,
    /// The live provider, whose catalog feeds one-arg `/model`.
    pub live_provider: Option<String>,
    /// The turns `/fork` may name, newest first.
    ///
    /// A fork names a turn that exists, and the numbers the tree would
    /// print are the only ones that qualify. Reading them from the
    /// journal the session already has open keeps the menu and `/tree`
    /// in agreement; counting from the transcript would drift as soon
    /// as a branch was abandoned.
    pub turns: Vec<Candidate>,
    /// Cached model ids per provider name.
    pub models: Vec<(String, Vec<Candidate>)>,
    /// Durable session ids under the session root, for `/resume`.
    pub sessions: Vec<Candidate>,
    /// Named journal snapshots, for `/restore`.
    pub checkpoints: Vec<Candidate>,
    /// Theme names on disk, for `/styles <name>`.
    pub styles: Vec<Candidate>,
    /// Connected MCP server names, for `/mcp disconnect <server>`.
    pub mcp_servers: Vec<Candidate>,
    /// Base directory for relative path completion (project dir).
    pub cwd: PathBuf,
}

/// One completion result: replace `line[start..cursor]` with any of
/// `candidates` (full token replacements, ranked best first and
/// capped).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Completion {
    pub start: usize,
    pub candidates: Vec<Candidate>,
    /// The token had a source and nothing matched it.
    ///
    /// False for a position with no source at all — an ordinary word
    /// is not a token, and a word with no candidates is not a failed
    /// match. True only where the operator named something the
    /// completer knows about and nothing answered, which is the one
    /// case where the surface has to say so rather than show nothing.
    pub no_match: bool,
    /// What the candidates are, for the menu's title.
    ///
    /// The list under the prompt is not always a list of commands:
    /// `/login min` completes provider names, and a menu titled
    /// "commands" over a list of providers is a title that lies. The
    /// source names itself here, once, where it is known.
    pub label: &'static str,
    /// Whether the candidates belong in the menu under the prompt.
    ///
    /// The command names and the argument choices do: a bare `/policy`
    /// with no menu left the operator to remember the three rules, and
    /// a menu is exactly the surface that does not require that. The
    /// command list and every argument source that names a finite set
    /// open the menu; a path or a model id does not — those are
    /// argument whose list is the filesystem, and a prompt that
    /// happens to contain a path-shaped word is an ordinary prompt,
    /// not a menu. Tab still completes those.
    pub in_menu: bool,
}

/// How well a candidate matches what was typed. Lower sorts first.
///
/// The candidates that match `token`, best first.
///
/// Ordering: prefix matches outrank subsequence matches, and within a
/// tier the score decides the order and the name breaks a tie, so the
/// list is stable between two keystrokes: a candidate that starts with
/// what was typed comes before one that merely contains it, a tight
/// match before a loose one, and equal matches alphabetically.
///
/// `prefix_only`: when at least one candidate starts with the token,
/// keep only those. The slash-command menu behaves like the rest of
/// the field — typing `/mo` offers `model` and `models`, not a
/// subsequence match inside `import` — while argument menus keep the
/// fuzzy fallback (`/styles so` shows `solar` first, `show` below).
fn rank<'a>(
    values: impl Iterator<Item = &'a Candidate> + Clone,
    token: &str,
    prefix_only: bool,
) -> Vec<Candidate> {
    let mut matched: Vec<(Match, &Candidate)> = values
        .clone()
        .filter_map(|value| fuzzy_match(&value.text, token).map(|score| (score, value)))
        .collect();
    if matched.is_empty() {
        let variants = transpositions(token);
        if !variants.is_empty() {
            matched.extend(values.filter_map(|value| {
                let score = variants
                    .iter()
                    .filter_map(|variant| fuzzy_match(&value.text, variant))
                    .min()?;
                Some((score, value))
            }));
        }
    }
    if prefix_only {
        let lower = token.to_lowercase();
        let prefix = |candidate: &str| candidate.to_lowercase().starts_with(&lower);
        if matched.iter().any(|(_, value)| prefix(&value.text)) {
            matched.retain(|(_, value)| prefix(&value.text));
        }
    }
    matched.sort_by(|left, right| {
        let lower = token.to_lowercase();
        let left_prefix = left.1.text.to_lowercase().starts_with(&lower);
        let right_prefix = right.1.text.to_lowercase().starts_with(&lower);
        right_prefix
            .cmp(&left_prefix)
            .then_with(|| left.0.cmp(&right.0))
            .then_with(|| left.1.text.cmp(&right.1.text))
    });
    matched
        .into_iter()
        .map(|(_, value)| value.clone())
        .collect()
}

/// Candidates for the token ending at `cursor` in `line`, or `None`
/// when this position has no completion source. An empty candidate
/// list and `None` both leave the line untouched in the editor; the
/// distinction exists only so callers can tell "no source" apart
/// from "source, no matches" in tests.
pub(crate) fn candidates(ctx: &CompletionContext, line: &str, cursor: usize) -> Option<Completion> {
    // A draft longer than the cap is a paste. Completing inside it
    // would cost the length of the paste on every keystroke, and
    // there is no word in a paste worth completing.
    if line.len() > MAX_COMPLETION_DRAFT_BYTES {
        return None;
    }
    let cursor = floor_boundary(line, cursor.min(line.len()));
    let head = &line[..cursor];
    let start = token_start(head);
    let token = &head[start..];

    if start == 0 {
        if let Some(name) = token.strip_prefix('/') {
            // Ranked on the bare name, then dressed with the slash:
            // the slash is how the command is typed, not part of the
            // name the operator is typing into.
            let ranked = rank(ctx.commands.iter().chain(ctx.contrib.iter()), name, true);
            let all: Vec<Candidate> = ranked
                .into_iter()
                .map(|candidate| {
                    Candidate::sourced(
                        format!("/{}", candidate.text),
                        candidate.detail.clone(),
                        candidate.argument_hint.clone(),
                        candidate.source.clone(),
                    )
                })
                .collect();
            return Some(finish_named(start, all, "commands", true));
        }
        // A mention opens the picker: the operator typed `@` and the
        // project's files are what they are choosing from. The menu
        // is the picker — the mention is inserted, not typed.
        if is_mention(token) {
            let found = mention_candidates(ctx, token);
            return Some(finish_named(start, found, "files", true));
        }
        if path_like(token) {
            let found = path_candidates(ctx, token);
            return Some(finish(start, found));
        }
        return None;
    }

    let mut prior = head[..start].split_whitespace();
    let command_token = prior.next()?;
    if !command_token.starts_with('/') {
        // A mention in an ordinary prompt. The resolver reads `@` at
        // a word boundary, and the completer's token is the word, so
        // the two agree on which `@` starts a mention.
        if is_mention(token) {
            let found = mention_candidates(ctx, token);
            return Some(finish_named(start, found, "files", true));
        }
        if path_like(token) {
            let found = path_candidates(ctx, token);
            return Some(finish(start, found));
        }
        return None;
    }
    let command = &command_token[1..];
    let prior_args: Vec<&str> = prior.collect();
    let arg_index = prior_args.len(); // 0 = first argument

    // Each source names itself and says whether it belongs in the
    // menu. A source that names a finite set of choices — the policy
    // rules, the trust verbs, the live sessions — opens the menu,
    // because a menu is what saves the operator from remembering the
    // set. A source whose list is the filesystem or a provider catalog
    // does not: there the menu would push the transcript up on every
    // keystroke that happened to look like a path, and Tab already
    // completes it.
    let source = match command {
        "model" => Source::new(model_candidates(ctx, arg_index, &prior_args, token)).menu("models"),
        "recover" if arg_index == 0 => {
            Source::fixed(&["preview", "apply"], token, "edit recovery").menu("recovery")
        }
        "changes" if arg_index == 0 => Source::fixed(
            &["status", "staged", "unstaged"],
            token,
            "working tree view",
        )
        .menu("changes"),
        "changes" if arg_index >= 1 => Source::new(path_candidates(ctx, token)),
        "settings" if arg_index == 0 => {
            Source::fixed(&["theme", "welcome", "policy", "trust"], token, "section")
                .menu("settings")
        }
        "settings" if prior_args == ["welcome"] => {
            Source::fixed(&["classic", "dusk"], token, "welcome artwork").menu("welcome")
        }
        "settings" if prior_args == ["theme"] => {
            Source::new(rank(ctx.styles.iter(), token, false)).menu("themes")
        }
        "policy" if arg_index == 0 => {
            Source::fixed(&["allow", "ask", "deny"], token, "approval policy").menu("policies")
        }
        "trust" if arg_index == 0 => {
            Source::fixed(&["always", "never", "forget"], token, "project trust").menu("trust")
        }
        "loadout" if arg_index == 0 => {
            Source::fixed(&["default", "coding"], token, "tool loadout").menu("loadouts")
        }
        "goal" if arg_index == 0 => Source::fixed(
            &["open", "report", "done", "block", "status"],
            token,
            "goal ledger",
        )
        .menu("goal verbs"),
        "styles" if arg_index == 0 => {
            // The verbs the session actually answers. `reset` was
            // listed here and nowhere else: the menu offered it, Enter
            // inserted it, and `/styles reset` then answered "no theme
            // named reset" — a completion that led the operator into an
            // error. A verb belongs in this list only when the session
            // has an arm for it.
            let mut verbs: Vec<Candidate> = ["show", "reload", "list"]
                .iter()
                .map(|verb| Candidate::described(*verb, "theme verb"))
                .collect();
            verbs.extend(ctx.styles.iter().cloned());
            Source::new(rank(verbs.iter(), token, false)).menu("themes")
        }
        "resume" | "continue" if arg_index == 0 => {
            Source::new(rank(ctx.sessions.iter(), token, false)).menu("sessions")
        }
        "restore" if arg_index == 0 => {
            Source::new(rank(ctx.checkpoints.iter(), token, false)).menu("checkpoints")
        }
        // `/login <provider>` completes the provider names, so the
        // operator never has to know one exactly: a prefix of the name
        // they half-remember is enough, and the list says which are
        // already logged in.
        "login" if arg_index == 0 => {
            Source::new(rank(ctx.providers.iter(), token, false)).menu("providers")
        }
        // `/fork <turn>` completes the turn numbers the tree lists, so
        // the operator reads them instead of counting back through the
        // transcript. The numbers come from the journal the session
        // already has open, so a fork names a turn that exists.
        "fork" if arg_index == 0 => Source::new(rank(ctx.turns.iter(), token, false)).menu("turns"),
        // A path is not a menu: its list is the filesystem, and the
        // operator is usually mid-word rather than choosing.
        "edit" | "import" | "export" if arg_index == 0 => Source::new(path_candidates(ctx, token)),
        "share" => match arg_index {
            0 => Source::fixed(&["export", "import", "verify"], token, "share verb")
                .menu("share verbs"),
            1 => Source::new(path_candidates(ctx, token)),
            _ => Source::new(Vec::new()),
        },
        "mcp" => match (arg_index, prior_args.first().copied()) {
            (0, _) => Source::fixed(&["connect", "list", "disconnect"], token, "mcp verb")
                .menu("mcp verbs"),
            (1, Some("disconnect")) => {
                Source::new(rank(ctx.mcp_servers.iter(), token, false)).menu("servers")
            }
            _ if path_like(token) => Source::new(path_candidates(ctx, token)),
            _ => Source::new(Vec::new()),
        },
        _ if path_like(token) => Source::new(path_candidates(ctx, token)),
        _ => Source::new(Vec::new()),
    };
    Some(source.finish(start))
}

/// One source's candidates plus what the menu should say about them.
///
/// Carrying the two together is what keeps the title honest: a list of
/// providers titled "commands" is a title that lies, and the only place
/// that knows a list is providers is the source that built it.
struct Source {
    candidates: Vec<Candidate>,
    label: &'static str,
    in_menu: bool,
}

impl Source {
    /// A source whose list is not a menu until it says so.
    fn new(candidates: Vec<Candidate>) -> Self {
        Self {
            candidates,
            label: "commands",
            in_menu: false,
        }
    }

    /// The fixed values a verb argument accepts, each naming the
    /// command it belongs to.
    fn fixed(values: &[&str], prefix: &str, detail: &str) -> Self {
        Self::new(fixed(values, prefix, detail))
    }

    /// The menu this source opens under the prompt, and its title.
    fn menu(mut self, label: &'static str) -> Self {
        self.label = label;
        self.in_menu = true;
        self
    }

    /// The completion this source answers with.
    fn finish(self, start: usize) -> Completion {
        finish_named(start, self.candidates, self.label, self.in_menu)
    }
}

/// Longest common character prefix of the candidates, the text an
/// editor may insert on Tab when several candidates remain.
pub(crate) fn common_prefix(candidates: &[Candidate]) -> String {
    let Some((first, rest)) = candidates.split_first() else {
        return String::new();
    };
    let mut prefix: Vec<char> = first.text.chars().collect();
    for candidate in rest {
        let chars: Vec<char> = candidate.text.chars().collect();
        let shared = prefix
            .iter()
            .zip(chars.iter())
            .take_while(|(left, right)| left == right)
            .count();
        prefix.truncate(shared);
        if prefix.is_empty() {
            break;
        }
    }
    prefix.into_iter().collect()
}

/// The final pass every source's candidates go through: the same
/// text twice is one candidate, and the list is capped so a
/// directory with thousands of entries cannot turn one keystroke
/// into an unbounded allocation.
///
/// The order is left alone. The ranked sources have already put
/// their best match first, and the path source sorts its own names.
fn finish(start: usize, candidates: Vec<Candidate>) -> Completion {
    finish_named(start, candidates, "commands", false)
}

/// The same, for a token that named something: an empty result here
/// is a failed match, not an absent source.
///
/// Only named menus report an empty result. Free-form arguments and
/// optional path suggestions can leave the composer unobstructed.
fn finish_named(
    start: usize,
    candidates: Vec<Candidate>,
    label: &'static str,
    in_menu: bool,
) -> Completion {
    let mut seen: Vec<String> = Vec::with_capacity(candidates.len());
    let mut unique: Vec<Candidate> = Vec::with_capacity(candidates.len());
    for candidate in candidates {
        if seen.contains(&candidate.text) {
            continue;
        }
        seen.push(candidate.text.clone());
        unique.push(candidate);
    }
    unique.truncate(MAX_CANDIDATES);
    let mut completion = Completion {
        start,
        candidates: unique,
        no_match: false,
        label,
        in_menu,
    };
    completion.no_match = in_menu && completion.candidates.is_empty();
    completion
}

/// The fixed values a command's argument accepts, each saying which
/// command it belongs to.
fn fixed(values: &[&str], prefix: &str, detail: &str) -> Vec<Candidate> {
    let values: Vec<Candidate> = values
        .iter()
        .map(|value| Candidate::described(*value, detail))
        .collect();
    rank(values.iter(), prefix, false)
}

fn model_candidates(
    ctx: &CompletionContext,
    arg_index: usize,
    prior_args: &[&str],
    token: &str,
) -> Vec<Candidate> {
    match arg_index {
        0 => {
            // One argument is either a model id on the live provider,
            // a provider name (with the id to follow), or `save`.
            // Offer all three sets; the `/model` parser disambiguates
            // exactly as it does for a fully typed line.
            let mut values: Vec<Candidate> = ctx.providers.clone();
            values.push(Candidate::described(
                "save",
                "keep this pair as the default",
            ));
            if let Some(live) = &ctx.live_provider {
                values.extend(models_for(ctx, live).iter().cloned());
            }
            rank(values.iter(), token, false)
        }
        1 => {
            let Some(provider) = prior_args.first() else {
                return Vec::new();
            };
            rank(models_for(ctx, provider).iter(), token, false)
        }
        _ => Vec::new(),
    }
}

fn models_for<'a>(ctx: &'a CompletionContext, provider: &str) -> &'a [Candidate] {
    let wanted = config::credentials::normalize_provider(provider);
    for (name, models) in &ctx.models {
        if name == provider
            || config::credentials::normalize_provider(name) == wanted && wanted.is_some()
        {
            return models;
        }
    }
    &[]
}

/// A mention token: `@` at the start of the word, then a path.
///
/// The `@` is what makes it a mention, and the rule for where one may
/// start is the resolver's own: `mention_tokens` reads a mention at
/// the start of a line or after whitespace, and the completer's token
/// is the whitespace-delimited word ending at the caret. So the same
/// rule holds here, and the `@` in `me@example.com` is never read as
/// the start of a mention — it is not at a word boundary.
fn is_mention(token: &str) -> bool {
    token.starts_with('@')
}

/// The project files a mention may name.
///
/// The `@` is stripped before the path is resolved, because a
/// directory literally named `@src` does not exist — which is why
/// `@src/ma` offered nothing at all. The `@` comes back on each
/// candidate, because the inserted text has to be a mention and not a
/// bare path.
///
/// The list is the resolver's own list. Offering a name the resolver
/// then refuses is worse than offering nothing: the operator picks
/// the candidate the surface recommended and gets an error for it. So
/// every rule `expand_mentions` applies on submit is applied here —
/// inside the project root, not secret-shaped, not a directory, not
/// binary — and a candidate this returns is a candidate that submits.
fn mention_candidates(ctx: &CompletionContext, token: &str) -> Vec<Candidate> {
    let Some(rest) = token.strip_prefix('@') else {
        return Vec::new();
    };
    // The resolver canonicalizes the project root and compares every
    // target against it. A picker that answered first would offer
    // `@/etc/passwd` and `@../secrets` — names the resolver refuses as
    // escapes — so the root is read first and nothing outside it is
    // listed.
    let Ok(root) = std::fs::canonicalize(&ctx.cwd) else {
        return Vec::new();
    };
    let dir_part = match rest.rfind('/') {
        Some(at) => &rest[..=at],
        None => "",
    };
    // The directory has to be listable *and* inside the project. An
    // absolute path is checked against the root; a relative one is
    // joined and then checked, so `../` cannot walk out.
    let base = if dir_part.starts_with('/') {
        // An absolute directory is only listable when it is already
        // inside the project. Anything else is an escape, and the
        // resolver would refuse it.
        let absolute = PathBuf::from(dir_part);
        match std::fs::canonicalize(&absolute) {
            Ok(path) if path.starts_with(&root) => path,
            _ => return Vec::new(),
        }
    } else if dir_part.starts_with('~') {
        // A `~` path is outside the project by definition: the
        // resolver refuses it, so the picker does not suggest it.
        return Vec::new();
    } else {
        let joined = if dir_part.is_empty() {
            root.clone()
        } else {
            root.join(dir_part)
        };
        match std::fs::canonicalize(&joined) {
            Ok(path) if path.starts_with(&root) => path,
            _ => return Vec::new(),
        }
    };
    // The candidates are listed from the directory that was just
    // validated, so the walk itself cannot leave the project.
    let mut found: Vec<Candidate> = Vec::new();
    let file_token = rest.rsplit('/').next().unwrap_or(rest);
    let matches = matching_file_names(&base, file_token);
    let mut cursor = 0;
    while cursor < matches.len() && found.len() < MAX_CANDIDATES {
        let end = (cursor + IGNORE_BATCH_LIMIT).min(matches.len());
        let chunk = &matches[cursor..end];
        let relatives: Vec<String> = chunk
            .iter()
            .map(|(name, _)| format!("{dir_part}{name}"))
            .collect();
        let ignored = ignored_paths(&root, &relatives);
        for ((_, path), (relative, ignored)) in chunk.iter().zip(relatives.into_iter().zip(ignored))
        {
            if ignored {
                continue;
            }
            // Check that directory suggestions can actually be walked.
            if path.is_dir() {
                if path
                    .canonicalize()
                    .is_ok_and(|target| target.starts_with(&root))
                {
                    found.push(Candidate::described(format!("@{relative}/"), "directory"));
                }
            } else if crate::session::image_media_type(&relative).is_some() {
                // An image rides the turn as parts, never as text — so
                // the binary refusal below does not apply to it. It has
                // its own survival rules, the resolver's image rules.
                if image_survives_submit(&root, &relative) {
                    // The insert is the spelling the grammar accepts, so a
                    // spaced name is quoted rather than suggested in a form
                    // the resolver stops reading at the first gap.
                    if let Some(form) = crate::session::mention_form(&relative) {
                        found.push(Candidate::described(format!("@{form}"), "image"));
                    }
                }
            } else if mention_survives_submit(&root, &relative) {
                if let Some(form) = crate::session::mention_form(&relative) {
                    found.push(Candidate::described(format!("@{form}"), "file"));
                }
            }
            if found.len() >= MAX_CANDIDATES {
                break;
            }
        }
        cursor = end;
    }
    found
}

/// Which of `paths` match the project's Git ignore rules.
///
/// One `git check-ignore --stdin` process answers a whole batch:
/// asking once per candidate turned a keystroke in a repository with
/// thousands of files into dozens of Git startups. Paths are NUL
/// framed so spaces, newlines, and leading dashes stay literal. The
/// batch is bounded in time; a missing repository, unreadable Git, or
/// a Git that does not answer marks nothing ignored, leaving the
/// resolver's own rules as the fallback.
pub(crate) fn ignored_paths(root: &std::path::Path, paths: &[String]) -> Vec<bool> {
    let mut flags = vec![false; paths.len()];
    if paths.is_empty() || !root.join(".git").exists() {
        return flags;
    }
    let Ok(git) = crate::loadout::resolve_git_binary() else {
        return flags;
    };
    let mut input = Vec::new();
    for path in paths {
        input.extend_from_slice(path.as_bytes());
        input.push(0);
    }
    let Ok(mut child) = std::process::Command::new(&git)
        .current_dir(root)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .args(["check-ignore", "--no-index", "-z", "--stdin"])
        .spawn()
    else {
        return flags;
    };
    let Some(mut stdin) = child.stdin.take() else {
        let _ = child.kill();
        let _ = child.wait();
        return flags;
    };
    let Some(mut stdout) = child.stdout.take() else {
        let _ = child.kill();
        let _ = child.wait();
        return flags;
    };
    let deadline = std::time::Instant::now() + IGNORE_CHECK_TIMEOUT;
    let (status, output) = std::thread::scope(|scope| {
        let writer = scope.spawn(move || {
            use std::io::Write;
            let _ = stdin.write_all(&input);
        });
        let reader = scope.spawn(move || {
            use std::io::Read;
            let mut output = Vec::new();
            let _ = stdout.read_to_end(&mut output);
            output
        });
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break Some(status),
                Ok(None) if std::time::Instant::now() < deadline => {
                    std::thread::sleep(std::time::Duration::from_millis(2));
                }
                _ => {
                    let _ = child.kill();
                    let _ = child.wait();
                    break None;
                }
            }
        };
        let _ = writer.join();
        let output = match reader.join() {
            Ok(output) => output,
            Err(_) => Vec::new(),
        };
        (status, output)
    });
    let Some(status) = status else {
        return flags;
    };
    // `check-ignore` exits 0 when at least one path matched and 1 when
    // none did; any other status is a Git that could not answer.
    if !matches!(status.code(), Some(0) | Some(1)) {
        return flags;
    }
    let mut indexes: std::collections::HashMap<&str, Vec<usize>> = std::collections::HashMap::new();
    for (index, path) in paths.iter().enumerate() {
        indexes.entry(path.as_str()).or_default().push(index);
    }
    for entry in output.split(|byte| *byte == 0) {
        if entry.is_empty() {
            continue;
        }
        let Ok(path) = std::str::from_utf8(entry) else {
            continue;
        };
        if let Some(indices) = indexes.get(path) {
            for &index in indices {
                flags[index] = true;
            }
        }
    }
    flags
}

/// Whether an image candidate would survive `expand_mentions`.
///
/// The same job as the text check below, against the resolver's
/// image rules: in-root regular file, not secret-shaped, within
/// the per-image byte cap. Shape and size only — nothing is
/// opened, so a FIFO never freezes the keystroke, and the turn's
/// aggregate is the submit's to refuse, like the text path's.
fn image_survives_submit(root: &std::path::Path, relative: &str) -> bool {
    let Ok(target) = std::fs::canonicalize(root.join(relative)) else {
        return false;
    };
    if !target.starts_with(root) {
        return false;
    }
    let Some(name) = target.file_name().and_then(|name| name.to_str()) else {
        return false;
    };
    if crate::session::is_secret_file_name(name) {
        return false;
    }
    let Ok(meta) = std::fs::metadata(&target) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    meta.len() as usize <= crate::session::MAX_IMAGE_BYTES
}

/// Whether a mention candidate would survive `expand_mentions`.
///
/// The picker's job is to offer names that submit, so each rule the
/// resolver applies is checked here rather than discovered by the
/// operator after picking. The named candidate is a path relative to
/// the project root (or an absolute one already inside it).
pub(crate) fn mention_survives_submit(root: &std::path::Path, relative: &str) -> bool {
    let Ok(target) = std::fs::canonicalize(root.join(relative)) else {
        return false;
    };
    if !target.starts_with(root) {
        return false;
    }
    let Some(name) = target.file_name().and_then(|name| name.to_str()) else {
        return false;
    };
    if crate::session::is_secret_file_name(name) {
        return false;
    }
    match std::fs::metadata(&target) {
        Err(_) => return false,
        // A directory is picked by continuing into it, not by
        // choosing it: the resolver refuses `@src/` as a directory,
        // and a pick that submits a refusal is not a pick.
        Ok(meta) if meta.is_dir() => return false,
        // Only a regular file is offered, and the check is positive
        // because opening is what this function does next: opening a
        // FIFO blocks in the kernel until a writer appears, so a
        // picker that inspected one froze the *keystroke* waiting for
        // a partner that never came. The resolver refuses the same
        // shapes for the same reason.
        Ok(meta) if !meta.is_file() => return false,
        Ok(_) => {}
    }
    // A binary file is refused on submit, so it is not offered. The
    // read is bounded: only the head has to be inspected for a NUL,
    // and a mention caps its own bytes anyway.
    match read_head_has_nul(&target) {
        Some(binary) => !binary,
        None => false,
    }
}

/// Whether the first few KiB of `path` contain a NUL byte.
///
/// `None` means the file could not be read, which is a candidate the
/// resolver would refuse as unreadable. Bounded so a picker over a
/// large file costs the same as one over a small file.
fn read_head_has_nul(path: &std::path::Path) -> Option<bool> {
    use std::io::Read;
    let mut head = [0u8; 4096];
    let mut file = std::fs::File::open(path).ok()?;
    let read = file.read(&mut head).ok()?;
    Some(head[..read].contains(&0))
}

/// A token the filesystem should complete: anything already naming
/// a path (separator, home, dot-relative) rather than a bare word,
/// so ordinary prompt words never become surprise file lists.
fn path_like(token: &str) -> bool {
    token.contains('/') || token.starts_with('.') || token.starts_with('~')
}

fn path_candidates(ctx: &CompletionContext, token: &str) -> Vec<Candidate> {
    let (dir_part, file_prefix) = match token.rfind('/') {
        Some(at) => (&token[..=at], &token[at + 1..]),
        None => ("", token),
    };
    let base: PathBuf = if let Some(rest) = dir_part.strip_prefix("~/") {
        let Some(home) = std::env::var_os("HOME") else {
            return Vec::new();
        };
        PathBuf::from(home).join(rest)
    } else if dir_part.starts_with('/') {
        PathBuf::from(dir_part)
    } else if dir_part.is_empty() {
        ctx.cwd.clone()
    } else {
        ctx.cwd.join(dir_part)
    };
    matching_file_names(&base, file_prefix)
        .into_iter()
        .take(MAX_CANDIDATES)
        .map(|(name, path)| {
            let is_dir = path.is_dir();
            let suffix = if is_dir { "/" } else { "" };
            Candidate::described(
                format!("{dir_part}{name}{suffix}"),
                if is_dir { "directory" } else { "file" },
            )
        })
        .collect()
}

/// Rank the leaf inside the directory the operator typed. Exact names
/// and prefixes lead, then use the shared fuzzy score for shorthand.
fn matching_file_names(base: &std::path::Path, token: &str) -> Vec<(String, PathBuf)> {
    let Ok(entries) = std::fs::read_dir(base) else {
        return Vec::new();
    };
    let lower = token.to_lowercase();
    let mut matches = Vec::new();
    let variants = transpositions(&lower);
    let mut unmatched = Vec::new();
    for entry in entries.take(MAX_DIRECTORY_ENTRIES).flatten() {
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        if name.starts_with('.') && !token.starts_with('.') {
            continue;
        }
        let folded = name.to_lowercase();
        let rank = if name == token {
            (0, 0)
        } else if name.starts_with(token) {
            (1, 0)
        } else if folded.starts_with(&lower) {
            (2, 0)
        } else if let Some(matched) = fuzzy_match(&folded, &lower) {
            (3, matched.score)
        } else {
            if matches.is_empty() && !variants.is_empty() {
                unmatched.push((name, entry.path()));
            }
            continue;
        };
        matches.push((rank, name, entry.path()));
    }
    if matches.is_empty() {
        matches.extend(unmatched.into_iter().filter_map(|(name, path)| {
            let matched = variants
                .iter()
                .filter_map(|variant| fuzzy_match(&name, variant))
                .min()?;
            Some(((3, matched.score), name, path))
        }));
    }
    matches.sort_unstable_by(|left, right| (&left.0, &left.1).cmp(&(&right.0, &right.1)));
    matches
        .into_iter()
        .map(|(_, name, path)| (name, path))
        .collect()
}

/// Where the token ending at the cursor starts.
///
/// The scan stops [`MAX_COMPLETION_TOKEN_BYTES`] bytes back: a token
/// longer than that is a paste, and matching a paste against every
/// candidate is work no keystroke should do.
fn token_start(head: &str) -> usize {
    let floor = head.len().saturating_sub(MAX_COMPLETION_TOKEN_BYTES);
    let mut start = head.len();
    while start > floor {
        let Some(ch) = head[..start].chars().next_back() else {
            break;
        };
        if ch.is_whitespace() {
            return start;
        }
        start -= ch.len_utf8();
    }
    // The floor is a byte offset and need not land on a character
    // boundary: a multi-byte character can straddle it, and the
    // slice of the token would panic on it. A sentence in a
    // non-Latin script is ordinary input, so the floor is snapped
    // back to the nearest boundary and the long token is the paste
    // the cap intends.
    floor_boundary(head, floor)
}

fn floor_boundary(text: &str, at: usize) -> usize {
    let mut at = at;
    while at > 0 && !text.is_char_boundary(at) {
        at -= 1;
    }
    at
}

// -------------------------------------------------------------------
// Prompt history
// -------------------------------------------------------------------

static HISTORY_COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Bounded in-memory prompt history with an owner-only file behind
/// it. Entries are oldest-first; navigation state lives in the
/// editor, not here.
#[derive(Debug, Default)]
pub(crate) struct History {
    path: Option<PathBuf>,
    entries: Vec<String>,
}

impl History {
    /// The default history path: `WISP_HISTORY_FILE` when set,
    /// otherwise `history.txt` beside the credential store (the same
    /// directory `catalog-*.json` lives in). `None` keeps history in
    /// memory only, which is the honest fallback when no home or
    /// credential path can be named.
    pub(crate) fn default_path() -> Option<PathBuf> {
        if let Some(path) = std::env::var_os(HISTORY_FILE_ENV) {
            if !path.is_empty() {
                return Some(PathBuf::from(path));
            }
        }
        config::credentials::default_path().ok().and_then(|path| {
            path.parent()
                .filter(|dir| !dir.as_os_str().is_empty())
                .map(|dir| dir.join("history.txt"))
        })
    }

    /// Load history from `path` (or memory-only when `None`). A
    /// missing or malformed file loads as empty: history is a
    /// convenience, never a precondition for the prompt loop.
    pub(crate) fn load(path: Option<PathBuf>) -> Self {
        let mut entries: Vec<String> = Vec::new();
        if let Some(path) = &path {
            if let Ok(bytes) = std::fs::read(path) {
                // The same shape the writer uses: drop whole lines
                // from the front until the tail fits. A byte-offset
                // cut kept the OLDEST entries, discarded the newest
                // ones the writer had just kept, and could land
                // inside a multi-byte character, which then went
                // missing with no diagnostic.
                let start = whole_line_start(&bytes, MAX_HISTORY_BYTES);
                for raw in bytes[start..].split(|byte| *byte == b'\n') {
                    if raw.len() > MAX_HISTORY_LINE_BYTES {
                        continue;
                    }
                    let Ok(line) = std::str::from_utf8(raw) else {
                        continue;
                    };
                    let line = line.trim_end_matches('\r');
                    if line.is_empty() {
                        continue;
                    }
                    // The `\r` escape restores here: `push` rejects
                    // literal carriage returns, so every interior
                    // one is a newline the writer escaped.
                    entries.push(line.replace('\r', "\n"));
                }
            }
        }
        let excess = entries.len().saturating_sub(MAX_HISTORY_ENTRIES);
        if excess > 0 {
            entries.drain(..excess);
        }
        Self { path, entries }
    }

    pub(crate) fn entries(&self) -> &[String] {
        &self.entries
    }
    /// Record one submitted line and persist best-effort. Empty,
    /// oversized, control-bearing, and credential-shaped lines are
    /// not recorded: the history file must never become a second
    /// credential store. Newlines are the exception to the control
    /// rule: a multiline draft stores with `\n` escaped as `\r`
    /// (see `load`), so the file stays line-shaped and the recall
    /// submits exactly what was typed.
    pub(crate) fn push(&mut self, line: &str) {
        let line = line.trim();
        if line.is_empty() || line.len() > MAX_HISTORY_LINE_BYTES || looks_secret(line) {
            return;
        }
        if line.chars().any(|ch| ch.is_control() && ch != '\n') {
            return;
        }
        self.entries.retain(|entry| entry != line);
        self.entries.push(line.to_string());
        let excess = self.entries.len().saturating_sub(MAX_HISTORY_ENTRIES);
        if excess > 0 {
            self.entries.drain(..excess);
        }
        self.save();
    }

    fn save(&self) {
        let Some(path) = &self.path else {
            return;
        };
        let Some(parent) = path.parent().filter(|dir| !dir.as_os_str().is_empty()) else {
            return;
        };
        if std::fs::create_dir_all(parent).is_err() {
            return;
        }
        let mut text = String::new();
        for entry in &self.entries {
            // Multiline entries escape to one file line. `\r` is
            // unambiguous here: `push` has always rejected every
            // other control character, so no stored entry can hold
            // a literal carriage return — except this escape.
            for chunk in entry.split('\n') {
                text.push_str(chunk);
                text.push('\r');
            }
            text.pop();
            text.push('\n');
        }
        if text.len() > MAX_HISTORY_BYTES {
            // Drop whole lines from the front until the tail fits. A
            // byte-offset cut (`text[text.len() - MAX_HISTORY_BYTES..]`)
            // can land inside a multi-byte character and panic, and
            // the half line it leaves is not an entry anyway.
            let mut start = 0;
            while text.len() - start > MAX_HISTORY_BYTES {
                match text[start..].find('\n') {
                    Some(at) => start += at + 1,
                    None => {
                        start = text.len();
                        break;
                    }
                }
            }
            text = text[start..].to_string();
        }
        // Same placement as the credential store: exclusive temp
        // created 0600 while still empty, filled, renamed over.
        let pid = std::process::id();
        for _ in 0..32 {
            let id = HISTORY_COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let tmp = path.with_extension(format!("{pid}-{id}.tmp"));
            #[cfg(unix)]
            use std::os::unix::fs::OpenOptionsExt as _;
            let mut options = std::fs::OpenOptions::new();
            options.write(true).create_new(true);
            #[cfg(unix)]
            options.mode(0o600);
            let file = match options.open(&tmp) {
                Ok(file) => file,
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(_) => return,
            };
            let written = (|| -> std::io::Result<()> {
                use std::io::Write;
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))?;
                }
                let mut file = file;
                file.write_all(text.as_bytes())?;
                drop(file);
                std::fs::rename(&tmp, path)
            })();
            if written.is_err() {
                let _ = std::fs::remove_file(&tmp);
            }
            return;
        }
    }
}

/// A line that must not be persisted: names a credential variable
/// or carries a long token-shaped value. Deliberately conservative
/// toward *skipping* — a prompt lost from history costs a retype, a
/// persisted secret costs more.
fn looks_secret(line: &str) -> bool {
    let lower = line.to_ascii_lowercase();
    if lower.contains("api_key")
        || lower.contains("api-key")
        || lower.contains("access_token")
        || lower.contains("password")
    {
        return true;
    }
    line.split_whitespace().any(|token| {
        token.len() >= 40
            && token
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
    })
}

impl CompletionContext {
    /// Every command token the first position may offer, as a set:
    /// used by tests to assert aliases ride along with canonicals.
    #[cfg(test)]
    fn command_set(&self) -> std::collections::BTreeSet<&str> {
        self.commands
            .iter()
            .chain(self.contrib.iter())
            .map(|candidate| candidate.text.as_str())
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ctx() -> CompletionContext {
        CompletionContext {
            commands: vec![
                Candidate::described("help", "show the command reference"),
                Candidate::described("model", "switch the live model"),
                Candidate::described("models", "list the cached catalogs"),
                Candidate::described("policy", "set the approval policy"),
                Candidate::described("resume", "reopen a durable session"),
                Candidate::described("continue", "continue the newest session"),
                Candidate::described("restore", "restore a checkpoint"),
                Candidate::described("edit", "edit a file"),
                Candidate::described("styles", "manage themes"),
                Candidate::described("mcp", "manage MCP servers"),
                Candidate::described("loadout", "show the tool loadout"),
            ],
            contrib: vec![Candidate::described("team/deploy", "ship it")],
            turns: vec![
                Candidate::described("7", "turn"),
                Candidate::described("6", "turn"),
            ],
            providers: vec![
                Candidate::described("agnes", "logged in"),
                Candidate::described("mock", "needs login"),
            ],
            live_provider: Some("mock".into()),
            models: vec![
                (
                    "mock".into(),
                    vec![
                        Candidate::described("mock-model", "mock"),
                        Candidate::described("mock-fast", "mock"),
                    ],
                ),
                (
                    "agnes".into(),
                    vec![Candidate::described("agnes-flash", "agnes")],
                ),
            ],
            sessions: vec![
                Candidate::described("chat", "session"),
                Candidate::described("chat-1", "session"),
            ],
            checkpoints: vec![Candidate::described("before-refactor", "checkpoint")],
            styles: vec![Candidate::described("solar", "theme")],
            mcp_servers: vec![Candidate::described("fs-server", "server")],
            cwd: std::env::temp_dir(),
        }
    }

    /// The candidate texts, in the order the completer ranked them.
    fn complete(ctx: &CompletionContext, line: &str) -> Vec<String> {
        candidates(ctx, line, line.len())
            .map(|completion| {
                completion
                    .candidates
                    .into_iter()
                    .map(|candidate| candidate.text)
                    .collect()
            })
            .unwrap_or_default()
    }

    /// The candidate's one line about itself.
    fn detail(ctx: &CompletionContext, line: &str, text: &str) -> String {
        candidates(ctx, line, line.len())
            .map(|completion| {
                completion
                    .candidates
                    .into_iter()
                    .find(|candidate| candidate.text == text)
                    .map(|candidate| candidate.detail)
                    .unwrap_or_default()
            })
            .unwrap_or_default()
    }

    /// A long non-ASCII token is a paste, not a panic.
    ///
    /// The cap is a byte cap and the token boundary is a character
    /// question, so the floor it computes can land inside a
    /// multi-byte character — and slicing there takes the surface
    /// down. A plain sentence in a non-Latin script is ordinary
    /// input, so the completer has to survive it: 86 three-byte
    /// characters are 258 bytes, and the floor two bytes back is
    /// inside the first of them.
    #[test]
    fn a_long_non_ascii_token_does_not_panic() {
        let ctx = ctx();
        for line in [
            "\u{5b57}".repeat(86),
            "\u{5b57}".repeat(120),
            "a".to_string() + &"\u{5b57}".repeat(86),
            "/".to_string() + &"\u{5b57}".repeat(120),
        ] {
            assert!(
                complete(&ctx, &line).is_empty(),
                "a token this long is not completed: {line:?}"
            );
        }
    }

    #[test]
    fn completion_slash_commands_come_from_registry_names() {
        let ctx = ctx();
        assert_eq!(complete(&ctx, "/mod"), vec!["/model", "/models"]);
        assert_eq!(complete(&ctx, "/team/d"), vec!["/team/deploy"]);
        assert_eq!(complete(&ctx, "/h"), vec!["/help"]);
        assert!(ctx.command_set().contains("continue"));
        // The replacement starts at the slash, not mid-token.
        let completion = candidates(&ctx, "/mod", 4).expect("candidates exist");
        assert_eq!(completion.start, 0);
    }

    /// `/login <provider>` completes the provider names, so the
    /// operator never has to know one exactly.
    ///
    /// The bare `/login` used to print a usage line and stop, which
    /// meant the only way in was to already know the provider's exact
    /// name. A prefix of the name is enough now, and the candidates
    /// say which ones are already logged in.
    #[test]
    fn completion_login_offers_the_provider_names() {
        let ctx = ctx();
        assert_eq!(complete(&ctx, "/login ag"), vec!["agnes"]);
        assert_eq!(complete(&ctx, "/login mock"), vec!["mock"]);
        // A prefix that matches nothing is an empty list, not every
        // provider: the menu is a filter, not a dump.
        assert!(complete(&ctx, "/login zzz").is_empty());
        // The replacement starts at the provider argument, after the
        // command word, so taking the pick rewrites the argument and
        // leaves `/login ` in place.
        let completion = candidates(&ctx, "/login ag", 9).expect("candidates exist");
        assert_eq!(completion.start, 7);
        assert_eq!(completion.label, "providers");
    }

    /// An argument that names a finite set opens its own menu.
    ///
    /// Every argument source used to report `in_menu: false`, so the
    /// only menu `/` ever opened was the command list. A bare
    /// `/policy` left the operator to remember whether the rules were
    /// allow/ask/deny or allow/confirm/deny, and Tab completed the word
    /// without ever showing the set. The choices are exactly what a
    /// menu is for.
    #[test]
    fn a_finite_argument_set_opens_its_own_menu() {
        let ctx = ctx();
        for (line, label, first) in [
            ("/settings welcome ", "welcome", "classic"),
            ("/policy ", "policies", "allow"),
            ("/trust ", "trust", "always"),
            ("/loadout ", "loadouts", "coding"),
            ("/goal ", "goal verbs", "block"),
            ("/share ", "share verbs", "export"),
            ("/mcp ", "mcp verbs", "connect"),
            ("/resume ", "sessions", "chat"),
            ("/restore ", "checkpoints", "before-refactor"),
            ("/fork ", "turns", "6"),
        ] {
            let completion = candidates(&ctx, line, line.len())
                .unwrap_or_else(|| panic!("{line:?} has a source"));
            assert!(completion.in_menu, "{line:?} belongs in the menu");
            assert_eq!(completion.label, label, "{line:?} titles its own list");
            assert_eq!(
                completion.candidates.first().map(|c| c.text.as_str()),
                Some(first),
                "{line:?} lists its choices"
            );
        }
    }

    /// A mention offers the project's files.
    ///
    /// The mention *resolved* — the resolver strips the `@`, inlines
    /// the file, and refuses anything outside the project — but there
    /// was no picker: the completer's token kept the `@` attached, so
    /// `@src/ma` looked in a directory literally named `@src`, which
    /// does not exist, and `@ma` was not path-like at all. Typing `@`
    /// and a file name offered nothing. Ever.
    #[test]
    fn a_mention_offers_the_projects_files() {
        let root = testsupport::scratch::scratch("wisp-complete-mention");
        let path = root.as_path().to_path_buf();
        let src = path.join("src");
        std::fs::create_dir_all(&src).expect("scratch src directory");
        std::fs::write(src.join("main.rs"), "fn main() {}\n").expect("scratch file");
        let ctx = CompletionContext {
            cwd: path,
            ..CompletionContext::default()
        };

        // The bare `@` opens the picker over the project root.
        let completion = candidates(&ctx, "@", 1).expect("a mention source");
        assert!(completion.in_menu, "the mention opens a picker");
        assert_eq!(completion.label, "files");
        let texts: Vec<&str> = completion
            .candidates
            .iter()
            .map(|candidate| candidate.text.as_str())
            .collect();
        assert!(
            texts.iter().any(|text| text.ends_with("src/")),
            "the project's directories are offered: {texts:?}"
        );

        // A partial path after the `@` narrows to the file, and the
        // candidate carries the `@` so the inserted text is a mention.
        let completion = candidates(&ctx, "@src/ma", 7).expect("a mention source");
        let texts: Vec<&str> = completion
            .candidates
            .iter()
            .map(|candidate| candidate.text.as_str())
            .collect();
        assert_eq!(
            texts,
            vec!["@src/main.rs"],
            "the file is offered: {texts:?}"
        );
        assert_eq!(completion.candidates[0].detail, "file");

        // A mention inside an ordinary prompt is the same thing.
        let completion = candidates(&ctx, "look at @src/ma", 14).expect("a mention source");
        assert!(
            completion
                .candidates
                .iter()
                .any(|c| c.text == "@src/main.rs"),
            "the mention in a sentence offers the file too"
        );
        assert_eq!(completion.start, 8, "the pick replaces the mention token");
    }

    /// The mention picker offers nothing the resolver would refuse.
    ///
    /// The first cut of the picker listed every directory entry, so it
    /// recommended `.env`, `id_rsa`, `credentials`, binary files, and
    /// even `@/etc/passwd` and `@../outside.txt` — and every one of
    /// those is refused by `expand_mentions` on submit. A picker that
    /// hands the operator a name the resolver then rejects is worse
    /// than no picker: it costs them the pick, the submit, and the
    /// trust in the list.
    #[test]
    fn the_mention_picker_offers_only_names_that_submit() {
        let root = testsupport::scratch::scratch("wisp-mention-rules");
        let path = root.as_path().to_path_buf();
        let outside = path.parent().expect("a parent directory").to_path_buf();
        let outside_file = outside.join("wisp-mention-outside.txt");
        std::fs::write(&outside_file, "outside\n").expect("outside file");
        for (name, body) in [
            (".env", "KEY=secret\n"),
            ("id_rsa", "PRIVATE\n"),
            ("credentials", "CREDS\n"),
            ("prog.bin", "MZ\0binary"),
            ("README.md", "ok\n"),
        ] {
            std::fs::write(path.join(name), body).expect("scratch file");
        }
        std::fs::create_dir_all(path.join("src")).expect("scratch directory");
        std::fs::write(path.join("src/main.rs"), "fn main() {}\n").expect("scratch file");

        let ctx = CompletionContext {
            cwd: path.clone(),
            ..CompletionContext::default()
        };
        let texts = |line: &str| -> Vec<String> {
            candidates(&ctx, line, line.len())
                .map(|completion| {
                    completion
                        .candidates
                        .into_iter()
                        .map(|candidate| candidate.text)
                        .collect()
                })
                .unwrap_or_default()
        };

        // The bare `@` lists the project, minus everything the
        // resolver refuses.
        let offered = texts("@");
        assert!(
            offered.contains(&"@README.md".to_string()),
            "an ordinary file is offered: {offered:?}"
        );
        for refused in ["@.env", "@id_rsa", "@credentials", "@prog.bin"] {
            assert!(
                !offered.contains(&refused.to_string()),
                "{refused} is refused on submit and must not be offered: {offered:?}"
            );
        }
        // A directory is offered so the operator can walk into it.
        assert!(
            offered.contains(&"@src/".to_string()),
            "a directory is walkable: {offered:?}"
        );

        // A name outside the project is refused as an escape on
        // submit, so no spelling of it is offered.
        assert!(texts("@../").is_empty(), "a parent walk is not listed");
        assert!(
            texts("@/etc/pass").is_empty(),
            "an absolute path outside the project is not listed"
        );
        assert!(
            texts("@~").is_empty(),
            "a home path is outside the project and is not listed"
        );
        let _ = std::fs::remove_file(&outside_file);
        let _ = std::fs::remove_dir_all(&path);
    }

    /// Git ignore rules hide candidates before the picker ranks them.
    ///
    /// `@search-hit` used to offer a generated file that `git
    /// check-ignore` confirms is ignored. The picker now asks Git in
    /// one batch and drops both ignored files and ignored directories,
    /// while a tracked/ordinary source file stays available.
    #[test]
    #[cfg(unix)]
    fn the_mention_picker_hides_git_ignored_files() {
        let root = testsupport::scratch::scratch("wisp-mention-ignore");
        let path = root.as_path().to_path_buf();
        std::fs::create_dir_all(&path).expect("scratch directory");
        let init = std::process::Command::new("git")
            .current_dir(&path)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .args(["init", "--quiet"])
            .status()
            .expect("git init runs");
        assert!(init.success(), "git init succeeds");
        std::fs::create_dir_all(path.join("generated")).expect("generated dir");
        std::fs::write(path.join(".gitignore"), "generated/\nignored.txt\n").expect("gitignore");
        std::fs::write(path.join(".git/info/exclude"), "local-only.txt\n").expect("info exclude");
        for file in [
            "generated/search-hit.generated",
            "ignored.txt",
            "local-only.txt",
            "search-hit.txt",
        ] {
            std::fs::write(path.join(file), "search-hit\n").expect("scratch file");
        }
        let ctx = CompletionContext {
            cwd: path.clone(),
            ..CompletionContext::default()
        };
        let texts = |line: &str| -> Vec<String> {
            candidates(&ctx, line, line.len())
                .map(|completion| {
                    completion
                        .candidates
                        .into_iter()
                        .map(|candidate| candidate.text)
                        .collect()
                })
                .unwrap_or_default()
        };

        let offered = texts("@");
        assert!(
            offered.contains(&"@search-hit.txt".to_string()),
            "an ordinary file is offered: {offered:?}"
        );
        for hidden in [
            "@generated/",
            "@ignored.txt",
            "@local-only.txt",
            "@search-hit.generated",
        ] {
            assert!(
                !offered.contains(&hidden.to_string()),
                "{hidden} is ignored by Git and must not be offered: {offered:?}"
            );
        }
        assert_eq!(
            texts("@search-hit"),
            vec!["@search-hit.txt".to_string()],
            "the query that used to show a generated file keeps only the source file"
        );
        let _ = std::fs::remove_dir_all(&path);
    }

    /// The mention picker never opens a FIFO.
    ///
    /// The picker's shape check refused directories and then read the
    /// head of everything else — and opening a FIFO blocks in the
    /// kernel until a writer appears. A project holding a named pipe
    /// therefore froze the *keystroke*: typing `@` hung the line
    /// editor with no menu and no way back. Only a regular file is
    /// offered, and the check is positive for exactly that reason.
    #[test]
    #[cfg(unix)]
    fn the_mention_picker_never_opens_a_named_pipe() {
        let root = testsupport::scratch::scratch("wisp-mention-fifo");
        let path = root.as_path().to_path_buf();
        std::fs::write(path.join("note.txt"), "ordinary\n").expect("scratch file");
        let made = std::process::Command::new("mkfifo")
            .arg(path.join("pipe"))
            .status()
            .expect("mkfifo runs");
        assert!(made.success(), "the fixture creates a named pipe");

        // The predicate answers without opening the path.
        assert!(
            mention_survives_submit(&path, "note.txt"),
            "a regular file submits"
        );
        assert!(
            !mention_survives_submit(&path, "pipe"),
            "a named pipe is never offered"
        );

        let ctx = CompletionContext {
            cwd: path,
            ..CompletionContext::default()
        };
        let offered: Vec<String> = candidates(&ctx, "@", 1)
            .map(|completion| {
                completion
                    .candidates
                    .into_iter()
                    .map(|candidate| candidate.text)
                    .collect()
            })
            .unwrap_or_default();
        assert!(
            offered.contains(&"@note.txt".to_string()),
            "the regular file is offered: {offered:?}"
        );
        assert!(
            !offered.iter().any(|text| text == "@pipe"),
            "the named pipe is not offered: {offered:?}"
        );
    }

    /// The mention picker offers images that submit.
    ///
    /// An `@pic.png` mention rides the turn as image parts, but the
    /// picker used to offer only text: its survival check refused
    /// every binary file, and every image is binary — so the
    /// operator had to type the name blind. Images are offered now
    /// under the resolver's own image rules (in-root regular file,
    /// not secret-shaped, within the per-image byte cap), carrying
    /// the `image` detail so the row says what the pick is.
    #[test]
    fn the_mention_picker_offers_images_that_submit() {
        let root = testsupport::scratch::scratch("wisp-mention-image");
        let path = root.as_path().to_path_buf();
        // A minimal PNG: signature plus enough bytes to read as
        // binary. The picker never parses it — only the extension,
        // the shape, and the size decide.
        let mut png = vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
        png.extend(std::iter::repeat_n(0, 100));
        std::fs::write(path.join("pic.png"), &png).expect("scratch png");
        std::fs::write(path.join("note.txt"), "ordinary\n").expect("scratch file");
        // Over the per-image cap without writing megabytes: the
        // length is what the picker reads.
        let big = std::fs::File::create(path.join("huge.png")).expect("scratch big");
        big.set_len(crate::session::MAX_IMAGE_BYTES as u64 + 1)
            .expect("sparse over-cap file");
        drop(big);
        let ctx = CompletionContext {
            cwd: path,
            ..CompletionContext::default()
        };
        let completion = candidates(&ctx, "@p", 2).expect("a mention source");
        let texts: Vec<&str> = completion
            .candidates
            .iter()
            .map(|candidate| candidate.text.as_str())
            .collect();
        assert!(
            texts.contains(&"@pic.png"),
            "the image is offered: {texts:?}"
        );
        let detail = completion
            .candidates
            .iter()
            .find(|candidate| candidate.text == "@pic.png")
            .map(|candidate| candidate.detail.as_str());
        assert_eq!(detail, Some("image"), "the row says it is an image");
        let completion = candidates(&ctx, "@h", 2).expect("a mention source");
        let texts: Vec<&str> = completion
            .candidates
            .iter()
            .map(|candidate| candidate.text.as_str())
            .collect();
        assert!(
            !texts.contains(&"@huge.png"),
            "an over-cap image is refused on submit and must not be offered: {texts:?}"
        );
    }

    /// The image picker never opens a FIFO and never leaves the root.
    ///
    /// The image rules inspect shape and size without reading a
    /// byte: opening a named pipe would freeze the keystroke in the
    /// kernel, and a symlink can point anywhere — so a FIFO is
    /// never offered and a link out of the project resolves
    /// against the root like every other escape.
    #[test]
    #[cfg(unix)]
    fn the_image_picker_never_opens_a_pipe_or_leaves_the_root() {
        let root = testsupport::scratch::scratch("wisp-mention-image-unix");
        let path = root.as_path().to_path_buf();
        let made = std::process::Command::new("mkfifo")
            .arg(path.join("pipe.png"))
            .status()
            .expect("mkfifo runs");
        assert!(made.success(), "the fixture creates a named pipe");
        let outside = path
            .parent()
            .expect("a parent directory")
            .join("wisp-image-outside.png");
        std::fs::write(&outside, [0x89, b'P', b'N', b'G', 0, 0]).expect("outside file");
        std::os::unix::fs::symlink(&outside, path.join("link.png")).expect("symlink fixture");
        let ctx = CompletionContext {
            cwd: path,
            ..CompletionContext::default()
        };
        // Either shape hanging or escaping fails here: the FIFO by
        // freezing this call, the symlink by appearing in the list.
        let offered: Vec<String> = candidates(&ctx, "@", 1)
            .map(|completion| {
                completion
                    .candidates
                    .into_iter()
                    .map(|candidate| candidate.text)
                    .collect()
            })
            .unwrap_or_default();
        assert!(
            !offered.iter().any(|text| text == "@pipe.png"),
            "the named pipe is not offered: {offered:?}"
        );
        assert!(
            !offered.iter().any(|text| text == "@link.png"),
            "the escaping symlink is not offered: {offered:?}"
        );
        let _ = std::fs::remove_file(&outside);
    }

    /// The `@` in an email address is not a mention.
    ///
    /// The resolver reads a mention at the start of a line or after
    /// whitespace, and the completer's token is the whitespace-
    /// delimited word. So `me@example.com` is one word that does not
    /// start with `@`, and a picker over the project's files would be
    /// the wrong answer to it.
    #[test]
    fn an_email_address_is_not_a_mention() {
        let ctx = ctx();
        for line in ["me@example.com", "write to someone@example.com now"] {
            let completion = candidates(&ctx, line, line.len());
            assert!(
                !completion.map(|c| c.in_menu).unwrap_or(false),
                "{line:?} is an address, not a mention"
            );
        }
    }

    /// A path stays out of the menu; a model catalog does not.
    ///
    /// The menu pushes the transcript up, so it is reserved for a list
    /// of choices an operator reads. A path is mid-word typing: it is
    /// completed by Tab, and a prompt that happens to contain a
    /// path-shaped word is an ordinary prompt, not a menu. A model id
    /// is the opposite — `/model <provider> ` is choosing from that
    /// provider's catalog, which is the picker the menu exists for.
    #[test]
    fn a_path_stays_out_of_the_menu_but_a_model_catalog_does_not() {
        let ctx = ctx();
        for line in ["/edit src/", "/import ./"] {
            if let Some(completion) = candidates(&ctx, line, line.len()) {
                assert!(
                    !completion.in_menu,
                    "{line:?} is typing, not choosing: {completion:?}"
                );
            }
        }
        let models = candidates(&ctx, "/model agnes ", 13).expect("a catalog source");
        assert!(
            models.in_menu,
            "choosing a model is what the menu is for: {models:?}"
        );
        assert_eq!(models.label, "models");
    }

    /// Every verb the completer offers is one the session answers.
    ///
    /// `/styles reset` was offered here and nowhere else: the menu
    /// printed it, Enter inserted it, and the session then answered
    /// "no theme named reset". A completion that leads the operator
    /// into an error is worse than no completion, so the offered verbs
    /// are pinned to the ones the handler has arms for.
    #[test]
    fn the_styles_verbs_are_the_ones_the_session_answers() {
        let ctx = ctx();
        let offered = complete(&ctx, "/styles ");
        for verb in ["show", "reload", "list"] {
            assert!(
                offered.iter().any(|text| text == verb),
                "{verb} is answered by the session and offered: {offered:?}"
            );
        }
        assert!(
            !offered.iter().any(|text| text == "reset"),
            "`reset` has no arm in the session and must not be offered: {offered:?}"
        );
    }

    /// The command menu still names itself `commands`, so a menu
    /// titled `providers` over provider names is a title that says
    /// what is listed.
    #[test]
    fn the_command_menu_is_titled_commands() {
        let ctx = ctx();
        let completion = candidates(&ctx, "/mo", 3).expect("candidates exist");
        assert_eq!(completion.label, "commands");
    }

    #[test]
    fn completion_model_first_arg_unions_providers_models_and_save() {
        let ctx = ctx();
        assert_eq!(
            complete(&ctx, "/model mo"),
            vec!["mock", "mock-fast", "mock-model"]
        );
        assert_eq!(complete(&ctx, "/model ag"), vec!["agnes"]);
        assert_eq!(complete(&ctx, "/model sa"), vec!["save"]);
    }

    #[test]
    fn completion_model_second_arg_reads_that_providers_catalog() {
        let ctx = ctx();
        assert_eq!(complete(&ctx, "/model agnes ag"), vec!["agnes-flash"]);
        assert_eq!(complete(&ctx, "/model mock mock-f"), vec!["mock-fast"]);
        assert!(complete(&ctx, "/model a b c").is_empty());
    }

    #[test]
    fn completion_enum_and_session_arguments() {
        let ctx = ctx();
        assert_eq!(complete(&ctx, "/policy a"), vec!["allow", "ask"]);
        assert_eq!(complete(&ctx, "/loadout c"), vec!["coding"]);
        assert_eq!(complete(&ctx, "/resume ch"), vec!["chat", "chat-1"]);
        assert_eq!(complete(&ctx, "/restore be"), vec!["before-refactor"]);
        // "show" matches "so" as a subsequence and "solar" starts
        // with it, so the theme comes first and the verb is still
        // offered below it.
        let styles = complete(&ctx, "/styles so");
        assert_eq!(
            styles.first().map(String::as_str),
            Some("solar"),
            "the candidate that starts with what was typed comes first: {styles:?}"
        );
        assert!(
            styles.iter().any(|style| style == "show"),
            "and the subsequence match is still offered: {styles:?}"
        );
        assert_eq!(
            complete(&ctx, "/styles s").first().map(String::as_str),
            Some("show")
        );
        assert_eq!(complete(&ctx, "/mcp disconnect f"), vec!["fs-server"]);
    }

    /// A token that is not a prefix still matches, and the candidate
    /// that starts with what was typed always outranks the one that
    /// merely contains it.
    #[test]
    fn completion_fuzzy_matches_and_ranks_the_prefix_first() {
        let ctx = ctx();
        // "mdl" is not a prefix of "model", but it is a subsequence.
        let ranked = complete(&ctx, "/mdl");
        assert!(
            ranked.contains(&"/model".to_string()),
            "a subsequence match is offered: {ranked:?}"
        );
        assert_eq!(
            ranked.first().map(String::as_str),
            Some("/model"),
            "and the closest match leads: {ranked:?}"
        );
        // Case does not matter: the operator types in a hurry.
        assert_eq!(
            complete(&ctx, "/MOD").first().map(String::as_str),
            Some("/model")
        );
        // A token longer than every candidate matches nothing.
        assert!(complete(&ctx, "/models-and-then-some").is_empty());
        assert_eq!(
            complete(&ctx, "/moedl").first().map(String::as_str),
            Some("/model")
        );
    }

    /// Every candidate says what it is.
    #[test]
    fn completion_candidates_carry_a_line_about_themselves() {
        let ctx = ctx();
        assert_eq!(
            detail(&ctx, "/mod", "/model"),
            "switch the live model",
            "a command says what it does"
        );
        assert_eq!(
            detail(&ctx, "/model mo", "mock-fast"),
            "mock",
            "a model names its provider"
        );
        assert_eq!(
            detail(&ctx, "/model ag", "agnes"),
            "logged in",
            "a provider says its login state"
        );
        assert_eq!(
            detail(&ctx, "/resume ch", "chat"),
            "session",
            "a session says what it is"
        );
        assert_eq!(detail(&ctx, "/restore be", "before-refactor"), "checkpoint");
        assert_eq!(detail(&ctx, "/styles so", "solar"), "theme");
        assert_eq!(detail(&ctx, "/mcp disconnect f", "fs-server"), "server");
    }

    /// A path says what it is: a directory or a file.
    #[test]
    fn completion_paths_say_whether_they_are_a_file_or_a_directory() {
        let dir = testsupport::scratch::scratch("wisp-complete-path-detail");
        std::fs::write(dir.join("hello.py"), "x").unwrap();
        std::fs::create_dir(dir.join("heapdir")).unwrap();
        let mut ctx = ctx();
        ctx.cwd = dir.clone();
        assert_eq!(detail(&ctx, "/edit hello", "hello.py"), "file");
        assert_eq!(detail(&ctx, "/edit heap", "heapdir/"), "directory");
    }

    #[test]
    fn completion_paths_read_the_real_directory() {
        let dir = testsupport::scratch::scratch("wisp-complete-paths");
        std::fs::write(dir.join("hello.py"), "x").unwrap();
        std::fs::write(dir.join("help.md"), "x").unwrap();
        std::fs::write(dir.join("other.txt"), "x").unwrap();
        std::fs::write(dir.join(".hidden"), "x").unwrap();
        std::fs::create_dir(dir.join("heapdir")).unwrap();
        let mut ctx = ctx();
        ctx.cwd = dir.clone();
        assert_eq!(
            complete(&ctx, "/edit he"),
            vec!["heapdir/", "hello.py", "help.md", "other.txt"]
        );
        assert_eq!(complete(&ctx, "/edit .h"), vec![".hidden"]);
        assert_eq!(complete(&ctx, "/edit heapdir/"), Vec::<String>::new());
        // A bare prompt word is not a path until it looks like one.
        assert!(candidates(&ctx, "hel", 3).is_none());
        assert!(complete(&ctx, "./he").contains(&"./hello.py".to_string()));
    }

    #[test]
    fn filename_shorthand_ranks_literal_matches_and_preserves_the_typed_directory() {
        let dir = testsupport::scratch::scratch("wisp-fuzzy-files");
        std::fs::create_dir(dir.join("src")).unwrap();
        for name in [
            "app",
            "application.rs",
            "Apple.rs",
            "an-app.rs",
            "api-pipeline.rs",
            ".app",
        ] {
            std::fs::write(dir.join("src").join(name), "fixture").unwrap();
        }
        std::fs::write(dir.join("app"), "different directory").unwrap();
        let mut ctx = ctx();
        ctx.cwd = dir.to_path_buf();
        let expected = [
            "app",
            "application.rs",
            "Apple.rs",
            "an-app.rs",
            "api-pipeline.rs",
        ];
        assert_eq!(
            complete(&ctx, "/edit src/app"),
            expected.map(|name| format!("src/{name}"))
        );
        assert_eq!(
            complete(&ctx, "see @src/app"),
            expected.map(|name| format!("@src/{name}"))
        );
        assert_eq!(
            complete(&ctx, "see @src/AplRS"),
            [
                "@src/Apple.rs",
                "@src/application.rs",
                "@src/api-pipeline.rs"
            ]
        );
        assert!(complete(&ctx, "see @missing/app").is_empty());
        assert_eq!(complete(&ctx, "see @src/aplpic"), ["@src/application.rs"]);
    }

    #[test]
    fn filename_results_rank_the_whole_bounded_scan_before_applying_the_display_cap() {
        let dir = testsupport::scratch::scratch("wisp-fuzzy-files-cap");
        for index in 0..(MAX_CANDIDATES * 2) {
            std::fs::write(dir.join(format!("app-{index:03}.txt")), "fixture").unwrap();
        }
        std::fs::write(dir.join("app"), "exact").unwrap();
        let mut ctx = ctx();
        ctx.cwd = dir.to_path_buf();
        for (query, prefix) in [("/edit app", ""), ("@app", "@")] {
            let results = complete(&ctx, query);
            assert_eq!(results.len(), MAX_CANDIDATES);
            assert_eq!(results[0], format!("{prefix}app"));
            assert_eq!(results[1], format!("{prefix}app-000.txt"));
            assert_eq!(results[MAX_CANDIDATES - 1], format!("{prefix}app-062.txt"));
        }
    }

    #[test]
    fn completion_common_prefix_extends_only_shared_text() {
        assert_eq!(
            common_prefix(&["/model".into(), "/models".into()]),
            "/model"
        );
        assert_eq!(common_prefix(&[]), "");
        assert_eq!(common_prefix(&["alpha".into()]), "alpha");
    }

    /// The reader and the writer must agree on which end of the
    /// history file gives way. The writer drops whole lines from the
    /// front, so the newest entries are the ones it keeps; a reader
    /// that cut at a byte offset kept the oldest ones and threw the
    /// newest away, and the cut could land inside a multi-byte
    /// character, which then went missing with no diagnostic.
    #[test]
    fn the_history_reader_keeps_the_newest_entries_and_whole_lines() {
        let dir = testsupport::scratch::scratch("wisp-history-reader");
        let path = dir.join("history.txt");
        let mut text = String::new();
        for index in 0..2000 {
            text.push_str(&format!("{index:04} "));
            text.push_str(&"x".repeat(40));
            text.push('\n');
        }
        assert!(
            text.len() > MAX_HISTORY_BYTES,
            "the fixture exceeds the cap: {} bytes",
            text.len()
        );
        std::fs::write(&path, &text).expect("write");
        let history = History::load(Some(path.clone()));
        let entries = history.entries();
        assert!(!entries.is_empty(), "the file loads");
        assert_eq!(
            entries.last().map(String::as_str),
            Some("1999 xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx"),
            "the newest entry survives the truncation"
        );
        assert_ne!(
            entries.first().map(String::as_str),
            Some("0000 xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx"),
            "the oldest entry is the one that gives way"
        );
        // Every loaded entry is a whole line: no cut ever lands
        // inside one.
        for entry in entries {
            assert_eq!(
                entry.len(),
                45,
                "every loaded entry is a whole line: {entry:?}"
            );
        }
    }

    #[test]
    fn history_is_bounded_deduped_and_never_persists_secrets() {
        let dir = testsupport::scratch::scratch("wisp-history");
        let path = dir.join("history.txt");
        let mut history = History::load(Some(path.clone()));
        history.push("first prompt");
        history.push("second prompt");
        history.push("first prompt");
        history.push(&"x".repeat(64));
        history.push("export API_KEY=whatever-it-is");
        history.push("");
        assert_eq!(history.entries(), ["second prompt", "first prompt"]);

        let reloaded = History::load(Some(path.clone()));
        assert_eq!(reloaded.entries(), history.entries());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600, "history file is owner-only");
        }
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(!text.contains("whatever-it-is"));
    }

    /// The history file is capped in bytes, and the cap is applied to
    /// the whole file. A byte-offset cut can land inside a multi-byte
    /// character, and slicing there panics — a prompt with an accent
    /// in it is enough to reach it, and the panic takes the prompt
    /// loop down with it.
    #[test]
    fn history_survives_a_multibyte_cut_at_the_byte_cap() {
        let dir = testsupport::scratch::scratch("wisp-history-multibyte");
        let path = dir.join("history.txt");
        let mut history = History::load(Some(path.clone()));
        // Lay the entries out so the byte cap cuts exactly at a
        // multi-byte character. The cap applies to the file as it
        // stands, so the cut that matters is the one taken by the
        // first save that passes the cap — not the last.
        let per_line = 700;
        let entry_bytes = per_line + 1;
        let first_over = MAX_HISTORY_BYTES / entry_bytes + 1;
        let total = first_over * entry_bytes;
        assert!(total > MAX_HISTORY_BYTES, "the fixture exceeds the cap");
        let cut = total - MAX_HISTORY_BYTES;
        let offset = cut % entry_bytes;
        assert!(
            offset >= 5 && offset + 3 <= per_line,
            "the cut lands inside a line: {offset}"
        );
        // Filler that is neither secret-shaped nor space-terminated:
        // a run of forty plain characters is a token the history
        // refuses to keep, and a trailing space would be trimmed and
        // change the line's length.
        let filler = |bytes: usize| -> String {
            let mut out = String::new();
            let mut written = 0;
            while written + 21 <= bytes {
                out.push_str(&"x".repeat(20));
                out.push(' ');
                written += 21;
            }
            out.push_str(&"x".repeat(bytes - written));
            out
        };
        for index in 0..first_over {
            let prefix = format!("{index:03} ");
            // The character straddles the cut: its first byte sits
            // just before it, so the cut lands on the second byte of
            // a two-byte character — inside it, not on its edge.
            let head = filler(offset - 1 - prefix.len());
            let tail = filler(per_line - prefix.len() - head.len() - 2);
            let line = format!("{prefix}{head}é{tail}");
            assert_eq!(line.len(), per_line, "every line is the same length");
            history.push(&line);
        }
        let written = std::fs::read(&path).expect("history file written");
        assert!(
            written.len() <= MAX_HISTORY_BYTES,
            "the file stays under the byte cap: {}",
            written.len()
        );
        let text = String::from_utf8(written).expect("the file is valid UTF-8");
        assert!(
            text.lines()
                .all(|line| line.len() <= MAX_HISTORY_LINE_BYTES),
            "the file holds whole lines only"
        );
    }

    #[test]
    fn history_caps_entries_and_survives_malformed_files() {
        let dir = testsupport::scratch::scratch("wisp-history-cap");
        let path = dir.join("history.txt");
        let mut history = History::load(Some(path.clone()));
        for index in 0..MAX_HISTORY_ENTRIES + 10 {
            history.push(&format!("prompt {index}"));
        }
        assert_eq!(history.entries().len(), MAX_HISTORY_ENTRIES);
        assert_eq!(history.entries()[0], "prompt 10");

        std::fs::write(&path, b"ok line\n\xffnot utf8\n").unwrap();
        let reloaded = History::load(Some(path));
        assert_eq!(reloaded.entries(), ["ok line"]);
    }

    /// Multiline drafts round-trip through history: newlines are
    /// escaped on the way in and restored on the way out, so a
    /// recalled draft submits exactly what was typed.
    #[test]
    fn history_round_trips_multiline_drafts() {
        let dir = testsupport::scratch::scratch("wisp-history-multiline");
        let path = dir.join("history.txt");
        let mut history = History::load(Some(path.clone()));
        history.push("first row\nsecond row");
        assert_eq!(history.entries(), ["first row\nsecond row"]);
        let reloaded = History::load(Some(path));
        assert_eq!(reloaded.entries(), ["first row\nsecond row"]);
    }
}
