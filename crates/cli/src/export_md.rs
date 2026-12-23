//! Markdown export: the rebuilt transcript as a readable document.
//!
//! The JSONL export is the record; this is the reading of it. It
//! renders the same rebuilt view the session replays at open —
//! every turn, tool call, and approval in journal order — as
//! Markdown: turns as sections, calls with their arguments, status
//! and whole result, approvals and notices as quotes. The renderer
//! reads settled facts, never a clock, so two exports of one
//! journal are byte-identical.

use frontend::view::{Role, SessionView};

/// Renders the rebuilt view as Markdown. `session` names the journal
/// the view was rebuilt from, for the document's heading.
pub fn render_markdown(view: &SessionView, session: &str) -> String {
    let mut out = String::new();
    out.push_str(&format!("# Session {session}\n"));
    for (row, line) in view.lines().iter().enumerate() {
        match line.role {
            Role::User => {
                if line.text.trim().is_empty() {
                    continue;
                }
                out.push_str(&format!("## You\n\n{}\n", line.text.trim_end()));
            }
            Role::Assistant => {
                if line.text.trim().is_empty() {
                    continue;
                }
                out.push_str(&format!("## Wisp\n\n{}\n", line.text.trim_end()));
            }
            Role::Call => render_call(&mut out, view, row, &line.text),
            Role::System => {
                if line.text.trim().is_empty() {
                    continue;
                }
                for text in line.text.lines() {
                    out.push_str(&format!("> {text}\n"));
                }
            }
        }
        out.push('\n');
    }
    out
}

/// Renders one call row: the tool's name, arguments, and outcome
/// from its record, and the whole result fenced. A call row with no
/// record (an admission the journal never carried) renders its own
/// text rather than vanishing: the row happened, even if the facts
/// about it are thin.
/// The fence that outruns a result's own backtick runs.
///
/// A Markdown fence closes on a line of at least as many
/// backticks as the fence has, so the fence must be longer than
/// the longest backtick run the body holds (three at minimum).
/// A fixed one-longer fence still closes early on a result that
/// holds that run.
fn closing_fence(body: &str) -> String {
    let mut longest = 0usize;
    let mut run = 0usize;
    for ch in body.chars() {
        if ch == '`' {
            run += 1;
            longest = longest.max(run);
        } else {
            run = 0;
        }
    }
    "`".repeat((longest + 1).max(3))
}

fn render_call(out: &mut String, view: &SessionView, row: usize, text: &str) {
    let Some(call) = view.calls().iter().find(|call| call.row == row) else {
        let fence = closing_fence(text);
        out.push_str(&format!("### Tool call\n\n{fence}text\n{text}\n{fence}\n"));
        return;
    };
    out.push_str(&format!("### Tool: {}\n\n", call.name));
    if !call.arguments.trim().is_empty() {
        out.push_str(&format!("Arguments: {}\n", call.arguments.trim()));
    }
    out.push_str(&format!("Status: {}", call.status.token()));
    if let Some(took) = call.took {
        out.push_str(&format!(" (took {})", crate::report::format_took(took)));
    }
    out.push('\n');
    if !call.reason.trim().is_empty() {
        out.push_str(&format!("Reason: {}\n", call.reason.trim()));
    }
    if let Some(result) = view.result_text_at(row) {
        // A result that itself holds fences gets a longer one: a
        // fence closes on a line of at least as many backticks, so
        // the fence must outrun the longest backtick run the
        // result holds (three at minimum). A fixed one-longer
        // fence still closes early on a result holding that run.
        let fence = closing_fence(result);
        out.push_str(&format!(
            "\n{fence}output\n{}\n{fence}\n",
            result.trim_end()
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::closing_fence;

    /// The fence must outrun the longest run the body holds: a
    /// fixed one-longer fence closed early on a result holding
    /// four backticks, and a result with six broke even that.
    #[test]
    fn the_fence_outruns_the_longest_backtick_run() {
        assert_eq!(closing_fence("plain"), "```");
        assert_eq!(closing_fence("a `` b"), "```");
        assert_eq!(closing_fence("a ``` b"), "````");
        assert_eq!(closing_fence("a ```` b"), "`````");
        assert_eq!(closing_fence("``````"), "```````");
        assert_eq!(closing_fence("``a```b``"), "````");
    }
}
