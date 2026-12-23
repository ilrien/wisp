//! Catalog conformance: an MCP server's tools enter Wisp's tool
//! catalog through the public mapping (`contribution` /
//! `descriptor`), and every dispatch passes the approval gate
//! before `execute` runs. Drives the real `fixture-mcp` stdio
//! server; no sleeps, only client deadlines.

use std::path::PathBuf;
use std::time::{Duration, SystemTime};

use corelib::ids::PluginId;
use mcps::{contribution, descriptor, mapped_name, McpClient, McpConfig, McpError, McpTool};
use pluginapi::approval::{
    ApprovalDecision, ApprovalError, ApprovalGate, ApprovalPolicy, PolicyRule, ToolCatalog,
};
use pluginapi::registry::{Activator, Disposable, Registry};
use provider::JVal;

fn sibling_bin(name: &str) -> PathBuf {
    let exe = std::env::current_exe().expect("test executable path");
    let bin = exe
        .parent()
        .expect("deps dir")
        .parent()
        .expect("profile dir")
        .join(name);
    assert!(bin.is_file(), "sibling binary built: {}", bin.display());
    bin
}

fn quick() -> McpConfig {
    McpConfig {
        handshake_deadline: Duration::from_secs(5),
        op_deadline: Duration::from_secs(5),
    }
}

fn spawn_fixture(mode: &str, receipt: Option<&std::path::Path>) -> McpClient {
    let bin = sibling_bin("fixture-mcp");
    let bin_str = bin.to_str().expect("utf8 fixture path");
    let receipt_str;
    let args: Vec<&str> = match receipt {
        Some(path) => {
            receipt_str = path.to_str().expect("utf8 receipt path").to_string();
            vec![mode, "--receipt", &receipt_str]
        }
        None => vec![mode],
    };
    McpClient::spawn_stdio("fx", bin_str, &args, quick()).expect("fixture spawns")
}

fn temp_receipt(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    std::env::temp_dir().join(format!("wisp-mcp-{tag}-{}-{nanos}", std::process::id()))
}

fn receipt_lines(path: &std::path::Path) -> Vec<String> {
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .map(str::to_string)
        .collect()
}

#[derive(Debug)]
struct NullDisposable;
impl Disposable for NullDisposable {
    fn describe(&self) -> String {
        "null".to_string()
    }
    fn dispose(self: Box<Self>) -> Result<(), String> {
        Ok(())
    }
}

/// Negotiates with the `good` fixture, lists its tools, and builds
/// the full Wisp stack: staged contributions, activated registry,
/// catalog from every descriptor.
fn catalog_stack(receipt: Option<&std::path::Path>) -> (McpClient, Vec<McpTool>, ToolCatalog) {
    let mut client = spawn_fixture("good", receipt);
    client.negotiate().expect("handshake");
    let tools = client.list_tools().expect("list");

    let mut registry = Registry::new();
    let staged = registry
        .stage(
            PluginId::new("p-mcp").unwrap(),
            tools.iter().map(|tool| contribution("fx", tool)).collect(),
        )
        .expect("stage every listed tool");
    let activators = tools
        .iter()
        .map(|_| {
            Box::new(|| Ok(Box::new(NullDisposable) as Box<dyn Disposable>))
                as Box<dyn FnOnce() -> Result<Box<dyn Disposable>, String>>
        })
        .collect();
    registry.activate(staged, activators).expect("activate");
    let catalog = ToolCatalog::build(
        &registry,
        tools.iter().map(|tool| descriptor("fx", tool)).collect(),
    )
    .expect("catalog builds");
    (client, tools, catalog)
}

#[test]
fn all_listed_tools_enter_catalog_under_mapped_names() {
    let (client, tools, catalog) = catalog_stack(None);

    let mut bare: Vec<&str> = tools.iter().map(|tool| tool.name.as_str()).collect();
    bare.sort_unstable();
    assert_eq!(
        bare,
        vec!["echo", "fail", "slow"],
        "fixture surface: {bare:?}"
    );

    let mut names: Vec<&String> = catalog.iter().map(|(name, _)| name).collect();
    names.sort_unstable();
    let names: Vec<&str> = names.iter().map(|name| name.as_str()).collect();
    assert_eq!(
        names,
        vec!["mcp/fx/echo", "mcp/fx/fail", "mcp/fx/slow"],
        "catalog holds exactly the mapped server tools"
    );
    for tool in &tools {
        assert_eq!(
            mapped_name("fx", &tool.name),
            format!("mcp/fx/{}", tool.name)
        );
        assert!(
            catalog.get(&mapped_name("fx", &tool.name)).is_some(),
            "mapped name resolves: {}",
            tool.name
        );
    }
    client.shutdown();
}

#[test]
fn allowed_tool_round_trips_through_gate_and_executor() {
    let (mut client, _, catalog) = catalog_stack(None);
    let policy = ApprovalPolicy::new(PolicyRule::Allow);
    let mut gate = ApprovalGate::headless(catalog, policy);

    // The catalog descriptor carries the server schema: a missing
    // required `text` arg is rejected before dispatch.
    assert!(
        matches!(
            gate.check("mcp/fx/echo", b"{}"),
            Err(ApprovalError::SchemaRejected { .. })
        ),
        "schema travels with the descriptor"
    );
    gate.check("mcp/fx/echo", b"{\"text\":\"hi\"}")
        .expect("allow grants");
    let out = client
        .execute("mcp/fx/echo", "{\"text\":\"hi\"}")
        .expect("execute reaches the server");
    assert_eq!(out, b"hi", "server echo returns through the mapped name");

    // Server-side failure surfaces as Server, still through the gate.
    gate.check("mcp/fx/fail", b"{}").expect("allow grants");
    let error = client.execute("mcp/fx/fail", "{}").unwrap_err();
    assert!(
        matches!(error, McpError::Server { code: -32000, .. }),
        "fixture boom surfaces: {error}"
    );
    client.shutdown();
}

#[test]
fn refusals_never_contact_the_server() {
    let receipt = temp_receipt("catalog-refuse");
    let (client, _, catalog) = catalog_stack(Some(&receipt));
    let mut gate = ApprovalGate::headless(catalog, ApprovalPolicy::new(PolicyRule::Allow));

    // Deny refuses ...
    gate.set_default(PolicyRule::Deny);
    assert!(
        matches!(
            gate.check("mcp/fx/echo", b"{\"text\":\"hi\"}"),
            Err(ApprovalError::Denied {
                decision: ApprovalDecision::DeniedByPolicy,
                ..
            })
        ),
        "deny rule refuses by policy"
    );

    // ... Ask with no approver to consult refuses headless ...
    gate.set_default(PolicyRule::Ask);
    assert!(
        matches!(
            gate.check("mcp/fx/echo", b"{\"text\":\"hi\"}"),
            Err(ApprovalError::Denied {
                decision: ApprovalDecision::DeniedHeadless,
                ..
            })
        ),
        "ask with no approver refuses headless"
    );

    // ... and unknown mapped names refuse at the gate.
    gate.set_default(PolicyRule::Allow);
    assert!(
        matches!(
            gate.check("mcp/fx/nope", b"{}"),
            Err(ApprovalError::UnknownTool { .. })
        ),
        "names outside the catalog never dispatch"
    );

    let lines = receipt_lines(&receipt);
    assert!(
        lines.iter().all(|line| !line.starts_with("call ")),
        "refused tools never reached the server: {lines:?}"
    );
    std::fs::remove_file(&receipt).ok();
    client.shutdown();
}

#[test]
fn empty_tool_description_falls_back_to_deterministic_blurb() {
    // The MCP spec does not require a tool description, so an empty
    // string is legal at the protocol layer. The catalog validator
    // refuses an empty description, so `descriptor()` must synthesize
    // a deterministic fallback keyed by the mapped tool name —
    // otherwise a single server that omits descriptions fails the
    // whole catalog build and the session cannot open any of its
    // tools.
    let empty_schema = JVal::Obj(vec![]);
    let tool = McpTool {
        name: "no_desc".to_string(),
        description: String::new(),
        schema: empty_schema.clone(),
    };
    let built = descriptor("missing", &tool);
    assert_eq!(
        built.description, "MCP tool missing/no_desc",
        "fallback blurb is deterministic and identifies the tool"
    );

    let occupied = McpTool {
        name: "no_desc".to_string(),
        description: "real blurb".to_string(),
        schema: empty_schema,
    };
    let with_blurb = descriptor("missing", &occupied);
    assert_eq!(
        with_blurb.description, "real blurb",
        "non-empty descriptions pass through unchanged"
    );
}

#[test]
fn empty_description_descriptor_still_builds_a_catalog() {
    // End-to-end: an MCP server that omits every tool description
    // must still produce a buildable catalog so the session opens.
    let tool = McpTool {
        name: "silenced".to_string(),
        description: String::new(),
        schema: JVal::Obj(vec![]),
    };
    let mut registry = Registry::new();
    let id = PluginId::new("mcp").expect("static plugin id");
    let staged = registry
        .stage(id, vec![contribution("silent", &tool)])
        .expect("stage");
    let activator: Activator = Box::new(|| Ok(Box::new(NullDisposable) as Box<dyn Disposable>));
    registry
        .activate(staged, vec![activator])
        .expect("activate");
    let catalog = ToolCatalog::build(&registry, vec![descriptor("silent", &tool)])
        .expect("catalog builds despite empty tool descriptions");
    assert_eq!(catalog.len(), 1, "the one mapped tool is cataloged");
}
