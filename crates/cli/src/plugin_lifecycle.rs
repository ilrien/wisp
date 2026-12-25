//! Local-plugin lifecycle diagnostics (RD-35).
//!
//! Every local-plugin failure names the member (the plugin name or
//! runtime id) and the lifecycle stage it stopped at, in one line:
//! `local plugin "<member>" stage=<stage>: <detail>`. The stage
//! vocabulary is documented in `docs/design/plugin-loadout-v0.md`
//! ("Lifecycle diagnostics (as shipped)").

use std::fmt;

/// Lifecycle stages a local plugin can stop at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LifecycleStage {
    /// Inert store/list/status reads and static contribution preflight.
    Discovery,
    /// A local install or replace copy.
    Install,
    /// Build-script approval and pending/denied checks.
    Approval,
    /// Explicit enable state mutation.
    Enable,
    /// Explicit disable state mutation.
    Disable,
    /// An upgrade replacing the current copy.
    Update,
    /// Crash recovery, retained-backup restore, or activation unwind.
    Rollback,
    /// Explicit removal of an installed copy.
    Removal,
    /// Transactional session activation (registry and catalog).
    Activation,
    /// Spawn and protocol handshake of a supervised child.
    Handshake,
    /// One supervised call after a healthy handshake.
    Call,
    /// A supervision restart budget.
    Restart,
}

impl LifecycleStage {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Discovery => "discovery",
            Self::Install => "install",
            Self::Approval => "approval",
            Self::Enable => "enable",
            Self::Disable => "disable",
            Self::Update => "update",
            Self::Rollback => "rollback",
            Self::Removal => "removal",
            Self::Activation => "activation",
            Self::Handshake => "handshake",
            Self::Call => "call",
            Self::Restart => "restart",
        }
    }
}

impl fmt::Display for LifecycleStage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One diagnostic line: member first, then stage, then detail.
pub(crate) fn diagnostic(member: &str, stage: LifecycleStage, detail: &str) -> String {
    format!("local plugin {member:?} stage={stage}: {detail}")
}

/// The stage an installer refusal stops at: build approval errors
/// belong to the approval stage, a missing rollback to rollback, and
/// every other refusal to the verb that invoked the installer.
pub(crate) fn install_error_stage(
    error: &install::InstallError,
    fallback: LifecycleStage,
) -> LifecycleStage {
    match error {
        install::InstallError::BuildPending { .. }
        | install::InstallError::BuildDenied { .. }
        | install::InstallError::BuildFailed { .. } => LifecycleStage::Approval,
        install::InstallError::RollbackUnavailable { .. } => LifecycleStage::Rollback,
        _ => fallback,
    }
}

/// The lifecycle stage a supervision failure stops at.
pub(crate) fn supervise_stage(error: &supervise::SuperviseError) -> LifecycleStage {
    match error.stage() {
        supervise::SuperviseStage::Handshake => LifecycleStage::Handshake,
        supervise::SuperviseStage::Call => LifecycleStage::Call,
        supervise::SuperviseStage::Restart => LifecycleStage::Restart,
    }
}

/// The member named by a crash-recovery tag. Backup tags are the
/// member name itself; staging tags are `<name>.<pid>` or one of the
/// dot-prefixed scratch families `<kind>-<name>.<pid>`.
pub(crate) fn recovery_member(tag: &str) -> &str {
    let mut rest = tag;
    for prefix in [
        ".tarball-",
        ".cargobuild-",
        ".preextract-",
        ".rollback-",
        ".gitfetch-",
    ] {
        if let Some(stripped) = rest.strip_prefix(prefix) {
            rest = stripped;
            break;
        }
    }
    if let Some((base, suffix)) = rest.rsplit_once('.') {
        if !base.is_empty()
            && !suffix.is_empty()
            && suffix.bytes().all(|byte| byte.is_ascii_digit())
        {
            return base;
        }
    }
    if rest.is_empty() {
        tag
    } else {
        rest
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use corelib::ids::PluginId;
    use std::time::Duration;

    #[test]
    fn diagnostic_names_member_and_stage_first() {
        let line = diagnostic(
            "alpha",
            LifecycleStage::Install,
            "install \"alpha\": checksum mismatch for \"bin/plugin\"",
        );
        assert_eq!(
            line,
            "local plugin \"alpha\" stage=install: install \"alpha\": checksum mismatch for \"bin/plugin\""
        );
        assert_eq!(LifecycleStage::Approval.to_string(), "approval");
        assert_eq!(LifecycleStage::Rollback.as_str(), "rollback");
    }

    #[test]
    fn install_errors_map_approval_and_rollback_stages() {
        let pending = install::InstallError::BuildPending {
            name: "alpha".to_string(),
        };
        assert_eq!(
            install_error_stage(&pending, LifecycleStage::Enable),
            LifecycleStage::Approval
        );
        let denied = install::InstallError::BuildDenied {
            name: "alpha".to_string(),
        };
        assert_eq!(
            install_error_stage(&denied, LifecycleStage::Update),
            LifecycleStage::Approval
        );
        let failed = install::InstallError::BuildFailed {
            name: "alpha".to_string(),
            head: "boom".to_string(),
        };
        assert_eq!(
            install_error_stage(&failed, LifecycleStage::Approval),
            LifecycleStage::Approval
        );
        let rollback = install::InstallError::RollbackUnavailable {
            name: "alpha".to_string(),
        };
        assert_eq!(
            install_error_stage(&rollback, LifecycleStage::Update),
            LifecycleStage::Rollback
        );
        let checksum = install::InstallError::ChecksumMismatch {
            name: "alpha".to_string(),
            path: "bin/plugin".to_string(),
        };
        assert_eq!(
            install_error_stage(&checksum, LifecycleStage::Update),
            LifecycleStage::Update
        );
    }

    #[test]
    fn supervise_errors_map_handshake_call_and_restart() {
        let id = PluginId::new("p-x").unwrap();
        let timeout = supervise::SuperviseError::HandshakeTimeout {
            plugin: id.clone(),
            after: Duration::from_secs(5),
            stderr: Vec::new(),
        };
        assert_eq!(supervise_stage(&timeout), LifecycleStage::Handshake);
        let spawn = supervise::SuperviseError::SpawnFailed {
            plugin: id.clone(),
            program: "/bin/plugin".to_string(),
            reason: "denied".to_string(),
        };
        assert_eq!(supervise_stage(&spawn), LifecycleStage::Handshake);
        let call = supervise::SuperviseError::CallTimeout {
            plugin: id.clone(),
            id: "c-1".to_string(),
            after: Duration::from_secs(30),
            stderr: Vec::new(),
        };
        assert_eq!(supervise_stage(&call), LifecycleStage::Call);
        let malformed = supervise::SuperviseError::MalformedOutput {
            plugin: id.clone(),
            reason: "bad frame".to_string(),
            stderr: Vec::new(),
        };
        assert_eq!(supervise_stage(&malformed), LifecycleStage::Call);
        let restart = supervise::SuperviseError::RestartBudgetExhausted {
            plugin: id,
            attempts: 3,
            last: Box::new(timeout),
        };
        assert_eq!(supervise_stage(&restart), LifecycleStage::Restart);
    }

    #[test]
    fn recovery_member_reads_backup_and_staging_tags() {
        assert_eq!(recovery_member("alpha"), "alpha");
        assert_eq!(recovery_member("alpha.1234"), "alpha");
        assert_eq!(recovery_member(".tarball-beta.42"), "beta");
        assert_eq!(recovery_member(".cargobuild-gamma.7"), "gamma");
        assert_eq!(recovery_member(".preextract-delta.1"), "delta");
        assert_eq!(recovery_member(".rollback-eps.2"), "eps");
        assert_eq!(recovery_member(".gitfetch-zeta.3"), "zeta");
        assert_eq!(recovery_member("odd-name"), "odd-name");
        assert_eq!(recovery_member(""), "");
    }
}
