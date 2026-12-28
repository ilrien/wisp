//! Offline tests for memory slots, providers, scope isolation, labeled
//! user-message injection, provider tool admission, custom-provider
//! lifecycle, and provenance receipts (`docs/design/memory-v0.md`).

use memory::{
    fnv1a_128_hex, parse_declaration, read_receipts, receipts_dir, scope_key, FileProvider,
    FixtureCall, FixtureProvider, FixtureState, MemoryConfig, MemoryJournal, MemoryMessage,
    MemoryOperationContext, MemoryProvider, MemoryReceipt, MemoryRuntime, MemoryScope,
    MemorySource, MemoryTool, MemoryToolCallContext, MemoryToolsContext, Phase, ProviderRegistry,
    RecallMessage, ScopeKey, SlotDeclaration, SlotSet, DOCUMENT_MESSAGE_ID, MAX_CAPTURE_BYTES,
    MAX_CAPTURE_MESSAGES, MAX_DOCUMENT_BYTES, MAX_ENTRY_BYTES, MAX_RECALL_MESSAGE_BYTES,
    MAX_RECALL_TOTAL_BYTES, REMOVE_TOOL, SAVE_TOOL,
};
use pluginapi::approval::{
    ApprovalGate, ApprovalPolicy, ParamField, ParamKind, ParamSchema, PolicyRule,
};
use provider::ChatRole;
use std::cell::RefCell;
use std::fs::OpenOptions;
use std::path::{Path, PathBuf};
use std::rc::Rc;

fn scratch(tag: &str) -> testsupport::scratch::Scratch {
    testsupport::scratch::scratch(&format!("wisp-memory-{tag}"))
}

fn declare(name: &str, provider: &str, extra: &str) -> SlotDeclaration {
    let text = format!("---\nname: {name}\nprovider: {provider}\n{extra}---\nNotes only.\n");
    parse_declaration(Path::new(&format!("{name}.md")), &text).expect("test slot declaration")
}

fn set(slots: Vec<SlotDeclaration>) -> SlotSet {
    SlotSet { slots }
}

fn project_slot(name: &str, provider: &str, extra: &str) -> SlotSet {
    set(vec![declare(name, provider, extra)])
}

fn recall_ctx(scope: &MemoryScope) -> MemoryOperationContext {
    MemoryOperationContext {
        phase: Phase::TurnStarted,
        slot: "notes".to_string(),
        namespace: scope.namespace.clone(),
        scope: scope.clone(),
        session: "chat".to_string(),
        turn: 1,
        operation_id: "chat:1:turn.started:notes".to_string(),
        input: "hello".to_string(),
        messages: vec![MemoryMessage::user("hello")],
        source_sequence: Some(42),
        supersede: memory::Supersede::Hide,
    }
}

fn tool_ctx(scope: &MemoryScope) -> MemoryToolCallContext {
    MemoryToolCallContext {
        slot: "notes".to_string(),
        namespace: scope.namespace.clone(),
        scope: scope.clone(),
        session: "chat".to_string(),
        turn: 1,
        operation_id: "chat:1:tool:notes:save_memory".to_string(),
        source_sequence: Some(42),
    }
}

fn fixture_registry(
    store_root: &Path,
) -> (
    ProviderRegistry,
    Rc<RefCell<FixtureState>>,
    Rc<std::cell::Cell<usize>>,
) {
    let mut registry = ProviderRegistry::new(store_root);
    let state = Rc::new(RefCell::new(FixtureState::default()));
    let created = Rc::new(std::cell::Cell::new(0));
    let state_for_factory = Rc::clone(&state);
    let created_for_factory = Rc::clone(&created);
    registry
        .register("fixture", move || {
            created_for_factory.set(created_for_factory.get() + 1);
            Box::new(FixtureProvider::new(Rc::clone(&state_for_factory)))
        })
        .expect("fixture registers");
    (registry, state, created)
}

fn echo_tool() -> MemoryTool {
    MemoryTool {
        name: "echo".to_string(),
        description: "Echo a note back".to_string(),
        params: ParamSchema {
            required: vec![ParamField {
                name: "text".to_string(),
                kind: ParamKind::String,
            }],
            optional: Vec::new(),
        },
    }
}

#[test]
fn file_provider_roundtrip_duplicate_remove_and_bounds() {
    let store = scratch("file-roundtrip");
    let mut provider = FileProvider::new(store.as_path());
    let scope = MemoryScope {
        key: scope_key("notes", "project"),
        namespace: "notes".to_string(),
    };
    let tools_ctx = MemoryToolsContext {
        slot: "notes".to_string(),
        namespace: "notes".to_string(),
        scope: scope.clone(),
        session: "chat".to_string(),
    };
    let names: Vec<String> = provider
        .tools(&tools_ctx)
        .expect("tools")
        .into_iter()
        .map(|tool| tool.name)
        .collect();
    assert_eq!(names, vec![SAVE_TOOL.to_string(), REMOVE_TOOL.to_string()]);
    assert!(
        provider
            .recall(&recall_ctx(&scope))
            .expect("recall")
            .is_empty(),
        "an absent document recalls nothing"
    );

    let call = tool_ctx(&scope);
    let saved = provider
        .execute_tool(&call, SAVE_TOOL, br#"{"text":"alpha"}"#)
        .expect("saves");
    assert_eq!(
        String::from_utf8_lossy(&saved),
        "{\"saved\":true,\"id\":1,\"duplicate\":false}"
    );
    let duplicate = provider
        .execute_tool(&call, SAVE_TOOL, br#"{"text":" alpha "}"#)
        .expect("duplicate is a no-op");
    assert_eq!(
        String::from_utf8_lossy(&duplicate),
        "{\"saved\":false,\"id\":1,\"duplicate\":true}"
    );
    let saved = provider
        .execute_tool(&call, SAVE_TOOL, br#"{"text":"beta"}"#)
        .expect("saves second");
    assert_eq!(
        String::from_utf8_lossy(&saved),
        "{\"saved\":true,\"id\":2,\"duplicate\":false}"
    );
    let recalled = provider.recall(&recall_ctx(&scope)).expect("recalls");
    assert_eq!(recalled.len(), 1, "one whole-document recall message");
    assert_eq!(recalled[0].id.as_deref(), Some(DOCUMENT_MESSAGE_ID));
    assert!(
        recalled[0].content.contains("1. alpha"),
        "{}",
        recalled[0].content
    );
    assert!(
        recalled[0].content.contains("2. beta"),
        "{}",
        recalled[0].content
    );
    assert!(
        recalled[0].content.contains("(source: chat@42)"),
        "entry cites its source: {}",
        recalled[0].content
    );
    assert!(
        !store.as_path().join("facts.log").exists(),
        "legacy log is untouched"
    );

    let removed = provider
        .execute_tool(&call, REMOVE_TOOL, br#"{"id":1}"#)
        .expect("removes");
    assert_eq!(
        String::from_utf8_lossy(&removed),
        "{\"removed\":true,\"id\":1}"
    );
    let recalled = provider.recall(&recall_ctx(&scope)).expect("recalls");
    assert!(
        !recalled[0].content.contains("alpha"),
        "{}",
        recalled[0].content
    );
    assert!(
        recalled[0].content.contains("beta"),
        "{}",
        recalled[0].content
    );
    let missing = provider
        .execute_tool(&call, REMOVE_TOOL, br#"{"id":99}"#)
        .expect_err("unknown id refuses");
    assert!(missing.contains("no memory entry #99"), "{missing}");
    provider
        .execute_tool(&call, REMOVE_TOOL, br#"{"id":2}"#)
        .expect("removes last");
    let empty = provider
        .recall(&recall_ctx(&scope))
        .expect("recalls empty doc");
    assert!(
        empty[0].content.contains("(no saved entries)"),
        "{}",
        empty[0].content
    );
    assert_eq!(empty[0].id.as_deref(), Some(DOCUMENT_MESSAGE_ID));

    let empty_text = provider
        .execute_tool(&call, SAVE_TOOL, br#"{"text":"   "}"#)
        .expect_err("empty refuses");
    assert!(empty_text.contains("empty"), "{empty_text}");
    let long_text = provider
        .execute_tool(
            &call,
            SAVE_TOOL,
            format!("{{\"text\":\"{}\"}}", "x".repeat(MAX_ENTRY_BYTES + 1)).as_bytes(),
        )
        .expect_err("over-cap entry refuses");
    assert!(long_text.contains("cap"), "{long_text}");
    let bad_args = provider
        .execute_tool(&call, SAVE_TOOL, br#"{"text":"ok","extra":1}"#)
        .expect_err("unknown field refuses");
    assert!(bad_args.contains("only `text`"), "{bad_args}");
}

#[test]
fn file_provider_document_caps_corruption_and_lock_contention() {
    let store = scratch("file-caps");
    let root = store.as_path();
    let key = scope_key("notes", "project");
    let scope = MemoryScope {
        key: key.clone(),
        namespace: "notes".to_string(),
    };
    let path = root
        .join("file")
        .join(format!("{}.json", fnv1a_128_hex(key.as_str().as_bytes())));
    std::fs::create_dir_all(path.parent().expect("file dir")).expect("create file dir");

    let oversized_entries: String = (1..=513)
        .map(|id| format!("{{\"id\":{id},\"text\":\"x\"}}"))
        .collect::<Vec<_>>()
        .join(",");
    std::fs::write(
        &path,
        format!("{{\"v\":1,\"next_id\":514,\"entries\":[{oversized_entries}]}}"),
    )
    .expect("write oversized doc");
    let mut provider = FileProvider::new(root);
    let error = provider
        .recall(&recall_ctx(&scope))
        .expect_err("over-cap entries refuse");
    assert!(error.contains("exceeds 512 entries"), "{error}");

    std::fs::write(&path, "not json").expect("write corrupt doc");
    let error = provider
        .recall(&recall_ctx(&scope))
        .expect_err("corrupt doc refuses");
    assert!(error.contains("corrupt"), "{error}");

    std::fs::write(&path, vec![b'x'; MAX_DOCUMENT_BYTES + 1]).expect("write huge doc");
    let error = provider
        .recall(&recall_ctx(&scope))
        .expect_err("oversized doc refuses");
    assert!(error.contains("exceeds"), "{error}");

    let _ = std::fs::remove_file(&path);
    let lock_path = path.with_extension("lock");
    let lock_file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&lock_path)
        .expect("open lock");
    lock_file.try_lock().expect("test holds lock");
    let call = tool_ctx(&scope);
    let error = provider
        .execute_tool(&call, SAVE_TOOL, br#"{"text":"blocked"}"#)
        .expect_err("held lock refuses");
    assert!(error.contains("retry"), "{error}");
    drop(lock_file);
    let saved = provider
        .execute_tool(&call, SAVE_TOOL, br#"{"text":"after unlock"}"#)
        .expect("saves after unlock");
    assert!(String::from_utf8_lossy(&saved).contains("\"saved\":true"));

    // A document whose encoded entries would exceed the 64 KiB cap is
    // refused without writing or truncating.
    let mut fill = FileProvider::new(root.join("fill"));
    let fill_scope = MemoryScope {
        key: scope_key("notes", "fill"),
        namespace: "notes".to_string(),
    };
    let fill_call = tool_ctx(&fill_scope);
    let big = "y".repeat(MAX_ENTRY_BYTES);
    let mut refused = false;
    for index in 0..64 {
        let args = format!("{{\"text\":\"{index}{}\"}}", &big[..MAX_ENTRY_BYTES - 4]);
        match fill.execute_tool(&fill_call, SAVE_TOOL, args.as_bytes()) {
            Ok(_) => {}
            Err(error) => {
                assert!(error.contains("exceed"), "{error}");
                refused = true;
                break;
            }
        }
    }
    assert!(refused, "document cap must refuse before unbounded growth");
}

#[test]
fn file_provider_scope_keys_partition_documents() {
    let store = scratch("file-scope");
    let root = store.as_path();
    let key_a = scope_key("notes", "project-a");
    let key_b = scope_key("notes", "project-b");
    assert_ne!(key_a, key_b);
    assert_ne!(key_a.as_str(), key_b.as_str());
    assert!(key_a.as_str().starts_with("v1:"));
    assert_eq!(key_a.as_str().len(), 3 + 32);
    assert!(!key_a.as_str().contains("project-a"));
    assert!(!key_a.as_str().contains("notes"));
    assert_ne!(
        scope_key("notes", "project-a"),
        scope_key("other", "project-a")
    );

    let mut provider = FileProvider::new(root);
    let scope_a = MemoryScope {
        key: key_a,
        namespace: "notes".to_string(),
    };
    let scope_b = MemoryScope {
        key: key_b,
        namespace: "notes".to_string(),
    };
    provider
        .execute_tool(&tool_ctx(&scope_a), SAVE_TOOL, br#"{"text":"only-a"}"#)
        .expect("saves a");
    assert!(
        provider
            .recall(&recall_ctx(&scope_b))
            .expect("recall b")
            .is_empty(),
        "another scope key never sees the document"
    );
    provider
        .execute_tool(&tool_ctx(&scope_b), SAVE_TOOL, br#"{"text":"only-b"}"#)
        .expect("saves b");
    let a = provider.recall(&recall_ctx(&scope_a)).expect("recall a");
    let b = provider.recall(&recall_ctx(&scope_b)).expect("recall b");
    assert!(a[0].content.contains("only-a") && !a[0].content.contains("only-b"));
    assert!(b[0].content.contains("only-b") && !b[0].content.contains("only-a"));
}

#[test]
fn runtime_fixture_lifecycle_injects_labeled_user_messages_and_dispatches_tools() {
    let scratch_dir = scratch("fixture-lifecycle");
    let project = scratch_dir.as_path().join("project");
    std::fs::create_dir_all(&project).expect("project dir");
    let store_root = scratch_dir.as_path().join("memory");
    let (registry, state, created) = fixture_registry(&store_root);
    {
        let mut fixture = state.borrow_mut();
        fixture.tools.push(echo_tool());
        fixture.recall_messages = vec![RecallMessage::new("remembered thing")
            .with_id("fact-1")
            .with_source(MemorySource::new("chat", Some(7)))];
        fixture.tool_output = "tool-ok".to_string();
    }
    let declarations = project_slot("notes", "fixture", "description: Notes slot\n");
    let config = MemoryConfig::new("chat", &project, &store_root);
    let mut runtime = MemoryRuntime::resolve(&declarations, &config, &registry).expect("resolves");
    assert_eq!(
        created.get(),
        1,
        "one provider constructed for one active slot"
    );
    assert_eq!(runtime.slot_names(), vec!["notes".to_string()]);
    assert_eq!(runtime.tool_names(), vec!["notes__echo".to_string()]);
    assert!(runtime.owns_tool("notes__echo"));
    assert!(!runtime.owns_tool("echo"));

    let scope = {
        let state = state.borrow();
        let FixtureCall::Tools {
            slot,
            scope,
            namespace,
        } = &state.calls[0]
        else {
            panic!("bind calls tools(): {:?}", state.calls);
        };
        assert_eq!(slot, "notes");
        assert_eq!(namespace, "notes");
        assert!(scope.starts_with("v1:"));
        MemoryScope {
            key: ScopeKey::new(scope.clone()),
            namespace: namespace.clone(),
        }
    };

    let messages = vec![MemoryMessage::user("hi there")];
    let turn = memory::TurnContext::new("chat", 1, "hi there", messages.clone(), Some(7));
    runtime.begin_turn(turn.clone()).expect("recall succeeds");
    {
        let state = state.borrow();
        let FixtureCall::Recall {
            slot,
            operation_id,
            scope: call_scope,
            namespace,
            source_sequence,
            input,
        } = &state.calls[1]
        else {
            panic!("begin_turn calls recall: {:?}", state.calls);
        };
        assert_eq!(slot, "notes");
        assert_eq!(operation_id, "chat:1:turn.started:notes");
        assert_eq!(call_scope, scope.key.as_str());
        assert_eq!(namespace, "notes");
        assert_eq!(*source_sequence, Some(7));
        assert_eq!(input, "hi there");
    }
    let injected = runtime.injected_messages();
    assert_eq!(injected.len(), 1);
    assert_eq!(
        injected[0].role,
        ChatRole::User,
        "recalled content is never system"
    );
    assert_eq!(
        injected[0].content,
        "<recalled-memory slot=\"notes\" namespace=\"notes\" id=\"fact-1\" source=\"chat@7\">\nremembered thing\n</recalled-memory>"
    );
    assert_ne!(injected[0].role, ChatRole::System);

    let output = runtime
        .execute_tool("notes__echo", br#"{"text":"x"}"#)
        .expect("tool executes");
    assert_eq!(output, b"tool-ok");
    {
        let state = state.borrow();
        let FixtureCall::Execute {
            tool,
            args,
            operation_id,
            source_sequence,
            ..
        } = state.calls.last().expect("execute recorded")
        else {
            panic!("tool call recorded: {:?}", state.calls);
        };
        assert_eq!(tool, "echo");
        assert_eq!(args, "{\"text\":\"x\"}");
        assert_eq!(operation_id, "chat:1:tool:notes:echo");
        assert_eq!(*source_sequence, Some(7));
    }
    let unknown = runtime
        .execute_tool("notes__nope", b"{}")
        .expect_err("unknown tool refuses");
    assert!(unknown.contains("unknown memory tool"), "{unknown}");
    let unqualified = runtime
        .execute_tool("echo", b"{}")
        .expect_err("unqualified tool refuses");
    assert!(unqualified.contains("unknown memory tool"), "{unqualified}");

    let finished = vec![
        MemoryMessage::user("hi there"),
        MemoryMessage::assistant("hello back"),
    ];
    let capture_turn = memory::TurnContext::new("chat", 1, "hi there", finished.clone(), Some(8));
    runtime
        .capture_turn(&capture_turn, &finished)
        .expect("capture succeeds");
    {
        let state = state.borrow();
        let FixtureCall::Capture {
            operation_id,
            source_sequence,
            messages,
            ..
        } = state.calls.last().expect("capture recorded")
        else {
            panic!("capture recorded: {:?}", state.calls);
        };
        assert_eq!(operation_id, "chat:1:turn.completed:notes");
        assert_eq!(*source_sequence, Some(8));
        assert_eq!(*messages, 2);
        assert_eq!(state.captured.len(), 1);
        assert_eq!(state.captured[0], finished);
    }

    // A recall failure fails the turn before the model call and keeps the
    // earlier recalled set; a capture failure reports after the turn.
    state.borrow_mut().recall_error = Some("store down".to_string());
    let error = runtime
        .begin_turn(memory::TurnContext::new(
            "chat",
            2,
            "again",
            vec![MemoryMessage::user("again")],
            Some(9),
        ))
        .expect_err("recall failure surfaces");
    assert!(
        error.contains("notes") && error.contains("store down"),
        "{error}"
    );
    assert_eq!(runtime.recalled().len(), 1, "earlier recall stays intact");
    assert_eq!(runtime.recalled()[0].content, "remembered thing");
    state.borrow_mut().recall_error = None;
    runtime
        .begin_turn(memory::TurnContext::new(
            "chat",
            2,
            "again",
            vec![MemoryMessage::user("again")],
            Some(9),
        ))
        .expect("recall recovers");
    state.borrow_mut().capture_error = Some("write refused".to_string());
    let error = runtime
        .capture_turn(&capture_turn, &finished)
        .expect_err("capture failure surfaces");
    assert!(error.contains("write refused"), "{error}");
    assert_eq!(
        runtime.recalled().len(),
        1,
        "failed capture does not touch recall"
    );
}

#[test]
fn runtime_tool_outside_turn_refuses_and_capture_context_is_bounded() {
    let scratch_dir = scratch("fixture-bounds");
    let project = scratch_dir.as_path().join("project");
    std::fs::create_dir_all(&project).expect("project dir");
    let store_root = scratch_dir.as_path().join("memory");
    let (registry, state, _) = fixture_registry(&store_root);
    state.borrow_mut().tools.push(echo_tool());
    let declarations = project_slot("notes", "fixture", "");
    let config = MemoryConfig::new("chat", &project, &store_root);
    let mut runtime = MemoryRuntime::resolve(&declarations, &config, &registry).expect("resolves");
    let error = runtime
        .execute_tool("notes__echo", b"{}")
        .expect_err("no active turn");
    assert!(error.contains("outside a started turn"), "{error}");

    runtime
        .begin_turn(memory::TurnContext::new(
            "chat",
            1,
            "many",
            vec![MemoryMessage::user("many")],
            None,
        ))
        .expect("turn starts");
    let mut many = Vec::new();
    for index in 0..MAX_CAPTURE_MESSAGES + 10 {
        many.push(MemoryMessage::user(format!("message-{index}")));
    }
    let over = "é".repeat(MAX_CAPTURE_BYTES / 2 + 100);
    many.push(MemoryMessage::assistant(over));
    let capture_ctx = memory::TurnContext::new("chat", 1, "many", many.clone(), None);
    runtime
        .capture_turn(&capture_ctx, &many)
        .expect("capture bounds instead of failing");
    let state = state.borrow();
    let captured = &state.captured[0];
    assert!(
        captured.len() <= MAX_CAPTURE_MESSAGES,
        "capture has {} messages",
        captured.len()
    );
    let bytes: usize = captured.iter().map(|message| message.content.len()).sum();
    assert!(
        bytes <= MAX_CAPTURE_BYTES,
        "capture carries {bytes} bytes over cap"
    );
    assert!(
        captured
            .last()
            .is_some_and(|message| message.content.is_char_boundary(0)
                && std::str::from_utf8(message.content.as_bytes()).is_ok()),
        "UTF-8 truncation keeps valid text"
    );
}

#[test]
fn scope_off_skips_provider_and_never_falls_back() {
    let scratch_dir = scratch("scope-off");
    let project = scratch_dir.as_path().join("project");
    std::fs::create_dir_all(&project).expect("project dir");
    let store_root = scratch_dir.as_path().join("memory");
    let (registry, state, created) = fixture_registry(&store_root);
    state.borrow_mut().tools.push(echo_tool());
    state
        .borrow_mut()
        .recall_messages
        .push(RecallMessage::new("should never appear"));
    let declarations = project_slot("notes", "fixture", "scope: none\n");
    let config = MemoryConfig::new("chat", &project, &store_root);
    let mut runtime = MemoryRuntime::resolve(&declarations, &config, &registry).expect("resolves");
    assert_eq!(created.get(), 0, "an off slot constructs no provider");
    assert!(!runtime.has_slots());
    assert!(runtime.tool_names().is_empty());
    runtime
        .begin_turn(memory::TurnContext::new(
            "chat",
            1,
            "hi",
            vec![MemoryMessage::user("hi")],
            Some(1),
        ))
        .expect("off slot recall is a no-op");
    assert!(runtime.injected_messages().is_empty());
    assert!(state.borrow().calls.is_empty(), "provider was never called");
    assert!(
        runtime.execute_tool("notes__echo", b"{}").is_err(),
        "off slot exposes no tools"
    );
    runtime
        .capture_turn(
            &memory::TurnContext::new("chat", 1, "hi", Vec::new(), None),
            &[MemoryMessage::user("hi")],
        )
        .expect("off slot capture is a no-op");
    assert!(state.borrow().calls.is_empty());
    assert!(
        !store_root.exists(),
        "off slot writes nothing under the memory directory"
    );
}

#[test]
fn runtime_scope_keys_isolate_projects_sharing_a_store_root() {
    let scratch_dir = scratch("runtime-scope");
    let project_a = scratch_dir.as_path().join("a");
    let project_b = scratch_dir.as_path().join("b");
    std::fs::create_dir_all(&project_a).expect("project a");
    std::fs::create_dir_all(&project_b).expect("project b");
    let store_root = scratch_dir.as_path().join("memory");
    let registry = ProviderRegistry::new(&store_root);
    let declarations = project_slot("profile", "file", "description: Profile\n");
    let mut runtime_a = MemoryRuntime::resolve(
        &declarations,
        &MemoryConfig::new("chat", &project_a, &store_root),
        &registry,
    )
    .expect("resolves a");
    let mut runtime_b = MemoryRuntime::resolve(
        &declarations,
        &MemoryConfig::new("chat", &project_b, &store_root),
        &registry,
    )
    .expect("resolves b");
    runtime_a
        .begin_turn(memory::TurnContext::new(
            "chat",
            1,
            "remember a",
            vec![MemoryMessage::user("remember a")],
            Some(1),
        ))
        .expect("starts a");
    runtime_a
        .execute_tool("profile__save_memory", br#"{"text":"secret-a"}"#)
        .expect("saves a");
    runtime_b
        .begin_turn(memory::TurnContext::new(
            "chat",
            1,
            "remember b",
            vec![MemoryMessage::user("remember b")],
            Some(1),
        ))
        .expect("starts b");
    assert!(
        runtime_b.injected_messages().is_empty(),
        "project b does not see project a's document"
    );
    runtime_b
        .execute_tool("profile__save_memory", br#"{"text":"secret-b"}"#)
        .expect("saves b");
    runtime_a
        .begin_turn(memory::TurnContext::new(
            "chat",
            2,
            "recall a",
            vec![MemoryMessage::user("recall a")],
            Some(2),
        ))
        .expect("starts a again");
    runtime_b
        .begin_turn(memory::TurnContext::new(
            "chat",
            2,
            "recall b",
            vec![MemoryMessage::user("recall b")],
            Some(2),
        ))
        .expect("starts b again");
    let injected_a: String = runtime_a
        .injected_messages()
        .iter()
        .map(|message| message.content.clone())
        .collect();
    let injected_b: String = runtime_b
        .injected_messages()
        .iter()
        .map(|message| message.content.clone())
        .collect();
    assert!(injected_a.contains("secret-a") && !injected_a.contains("secret-b"));
    assert!(injected_b.contains("secret-b") && !injected_b.contains("secret-a"));
}

#[test]
fn supersede_hide_append_and_unkeyed_records() {
    let scratch_dir = scratch("supersede");
    let project = scratch_dir.as_path().join("project");
    std::fs::create_dir_all(&project).expect("project dir");
    let store_root = scratch_dir.as_path().join("memory");
    let (registry, state, _) = fixture_registry(&store_root);
    state.borrow_mut().recall_messages = vec![RecallMessage::new("v1").with_id("fact")];
    let hide = project_slot("notes", "fixture", "supersede: hide\n");
    let mut runtime = MemoryRuntime::resolve(
        &hide,
        &MemoryConfig::new("chat", &project, &store_root),
        &registry,
    )
    .expect("resolves hide");
    runtime
        .begin_turn(memory::TurnContext::new(
            "chat",
            1,
            "a",
            Vec::new(),
            Some(1),
        ))
        .expect("turn 1");
    assert_eq!(runtime.recalled().len(), 1);
    assert_eq!(runtime.recalled()[0].content, "v1");
    state.borrow_mut().recall_messages = vec![RecallMessage::new("v1").with_id("fact")];
    runtime
        .begin_turn(memory::TurnContext::new(
            "chat",
            2,
            "a",
            Vec::new(),
            Some(2),
        ))
        .expect("turn 2");
    assert_eq!(
        runtime.recalled().len(),
        1,
        "identical content stays one copy"
    );
    state.borrow_mut().recall_messages = vec![RecallMessage::new("v2").with_id("fact")];
    runtime
        .begin_turn(memory::TurnContext::new(
            "chat",
            3,
            "a",
            Vec::new(),
            Some(3),
        ))
        .expect("turn 3");
    assert_eq!(runtime.recalled().len(), 1, "hide replaces earlier copy");
    assert_eq!(runtime.recalled()[0].content, "v2");
    state.borrow_mut().recall_messages = vec![RecallMessage::new("v3").with_id("other")];
    runtime
        .begin_turn(memory::TurnContext::new(
            "chat",
            4,
            "a",
            Vec::new(),
            Some(4),
        ))
        .expect("turn 4");
    assert_eq!(runtime.recalled().len(), 2, "a new key appends a record");
    state.borrow_mut().recall_messages = Vec::new();
    runtime
        .begin_turn(memory::TurnContext::new(
            "chat",
            5,
            "a",
            Vec::new(),
            Some(5),
        ))
        .expect("empty recall keeps earlier");
    assert_eq!(
        runtime.recalled().len(),
        2,
        "empty result keeps earlier recalled set"
    );
    runtime.clear_recalled();
    assert!(runtime.injected_messages().is_empty());
    assert!(runtime.recalled().is_empty());

    let append = project_slot("notes", "fixture", "supersede: append\n");
    let mut appended = MemoryRuntime::resolve(
        &append,
        &MemoryConfig::new("chat", &project, &store_root),
        &registry,
    )
    .expect("resolves append");
    state.borrow_mut().recall_messages = vec![RecallMessage::new("v3").with_id("fact")];
    appended
        .begin_turn(memory::TurnContext::new(
            "chat",
            1,
            "a",
            Vec::new(),
            Some(1),
        ))
        .expect("starts");
    state.borrow_mut().recall_messages = vec![RecallMessage::new("changed").with_id("fact")];
    appended
        .begin_turn(memory::TurnContext::new(
            "chat",
            2,
            "a",
            Vec::new(),
            Some(2),
        ))
        .expect("starts");
    let contents: Vec<&str> = appended
        .recalled()
        .iter()
        .map(|record| record.content.as_str())
        .collect();
    assert_eq!(
        contents,
        vec!["v3", "changed"],
        "append keeps the older copy then the new one"
    );
    state.borrow_mut().recall_messages = vec![RecallMessage::new("unkeyed")];
    appended
        .begin_turn(memory::TurnContext::new(
            "chat",
            3,
            "a",
            Vec::new(),
            Some(3),
        ))
        .expect("starts");
    appended
        .begin_turn(memory::TurnContext::new(
            "chat",
            4,
            "a",
            Vec::new(),
            Some(4),
        ))
        .expect("starts");
    let unkeyed = appended
        .recalled()
        .iter()
        .filter(|record| record.id.is_none())
        .count();
    assert_eq!(unkeyed, 2, "unkeyed recalls accumulate each turn");
}

#[test]
fn recalled_content_bounds_and_never_becomes_system() {
    let scratch_dir = scratch("recall-bounds");
    let project = scratch_dir.as_path().join("project");
    std::fs::create_dir_all(&project).expect("project dir");
    let store_root = scratch_dir.as_path().join("memory");
    let (registry, state, _) = fixture_registry(&store_root);
    let long = format!("{}{}", "é".repeat(MAX_RECALL_MESSAGE_BYTES / 2), "tail");
    state.borrow_mut().recall_messages = vec![RecallMessage::new(long).with_id("big")];
    let declarations = project_slot("notes", "fixture", "");
    let mut runtime = MemoryRuntime::resolve(
        &declarations,
        &MemoryConfig::new("chat", &project, &store_root),
        &registry,
    )
    .expect("resolves");
    runtime
        .begin_turn(memory::TurnContext::new(
            "chat",
            1,
            "a",
            Vec::new(),
            Some(1),
        ))
        .expect("starts");
    let record = &runtime.recalled()[0];
    assert!(
        record.content.len() <= MAX_RECALL_MESSAGE_BYTES,
        "recalled content is {} bytes",
        record.content.len()
    );
    assert!(record.content.ends_with("[... recalled memory truncated]"));
    assert!(std::str::from_utf8(record.content.as_bytes()).is_ok());

    state.borrow_mut().recall_messages = vec![RecallMessage::new("z".repeat(2000))];
    let mut total = 0usize;
    for turn in 2..12 {
        runtime
            .begin_turn(memory::TurnContext::new(
                "chat",
                turn,
                "a",
                Vec::new(),
                Some(turn),
            ))
            .expect("starts");
        total = runtime
            .recalled()
            .iter()
            .map(|record| record.content.len())
            .sum();
        assert!(
            total <= MAX_RECALL_TOTAL_BYTES,
            "total recalled bytes {total} over cap"
        );
        assert!(runtime.recalled().len() <= 64);
    }
    for message in runtime.injected_messages() {
        assert_eq!(message.role, ChatRole::User);
        assert!(message
            .content
            .starts_with("<recalled-memory slot=\"notes\""));
        assert!(!message.content.to_ascii_lowercase().starts_with("system"));
    }
}

#[test]
fn provider_tools_are_namespaced_and_admitted_through_the_approval_gate() {
    let scratch_dir = scratch("tools-admission");
    let project = scratch_dir.as_path().join("project");
    std::fs::create_dir_all(&project).expect("project dir");
    let store_root = scratch_dir.as_path().join("memory");
    let registry = ProviderRegistry::new(&store_root);
    let declarations = project_slot("notes", "file", "description: Notes slot\n");
    let mut runtime = MemoryRuntime::resolve(
        &declarations,
        &MemoryConfig::new("chat", &project, &store_root),
        &registry,
    )
    .expect("resolves");
    let catalog = runtime.catalog().expect("catalog builds");
    let names = catalog.names();
    assert!(
        names.contains(&"notes__save_memory".to_string())
            && names.contains(&"notes__remove_memory".to_string()),
        "{names:?}"
    );
    assert_eq!(
        catalog
            .get("notes__save_memory")
            .expect("catalog entry")
            .plugin
            .as_str(),
        "memory"
    );
    let description = &catalog
        .get("notes__save_memory")
        .expect("catalog entry")
        .descriptor
        .description;
    assert!(
        description.starts_with("Notes slot: Save a durable fact"),
        "{description}"
    );

    let mut allow_gate = ApprovalGate::new(catalog.clone(), ApprovalPolicy::new(PolicyRule::Allow));
    allow_gate
        .check("notes__save_memory", br#"{"text":"hello"}"#)
        .expect("allow policy admits through the catalog");
    let mut deny_gate = ApprovalGate::new(catalog.clone(), ApprovalPolicy::new(PolicyRule::Deny));
    assert!(
        deny_gate
            .check("notes__save_memory", br#"{"text":"hello"}"#)
            .is_err(),
        "deny policy refuses"
    );
    let mut ask_gate =
        ApprovalGate::headless(catalog.clone(), ApprovalPolicy::new(PolicyRule::Ask));
    let error = ask_gate
        .check("notes__save_memory", br#"{"text":"hello"}"#)
        .expect_err("headless ask denies rather than bypassing");
    let text = error.to_string();
    assert!(
        text.contains("headless") || text.contains("Ask") || text.contains("ask"),
        "{text}"
    );
    let schema_error = allow_gate
        .check("notes__save_memory", br#"{"text":5}"#)
        .expect_err("schema mismatch refuses");
    assert!(schema_error.to_string().contains("text"), "{schema_error}");
    let unknown = allow_gate
        .check("notes__nope", b"{}")
        .expect_err("uncataloged name refuses");
    assert!(unknown.to_string().contains("notes__nope"), "{unknown}");
    let unqualified = allow_gate
        .check("save_memory", b"{}")
        .expect_err("unqualified name refuses");
    assert!(
        unqualified.to_string().contains("save_memory"),
        "{unqualified}"
    );

    // Admitted calls dispatch to the provider and persist the document for
    // the next turn's recall.
    runtime
        .begin_turn(memory::TurnContext::new(
            "chat",
            1,
            "remember hello",
            vec![MemoryMessage::user("remember hello")],
            Some(1),
        ))
        .expect("starts");
    allow_gate
        .check("notes__save_memory", br#"{"text":"hello"}"#)
        .expect("admitted");
    let saved = runtime
        .execute_tool("notes__save_memory", br#"{"text":"hello"}"#)
        .expect("dispatches");
    assert!(String::from_utf8_lossy(&saved).contains("\"saved\":true"));
    runtime
        .begin_turn(memory::TurnContext::new(
            "chat",
            2,
            "what do you remember",
            vec![MemoryMessage::user("what do you remember")],
            Some(2),
        ))
        .expect("starts turn 2");
    let recalled = runtime.injected_messages();
    assert!(
        recalled
            .iter()
            .any(|message| message.role == ChatRole::User && message.content.contains("hello")),
        "{recalled:?}"
    );
}

#[test]
fn invalid_provider_tools_and_unknown_providers_fail_binding() {
    let scratch_dir = scratch("tool-invalid");
    let project = scratch_dir.as_path().join("project");
    std::fs::create_dir_all(&project).expect("project dir");
    let store_root = scratch_dir.as_path().join("memory");
    let (registry, state, _) = fixture_registry(&store_root);
    state.borrow_mut().tools.push(MemoryTool {
        name: "bad tool".to_string(),
        description: "bad".to_string(),
        params: ParamSchema::default(),
    });
    let declarations = project_slot("notes", "fixture", "");
    let error = MemoryRuntime::resolve(
        &declarations,
        &MemoryConfig::new("chat", &project, &store_root),
        &registry,
    )
    .expect_err("invalid tool key refuses");
    assert!(error.contains("invalid provider tool name"), "{error}");

    state.borrow_mut().tools = vec![echo_tool(), echo_tool()];
    let error = MemoryRuntime::resolve(
        &declarations,
        &MemoryConfig::new("chat", &project, &store_root),
        &registry,
    )
    .expect_err("duplicate tool names refuse");
    assert!(error.contains("duplicate memory tool"), "{error}");

    state.borrow_mut().tools.clear();
    let unknown = project_slot("notes", "missing", "");
    let error = MemoryRuntime::resolve(
        &unknown,
        &MemoryConfig::new("chat", &project, &store_root),
        &registry,
    )
    .expect_err("unknown provider refuses");
    assert!(error.contains("unknown provider"), "{error}");

    let long_slot = "a".repeat(32);
    let long_tool = "b".repeat(32);
    state.borrow_mut().tools.push(MemoryTool {
        name: long_tool,
        description: "too long when qualified".to_string(),
        params: ParamSchema::default(),
    });
    let declarations = set(vec![declare(&long_slot, "fixture", "")]);
    let error = MemoryRuntime::resolve(
        &declarations,
        &MemoryConfig::new("chat", &project, &store_root),
        &registry,
    )
    .expect_err("over-long qualified name refuses");
    assert!(error.contains("exceeds 64 bytes"), "{error}");
}

#[test]
fn receipts_journal_roundtrips_and_records_provenance_sequences() {
    let scratch_dir = scratch("receipts");
    let project = scratch_dir.as_path().join("project");
    std::fs::create_dir_all(&project).expect("project dir");
    let store_root = scratch_dir.as_path().join("memory");
    let root = scratch_dir.as_path().join("session-root");
    let session = corelib::SessionId::new("chat").expect("session id");
    let branch = corelib::BranchId::new("b").expect("branch id");
    let dir = receipts_dir(&root);
    let journal =
        MemoryJournal::open(&dir, session.clone(), branch.clone()).expect("journal opens");
    let (registry, state, _) = fixture_registry(&store_root);
    state.borrow_mut().tools.push(echo_tool());
    state.borrow_mut().recall_messages = vec![RecallMessage::new("from capture")
        .with_id("captured")
        .with_source(MemorySource::new("chat", Some(8)))];
    let declarations = set(vec![
        declare("notes", "fixture", "description: Notes\n"),
        declare("profile", "file", "description: Profile\n"),
    ]);
    let mut runtime = MemoryRuntime::resolve(
        &declarations,
        &MemoryConfig::new("chat", &project, &store_root),
        &registry,
    )
    .expect("resolves");
    runtime.attach_receipts(journal);
    runtime
        .begin_turn(memory::TurnContext::new(
            "chat",
            1,
            "remember",
            vec![MemoryMessage::user("remember")],
            Some(7),
        ))
        .expect("starts");
    let injected = runtime.injected_messages();
    assert!(
        injected
            .iter()
            .any(|message| message.content.contains("source=\"chat@8\"")),
        "provider source citation reaches the labeled wrapper: {injected:?}"
    );
    runtime
        .execute_tool("notes__echo", br#"{"text":"x"}"#)
        .expect("fixture tool");
    runtime
        .execute_tool("profile__save_memory", br#"{"text":"fact"}"#)
        .expect("file save");
    let finished = vec![
        MemoryMessage::user("remember"),
        MemoryMessage::assistant("saved"),
    ];
    let capture_ctx = memory::TurnContext::new("chat", 1, "remember", finished.clone(), Some(12));
    runtime
        .capture_turn(&capture_ctx, &finished)
        .expect("capture");

    let receipts = read_receipts(&dir, &session).expect("receipts replay lock-free");
    assert_eq!(receipts.len(), 4, "{receipts:?}");
    let first_tool = receipts
        .iter()
        .find(|receipt| {
            matches!(receipt, MemoryReceipt::Tool { tool, slot, .. } if tool == "echo" && slot == "notes")
        })
        .expect("fixture tool receipt");
    match first_tool {
        MemoryReceipt::Tool {
            slot,
            namespace,
            operation_id,
            source_sequence,
            turn,
            args_digest,
            bytes,
            ..
        } => {
            assert_eq!(slot, "notes");
            assert_eq!(namespace, "notes");
            assert_eq!(operation_id, "chat:1:tool:notes:echo");
            assert_eq!(*source_sequence, Some(7));
            assert_eq!(*turn, 1);
            assert_eq!(*args_digest, fnv1a_128_hex(br#"{"text":"x"}"#));
            assert_eq!(*bytes, 2, "fixture tool output is `ok`");
        }
        _ => unreachable!(),
    }
    let save_receipt = receipts
        .iter()
        .find(|receipt| {
            matches!(receipt, MemoryReceipt::Tool { tool, slot, .. } if tool == SAVE_TOOL && slot == "profile")
        })
        .expect("file save receipt");
    match save_receipt {
        MemoryReceipt::Tool {
            source_sequence,
            tool,
            slot,
            ..
        } => {
            assert_eq!(tool, SAVE_TOOL);
            assert_eq!(slot, "profile");
            assert_eq!(*source_sequence, Some(7));
        }
        _ => unreachable!(),
    }
    let capture_receipt = receipts
        .iter()
        .find(|receipt| matches!(receipt, MemoryReceipt::Capture { slot, .. } if slot == "notes"))
        .expect("capture receipt");
    match capture_receipt {
        MemoryReceipt::Capture {
            slot,
            namespace,
            source_sequence,
            turn,
            messages,
            bytes,
            ..
        } => {
            assert_eq!(slot, "notes");
            assert_eq!(namespace, "notes");
            assert_eq!(*source_sequence, Some(12));
            assert_eq!(*turn, 1);
            assert_eq!(*messages, 2);
            assert!(bytes > 0, "captured message bytes recorded");
        }
        _ => unreachable!(),
    }
    let profile_capture = receipts
        .iter()
        .find(|receipt| matches!(receipt, MemoryReceipt::Capture { slot, .. } if slot == "profile"))
        .expect("profile capture receipt");
    assert!(matches!(
        profile_capture,
        MemoryReceipt::Capture {
            source_sequence: Some(12),
            ..
        }
    ));
    drop(runtime);
    let mut journal = MemoryJournal::open(&dir, session.clone(), branch).expect("reopens");
    let replayed = journal.records().expect("records replay");
    assert_eq!(replayed.len(), 4);
}

#[test]
fn file_provider_entry_provenance_cites_source_on_recall_and_receipt() {
    let scratch_dir = scratch("provenance-file");
    let project = scratch_dir.as_path().join("project");
    std::fs::create_dir_all(&project).expect("project dir");
    let store_root = scratch_dir.as_path().join("memory");
    let root = scratch_dir.as_path().join("session-root");
    let session = corelib::SessionId::new("chat").expect("session id");
    let branch = corelib::BranchId::new("b").expect("branch id");
    let dir = receipts_dir(&root);
    let journal = MemoryJournal::open(&dir, session.clone(), branch).expect("journal opens");
    let registry = ProviderRegistry::new(&store_root);
    let declarations = project_slot("profile", "file", "description: Profile\n");
    let mut runtime = MemoryRuntime::resolve(
        &declarations,
        &MemoryConfig::new("chat", &project, &store_root),
        &registry,
    )
    .expect("resolves");
    runtime.attach_receipts(journal);
    runtime
        .begin_turn(memory::TurnContext::new(
            "chat",
            1,
            "remember my language",
            vec![MemoryMessage::user("remember my language")],
            Some(42),
        ))
        .expect("starts turn 1");
    runtime
        .execute_tool(
            "profile__save_memory",
            br#"{"text":"The user prefers Spanish"}"#,
        )
        .expect("saves with provenance");
    runtime
        .begin_turn(memory::TurnContext::new(
            "chat",
            2,
            "what language",
            vec![MemoryMessage::user("what language")],
            Some(43),
        ))
        .expect("starts turn 2");
    let injected = runtime.injected_messages();
    assert_eq!(injected.len(), 1);
    assert_eq!(injected[0].role, ChatRole::User);
    assert!(
        injected[0].content.contains("(source: chat@42)"),
        "recall cites the creating session sequence: {}",
        injected[0].content
    );
    let receipts = read_receipts(&dir, &session).expect("replays");
    assert_eq!(receipts.len(), 1);
    assert!(matches!(
        &receipts[0],
        MemoryReceipt::Tool {
            tool,
            source_sequence: Some(42),
            ..
        } if tool == SAVE_TOOL
    ));
}

#[test]
fn oversized_receipt_records_are_refused_by_the_journal_cap() {
    let scratch_dir = scratch("receipt-cap");
    let root = scratch_dir.as_path().join("session-root");
    let session = corelib::SessionId::new("chat").expect("session id");
    let branch = corelib::BranchId::new("b").expect("branch id");
    let dir = receipts_dir(&root);
    let mut journal = MemoryJournal::open(&dir, session, branch).expect("journal opens");
    let oversized = MemoryReceipt::Capture {
        slot: "s".repeat(70_000),
        namespace: "notes".to_string(),
        scope_key: "v1:0".to_string(),
        operation_id: "op".to_string(),
        source_sequence: Some(1),
        turn: 1,
        messages: 0,
        bytes: 0,
    };
    let error = journal
        .append(&oversized)
        .expect_err("over-cap receipt refuses");
    assert!(error.to_string().contains("cap"), "{error}");
}

#[test]
fn file_provider_direct_scope_and_memory_tools_work_for_runtime_scope() {
    let scratch_dir = scratch("runtime-scope-fixed");
    let project = scratch_dir.as_path().join("project");
    std::fs::create_dir_all(&project).expect("project dir");
    let store_root = scratch_dir.as_path().join("memory");
    let registry = ProviderRegistry::new(&store_root);
    let alpha = declare("notes", "file", "scope: team:alpha\n");
    let beta = declare("notes", "file", "scope: team:beta\n");
    let mut runtime_a = MemoryRuntime::resolve(
        &set(vec![alpha.clone()]),
        &MemoryConfig::new("chat", &project, &store_root),
        &registry,
    )
    .expect("resolves alpha");
    let mut runtime_b = MemoryRuntime::resolve(
        &set(vec![beta]),
        &MemoryConfig::new("chat", &project, &store_root),
        &registry,
    )
    .expect("resolves beta");
    runtime_a
        .begin_turn(memory::TurnContext::new(
            "chat",
            1,
            "a",
            vec![MemoryMessage::user("a")],
            Some(1),
        ))
        .expect("starts a");
    runtime_a
        .execute_tool("notes__save_memory", br#"{"text":"alpha-only"}"#)
        .expect("saves a");
    runtime_b
        .begin_turn(memory::TurnContext::new(
            "chat",
            1,
            "b",
            vec![MemoryMessage::user("b")],
            Some(1),
        ))
        .expect("starts b");
    assert!(runtime_b.injected_messages().is_empty());
    runtime_b
        .execute_tool("notes__save_memory", br#"{"text":"beta-only"}"#)
        .expect("saves b");
    runtime_a
        .begin_turn(memory::TurnContext::new(
            "chat",
            2,
            "a",
            vec![MemoryMessage::user("a")],
            Some(2),
        ))
        .expect("recalls a");
    let a: String = runtime_a
        .injected_messages()
        .iter()
        .map(|message| message.content.clone())
        .collect();
    assert!(a.contains("alpha-only") && !a.contains("beta-only"), "{a}");
    assert_eq!(runtime_a.recalled()[0].namespace, "notes");
    assert!(!runtime_a.recalled()[0]
        .labeled_content()
        .contains("project"));
}
