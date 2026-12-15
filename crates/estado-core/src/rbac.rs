//! Pure 2-level RBAC matrix & hard agent-token scope ceiling enforcement.

use crate::domain::PrincipalKind;
use crate::identity::{AgentRoleProfile, CredentialKind, ProjectRole, ServerRole};

/// Hard forbidden scopes that an `est_a_` agent credential may NEVER hold,
/// even when owned by a server `admin`.
pub const AGENT_FORBIDDEN_SCOPES: &[&str] = &[
    "auth:mint",
    "credential:manage",
    "membership:write",
    "connector:secret",
    "decision:human_approve",
    "harness:waive",
    "coordinator:assign",
    "project:delete",
    "server:admin",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    // Server-level
    ServerAdmin,
    PairOwnDevice,
    ManageOwnCredentials,
    // Project-level human admin/member
    ManageProjectMembers,
    ManageConnectorSecrets,
    WaiveHarnessGate,
    EmergencyPause,
    ReassignCoordinator,
    HumanApprovalSignOff,
    JoinOwnByoaAgent,
    // Project-level work & collab
    WriteWorkItems,
    ClaimCodingTask,
    DispatchTasks,
    SubmitReviewVerdict,
    PublishInsights,
    ReadProject,
}

#[derive(Clone, Debug)]
pub struct RbacSubject {
    pub principal_kind: PrincipalKind,
    pub server_role: ServerRole,
    pub credential_kind: CredentialKind,
    pub scopes: Vec<String>,
    pub project_role: Option<ProjectRole>,
    pub owner_project_role: Option<ProjectRole>,
    pub agent_role: Option<AgentRoleProfile>,
}

/// Evaluate whether `subj` is permitted to perform `action`.
///
/// Invariant: an agent's effective permissions are strictly capped at
/// `min(owner's current project_role, agent role_profile ceiling)` and never bypass
/// human-only gates.
pub fn is_allowed(subj: &RbacSubject, action: Action) -> bool {
    let is_agent =
        subj.principal_kind == PrincipalKind::Agent || subj.credential_kind.is_agent_token();
    let is_subagent_ro = subj.credential_kind == CredentialKind::SubagentRo;

    // Subagent read-only tokens can ONLY read.
    if is_subagent_ro {
        return action == Action::ReadProject
            && subj.owner_project_role.is_some();
    }

    match action {
        Action::ServerAdmin => !is_agent && subj.server_role == ServerRole::Admin,
        Action::PairOwnDevice | Action::ManageOwnCredentials => !is_agent,

        Action::ManageProjectMembers
        | Action::ManageConnectorSecrets
        | Action::WaiveHarnessGate => {
            !is_agent && subj.project_role == Some(ProjectRole::ProjectAdmin)
        }

        Action::EmergencyPause
        | Action::ReassignCoordinator
        | Action::HumanApprovalSignOff
        | Action::JoinOwnByoaAgent => {
            !is_agent
                && matches!(
                    subj.project_role,
                    Some(ProjectRole::ProjectAdmin | ProjectRole::Member)
                )
        }

        Action::ReadProject => {
            if is_agent {
                subj.owner_project_role.is_some()
            } else {
                subj.project_role.is_some() || subj.server_role == ServerRole::Admin
            }
        }

        Action::WriteWorkItems => {
            if !is_agent {
                return matches!(
                    subj.project_role,
                    Some(ProjectRole::ProjectAdmin | ProjectRole::Member)
                );
            }
            if !matches!(
                subj.owner_project_role,
                Some(ProjectRole::ProjectAdmin | ProjectRole::Member)
            ) {
                return false;
            }
            matches!(
                subj.agent_role,
                Some(
                    AgentRoleProfile::Coordinator
                        | AgentRoleProfile::Worker
                        | AgentRoleProfile::Generalist
                        | AgentRoleProfile::Reviewer
                )
            ) && has_scope(subj, "agent:work")
        }

        Action::ClaimCodingTask => {
            if !is_agent {
                return matches!(
                    subj.project_role,
                    Some(ProjectRole::ProjectAdmin | ProjectRole::Member)
                );
            }
            if !matches!(
                subj.owner_project_role,
                Some(ProjectRole::ProjectAdmin | ProjectRole::Member)
            ) {
                return false;
            }
            matches!(
                subj.agent_role,
                Some(AgentRoleProfile::Worker | AgentRoleProfile::Generalist)
            ) && has_scope(subj, "agent:work")
        }

        Action::DispatchTasks => {
            if !is_agent {
                return matches!(
                    subj.project_role,
                    Some(ProjectRole::ProjectAdmin | ProjectRole::Member)
                );
            }
            if !matches!(
                subj.owner_project_role,
                Some(ProjectRole::ProjectAdmin | ProjectRole::Member)
            ) {
                return false;
            }
            matches!(
                subj.agent_role,
                Some(AgentRoleProfile::Coordinator | AgentRoleProfile::Generalist)
            ) && has_scope(subj, "agent:work")
        }

        Action::SubmitReviewVerdict => {
            if !is_agent {
                return matches!(
                    subj.project_role,
                    Some(ProjectRole::ProjectAdmin | ProjectRole::Member)
                );
            }
            if !matches!(
                subj.owner_project_role,
                Some(ProjectRole::ProjectAdmin | ProjectRole::Member)
            ) {
                return false;
            }
            matches!(
                subj.agent_role,
                Some(
                    AgentRoleProfile::Coordinator
                        | AgentRoleProfile::Reviewer
                        | AgentRoleProfile::Worker
                        | AgentRoleProfile::Generalist
                )
            ) && has_scope(subj, "agent:work")
        }

        Action::PublishInsights => {
            if !is_agent {
                return matches!(
                    subj.project_role,
                    Some(ProjectRole::ProjectAdmin | ProjectRole::Member)
                );
            }
            if !matches!(
                subj.owner_project_role,
                Some(ProjectRole::ProjectAdmin | ProjectRole::Member)
            ) {
                return false;
            }
            subj.agent_role == Some(AgentRoleProfile::Analyst)
                && has_scope(subj, "insight:write")
        }
    }
}

fn has_scope(subj: &RbacSubject, required: &str) -> bool {
    subj.scopes.iter().any(|s| s == required || s == "*")
}

/// Strip any forbidden scopes when minting an `est_a_` agent token.
pub fn sanitize_agent_scopes(requested: &[String]) -> Vec<String> {
    requested
        .iter()
        .filter(|s| *s != "*" && !AGENT_FORBIDDEN_SCOPES.contains(&s.as_str()))
        .cloned()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agent_cannot_bypass_human_only_or_admin_gates() {
        let admin_owned_worker = RbacSubject {
            principal_kind: PrincipalKind::Agent,
            server_role: ServerRole::User,
            credential_kind: CredentialKind::AgentSession,
            scopes: vec!["project:read".into(), "agent:work".into()],
            project_role: None,
            owner_project_role: Some(ProjectRole::ProjectAdmin),
            agent_role: Some(AgentRoleProfile::Worker),
        };
        assert!(is_allowed(&admin_owned_worker, Action::ClaimCodingTask));
        assert!(!is_allowed(&admin_owned_worker, Action::ServerAdmin));
        assert!(!is_allowed(&admin_owned_worker, Action::HumanApprovalSignOff));
        assert!(!is_allowed(&admin_owned_worker, Action::WaiveHarnessGate));
        assert!(!is_allowed(&admin_owned_worker, Action::ManageConnectorSecrets));
        assert!(!is_allowed(&admin_owned_worker, Action::JoinOwnByoaAgent));
        assert!(!is_allowed(&admin_owned_worker, Action::PublishInsights));
    }

    #[test]
    fn demoting_owner_to_viewer_blocks_agent_writes() {
        let demoted = RbacSubject {
            principal_kind: PrincipalKind::Agent,
            server_role: ServerRole::User,
            credential_kind: CredentialKind::AgentSession,
            scopes: vec!["project:read".into(), "agent:work".into()],
            project_role: None,
            owner_project_role: Some(ProjectRole::Viewer),
            agent_role: Some(AgentRoleProfile::Worker),
        };
        assert!(is_allowed(&demoted, Action::ReadProject));
        assert!(!is_allowed(&demoted, Action::WriteWorkItems));
        assert!(!is_allowed(&demoted, Action::ClaimCodingTask));
    }

    #[test]
    fn analyst_and_subagent_ro_ceilings() {
        let analyst = RbacSubject {
            principal_kind: PrincipalKind::Agent,
            server_role: ServerRole::User,
            credential_kind: CredentialKind::AgentSession,
            scopes: vec![
                "project:read".into(),
                "agent:observe".into(),
                "insight:write".into(),
            ],
            project_role: None,
            owner_project_role: Some(ProjectRole::Member),
            agent_role: Some(AgentRoleProfile::Analyst),
        };
        assert!(is_allowed(&analyst, Action::PublishInsights));
        assert!(!is_allowed(&analyst, Action::ClaimCodingTask));
        assert!(!is_allowed(&analyst, Action::SubmitReviewVerdict));

        let sub_ro = RbacSubject {
            principal_kind: PrincipalKind::Agent,
            server_role: ServerRole::User,
            credential_kind: CredentialKind::SubagentRo,
            scopes: vec!["project:read".into(), "agent:observe".into()],
            project_role: None,
            owner_project_role: Some(ProjectRole::ProjectAdmin),
            agent_role: None,
        };
        assert!(is_allowed(&sub_ro, Action::ReadProject));
        assert!(!is_allowed(&sub_ro, Action::WriteWorkItems));
        assert!(!is_allowed(&sub_ro, Action::ClaimCodingTask));
    }
}
