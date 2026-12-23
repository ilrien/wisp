//! Shared scoring for completion and picker search.

/// The score is a distance, not a count of matches: a match that
/// lands on a word boundary and runs consecutively is close, one that
/// skips over characters is far, and an exact hit is closest of all.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Match {
    /// Lower scores represent tighter matches.
    pub score: i64,
}

/// The score a word-boundary match earns. Ten times the reference's
/// own figure, because every other term here is scaled the same way.
const BOUNDARY_BONUS: i64 = -100;
/// The score a run of consecutive matches earns, and the extra it
/// earns for each further character in the run.
const CONSECUTIVE_BONUS: i64 = -50;
/// The cost of each character skipped between two matches.
const GAP_COST: i64 = 20;
/// The cost of a match's position: a match late in the candidate is
/// further from what was typed than one at its start.
const POSITION_COST: i64 = 1;
/// The score an exact match earns.
const EXACT_BONUS: i64 = -1000;

/// The characters that start a word inside a name: a match right
/// after one of them is close to the start of the word it names.
const BOUNDARY: [char; 6] = [' ', '-', '_', '.', '/', ':'];

/// Match `token` against `candidate`, ignoring case.
///
/// `None` when the candidate does not contain the token's characters
/// in order, or when the token is longer than the candidate: a
/// one-character query matches nearly everything, and a longer token
/// than the candidate cannot be a closer fit than the candidate is.
pub fn fuzzy_match(candidate: &str, token: &str) -> Option<Match> {
    if token.is_empty() {
        return Some(Match { score: 0 });
    }
    let haystack: Vec<char> = candidate.to_lowercase().chars().collect();
    let needle: Vec<char> = token.to_lowercase().chars().collect();
    if needle.len() > haystack.len() {
        return None;
    }
    let mut score = 0i64;
    let mut at = 0usize;
    let mut previous: Option<usize> = None;
    let mut consecutive = 0i64;
    for wanted in &needle {
        let offset = haystack[at..].iter().position(|ch| *ch == *wanted)?;
        let position = at + offset;
        match previous {
            Some(previous) if position == previous + 1 => {
                consecutive += 1;
                score += CONSECUTIVE_BONUS * consecutive;
            }
            Some(previous) => {
                consecutive = 0;
                score += GAP_COST * (position - previous - 1) as i64;
            }
            None => consecutive = 0,
        }
        if position == 0 || BOUNDARY.contains(&haystack[position - 1]) {
            score += BOUNDARY_BONUS;
        }
        score += POSITION_COST * position as i64;
        previous = Some(position);
        at = position + 1;
    }
    if needle.len() == haystack.len() {
        score += EXACT_BONUS;
    }
    // The earliest subsequence can skip over a better contiguous match.
    // Keep the original subsequence score for genuine abbreviations.
    let run_steps = (needle.len() - 1) as i64;
    let run_score = CONSECUTIVE_BONUS * run_steps * (run_steps + 1) / 2;
    for (start, run) in haystack.windows(needle.len()).enumerate() {
        if run != needle {
            continue;
        }
        let positions = needle.len() as i64 * start as i64 + run_steps * (run_steps + 1) / 2;
        let boundary = if start == 0 || BOUNDARY.contains(&haystack[start - 1]) {
            BOUNDARY_BONUS
        } else {
            0
        };
        // A run can itself contain boundaries (e.g. "m-3").
        let internal_boundaries = run[..run.len() - 1]
            .iter()
            .filter(|ch| BOUNDARY.contains(ch))
            .count() as i64;
        let exact = if needle.len() == haystack.len() {
            EXACT_BONUS
        } else {
            0
        };
        score = score.min(
            run_score
                + positions * POSITION_COST
                + boundary
                + internal_boundaries * BOUNDARY_BONUS
                + exact,
        );
    }
    Some(Match { score })
}

/// Adjacent-letter corrections for reasonably specific identifier queries.
pub fn transpositions(token: &str) -> Vec<String> {
    if !(4..=48).contains(&token.len()) || !token.bytes().all(|ch| ch.is_ascii_alphanumeric()) {
        return Vec::new();
    }
    let mut chars: Vec<char> = token.chars().collect();
    let mut variants = Vec::new();
    for left in 0..chars.len() - 1 {
        let right = left + 1;
        if chars[left] != chars[right]
            && chars[left].is_ascii_alphabetic()
            && chars[right].is_ascii_alphabetic()
        {
            chars.swap(left, right);
            variants.push(chars.iter().collect());
            chars.swap(left, right);
        }
    }
    variants
}
