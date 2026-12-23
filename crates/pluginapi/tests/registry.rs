//! Transactional registration: staged contributions commit only after
//! every activation succeeds; failures roll back in reverse order with
//! plugin provenance and leave no ghosts.
use corelib::ids::PluginId;
use corelib::ids::MAX_ID_LEN;
use pluginapi::registry::{
    Activator, Contribution, ContributionKind, Disposable, HookClass, Registry, RegistryError,
};
use std::cell::RefCell;
use std::rc::Rc;

fn plugin(name: &str) -> PluginId {
    PluginId::new(name).unwrap()
}

fn tool(name: &str) -> Contribution {
    Contribution {
        kind: ContributionKind::Tool,
        name: name.to_string(),
        models: Vec::new(),
    }
}

fn provider(name: &str) -> Contribution {
    Contribution {
        kind: ContributionKind::Provider,
        name: name.to_string(),
        models: Vec::new(),
    }
}

fn hook(name: &str) -> Contribution {
    Contribution {
        kind: ContributionKind::Hook(HookClass::Permission),
        name: name.to_string(),
        models: Vec::new(),
    }
}

/// Fake owned resource: records disposal order, optionally fails it.
#[derive(Debug)]
struct FakeHandle {
    name: String,
    fail: bool,
    log: Rc<RefCell<Vec<String>>>,
}

impl Disposable for FakeHandle {
    fn describe(&self) -> String {
        format!("handle {}", self.name)
    }

    fn dispose(self: Box<Self>) -> Result<(), String> {
        self.log.borrow_mut().push(format!("dispose {}", self.name));
        if self.fail {
            Err(format!("{} jammed", self.name))
        } else {
            Ok(())
        }
    }
}

/// Fake child-process handle: disposal marks the pid killed. No real
/// processes anywhere in this suite (process supervision is EVE-16).
#[derive(Debug)]
struct FakeChild {
    pid: u32,
    killed: Rc<RefCell<Vec<u32>>>,
}

impl Disposable for FakeChild {
    fn describe(&self) -> String {
        format!("child process {}", self.pid)
    }

    fn dispose(self: Box<Self>) -> Result<(), String> {
        self.killed.borrow_mut().push(self.pid);
        Ok(())
    }
}

fn succeeding(name: &str, log: &Rc<RefCell<Vec<String>>>) -> Activator {
    let name = name.to_string();
    let log = Rc::clone(log);
    Box::new(move || {
        log.borrow_mut().push(format!("activate {name}"));
        Ok(Box::new(FakeHandle {
            name: name.clone(),
            fail: false,
            log: Rc::clone(&log),
        }) as Box<dyn Disposable>)
    })
}

fn succeeding_fail_dispose(name: &str, log: &Rc<RefCell<Vec<String>>>) -> Activator {
    let name = name.to_string();
    let log = Rc::clone(log);
    Box::new(move || {
        log.borrow_mut().push(format!("activate {name}"));
        Ok(Box::new(FakeHandle {
            name: name.clone(),
            fail: true,
            log: Rc::clone(&log),
        }) as Box<dyn Disposable>)
    })
}

fn failing(reason: &'static str) -> Activator {
    Box::new(move || Err(reason.to_string()))
}

fn spawning(pid: u32, killed: &Rc<RefCell<Vec<u32>>>) -> Activator {
    let killed = Rc::clone(killed);
    Box::new(move || {
        Ok(Box::new(FakeChild {
            pid,
            killed: Rc::clone(&killed),
        }) as Box<dyn Disposable>)
    })
}

#[test]
fn activate_commits_and_unregister_disposes_reverse() {
    let log = Rc::new(RefCell::new(Vec::new()));
    let mut registry = Registry::new();
    let staged = registry
        .stage(plugin("p-a"), vec![tool("t1"), provider("pr1"), hook("h1")])
        .unwrap();
    let id = registry
        .activate(
            staged,
            vec![
                succeeding("t1", &log),
                succeeding("pr1", &log),
                succeeding("h1", &log),
            ],
        )
        .unwrap();
    assert_eq!(id, plugin("p-a"));
    assert_eq!(registry.tool_owner("t1"), Some(&plugin("p-a")));
    assert_eq!(registry.provider_owner("pr1"), Some(&plugin("p-a")));
    assert_eq!(registry.hook_owner("h1"), Some(&plugin("p-a")));
    registry.unregister(&plugin("p-a")).unwrap();
    assert_eq!(
        *log.borrow(),
        vec![
            "activate t1",
            "activate pr1",
            "activate h1",
            "dispose h1",
            "dispose pr1",
            "dispose t1",
        ]
    );
    assert_eq!(registry.tool_owner("t1"), None);
    assert_eq!(registry.provider_owner("pr1"), None);
    assert_eq!(registry.hook_owner("h1"), None);
    assert!(!registry.is_registered(&plugin("p-a")));
}

#[test]
fn contribution_name_charset_and_length_bound_are_the_documented_rule() {
    // The staging section states the rule as a range of *bytes*:
    // "1–128 bytes of printable ASCII minus quote/backslash". The
    // number is the identifier limit, so the fixtures follow the
    // constant rather than restating 128 and hoping.
    assert_eq!(MAX_ID_LEN, 128, "docs: `1–128 bytes`");

    // Every byte, decided. The old fixture offered three hostile
    // characters; nothing said what the *accepted* set was, so
    // widening the window (a tab, a `~`, a raw high byte) or dropping
    // the exclusions all shipped green. This walks the whole byte
    // range against the same predicate the registry stages with.
    for b in 0u8..=0xff {
        let name = format!("a{}c", b as char);
        // Bytes above 0x7e cannot round-trip through `char`, so those
        // are built from the byte directly.
        let candidate = if b <= 0x7f { Some(name) } else { None };
        let accepted = match candidate {
            Some(text) => stage_accepts(&text),
            None => stage_accepts_bytes(&[b'a', b, b'c']),
        };
        let expected = (0x20..=0x7e).contains(&b) && b != b'"' && b != b'\\';
        assert_eq!(
            accepted,
            expected,
            "byte 0x{b:02x} should be {}",
            if expected { "accepted" } else { "refused" }
        );
    }

    // Real `String`s the per-byte walk cannot express: a lone `0xc3` is
    // not valid UTF-8, so the high bytes above were settled by encoding
    // rather than by the rule. These are short, well under the length
    // bound, and still refused — the byte window is a charset rule, not
    // a byte count.
    for hostile in ["é", "aéb", "Ωmega", "\u{7f}del", "tab\there"] {
        assert!(
            !stage_accepts(hostile),
            "a name with bytes outside the window is refused: {hostile:?}"
        );
    }

    // Both ends of the bound. Every refused name in the old fixture was
    // either empty or 129 bytes, so a `>=` that turned away a legal
    // 128-byte name - or a cap quietly lowered to 127 - left it green.
    let at_cap = "x".repeat(MAX_ID_LEN);
    assert_eq!(at_cap.len(), MAX_ID_LEN);
    let log = Rc::new(RefCell::new(Vec::new()));
    let mut registry = Registry::new();
    let staged = registry
        .stage(plugin("p-edge"), vec![tool(&at_cap)])
        .expect("a name of exactly MAX_ID_LEN bytes is legal");
    let activator = succeeding(&at_cap, &log);
    registry
        .activate(staged, vec![activator])
        .expect("a maximal name activates");
    // ...and it is really committed, not merely unrejected: a name the
    // host cannot look up is not a usable name.
    assert_eq!(registry.tool_owner(&at_cap), Some(&plugin("p-edge")));

    let over = "x".repeat(MAX_ID_LEN + 1);
    let err = Registry::new()
        .stage(plugin("p-edge"), vec![tool(&over)])
        .expect_err("one byte over the bound is refused");
    assert!(
        matches!(err, RegistryError::InvalidContribution { .. }),
        "one byte over MAX_ID_LEN is a shape error: {err:?}"
    );
}

/// Stages a one-tool manifest and reports whether the name was accepted.
fn stage_accepts(name: &str) -> bool {
    Registry::new()
        .stage(plugin("p-charset"), vec![tool(name)])
        .is_ok()
}

/// The same question asked with a raw byte, for values `char` cannot
/// hold — the registry takes a `String`, and a lone continuation byte
/// is not one.
fn stage_accepts_bytes(bytes: &[u8]) -> bool {
    match std::str::from_utf8(bytes) {
        Ok(text) => stage_accepts(text),
        // Not UTF-8, so not a `String` at all: a name that cannot be
        // encoded is refused by construction rather than by the rule.
        Err(_) => false,
    }
}

#[test]
fn partial_activation_rolls_back_without_ghosts() {
    let log = Rc::new(RefCell::new(Vec::new()));
    let mut registry = Registry::new();
    // An earlier plugin must survive the failed activation untouched.
    let staged = registry.stage(plugin("p-a"), vec![tool("steady")]).unwrap();
    registry
        .activate(staged, vec![succeeding("steady", &log)])
        .unwrap();
    let staged = registry
        .stage(plugin("p-b"), vec![tool("t1"), tool("t2"), tool("t3")])
        .unwrap();
    let err = registry
        .activate(
            staged,
            vec![
                succeeding("t1", &log),
                failing("boom"),
                succeeding("t3", &log),
            ],
        )
        .unwrap_err();
    assert_eq!(
        err,
        RegistryError::ActivationFailed {
            plugin: plugin("p-b"),
            contribution: "t2".to_string(),
            reason: "boom".to_string(),
        }
    );
    let text = err.to_string();
    assert!(text.contains("p-b"), "provenance missing: {text}");
    assert!(text.contains("t2"), "contribution missing: {text}");
    // The staged resource rolled back, the third activator never ran, no
    // ghost resolves, and the earlier plugin is intact.
    assert_eq!(
        *log.borrow(),
        vec!["activate steady", "activate t1", "dispose t1"]
    );
    assert_eq!(registry.tool_owner("t1"), None);
    assert_eq!(registry.tool_owner("t2"), None);
    assert_eq!(registry.tool_owner("t3"), None);
    assert!(!registry.is_registered(&plugin("p-b")));
    assert_eq!(registry.tool_owner("steady"), Some(&plugin("p-a")));
}

#[test]
fn disposal_failure_removes_ghosts_and_reports_provenance() {
    let log = Rc::new(RefCell::new(Vec::new()));
    let mut registry = Registry::new();
    let staged = registry
        .stage(plugin("p-f"), vec![tool("t1"), tool("t2"), tool("t3")])
        .unwrap();
    registry
        .activate(
            staged,
            vec![
                succeeding("t1", &log),
                succeeding_fail_dispose("t2", &log),
                succeeding("t3", &log),
            ],
        )
        .unwrap();
    let err = registry.unregister(&plugin("p-f")).unwrap_err();
    match &err {
        RegistryError::DisposalFailed {
            plugin: failed,
            failures,
        } => {
            assert_eq!(failed, &plugin("p-f"));
            assert_eq!(failures.len(), 1);
            assert!(
                failures[0].contains("t2"),
                "provenance missing: {failures:?}"
            );
        }
        other => panic!("unexpected error: {other:?}"),
    }
    let text = err.to_string();
    assert!(text.contains("p-f"), "provenance missing: {text}");
    // Every disposer ran exactly once in reverse despite the failure, and
    // no contribution resolves afterwards.
    assert_eq!(
        *log.borrow(),
        vec![
            "activate t1",
            "activate t2",
            "activate t3",
            "dispose t3",
            "dispose t2",
            "dispose t1"
        ]
    );
    assert_eq!(registry.tool_owner("t1"), None);
    assert_eq!(registry.tool_owner("t2"), None);
    assert_eq!(registry.tool_owner("t3"), None);
    assert!(!registry.is_registered(&plugin("p-f")));
    assert_eq!(
        registry.unregister(&plugin("p-f")).unwrap_err(),
        RegistryError::UnknownPlugin {
            plugin: plugin("p-f")
        }
    );
}

/// A failing disposer leaves no ghost of *any* kind.
///
/// The contract says `unregister` removes tools, providers, and hook
/// subscriptions "from every index **before** disposing resources, so
/// even a failing disposer cannot leave a callable ghost" — but the
/// disposal-failure fixture contributed only tools, and the fixtures
/// that do use a provider and a hook cover the *successful* unregister
/// and the failed-*activation* rollback instead. So the rule was proved
/// for one of the three index kinds.
///
/// That gap is the one that matters: a ghost left behind by a failing
/// disposer is a provider the host would still call, or a hook that
/// would still run on every event, and nothing in the suite would have
/// noticed.
#[test]
fn a_failing_disposer_leaves_no_provider_or_hook_ghost() {
    let log = Rc::new(RefCell::new(Vec::new()));
    let mut registry = Registry::new();
    let staged = registry
        .stage(
            plugin("p-ghost"),
            vec![tool("t-ghost"), provider("pr-ghost"), hook("h-ghost")],
        )
        .unwrap();
    registry
        .activate(
            staged,
            vec![
                succeeding("t-ghost", &log),
                succeeding("pr-ghost", &log),
                succeeding_fail_dispose("h-ghost", &log),
            ],
        )
        .expect("activation commits every kind");
    assert_eq!(registry.tool_owner("t-ghost"), Some(&plugin("p-ghost")));
    assert_eq!(
        registry.provider_owner("pr-ghost"),
        Some(&plugin("p-ghost"))
    );
    assert_eq!(registry.hook_owner("h-ghost"), Some(&plugin("p-ghost")));

    let err = registry
        .unregister(&plugin("p-ghost"))
        .expect_err("the failing disposer is reported");
    match &err {
        RegistryError::DisposalFailed {
            plugin: owner,
            failures,
        } => {
            assert_eq!(owner, &plugin("p-ghost"), "provenance names the plugin");
            assert_eq!(failures.len(), 1, "one resource failed: {failures:?}");
            assert!(
                failures[0].contains("h-ghost"),
                "and names it: {failures:?}"
            );
        }
        other => panic!("unexpected error: {other:?}"),
    }

    // The claim: every index is clear, so nothing the operator could
    // call is still bound to a plugin whose resources are gone.
    assert_eq!(registry.tool_owner("t-ghost"), None, "no tool ghost");
    assert_eq!(
        registry.provider_owner("pr-ghost"),
        None,
        "no provider ghost: a ghost provider is a model the host would still call"
    );
    assert_eq!(
        registry.hook_owner("h-ghost"),
        None,
        "no hook ghost: a ghost hook would still run on every event"
    );
    assert!(
        !registry.is_registered(&plugin("p-ghost")),
        "and the plugin itself is unregistered despite the disposer failure"
    );
    // The disposers still ran, once each, in reverse order.
    let disposed: Vec<String> = log
        .borrow()
        .iter()
        .filter(|entry| entry.starts_with("dispose "))
        .cloned()
        .collect();
    assert_eq!(
        disposed,
        vec![
            "dispose h-ghost".to_string(),
            "dispose pr-ghost".to_string(),
            "dispose t-ghost".to_string()
        ],
        "every resource disposes exactly once, in reverse, even when one fails"
    );
}

#[test]
fn name_collision_disposes_staged_and_keeps_owner() {
    let log = Rc::new(RefCell::new(Vec::new()));
    let mut registry = Registry::new();
    let staged = registry.stage(plugin("p-a"), vec![tool("shared")]).unwrap();
    registry
        .activate(staged, vec![succeeding("shared", &log)])
        .unwrap();
    let staged = registry
        .stage(plugin("p-b"), vec![tool("shared"), tool("b2")])
        .unwrap();
    let err = registry
        .activate(
            staged,
            vec![succeeding("shared", &log), succeeding("b2", &log)],
        )
        .unwrap_err();
    assert_eq!(
        err,
        RegistryError::NameCollision {
            plugin: plugin("p-b"),
            name: "shared".to_string(),
            owner: plugin("p-a"),
        }
    );
    // Both staged resources disposed in reverse; the owner is untouched.
    assert_eq!(
        *log.borrow(),
        vec![
            "activate shared",
            "activate shared",
            "activate b2",
            "dispose b2",
            "dispose shared"
        ]
    );
    assert_eq!(registry.tool_owner("shared"), Some(&plugin("p-a")));
    assert_eq!(registry.tool_owner("b2"), None);
    assert!(!registry.is_registered(&plugin("p-b")));
}

#[test]
fn manifest_shape_refused_before_any_activation() {
    let registry = Registry::new();
    // Duplicate within one manifest.
    let err = registry
        .stage(plugin("p-d"), vec![tool("same"), tool("same")])
        .unwrap_err();
    assert_eq!(
        err,
        RegistryError::DuplicateContribution {
            plugin: plugin("p-d"),
            name: "same".to_string(),
        }
    );
    // Malformed names: empty, quote, backslash, over-long. Provenance,
    // not panics.
    for bad in ["", "a\"b", "a\\b", &"x".repeat(129)] {
        let err = registry
            .stage(
                plugin("p-d"),
                vec![Contribution {
                    kind: ContributionKind::Tool,
                    name: bad.to_string(),
                    models: Vec::new(),
                }],
            )
            .unwrap_err();
        assert!(
            matches!(err, RegistryError::InvalidContribution { .. }),
            "unexpected error for {bad:?}: {err:?}"
        );
        assert!(err.to_string().contains("p-d"));
    }
    // Arity mismatch: checked before any activator runs.
    let ran = Rc::new(RefCell::new(false));
    let ran_clone = Rc::clone(&ran);
    let staged = registry.stage(plugin("p-d"), vec![tool("t1")]).unwrap();
    let mut registry = registry;
    let err = registry
        .activate(
            staged,
            vec![
                Box::new(move || {
                    *ran_clone.borrow_mut() = true;
                    Ok(Box::new(FakeHandle {
                        name: "t1".to_string(),
                        fail: false,
                        log: Rc::new(RefCell::new(Vec::new())),
                    }) as Box<dyn Disposable>)
                }) as Activator,
                Box::new(move || {
                    Ok(Box::new(FakeHandle {
                        name: "extra".to_string(),
                        fail: false,
                        log: Rc::new(RefCell::new(Vec::new())),
                    }) as Box<dyn Disposable>)
                }) as Activator,
            ],
        )
        .unwrap_err();
    assert_eq!(
        err,
        RegistryError::ArityMismatch {
            plugin: plugin("p-d"),
            expected: 1,
            given: 2,
        }
    );
    assert!(!*ran.borrow(), "no activator may run on arity mismatch");
    assert!(registry.is_empty());
}

#[test]
fn failed_activation_kills_started_children_reverse() {
    let killed = Rc::new(RefCell::new(Vec::new()));
    let mut registry = Registry::new();
    let staged = registry
        .stage(
            plugin("p-c"),
            vec![
                provider("child-1"),
                provider("child-2"),
                provider("child-3"),
            ],
        )
        .unwrap();
    let err = registry
        .activate(
            staged,
            vec![
                spawning(101, &killed),
                spawning(102, &killed),
                failing("exec missing"),
            ],
        )
        .unwrap_err();
    assert_eq!(
        err,
        RegistryError::ActivationFailed {
            plugin: plugin("p-c"),
            contribution: "child-3".to_string(),
            reason: "exec missing".to_string(),
        }
    );
    // Started children die in reverse order: none leak.
    assert_eq!(*killed.borrow(), vec![102, 101]);
    assert_eq!(registry.provider_owner("child-1"), None);
    assert_eq!(registry.provider_owner("child-2"), None);
    assert!(registry.is_empty());
}

#[test]
fn double_activation_is_refused_without_orphans() {
    let log = Rc::new(RefCell::new(Vec::new()));
    let mut registry = Registry::new();
    let staged = registry.stage(plugin("p-r"), vec![tool("t1")]).unwrap();
    registry
        .activate(staged, vec![succeeding("t1", &log)])
        .unwrap();
    // Re-activating the same id (even disjoint names) is refused: the
    // prior entry keeps its resources and rows, the staged attempt rolls
    // back, and unregister-then-register works.
    let staged = registry.stage(plugin("p-r"), vec![tool("t2")]).unwrap();
    let err = registry
        .activate(staged, vec![succeeding("t2", &log)])
        .unwrap_err();
    assert_eq!(
        err,
        RegistryError::AlreadyRegistered {
            plugin: plugin("p-r")
        }
    );
    assert!(err.to_string().contains("p-r"));
    assert_eq!(
        *log.borrow(),
        vec!["activate t1", "activate t2", "dispose t2"]
    );
    assert_eq!(registry.tool_owner("t1"), Some(&plugin("p-r")));
    assert_eq!(registry.tool_owner("t2"), None);
    registry.unregister(&plugin("p-r")).unwrap();
    let staged = registry.stage(plugin("p-r"), vec![tool("t2")]).unwrap();
    registry
        .activate(staged, vec![succeeding("t2", &log)])
        .unwrap();
    assert_eq!(registry.tool_owner("t2"), Some(&plugin("p-r")));
}

#[test]
fn provider_models_come_from_the_contribution() {
    // A provider contribution carries its static model catalog: the
    // picker and `wisp models` read it without spawning the plugin.
    // Models leave with the plugin on unregister — no ghosts.
    let log = Rc::new(RefCell::new(Vec::new()));
    let mut registry = Registry::new();
    let staged = registry
        .stage(
            plugin("p-a"),
            vec![
                Contribution {
                    kind: ContributionKind::Provider,
                    name: "fixture".to_string(),
                    models: vec!["m1".to_string(), "m2".to_string()],
                },
                provider("bare"),
            ],
        )
        .unwrap();
    registry
        .activate(
            staged,
            vec![succeeding("fixture", &log), succeeding("bare", &log)],
        )
        .unwrap();
    assert_eq!(registry.provider_models("fixture"), vec!["m1", "m2"]);
    assert!(
        registry.provider_models("bare").is_empty(),
        "no declared models is an empty catalog, never an error"
    );
    assert!(
        registry.provider_models("nope").is_empty(),
        "an unknown provider has no models"
    );
    registry.unregister(&plugin("p-a")).unwrap();
    assert!(
        registry.provider_models("fixture").is_empty(),
        "unregister drops the models with the plugin"
    );
}
