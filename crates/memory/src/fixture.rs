//! Reference/test memory provider (`docs/design/memory-v0.md`).
//!
//! Records every lifecycle call and returns configured recall messages
//! and tools. Tests and custom-provider authors use it to prove the
//! in-process contract without network or external services.

use crate::provider::{
    MemoryMessage, MemoryOperationContext, MemoryProvider, MemoryTool, MemoryToolCallContext,
    MemoryToolsContext, RecallMessage,
};
use std::cell::RefCell;
use std::rc::Rc;

/// One recorded provider call, in order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FixtureCall {
    Recall {
        slot: String,
        operation_id: String,
        scope: String,
        namespace: String,
        source_sequence: Option<u64>,
        input: String,
    },
    Capture {
        slot: String,
        operation_id: String,
        scope: String,
        namespace: String,
        source_sequence: Option<u64>,
        messages: usize,
    },
    Tools {
        slot: String,
        scope: String,
        namespace: String,
    },
    Execute {
        slot: String,
        tool: String,
        args: String,
        operation_id: String,
        source_sequence: Option<u64>,
    },
}

/// Shared fixture state: inspect calls and configure responses.
#[derive(Debug)]
pub struct FixtureState {
    pub calls: Vec<FixtureCall>,
    pub recall_messages: Vec<RecallMessage>,
    pub tools: Vec<MemoryTool>,
    pub captured: Vec<Vec<MemoryMessage>>,
    pub tool_output: String,
    pub recall_error: Option<String>,
    pub capture_error: Option<String>,
    pub tool_error: Option<String>,
}

impl Default for FixtureState {
    fn default() -> Self {
        Self {
            calls: Vec::new(),
            recall_messages: Vec::new(),
            tools: Vec::new(),
            captured: Vec::new(),
            tool_output: "ok".to_string(),
            recall_error: None,
            capture_error: None,
            tool_error: None,
        }
    }
}

/// Fixture provider holding shared [`FixtureState`].
#[derive(Debug, Clone)]
pub struct FixtureProvider {
    state: Rc<RefCell<FixtureState>>,
}

impl FixtureProvider {
    pub fn new(state: Rc<RefCell<FixtureState>>) -> Self {
        Self { state }
    }

    /// Creates a provider with fresh shared state.
    pub fn shared() -> (Self, Rc<RefCell<FixtureState>>) {
        let state = Rc::new(RefCell::new(FixtureState::default()));
        (Self::new(Rc::clone(&state)), state)
    }
}

impl MemoryProvider for FixtureProvider {
    fn recall(&mut self, ctx: &MemoryOperationContext) -> Result<Vec<RecallMessage>, String> {
        let mut state = self.state.borrow_mut();
        state.calls.push(FixtureCall::Recall {
            slot: ctx.slot.clone(),
            operation_id: ctx.operation_id.clone(),
            scope: ctx.scope.key.as_str().to_string(),
            namespace: ctx.namespace.clone(),
            source_sequence: ctx.source_sequence,
            input: ctx.input.clone(),
        });
        if let Some(error) = &state.recall_error {
            return Err(error.clone());
        }
        Ok(state.recall_messages.clone())
    }

    fn capture(&mut self, ctx: &MemoryOperationContext) -> Result<(), String> {
        let mut state = self.state.borrow_mut();
        state.calls.push(FixtureCall::Capture {
            slot: ctx.slot.clone(),
            operation_id: ctx.operation_id.clone(),
            scope: ctx.scope.key.as_str().to_string(),
            namespace: ctx.namespace.clone(),
            source_sequence: ctx.source_sequence,
            messages: ctx.messages.len(),
        });
        if let Some(error) = &state.capture_error {
            return Err(error.clone());
        }
        state.captured.push(ctx.messages.clone());
        Ok(())
    }

    fn tools(&mut self, ctx: &MemoryToolsContext) -> Result<Vec<MemoryTool>, String> {
        let mut state = self.state.borrow_mut();
        state.calls.push(FixtureCall::Tools {
            slot: ctx.slot.clone(),
            scope: ctx.scope.key.as_str().to_string(),
            namespace: ctx.namespace.clone(),
        });
        Ok(state.tools.clone())
    }

    fn execute_tool(
        &mut self,
        ctx: &MemoryToolCallContext,
        tool: &str,
        args: &[u8],
    ) -> Result<Vec<u8>, String> {
        let mut state = self.state.borrow_mut();
        state.calls.push(FixtureCall::Execute {
            slot: ctx.slot.clone(),
            tool: tool.to_string(),
            args: String::from_utf8_lossy(args).into_owned(),
            operation_id: ctx.operation_id.clone(),
            source_sequence: ctx.source_sequence,
        });
        if let Some(error) = &state.tool_error {
            return Err(error.clone());
        }
        Ok(state.tool_output.clone().into_bytes())
    }
}
