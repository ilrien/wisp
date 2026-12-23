//! HTML export: the rebuilt transcript as a standalone document.
//!
//! The Markdown export is the reading; this is the printable one.
//! It renders the same rebuilt view — every turn, tool call, and
//! approval in journal order — as one self-contained HTML file
//! with no external resources, so it opens from disk. The
//! renderer reads settled facts, never a clock, and escapes
//! every transcript byte, so two exports of one journal are
//! byte-identical and transcript markup can never break out of
//! its element.

use frontend::view::{Role, SessionView};

/// Renders the rebuilt view as a standalone HTML document.
/// `session` names the journal the view was rebuilt from, for
/// the document's heading.
pub fn render_html(view: &SessionView, session: &str) -> String {
    let mut out = String::new();
    out.push_str("<!DOCTYPE html>\n<html lang=\"en\">\n<head>\n<meta charset=\"utf-8\">\n<title>");
    escape_into(&mut out, &format!("Session {session}"));
    out.push_str("</title>\n</head>\n<body>\n<h1>");
    escape_into(&mut out, &format!("Session {session}"));
    out.push_str("</h1>\n");
    for (row, line) in view.lines().iter().enumerate() {
        match line.role {
            Role::User => {
                if line.text.trim().is_empty() {
                    continue;
                }
                out.push_str("<section class=\"user\">\n<h2>You</h2>\n<p>");
                escape_into(&mut out, line.text.trim_end());
                out.push_str("</p>\n</section>\n");
            }
            Role::Assistant => {
                if line.text.trim().is_empty() {
                    continue;
                }
                out.push_str("<section class=\"assistant\">\n<h2>Wisp</h2>\n<p>");
                escape_into(&mut out, line.text.trim_end());
                out.push_str("</p>\n</section>\n");
            }
            Role::Call => render_call(&mut out, view, row, &line.text),
            Role::System => {
                if line.text.trim().is_empty() {
                    continue;
                }
                out.push_str("<blockquote>\n");
                for text in line.text.lines() {
                    out.push_str("<p>");
                    escape_into(&mut out, text);
                    out.push_str("</p>\n");
                }
                out.push_str("</blockquote>\n");
            }
        }
    }
    out.push_str("</body>\n</html>\n");
    out
}

/// Renders one call row: the tool's name, arguments, and outcome
/// from its record, and the whole result preformatted. A call row
/// with no record renders its own text rather than vanishing.
fn render_call(out: &mut String, view: &SessionView, row: usize, text: &str) {
    let Some(call) = view.calls().iter().find(|call| call.row == row) else {
        out.push_str("<section class=\"call\">\n<h3>Tool call</h3>\n<pre>");
        escape_into(out, text);
        out.push_str("</pre>\n</section>\n");
        return;
    };
    out.push_str("<section class=\"call\">\n<h3>Tool: ");
    escape_into(out, &call.name);
    out.push_str("</h3>\n<dl>\n");
    if !call.arguments.trim().is_empty() {
        out.push_str("<dt>Arguments</dt>\n<dd>");
        escape_into(out, call.arguments.trim());
        out.push_str("</dd>\n");
    }
    out.push_str("<dt>Status</dt>\n<dd>");
    escape_into(out, call.status.token());
    if let Some(took) = call.took {
        out.push_str(" (took ");
        escape_into(out, &crate::report::format_took(took));
        out.push(')');
    }
    out.push_str("</dd>\n");
    if !call.reason.trim().is_empty() {
        out.push_str("<dt>Reason</dt>\n<dd>");
        escape_into(out, call.reason.trim());
        out.push_str("</dd>\n");
    }
    out.push_str("</dl>\n");
    if let Some(result) = view.result_text_at(row) {
        out.push_str("<pre>");
        escape_into(out, result.trim_end());
        out.push_str("</pre>\n");
    }
    out.push_str("</section>\n");
}

/// Escapes text for element content: `&`, `<`, `>`, and the
/// double quote. Single quotes need no escape in content.
fn escape_into(out: &mut String, text: &str) {
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            _ => out.push(ch),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The golden shape: every role renders in order, and
    /// transcript markup is escaped, never interpreted.
    #[test]
    fn html_export_renders_roles_in_order_and_escapes_markup() {
        let mut view = SessionView::new();
        view.push_user("run <the> tests & \"ship\"");
        view.begin_assistant();
        view.append_chunk("running them now");
        view.push_call("bash/run", "cargo test");
        view.push_system("[approval bash/run] AllowedByAsk");
        let body = render_html(&view, "chat");
        for needle in [
            "<!DOCTYPE html>",
            "<title>Session chat</title>",
            "<h1>Session chat</h1>",
            "<h2>You</h2>",
            "run &lt;the&gt; tests &amp; &quot;ship&quot;",
            "<h2>Wisp</h2>",
            "running them now",
            "Tool: bash/run",
            "cargo test",
            "AllowedByAsk",
            "</html>",
        ] {
            assert!(
                body.contains(needle),
                "the document carries {needle:?}: {body:?}"
            );
        }
        assert!(
            !body.contains("<the>"),
            "transcript markup never renders raw: {body:?}"
        );
        let position = |needle: &str| body.find(needle).expect("present above");
        assert!(
            position("run &lt;the") < position("running them now"),
            "the question precedes the answer: {body:?}"
        );
        assert!(
            position("running them now") < position("Tool: bash/run"),
            "the answer precedes the call: {body:?}"
        );
        assert!(
            position("Tool: bash/run") < position("AllowedByAsk"),
            "the call precedes the approval: {body:?}"
        );
    }
}
