//! EVE-45 gate: declarative UI contributions. Invalid, excessive,
//! and orphaned contributions are refused safely; disposal runs in
//! reverse commit order; every surface mode projects explicitly.

use std::collections::BTreeSet;

use corelib::ids::PluginId;
use frontend::contrib::{
    ModeView, UiKind, UiRegistry, UiSpec, UiUpdate, MAX_ITEMS_PER_PLUGIN, MAX_SPEC_BYTES,
    UI_SCHEMA_VERSION,
};
use frontend::{FrontendKind, HostError};

fn plugin(id: &str) -> PluginId {
    PluginId::new(id).expect("fixture id")
}

fn registered(ids: &[&str]) -> BTreeSet<PluginId> {
    ids.iter().map(|id| plugin(id)).collect()
}

fn registry_with(ids: &[&str]) -> UiRegistry<'static> {
    let set = registered(ids);
    UiRegistry::new(move |id| set.contains(id))
}

fn spec(title: &str, body: &str) -> UiSpec {
    UiSpec {
        title: title.to_string(),
        body: body.as_bytes().to_vec(),
    }
}

#[test]
fn wire_tags_pinned() {
    assert_eq!(UiKind::Panel.wire_tag(), "panel");
    assert_eq!(UiKind::StatusItem.wire_tag(), "status-item");
    assert_eq!(UiKind::PromptWidget.wire_tag(), "prompt-widget");
    assert_eq!(UiKind::parse("panel"), Ok(UiKind::Panel));
    assert_eq!(UiKind::parse("status-item"), Ok(UiKind::StatusItem));
    assert_eq!(UiKind::parse("prompt-widget"), Ok(UiKind::PromptWidget));
    assert!(matches!(
        UiKind::parse("dialog"),
        Err(frontend::contrib::UiError::UnknownKind(_))
    ));
    assert_eq!(UI_SCHEMA_VERSION, 1);
}

#[test]
fn invalid_names_rejected() {
    let mut registry = registry_with(&["plug"]);
    let id = plugin("plug");
    for bad in ["", "quote\"q", "back\\slash", &"n".repeat(129)] {
        let err = registry
            .register(id.clone(), bad, UiKind::Panel, spec("T", "b"))
            .unwrap_err();
        assert!(
            matches!(err, frontend::contrib::UiError::InvalidName { .. }),
            "name {bad:?} refused: {err:?}"
        );
    }
    assert!(registry.is_empty());
    // Spaces are printable ASCII: accepted, matching the registry
    // protocol discipline exactly.
    registry
        .register(id.clone(), "has space", UiKind::Panel, spec("T", "b"))
        .expect("spaces are valid");
    registry.remove(&id, "has space").expect("cleanup");
    assert!(registry.is_empty());
}

#[test]
fn invalid_specs_rejected() {
    let mut registry = registry_with(&["plug"]);
    let id = plugin("plug");
    // Empty title.
    let err = registry
        .register(id.clone(), "a", UiKind::Panel, spec("", "b"))
        .unwrap_err();
    assert!(
        matches!(err, frontend::contrib::UiError::InvalidSpec { .. }),
        "empty title refused: {err:?}"
    );
    // Overlong title.
    let err = registry
        .register(id.clone(), "a", UiKind::Panel, spec(&"t".repeat(65), "b"))
        .unwrap_err();
    assert!(matches!(
        err,
        frontend::contrib::UiError::InvalidSpec { .. }
    ));
    // Control chars in title.
    let err = registry
        .register(id.clone(), "a", UiKind::Panel, spec("ta\tb", "b"))
        .unwrap_err();
    assert!(matches!(
        err,
        frontend::contrib::UiError::InvalidSpec { .. }
    ));
    // Oversized body.
    let big = UiSpec {
        title: "T".to_string(),
        body: vec![b'x'; MAX_SPEC_BYTES + 1],
    };
    let err = registry
        .register(id.clone(), "a", UiKind::Panel, big)
        .unwrap_err();
    assert!(
        matches!(err, frontend::contrib::UiError::QuotaExceeded { .. }),
        "oversized body refused: {err:?}"
    );
    assert!(registry.is_empty());
}

#[test]
fn unknown_plugin_cannot_contribute() {
    let mut registry = registry_with(&["real"]);
    let err = registry
        .register(plugin("ghost"), "panel", UiKind::Panel, spec("T", "b"))
        .unwrap_err();
    assert!(
        matches!(err, frontend::contrib::UiError::UnknownPlugin { .. }),
        "orphaned plugin refused: {err:?}"
    );
    assert!(registry.is_empty());
}

#[test]
fn duplicate_and_per_plugin_quota() {
    let mut registry = registry_with(&["plug"]);
    let id = plugin("plug");
    registry
        .register(id.clone(), "panel", UiKind::Panel, spec("T", "b"))
        .expect("first commits");
    let err = registry
        .register(id.clone(), "panel", UiKind::Panel, spec("T", "b"))
        .unwrap_err();
    assert!(
        matches!(
            err,
            frontend::contrib::UiError::DuplicateContribution { .. }
        ),
        "repeat refused: {err:?}"
    );
    for n in 1..MAX_ITEMS_PER_PLUGIN {
        registry
            .register(
                id.clone(),
                &format!("item-{n}"),
                UiKind::StatusItem,
                spec("S", "v"),
            )
            .expect("within quota");
    }
    let err = registry
        .register(
            id.clone(),
            "one-too-many",
            UiKind::StatusItem,
            spec("S", "v"),
        )
        .unwrap_err();
    assert!(
        matches!(err, frontend::contrib::UiError::QuotaExceeded { .. }),
        "per-plugin cap holds: {err:?}"
    );
    assert_eq!(registry.len(), MAX_ITEMS_PER_PLUGIN);
}

/// The host-wide cap holds, and a refused registration changes nothing.
///
/// `MAX_CONTRIBUTIONS` is the only bound that protects the *host* rather
/// than one plugin, and it had no fixture at all — the per-plugin cap was
/// covered, the aggregate one was not. The opening claim of
/// `ui-contrib-v0.md` is that the host "enforces per-plugin item/byte
/// budgets **before display**"; a host that let 200 plugins each
/// contribute 16 items would pass every existing fixture and still blow
/// the budget the host is supposed to own.
///
/// The "committed set never changes on a refused call" half is asserted
/// here too, for the aggregate path: the refused entry is absent, the
/// count is exactly at the cap, and everything already committed still
/// projects.
#[test]
fn the_host_wide_contribution_cap_holds_and_changes_nothing_on_refusal() {
    use frontend::contrib::MAX_CONTRIBUTIONS;
    // Enough plugins that the per-plugin cap is never the binding one:
    // 9 x 15 = 135 > 128, so the host cap trips partway through.
    let owners: Vec<PluginId> = (0..9).map(|n| plugin(&format!("plug-{n}"))).collect();
    let names: Vec<&str> = owners.iter().map(|id| id.as_str()).collect();
    let mut registry = registry_with(&names);

    let mut registered = 0usize;
    for (index, owner) in owners.iter().enumerate() {
        for item in 0..15 {
            let name = format!("item-{index}-{item}");
            match registry.register(owner.clone(), &name, UiKind::StatusItem, spec("S", "v")) {
                Ok(()) => registered += 1,
                Err(error) => {
                    // It must be the host cap, not a per-plugin one.
                    assert!(
                        matches!(error, frontend::contrib::UiError::QuotaExceeded { limit, .. }
                            if limit == MAX_CONTRIBUTIONS),
                        "the host-wide cap is what refuses: {error:?}"
                    );
                    assert_eq!(
                        registered, MAX_CONTRIBUTIONS,
                        "registration stops exactly at the cap"
                    );
                    assert!(
                        !match registry.render(frontend::FrontendKind::Rpc) {
                            ModeView::Rows(rows) => {
                                rows.iter().any(|row| row.name == name)
                            }
                            other => panic!("unexpected projection: {other:?}"),
                        },
                        "the refused contribution is not committed"
                    );
                    assert_eq!(
                        registry.len(),
                        MAX_CONTRIBUTIONS,
                        "and the committed set is unchanged"
                    );
                    // What was already committed is still projectable: the
                    // host is not left holding a half-applied batch.
                    match registry.render(frontend::FrontendKind::Rpc) {
                        ModeView::Rows(rows) => assert_eq!(
                            rows.len(),
                            MAX_CONTRIBUTIONS,
                            "every committed contribution still projects"
                        ),
                        other => panic!("unexpected projection: {other:?}"),
                    }
                    // An update to an already-committed entry still works, so
                    // the refusal did not poison the rest of the registry.
                    let kept = "item-0-0";
                    registry
                        .update(&owners[0], kept, UiUpdate::SetBadge("v2".to_string()))
                        .expect("committed contributions stay live");
                    return;
                }
            }
        }
    }
    panic!("the host-wide cap never tripped after {registered} registrations");
}

#[test]
fn orphaned_updates_refused_and_state_kept() {
    let mut registry = registry_with(&["plug"]);
    let id = plugin("plug");
    // Update for a never-registered pair.
    let err = registry
        .update(&id, "ghost", UiUpdate::SetBody(b"x".to_vec()))
        .unwrap_err();
    assert!(
        matches!(err, frontend::contrib::UiError::UnknownContribution { .. }),
        "orphaned update refused: {err:?}"
    );
    // Unknown pair removal.
    let err = registry.remove(&id, "ghost").unwrap_err();
    assert!(matches!(
        err,
        frontend::contrib::UiError::UnknownContribution { .. }
    ));
    // Committed content survives a refused oversized update.
    registry
        .register(id.clone(), "panel", UiKind::Panel, spec("T", "old"))
        .expect("commits");
    let big = UiUpdate::SetBody(vec![b'x'; MAX_SPEC_BYTES + 1]);
    let err = registry.update(&id, "panel", big).unwrap_err();
    assert!(matches!(
        err,
        frontend::contrib::UiError::QuotaExceeded { .. }
    ));
    let ModeView::Rows(rows) = registry.render(FrontendKind::Rpc) else {
        panic!("RPC projection renders rows");
    };
    assert_eq!(rows[0].body, b"old");
}

#[test]
fn mistyped_updates_refused() {
    let mut registry = registry_with(&["plug"]);
    let id = plugin("plug");
    registry
        .register(id.clone(), "badge", UiKind::StatusItem, spec("S", "v"))
        .expect("commits");
    registry
        .register(id.clone(), "panel", UiKind::Panel, spec("T", "b"))
        .expect("commits");
    // Badges are status-item-only.
    let err = registry
        .update(&id, "panel", UiUpdate::SetBadge("x".to_string()))
        .unwrap_err();
    assert!(
        matches!(err, frontend::contrib::UiError::MistypedUpdate { .. }),
        "badge on panel refused: {err:?}"
    );
    // Titles are panel/widget-only.
    let err = registry
        .update(&id, "badge", UiUpdate::SetTitle("x".to_string()))
        .unwrap_err();
    assert!(matches!(
        err,
        frontend::contrib::UiError::MistypedUpdate { .. }
    ));
    // Well-typed updates apply.
    registry
        .update(&id, "badge", UiUpdate::SetBadge("new".to_string()))
        .expect("badge applies");
    registry
        .update(&id, "panel", UiUpdate::SetTitle("new".to_string()))
        .expect("title applies");
    registry
        .update(&id, "panel", UiUpdate::SetBody(b"nb".to_vec()))
        .expect("body applies");
    let ModeView::Rows(rows) = registry.render(FrontendKind::Rpc) else {
        panic!("RPC projection renders rows");
    };
    assert_eq!(rows[0].title, "new");
    assert_eq!(rows[1].title, "new");
    assert_eq!(rows[1].body, b"nb");
}

#[test]
fn disposal_runs_in_reverse_commit_order() {
    let mut registry = registry_with(&["plug"]);
    let id = plugin("plug");
    for name in ["first", "second", "third"] {
        registry
            .register(id.clone(), name, UiKind::Panel, spec(name, "b"))
            .expect("commits");
    }
    let notices = registry.unregister_plugin(&id);
    let order: Vec<&str> = notices.iter().map(|n| n.name.as_str()).collect();
    assert_eq!(order, ["third", "second", "first"]);
    assert!(registry.is_empty());
    // Unknown plugins dispose nothing and report nothing.
    assert!(registry.unregister_plugin(&plugin("ghost")).is_empty());
    // A re-registered plugin starts a fresh commit order.
    registry
        .register(id.clone(), "again", UiKind::Panel, spec("A", "b"))
        .expect("recommits");
    assert_eq!(registry.len(), 1);
}

#[test]
fn cross_plugin_names_never_collide() {
    let mut registry = registry_with(&["aaa", "bbb"]);
    registry
        .register(plugin("aaa"), "status", UiKind::StatusItem, spec("A", "1"))
        .expect("aaa commits");
    registry
        .register(plugin("bbb"), "status", UiKind::StatusItem, spec("B", "2"))
        .expect("bbb commits");
    let ModeView::Rows(rows) = registry.render(FrontendKind::Rpc) else {
        panic!("RPC projection renders rows");
    };
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].owner, plugin("aaa"));
    assert_eq!(rows[1].owner, plugin("bbb"));
    // Unregistering one owner leaves the other intact.
    let notices = registry.unregister_plugin(&plugin("aaa"));
    assert_eq!(notices.len(), 1);
    let ModeView::Rows(rows) = registry.render(FrontendKind::Rpc) else {
        panic!("RPC projection renders rows");
    };
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].owner, plugin("bbb"));
}

#[test]
fn mode_behavior() {
    let mut registry = registry_with(&["plug"]);
    let id = plugin("plug");
    registry
        .register(
            id.clone(),
            "panel",
            UiKind::Panel,
            spec("Diag", "line1\nline2"),
        )
        .expect("commits");
    registry
        .register(
            id.clone(),
            "ask",
            UiKind::PromptWidget,
            spec("Approve?", "yes/no"),
        )
        .expect("commits");
    // RPC/web projection: rows in commit order with owner, kind tags, schema version.
    let projection = registry.render(FrontendKind::Rpc);
    assert_eq!(projection.version(), UI_SCHEMA_VERSION);
    let ModeView::Rows(rows) = projection else {
        panic!("RPC projection renders rows");
    };
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].kind, "panel");
    assert_eq!(rows[0].title, "Diag");
    assert_eq!(rows[1].kind, "prompt-widget");
    // RPC: same rows (dialogs are the RPC peer's rendering of the
    // `prompt-widget` tag), same version.
    let rpc = registry.render(FrontendKind::Rpc);
    assert_eq!(rpc.version(), UI_SCHEMA_VERSION);
    let ModeView::Rows(rpc_rows) = rpc else {
        panic!("RPC renders rows");
    };
    assert_eq!(rpc_rows, rows);
    // Headless: explicit absence, never an empty row list.
    let headless = registry.render(FrontendKind::Headless);
    assert_eq!(headless.version(), UI_SCHEMA_VERSION);
    assert_eq!(headless, ModeView::Null);
    assert!(
        !matches!(headless, ModeView::Rows(_)),
        "headless absence is explicit"
    );
    // Frozen TUI compatibility tag: rows, byte-identical to the RPC
    // projection. `Tui` shares the `Rpc` arm in `Registry::render`, so
    // without this test a future edit could change the v2 projection
    // while all active consumers stay green. Equality pins the full
    // compatibility shape, not just the row count.
    let tui = registry.render(FrontendKind::Tui);
    assert_eq!(tui.version(), UI_SCHEMA_VERSION);
    let ModeView::Rows(tui_rows) = tui else {
        panic!("the frozen TUI kind renders rows, not absence");
    };
    assert_eq!(
        tui_rows, rows,
        "the TUI compatibility projection matches the RPC projection"
    );
    // And the frozen distinction remains exact: absence is reserved for
    // headless, not for every kind other than RPC.
    assert_eq!(
        [FrontendKind::Rpc, FrontendKind::Tui]
            .iter()
            .all(|k| matches!(registry.render(*k), ModeView::Rows(_))),
        true,
        "rows for the RPC and TUI compatibility kinds"
    );
    assert_eq!(
        registry.render(FrontendKind::Headless),
        ModeView::Null,
        "absence stays reserved for headless"
    );
}

#[test]
fn host_error_vocabulary_untouched() {
    // The contribution layer adds no silent successes to the host
    // contract: unknown kinds stay refused, grants still gate reads.
    assert!(matches!(
        FrontendKind::parse("hologram"),
        Err(HostError::UnknownKind(_))
    ));
}

/// Registration bounds, measured at both ends off the exported limits.
///
/// The identity section says a contribution `name` follows the protocol
/// method discipline ("1–128 bytes") and a spec `title` is "1–64
/// chars". The existing fixtures cross both with hand-typed literals —
/// `"n".repeat(129)` and `"t".repeat(65)` — and never submit an
/// **at-cap** value, so nothing asserts the accepted side of either. A cap
/// quietly lowered to 120 or 32 satisfies every literal in the file.
///
/// The two budgets are also deliberately different, and only one of them
/// is a byte count. `valid_title` counts `chars()`, so a title of 64
/// multi-byte characters is legal even though it is 128 bytes — the
/// opposite of the host-log note cap, which counts bytes because its
/// output is sanitised to ASCII. Nothing measured that distinction, so
/// "chars" in the doc could have been "bytes" in the code without anyone
/// noticing.
///
/// Every at-cap case is also *committed* and looked up, not merely
/// unrejected: a bound that accepts but drops is a different bug, and
/// `is_empty` is the only thing the name fixture could see.
#[test]
fn registration_bounds_are_inclusive_and_follow_the_exported_limits() {
    use corelib::ids::MAX_ID_LEN;
    use frontend::contrib::MAX_TITLE_CHARS;
    // The numbers the identity section states.
    assert_eq!(
        MAX_ID_LEN, 128,
        "the protocol method discipline: 1-128 bytes"
    );
    assert_eq!(
        MAX_TITLE_CHARS, 64,
        "docs/design/ui-contrib-v0.md: title `1-64 chars`"
    );

    let mut registry = registry_with(&["plug"]);
    let id = plugin("plug");

    // --- name: 128 bytes in, 129 refused ---------------------------
    let at_cap = "n".repeat(MAX_ID_LEN);
    registry
        .register(id.clone(), &at_cap, UiKind::Panel, spec("T", "b"))
        .expect("a name of exactly MAX_ID_LEN bytes is legal");
    assert_eq!(
        registry.len(),
        1,
        "and it is committed: a name the host cannot look up is not usable"
    );
    let over = "n".repeat(MAX_ID_LEN + 1);
    let err = registry
        .register(id.clone(), &over, UiKind::Panel, spec("T", "b"))
        .expect_err("one byte over the name bound is refused");
    assert!(
        matches!(err, frontend::contrib::UiError::InvalidName { .. }),
        "and it is a name refusal, not a spec or quota one: {err:?}"
    );
    assert_eq!(registry.len(), 1, "the refused name changed nothing");

    // --- title: 64 *characters* in, 65 refused ----------------------
    // Two-byte characters on purpose: this title is 128 bytes and legal,
    // which is the whole difference between "chars" and "bytes".
    let wide = "\u{e9}".repeat(MAX_TITLE_CHARS);
    assert_eq!(wide.chars().count(), MAX_TITLE_CHARS);
    assert_eq!(
        wide.len(),
        MAX_ID_LEN,
        "the fixture premise: as bytes this title is twice the char budget"
    );
    registry
        .register(
            id.clone(),
            "wide-title",
            UiKind::StatusItem,
            spec(&wide, "b"),
        )
        .expect("the title budget counts characters, not bytes");
    let err = registry
        .register(
            id.clone(),
            "long-title",
            UiKind::StatusItem,
            spec(&"\u{e9}".repeat(MAX_TITLE_CHARS + 1), "b"),
        )
        .expect_err("one character over the title bound is refused");
    assert!(
        matches!(&err, frontend::contrib::UiError::InvalidSpec { rule, .. }
            if rule.contains("title")),
        "and the refusal names the title rule: {err:?}"
    );
    // A title that is legal by characters but far over the *byte* budget
    // of anything else in the host is still legal here, so the two rules
    // cannot be silently unified later.
    assert_eq!(registry.len(), 2, "one more contribution committed");

    // --- body: MAX_SPEC_BYTES in, one byte over refused ------------
    let body = UiSpec {
        title: "T".to_string(),
        body: vec![b'x'; MAX_SPEC_BYTES],
    };
    registry
        .register(id.clone(), "at-body-cap", UiKind::PromptWidget, body)
        .expect("a body of exactly MAX_SPEC_BYTES is legal");
    let err = registry
        .register(
            id.clone(),
            "over-body-cap",
            UiKind::PromptWidget,
            UiSpec {
                title: "T".to_string(),
                body: vec![b'x'; MAX_SPEC_BYTES + 1],
            },
        )
        .expect_err("one byte over MAX_SPEC_BYTES is refused");
    assert!(
        matches!(err, frontend::contrib::UiError::QuotaExceeded { limit, .. }
            if limit == MAX_SPEC_BYTES),
        "and the refusal carries the limit it hit: {err:?}"
    );
    assert_eq!(registry.len(), 3, "the refused body changed nothing");

    // The per-plugin item cap is the other number in this area; it is
    // already asserted at its boundary elsewhere in this file, so this
    // fixture stops at the three bounds above.
    assert_eq!(
        registry.remove(&id, &at_cap).is_ok(),
        true,
        "the at-cap name is removable, so it really was committed"
    );
}

/// Headless is explicit absence — and it stays that way when there is
/// nothing to be absent about.
///
/// `mode_behavior` renders headless from a registry holding two
/// contributions, which is the case where `Null` and an empty row list
/// are obviously different. The empty registry is the case the doc names
/// — "not an empty row list that could be mistaken for 'no
/// contributions'" — and nothing covered it: a projection that returned
/// `Rows(vec![])` for an empty headless view would pass the existing
/// fixture untouched, and that is precisely the silent skip the
/// projection exists to prevent.
///
/// The asymmetry is asserted rather than hidden. Headless projects
/// absence unconditionally, so an empty registry still yields `Null`;
/// RPC projects rows, and with nothing committed that is honestly an
/// empty row list. A caller that treats an empty list as success is
/// misreading RPC, not being misled by headless — and the version is
/// reported either way, so no caller sees an unversioned view.
#[test]
fn headless_absence_survives_an_empty_registry() {
    let empty = registry_with(&[]);
    // Nothing is committed, so both modes have the same input.
    assert!(empty.is_empty(), "the fixture really is empty");

    let headless = empty.render(FrontendKind::Headless);
    assert_eq!(
        headless,
        ModeView::Null,
        "an empty registry still projects explicit absence, never an empty \\
         row list a caller could read as success"
    );
    assert_eq!(
        headless.version(),
        UI_SCHEMA_VERSION,
        "absence is versioned like rows are"
    );

    let rpc = empty.render(FrontendKind::Rpc);
    assert_eq!(
        rpc,
        ModeView::Rows(Vec::new()),
        "and RPC honestly projects the empty row list it was given"
    );
    assert_eq!(rpc.version(), UI_SCHEMA_VERSION);

    // The contrast that makes the first assertion mean something: with a
    // contribution committed, the two modes still differ, and neither
    // one is an empty row list in headless.
    let mut registry = registry_with(&["plug"]);
    let id = plugin("plug");
    registry
        .register(id, "only", UiKind::Panel, spec("T", "b"))
        .expect("registers");
    assert_eq!(registry.render(FrontendKind::Headless), ModeView::Null);
    let ModeView::Rows(rows) = registry.render(FrontendKind::Rpc) else {
        panic!("RPC always projects rows");
    };
    assert_eq!(rows.len(), 1, "RPC shows what headless says is absent");
}
