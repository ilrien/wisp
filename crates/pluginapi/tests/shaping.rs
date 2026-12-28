//! Tool result shaping declarations: defaults are existing behavior,
//! bounds hold at their edges, and a malformed shaping declaration
//! refuses the whole catalog. Pure decision logic over caller-held
//! descriptors; no processes.
use pluginapi::approval::{
    validate_shaping, CatalogError, ModelOutputShape, OffloadContent, OffloadFallback, ToolCatalog,
    ToolDescriptor, ToolShaping, DEFAULT_OFFLOAD_MAX_BYTES, MAX_MODEL_OUTPUT_FIELDS,
    MAX_OFFLOAD_RESULT_BYTES,
};
use pluginapi::registry::{Activator, Contribution, ContributionKind, Disposable, Registry};

fn plain(name: &str) -> ToolDescriptor {
    ToolDescriptor {
        name: name.to_string(),
        description: "does things".to_string(),
        params: Default::default(),
        shaping: ToolShaping::default(),
    }
}

#[test]
fn defaults_are_the_existing_behavior() {
    let shaping = ToolShaping::default();
    assert!(validate_shaping(&shaping).is_ok());
    assert!(!shaping.ends_turn);
    assert!(!shaping.deferred);
    assert!(shaping.offload.is_none());
    assert!(matches!(shaping.model_output, ModelOutputShape::Full));
}

#[test]
fn offload_defaults_match_eves_default_threshold() {
    let offload = OffloadContent::default();
    assert_eq!(offload.max_bytes, DEFAULT_OFFLOAD_MAX_BYTES);
    assert_eq!(offload.fallback, OffloadFallback::Inline);
    assert!(validate_shaping(&ToolShaping {
        offload: Some(offload),
        ..ToolShaping::default()
    })
    .is_ok());
}

#[test]
fn json_fields_bounds_hold_at_their_edges() {
    let fields: Vec<String> = (0..MAX_MODEL_OUTPUT_FIELDS)
        .map(|i| format!("field{i}"))
        .collect();
    let shaping = ToolShaping {
        model_output: ModelOutputShape::JsonFields(fields.clone()),
        ..ToolShaping::default()
    };
    assert!(validate_shaping(&shaping).is_ok(), "32 fields is the bound");

    let empty = ToolShaping {
        model_output: ModelOutputShape::JsonFields(Vec::new()),
        ..ToolShaping::default()
    };
    assert!(validate_shaping(&empty).is_err(), "no fields");

    let over: Vec<String> = (0..MAX_MODEL_OUTPUT_FIELDS + 1)
        .map(|i| format!("field{i}"))
        .collect();
    let too_many = ToolShaping {
        model_output: ModelOutputShape::JsonFields(over),
        ..ToolShaping::default()
    };
    assert!(validate_shaping(&too_many).is_err(), "over the field count");

    let empty_name = ToolShaping {
        model_output: ModelOutputShape::JsonFields(vec![String::new()]),
        ..ToolShaping::default()
    };
    assert!(validate_shaping(&empty_name).is_err(), "empty field name");

    let long: String = "f".repeat(129);
    let overlong = ToolShaping {
        model_output: ModelOutputShape::JsonFields(vec![long]),
        ..ToolShaping::default()
    };
    assert!(validate_shaping(&overlong).is_err(), "overlong field name");

    let control = ToolShaping {
        model_output: ModelOutputShape::JsonFields(vec!["ba\x07d".to_string()]),
        ..ToolShaping::default()
    };
    assert!(validate_shaping(&control).is_err(), "control character");

    let dup = ToolShaping {
        model_output: ModelOutputShape::JsonFields(vec!["same".to_string(), "same".to_string()]),
        ..ToolShaping::default()
    };
    assert!(validate_shaping(&dup).is_err(), "duplicate field");
}

#[test]
fn offload_max_bytes_bounds_hold() {
    let zero = ToolShaping {
        offload: Some(OffloadContent {
            max_bytes: 0,
            fallback: OffloadFallback::Inline,
        }),
        ..ToolShaping::default()
    };
    assert!(validate_shaping(&zero).is_err(), "zero maxBytes");

    let at = ToolShaping {
        offload: Some(OffloadContent {
            max_bytes: MAX_OFFLOAD_RESULT_BYTES,
            fallback: OffloadFallback::Summary,
        }),
        ..ToolShaping::default()
    };
    assert!(validate_shaping(&at).is_ok(), "10 MiB is the bound");

    let over = ToolShaping {
        offload: Some(OffloadContent {
            max_bytes: MAX_OFFLOAD_RESULT_BYTES + 1,
            fallback: OffloadFallback::Inline,
        }),
        ..ToolShaping::default()
    };
    assert!(validate_shaping(&over).is_err(), "over the ceiling");
}

#[test]
fn a_malformed_shaping_declaration_refuses_the_catalog() {
    let mut registry = Registry::new();
    let id = corelib::ids::PluginId::new("owner").expect("plugin id");
    let staged = registry
        .stage(
            id,
            vec![Contribution {
                models: Vec::new(),
                kind: ContributionKind::Tool,
                name: "tool/bad".to_string(),
            }],
        )
        .expect("stages");
    registry
        .activate(
            staged,
            vec![Box::new(|| Ok(Box::new(NullHandle) as Box<dyn Disposable>)) as Activator],
        )
        .expect("activates");
    let bad = ToolDescriptor {
        name: "tool/bad".to_string(),
        description: "bad shaping".to_string(),
        params: Default::default(),
        shaping: ToolShaping {
            model_output: ModelOutputShape::JsonFields(Vec::new()),
            ..ToolShaping::default()
        },
    };
    let error = ToolCatalog::build(&registry, vec![bad]).expect_err("malformed shaping refuses");
    assert!(matches!(error, CatalogError::InvalidDescriptor { name, .. } if name == "tool/bad"));
}

#[test]
fn descriptor_is_valid_considers_shaping() {
    let mut good = plain("tool/ok");
    assert!(pluginapi::approval::descriptor_is_valid(&good));
    good.shaping.offload = Some(OffloadContent {
        max_bytes: 0,
        fallback: OffloadFallback::Inline,
    });
    assert!(!pluginapi::approval::descriptor_is_valid(&good));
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
