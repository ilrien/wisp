//! Opt-in built-in `tool/agent`: model-facing delegation to a declared
//! subagent specialist (`docs/design/subagent-specialists-v0.md`).
//!
//! Disabled unless the user config enables `tools.builtins = agent`. The
//! delegation call itself runs through the ordinary catalog, hard-deny,
//! approval, hook, and journal path as every host tool. It reuses the
//! journaled handoff coordinator through the supervised worker path
//! (`fanoutlib` + `wisp worker --agent <name>`): one `Spawned` request in
//! the parent journal, one child session and journal, exactly one
//! terminal, and the result read back from that terminal.

use crate::fanout::WorkerLaunch;
use fanoutlib::{StopFlag, WorkerOutcome, WorkerSpec};
use provider::JVal;
use std::cell::Cell;
use std::collections::BTreeSet;
use std::path::Path;
use std::rc::Rc;

/// The optional built-in host tool shipped by this module.
pub(crate) const TOOL: &str = "tool/agent";
/// The `tools.builtins` name that enables this capability.
pub(crate) const BUILTIN_NAME: &str = config::BUILTIN_AGENT;
/// Provider-facing description; kept short because it rides every
/// request whenever the optional built-in is enabled.
pub(crate) const TOOL_DESCRIPTION: &str = "delegate one bounded task to a declared subagent specialist in its own fresh child session; takes the specialist name and the task prompt, runs the child under its own instructions/tools/model and bounds, journals the handoff request and terminal, and returns the child's result; delegation is not an approval boundary, the child runs with the operator's ambient authority under its own policy path";
/// Most delegated children one session may have in flight at once.
pub(crate) const MAX_CONCURRENT_DELEGATIONS: usize = 4;

/// One validated `tool/agent` call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DelegationRequest {
    /// The declared specialist to run.
    pub agent: String,
    /// The task prompt the child receives as its fresh context.
    pub task: String,
}

fn field<'a>(fields: &'a [(String, JVal)], key: &str) -> Option<&'a JVal> {
    fields
        .iter()
        .find(|(name, _)| name == key)
        .map(|(_, value)| value)
}

/// Parses and validates the tool's JSON arguments.
pub(crate) fn parse_request(args: &[u8]) -> Result<DelegationRequest, String> {
    let value =
        provider::parse_json(args).map_err(|_| "agent requires a JSON object".to_string())?;
    let JVal::Obj(fields) = value else {
        return Err("agent requires a JSON object".to_string());
    };
    let mut seen = BTreeSet::new();
    for (key, _) in &fields {
        if !seen.insert(key.as_str()) {
            return Err(format!("duplicate field {key:?}"));
        }
    }
    for (key, _) in &fields {
        if key.as_str() != "agent" && key.as_str() != "task" {
            return Err(format!("unknown field {key:?}; agent takes agent and task"));
        }
    }
    let agent = field(&fields, "agent")
        .and_then(JVal::as_str)
        .ok_or_else(|| "agent must be a string".to_string())?;
    let task = field(&fields, "task")
        .and_then(JVal::as_str)
        .ok_or_else(|| "task must be a string".to_string())?;
    if task.trim().is_empty() {
        return Err("task must be a non-empty string".to_string());
    }
    if task.len() > subagents::MAX_INPUT_BYTES {
        return Err(format!(
            "task is {} bytes, over the {}-byte handoff input cap",
            task.len(),
            subagents::MAX_INPUT_BYTES
        ));
    }
    Ok(DelegationRequest {
        agent: agent.to_string(),
        task: task.to_string(),
    })
}

/// Tracks how many delegated children this session has in flight.
#[derive(Debug, Clone)]
pub(crate) struct DelegationSlots {
    active: Rc<Cell<usize>>,
    limit: usize,
}

impl DelegationSlots {
    pub(crate) fn new(limit: usize) -> Self {
        Self {
            active: Rc::new(Cell::new(0)),
            limit,
        }
    }

    /// Acquires one child slot, refusing when the concurrent bound is
    /// already reached. The guard releases the slot on drop.
    pub(crate) fn try_acquire(&self) -> Result<DelegationGuard, String> {
        let active = self.active.get();
        if active >= self.limit {
            return Err(format!(
                "too many concurrent delegated children (limit {}); wait for one to finish",
                self.limit
            ));
        }
        self.active.set(active + 1);
        Ok(DelegationGuard {
            active: Rc::clone(&self.active),
        })
    }

    #[cfg(test)]
    pub(crate) fn active(&self) -> usize {
        self.active.get()
    }
}

/// One held child slot; dropping it releases the count.
#[derive(Debug)]
pub(crate) struct DelegationGuard {
    active: Rc<Cell<usize>>,
}

impl Drop for DelegationGuard {
    fn drop(&mut self) {
        self.active.set(self.active.get().saturating_sub(1));
    }
}

/// Resolves and validates one specialist declaration in the project.
pub(crate) fn specialist_for(
    project_dir: &Path,
    name: &str,
) -> Result<crate::agents::SpecialistDef, String> {
    let index = crate::agents::project_agent_index(project_dir);
    let def = index
        .get(name)
        .ok_or_else(|| format!("unknown specialist `{name}`"))?;
    crate::agents::AgentIndex::validate(def)?;
    match &def.specialist {
        Some(Ok(specialist)) => Ok(specialist.clone()),
        Some(Err(error)) => Err(error.clone()),
        None => Err(format!(
            "agent `{}` is not a declared specialist (@specialist header)",
            def.name
        )),
    }
}

fn shape_result(agent: &str, child: &str, output: &[u8]) -> String {
    let text = String::from_utf8_lossy(output);
    format!(
        "{{\"agent\":{},\"child\":{},\"output\":{}}}",
        provider::esc(agent),
        provider::esc(child),
        provider::esc(&text)
    )
}

fn failure_reason(outcome: &WorkerOutcome) -> String {
    match outcome {
        WorkerOutcome::Completed { .. } => String::new(),
        WorkerOutcome::Failed { reason }
        | WorkerOutcome::Unknown { reason }
        | WorkerOutcome::Unsettled { reason } => reason.clone(),
    }
}

fn child_output(session_root: &Path, child: &str) -> Result<Vec<u8>, String> {
    let session = corelib::SessionId::new(child.to_string())
        .map_err(|error| format!("delegated child identity {child:?}: {error}"))?;
    let dir = session_root
        .join(fanoutlib::HANDOFF_DIR)
        .join("children")
        .join(child);
    let records = subagents::read_records(&dir, &session)
        .map_err(|error| format!("delegated child `{child}` journal: {error}"))?;
    records
        .into_iter()
        .rev()
        .find_map(|record| match record {
            subagents::HandoffRecord::ChildCompleted { output, .. } => Some(output),
            _ => None,
        })
        .ok_or_else(|| format!("delegated child `{child}` has no completed terminal"))
}

/// Delegates one task to a declared specialist through the supervised
/// single-worker handoff path, polling `live` so an operator cancel raises
/// the fan-out stop flag.
pub(crate) fn delegate(
    project_dir: &Path,
    session_root: &Path,
    request: &DelegationRequest,
    slots: &DelegationSlots,
    live: &mut dyn FnMut() -> bool,
) -> Result<String, String> {
    specialist_for(project_dir, &request.agent)?;
    let _guard = slots.try_acquire()?;
    let launch = WorkerLaunch::default_launch_for_agent(&request.agent)?;
    let spec = WorkerSpec {
        name: request.agent.clone(),
        task: request.task.as_bytes().to_vec(),
        context: Vec::new(),
    };
    let stop = StopFlag::new();
    let root = session_root.to_path_buf();
    let stop_for_thread = stop.clone();
    let handle = std::thread::Builder::new()
        .name("agent-delegation".into())
        .spawn(move || crate::fanout::run(&root, &launch, &[spec], &stop_for_thread, false))
        .map_err(|error| format!("delegation: cannot start worker thread: {error}"))?;
    while !handle.is_finished() {
        if live() {
            stop.raise();
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let report = handle
        .join()
        .map_err(|_| "delegation: worker thread panicked".to_string())??;
    let result = report
        .results
        .first()
        .ok_or_else(|| "delegation: the fan-out produced no worker result".to_string())?;
    match &result.outcome {
        WorkerOutcome::Completed { .. } => {
            let output = child_output(session_root, &result.child_session)?;
            Ok(shape_result(&request.agent, &result.child_session, &output))
        }
        outcome => Err(format!(
            "delegated child `{}` failed: {}",
            result.child_session,
            failure_reason(outcome)
        )),
    }
}

/// Runs the tool: parse, validate, and delegate. Owner identity is the
/// child's; this function returns the tool result text.
pub(crate) fn run(
    project_dir: &Path,
    session_root: &Path,
    slots: &DelegationSlots,
    live: &mut dyn FnMut() -> bool,
    args: &[u8],
) -> Result<String, String> {
    let request = parse_request(args)?;
    delegate(project_dir, session_root, &request, slots, live)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_agent_and_task_and_refuses_everything_else() {
        let parsed = parse_request(br#"{"agent":"researcher","task":"Find the gap."}"#)
            .expect("a valid delegation parses");
        assert_eq!(parsed.agent, "researcher");
        assert_eq!(parsed.task, "Find the gap.");
        for (args, reason) in [
            (r#"{"agent":"researcher"}"#, "task must be a string"),
            (r#"{"task":"Find the gap."}"#, "agent must be a string"),
            (r#"{"agent":"researcher","task":"  "}"#, "non-empty"),
            (
                r#"{"agent":"researcher","task":"x","extra":1}"#,
                "unknown field",
            ),
            (
                r#"{"agent":"researcher","agent":"other","task":"x"}"#,
                "duplicate field",
            ),
            (
                r#"{"agent":"researcher","task":"x","task":"y"}"#,
                "duplicate field",
            ),
            (r#"{"agent":1,"task":"x"}"#, "agent must be a string"),
            ("[]", "JSON object"),
        ] {
            let error = parse_request(args.as_bytes()).expect_err("refused");
            assert!(error.contains(reason), "{args} names {reason}: {error}");
        }
        let big = format!(
            "{{\"agent\":\"researcher\",\"task\":\"{}\"}}",
            "x".repeat(subagents::MAX_INPUT_BYTES + 1)
        );
        assert!(parse_request(big.as_bytes())
            .expect_err("over-cap task refused")
            .contains("handoff input cap"));
    }

    #[test]
    fn concurrent_child_slots_refuse_past_the_limit_and_release_on_drop() {
        let slots = DelegationSlots::new(1);
        let guard = slots.try_acquire().expect("first child fits");
        assert_eq!(slots.active(), 1);
        let error = slots
            .try_acquire()
            .expect_err("second concurrent child refused");
        assert!(
            error.contains("too many concurrent delegated children"),
            "{error}"
        );
        drop(guard);
        assert_eq!(slots.active(), 0);
        slots.try_acquire().expect("slot released on drop");
    }

    #[test]
    fn specialist_resolution_refuses_unknown_and_non_specialist_agents() {
        let root = testsupport::scratch::scratch("wisp-agent-tool-specialist");
        let agents = root.as_path().join(".wisp-chat").join("agents");
        std::fs::create_dir_all(&agents).expect("agents dir");
        std::fs::write(
            agents.join("researcher.md"),
            "# researcher\n> @specialist: {\"description\":\"Investigates.\"}\n---\nBe careful.\n",
        )
        .expect("specialist writes");
        std::fs::write(
            agents.join("reviewer.md"),
            "# reviewer\n> Reviews diffs.\n---\nRead diffs.\n",
        )
        .expect("brief writes");
        let specialist =
            specialist_for(root.as_path(), "researcher").expect("declared specialist resolves");
        assert_eq!(specialist.description, "Investigates.");
        let error =
            specialist_for(root.as_path(), "reviewer").expect_err("brief is not a delegate");
        assert!(error.contains("not a declared specialist"), "{error}");
        let error = specialist_for(root.as_path(), "stranger").expect_err("unknown refused");
        assert!(error.contains("unknown specialist"), "{error}");
    }
}
