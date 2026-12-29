//! Tool registry and approval policy: discovery with validated
//! schemas, allow/ask/deny with session-scoped approvals, and an
//! auditable decision log. Denial, failed hooks, and unavailable
//! headless approval all prevent dispatch. No processes, no sleeps:
//! the gate is pure decision logic over caller-held data.
use corelib::ids::PluginId;
use pluginapi::approval::{
    ApprovalDecision, ApprovalError, ApprovalGate, ApprovalPolicy, ApprovalRecord, ApprovalRequest,
    Approver, CatalogError, ParamField, ParamKind, ParamSchema, PolicyRule, ToolCatalog,
    ToolDescriptor,
};
use pluginapi::registry::{Activator, Contribution, ContributionKind, Disposable, Registry};
use std::cell::RefCell;
use std::rc::Rc;

fn plugin(name: &str) -> PluginId {
    PluginId::new(name).unwrap()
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

fn activate_ok() -> Activator {
    Box::new(move || Ok(Box::new(NullHandle) as Box<dyn Disposable>))
}

/// Registry with `tools` committed to `owner` (plus an undescribed
/// provider to prove providers need no descriptors).
fn registered(owner: &str, tools: &[&str]) -> Registry {
    let mut registry = Registry::new();
    let mut contributions: Vec<Contribution> = tools
        .iter()
        .map(|name| Contribution {
            models: Vec::new(),
            kind: ContributionKind::Tool,
            name: name.to_string(),
        })
        .collect();
    contributions.push(Contribution {
        models: Vec::new(),
        kind: ContributionKind::Provider,
        name: "prov-data".to_string(),
    });
    let staged = registry
        .stage(plugin(owner), contributions)
        .expect("shapes are valid");
    let activators: Vec<Activator> = (0..staged.manifest().contributions.len())
        .map(|_| activate_ok())
        .collect();
    registry.activate(staged, activators).expect("commits");
    registry
}

fn field(name: &str, kind: ParamKind) -> ParamField {
    ParamField {
        name: name.to_string(),
        kind,
    }
}

fn describe(name: &str, required: Vec<ParamField>, optional: Vec<ParamField>) -> ToolDescriptor {
    ToolDescriptor {
        name: name.to_string(),
        description: format!("does {name}"),
        params: ParamSchema { required, optional },
        shaping: Default::default(),
    }
}

fn catalog() -> ToolCatalog {
    let registry = registered("p-tools", &["tool/read", "tool/write"]);
    ToolCatalog::build(
        &registry,
        vec![
            describe(
                "tool/read",
                vec![field("path", ParamKind::String)],
                vec![field("limit", ParamKind::Integer)],
            ),
            describe("tool/write", vec![field("path", ParamKind::String)], vec![]),
        ],
    )
    .expect("catalog builds")
}

/// Counting approver: scripted answers, records consultations.
#[derive(Debug)]
struct Scripted {
    answers: Vec<Result<bool, String>>,
    consulted: Rc<RefCell<Vec<String>>>,
    /// Answer yes without consuming a scripted answer; set by
    /// [`Scripted::allow_always`].
    always: bool,
}

impl Scripted {
    fn allow(consulted: &Rc<RefCell<Vec<String>>>) -> Self {
        Self {
            answers: vec![Ok(true)],
            consulted: Rc::clone(consulted),
            always: false,
        }
    }

    /// Says yes every time it is consulted, for the cases where the
    /// property under test is *how many times* it gets consulted.
    fn allow_always(consulted: &Rc<RefCell<Vec<String>>>) -> Self {
        Self {
            answers: Vec::new(),
            consulted: Rc::clone(consulted),
            always: true,
        }
    }
}

impl Approver for Scripted {
    fn decide(&mut self, request: &ApprovalRequest<'_>) -> Result<bool, String> {
        self.consulted.borrow_mut().push(request.tool.to_string());
        if self.always {
            return Ok(true);
        }
        if self.answers.is_empty() {
            return Ok(false);
        }
        self.answers.remove(0)
    }
}

fn decisions(gate: &ApprovalGate) -> Vec<ApprovalDecision> {
    gate.log()
        .iter()
        .map(|record| record.decision.clone())
        .collect()
}

fn seqs(gate: &ApprovalGate) -> Vec<u64> {
    gate.log().iter().map(|record| record.seq).collect()
}

#[test]
fn discovery_lists_tools_with_owners_and_schemas() {
    let catalog = catalog();
    assert_eq!(catalog.len(), 2);
    let listed: Vec<(&String, PluginId, usize)> = catalog
        .iter()
        .map(|(name, entry)| {
            (
                name,
                entry.plugin.clone(),
                entry.descriptor.params.required.len(),
            )
        })
        .collect();
    assert_eq!(listed[0].0, "tool/read");
    assert_eq!(listed[0].1, plugin("p-tools"));
    assert_eq!(listed[0].2, 1);
    assert_eq!(listed[1].0, "tool/write");
    // Providers need no descriptors and never appear in discovery.
    assert!(catalog.get("prov-data").is_none());
}

#[test]
fn catalog_build_fails_in_every_direction() {
    let registry = registered("p-tools", &["tool/read", "tool/write"]);
    let good = || {
        vec![
            describe("tool/read", vec![field("path", ParamKind::String)], vec![]),
            describe("tool/write", vec![field("path", ParamKind::String)], vec![]),
        ]
    };
    // Descriptor for nothing committed (and for a provider, not a tool).
    let err =
        ToolCatalog::build(&registry, vec![describe("tool/nope", vec![], vec![])]).unwrap_err();
    assert_eq!(
        err,
        CatalogError::UnknownTool {
            name: "tool/nope".to_string()
        }
    );
    let err =
        ToolCatalog::build(&registry, vec![describe("prov-data", vec![], vec![])]).unwrap_err();
    assert_eq!(
        err,
        CatalogError::UnknownTool {
            name: "prov-data".to_string()
        }
    );
    // A committed tool without a descriptor is not callable.
    let mut partial = good();
    partial.pop();
    let err = ToolCatalog::build(&registry, partial).unwrap_err();
    assert_eq!(
        err,
        CatalogError::UndescribedTool {
            name: "tool/write".to_string()
        }
    );
    // Duplicate descriptors.
    let mut doubled = good();
    doubled.push(describe("tool/read", vec![], vec![]));
    let err = ToolCatalog::build(&registry, doubled).unwrap_err();
    assert_eq!(
        err,
        CatalogError::DuplicateTool {
            name: "tool/read".to_string()
        }
    );
    // Bad shapes: empty description, duplicate fields, too many fields.
    let mut bad = good();
    bad[0].description.clear();
    assert!(matches!(
        ToolCatalog::build(&registry, bad),
        Err(CatalogError::InvalidDescriptor { .. })
    ));
    let mut bad = good();
    bad[0]
        .params
        .optional
        .push(field("path", ParamKind::String));
    assert!(matches!(
        ToolCatalog::build(&registry, bad),
        Err(CatalogError::InvalidDescriptor { .. })
    ));
}

#[test]
fn reserved_eve_namespace_is_refused_at_catalog_build() {
    assert!(pluginapi::approval::is_reserved_eve_name("eve"));
    assert!(pluginapi::approval::is_reserved_eve_name("eve__search"));
    assert!(!pluginapi::approval::is_reserved_eve_name(
        "tool/eve__search"
    ));
    assert!(!pluginapi::approval::is_reserved_eve_name("eve_"));

    // A foreign plugin's reserved tool is refused by the ordinary
    // catalog builder even before any host call.
    let foreign = registered("p-tools", &["eve__search"]);
    let err =
        ToolCatalog::build(&foreign, vec![describe("eve__search", vec![], vec![])]).unwrap_err();
    assert!(
        matches!(&err, CatalogError::InvalidDescriptor { name, reason }
            if name == "eve__search" && reason.contains("reserved")),
        "reserved foreign name refused: {err:?}"
    );
    let bare = registered("p-tools", &["eve"]);
    let err = ToolCatalog::build(&bare, vec![describe("eve", vec![], vec![])]).unwrap_err();
    assert!(
        matches!(&err, CatalogError::InvalidDescriptor { name, .. } if name == "eve"),
        "bare eve refused: {err:?}"
    );

    // A lookalike outside the prefix rule stays an ordinary tool.
    let lookalike = registered("p-tools", &["tool/eve__ok"]);
    let catalog =
        ToolCatalog::build(&lookalike, vec![describe("tool/eve__ok", vec![], vec![])]).unwrap();
    assert!(catalog.get("tool/eve__ok").is_some());

    // build_host admits reserved names only for the host plugin id.
    let host = registered("eve-host", &["eve__search"]);
    let catalog =
        ToolCatalog::build_host(&host, vec![describe("eve__search", vec![], vec![])]).unwrap();
    assert_eq!(
        catalog.get("eve__search").expect("host tool").plugin,
        plugin("eve-host")
    );
    let err = ToolCatalog::build(&host, vec![describe("eve__search", vec![], vec![])]).unwrap_err();
    assert!(
        matches!(err, CatalogError::InvalidDescriptor { .. }),
        "ordinary build refuses eve__ even for the host registry id: {err:?}"
    );
    let wrong_owner = registered("p-tools", &["eve__search"]);
    let err = ToolCatalog::build_host(&wrong_owner, vec![describe("eve__search", vec![], vec![])])
        .unwrap_err();
    assert!(
        matches!(err, CatalogError::InvalidDescriptor { .. }),
        "host build refuses a reserved name owned by a foreign plugin: {err:?}"
    );

    // Merging a host catalog into another catalog keeps its ownership.
    let other = registered("p-tools", &["tool/read"]);
    let plain = ToolCatalog::build(&other, vec![describe("tool/read", vec![], vec![])]).unwrap();
    let merged = plain
        .merge(&catalog)
        .expect("merge admits host reserved tools");
    assert_eq!(
        merged.get("eve__search").expect("merged").plugin,
        plugin("eve-host")
    );
}

#[test]
fn schema_rejects_before_policy_is_consulted() {
    // Even an allow-all policy never sees malformed calls: rejection
    // happens first and is logged as schema, not policy.
    let mut gate = ApprovalGate::new(catalog(), ApprovalPolicy::new(PolicyRule::Allow));
    let consulted = Rc::new(RefCell::new(Vec::new()));
    gate.set_approver(Box::new(Scripted::allow(&consulted)));
    for (args, _why) in [
        (r#"{"limit": 5}"#, "missing required path"),
        (r#"{"path": 42}"#, "wrong kind"),
        (r#"{"path": "a", "limit": "5"}"#, "integer as string"),
        (r#"{"path": "a", "extra": true}"#, "unknown field"),
        (r#"{"path": null}"#, "null for string"),
        (r#"["path"]"#, "top-level array"),
        (r#"{"path": "a""#, "truncated"),
        (r#"{"path": "a", "limit": 1.5}"#, "float for integer"),
    ] {
        let err = gate.check("tool/read", args.as_bytes()).unwrap_err();
        assert!(
            matches!(err, ApprovalError::SchemaRejected { .. }),
            "args {args}: got {err}"
        );
    }
    // Valid shapes pass: integer, optional omitted, boolean/number kinds.
    let grant = gate
        .check("tool/read", br#"{"path": "a", "limit": 10}"#)
        .expect("valid call grants");
    assert_eq!(grant.tool, "tool/read");
    assert_eq!(grant.plugin, plugin("p-tools"));
    gate.check("tool/read", br#"{"path": "a"}"#)
        .expect("optional omits");
    // The approver was never consulted: schema-first means allow-all
    // needs no decider, and malformed calls never ask.
    assert!(consulted.borrow().is_empty());
    assert_eq!(
        decisions(&gate),
        vec![
            ApprovalDecision::SchemaRejected,
            ApprovalDecision::SchemaRejected,
            ApprovalDecision::SchemaRejected,
            ApprovalDecision::SchemaRejected,
            ApprovalDecision::SchemaRejected,
            ApprovalDecision::SchemaRejected,
            ApprovalDecision::SchemaRejected,
            ApprovalDecision::SchemaRejected,
            ApprovalDecision::AllowedByPolicy,
            ApprovalDecision::AllowedByPolicy,
        ]
    );
    assert_eq!(seqs(&gate), (1..=10).collect::<Vec<u64>>());
}

/// A per-tool rule beats the default in **both** directions.
///
/// The safety doc used to say `/policy deny` "owns every tool, pin
/// included". It does not: `ApprovalPolicy::rule_for` is per-tool first,
/// unconditionally, so a `Deny` default with a per-tool `Allow` pin
/// admits that tool. The existing fixtures only ever exercised the
/// *loosening* direction (a `Deny` default with an `Ask` pin), which
/// reads the same way and hides the asymmetry entirely.
///
/// This pins the real precedence rather than the aspirational one, and
/// the doc now says so. It matters because the tightening direction is
/// the one an operator's threat model leans on, and it is the direction
/// that would be silently wrong the moment a per-tool setter ships: a
/// stale `Allow` pin left in host config would re-admit a tool under a
/// session that had denied everything.
#[test]
fn a_per_tool_rule_beats_a_deny_default_in_both_directions() {
    // Direction 1 (the loosening one, already relied on elsewhere): a
    // Deny default with an Ask pin consults the approver.
    let consulted = Rc::new(RefCell::new(Vec::new()));
    let mut loosening = ApprovalGate::new(
        catalog(),
        ApprovalPolicy::new(PolicyRule::Deny).with_rule("tool/read".to_string(), PolicyRule::Ask),
    );
    loosening.set_approver(Box::new(Scripted::allow(&consulted)));
    loosening
        .check("tool/read", br#"{"path": "a"}"#)
        .expect("the per-tool Ask wins over the Deny default");

    // Direction 2 (the tightening one, asserted nowhere before): a
    // Deny default with an Allow pin still *admits* that tool, because
    // the per-tool rule is consulted first in both directions.
    let mut tightening = ApprovalGate::new(
        catalog(),
        ApprovalPolicy::new(PolicyRule::Deny).with_rule("tool/read".to_string(), PolicyRule::Allow),
    );
    tightening.check("tool/read", br#"{"path": "b"}"#).expect(
        "the shipped precedence is per-tool first: this documents what the code does, \
             not what the old doc claimed",
    );
    // And a tool with no pin is still denied, so the default is not
    // being ignored wholesale.
    match tightening
        .check("tool/write", br#"{"path": "c"}"#)
        .expect_err("an unpinned tool still follows the Deny default")
    {
        ApprovalError::Denied { decision, .. } => {
            assert_eq!(decision, ApprovalDecision::DeniedByPolicy);
        }
        other => panic!("unexpected outcome: {other:?}"),
    }
}

#[test]
fn ask_approves_once_per_session_then_remembers() {
    let consulted = Rc::new(RefCell::new(Vec::new()));
    let mut gate = ApprovalGate::new(
        catalog(),
        ApprovalPolicy::new(PolicyRule::Deny).with_rule("tool/read".to_string(), PolicyRule::Ask),
    );
    gate.set_approver(Box::new(Scripted::allow(&consulted)));
    // Deny-ruled tools never reach the approver.
    let err = gate.check("tool/write", br#"{"path": "w"}"#).unwrap_err();
    assert!(matches!(
        err,
        ApprovalError::Denied {
            decision: ApprovalDecision::DeniedByPolicy,
            ..
        }
    ));
    // First ask consults; second rides the session approval.
    gate.check("tool/read", br#"{"path": "a"}"#)
        .expect("asked and allowed");
    gate.check("tool/read", br#"{"path": "b"}"#)
        .expect("session remembers");
    assert_eq!(consulted.borrow().as_slice(), &["tool/read".to_string()]);
    assert_eq!(gate.session_approvals(), vec!["tool/read".to_string()]);
    // A new gate is a new session: the approver is asked again.
    let mut fresh = ApprovalGate::new(
        catalog(),
        ApprovalPolicy::new(PolicyRule::Deny).with_rule("tool/read".to_string(), PolicyRule::Ask),
    );
    fresh.set_approver(Box::new(Scripted::allow(&consulted)));
    fresh
        .check("tool/read", br#"{"path": "c"}"#)
        .expect("re-asked");
    assert_eq!(
        consulted.borrow().as_slice(),
        &["tool/read".to_string(), "tool/read".to_string()]
    );
    assert_eq!(
        decisions(&gate),
        vec![
            ApprovalDecision::DeniedByPolicy,
            ApprovalDecision::AllowedByAsk,
            ApprovalDecision::AllowedBySession,
        ]
    );
}

/// One approval covers one tool.
///
/// The contract says the approver "cannot grant beyond one tool", and
/// no fixture had two `Ask` tools in one gate -- so nothing showed that
/// a grant is keyed to the tool that was asked about. A grant cached on
/// the gate rather than per tool, or keyed to the approver instead of
/// the call, would let one yes become a standing yes for every other
/// `Ask` tool in the session: the operator approved a read, and a write
/// ran without ever being put to them. That is the escalation this
/// rule exists to stop, and it is invisible while only one tool is Ask.
#[test]
fn an_approval_covers_only_the_tool_that_was_asked_about() {
    let consulted = Rc::new(RefCell::new(Vec::new()));
    let mut gate = ApprovalGate::new(
        catalog(),
        ApprovalPolicy::new(PolicyRule::Ask)
            .with_rule("tool/read".to_string(), PolicyRule::Ask)
            .with_rule("tool/write".to_string(), PolicyRule::Ask),
    );
    gate.set_approver(Box::new(Scripted::allow_always(&consulted)));
    gate.check("tool/read", br#"{"path": "a"}"#)
        .expect("asked and allowed");
    // A *different* Ask tool is put to the approver, not waved through
    // on the read's approval.
    gate.check("tool/write", br#"{"path": "b"}"#)
        .expect("asked separately and allowed");

    assert_eq!(
        consulted.borrow().as_slice(),
        &["tool/read".to_string(), "tool/write".to_string()],
        "each Ask tool is consulted in its own right: one grant is not a session-wide yes"
    );
    // Repeating the read rides its own remembered grant; the write does
    // not inherit the read's, and vice versa.
    gate.check("tool/read", br#"{"path": "c"}"#)
        .expect("the read remembers its own approval");
    gate.check("tool/write", br#"{"path": "d"}"#)
        .expect("the write remembers its own approval");
    assert_eq!(
        consulted.borrow().len(),
        2,
        "a remembered grant is per tool, so no further consultation happens"
    );
    assert_eq!(
        gate.session_approvals(),
        vec!["tool/read".to_string(), "tool/write".to_string()],
        "the session records one grant per approved tool, and only for Ask tools"
    );
    // And the decisions read the way the policy says: two asks, then two
    // remembered grants -- never an Allow that was never given.
    assert_eq!(
        decisions(&gate),
        vec![
            ApprovalDecision::AllowedByAsk,
            ApprovalDecision::AllowedByAsk,
            ApprovalDecision::AllowedBySession,
            ApprovalDecision::AllowedBySession,
        ]
    );
}

#[test]
fn refusal_and_hook_failure_prevent_dispatch() {
    // A refusing approver denies without granting.
    let consulted = Rc::new(RefCell::new(Vec::new()));
    let mut gate = ApprovalGate::new(catalog(), ApprovalPolicy::new(PolicyRule::Ask));
    gate.set_approver(Box::new(Scripted {
        answers: vec![Ok(false)],
        always: false,
        consulted: Rc::clone(&consulted),
    }));
    let err = gate.check("tool/read", br#"{"path": "a"}"#).unwrap_err();
    assert!(matches!(
        err,
        ApprovalError::Denied {
            decision: ApprovalDecision::DeniedByAsk,
            ..
        }
    ));
    assert!(gate.session_approvals().is_empty());
    // A failing hook fails closed: denied, reason carried, nothing granted.
    let mut gate = ApprovalGate::new(catalog(), ApprovalPolicy::new(PolicyRule::Ask));
    gate.set_approver(Box::new(Scripted {
        answers: vec![Err("hook wedged".to_string())],
        always: false,
        consulted: Rc::clone(&consulted),
    }));
    let err = gate.check("tool/read", br#"{"path": "a"}"#).unwrap_err();
    match err {
        ApprovalError::Denied {
            decision, reason, ..
        } => {
            assert_eq!(decision, ApprovalDecision::DeniedHookFailed);
            assert!(reason.contains("hook wedged"), "reason: {reason}");
        }
        other => panic!("expected hook-failed denial, got {other}"),
    }
    assert!(gate.session_approvals().is_empty());
    assert_eq!(decisions(&gate), vec![ApprovalDecision::DeniedHookFailed]);
}

#[test]
fn headless_ask_denies_loudly_without_a_decider() {
    // No approver installed: ask-ruled tools deny with provenance,
    // allow-ruled tools still grant (policy, not presence, decides).
    let mut gate = ApprovalGate::headless(
        catalog(),
        ApprovalPolicy::new(PolicyRule::Ask).with_rule("tool/write".to_string(), PolicyRule::Allow),
    );
    let err = gate.check("tool/read", br#"{"path": "a"}"#).unwrap_err();
    match err {
        ApprovalError::Denied {
            decision, reason, ..
        } => {
            assert_eq!(decision, ApprovalDecision::DeniedHeadless);
            assert!(reason.contains("headless"), "reason: {reason}");
        }
        other => panic!("expected headless denial, got {other}"),
    }
    gate.check("tool/write", br#"{"path": "w"}"#)
        .expect("allow needs no decider");
    // Unknown tools deny before anything else, with no owning plugin.
    let err = gate.check("tool/nope", b"{}").unwrap_err();
    assert!(matches!(err, ApprovalError::UnknownTool { .. }));
    let log = gate.log();
    assert_eq!(log.len(), 3);
    assert_eq!(log[0].plugin, Some(plugin("p-tools")));
    assert_eq!(log[2].plugin, None);
    assert_eq!(log[2].decision, ApprovalDecision::UnknownTool);
    assert_eq!(seqs(&gate), vec![1, 2, 3]);
}

#[test]
fn audit_log_covers_every_path_with_provenance() {
    let consulted = Rc::new(RefCell::new(Vec::new()));
    let mut gate = ApprovalGate::new(catalog(), ApprovalPolicy::new(PolicyRule::Ask));
    gate.set_approver(Box::new(Scripted::allow(&consulted)));
    let _ = gate.check("tool/read", br#"{"path": "a"}"#);
    let _ = gate.check("tool/nope", b"{}");
    let _ = gate.check("tool/read", br#"{}"#);
    let records: Vec<ApprovalRecord> = gate.log().to_vec();
    assert_eq!(records.len(), 3);
    // Dense sequence, every record names its tool and decision.
    for (index, record) in records.iter().enumerate() {
        assert_eq!(record.seq, index as u64 + 1);
        assert!(!record.tool.is_empty());
        assert!(!record.detail.is_empty());
    }
    // Grants and denials both land in the same ordered trail.
    assert_eq!(
        decisions(&gate),
        vec![
            ApprovalDecision::AllowedByAsk,
            ApprovalDecision::UnknownTool,
            ApprovalDecision::SchemaRejected,
        ]
    );
}

/// A session peek records nothing; only the dispatched `check` writes the
/// audit row.
///
/// The design note says it plainly: "Session peeks (`rule_for`,
/// `session_approvals`) record nothing; only the dispatched `check`
/// writes the audit row." `rule_for` is documented in the code as "the
/// rule one `check` would apply, without recording anything" — and in
/// this file it appeared exactly once, in a comment. The behaviour was
/// never exercised.
///
/// This is an audit-integrity property, not a tidiness one. The log is
/// the record of what a person was asked and what they decided. A peek
/// that wrote a row would put an entry there for a decision nobody made,
/// and an approval audit containing fabricated decisions is worse than no
/// audit at all — it cannot be used to answer "did the user approve
/// this?", which is the only question anyone asks of it.
///
/// A UI is exactly where a peek is added, because a panel wants to show
/// "this tool will prompt" before the user acts. So the fixture peeks
/// first, dispatches second, and peeks again afterwards, covering both
/// sides of the decision: a peek must not create a row, and a peek after
/// a real decision must not create another one.
#[test]
fn session_peeks_record_nothing_while_check_writes_exactly_one_row() {
    let consulted = Rc::new(RefCell::new(Vec::new()));
    let mut gate = ApprovalGate::new(
        catalog(),
        ApprovalPolicy::new(PolicyRule::Deny).with_rule("tool/read".to_string(), PolicyRule::Ask),
    );
    gate.set_approver(Box::new(Scripted::allow(&consulted)));

    // Peeking, repeatedly, on tools with different rules. None of this is
    // a decision, so none of it may be recorded.
    assert_eq!(
        gate.rule_for("tool/read"),
        PolicyRule::Ask,
        "the peek reports the rule one check would apply"
    );
    assert_eq!(gate.rule_for("tool/write"), PolicyRule::Deny);
    assert_eq!(gate.rule_for("tool/read"), PolicyRule::Ask);
    assert!(
        gate.log().is_empty(),
        "peeking writes no audit row: {:?}",
        gate.log()
    );
    assert!(
        gate.session_approvals().is_empty(),
        "and admits nothing into the session: {:?}",
        gate.session_approvals()
    );
    assert!(
        consulted.borrow().is_empty(),
        "nor consults the approver — a peek is not a question: {:?}",
        consulted.borrow()
    );

    // The one real decision.
    gate.check("tool/read", br#"{"path": "a"}"#)
        .expect("asked and allowed");
    let after = gate.log().len();
    assert_eq!(
        after,
        1,
        "the dispatched check writes exactly one audit row: {:?}",
        gate.log()
    );
    assert_eq!(gate.session_approvals(), vec!["tool/read".to_string()]);
    assert_eq!(
        consulted.borrow().as_slice(),
        &["tool/read".to_string()],
        "and the approver was asked exactly once"
    );

    // Peeking after a decision must still record nothing: the answer is
    // already in the log, and a second row would double-count it.
    assert_eq!(gate.rule_for("tool/read"), PolicyRule::Ask);
    assert_eq!(
        gate.log().len(),
        after,
        "a peek after a decision adds no second row: {:?}",
        gate.log()
    );
    assert_eq!(
        gate.session_approvals(),
        vec!["tool/read".to_string()],
        "and does not re-admit"
    );
    assert_eq!(
        consulted.borrow().as_slice(),
        &["tool/read".to_string()],
        "nor re-consult the approver"
    );

    // The second dispatch rides the session approval. That is a decision
    // too — a different one, `AllowedBySession` rather than
    // `AllowedByAsk` — so it owes the audit trail exactly one row of its
    // own. A first draft of this fixture stopped after the asked
    // decision and a mutation that skipped the session-ride row passed
    // it, which is the same silent-hole shape the peeks are about.
    gate.check("tool/read", br#"{"path": "b"}"#)
        .expect("session remembers");
    assert_eq!(
        gate.log().len(),
        after + 1,
        "the session ride writes one row of its own, not none and not two: \
         {:?}",
        gate.log()
    );
    let decisions: Vec<&ApprovalDecision> =
        gate.log().iter().map(|record| &record.decision).collect();
    assert_eq!(
        decisions,
        vec![
            &ApprovalDecision::AllowedByAsk,
            &ApprovalDecision::AllowedBySession
        ],
        "and the two rows record different decisions, in order: {decisions:?}"
    );
}

/// The descriptor byte and field caps hold at their exact boundaries.
///
/// The design note gives two concrete numbers — a description of 1–1024
/// bytes and at most 32 fields — and neither was asserted anywhere:
/// `MAX_DESCRIPTION_BYTES` and `MAX_SCHEMA_FIELDS` had zero references
/// in the test suite, and the existing catalog test only covers the
/// *empty* description and a duplicate field.
///
/// Both caps exist to bound what a plugin can put in a manifest, which
/// is untrusted input. A missing upper bound is therefore not a
/// performance note; it removes the ceiling entirely.
///
/// The boundary is the only thing worth testing here. A fixture that
/// passes `"does tool/read"` checks nothing — it is three orders of
/// magnitude under the cap. What matters is that 1024 bytes is accepted
/// and 1025 is not, and that the 32nd field fits while the 33rd does
/// not, because an off-by-one in either comparison is invisible to every
/// obviously-valid case.
///
/// The field cap counts *required plus optional together*, not each
/// bucket alone, so the fixture splits the count across both to make that
/// explicit: 16 required and 16 optional is the last accepted shape,
/// and adding one more optional field breaks it.
#[test]
fn descriptor_description_and_field_caps_hold_at_their_boundaries() {
    use pluginapi::approval::{MAX_DESCRIPTION_BYTES, MAX_SCHEMA_FIELDS};

    let registry = registered("p-caps", &["tool/cap"]);
    // Distinct names per bucket: reusing f0..f15 in both would trip the
    // duplicate-name rule before the field cap was ever consulted, which
    // is the fixture reporting a different defect than the one under
    // test.
    let req_field = |n: usize| field(&format!("req{n}"), ParamKind::String);
    let opt_field = |n: usize| field(&format!("opt{n}"), ParamKind::String);
    let build = |required: Vec<ParamField>, optional: Vec<ParamField>, desc: String| {
        ToolCatalog::build(
            &registry,
            vec![ToolDescriptor {
                name: "tool/cap".to_string(),
                description: desc,
                params: ParamSchema { required, optional },
                shaping: Default::default(),
            }],
        )
    };

    // Description: the lower bound is exercised by the shape of this
    // test (a real description), so both ends of 1..=1024 are pinned.
    assert!(
        build(vec![], vec![], "d".to_string()).is_ok(),
        "a one-byte description is inside the rule"
    );
    assert!(
        build(vec![], vec![], "d".repeat(MAX_DESCRIPTION_BYTES)).is_ok(),
        "exactly {MAX_DESCRIPTION_BYTES} bytes is the last accepted length"
    );
    let err = build(vec![], vec![], "d".repeat(MAX_DESCRIPTION_BYTES + 1)).unwrap_err();
    assert!(
        matches!(err, CatalogError::InvalidDescriptor { .. }),
        "one byte over is refused: {err:?}"
    );
    assert!(
        build(vec![], vec![], String::new()).is_err(),
        "and the empty end is refused too, so the rule is 1..=1024"
    );

    // Fields: 16 + 16 is the cap, counted across both buckets.
    let half = MAX_SCHEMA_FIELDS / 2;
    assert_eq!(half * 2, MAX_SCHEMA_FIELDS, "the split is even");
    assert!(
        build(
            (0..half).map(req_field).collect(),
            (0..half).map(opt_field).collect(),
            "ok".to_string(),
        )
        .is_ok(),
        "exactly {MAX_SCHEMA_FIELDS} fields across both buckets is accepted"
    );
    let err = build(
        (0..half).map(req_field).collect(),
        (0..half + 1).map(opt_field).collect(),
        "ok".to_string(),
    )
    .unwrap_err();
    assert!(
        matches!(err, CatalogError::InvalidDescriptor { .. }),
        "one field over the cap is refused: {err:?}"
    );
}

/// Every parameter kind accepts its own values and rejects the rest.
///
/// The design note pins the table exactly: kinds are
/// `string` / `integer` (`^-?\d+$`) / `number` / `boolean`, and "null
/// and arrays never satisfy a typed field". Only `String` and `Integer`
/// were ever constructed in this suite — `Number` and `Boolean` appeared
/// nowhere — so half the table was never exercised, including the
/// optional `-` in the integer rule, which is a semantic statement
/// rather than a formatting detail: `-1` is a valid integer argument and
/// must not be refused as malformed.
///
/// The refusal half matters as much as the acceptance half. A schema
/// validator that let `null` or an array through for a typed field would
/// be passing unchecked data to an executor, and the gate is the last
/// place that sees it before dispatch — the same reasoning as the
/// descriptor caps, on the request side rather than the manifest side.
///
/// Each case is driven through `ApprovalGate::check`, so the whole
/// path — parse, schema, policy — is what is under test rather than the
/// matcher alone.
#[test]
fn each_parameter_kind_accepts_its_own_values_and_nothing_else() {
    let registry = registered("p-kinds", &["tool/kind"]);
    let with_kind = |kind: ParamKind| {
        ToolCatalog::build(
            &registry,
            vec![ToolDescriptor {
                name: "tool/kind".to_string(),
                description: "typed argument".to_string(),
                params: ParamSchema {
                    required: vec![field("v", kind)],
                    optional: vec![],
                },
                shaping: Default::default(),
            }],
        )
        .expect("catalog builds")
    };
    let verdict = |kind: ParamKind, args: &str| {
        let mut gate = ApprovalGate::new(with_kind(kind), ApprovalPolicy::new(PolicyRule::Allow));
        gate.check("tool/kind", args.as_bytes()).is_ok()
    };

    // Integer, including the signed form the regex promises.
    assert!(
        verdict(ParamKind::Integer, r#"{"v": 10}"#),
        "a positive integer satisfies an integer field"
    );
    assert!(
        verdict(ParamKind::Integer, r#"{"v": -1}"#),
        "a negative integer does too: the rule is ^-?\\d+$"
    );
    assert!(
        verdict(ParamKind::Integer, r#"{"v": 0}"#),
        "and zero, which is the case a naive is_empty check gets wrong"
    );

    // Number and Boolean: never constructed anywhere before this.
    assert!(
        verdict(ParamKind::Number, r#"{"v": 10}"#),
        "a number satisfies a number field"
    );
    assert!(
        verdict(ParamKind::Number, r#"{"v": 1.5}"#),
        "and a fractional one"
    );
    assert!(
        verdict(ParamKind::Boolean, r#"{"v": true}"#),
        "true satisfies a boolean field"
    );
    assert!(
        verdict(ParamKind::Boolean, r#"{"v": false}"#),
        "and so does false, which must not read as absent"
    );

    // Cross-kind refusals: right value, wrong declared kind.
    assert!(
        !verdict(ParamKind::Integer, r#"{"v": 1.5}"#),
        "1.5 is not an integer"
    );
    assert!(
        !verdict(ParamKind::Integer, r#"{"v": "10"}"#),
        "a quoted digit is not"
    );
    assert!(
        !verdict(ParamKind::Number, r#"{"v": "1.5"}"#),
        "a quoted number is not"
    );
    assert!(
        !verdict(ParamKind::Boolean, r#"{"v": 1}"#),
        "1 is not a boolean"
    );
    assert!(
        !verdict(ParamKind::String, r#"{"v": 10}"#),
        "10 is not a string"
    );

    // Null and arrays never satisfy a typed field, for any kind.
    for kind in [
        ParamKind::String,
        ParamKind::Integer,
        ParamKind::Number,
        ParamKind::Boolean,
    ] {
        assert!(
            !verdict(kind, r#"{"v": null}"#),
            "{kind:?} must not accept null"
        );
        assert!(
            !verdict(kind, r#"{"v": []}"#),
            "{kind:?} must not accept an array"
        );
        assert!(
            !verdict(kind, r#"{"v": {}}"#),
            "{kind:?} must not accept an object"
        );
        assert!(
            !verdict(kind, r#"{"v": ["x"]}"#),
            "{kind:?} must not accept a populated array"
        );
    }
}

/// A refusal leaves no memory: the next call asks again.
///
/// The design note says "Deny needs no memory (policy answers every
/// time)". Nothing asserted it, and the assertion that matters is the
/// negative one.
///
/// `session_approved` is not a cache of results — it is the set of tools
/// whose approver said yes, and membership makes the gate *skip* the
/// approver entirely. So a tool that got a no must not appear in it. A
/// plausible-looking optimisation would record refusals too, on the
/// reasoning that the user clearly does not want that tool again — and
/// the effect would be to stop asking, turning a decision the user made
/// once into a standing policy they never set.
///
/// Both forms of "no" are covered because they take different paths.
/// A policy `Deny` never reaches an approver at all, so it can only be
/// wrong by the policy layer recording something. A user denial does
/// reach one, and comes back `Ok(false)` — that is where a
/// remember-the-answer refactor would land.
#[test]
fn a_refused_call_leaves_no_memory_and_the_next_call_asks_again() {
    let consulted = Rc::new(RefCell::new(Vec::new()));

    // A user denial: the approver is consulted and says no.
    let mut gate = ApprovalGate::new(
        catalog(),
        ApprovalPolicy::new(PolicyRule::Deny).with_rule("tool/read".to_string(), PolicyRule::Ask),
    );
    gate.set_approver(Box::new(Scripted {
        answers: vec![Ok(false)],
        consulted: Rc::clone(&consulted),
        always: false,
    }));

    assert!(
        gate.check("tool/read", br#"{"path": "a"}"#).is_err(),
        "a user denial refuses the call"
    );
    assert!(
        gate.session_approvals().is_empty(),
        "and records no session approval: {:?}",
        gate.session_approvals()
    );

    // The decisive one: the tool was asked about once, so asking again
    // proves nothing was remembered. With the answer list exhausted the
    // approver denies again, so both calls fail for the same reason and
    // the only thing that distinguishes them is the consultation count.
    assert!(
        gate.check("tool/read", br#"{"path": "b"}"#).is_err(),
        "the second call is refused again"
    );
    assert_eq!(
        consulted.borrow().len(),
        2,
        "and the approver was asked twice — a remembered refusal would \\
         have suppressed the second question, silently converting one \\
         decision into a policy: {:?}",
        consulted.borrow()
    );

    // A policy Deny takes the other path: no approver is consulted, and
    // nothing is recorded either.
    let consulted_policy = Rc::new(RefCell::new(Vec::new()));
    let mut deny_gate = ApprovalGate::new(catalog(), ApprovalPolicy::new(PolicyRule::Deny));
    deny_gate.set_approver(Box::new(Scripted::allow_always(&consulted_policy)));
    assert!(
        deny_gate.check("tool/write", br#"{"path": "w"}"#).is_err(),
        "a policy-denied tool never runs"
    );
    assert!(
        consulted_policy.borrow().is_empty(),
        "and never consults the approver: {:?}",
        consulted_policy.borrow()
    );
    assert!(
        deny_gate.session_approvals().is_empty(),
        "nor records a session approval: {:?}",
        deny_gate.session_approvals()
    );

    // The contrast that gives the set its meaning: an *allow* does land
    // there, which is what makes the two assertions above meaningful.
    let consulted_yes = Rc::new(RefCell::new(Vec::new()));
    let mut yes_gate = ApprovalGate::new(
        catalog(),
        ApprovalPolicy::new(PolicyRule::Deny).with_rule("tool/read".to_string(), PolicyRule::Ask),
    );
    yes_gate.set_approver(Box::new(Scripted::allow_always(&consulted_yes)));
    yes_gate
        .check("tool/read", br#"{"path": "a"}"#)
        .expect("approved");
    assert_eq!(
        yes_gate.session_approvals(),
        vec!["tool/read".to_string()],
        "an approval is remembered, so its absence above means something"
    );
}

/// An audit record names the owning plugin when it is known, and says so
/// honestly when it is not.
///
/// The design note gives the record shape as `ApprovalRecord { seq,
/// tool, plugin, decision, detail }`, and the existing provenance test —
/// despite its name — checks `seq`, `tool`, `decision` and `detail`, and
/// never `plugin`.
///
/// The field is not uniformly populated, and the exceptions are the
/// point. A call for a tool the catalog does not know has no owning
/// plugin, so the record carries none: that is precisely the case where
/// "who ran this?" is unanswerable, and the audit trail should say so
/// rather than name a bystander. Asserting a plugin is *always* present
/// would be wrong; asserting it is *never* present would be wrong too.
/// Both directions of that are worth pinning, because the plausible
/// defect is filling the field in to make the shape uniform.
///
/// That defect is an integrity problem, not a cosmetic one. The audit is
/// drained into the session journal, so a record attributing a decision
/// to a plugin that does not own the tool would put a wrong owner in a
/// durable log — and an owner is exactly what a reader consults the log
/// for.
#[test]
fn audit_records_attribute_the_owning_plugin_and_never_a_bystander() {
    // A known tool: the record names the plugin that contributed it.
    let mut gate = ApprovalGate::new(catalog(), ApprovalPolicy::new(PolicyRule::Allow));
    gate.check("tool/read", br#"{"path": "a"}"#)
        .expect("allowed");
    let allowed = gate.log().last().expect("a record").clone();
    let owner = catalog_tool_plugin(&catalog(), "tool/read");
    assert_eq!(
        allowed.plugin.as_ref(),
        Some(&owner),
        "a known tool's record names its owning plugin"
    );

    // An unknown tool: no catalog entry, so no owner. The absence is the
    // honest answer.
    let mut gate = ApprovalGate::new(catalog(), ApprovalPolicy::new(PolicyRule::Allow));
    gate.check("tool/nope", b"{}").expect_err("unknown tool");
    let unknown = gate.log().last().expect("a record").clone();
    assert_eq!(
        unknown.tool, "tool/nope",
        "the record still names the tool that was asked for"
    );
    assert!(
        unknown.plugin.is_none(),
        "and attributes it to nobody, because no plugin contributed it: {:?}",
        unknown
    );

    // A schema rejection is different again: the tool *is* known and has
    // an owner, so the refusal must still carry it. Attributing a
    // rejection to nobody would hide which plugin's contract was
    // violated.
    let mut gate = ApprovalGate::new(catalog(), ApprovalPolicy::new(PolicyRule::Allow));
    gate.check("tool/read", br#"{}"#)
        .expect_err("missing required field");
    let rejected = gate.log().last().expect("a record").clone();
    assert_eq!(
        rejected.decision,
        ApprovalDecision::SchemaRejected,
        "a schema rejection is recorded as one"
    );
    assert_eq!(
        rejected.plugin.as_ref(),
        Some(&owner),
        "and still names the plugin whose contract was violated: {rejected:?}"
    );
}

/// The plugin that contributed a tool to a catalog.
fn catalog_tool_plugin(catalog: &ToolCatalog, tool: &str) -> PluginId {
    catalog.get(tool).expect("a catalogued tool").plugin.clone()
}

/// The per-tool rule wins whatever its value: explicitness, not
/// severity.
///
/// The design note writes the order as "`Deny` > `Ask` > `Allow` by
/// explicitness (per-tool beats default)". The parenthetical is the
/// whole rule, and it is easy to misread the three names as a severity
/// ranking — under which the most restrictive rule should win whatever
/// wrote it.
///
/// They differ on three of the nine combinations. A per-tool `Allow`
/// beside a default `Deny` resolves to `Allow` here, even though `Deny`
/// is the stricter of the two; under a severity reading it would
/// resolve to `Deny`. Same for per-tool `Ask` beside a default `Allow`,
/// and per-tool `Allow` beside a default `Ask`.
///
/// That direction is the one worth being certain about. A host setting
/// `Deny` as its blanket rule is expressing a default posture, and a
/// per-tool `Allow` is a specific decision about a specific tool.
/// Reversing the pair would make the blanket rule un-overridable, which
/// is not a policy anyone writes on purpose.
///
/// The full matrix is asserted rather than the two pairs the existing
/// test covers, because "per-tool beats default" is one rule with nine
/// cases and the interesting ones are the three that disagree with the
/// naive reading.
#[test]
fn policy_resolution_is_by_explicitness_not_severity() {
    use pluginapi::approval::PolicyRule::{Allow, Ask, Deny};

    let rules = [Allow, Ask, Deny];
    let mut disagreements = 0;
    for default in rules {
        for per_tool in rules {
            let policy = ApprovalPolicy::new(default);
            let policy = match per_tool {
                Allow => policy.with_rule("tool/read".to_string(), Allow),
                Ask => policy.with_rule("tool/read".to_string(), Ask),
                Deny => policy.with_rule("tool/read".to_string(), Deny),
            };
            let resolved = policy.rule_for("tool/read");
            assert_eq!(
                resolved, per_tool,
                "per-tool {per_tool:?} beats default {default:?}, and \
                 not the stricter of the two"
            );

            // A tool with no per-tool rule still takes the default.
            assert_eq!(
                policy.rule_for("tool/other"),
                default,
                "an unlisted tool takes the default {default:?}"
            );

            // Count the cells where a severity reading would disagree,
            // so this test states what it is defending.
            let stricter = match (default, per_tool) {
                (Deny, _) => Deny,
                (_, Deny) => Deny,
                (Ask, _) | (_, Ask) => Ask,
                _ => Allow,
            };
            if stricter != per_tool {
                disagreements += 1;
            }
        }
    }
    assert_eq!(
        disagreements, 3,
        "exactly three of the nine cells disagree with a severity reading; \\
         those are the ones this rule turns on"
    );
}

/// The descriptor section says a tool's `name` follows the "registry
/// name rule: 1–128 printable ASCII minus quote/backslash", and then
/// adds one sentence for the other site: "Field names follow the same
/// registry name rule as tool names."
///
/// Nothing in this suite reached either bound. The description and
/// field-*count* caps got a boundary fixture last time; the name caps
/// got none, and this file contained no `128` at all — so deleting both
/// `valid_name` calls in `validate_descriptor` would leave every test
/// green while a plugin could ship a 1000-byte tool name or a 200-byte
/// field name in its manifest. The registry's own 1–128 boundary is
/// pinned in `registry.rs`; nothing tied the approval gate to it.
#[test]
fn descriptor_and_field_names_hold_the_registry_name_rule() {
    use corelib::ids::MAX_ID_LEN;
    // The number both sites quote in their refusal text.
    assert_eq!(MAX_ID_LEN, 128, "the descriptor name rule is 1–128 bytes");

    // An empty registry means any descriptor that survives validation
    // fails later as `UnknownTool`, so the error itself says whether the
    // *name rule* passed. That is what lets the whole byte range be
    // walked against the real validator.
    let name_verdict = |name: &str| {
        let err = ToolCatalog::build(
            &Registry::new(),
            vec![ToolDescriptor {
                name: name.to_string(),
                description: "d".to_string(),
                params: ParamSchema {
                    required: vec![],
                    optional: vec![],
                },
                shaping: Default::default(),
            }],
        )
        .expect_err("an undescribed name never builds");
        match err {
            CatalogError::InvalidDescriptor { .. } => false,
            other => {
                assert!(
                    matches!(other, CatalogError::UnknownTool { .. }),
                    "a name past validation fails on the registry, not the rule: {other:?}"
                );
                true
            }
        }
    };

    // Every representable byte, decided against the documented window.
    for b in 0u8..=0x7f {
        let candidate = format!("a{}c", b as char);
        let expected = (0x20..=0x7e).contains(&b) && b != b'"' && b != b'\\';
        assert_eq!(
            name_verdict(&candidate),
            expected,
            "byte 0x{b:02x} should be {}",
            if expected { "accepted" } else { "refused" }
        );
    }
    // Real `String`s a lone byte cannot express: a short, well-under-the
    // -limit name is still refused, because the rule is about bytes.
    for hostile in ["é", "aéb", "Ωmega", "\u{7f}del", "tab\there"] {
        assert!(!name_verdict(hostile), "refused: {hostile:?}");
    }

    // Both ends of the bound, and the accepted name is really held.
    let at_cap = "x".repeat(MAX_ID_LEN);
    let registry = registered("p-edge", &[at_cap.as_str()]);
    let catalog = ToolCatalog::build(&registry, vec![describe(&at_cap, vec![], vec![])])
        .expect("a name of exactly MAX_ID_LEN bytes is legal");
    assert!(
        catalog.get(&at_cap).is_some(),
        "and the catalog holds it: a name nothing can look up is not usable"
    );
    let over = "x".repeat(MAX_ID_LEN + 1);
    let err = ToolCatalog::build(&Registry::new(), vec![describe(&over, vec![], vec![])])
        .expect_err("one byte over the bound is refused");
    match &err {
        // The operator-facing reason quotes the bound as text, so it is
        // checked against the constant rather than trusted: move the
        // constant and forget this string, and this fails.
        CatalogError::InvalidDescriptor { reason, .. } => assert!(
            reason.contains(&MAX_ID_LEN.to_string()),
            "the refusal names the bound it hit: {reason}"
        ),
        other => panic!("one byte over is a descriptor error: {other:?}"),
    }

    // The second site: field names carry the same rule, and the
    // descriptor's own name stays legal so the field is what is judged.
    let legal = "tool/fields";
    let registry = registered("p-fields", &[legal]);
    let with_field = |field_name: &str| {
        ToolCatalog::build(
            &registry,
            vec![describe(
                legal,
                vec![field(field_name, ParamKind::String)],
                vec![],
            )],
        )
    };
    assert!(
        with_field(&"f".repeat(MAX_ID_LEN)).is_ok(),
        "a field name of exactly MAX_ID_LEN bytes is legal"
    );
    let err = with_field(&"f".repeat(MAX_ID_LEN + 1))
        .expect_err("one byte over the bound is refused for a field name too");
    assert!(
        matches!(&err, CatalogError::InvalidDescriptor { reason, .. }
            if reason.contains("field name") && reason.contains(&MAX_ID_LEN.to_string())),
        "and the refusal says which field name broke which rule: {err:?}"
    );
    // The window itself, on the field site: a `valid_name` call dropped
    // from the field loop alone would let these through while every
    // length fixture still passed.
    for hostile in ["a\"b", "a\\b", "a\u{7f}b", "aéb"] {
        let err = with_field(hostile).expect_err("a field name outside the window is refused");
        assert!(
            matches!(&err, CatalogError::InvalidDescriptor { reason, .. }
                if reason.contains("field name")),
            "refused for the name, not the count: {err:?}"
        );
    }
}

/// EVE-85: destructive classification is by wire-name shape, so
/// dynamic catalogs are covered without a host-side list. Read-only
/// names stay unclassified; every shipped destructive name and the
/// dynamic classes (skills, future fs/git/network methods) classify.
#[test]
fn destructive_classification_covers_dynamic_catalogs() {
    use pluginapi::approval::{destructive_class, DestructiveClass};
    // Shipped names.
    assert_eq!(
        destructive_class("tool/shell"),
        Some(DestructiveClass::Execution)
    );
    assert_eq!(
        destructive_class("bash/run"),
        Some(DestructiveClass::Execution)
    );
    assert_eq!(
        destructive_class("fs/write"),
        Some(DestructiveClass::Mutation)
    );
    assert_eq!(
        destructive_class("fs/edit"),
        Some(DestructiveClass::Mutation)
    );
    // Dynamic catalogs: a skill tool runs a script whatever its
    // local name claims, and future ABI methods classify by verb.
    assert_eq!(
        destructive_class("skill/notes/summarize"),
        Some(DestructiveClass::Execution),
        "a skill tool is execution even under a read-only-sounding name"
    );
    assert_eq!(
        destructive_class("git/push"),
        Some(DestructiveClass::Mutation)
    );
    assert_eq!(
        destructive_class("http/fetch"),
        Some(DestructiveClass::Network)
    );
    // Read-only by shape: no class, no pin. The `tool/` entries are
    // the HOST's own names, which have explicit seams of their own.
    for name in [
        "fs/read",
        "fs/list",
        "git/status",
        "git/diff",
        "git/log",
        "tool/edit",
        "tool/read",
        "tool/echo",
    ] {
        assert_eq!(destructive_class(name), None, "{name} stays unclassified");
    }
}

/// A plugin may declare any well-formed contribution name, so the
/// `tool/` namespace cannot be blanket-exempt.
///
/// Contribution names are validated for syntax only — 1..=MAX_ID_LEN
/// printable ASCII minus `"` and `\\` (`registry::valid_name` →
/// `corelib::ids::is_valid_id_syntax`) — so a local plugin is free to
/// declare `tool/exec`. When `destructive_class` returned `None` for
/// every `tool/` name, such a contribution reached the catalog
/// unclassified and took the `Allow` default with the destructive gate
/// armed: the EVE-85 hole, reopened through the one namespace the
/// classifier skipped. Unrecognised `tool/` names classify by shape
/// like any other ABI catalog name.
#[test]
fn destructive_classification_covers_plugin_declared_tool_names() {
    use pluginapi::approval::{destructive_class, DestructiveClass};
    // The claim this pins: these names are well-formed contributions,
    // so a plugin can really declare them.
    for name in ["tool/exec", "tool/bash", "tool/write", "tool/fetch"] {
        assert!(
            corelib::ids::is_valid_id_syntax(name),
            "{name} is a legal contribution name a plugin can declare"
        );
    }
    assert_eq!(
        destructive_class("tool/exec"),
        Some(DestructiveClass::Execution),
        "a plugin's tool/exec is execution, not an unclassified Allow"
    );
    assert_eq!(
        destructive_class("tool/bash"),
        Some(DestructiveClass::Execution)
    );
    assert_eq!(
        destructive_class("tool/write"),
        Some(DestructiveClass::Mutation)
    );
    assert_eq!(
        destructive_class("tool/fetch"),
        Some(DestructiveClass::Network)
    );
    // The host's own seams are still exempt, so this is not a
    // reclassification of everything under `tool/`.
    assert_eq!(destructive_class("tool/edit"), None);
    assert_eq!(
        destructive_class("tool/shell"),
        Some(DestructiveClass::Execution)
    );
}

/// EVE-85: with the destructive gate on and the default `Allow`,
/// the shape-based classifier pins classified names to `Ask`
/// without a per-tool entry, so dynamic catalog names route
/// through the gate alongside the static four. Per-tool rules win
/// in both directions; the gate is suppressed under non-`Allow`
/// defaults so classification never widens `Deny` to `Ask`.
#[test]
fn destructive_gate_pins_classified_names_under_allow() {
    use pluginapi::approval::{destructive_class, ApprovalPolicy, DestructiveClass, PolicyRule};
    // Sanity: the four shipped destructive names classify, the
    // dynamic ones the docs promise also classify, and read-only
    // names do not.
    assert_eq!(
        destructive_class("tool/shell"),
        Some(DestructiveClass::Execution)
    );
    assert_eq!(
        destructive_class("git/push"),
        Some(DestructiveClass::Mutation)
    );
    assert_eq!(
        destructive_class("http/fetch"),
        Some(DestructiveClass::Network)
    );
    assert_eq!(
        destructive_class("skill/notes/summarize"),
        Some(DestructiveClass::Execution)
    );
    assert_eq!(destructive_class("fs/read"), None);

    // Gate on, default `Allow`: classified names pin to `Ask`;
    // the static four are all classified, so a fresh policy pins
    // them implicitly without a per-tool entry.
    let policy = ApprovalPolicy::new(PolicyRule::Allow).with_destructive_gate(true);
    for name in [
        "tool/shell",
        "fs/edit",
        "fs/write",
        "bash/run",
        "git/push",
        "http/fetch",
        "skill/notes/summarize",
    ] {
        assert_eq!(
            policy.rule_for(name),
            PolicyRule::Ask,
            "{name} classifies Ask"
        );
        assert!(!policy.has_tool_rule(name), "{name} has no per-tool entry");
    }
    // Read-only names stay at the default.
    for name in ["fs/read", "git/status", "git/log", "tool/edit"] {
        assert_eq!(
            policy.rule_for(name),
            PolicyRule::Allow,
            "{name} stays Allow"
        );
    }

    // Per-tool rule wins in both directions: a parked `Allow`
    // override and a parked `Deny` override both beat classification.
    let policy = policy
        .with_rule("git/push".into(), PolicyRule::Allow)
        .with_rule("http/fetch".into(), PolicyRule::Deny);
    assert_eq!(policy.rule_for("git/push"), PolicyRule::Allow);
    assert!(policy.has_tool_rule("git/push"));
    assert_eq!(policy.rule_for("http/fetch"), PolicyRule::Deny);

    // Gate off: classification is suppressed; the default applies
    // to every classified name, so dynamic catalogs run unprompted
    // — exactly the hole the gate exists to close.
    let policy = ApprovalPolicy::new(PolicyRule::Allow);
    assert_eq!(policy.rule_for("git/push"), PolicyRule::Allow);
    assert_eq!(policy.rule_for("skill/notes/summarize"), PolicyRule::Allow);

    // Non-`Allow` defaults suppress the gate: a classified name
    // never widens `Deny` to `Ask`, and never narrows `Ask`.
    let policy = ApprovalPolicy::new(PolicyRule::Deny).with_destructive_gate(true);
    assert_eq!(policy.rule_for("git/push"), PolicyRule::Deny);
    let policy = ApprovalPolicy::new(PolicyRule::Ask).with_destructive_gate(true);
    assert_eq!(policy.rule_for("git/push"), PolicyRule::Ask);
}

#[test]
fn exact_hard_denies_outrank_per_tool_allow_and_session_grants() {
    let mut gate = ApprovalGate::new(
        catalog(),
        ApprovalPolicy::new(PolicyRule::Allow)
            .with_rule("tool/write".to_string(), PolicyRule::Allow),
    );
    gate.add_hard_denies(vec!["tool/write".to_string()]);
    gate.restore_session_approvals(vec!["tool/write".to_string()]);

    assert_eq!(gate.rule_for("tool/write"), PolicyRule::Deny);
    assert_eq!(
        gate.check("tool/write", br#"{"path":"file"}"#),
        Err(ApprovalError::Denied {
            tool: "tool/write".to_string(),
            decision: ApprovalDecision::DeniedByHardDeny,
            reason: "tool is in the hard-deny set".to_string(),
        })
    );
    assert_eq!(
        decisions(&gate),
        vec![ApprovalDecision::DeniedByHardDeny],
        "the hard denial is recorded before any session approval can grant"
    );

    let mut literal = ApprovalGate::new(catalog(), ApprovalPolicy::new(PolicyRule::Allow));
    literal.add_hard_denies(vec!["tool/*".to_string()]);
    assert_eq!(literal.rule_for("tool/write"), PolicyRule::Allow);
    assert!(
        literal.check("tool/write", br#"{"path":"file"}"#).is_ok(),
        "glob characters are matched literally, not expanded"
    );
}

/// Danger lane (fork carve-out, 2026-12-22): with the flag
/// armed, a classified destructive name under an armed gate stays
/// Ask even past an owner Allow pin; off by default the substrate's
/// per-tool-both-directions oracle is unchanged.
#[test]
fn danger_lane_flag_pins_ask_past_owner_allow() {
    use pluginapi::approval::{destructive_class, ApprovalPolicy, PolicyRule};

    assert!(destructive_class("git/push").is_some());
    let off = ApprovalPolicy::new(PolicyRule::Allow)
        .with_destructive_gate(true)
        .with_rule("git/push".into(), PolicyRule::Allow);
    assert_eq!(
        off.rule_for("git/push"),
        PolicyRule::Allow,
        "flag off keeps substrate precedence"
    );

    let on = ApprovalPolicy::new(PolicyRule::Allow)
        .with_destructive_gate(true)
        .with_danger_outranks_owner_allow(true)
        .with_rule("git/push".into(), PolicyRule::Allow);
    assert_eq!(
        on.rule_for("git/push"),
        PolicyRule::Ask,
        "flag on: danger outranks owner allow"
    );
    assert_eq!(
        on.rule_for("fs/read"),
        PolicyRule::Allow,
        "unclassified unchanged"
    );
    assert_eq!(
        ApprovalPolicy::new(PolicyRule::Deny)
            .with_danger_outranks_owner_allow(true)
            .with_rule("git/push".into(), PolicyRule::Allow)
            .rule_for("git/push"),
        PolicyRule::Allow,
        "lane is gated on the armed destructive gate: unarmed, the Allow pin stands"
    );
}

/// OpenAPI and memory connection tools are `<name>__<tool>` with no `/`.
/// The destructive class follows the operation/method segment after the
/// last `__`, and its leading verb word (including camelCase operation
/// ids such as `deletePet` or `createPet`).
#[test]
fn destructive_classification_covers_connection_tool_names() {
    use pluginapi::approval::{destructive_class, DestructiveClass};
    assert_eq!(
        destructive_class("petstore__deletePet"),
        Some(DestructiveClass::Mutation)
    );
    assert_eq!(
        destructive_class("petstore__createPet"),
        Some(DestructiveClass::Mutation)
    );
    assert_eq!(
        destructive_class("petstore__updatePet"),
        Some(DestructiveClass::Mutation)
    );
    assert_eq!(
        destructive_class("petstore__fetchInventory"),
        Some(DestructiveClass::Network)
    );
    assert_eq!(
        destructive_class("petstore__postOrder"),
        Some(DestructiveClass::Network)
    );
    assert_eq!(
        destructive_class("weather__remote"),
        Some(DestructiveClass::Network)
    );
    assert_eq!(
        destructive_class("profile__delete"),
        Some(DestructiveClass::Mutation)
    );
    assert_eq!(
        destructive_class("petstore__runJob"),
        Some(DestructiveClass::Execution)
    );
    assert_eq!(destructive_class("petstore__getPet"), None);
    assert_eq!(destructive_class("petstore__listPets"), None);
    assert_eq!(destructive_class("profile__recall"), None);
    assert_eq!(destructive_class("tool/eve__search"), None);
    assert_eq!(destructive_class("petstore__repos_delete"), None);
}
