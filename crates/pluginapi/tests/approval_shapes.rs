//! Approval helper shapes (`always`/`once`/`never`/`auto`/`steered`):
//! stricter-wins composition with Allow/Ask/Deny, the destructive gate,
//! hard denies, and session grants; the auto classifier seam; and
//! steered joins. Pure decision logic over caller-held data — no
//! classifier model, no network, no sleeps.

use corelib::ids::PluginId;
use pluginapi::approval::{
    always, auto, never, once, steered, ApprovalDecision, ApprovalError, ApprovalGate,
    ApprovalPolicy, ApprovalRequest, ApprovalShape, Approver, AutoClassifier, AutoVerdict,
    ParamField, ParamKind, ParamSchema, PolicyRule, ScriptedClassifier,
    ToolCatalog, ToolDescriptor, AUTO_MAX_INPUT_BYTES,
};
use pluginapi::registry::{Activator, Contribution, ContributionKind, Disposable, Registry};
use std::cell::RefCell;
use std::rc::Rc;

fn plugin(name: &str) -> PluginId {
    PluginId::new(name).expect("plugin id")
}

#[derive(Debug)]
struct NullHandle;
impl Disposable for NullHandle {
    fn describe(&self) -> String {
        "null".to_string()
    }
    fn dispose(self: Box<Self>) -> Result<(), String> {
        Ok(())
    }
}

fn catalog() -> ToolCatalog {
    let mut registry = Registry::new();
    let names = ["tool/read", "tool/write"];
    let contributions: Vec<Contribution> = names
        .iter()
        .map(|name| Contribution {
            models: Vec::new(),
            kind: ContributionKind::Tool,
            name: (*name).to_string(),
        })
        .collect();
    let staged = registry
        .stage(plugin("p-tools"), contributions)
        .expect("shapes are valid");
    let activators: Vec<Activator> = (0..staged.manifest().contributions.len())
        .map(|_| {
            Box::new(|| Ok(Box::new(NullHandle) as Box<dyn Disposable>))
                as Activator
        })
        .collect();
    registry.activate(staged, activators).expect("commits");
    let field = |name: &str| ParamField {
        name: name.to_string(),
        kind: ParamKind::String,
    };
    let describe = |name: &str| ToolDescriptor {
        name: name.to_string(),
        description: format!("does {name}"),
        params: ParamSchema {
            required: vec![field("path")],
            optional: Vec::new(),
        },
    };
    ToolCatalog::build(
        &registry,
        vec![describe("tool/read"), describe("tool/write")],
    )
    .expect("catalog builds")
}

#[derive(Debug)]
struct CountingApprover {
    answer: bool,
    caller: bool,
    consulted: Rc<RefCell<Vec<String>>>,
}

impl CountingApprover {
    fn new(answer: bool, consulted: &Rc<RefCell<Vec<String>>>) -> Self {
        Self {
            answer,
            caller: true,
            consulted: Rc::clone(consulted),
        }
    }

    fn supervised(answer: bool, consulted: &Rc<RefCell<Vec<String>>>) -> Self {
        Self {
            answer,
            caller: false,
            consulted: Rc::clone(consulted),
        }
    }
}

impl Approver for CountingApprover {
    fn decide(&mut self, request: &ApprovalRequest<'_>) -> Result<bool, String> {
        self.consulted.borrow_mut().push(request.tool.to_string());
        Ok(self.answer)
    }

    fn is_caller(&self) -> bool {
        self.caller
    }
}

fn decisions(gate: &ApprovalGate) -> Vec<ApprovalDecision> {
    gate.log()
        .iter()
        .map(|record| record.decision.clone())
        .collect()
}

#[test]
fn helper_constructors_and_words_cover_the_five_shapes() {
    assert_eq!(never(), ApprovalShape::Never);
    assert_eq!(always(), ApprovalShape::Always);
    assert_eq!(once(), ApprovalShape::Once);
    assert_eq!(auto(), ApprovalShape::Auto);
    assert_eq!(steered(), ApprovalShape::Steered);
    assert_eq!(ApprovalShape::default(), ApprovalShape::Never);
    for shape in [
        never(),
        always(),
        once(),
        auto(),
        steered(),
    ] {
        assert_eq!(ApprovalShape::parse(shape.word()), Some(shape));
    }
    assert_eq!(ApprovalShape::parse("sometimes"), None);
}

#[test]
fn always_asks_every_call_and_ignores_remembered_grants() {
    let consulted = Rc::new(RefCell::new(Vec::new()));
    let mut gate = ApprovalGate::new(
        catalog(),
        ApprovalPolicy::new(PolicyRule::Allow).with_shape("tool/read".to_string(), always()),
    );
    gate.set_approver(Box::new(CountingApprover::new(true, &consulted)));
    gate.check("tool/read", br#"{"path":"a"}"#)
        .expect("allowed after ask");
    gate.check("tool/read", br#"{"path":"b"}"#)
        .expect("asked again");
    assert_eq!(consulted.borrow().len(), 2, "always asks every call");
    assert!(
        gate.session_approvals().is_empty(),
        "always remembers nothing: {:?}",
        gate.session_approvals()
    );
    // A restored session grant does not wave an always() tool through.
    gate.restore_session_approvals(vec!["tool/read".to_string()]);
    gate.check("tool/read", br#"{"path":"c"}"#)
        .expect("still asked");
    assert_eq!(consulted.borrow().len(), 3);
}

#[test]
fn once_remembers_for_the_session_and_clears_on_revocation() {
    let consulted = Rc::new(RefCell::new(Vec::new()));
    let mut gate = ApprovalGate::new(
        catalog(),
        ApprovalPolicy::new(PolicyRule::Allow).with_shape("tool/read".to_string(), once()),
    );
    gate.set_approver(Box::new(CountingApprover::new(true, &consulted)));
    gate.check("tool/read", br#"{"path":"a"}"#)
        .expect("first call asks and is allowed");
    gate.check("tool/read", br#"{"path":"b"}"#)
        .expect("session remembers");
    assert_eq!(consulted.borrow().len(), 1, "once asks only once");
    assert_eq!(gate.session_approvals(), vec!["tool/read".to_string()]);
    assert_eq!(
        decisions(&gate),
        vec![
            ApprovalDecision::AllowedByAsk,
            ApprovalDecision::AllowedBySession
        ]
    );
    gate.clear_session_approvals();
    gate.check("tool/read", br#"{"path":"c"}"#)
        .expect("revocation re-asks");
    assert_eq!(consulted.borrow().len(), 2);
}

#[test]
fn a_once_denial_revokes_an_earlier_grant_and_asks_again() {
    let consulted = Rc::new(RefCell::new(Vec::new()));
    // Base Ask beside a once() shape: the plain policy ask dominates
    // once memory, so the call is prompted even with a stored grant;
    // the denial then removes the stored grant.
    let mut gate = ApprovalGate::new(
        catalog(),
        ApprovalPolicy::new(PolicyRule::Ask).with_shape("tool/read".to_string(), once()),
    );
    gate.restore_session_approvals(vec!["tool/read".to_string()]);
    gate.set_approver(Box::new(CountingApprover::new(false, &consulted)));
    let err = gate
        .check("tool/read", br#"{"path":"a"}"#)
        .expect_err("denied");
    match err {
        ApprovalError::Denied { decision, .. } => {
            assert_eq!(decision, ApprovalDecision::DeniedByAsk)
        }
        other => panic!("unexpected: {other:?}"),
    }
    assert_eq!(consulted.borrow().len(), 1, "plain ask prompted");
    assert!(
        gate.session_approvals().is_empty(),
        "a denial revoked the earlier once grant"
    );
}

#[test]
fn plain_policy_ask_dominates_once_memory() {
    let consulted = Rc::new(RefCell::new(Vec::new()));
    let mut gate = ApprovalGate::new(
        catalog(),
        ApprovalPolicy::new(PolicyRule::Ask).with_shape("tool/read".to_string(), once()),
    );
    gate.set_approver(Box::new(CountingApprover::new(true, &consulted)));
    gate.check("tool/read", br#"{"path":"a"}"#)
        .expect("allowed");
    gate.check("tool/read", br#"{"path":"b"}"#)
        .expect("allowed again");
    assert_eq!(
        consulted.borrow().len(),
        2,
        "a plain base ask next to once() asks every call"
    );
    assert!(
        gate.session_approvals().is_empty(),
        "and does not remember the once prompt"
    );
}

#[test]
fn agent_wide_always_dominates_a_tool_once() {
    let consulted = Rc::new(RefCell::new(Vec::new()));
    let mut gate = ApprovalGate::new(
        catalog(),
        ApprovalPolicy::new(PolicyRule::Allow)
            .with_default_shape(always())
            .with_shape("tool/read".to_string(), once()),
    );
    gate.set_approver(Box::new(CountingApprover::new(true, &consulted)));
    gate.check("tool/read", br#"{"path":"a"}"#)
        .expect("allowed");
    gate.check("tool/read", br#"{"path":"b"}"#)
        .expect("asked again");
    assert_eq!(consulted.borrow().len(), 2);
    assert!(gate.session_approvals().is_empty());
}

#[test]
fn auto_clear_runs_and_caution_asks_every_call() {
    let consulted = Rc::new(RefCell::new(Vec::new()));
    let mut gate = ApprovalGate::new(
        catalog(),
        ApprovalPolicy::new(PolicyRule::Allow).with_shape("tool/read".to_string(), auto()),
    );
    gate.set_classifier(Box::new(ScriptedClassifier::clear()));
    gate.check("tool/read", br#"{"path":"a"}"#)
        .expect("clear runs");
    assert_eq!(
        decisions(&gate),
        vec![ApprovalDecision::AllowedByPolicy]
    );
    assert!(
        gate.log()[0].detail.contains("auto classifier clear"),
        "the audit names the classifier authority: {:?}",
        gate.log()[0]
    );

    let mut gate = ApprovalGate::new(
        catalog(),
        ApprovalPolicy::new(PolicyRule::Allow).with_shape("tool/read".to_string(), auto()),
    );
    gate.set_classifier(Box::new(ScriptedClassifier::new(vec![
        Ok(AutoVerdict::Caution),
        Ok(AutoVerdict::Caution),
    ])));
    gate.set_approver(Box::new(CountingApprover::new(true, &consulted)));
    gate.check("tool/read", br#"{"path":"a"}"#)
        .expect("caution asks and a person allows");
    gate.check("tool/read", br#"{"path":"b"}"#)
        .expect("caution asks again — not once memory");
    assert_eq!(consulted.borrow().len(), 2);
    assert!(gate.session_approvals().is_empty());
}

#[test]
fn auto_without_a_classifier_error_or_oversize_input_asks_never_allows() {
    // No classifier installed: failed review asks; headless denies.
    let mut gate = ApprovalGate::new(
        catalog(),
        ApprovalPolicy::new(PolicyRule::Allow).with_shape("tool/read".to_string(), auto()),
    );
    assert!(gate.needs_prompt("tool/read", br#"{"path":"a"}"#, true));
    let err = gate
        .check("tool/read", br#"{"path":"a"}"#)
        .expect_err("headless auto denies");
    match err {
        ApprovalError::Denied { decision, .. } => {
            assert_eq!(decision, ApprovalDecision::DeniedHeadless)
        }
        other => panic!("unexpected: {other:?}"),
    }

    // Classifier error: same failed-review path.
    let consulted = Rc::new(RefCell::new(Vec::new()));
    let mut gate = ApprovalGate::new(
        catalog(),
        ApprovalPolicy::new(PolicyRule::Allow).with_shape("tool/read".to_string(), auto()),
    );
    gate.set_classifier(Box::new(ScriptedClassifier::error("timeout")));
    gate.set_approver(Box::new(CountingApprover::new(true, &consulted)));
    gate.check("tool/read", br#"{"path":"a"}"#)
        .expect("a person can still allow after a failed review");
    assert_eq!(consulted.borrow().len(), 1);

    // Over the 64 KiB cap: incomplete input asks without calling the
    // classifier.
    let classifier = ScriptedClassifier::clear();
    let mut gate = ApprovalGate::new(
        catalog(),
        ApprovalPolicy::new(PolicyRule::Allow).with_shape("tool/read".to_string(), auto()),
    );
    gate.set_classifier(Box::new(classifier));
    let huge = format!(
        "{{\"path\":\"{}\"}}",
        "x".repeat(AUTO_MAX_INPUT_BYTES + 10)
    );
    assert!(
        gate.needs_prompt("tool/read", huge.as_bytes(), true),
        "oversize auto input asks"
    );
    let err = gate
        .check("tool/read", huge.as_bytes())
        .expect_err("headless oversize auto denies");
    match err {
        ApprovalError::Denied { decision, .. } => {
            assert_eq!(decision, ApprovalDecision::DeniedHeadless)
        }
        other => panic!("unexpected: {other:?}"),
    }
}

#[test]
fn the_classifier_runs_once_per_call_across_peek_and_check() {
    let consulted = Rc::new(RefCell::new(Vec::new()));
    let mut gate = ApprovalGate::new(
        catalog(),
        ApprovalPolicy::new(PolicyRule::Allow).with_shape("tool/read".to_string(), auto()),
    );
    // Keep the fixture visible through a wrapper so we can read `seen`.
    let seen = Rc::new(RefCell::new(Vec::new()));
    #[derive(Debug)]
    struct Recording {
        inner: ScriptedClassifier,
        seen: Rc<RefCell<Vec<(String, Vec<u8>)>>>,
    }
    impl AutoClassifier for Recording {
        fn classify(
            &mut self,
            request: &pluginapi::approval::ClassifierRequest<'_>,
        ) -> Result<AutoVerdict, String> {
            self.seen
                .borrow_mut()
                .push((request.tool.to_string(), request.input.to_vec()));
            self.inner.classify(request)
        }
    }
    gate.set_classifier(Box::new(Recording {
        inner: ScriptedClassifier::new(vec![Ok(AutoVerdict::Caution)]),
        seen: Rc::clone(&seen),
    }));
    gate.set_approver(Box::new(CountingApprover::new(true, &consulted)));
    let args = br#"{"path":"a"}"#;
    assert!(gate.needs_prompt("tool/read", args, true));
    assert!(gate.log().is_empty(), "a peek records nothing");
    assert_eq!(seen.borrow().len(), 1);
    gate.check("tool/read", args).expect("allowed");
    assert_eq!(
        seen.borrow().len(),
        1,
        "the matching check reused the peek verdict"
    );
    assert_eq!(seen.borrow()[0].0, "tool/read");
    assert_eq!(seen.borrow()[0].1, args.to_vec());
    assert_eq!(consulted.borrow().len(), 1);
}

#[test]
fn steered_asks_only_while_someone_else_joined_and_caller_approval_clears_it() {
    let consulted = Rc::new(RefCell::new(Vec::new()));
    let mut gate = ApprovalGate::new(
        catalog(),
        ApprovalPolicy::new(PolicyRule::Allow).with_shape("tool/read".to_string(), steered()),
    );
    // Not steered: leaves the decision to the other sources (Allow).
    assert!(!gate.needs_prompt("tool/read", br#"{"path":"a"}"#, true));
    gate.check("tool/read", br#"{"path":"a"}"#)
        .expect("not steered allows by policy");

    gate.mark_steered("m-1".to_string());
    assert_eq!(gate.steered_by(), &["m-1".to_string()]);
    assert!(gate.needs_prompt("tool/read", br#"{"path":"b"}"#, true));
    gate.set_approver(Box::new(CountingApprover::new(true, &consulted)));
    gate.check("tool/read", br#"{"path":"b"}"#)
        .expect("caller approves");
    assert_eq!(consulted.borrow().len(), 1);
    assert!(
        gate.steered_by().is_empty(),
        "an accepted caller approval clears steeredBy"
    );
    gate.clear_approver();
    gate.check("tool/read", br#"{"path":"c"}"#)
        .expect("one approval covers later calls");
}

#[test]
fn steered_refuses_a_non_caller_and_denies_when_no_caller_is_present() {
    let consulted = Rc::new(RefCell::new(Vec::new()));
    let mut gate = ApprovalGate::new(
        catalog(),
        ApprovalPolicy::new(PolicyRule::Allow).with_shape("tool/read".to_string(), steered()),
    );
    gate.mark_steered("m-1".to_string());
    gate.set_approver(Box::new(CountingApprover::supervised(true, &consulted)));
    let err = gate
        .check("tool/read", br#"{"path":"a"}"#)
        .expect_err("supervisor answer is not the caller");
    match err {
        ApprovalError::Denied { decision, .. } => {
            assert_eq!(decision, ApprovalDecision::DeniedBySteered)
        }
        other => panic!("unexpected: {other:?}"),
    }
    assert!(consulted.borrow().is_empty(), "decide is never consulted");
    assert_eq!(gate.steered_by(), &["m-1".to_string()]);

    // No caller on the surface: no prompt, and check denies.
    gate.clear_approver();
    assert!(!gate.needs_prompt("tool/read", br#"{"path":"a"}"#, false));
    let err = gate
        .check("tool/read", br#"{"path":"a"}"#)
        .expect_err("no caller denies");
    match err {
        ApprovalError::Denied { decision, .. } => {
            assert_eq!(decision, ApprovalDecision::DeniedBySteered)
        }
        other => panic!("unexpected: {other:?}"),
    }

    // A denial from the caller does not clear the steer list.
    gate.set_approver(Box::new(CountingApprover::new(false, &consulted)));
    let _ = gate.check("tool/read", br#"{"path":"b"}"#);
    assert_eq!(gate.steered_by(), &["m-1".to_string()]);
}

#[test]
fn composition_hard_deny_and_base_deny_precede_shapes_and_classifier() {
    let seen = Rc::new(RefCell::new(0usize));
    #[derive(Debug)]
    struct CountingClassifier {
        seen: Rc<RefCell<usize>>,
    }
    impl AutoClassifier for CountingClassifier {
        fn classify(
            &mut self,
            _request: &pluginapi::approval::ClassifierRequest<'_>,
        ) -> Result<AutoVerdict, String> {
            *self.seen.borrow_mut() += 1;
            Ok(AutoVerdict::Clear)
        }
    }

    let mut gate = ApprovalGate::new(
        catalog(),
        ApprovalPolicy::new(PolicyRule::Allow).with_shape("tool/write".to_string(), auto()),
    );
    gate.set_classifier(Box::new(CountingClassifier {
        seen: Rc::clone(&seen),
    }));
    gate.add_hard_denies(["tool/write".to_string()]);
    assert!(!gate.needs_prompt("tool/write", br#"{"path":"a"}"#, true));
    let err = gate
        .check("tool/write", br#"{"path":"a"}"#)
        .expect_err("hard deny");
    match err {
        ApprovalError::Denied { decision, .. } => {
            assert_eq!(decision, ApprovalDecision::DeniedByHardDeny)
        }
        other => panic!("unexpected: {other:?}"),
    }
    assert_eq!(*seen.borrow(), 0, "the classifier never saw a hard-denied call");

    let mut gate = ApprovalGate::new(
        catalog(),
        ApprovalPolicy::new(PolicyRule::Allow)
            .with_rule("tool/write".to_string(), PolicyRule::Deny)
            .with_shape("tool/write".to_string(), always()),
    );
    let err = gate
        .check("tool/write", br#"{"path":"a"}"#)
        .expect_err("base deny");
    match err {
        ApprovalError::Denied { decision, .. } => {
            assert_eq!(decision, ApprovalDecision::DeniedByPolicy)
        }
        other => panic!("unexpected: {other:?}"),
    }
}

#[test]
fn destructive_gate_still_asks_under_an_auto_shape_that_clears() {
    // tool/write is classified Mutation; the armed destructive gate
    // pins it to Ask under an Allow default, and an auto() clear adds
    // nothing that could remove that ask.
    let mut gate = ApprovalGate::new(
        catalog(),
        ApprovalPolicy::new(PolicyRule::Allow)
            .with_destructive_gate(true)
            .with_shape("tool/write".to_string(), auto()),
    );
    gate.set_classifier(Box::new(ScriptedClassifier::clear()));
    assert!(
        gate.needs_prompt("tool/write", br#"{"path":"a"}"#, true),
        "destructive gate ask survives auto clear"
    );
    let err = gate
        .check("tool/write", br#"{"path":"a"}"#)
        .expect_err("headless denies");
    match err {
        ApprovalError::Denied { decision, .. } => {
            assert_eq!(decision, ApprovalDecision::DeniedHeadless)
        }
        other => panic!("unexpected: {other:?}"),
    }
}

#[test]
fn json_parameter_kind_accepts_any_json_and_needs_a_schema_name() {
    let mut registry = Registry::new();
    let staged = registry
        .stage(
            plugin("p-tools"),
            vec![Contribution {
                models: Vec::new(),
                kind: ContributionKind::Tool,
                name: "tool/ask".to_string(),
            }],
        )
        .expect("shape");
    registry
        .activate(
            staged,
            vec![Box::new(|| Ok(Box::new(NullHandle) as Box<dyn Disposable>)) as Activator],
        )
        .expect("commits");
    let descriptor = ToolDescriptor {
        name: "tool/ask".to_string(),
        description: "asks".to_string(),
        params: ParamSchema {
            required: vec![ParamField {
                name: "question".to_string(),
                kind: ParamKind::String,
            }],
            optional: vec![ParamField {
                name: "options".to_string(),
                kind: ParamKind::Json,
            }],
        },
    };
    let catalog = ToolCatalog::build(&registry, vec![descriptor]).expect("builds");
    let mut gate = ApprovalGate::new(catalog, ApprovalPolicy::new(PolicyRule::Allow));
    gate.check(
        "tool/ask",
        br#"{"question":"Q?","options":[{"label":"A","description":"a"},{"label":"B","description":"b"}]}"#,
    )
    .expect("json options validate");
}
