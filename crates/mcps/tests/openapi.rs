//! `mcps::openapi` conformance: declaration/spec validation, tool
//! mapping, filters, bounds, namespace reservation, and response
//! shaping, all offline.

use mcps::openapi::{
    build_connection, check_namespaces, clean_error_body, contribution, mapped_tool_name,
    parse_declaration, parse_spec_text, project_body, shape_response, shape_response_mapped,
    validate_base_url, validate_connection_name, validate_spec_url, AuthConfig, ResponseMap,
    SpecSource, MAX_DECLARATION_BYTES, MAX_ERROR_BODY_BYTES, MAX_OPERATIONS, MAX_RESPONSE_BYTES,
    MAX_SPEC_BYTES,
};
use pluginapi::approval::ParamKind;
use provider::JVal;

fn declaration(spec_path: &str) -> mcps::openapi::ConnectionDeclaration {
    parse_declaration(
        "petstore",
        &format!(
            r#"{{"description":"Pet store inventory and orders.","spec_path":"{spec_path}"}}"#
        ),
    )
    .expect("valid declaration")
}

fn spec_value(text: &str) -> JVal {
    parse_spec_text("petstore", text.as_bytes()).expect("valid spec JSON")
}

const MINIMAL_SPEC: &str = r#"{
  "openapi": "3.0.3",
  "info": {"title": "Mini", "version": "1.0.0"},
  "servers": [{"url": "https://api.example.com/v1"}],
  "paths": {
    "/pets": {
      "get": {
        "operationId": "listPets",
        "summary": "List pets",
        "parameters": [
          {"name": "limit", "in": "query", "schema": {"type": "integer"}},
          {"name": "X-Tenant", "in": "header", "schema": {"type": "string"}}
        ],
        "responses": {"200": {"description": "OK"}}
      },
      "post": {
        "operationId": "createPet",
        "summary": "Create a pet",
        "requestBody": {"required": true, "content": {"application/json": {"schema": {"type": "object"}}}},
        "responses": {"201": {"description": "Created"}}
      }
    },
    "/pets/{petId}": {
      "get": {
        "operationId": "getPet",
        "parameters": [
          {"name": "petId", "in": "path", "required": true, "schema": {"type": "string"}},
          {"name": "verbose", "in": "query", "schema": {"type": "boolean"}}
        ],
        "responses": {"200": {"description": "OK"}}
      },
      "delete": {
        "operationId": "deletePet",
        "parameters": [
          {"name": "petId", "in": "path", "required": true, "schema": {"type": "string"}}
        ],
        "responses": {"204": {"description": "Deleted"}}
      }
    }
  }
}"#;

#[test]
fn operations_become_namespaced_tools_with_mapped_schemas() {
    let decl = declaration("petstore.openapi.json");
    let connection =
        build_connection("petstore", &decl, &spec_value(MINIMAL_SPEC)).expect("connection builds");
    assert_eq!(connection.base_url, "https://api.example.com/v1");
    assert_eq!(connection.timeout_ms, 15_000);
    let names: Vec<&str> = connection
        .operations
        .iter()
        .map(|operation| operation.mapped_name.as_str())
        .collect();
    assert_eq!(
        names,
        vec![
            "petstore__listPets",
            "petstore__createPet",
            "petstore__getPet",
            "petstore__deletePet"
        ]
    );
    assert_eq!(
        mapped_tool_name("petstore", "listPets"),
        "petstore__listPets"
    );
    let list = &connection.operations[0];
    assert_eq!(list.description, "List pets");
    assert_eq!(list.method, "GET");
    assert_eq!(list.path_template, "/pets");
    assert_eq!(
        list.parameters
            .iter()
            .map(|p| (p.name.as_str(), p.kind, p.required))
            .collect::<Vec<_>>(),
        vec![
            ("limit", ParamKind::Integer, false),
            ("X-Tenant", ParamKind::String, false)
        ]
    );
    assert!(list.body_required.is_none());
    assert_eq!(list.descriptor.name, "petstore__listPets");
    assert_eq!(list.descriptor.params.required.len(), 0);
    assert_eq!(list.descriptor.params.optional.len(), 2);
    let create = &connection.operations[1];
    assert_eq!(create.body_required, Some(true));
    assert_eq!(create.descriptor.params.required.len(), 1);
    assert_eq!(create.descriptor.params.required[0].name, "body");
    assert_eq!(create.descriptor.params.required[0].kind, ParamKind::Json);
    let get = &connection.operations[2];
    assert_eq!(get.description, "GET /pets/{petId}");
    assert_eq!(get.descriptor.params.required.len(), 1);
    assert_eq!(get.descriptor.params.required[0].name, "petId");
    assert_eq!(get.descriptor.params.optional.len(), 1);
    assert_eq!(get.descriptor.params.optional[0].kind, ParamKind::Boolean);
    let contribution = contribution(get);
    assert_eq!(contribution.name, "petstore__getPet");
    assert_eq!(
        contribution.kind,
        pluginapi::registry::ContributionKind::Tool
    );
}

#[test]
fn refs_derived_names_filters_and_servers_fallback_work() {
    let spec = r##"{
      "openapi": "3.1.0",
      "servers": [
        {"url": "https://api.example.com/{tenant}"},
        {"url": "/relative"},
        {"url": "http://not-loopback.example.com"},
        {"url": "https://api.example.com/v2"}
      ],
      "paths": {
        "/pets/{petId}/notes": {
          "parameters": [
            {"$ref": "#/components/parameters/PetId"}
          ],
          "post": {
            "summary": "Attach a note",
            "requestBody": {
              "$ref": "#/components/requestBodies/Note"
            },
            "responses": {"200": {"description": "OK"}}
          }
        },
        "/pets": {
          "get": {
            "operationId": "repos.delete",
            "summary": "Sanitize an operationId",
            "responses": {"200": {"description": "OK"}}
          }
        }
      },
      "components": {
        "parameters": {
          "PetId": {
            "name": "petId", "in": "path", "required": true,
            "schema": {"type": "string"}
          }
        },
        "requestBodies": {
          "Note": {
            "required": false,
            "content": {"application/json": {"schema": {"type": "object"}}}
          }
        }
      }
    }"##;
    let decl = declaration("spec.json");
    let connection = build_connection("petstore", &decl, &spec_value(spec)).expect("builds");
    assert_eq!(connection.base_url, "https://api.example.com/v2");
    let names: Vec<&str> = connection
        .operations
        .iter()
        .map(|operation| operation.tool_name.as_str())
        .collect();
    assert_eq!(names, vec!["post_pets_petId_notes", "repos_delete"]);
    let note = &connection.operations[0];
    assert_eq!(note.mapped_name, "petstore__post_pets_petId_notes");
    assert_eq!(note.description, "Attach a note");
    assert_eq!(note.body_required, Some(false));
    assert_eq!(note.descriptor.params.required.len(), 1);
    assert_eq!(note.descriptor.params.optional.len(), 1);
    assert_eq!(note.operation_id, None);
    let sanitized = &connection.operations[1];
    assert_eq!(sanitized.operation_id.as_deref(), Some("repos.delete"));
    assert_eq!(sanitized.tool_name, "repos_delete");

    // Filters match raw operationId or the derived bare tool name.
    let decl = parse_declaration(
        "petstore",
        r#"{"description":"d","spec_path":"s.json","operations":{"allow":["repos.delete"]}}"#,
    )
    .expect("declaration");
    let filtered = build_connection("petstore", &decl, &spec_value(spec)).expect("filters");
    assert_eq!(filtered.operations.len(), 1);
    assert_eq!(filtered.operations[0].tool_name, "repos_delete");
    let decl = parse_declaration(
        "petstore",
        r#"{"description":"d","spec_path":"s.json","operations":{"block":["getPet"]}}"#,
    )
    .expect("declaration");
    let blocked = build_connection("petstore", &decl, &spec_value(MINIMAL_SPEC)).expect("blocks");
    assert_eq!(blocked.operations.len(), 3);
    assert!(!blocked
        .operations
        .iter()
        .any(|operation| operation.tool_name == "getPet"));
    let decl = parse_declaration(
        "petstore",
        r#"{"description":"d","spec_path":"s.json","operations":{"block":["nope"]}}"#,
    )
    .expect("declaration");
    let error = build_connection("petstore", &decl, &spec_value(MINIMAL_SPEC))
        .expect_err("unknown filter entry refused");
    assert!(
        error.contains("nope") && error.contains("matches no operation"),
        "{error}"
    );
}

#[test]
fn spec_refusals_keep_their_named_reason() {
    let decl = declaration("s.json");
    let cases: &[(&str, &str)] = &[
        (r#"{"swagger":"2.0","paths":{}}"#, "Swagger 2.0"),
        (
            r#"{"openapi":"2.0","paths":{}}"#,
            "unsupported OpenAPI version",
        ),
        (
            r#"{"openapi":"3.0.3","servers":[{"url":"https://a.example"}]}"#,
            "missing \"paths\"",
        ),
        (
            r#"{"openapi":"3.0.3","servers":[{"url":"https://a.example"}],"paths":{}}"#,
            "declares no operations",
        ),
        (
            r#"{"openapi":"3.0.3","servers":[{"url":"/relative"}],"paths":{"/x":{"get":{"responses":{}}}}}"#,
            "no usable absolute servers entry",
        ),
        (
            r#"{"openapi":"3.0.3","servers":[{"url":"https://a.example"}],"paths":{"/x":{"head":{"responses":{}}}}}"#,
            "HTTP method HEAD is not supported",
        ),
        (
            r#"{"openapi":"3.0.3","servers":[{"url":"https://a.example"}],"paths":{"/x":{"get":{"parameters":[{"name":"c","in":"cookie","schema":{"type":"string"}}],"responses":{}}}}}"#,
            "in: cookie is not supported",
        ),
        (
            r#"{"openapi":"3.0.3","servers":[{"url":"https://a.example"}],"paths":{"/x/{id}":{"get":{"parameters":[{"name":"id","in":"path","schema":{"type":"string"}}],"responses":{}}}}}"#,
            "must be required: true",
        ),
        (
            r#"{"openapi":"3.0.3","servers":[{"url":"https://a.example"}],"paths":{"/x/{id}":{"get":{"responses":{}}}}}"#,
            "has no matching in: path parameter",
        ),
        (
            r#"{"openapi":"3.0.3","servers":[{"url":"https://a.example"}],"paths":{"/x":{"get":{"parameters":[{"name":"id","in":"path","required":true,"schema":{"type":"string"}}],"responses":{}}}}}"#,
            "does not match a path placeholder",
        ),
        (
            r#"{"openapi":"3.0.3","servers":[{"url":"https://a.example"}],"paths":{"/x":{"post":{"requestBody":{"content":{"text/plain":{}}},"responses":{}}}}}"#,
            "no JSON media type",
        ),
        (
            r#"{"openapi":"3.0.3","servers":[{"url":"https://a.example"}],"paths":{"/x":{"get":{"parameters":[{"$ref":"https://evil.example/p.json"}],"responses":{}}}}}"#,
            "external or non-local $ref",
        ),
        (
            r#"{"openapi":"3.0.3","servers":[{"url":"https://a.example"}],"paths":{"/x":{"get":{"parameters":[{"name":"Authorization","in":"header","schema":{"type":"string"}}],"responses":{}}}}}"#,
            "transport-owned or reserved",
        ),
        (
            r#"{"openapi":"3.0.3","servers":[{"url":"https://a.example"}],"paths":{"/x":{"post":{"parameters":[{"name":"body","in":"query","schema":{"type":"string"}}],"requestBody":{"content":{"application/json":{}}},"responses":{}}}}}"#,
            "collides with the request body input field",
        ),
    ];
    for (spec, needle) in cases {
        let error =
            build_connection("petstore", &decl, &spec_value(spec)).expect_err("bad spec refuses");
        assert!(
            error.contains(needle),
            "expected {needle:?} in error: {error}"
        );
        assert!(error.starts_with("connection \"petstore\":"), "{error}");
    }
    let yaml = b"openapi: 3.0.3\ninfo:\n  title: x\n";
    let error = parse_spec_text("petstore", yaml).expect_err("YAML refused");
    assert!(error.contains("YAML"), "{error}");
    let huge = vec![b' '; MAX_SPEC_BYTES + 1];
    let error = parse_spec_text("petstore", &huge).expect_err("oversized spec refused");
    assert!(error.contains("exceeds"), "{error}");
}

#[test]
fn duplicate_operation_names_and_bounds_are_refused() {
    let decl = declaration("s.json");
    let duplicate = r#"{
      "openapi": "3.0.3",
      "servers": [{"url": "https://a.example"}],
      "paths": {
        "/a": {"get": {"operationId": "repos.delete", "responses": {}}},
        "/b": {"get": {"operationId": "repos_delete", "responses": {}}}
      }
    }"#;
    let error = build_connection("petstore", &decl, &spec_value(duplicate))
        .expect_err("duplicate tool names refuse");
    assert!(error.contains("duplicate operation tool name"), "{error}");

    let mut paths = String::new();
    for index in 0..=MAX_OPERATIONS {
        if index > 0 {
            paths.push(',');
        }
        paths.push_str(&format!(
            "\"/p{index}\":{{\"get\":{{\"operationId\":\"op{index}\",\"responses\":{{}}}}}}"
        ));
    }
    let too_many = format!(
        "{{\"openapi\":\"3.0.3\",\"servers\":[{{\"url\":\"https://a.example\"}}],\"paths\":{{{paths}}}}}"
    );
    let error = build_connection("petstore", &decl, &spec_value(&too_many))
        .expect_err("operation count cap");
    assert!(error.contains("more than 128 operations"), "{error}");

    let mut params = Vec::new();
    for index in 0..=32 {
        params.push(format!(
            "{{\"name\":\"p{index}\",\"in\":\"query\",\"schema\":{{\"type\":\"string\"}}}}"
        ));
    }
    let too_wide = format!(
        "{{\"openapi\":\"3.0.3\",\"servers\":[{{\"url\":\"https://a.example\"}}],\"paths\":{{\"/x\":{{\"get\":{{\"parameters\":[{}],\"responses\":{{}}}}}}}}}}",
        params.join(",")
    );
    let error = build_connection("petstore", &decl, &spec_value(&too_wide))
        .expect_err("descriptor field cap");
    assert!(error.contains("32 input fields maximum"), "{error}");

    let huge_declaration = format!(
        "{{\"description\":\"{}\",\"spec_path\":\"s.json\"}}",
        "d".repeat(MAX_DECLARATION_BYTES)
    );
    let error = parse_declaration("petstore", &huge_declaration).expect_err("declaration cap");
    assert!(error.contains("exceeds"), "{error}");
}

#[test]
fn namespace_collisions_are_refused() {
    let decl = declaration("s.json");
    let connection =
        build_connection("petstore", &decl, &spec_value(MINIMAL_SPEC)).expect("connection builds");
    assert!(check_namespaces(std::slice::from_ref(&connection), &[]).is_ok());
    let error = check_namespaces(
        std::slice::from_ref(&connection),
        &["petstore__existing".to_string()],
    )
    .expect_err("prefix collision refuses");
    assert!(
        error.contains("namespace \"petstore__\"") && error.contains("petstore__existing"),
        "{error}"
    );
    let error = check_namespaces(
        std::slice::from_ref(&connection),
        &["petstore__getPet".to_string()],
    )
    .expect_err("exact collision refuses");
    assert!(error.contains("petstore__getPet"), "{error}");
    let error = check_namespaces(&[connection.clone(), connection], &[])
        .expect_err("duplicate connection name refuses");
    assert!(error.contains("duplicate connection name"), "{error}");
    assert!(validate_connection_name("eve").is_err());
}

#[test]
fn declaration_round_trips_auth_headers_and_filters() {
    let text = r#"{
      "description": "CRM accounts and contacts.",
      "spec_url": "http://127.0.0.1:8080/openapi.json",
      "base_url": "https://api.example.com",
      "auth": {"env": "CRM_API_KEY", "header": "X-Api-Key", "prefix": ""},
      "headers": {"X-Api-Version": "2026-01-01"},
      "timeout_ms": 2500,
      "operations": {"block": ["deleteAccount"]}
    }"#;
    let decl = parse_declaration("crm", text).expect("declaration parses");
    assert_eq!(decl.description, "CRM accounts and contacts.");
    assert_eq!(
        decl.spec,
        SpecSource::Url("http://127.0.0.1:8080/openapi.json".to_string())
    );
    assert_eq!(decl.base_url.as_deref(), Some("https://api.example.com"));
    let auth = match decl.auth.expect("auth present") {
        AuthConfig::Env(profile) => profile,
        other => panic!("expected env auth, got {other:?}"),
    };
    assert_eq!(auth.env, "CRM_API_KEY");
    assert_eq!(auth.header, "X-Api-Key");
    assert_eq!(auth.prefix, "");
    assert_eq!(
        decl.headers,
        vec![("X-Api-Version".to_string(), "2026-01-01".to_string())]
    );
    assert_eq!(decl.timeout_ms, 2500);
    assert!(matches!(
        decl.operations,
        Some(mcps::openapi::OperationFilter::Block(_))
    ));

    for (text, needle) in [
        (
            r#"{"description":"d"}"#,
            "exactly one of spec_path or spec_url",
        ),
        (
            r#"{"description":"d","spec_path":"a.json","spec_url":"https://a.example/s"}"#,
            "not both",
        ),
        (
            r#"{"description":"d","spec_path":"a.json","auth":{"env":"PET","token":"literal"}}"#,
            "unknown field \"token\"",
        ),
        (
            r#"{"description":"d","spec_path":"a.json","headers":{"Authorization":"Bearer literal"}}"#,
            "reserved",
        ),
        (
            r#"{"description":"d","spec_path":"a.json","headers":{"X-A":"a"},"auth":{"env":"PET","header":"X-A"}}"#,
            "conflicts with the auth header",
        ),
        (
            r#"{"description":"d","spec_path":"a.json","operations":{"allow":["a"],"block":["b"]}}"#,
            "not both",
        ),
        (
            r#"{"description":"d","spec_path":"a.json","operations":{}}"#,
            "exactly one of allow or block",
        ),
        (
            r#"{"description":"d","spec_url":"http://api.example.com/openapi.json"}"#,
            "loopback hosts",
        ),
    ] {
        let error = parse_declaration("petstore", text).expect_err("bad declaration refuses");
        assert!(error.contains(needle), "{needle}: {error}");
    }
    assert!(validate_spec_url("https://api.example.com/openapi.json?v=1").is_ok());
    assert!(validate_spec_url("http://127.0.0.1:8080/openapi.json").is_ok());
    assert!(validate_base_url("http://example.com").is_err());
}

#[test]
fn responses_shape_with_caps_and_errors() {
    let headers = vec![("Content-Type".to_string(), "application/json".to_string())];
    let shaped = shape_response(200, "OK", &headers, br#"{"pets":[{"id":1}]}"#).expect("shapes");
    assert_eq!(
        shaped,
        r#"{"status":200,"statusText":"OK","body":{"pets":[{"id":1}]}}"#
    );
    let shaped = shape_response(201, "Created", &[], b"plain text").expect("text body");
    assert_eq!(
        shaped,
        r#"{"status":201,"statusText":"Created","body":"plain text"}"#
    );
    let error = shape_response(200, "OK", &headers, b"{not json").expect_err("bad json");
    assert!(error.contains("not valid JSON"), "{error}");
    let error = shape_response(200, "OK", &headers, &[0xff, 0xfe]).expect_err("bad json bytes");
    assert!(error.contains("not valid JSON"), "{error}");
    let text_headers = vec![("content-type".to_string(), "text/plain".to_string())];
    let error = shape_response(200, "OK", &text_headers, &[0xff, 0xfe]).expect_err("bad utf8");
    assert!(error.contains("not UTF-8"), "{error}");
    let binary_headers = vec![(
        "content-type".to_string(),
        "application/octet-stream".to_string(),
    )];
    let error = shape_response(200, "OK", &binary_headers, b"x").expect_err("binary refused");
    assert!(error.contains("application/octet-stream"), "{error}");
    let compressed = vec![
        ("content-type".to_string(), "application/json".to_string()),
        ("content-encoding".to_string(), "gzip".to_string()),
    ];
    let error = shape_response(200, "OK", &compressed, b"{}").expect_err("compressed refused");
    assert!(error.contains("Content-Encoding"), "{error}");
    let huge_text = vec![("content-type".to_string(), "text/plain".to_string())];
    let body = vec![b'"'; MAX_RESPONSE_BYTES];
    let error = shape_response(200, "OK", &huge_text, &body).expect_err("result cap");
    assert!(error.contains("limit is"), "{error}");
    let cleaned = clean_error_body(b"line one\nline\ttwo   \x01three", MAX_ERROR_BODY_BYTES);
    assert_eq!(cleaned, "line one line two three");
    let long = "x".repeat(MAX_ERROR_BODY_BYTES + 50);
    let cleaned = clean_error_body(long.as_bytes(), MAX_ERROR_BODY_BYTES);
    assert_eq!(cleaned.len(), MAX_ERROR_BODY_BYTES + 3);
    assert!(cleaned.ends_with("..."));
}

#[test]
fn connection_base_url_from_spec_servers_and_ref_cycles() {
    let decl = declaration("s.json");
    let no_servers = r#"{
      "openapi": "3.0.3",
      "paths": {"/x": {"get": {"operationId": "x", "responses": {}}}}
    }"#;
    let error = build_connection("petstore", &decl, &spec_value(no_servers))
        .expect_err("no server data needs base_url");
    assert!(error.contains("base_url is required"), "{error}");
    let decl = parse_declaration(
        "petstore",
        r#"{"description":"d","spec_path":"s.json","base_url":"https://override.example.com"}"#,
    )
    .expect("declaration");
    let connection =
        build_connection("petstore", &decl, &spec_value(MINIMAL_SPEC)).expect("override wins");
    assert_eq!(connection.base_url, "https://override.example.com");
    let cyclic = r##"{
      "openapi": "3.0.3",
      "servers": [{"url": "https://a.example"}],
      "paths": {"/x": {"get": {"parameters": [{"$ref": "#/components/parameters/A"}], "responses": {}}}},
      "components": {"parameters": {"A": {"$ref": "#/components/parameters/A"}}}
    }"##;
    let error =
        build_connection("petstore", &decl, &spec_value(cyclic)).expect_err("ref cycle refuses");
    assert!(error.contains("$ref"), "{error}");
}

#[test]
fn auth_shapes_parse_strictly_without_literal_secrets() {
    let base = r#""description":"d","spec_path":"s.json""#;
    let text = format!(
        r#"{{{base},"auth":{{"type":"basic","username_env":"API_USER","password_env":"API_PASS","header":"X-Basic"}}}}"#
    );
    let decl = parse_declaration("crm", &text).expect("basic auth parses");
    let AuthConfig::Basic(basic) = decl.auth.expect("auth present") else {
        panic!("expected basic auth");
    };
    assert_eq!(basic.username_env, "API_USER");
    assert_eq!(basic.password_env, "API_PASS");
    assert_eq!(basic.header, "X-Basic");

    let text = format!(
        r#"{{{base},"auth":{{"type":"oauth2_client_credentials","token_url":"https://auth.example.com/token","client_id_env":"API_ID","client_secret_env":"API_SECRET","scope":"read pets","expiry_skew_ms":1000}}}}"#
    );
    let decl = parse_declaration("crm", &text).expect("oauth2 auth parses");
    let AuthConfig::OAuth2ClientCredentials(oauth) = decl.auth.expect("auth present") else {
        panic!("expected oauth2 auth");
    };
    assert_eq!(oauth.token_url, "https://auth.example.com/token");
    assert_eq!(oauth.client_id_env, "API_ID");
    assert_eq!(oauth.client_secret_env, "API_SECRET");
    assert_eq!(oauth.scope.as_deref(), Some("read pets"));
    assert_eq!(oauth.header, "Authorization");
    assert_eq!(oauth.prefix, "Bearer ");
    assert_eq!(oauth.expiry_skew_ms, 1000);

    for (auth, needle) in [
        (
            r#"{"type":"basic","username_env":"U","password_env":"P","secret":"literal"}"#,
            "unknown field \"secret\"",
        ),
        (
            r#"{"type":"basic","username_env":"U"}"#,
            "missing required field \"password_env\"",
        ),
        (
            r#"{"type":"oauth2_client_credentials","token_url":"http://auth.example.com/token","client_id_env":"I","client_secret_env":"S"}"#,
            "loopback hosts",
        ),
        (
            r#"{"type":"oauth2_client_credentials","token_url":"https://auth.example.com/token","client_id_env":"I","client_secret_env":"S","scope":""}"#,
            "auth.scope",
        ),
        (
            r#"{"type":"oauth2_client_credentials","token_url":"https://auth.example.com/token","client_id_env":"I","client_secret_env":"S","expiry_skew_ms":-5}"#,
            "expiry_skew_ms",
        ),
        (r#"{"type":"mtls","username_env":"U"}"#, "not supported"),
        (
            r#"{"type":"env","env":"U","token":"literal"}"#,
            "unknown field \"token\"",
        ),
    ] {
        let text = format!(r#"{{{base},"auth":{auth}}}"#);
        let error = parse_declaration("crm", &text).expect_err("bad auth refuses");
        assert!(error.contains(needle), "{needle}: {error}");
    }
}

#[test]
fn response_pick_projects_json_bodies_with_bounds() {
    let base = r#""description":"d","spec_path":"s.json""#;
    let text = format!(r#"{{{base},"response":{{"pick":["id","owner.name","nextCursor"]}}}}"#);
    let decl = parse_declaration("crm", &text).expect("response map parses");
    let map = decl.response.clone().expect("response map present");
    assert_eq!(map.pick, vec!["id", "owner.name", "nextCursor"]);
    let connection =
        build_connection("crm", &decl, &spec_value(MINIMAL_SPEC)).expect("connection builds");
    assert_eq!(connection.response, Some(map.clone()));

    let body = spec_value(
        r#"{"id":"p1","name":"Rex","owner":{"name":"Ann","age":3},"nextCursor":"c2","extra":true}"#,
    );
    let projected = project_body(&body, &map).expect("projects");
    assert_eq!(
        mcps::render_json(&projected),
        r#"{"id":"p1","nextCursor":"c2","owner":{"name":"Ann"}}"#
    );
    let headers = vec![("Content-Type".to_string(), "application/json".to_string())];
    let shaped = shape_response_mapped(
        200,
        "OK",
        &headers,
        br#"{"id":"p1","name":"Rex","nextCursor":"c2"}"#,
        Some(&map),
    )
    .expect("shaped");
    assert_eq!(
        shaped,
        r#"{"status":200,"statusText":"OK","body":{"id":"p1","nextCursor":"c2"}}"#
    );
    let missing = ResponseMap {
        pick: vec!["nope.deep".to_string()],
    };
    let projected = project_body(&body, &missing).expect("missing path omitted");
    assert_eq!(mcps::render_json(&projected), "{}");
    let error = project_body(&JVal::Str("text".to_string()), &map).expect_err("non-object body");
    assert!(error.contains("JSON object body"), "{error}");

    for (response, needle) in [
        (r#"{"pick":[]}"#, "response.pick"),
        (r#"{"pick":["a..b"]}"#, "non-empty dot-separated"),
        (r#"{"pick":["a","a"]}"#, "duplicate response.pick"),
        (r#"{"pick":["a"],"drop":["b"]}"#, "unknown field \"drop\""),
        (r#"{}"#, "missing required field \"pick\""),
    ] {
        let text = format!(r#"{{{base},"response":{response}}}"#);
        let error = parse_declaration("crm", &text).expect_err("bad response map refuses");
        assert!(error.contains(needle), "{needle}: {error}");
    }
}
