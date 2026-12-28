//! All-files quota accounting over a session root.
//!
//! One finite [`QuotaConfig::budget_bytes`] covers every core-managed byte:
//! segments, recovery sidecars, locks, snapshots, temporary files, caches,
//! the steer inbox, per-file metadata, allocation overhead, and outstanding
//! reservations.
//! [`QuotaLedger::scan`] classifies the whole root (crash leftovers
//! included); unknown files refuse the open so strangers cannot silently
//! break the budget promise. Overhead is a fixed deterministic rule
//! ([`accounted_len`]), never a filesystem measurement.

use crate::journal::JournalError;
use crate::writer::WriterError;
use std::fs;
use std::path::Path;

/// Allocation rounding per file: deterministic, no `stat` block dependence.
pub const ALLOCATION_UNIT: u64 = 4096;
/// Dirent/inode metadata charged per file.
pub const PER_FILE_METADATA: u64 = 256;
/// Recursion cap for the session-root walk.
const MAX_SCAN_DEPTH: usize = 16;

/// Session budget. Zero is a legal read-only session: replay keeps working,
/// every admission is refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct QuotaConfig {
    pub budget_bytes: u64,
}

/// Deterministic accounted cost of one file of `file_len` bytes.
pub fn accounted_len(file_len: u64) -> u64 {
    file_len
        .checked_next_multiple_of(ALLOCATION_UNIT)
        .unwrap_or(u64::MAX)
        .saturating_add(PER_FILE_METADATA)
}

/// Accounted bytes by category, plus outstanding reservations.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CategoryUsage {
    pub segments: u64,
    pub recovery: u64,
    pub locks: u64,
    pub snapshots: u64,
    pub temp: u64,
    pub caches: u64,
    pub inbox: u64,
    pub assets: u64,
    /// Offloaded tool results under `<root>/tool-results/`.
    pub tool_results: u64,
}

/// Which of the eight accounted categories one file belongs to.
///
/// The category set is the single point of truth shared by the ledger
/// walk ([`QuotaLedger::refresh`]) and every harness that mirrors it,
/// so a name can never be `temp` for one walk and foreign for another.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Category {
    Segments,
    Recovery,
    Locks,
    Snapshots,
    Temp,
    Caches,
    Inbox,
    /// Image and generated assets stored under `<root>/assets/`.
    ///
    /// The files carry caller-chosen names (`image.png`, a mention's
    /// stem), so no leaf rule can name them; the ledger walk decides
    /// by place instead — files directly under the root's `assets`
    /// directory — and [`classify_name`]'s `in_assets` flag carries
    /// that place to the decision.
    Assets,
    /// Offloaded tool results under `<root>/tool-results/`.
    ///
    /// The files carry caller-chosen names (`<tool>-<call>.json`), so
    /// no leaf rule can name them either; the walk decides by place —
    /// files directly under the root's `tool-results` directory —
    /// and [`classify_name`]'s `in_tool_results` flag carries that
    /// place to the decision. A deeper tree under `tool-results` is
    /// not the sanctioned place and still refuses as foreign.
    ToolResults,
}

impl CategoryUsage {
    /// Charges `files` files of `bytes` accounted bytes to `category`.
    ///
    /// The only way a category is ever written, so a harness counting
    /// both files and bytes charges them in one call and cannot bump
    /// a file count without its bytes.
    pub fn charge(&mut self, category: Category, files: u64, bytes: u64) {
        let slot = match category {
            Category::Segments => &mut self.segments,
            Category::Recovery => &mut self.recovery,
            Category::Locks => &mut self.locks,
            Category::Snapshots => &mut self.snapshots,
            Category::Temp => &mut self.temp,
            Category::Caches => &mut self.caches,
            Category::Inbox => &mut self.inbox,
            Category::Assets => &mut self.assets,
            Category::ToolResults => &mut self.tool_results,
        };
        *slot = slot.saturating_add(files.saturating_add(bytes));
    }

    fn total(self) -> u64 {
        self.segments
            .saturating_add(self.recovery)
            .saturating_add(self.locks)
            .saturating_add(self.snapshots)
            .saturating_add(self.temp)
            .saturating_add(self.caches)
            .saturating_add(self.inbox)
            .saturating_add(self.assets)
            .saturating_add(self.tool_results)
    }
}

/// True for the uniquely named scratch file a crashed
/// [`crate::session_state::save`] leaves behind: `.session.cache.tmp.<pid>.<seq>`,
/// built from [`crate::session_state::SESSION_STATE_FILENAME`]. These are
/// accounted as `temp`, never refused as foreign, because a killed save
/// is a normal crash leftover the budget must still count.
pub fn is_session_state_scratch(name: &str) -> bool {
    let Some(suffix) = name.strip_prefix(".session.cache.tmp.") else {
        return false;
    };
    let mut parts = suffix.split('.');
    let pid = parts.next().unwrap_or_default();
    let sequence = parts.next().unwrap_or_default();
    parts.next().is_none()
        && !pid.is_empty()
        && !sequence.is_empty()
        && pid.bytes().all(|byte| byte.is_ascii_digit())
        && sequence.bytes().all(|byte| byte.is_ascii_digit())
}

/// Project-scoped resource directories that share the default
/// `.wisp-chat` session root with the journal. When the quota root
/// itself is named `.wisp-chat`, the walk leaves these top-level
/// directories alone: agents, memory, and skills are bounded by their
/// own stores (`MAX_AGENT_BRIEF_BYTES`, the memory log caps, the skill
/// install caps), and a default project with `/init`, `/remember`, or
/// installed skills must still open its default session root.
pub fn is_project_resource_dir(name: &str) -> bool {
    matches!(name, "agents" | "memory" | "skills")
}

/// Classifies one file name into its accounted category, with the
/// file's place: `in_assets` is true when the file sits directly under
/// the session root's `assets` directory, the one place the image
/// assets live (see [`Category::Assets`]); `in_tool_results` is true
/// when the file sits directly under the session root's `tool-results`
/// directory, the one place offloaded tool results live (see
/// [`Category::ToolResults`]).
///
/// The authoritative classifier. [`QuotaLedger::refresh`] uses it, and so
/// does `observe`'s storage walk, which is what makes the
/// "mirrors the ledger walk" claim checkable rather than aspirational.
/// A name this refuses is refused by both walks, and a `.session.cache.tmp.*`
/// crash leftover is `temp` for both.
pub fn classify_name(
    name: &str,
    in_assets: bool,
    in_tool_results: bool,
) -> Result<Category, WriterError> {
    if in_tool_results {
        Ok(Category::ToolResults)
    } else if in_assets {
        Ok(Category::Assets)
    } else if name.starts_with("seg-") && name.ends_with(".wispj") {
        Ok(Category::Segments)
    } else if name.ends_with(".recovery") {
        Ok(Category::Recovery)
    } else if name.ends_with(".lock") {
        Ok(Category::Locks)
    } else if name.ends_with(".tmp") || is_session_state_scratch(name) {
        // Scratch before snapshots: `snap-<covered>.tmp` matches both
        // arms, and a crashed publish's leftover must charge to `temp`
        // (swept, retried) rather than `snapshots` (kept, blocking).
        Ok(Category::Temp)
    } else if name.starts_with("snap-") {
        Ok(Category::Snapshots)
    } else if name.ends_with(".cache") {
        Ok(Category::Caches)
    } else if name == "board-v1.jsonl" {
        // Durable supervisor transitions belong to the session, not sweepable caches.
        Ok(Category::Inbox)
    } else if name == crate::inbox::INBOX_FILE
        || name == crate::inbox::COMMAND_FILE
        || name == crate::inbox::REPLY_FILE
        || name == crate::inbox::UI_FILE
        || name == crate::inbox::UI_ANSWER_FILE
    {
        // The steer inbox, the command inbox, the command replies,
        // the UI outbox, and the UI answers: a supervisor's channels
        // into a running session, held in the session root. They are
        // core-managed and durable, so they are accounted for like
        // one — and they are not caches: a swept inbox is a lost
        // instruction, a swept command inbox is a lost command, a
        // swept reply file is a lost answer, a swept outbox is a
        // lost question, and a swept answer file is a lost consent.
        Ok(Category::Inbox)
    } else {
        Err(WriterError::Journal(JournalError::Corrupt(
            "foreign file in session root",
        )))
    }
}

/// Classifies one file name into its accounted category, charging it.
///
/// Thin wrapper over [`classify_name`] for the ledger walk, which wants
/// "classify and charge" in one fallible step.
fn classify_and_charge(
    name: &str,
    in_assets: bool,
    in_tool_results: bool,
    usage: &mut CategoryUsage,
    cost: u64,
) -> Result<(), WriterError> {
    usage.charge(classify_name(name, in_assets, in_tool_results)?, 0, cost);
    Ok(())
}

/// Live budget ledger: disk truth from [`QuotaLedger::scan`] plus
/// in-memory outstanding reservations. Refresh from disk after admissions;
/// reservations evaporate on crash while written bytes survive, so restart
/// accounting can only grow toward the truth, never silently shrink it.
#[derive(Debug)]
pub struct QuotaLedger {
    config: QuotaConfig,
    root: std::path::PathBuf,
    usage: CategoryUsage,
    reserved: u64,
}

impl QuotaLedger {
    /// Scans the whole session root, counting crash leftovers (`*.tmp`,
    /// orphan sidecars, empty trailing segments) and refusing foreign files.
    pub fn scan(config: QuotaConfig, root: &Path) -> Result<Self, WriterError> {
        let mut ledger = Self {
            config,
            root: root.to_path_buf(),
            usage: CategoryUsage::default(),
            reserved: 0,
        };
        ledger.refresh()?;
        Ok(ledger)
    }

    /// Re-reads disk truth; reservations are untouched.
    pub fn refresh(&mut self) -> Result<(), WriterError> {
        let mut usage = CategoryUsage::default();
        self.walk(&self.root.clone(), 0, false, false, &mut usage)?;
        self.usage = usage;
        Ok(())
    }

    fn walk(
        &self,
        dir: &Path,
        depth: usize,
        in_assets: bool,
        in_tool_results: bool,
        usage: &mut CategoryUsage,
    ) -> Result<(), WriterError> {
        if depth > MAX_SCAN_DEPTH {
            return Err(WriterError::Journal(JournalError::Corrupt(
                "session root too deep",
            )));
        }
        let project_root = depth == 0
            && self
                .root
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name == ".wisp-chat");
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            let kind = entry.file_type()?;
            if kind.is_symlink() {
                return Err(WriterError::Journal(JournalError::Corrupt(
                    "foreign file in session root",
                )));
            }
            if kind.is_dir() {
                let dir_name = entry.file_name();
                let dir_name = dir_name.to_str();
                if project_root && dir_name.is_some_and(is_project_resource_dir) {
                    continue;
                }
                // Only the root's own `assets` directory carries the
                // assets flag, and only to its direct children: a
                // deeper tree is not the sanctioned asset place.
                let child_assets = depth == 0 && dir_name == Some("assets");
                // Same place rule for offloaded tool results: only the
                // root's own `tool-results` directory carries the flag,
                // and only to its direct children; a deeper tree is not
                // the sanctioned offload place and still refuses.
                let child_tool_results = depth == 0 && dir_name == Some("tool-results");
                self.walk(
                    &entry.path(),
                    depth + 1,
                    child_assets,
                    child_tool_results,
                    usage,
                )?;
                continue;
            }
            let name = entry.file_name();
            let name = name
                .to_str()
                .ok_or(WriterError::Journal(JournalError::Corrupt(
                    "foreign file in session root",
                )))?;
            classify_and_charge(
                name,
                in_assets,
                in_tool_results,
                usage,
                accounted_len(entry.metadata()?.len()),
            )?;
        }
        Ok(())
    }

    pub fn usage(&self) -> CategoryUsage {
        self.usage
    }

    /// Disk usage plus outstanding reservations.
    pub fn total(&self) -> u64 {
        self.usage.total().saturating_add(self.reserved)
    }

    pub fn available(&self) -> u64 {
        self.config.budget_bytes.saturating_sub(self.total())
    }

    /// Reserves `bytes` before any side-effecting admission. Refuses with
    /// `QuotaExceeded` before any I/O when the accounted budget would break.
    pub fn reserve(&mut self, bytes: u64) -> Result<(), WriterError> {
        if bytes > self.available() {
            return Err(WriterError::QuotaExceeded {
                requested: bytes,
                available: self.available(),
            });
        }
        self.reserved = self.reserved.saturating_add(bytes);
        Ok(())
    }

    /// Settles a reservation after I/O: re-reads disk truth, then releases
    /// the reservation (actuals are now measured, not estimated).
    pub fn settle(&mut self, reservation: u64) -> Result<(), WriterError> {
        self.refresh()?;
        self.reserved = self.reserved.saturating_sub(reservation);
        Ok(())
    }

    /// Settles a publication whose complete filesystem transition has
    /// already succeeded. Snapshot publication knows exactly which old
    /// snapshot cost it removed and the accounted size it added; avoiding
    /// a second recursive scan means no fallible quota operation can run
    /// after the new snapshot becomes visible.
    ///
    /// `removed_temp_cost` is the accounted size of any stale
    /// `snap-*.tmp` scratch that the caller discovered on disk and
    /// removed before publishing. Without this debit, `usage.temp`
    /// would overstate `total()` until the next `refresh()` and
    /// shrink `available()` for one cycle after a publish that follows
    /// a prior crash.
    pub fn settle_publication(
        &mut self,
        reservation: u64,
        replaced_snapshot_cost: u64,
        removed_temp_cost: u64,
    ) {
        self.usage.snapshots = self
            .usage
            .snapshots
            .saturating_sub(replaced_snapshot_cost)
            .saturating_add(reservation);
        self.usage.temp = self.usage.temp.saturating_sub(removed_temp_cost);
        self.reserved = self.reserved.saturating_sub(reservation);
    }

    /// Releases a reservation without I/O (rejected or failed admission).
    pub fn release(&mut self, reservation: u64) {
        self.reserved = self.reserved.saturating_sub(reservation);
    }
}
