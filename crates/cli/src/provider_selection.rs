//! Provider-selection seam (RD-37).
//!
//! Discovery resolves the configured credentials, OAuth refresh, and
//! cached catalogs into ready live providers; selection turns that set
//! plus explicit failures and the operator's saved default into one
//! provider or an actionable refusal. The session runtime still owns
//! the provider once selected. Journal and CLI behavior are unchanged.

use crate::{external_auth, oauth, session, spend};
use std::path::Path;

/// The operator's saved provider/model default: it breaks a tie between
/// several ready providers and replaces the catalog's first model.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PreferredModel<'a> {
    pub(crate) provider: &'a str,
    pub(crate) model: &'a str,
}

/// Selects exactly one ready provider without silently choosing an
/// arbitrary credential. An empty discovery is the intentional local
/// echo mode. The operator's saved choice (`/model save`) always
/// wins — with one ready provider it is the model that gets used,
/// with several it breaks the tie. When it does not match, several
/// ready providers are ambiguous, and any named failure alongside
/// a ready provider is surfaced rather than hidden.
pub(crate) fn select_live_provider(
    mut ready: Vec<session::LiveProvider>,
    failures: &[String],
    preferred: Option<PreferredModel<'_>>,
) -> Result<Option<session::LiveProvider>, String> {
    // The saved default applies at any provider count: reporting
    // "default saved" while running the first catalog model
    // anyway is the bug this branch order exists to avoid.
    if let Some((index, model)) = preferred.and_then(|preferred| {
        ready
            .iter()
            .position(|entry| entry.name == preferred.provider)
            .map(|index| (index, preferred.model))
    }) {
        let mut chosen = ready.remove(index);
        chosen.model = model.to_string();
        if !failures.is_empty() {
            return Err(format!(
                "live provider configuration is partially unavailable; chosen provider: {}; failed provider(s): {}; fix or remove the failed configuration before starting",
                chosen.name,
                failures.join("; ")
            ));
        }
        return Ok(Some(chosen));
    }
    if ready.len() > 1 {
        ready.sort_by(|left, right| left.name.cmp(&right.name));
        let names = ready
            .iter()
            .map(|provider| provider.name.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        return Err(format!(
            "live provider selection is ambiguous: {names}; configure exactly one provider as the session default (`wisp default <provider> <model>`, or `wisp logout <provider>` to remove one)"
        ));
    }
    if let Some(provider) = ready.pop() {
        if !failures.is_empty() {
            return Err(format!(
                "live provider configuration is partially unavailable; ready provider: {}; failed provider(s): {}; fix or remove the failed configuration before starting",
                provider.name,
                failures.join("; ")
            ));
        }
        return Ok(Some(provider));
    }
    if !failures.is_empty() {
        return Err(format!(
            "live provider selected but unavailable: {}",
            failures.join("; ")
        ));
    }
    Ok(None)
}

pub(crate) fn discover_explicit_live(
    provider: &str,
    model: Option<&str>,
    remember_root: Option<&Path>,
) -> Result<session::LiveProvider, String> {
    let path = config::credentials::default_path()
        .map_err(|error| format!("live provider configuration unavailable: {error}"))?;
    let entries = config::credentials::load_file(&path)
        .map_err(|error| format!("live provider configuration unavailable: {error}"))?;
    let creds = resolve_live(&path, &entries, provider)
        .map_err(|error| format!("provider {provider} unavailable: {error}"))?;
    let url = if creds.base_url.trim().is_empty() {
        provider::default_base_url(provider)
            .ok_or_else(|| format!("{provider}: no base URL configured"))?
    } else {
        creds.base_url.trim()
    };
    let adapter = provider::OpenAiAdapter::with_shape(
        &provider::ProviderConfig::new(url, &creds.api_key, provider::UNSET_MODEL),
        provider::shape_for_provider(provider),
    )
    .map_err(|error| format!("{provider}: {error}"))?
    .with_credential(spend::credential_kind(creds.auth));
    let chosen_model = match model {
        Some(explicit) => explicit.to_string(),
        None => session::read_catalog(provider)
            .into_iter()
            .next()
            .or_else(|| {
                external_auth::pi_catalog_models(provider)
                    .into_iter()
                    .next()
                    .map(|m| m.id)
            })
            .or_else(|| (provider == "subq").then(|| "subq-savant-latest".to_string()))
            .or_else(|| {
                remember_root
                    .and_then(session::recall_model)
                    .filter(|(saved_provider, _)| saved_provider == provider)
                    .map(|(_, saved_model)| saved_model)
            })
            .ok_or_else(|| {
                format!(
                    "{provider}: credentials selected but no cached model; pass `--model <id>` or run `wisp models {provider}`"
                )
            })?,
    };
    Ok(session::LiveProvider {
        name: creds.provider,
        model: chosen_model,
        source: session::LiveSource::Http(adapter),
    })
}

/// Discover the single configured live provider for one-shot CLI execution
/// (and, before `docs/design/web-retirement.md`, the web workbench).
/// The session runtime remains owned by `ChatSession`.
/// `remember_root` (the interactive session root, if any) lets a
/// remembered project model rescue a provider whose catalog cache is
/// missing — applied unverified, like `/model` without a cache.
pub(crate) fn discover_live(
    remember_root: Option<&Path>,
) -> Result<Option<session::LiveProvider>, String> {
    let path = config::credentials::default_path()
        .map_err(|error| format!("live provider configuration unavailable: {error}"))?;
    let entries = config::credentials::load_file(&path)
        .map_err(|error| format!("live provider configuration unavailable: {error}"))?;
    let mut names = config::credentials::list_providers(&entries);
    names.extend(config::credentials::env_providers());
    // A bridged provider is only a candidate once its catalog is
    // cached (either in Wisp's catalog file or Pi's models files, or
    // SubQ Savant's built-in presets). Ambient credential discovery must
    // not break a session on a machine that merely has another harness
    // installed without usable models.
    names.extend(external_auth::providers().into_iter().filter(|name| {
        !session::read_catalog(name).is_empty()
            || !external_auth::pi_catalog_models(name).is_empty()
            || name == "subq"
    }));
    // Keyless endpoints are discoverable too, but only for the
    // providers that connect without a key: a bare base URL for a
    // keyed provider authenticates nothing and stays invisible.
    names.extend(
        config::credentials::keyless_providers(&entries)
            .into_iter()
            .filter(|name| provider::key_optional(name)),
    );
    names.sort();
    names.dedup();
    let mut ready = Vec::new();
    let mut failures = Vec::new();
    for name in names {
        // Expired OAuth grants refresh here (one attempt, written
        // back), so a rebooted session resumes live instead of silently
        // dropping to echo.
        let creds = match resolve_live(&path, &entries, &name) {
            Ok(creds) => creds,
            Err(error) => {
                failures.push(format!("{name}: {error}"));
                continue;
            }
        };
        let url = if creds.base_url.trim().is_empty() {
            match provider::default_base_url(&name) {
                Some(url) => url,
                None => {
                    failures.push(format!("{name}: no base URL configured"));
                    continue;
                }
            }
        } else {
            creds.base_url.trim()
        };
        // The config's model slot is the FALLBACK for a request that
        // names no model; the discovery below resolves the model from
        // the catalogue and names it on the request. "chat" was a
        // placeholder that looked like a real model id — a provider
        // that ever received it answered for a model called "chat".
        let adapter = match provider::OpenAiAdapter::with_shape(
            &provider::ProviderConfig::new(url, &creds.api_key, provider::UNSET_MODEL),
            provider::shape_for_provider(&name),
        ) {
            Ok(adapter) => adapter.with_credential(spend::credential_kind(creds.auth)),
            Err(error) => {
                failures.push(format!("{name}: {error}"));
                continue;
            }
        };
        let Some(model) = session::read_catalog(&name)
            .into_iter()
            .next()
            .or_else(|| {
                external_auth::pi_catalog_models(&name)
                    .into_iter()
                    .next()
                    .map(|m| m.id)
            })
            .or_else(|| (name == "subq").then(|| "subq-savant-latest".to_string()))
        else {
            // No cached catalog: a remembered project model still
            // applies (unverified) when this discovery runs for an
            // interactive session root; otherwise today's error stands.
            let rescued = remember_root
                .and_then(session::recall_model)
                .filter(|(provider, _)| provider == &name)
                .map(|(_, model)| model);
            let Some(model) = rescued else {
                failures.push(format!(
                    "{name}: credentials selected but no cached model; run `wisp models {name}`"
                ));
                continue;
            };
            ready.push(session::LiveProvider {
                name,
                model,
                source: session::LiveSource::Http(adapter),
            });
            continue;
        };
        ready.push(session::LiveProvider {
            name,
            model,
            source: session::LiveSource::Http(adapter),
        });
    }
    let remembered = remember_root.and_then(session::recall_model);
    select_live_provider(
        ready,
        &failures,
        remembered.as_ref().map(|(name, model)| PreferredModel {
            provider: name.as_str(),
            model: model.as_str(),
        }),
    )
}

/// Resolves one provider for a live call: normal resolution,
/// plus one OAuth refresh attempt when the access token expired
/// and a refresh grant is stored. The refreshed grant is written
/// back before retrying, so the next command finds it fresh.
pub(crate) fn resolve_live(
    path: &Path,
    entries: &config::credentials::CredentialEntries,
    name: &str,
) -> Result<config::credentials::ProviderCredentials, String> {
    match external_auth::resolve(entries, name) {
        Err(config::credentials::CredentialsError::TokenExpired { .. }) => {
            let fresh = config::credentials::load_file(path).map_err(|error| error.to_string())?;
            let Some(grant) = config::credentials::oauth_grant(&fresh, name) else {
                return Err(format!(
                    "oauth token expired and no refresh grant stored — `wisp login --oauth {name} ...` again"
                ));
            };
            oauth::refresh_grant(&grant, path)?;
            let fresh = config::credentials::load_file(path).map_err(|error| error.to_string())?;
            config::credentials::resolve(&fresh, name).map_err(|error| error.to_string())
        }
        // No key and no grant, but a keyless endpoint: local
        // servers connect with nothing but the URL. Keyed
        // providers never land here — `key_optional` gates the
        // fallback, so a base URL alone cannot authenticate them.
        Err(error @ config::credentials::CredentialsError::UnknownProvider { .. })
            if provider::key_optional(name) =>
        {
            match (
                config::credentials::normalize_provider(name),
                config::credentials::keyless_base_url(entries, name),
            ) {
                (Some(provider), Some(base_url)) => Ok(config::credentials::ProviderCredentials {
                    provider,
                    api_key: String::new(),
                    base_url,
                    from_env: false,
                    auth: config::credentials::AuthSource::Keyless,
                }),
                _ => Err(error.to_string()),
            }
        }
        other => other.map_err(|error| error.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fake_live(name: &str) -> session::LiveProvider {
        let adapter = provider::OpenAiAdapter::new(&provider::ProviderConfig::new(
            "http://127.0.0.1:1",
            "test-key",
            "test-model",
        ))
        .expect("test adapter config");
        session::LiveProvider {
            name: name.to_string(),
            model: "test-model".to_string(),
            source: session::LiveSource::Http(adapter),
        }
    }

    #[test]
    fn multiple_ready_live_providers_fail_actionably() {
        let error =
            match select_live_provider(vec![fake_live("zeta"), fake_live("alpha")], &[], None) {
                Ok(_) => panic!("ambiguous selection must not fall back to echo"),
                Err(error) => error,
            };
        assert!(error.contains("ambiguous"), "{error}");
        assert!(error.contains("alpha, zeta"), "{error}");
        assert!(error.contains("wisp default"), "{error}");
    }

    #[test]
    fn a_saved_default_breaks_ambiguity() {
        let selected = select_live_provider(
            vec![fake_live("zeta"), fake_live("alpha")],
            &[],
            Some(PreferredModel {
                provider: "zeta",
                model: "mz",
            }),
        )
        .expect("a resolvable default selects");
        let selected = selected.expect("a selection is made");
        assert_eq!(selected.name, "zeta", "the saved provider wins");
        assert_eq!(selected.model, "mz", "and so does the saved model");
    }

    #[test]
    fn a_saved_default_naming_absent_provider_keeps_ambiguity() {
        let error = match select_live_provider(
            vec![fake_live("zeta"), fake_live("alpha")],
            &[],
            Some(PreferredModel {
                provider: "ghost",
                model: "mg",
            }),
        ) {
            Ok(_) => panic!("a dead default must not look like a solution"),
            Err(error) => error,
        };
        assert!(error.contains("ambiguous"), "{error}");
        assert!(error.contains("alpha, zeta"), "{error}");
    }

    #[test]
    fn no_ready_live_provider_keeps_local_echo() {
        assert!(select_live_provider(Vec::new(), &[], None)
            .expect("empty discovery is intentional echo")
            .is_none());
    }

    #[test]
    fn a_saved_default_applies_with_exactly_one_ready_provider() {
        let selected = select_live_provider(
            vec![fake_live("zeta")],
            &[],
            Some(PreferredModel {
                provider: "zeta",
                model: "mz",
            }),
        )
        .expect("a resolvable default selects");
        let selected = selected.expect("a selection is made");
        assert_eq!(selected.name, "zeta", "the single ready provider is used");
        assert_eq!(
            selected.model, "mz",
            "the saved model replaces the first catalog model"
        );
    }

    #[test]
    fn a_saved_default_match_does_not_hide_broken_providers() {
        let error = match select_live_provider(
            vec![fake_live("zeta"), fake_live("alpha")],
            &["broken: bad key".to_string()],
            Some(PreferredModel {
                provider: "zeta",
                model: "mz",
            }),
        ) {
            Ok(_) => panic!("a broken credential must not be silently skipped"),
            Err(error) => error,
        };
        assert!(error.contains("partially unavailable"), "{error}");
        assert!(error.contains("broken: bad key"), "{error}");
    }

    #[test]
    fn one_ready_provider_with_named_failures_is_not_silent() {
        let error = match select_live_provider(
            vec![fake_live("ready")],
            &["stale: no cached model".to_string()],
            None,
        ) {
            Ok(_) => panic!("partial configuration must be actionable"),
            Err(error) => error,
        };
        assert!(error.contains("partially unavailable"), "{error}");
        assert!(error.contains("ready provider: ready"), "{error}");
        assert!(error.contains("stale: no cached model"), "{error}");
    }
}
