//! Declarative Harnesses, Layered Compiler, Scope Matcher & Presets (Phase 4b / 81).
//!
//! Enforces:
//! - 4 policy layers: `org_baseline (locked=true)` -> `server_preset` -> `repo_yaml` -> `project_db`.
//! - Locked org baseline anti-weakening invariant: lower layers may only tighten
//!   (add gates, raise independence level, lower retry cap, widen scope), never weaken or drop.
//! - Q60: `auto_complete_on_pass = true` by default; `pr_merge` supports configurable `MergeTrigger`
//!   and is strictly valid ONLY on `task` | `subtask` (validator rejects `epic` | `milestone`).
//! - Globset + metadata scope matching across `entity_kinds`, `path_globs`, `area_tags`,
//!   `min_priority`, and `min_size`.

use crate::domain::{Task, TaskSize};
use globset::{Glob, GlobSetBuilder};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::str::FromStr;

fn default_one() -> u32 {
    1
}

fn default_true() -> bool {
    true
}

fn default_max_retries() -> u32 {
    3
}

/// Precedence-ordered harness policy layers (0 = highest authority).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PolicyLayer {
    OrgBaseline,
    ServerPreset,
    RepoYaml,
    ProjectDb,
}

impl PolicyLayer {
    pub const ALL: &'static [PolicyLayer] = &[
        Self::OrgBaseline,
        Self::ServerPreset,
        Self::RepoYaml,
        Self::ProjectDb,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::OrgBaseline => "org_baseline",
            Self::ServerPreset => "server_preset",
            Self::RepoYaml => "repo_yaml",
            Self::ProjectDb => "project_db",
        }
    }

    /// Lower number = higher authority (`OrgBaseline` is compiled first and can lock invariants).
    pub const fn precedence(self) -> u8 {
        match self {
            Self::OrgBaseline => 0,
            Self::ServerPreset => 1,
            Self::RepoYaml => 2,
            Self::ProjectDb => 3,
        }
    }
}

impl FromStr for PolicyLayer {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "org_baseline" => Ok(Self::OrgBaseline),
            "server_preset" | "server_template" => Ok(Self::ServerPreset),
            "repo_yaml" => Ok(Self::RepoYaml),
            "project_db" => Ok(Self::ProjectDb),
            _ => Err(format!(
                "invalid policy layer {s:?} (expected org_baseline, server_preset, repo_yaml, project_db)"
            )),
        }
    }
}

/// Built-in declarative harness presets.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HarnessPreset {
    Minimal,
    SoloSubagentReview,
    CrossToolAdversarial,
    #[serde(alias = "multi_specialist")]
    AutonomousSpecialists,
    RiskTiered,
    TeamPeerReview,
}

impl HarnessPreset {
    pub const ALL: &'static [HarnessPreset] = &[
        Self::Minimal,
        Self::SoloSubagentReview,
        Self::CrossToolAdversarial,
        Self::AutonomousSpecialists,
        Self::RiskTiered,
        Self::TeamPeerReview,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Minimal => "minimal",
            Self::SoloSubagentReview => "solo_subagent_review",
            Self::CrossToolAdversarial => "cross_tool_adversarial",
            Self::AutonomousSpecialists => "autonomous_specialists",
            Self::RiskTiered => "risk_tiered",
            Self::TeamPeerReview => "team_peer_review",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Minimal => "Minimal",
            Self::SoloSubagentReview => "Solo Subagent Review",
            Self::CrossToolAdversarial => "Cross-Tool Adversarial",
            Self::AutonomousSpecialists => "Autonomous Specialists",
            Self::RiskTiered => "Risk-Tiered",
            Self::TeamPeerReview => "Team Peer Review",
        }
    }

    pub const fn is_autonomous(self) -> bool {
        !matches!(self, Self::TeamPeerReview)
    }

    pub const fn is_recommended(self) -> bool {
        matches!(self, Self::RiskTiered)
    }

    pub const fn description(self) -> &'static str {
        match self {
            Self::Minimal => "Fast stack-detected deterministic tests before task completion.",
            Self::SoloSubagentReview => {
                "Deterministic tests plus an independent distinct-session read-only subagent review."
            }
            Self::CrossToolAdversarial => {
                "Deterministic tests plus cross-tool adversarial review (e.g. Codex writes, Claude reviews)."
            }
            Self::AutonomousSpecialists => {
                "Fully autonomous deterministic tests + parallel security, reliability & architecture specialist review with auto fix-subtasks (no forced human gate)."
            }
            Self::RiskTiered => {
                "Token-smart path-aware pipeline: fast checks on docs/XS, independent review on code, and security/reliability specialists on sensitive paths."
            }
            Self::TeamPeerReview => {
                "Deterministic CI, distinct-owner peer review, and small-PR merge gate on tasks/subtasks."
            }
        }
    }
}

impl FromStr for HarnessPreset {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "minimal" => Ok(Self::Minimal),
            "solo_subagent_review" | "solo_subagent" => Ok(Self::SoloSubagentReview),
            "cross_tool_adversarial" => Ok(Self::CrossToolAdversarial),
            "autonomous_specialists" | "multi_specialist" => Ok(Self::AutonomousSpecialists),
            "risk_tiered" => Ok(Self::RiskTiered),
            "team_peer_review" => Ok(Self::TeamPeerReview),
            _ => Err(format!(
                "invalid harness preset {s:?} (expected minimal, solo_subagent_review, cross_tool_adversarial, autonomous_specialists, risk_tiered, team_peer_review)"
            )),
        }
    }
}

/// Reviewer independence requirement (`distinct_session < distinct_tool < distinct_owner`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IndependenceLevel {
    #[default]
    DistinctSession,
    DistinctTool,
    DistinctOwner,
}

impl IndependenceLevel {
    pub const fn rank(self) -> u8 {
        match self {
            Self::DistinctSession => 1,
            Self::DistinctTool => 2,
            Self::DistinctOwner => 3,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::DistinctSession => "distinct_session",
            Self::DistinctTool => "distinct_tool",
            Self::DistinctOwner => "distinct_owner",
        }
    }
}

impl FromStr for IndependenceLevel {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "distinct_session" => Ok(Self::DistinctSession),
            "distinct_tool" => Ok(Self::DistinctTool),
            "distinct_owner" => Ok(Self::DistinctOwner),
            _ => Err(format!("invalid independence level: {s:?}")),
        }
    }
}

/// Configurable PR merge trigger for `pr_merge` gates (Q60).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MergeTrigger {
    #[default]
    Manual,
    AutoAfterCi,
    AutoAfterPeerReview,
    HumanApprovalThenAutoMerge,
}

impl MergeTrigger {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Manual => "manual",
            Self::AutoAfterCi => "auto_after_ci",
            Self::AutoAfterPeerReview => "auto_after_peer_review",
            Self::HumanApprovalThenAutoMerge => "human_approval_then_auto_merge",
        }
    }

    /// Strictness ordering for locked org baseline anti-weakening checks.
    pub const fn strictness_rank(self) -> u8 {
        match self {
            Self::AutoAfterCi => 1,
            Self::AutoAfterPeerReview => 2,
            Self::HumanApprovalThenAutoMerge => 3,
            Self::Manual => 4,
        }
    }
}

impl FromStr for MergeTrigger {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "manual" => Ok(Self::Manual),
            "auto_after_ci" => Ok(Self::AutoAfterCi),
            "auto_after_peer_review" => Ok(Self::AutoAfterPeerReview),
            "human_approval_then_auto_merge" => Ok(Self::HumanApprovalThenAutoMerge),
            _ => Err(format!("invalid merge trigger: {s:?}")),
        }
    }
}

/// The 5 declarative harness quality gate kinds.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum GateKind {
    DeterministicCheck {
        #[serde(default)]
        commands: Vec<String>,
        #[serde(default)]
        require_github_ci: bool,
    },
    IndependentReview {
        #[serde(default)]
        independence: IndependenceLevel,
        #[serde(default)]
        require_subagent_ro: bool,
    },
    SpecialistPipeline {
        specialists: Vec<String>,
        #[serde(default = "default_true")]
        spawn_fix_subtasks: bool,
    },
    HumanApproval {
        #[serde(default = "default_one")]
        min_approvals: u32,
        #[serde(default)]
        require_project_admin: bool,
    },
    PrMerge {
        #[serde(default)]
        trigger: MergeTrigger,
        #[serde(default = "default_true")]
        require_small_pr: bool,
    },
}

impl GateKind {
    pub const fn kind_str(&self) -> &'static str {
        match self {
            Self::DeterministicCheck { .. } => "deterministic_check",
            Self::IndependentReview { .. } => "independent_review",
            Self::SpecialistPipeline { .. } => "specialist_pipeline",
            Self::HumanApproval { .. } => "human_approval",
            Self::PrMerge { .. } => "pr_merge",
        }
    }
}

/// Scope predicate selecting which tasks/subtasks a harness rule applies to.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScopeMatcherSpec {
    /// Target entity kinds (`task`, `subtask`). Empty defaults to `["task", "subtask"]`.
    #[serde(default)]
    pub entity_kinds: Vec<String>,
    /// File path globs matched against `files_touched`. Empty matches all files.
    #[serde(default)]
    pub path_globs: Vec<String>,
    /// Task area tags (case-insensitive any-match). Empty matches all tasks.
    #[serde(default)]
    pub area_tags: Vec<String>,
    /// Minimum urgency priority (`0` = P0 critical, `3` = P3 low; matches `task.priority <= min_priority`).
    #[serde(default)]
    pub min_priority: Option<u8>,
    /// Minimum T-shirt size (`XS`, `S`, `M`, `L`, `XL`; matches `task.size >= min_size`).
    #[serde(default)]
    pub min_size: Option<String>,
}

/// A single declarative harness rule.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HarnessRule {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub scope: ScopeMatcherSpec,
    pub gate: GateKind,
    #[serde(default = "default_true")]
    pub required: bool,
    #[serde(default)]
    pub locked: bool,
}

/// Hard pre-tool execution boundaries compiled into Claude, Codex, and Antigravity (#156).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DenyRulesSpec {
    /// Blocked shell command prefixes/patterns (e.g. `"rm -rf"`, `"git push --force"`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub commands: Vec<String>,
    /// Sensitive file/path globs blocked from reads/edits (e.g. `".env*"`, `"**/.ssh/**"`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub file_globs: Vec<String>,
}

impl DenyRulesSpec {
    pub fn is_empty(&self) -> bool {
        self.commands.is_empty() && self.file_globs.is_empty()
    }
}

/// Optional execution sandbox policy for isolated coding sessions (#156).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SandboxPolicySpec {
    #[serde(default)]
    pub worktree_only: bool,
    #[serde(default)]
    pub strip_host_env: bool,
    /// Optional network posture: `"disabled"`, `"allowlist"`, or `"full"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub network: Option<String>,
}

impl SandboxPolicySpec {
    pub fn is_default(&self) -> bool {
        !self.worktree_only && !self.strip_host_env && self.network.is_none()
    }
}

/// Declarative harness policy specification parsed from YAML or built from a preset.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HarnessPolicySpec {
    #[serde(default = "default_one")]
    pub version: u32,
    #[serde(default = "default_true")]
    pub auto_complete_on_pass: bool,
    #[serde(default = "default_max_retries")]
    pub max_gate_retries: u32,
    #[serde(default)]
    pub rules: Vec<HarnessRule>,
    /// Optional rule IDs that a lower unlocked layer requests to disable.
    /// Attempting to disable a rule locked by a higher layer fails compilation.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub disabled_rules: Vec<String>,
    /// Deterministic pre-tool deny rules compiled by `estado install` (#156).
    #[serde(default, skip_serializing_if = "DenyRulesSpec::is_empty")]
    pub deny_rules: DenyRulesSpec,
    /// Optional sandbox isolation posture (#156).
    #[serde(default, skip_serializing_if = "SandboxPolicySpec::is_default")]
    pub sandbox: SandboxPolicySpec,
}

impl Default for HarnessPolicySpec {
    fn default() -> Self {
        Self {
            version: 1,
            auto_complete_on_pass: true,
            max_gate_retries: 3,
            rules: Vec::new(),
            disabled_rules: Vec::new(),
            deny_rules: DenyRulesSpec::default(),
            sandbox: SandboxPolicySpec::default(),
        }
    }
}

/// Effective compiled harness policy produced from layered compilation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompiledHarness {
    pub version: u32,
    pub auto_complete_on_pass: bool,
    pub max_gate_retries: u32,
    pub rules: Vec<HarnessRule>,
    pub locked_rule_ids: Vec<String>,
    pub locked_max_gate_retries: Option<u32>,
    pub applied_layers: Vec<PolicyLayer>,
    #[serde(default, skip_serializing_if = "DenyRulesSpec::is_empty")]
    pub deny_rules: DenyRulesSpec,
    #[serde(default, skip_serializing_if = "SandboxPolicySpec::is_default")]
    pub sandbox: SandboxPolicySpec,
}

impl Default for CompiledHarness {
    fn default() -> Self {
        Self {
            version: 1,
            auto_complete_on_pass: true,
            max_gate_retries: 3,
            rules: Vec::new(),
            locked_rule_ids: Vec::new(),
            locked_max_gate_retries: None,
            applied_layers: Vec::new(),
            deny_rules: DenyRulesSpec::default(),
            sandbox: SandboxPolicySpec::default(),
        }
    }
}

/// Auto-detect stack-appropriate deterministic verification commands from a project directory.
pub fn detect_stack_commands(root_path: &std::path::Path) -> Vec<String> {
    let mut cmds = Vec::new();
    if root_path.join("Cargo.toml").is_file() {
        cmds.push("cargo test".into());
    }
    if root_path.join("package.json").is_file() {
        cmds.push("npm test".into());
    }
    if root_path.join("pyproject.toml").is_file()
        || root_path.join("pytest.ini").is_file()
        || root_path.join("requirements.txt").is_file()
    {
        cmds.push("pytest".into());
    }
    if root_path.join("go.mod").is_file() {
        cmds.push("go test ./...".into());
    }
    cmds
}

/// Return the built-in declarative policy for a `HarnessPreset`, optionally customizing
/// deterministic test commands using stack auto-detection on `root_path`.
pub fn preset_policy(preset: HarnessPreset) -> HarnessPolicySpec {
    preset_policy_for_root(preset, None)
}

pub fn preset_policy_for_root(
    preset: HarnessPreset,
    root_path: Option<&std::path::Path>,
) -> HarnessPolicySpec {
    let default_task_scope = ScopeMatcherSpec {
        entity_kinds: vec!["task".into(), "subtask".into()],
        ..ScopeMatcherSpec::default()
    };
    let detected = root_path
        .map(detect_stack_commands)
        .filter(|c| !c.is_empty())
        .unwrap_or_else(|| vec!["cargo test".into()]);

    match preset {
        HarnessPreset::Minimal => HarnessPolicySpec {
            version: 1,
            auto_complete_on_pass: true,
            max_gate_retries: 3,
            rules: vec![HarnessRule {
                id: "deterministic-tests".into(),
                name: "Run test suite".into(),
                scope: default_task_scope,
                gate: GateKind::DeterministicCheck {
                    commands: detected,
                    require_github_ci: false,
                },
                required: true,
                locked: false,
            }],
            disabled_rules: Vec::new(),
            ..HarnessPolicySpec::default()
        },
        HarnessPreset::SoloSubagentReview => HarnessPolicySpec {
            version: 1,
            auto_complete_on_pass: true,
            max_gate_retries: 3,
            rules: vec![
                HarnessRule {
                    id: "deterministic-tests".into(),
                    name: "Run test suite".into(),
                    scope: default_task_scope.clone(),
                    gate: GateKind::DeterministicCheck {
                        commands: detected,
                        require_github_ci: false,
                    },
                    required: true,
                    locked: false,
                },
                HarnessRule {
                    id: "subagent-review".into(),
                    name: "Independent subagent review".into(),
                    scope: default_task_scope,
                    gate: GateKind::IndependentReview {
                        independence: IndependenceLevel::DistinctSession,
                        require_subagent_ro: true,
                    },
                    required: true,
                    locked: false,
                },
            ],
            disabled_rules: Vec::new(),
            ..HarnessPolicySpec::default()
        },
        HarnessPreset::CrossToolAdversarial => HarnessPolicySpec {
            version: 1,
            auto_complete_on_pass: true,
            max_gate_retries: 3,
            rules: vec![
                HarnessRule {
                    id: "deterministic-tests".into(),
                    name: "Run test suite".into(),
                    scope: default_task_scope.clone(),
                    gate: GateKind::DeterministicCheck {
                        commands: detected,
                        require_github_ci: false,
                    },
                    required: true,
                    locked: false,
                },
                HarnessRule {
                    id: "cross-tool-review".into(),
                    name: "Cross-tool adversarial review".into(),
                    scope: default_task_scope,
                    gate: GateKind::IndependentReview {
                        independence: IndependenceLevel::DistinctTool,
                        require_subagent_ro: false,
                    },
                    required: true,
                    locked: false,
                },
            ],
            disabled_rules: Vec::new(),
            ..HarnessPolicySpec::default()
        },
        HarnessPreset::AutonomousSpecialists => HarnessPolicySpec {
            version: 1,
            auto_complete_on_pass: true,
            max_gate_retries: 3,
            rules: vec![
                HarnessRule {
                    id: "deterministic-tests".into(),
                    name: "Run test suite".into(),
                    scope: default_task_scope.clone(),
                    gate: GateKind::DeterministicCheck {
                        commands: detected,
                        require_github_ci: false,
                    },
                    required: true,
                    locked: false,
                },
                HarnessRule {
                    id: "specialist-pipeline".into(),
                    name: "Parallel specialist review pipeline".into(),
                    scope: default_task_scope,
                    gate: GateKind::SpecialistPipeline {
                        specialists: vec![
                            "security".into(),
                            "reliability".into(),
                            "architecture".into(),
                        ],
                        spawn_fix_subtasks: true,
                    },
                    required: true,
                    locked: false,
                },
            ],
            disabled_rules: Vec::new(),
            ..HarnessPolicySpec::default()
        },
        HarnessPreset::RiskTiered => HarnessPolicySpec {
            version: 1,
            auto_complete_on_pass: true,
            max_gate_retries: 3,
            rules: vec![
                HarnessRule {
                    id: "deterministic-tests".into(),
                    name: "Run test suite".into(),
                    scope: default_task_scope.clone(),
                    gate: GateKind::DeterministicCheck {
                        commands: detected,
                        require_github_ci: false,
                    },
                    required: true,
                    locked: false,
                },
                HarnessRule {
                    id: "standard-subagent-review".into(),
                    name: "Independent review on S+ tasks".into(),
                    scope: ScopeMatcherSpec {
                        entity_kinds: vec!["task".into(), "subtask".into()],
                        min_size: Some("S".into()),
                        ..ScopeMatcherSpec::default()
                    },
                    gate: GateKind::IndependentReview {
                        independence: IndependenceLevel::DistinctSession,
                        require_subagent_ro: true,
                    },
                    required: true,
                    locked: false,
                },
                HarnessRule {
                    id: "sensitive-path-specialists".into(),
                    name: "Security & reliability specialists on sensitive paths".into(),
                    scope: ScopeMatcherSpec {
                        entity_kinds: vec!["task".into(), "subtask".into()],
                        path_globs: vec![
                            "**/auth/**".into(),
                            "**/migrations/**".into(),
                            "**/security/**".into(),
                            "**/*rbac*".into(),
                            ".github/workflows/**".into(),
                        ],
                        ..ScopeMatcherSpec::default()
                    },
                    gate: GateKind::SpecialistPipeline {
                        specialists: vec!["security".into(), "reliability".into()],
                        spawn_fix_subtasks: true,
                    },
                    required: true,
                    locked: false,
                },
            ],
            disabled_rules: Vec::new(),
            ..HarnessPolicySpec::default()
        },
        HarnessPreset::TeamPeerReview => HarnessPolicySpec {
            version: 1,
            auto_complete_on_pass: true,
            max_gate_retries: 3,
            rules: vec![
                HarnessRule {
                    id: "deterministic-ci".into(),
                    name: "CI deterministic check".into(),
                    scope: default_task_scope.clone(),
                    gate: GateKind::DeterministicCheck {
                        commands: detected,
                        require_github_ci: true,
                    },
                    required: true,
                    locked: false,
                },
                HarnessRule {
                    id: "team-peer-review".into(),
                    name: "Distinct-owner peer review".into(),
                    scope: default_task_scope.clone(),
                    gate: GateKind::IndependentReview {
                        independence: IndependenceLevel::DistinctOwner,
                        require_subagent_ro: false,
                    },
                    required: true,
                    locked: false,
                },
                HarnessRule {
                    id: "small-pr-merge".into(),
                    name: "Small PR merge".into(),
                    scope: default_task_scope,
                    gate: GateKind::PrMerge {
                        trigger: MergeTrigger::Manual,
                        require_small_pr: true,
                    },
                    required: true,
                    locked: false,
                },
            ],
            disabled_rules: Vec::new(),
            ..HarnessPolicySpec::default()
        },
    }
}

/// Validate a declarative harness policy specification.
pub fn validate_policy(spec: &HarnessPolicySpec) -> Result<(), String> {
    if spec.version == 0 {
        return Err("harness policy version must be >= 1".into());
    }
    if spec.max_gate_retries == 0 {
        return Err("max_gate_retries must be >= 1".into());
    }

    let mut seen_ids = HashSet::new();
    for rule in &spec.rules {
        let id = rule.id.trim();
        if id.is_empty() {
            return Err("harness rule id must not be empty".into());
        }
        if !seen_ids.insert(id.to_string()) {
            return Err(format!("duplicate harness rule id: {id:?}"));
        }
        if rule.name.trim().is_empty() {
            return Err(format!("harness rule {id:?} name must not be empty"));
        }

        // Validate scope entity kinds & Q60 pr_merge restriction.
        for kind in &rule.scope.entity_kinds {
            let k = kind.trim().to_ascii_lowercase();
            match k.as_str() {
                "task" | "subtask" | "epic" | "milestone" => {}
                _ => {
                    return Err(format!(
                        "rule {id:?} has invalid entity_kind {kind:?} (expected task, subtask, epic, or milestone)"
                    ));
                }
            }
            if matches!(rule.gate, GateKind::PrMerge { .. })
                && matches!(k.as_str(), "epic" | "milestone")
            {
                return Err(format!(
                    "rule {id:?}: pr_merge gate is strictly valid only on task or subtask (rejected entity_kind {kind:?})"
                ));
            }
        }

        // Validate glob patterns via globset.
        for pat in &rule.scope.path_globs {
            if pat.trim().is_empty() {
                return Err(format!("rule {id:?} contains an empty path_glob"));
            }
            Glob::new(pat)
                .map_err(|e| format!("rule {id:?} has invalid path_glob {pat:?}: {e}"))?;
        }

        if let Some(p) = rule.scope.min_priority
            && p > 3
        {
            return Err(format!(
                "rule {id:?} has invalid min_priority {p} (must be 0..=3)"
            ));
        }

        if let Some(ref sz) = rule.scope.min_size {
            TaskSize::from_str(sz).map_err(|e| format!("rule {id:?} has invalid min_size: {e}"))?;
        }

        // Validate gate-specific configuration.
        match &rule.gate {
            GateKind::DeterministicCheck {
                commands,
                require_github_ci,
            } => {
                if commands.iter().all(|c| c.trim().is_empty()) && !require_github_ci {
                    return Err(format!(
                        "rule {id:?}: deterministic_check requires at least one command or require_github_ci=true"
                    ));
                }
            }
            GateKind::IndependentReview { .. } => {}
            GateKind::SpecialistPipeline { specialists, .. } => {
                if specialists.is_empty() {
                    return Err(format!(
                        "rule {id:?}: specialist_pipeline requires at least one specialist"
                    ));
                }
                let mut seen_specs = HashSet::new();
                for s in specialists {
                    let norm = s.trim().to_ascii_lowercase();
                    if norm.is_empty() {
                        return Err(format!(
                            "rule {id:?}: specialist_pipeline specialist name must not be empty"
                        ));
                    }
                    if !seen_specs.insert(norm.clone()) {
                        return Err(format!(
                            "rule {id:?}: duplicate specialist {norm:?} in specialist_pipeline"
                        ));
                    }
                }
            }
            GateKind::HumanApproval { min_approvals, .. } => {
                if *min_approvals == 0 {
                    return Err(format!(
                        "rule {id:?}: human_approval min_approvals must be >= 1"
                    ));
                }
            }
            GateKind::PrMerge { .. } => {}
        }
    }

    for cmd in &spec.deny_rules.commands {
        if cmd.trim().is_empty() {
            return Err("deny_rules.commands contains an empty command pattern".into());
        }
    }
    for pat in &spec.deny_rules.file_globs {
        if pat.trim().is_empty() {
            return Err("deny_rules.file_globs contains an empty glob pattern".into());
        }
        Glob::new(pat).map_err(|e| format!("deny_rules.file_globs invalid glob {pat:?}: {e}"))?;
    }
    if let Some(ref net) = spec.sandbox.network {
        match net.trim().to_ascii_lowercase().as_str() {
            "disabled" | "allowlist" | "full" => {}
            other => {
                return Err(format!(
                    "invalid sandbox.network {other:?} (expected disabled, allowlist, or full)"
                ));
            }
        }
    }

    Ok(())
}

/// Parse and validate a declarative harness YAML document.
pub fn parse_harness_yaml(yaml: &str) -> Result<HarnessPolicySpec, String> {
    let spec: HarnessPolicySpec =
        serde_yaml_ng::from_str(yaml).map_err(|e| format!("invalid harness YAML: {e}"))?;
    validate_policy(&spec)?;
    Ok(spec)
}

/// Serialize a declarative harness policy specification to YAML.
pub fn to_harness_yaml(spec: &HarnessPolicySpec) -> Result<String, String> {
    validate_policy(spec)?;
    serde_yaml_ng::to_string(spec).map_err(|e| format!("failed to serialize harness YAML: {e}"))
}

fn normalized_entity_kinds(scope: &ScopeMatcherSpec) -> HashSet<String> {
    if scope.entity_kinds.is_empty() {
        HashSet::from(["task".to_string(), "subtask".to_string()])
    } else {
        scope
            .entity_kinds
            .iter()
            .map(|k| k.trim().to_ascii_lowercase())
            .collect()
    }
}

fn ensure_not_weakened(locked: &HarnessRule, candidate: &HarnessRule) -> Result<(), String> {
    if locked.required && !candidate.required {
        return Err(format!(
            "cannot weaken locked rule {:?}: cannot set required=false",
            locked.id
        ));
    }

    if locked.gate.kind_str() != candidate.gate.kind_str() {
        return Err(format!(
            "cannot weaken locked rule {:?}: cannot change gate kind from {} to {}",
            locked.id,
            locked.gate.kind_str(),
            candidate.gate.kind_str()
        ));
    }

    // Scope anti-narrowing checks (narrowing scope would omit tasks covered by locked baseline).
    let locked_kinds = normalized_entity_kinds(&locked.scope);
    let cand_kinds = normalized_entity_kinds(&candidate.scope);
    for k in &locked_kinds {
        if !cand_kinds.contains(k) {
            return Err(format!(
                "cannot weaken locked rule {:?}: cannot drop entity_kind {:?}",
                locked.id, k
            ));
        }
    }

    if locked.scope.path_globs.is_empty() && !candidate.scope.path_globs.is_empty() {
        return Err(format!(
            "cannot weaken locked rule {:?}: cannot narrow unrestricted path_globs",
            locked.id
        ));
    }
    for g in &locked.scope.path_globs {
        if !candidate.scope.path_globs.is_empty() && !candidate.scope.path_globs.contains(g) {
            return Err(format!(
                "cannot weaken locked rule {:?}: cannot remove path_glob {:?}",
                locked.id, g
            ));
        }
    }

    if locked.scope.area_tags.is_empty() && !candidate.scope.area_tags.is_empty() {
        return Err(format!(
            "cannot weaken locked rule {:?}: cannot narrow unrestricted area_tags",
            locked.id
        ));
    }
    let cand_tags: HashSet<String> = candidate
        .scope
        .area_tags
        .iter()
        .map(|t| t.to_ascii_lowercase())
        .collect();
    if !cand_tags.is_empty() {
        for t in &locked.scope.area_tags {
            if !cand_tags.contains(&t.to_ascii_lowercase()) {
                return Err(format!(
                    "cannot weaken locked rule {:?}: cannot remove area_tag {:?}",
                    locked.id, t
                ));
            }
        }
    }

    match (locked.scope.min_priority, candidate.scope.min_priority) {
        (None, Some(p)) => {
            return Err(format!(
                "cannot weaken locked rule {:?}: cannot restrict unrestricted priority to min_priority={p}",
                locked.id
            ));
        }
        (Some(lp), Some(cp)) if cp < lp => {
            return Err(format!(
                "cannot weaken locked rule {:?}: cannot narrow min_priority from P{lp} to P{cp}",
                locked.id
            ));
        }
        _ => {}
    }

    match (&locked.scope.min_size, &candidate.scope.min_size) {
        (None, Some(s)) => {
            return Err(format!(
                "cannot weaken locked rule {:?}: cannot restrict unrestricted size to min_size={s}",
                locked.id
            ));
        }
        (Some(ls), Some(cs)) => {
            let lsz = TaskSize::from_str(ls)?;
            let csz = TaskSize::from_str(cs)?;
            if csz > lsz {
                return Err(format!(
                    "cannot weaken locked rule {:?}: cannot narrow min_size from {ls} to {cs}",
                    locked.id
                ));
            }
        }
        _ => {}
    }

    // Gate-specific anti-weakening checks.
    match (&locked.gate, &candidate.gate) {
        (
            GateKind::DeterministicCheck {
                commands: l_cmds,
                require_github_ci: l_ci,
            },
            GateKind::DeterministicCheck {
                commands: c_cmds,
                require_github_ci: c_ci,
            },
        ) => {
            for cmd in l_cmds {
                if !c_cmds.iter().any(|c| c.trim() == cmd.trim()) {
                    return Err(format!(
                        "cannot weaken locked rule {:?}: cannot remove deterministic command {:?}",
                        locked.id, cmd
                    ));
                }
            }
            if *l_ci && !*c_ci {
                return Err(format!(
                    "cannot weaken locked rule {:?}: cannot disable require_github_ci",
                    locked.id
                ));
            }
        }
        (
            GateKind::IndependentReview {
                independence: l_ind,
                require_subagent_ro: l_ro,
            },
            GateKind::IndependentReview {
                independence: c_ind,
                require_subagent_ro: c_ro,
            },
        ) => {
            if c_ind.rank() < l_ind.rank() {
                return Err(format!(
                    "cannot weaken locked rule {:?}: cannot lower independence from {} to {}",
                    locked.id,
                    l_ind.as_str(),
                    c_ind.as_str()
                ));
            }
            if *l_ro && !*c_ro {
                return Err(format!(
                    "cannot weaken locked rule {:?}: cannot disable require_subagent_ro",
                    locked.id
                ));
            }
        }
        (
            GateKind::SpecialistPipeline {
                specialists: l_specs,
                spawn_fix_subtasks: l_spawn,
            },
            GateKind::SpecialistPipeline {
                specialists: c_specs,
                spawn_fix_subtasks: c_spawn,
            },
        ) => {
            let cand_set: HashSet<String> = c_specs
                .iter()
                .map(|s| s.trim().to_ascii_lowercase())
                .collect();
            for s in l_specs {
                if !cand_set.contains(&s.trim().to_ascii_lowercase()) {
                    return Err(format!(
                        "cannot weaken locked rule {:?}: cannot remove specialist {:?}",
                        locked.id, s
                    ));
                }
            }
            if *l_spawn && !*c_spawn {
                return Err(format!(
                    "cannot weaken locked rule {:?}: cannot disable spawn_fix_subtasks",
                    locked.id
                ));
            }
        }
        (
            GateKind::HumanApproval {
                min_approvals: l_min,
                require_project_admin: l_admin,
            },
            GateKind::HumanApproval {
                min_approvals: c_min,
                require_project_admin: c_admin,
            },
        ) => {
            if c_min < l_min {
                return Err(format!(
                    "cannot weaken locked rule {:?}: cannot lower min_approvals from {l_min} to {c_min}",
                    locked.id
                ));
            }
            if *l_admin && !*c_admin {
                return Err(format!(
                    "cannot weaken locked rule {:?}: cannot disable require_project_admin",
                    locked.id
                ));
            }
        }
        (
            GateKind::PrMerge {
                trigger: l_trig,
                require_small_pr: l_small,
            },
            GateKind::PrMerge {
                trigger: c_trig,
                require_small_pr: c_small,
            },
        ) => {
            if c_trig.strictness_rank() < l_trig.strictness_rank() {
                return Err(format!(
                    "cannot weaken locked rule {:?}: cannot weaken merge trigger from {} to {}",
                    locked.id,
                    l_trig.as_str(),
                    c_trig.as_str()
                ));
            }
            if *l_small && !*c_small {
                return Err(format!(
                    "cannot weaken locked rule {:?}: cannot disable require_small_pr",
                    locked.id
                ));
            }
        }
        _ => {}
    }

    Ok(())
}

/// Compile ordered policy layers into an effective `CompiledHarness`.
///
/// Each tuple is `(PolicyLayer, layer_locked, HarnessPolicySpec)`.
/// Layers are stably sorted by `PolicyLayer::precedence()` (`OrgBaseline` -> `ServerPreset` ->
/// `RepoYaml` -> `ProjectDb`).
///
/// Enforces the locked org baseline invariant: no lower layer may drop or weaken any rule or
/// cap locked by a higher layer.
pub fn compile_layered_policy(
    layers: &[(PolicyLayer, bool, HarnessPolicySpec)],
) -> Result<CompiledHarness, String> {
    if layers.is_empty() {
        return Ok(CompiledHarness::default());
    }

    for (_, _, spec) in layers {
        validate_policy(spec)?;
    }

    let mut ordered: Vec<(PolicyLayer, bool, &HarnessPolicySpec)> = layers
        .iter()
        .map(|(l, locked, spec)| (*l, *locked, spec))
        .collect();
    ordered.sort_by_key(|(l, _, _)| l.precedence());

    let mut version = 1u32;
    let mut auto_complete_on_pass = true;
    let mut max_gate_retries = 3u32;
    let mut locked_max_gate_retries: Option<u32> = None;
    let mut locked_disable_auto_complete = false;
    let mut applied_layers = Vec::with_capacity(ordered.len());

    let mut rule_order: Vec<String> = Vec::new();
    let mut rule_map: HashMap<String, HarnessRule> = HashMap::new();
    let mut locked_rules: HashMap<String, HarnessRule> = HashMap::new();
    let mut deny_commands: Vec<String> = Vec::new();
    let mut deny_globs: Vec<String> = Vec::new();
    let mut sandbox = SandboxPolicySpec::default();

    let net_rank = |mode: Option<&str>| -> u8 {
        match mode.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
            Some("disabled") => 3,
            Some("allowlist") => 2,
            Some("full") => 1,
            _ => 0,
        }
    };

    for (layer, layer_locked, spec) in ordered {
        applied_layers.push(layer);
        version = version.max(spec.version);

        // Monotonically union deny_rules across layers (lower layers may only tighten).
        for cmd in &spec.deny_rules.commands {
            let trimmed = cmd.trim().to_string();
            if !trimmed.is_empty() && !deny_commands.contains(&trimmed) {
                deny_commands.push(trimmed);
            }
        }
        for pat in &spec.deny_rules.file_globs {
            let trimmed = pat.trim().to_string();
            if !trimmed.is_empty() && !deny_globs.contains(&trimmed) {
                deny_globs.push(trimmed);
            }
        }
        sandbox.worktree_only |= spec.sandbox.worktree_only;
        sandbox.strip_host_env |= spec.sandbox.strip_host_env;
        if net_rank(spec.sandbox.network.as_deref()) > net_rank(sandbox.network.as_deref()) {
            sandbox.network = spec
                .sandbox
                .network
                .as_ref()
                .map(|s| s.trim().to_ascii_lowercase());
        }

        // Enforce locked retry cap (lower layers may tighten by lowering, never raise).
        if let Some(cap) = locked_max_gate_retries {
            if spec.max_gate_retries > cap {
                return Err(format!(
                    "layer {} cannot raise max_gate_retries ({}) above locked baseline cap ({cap})",
                    layer.as_str(),
                    spec.max_gate_retries
                ));
            }
            max_gate_retries = spec.max_gate_retries.min(max_gate_retries);
        } else {
            max_gate_retries = spec.max_gate_retries;
        }
        if layer_locked {
            locked_max_gate_retries = Some(match locked_max_gate_retries {
                Some(prev) => prev.min(spec.max_gate_retries),
                None => spec.max_gate_retries,
            });
        }

        // Enforce locked manual-close invariant (`auto_complete_on_pass: false` locked in org baseline).
        if locked_disable_auto_complete && spec.auto_complete_on_pass {
            return Err(format!(
                "layer {} cannot re-enable auto_complete_on_pass when locked baseline disables it",
                layer.as_str()
            ));
        }
        auto_complete_on_pass = spec.auto_complete_on_pass;
        if layer_locked && !spec.auto_complete_on_pass {
            locked_disable_auto_complete = true;
        }

        // Handle explicit `disabled_rules` requests.
        for disabled_id in &spec.disabled_rules {
            if locked_rules.contains_key(disabled_id) {
                return Err(format!(
                    "layer {} cannot drop locked rule {:?}",
                    layer.as_str(),
                    disabled_id
                ));
            }
            rule_map.remove(disabled_id);
            rule_order.retain(|id| id != disabled_id);
        }

        // Merge rules by ID.
        for rule in &spec.rules {
            let effective_locked = layer_locked || rule.locked;
            if let Some(locked_baseline) = locked_rules.get(&rule.id) {
                ensure_not_weakened(locked_baseline, rule)?;
                let mut merged = rule.clone();
                merged.locked = true;
                rule_map.insert(rule.id.clone(), merged.clone());
                // Tighten the locked floor so even lower layers cannot regress past this layer if locked.
                if effective_locked {
                    locked_rules.insert(rule.id.clone(), merged);
                }
            } else {
                let mut merged = rule.clone();
                merged.locked = effective_locked;
                if !rule_map.contains_key(&rule.id) {
                    rule_order.push(rule.id.clone());
                }
                rule_map.insert(rule.id.clone(), merged.clone());
                if effective_locked {
                    locked_rules.insert(rule.id.clone(), merged);
                }
            }
        }
    }

    let rules: Vec<HarnessRule> = rule_order
        .iter()
        .filter_map(|id| rule_map.get(id).cloned())
        .collect();
    let mut locked_rule_ids: Vec<String> = locked_rules.keys().cloned().collect();
    locked_rule_ids.sort();

    Ok(CompiledHarness {
        version,
        auto_complete_on_pass,
        max_gate_retries,
        rules,
        locked_rule_ids,
        locked_max_gate_retries,
        applied_layers,
        deny_rules: DenyRulesSpec {
            commands: deny_commands,
            file_globs: deny_globs,
        },
        sandbox,
    })
}

/// Match all rules in a compiled harness against a task/subtask and its touched file paths.
pub fn match_rules_for_task<'a>(
    compiled: &'a CompiledHarness,
    task: &Task,
    files_touched: &[String],
) -> Vec<&'a HarnessRule> {
    let task_kind = if task.parent_task_id.is_some() {
        "subtask"
    } else {
        "task"
    };

    let mut matched = Vec::new();
    'rules: for rule in &compiled.rules {
        // 1. Entity kind filter (empty defaults to task + subtask).
        if !rule.scope.entity_kinds.is_empty()
            && !rule
                .scope
                .entity_kinds
                .iter()
                .any(|k| k.eq_ignore_ascii_case(task_kind))
        {
            continue;
        }

        // 2. Minimum urgency priority (0 = P0 highest, 3 = P3 lowest).
        if let Some(max_p) = rule.scope.min_priority
            && task.priority > max_p
        {
            continue;
        }

        // 3. Minimum T-shirt size (XS < S < M < L < XL).
        if let Some(ref min_sz_str) = rule.scope.min_size {
            match TaskSize::from_str(min_sz_str) {
                Ok(min_sz) if task.size < min_sz => continue,
                Err(_) => continue,
                Ok(_) => {}
            }
        }

        // 4. Area tags filter (any case-insensitive overlap).
        if !rule.scope.area_tags.is_empty() {
            let has_tag = task.area_tags.iter().any(|t| {
                rule.scope
                    .area_tags
                    .iter()
                    .any(|rt| rt.eq_ignore_ascii_case(t))
            });
            if !has_tag {
                continue;
            }
        }

        // 5. Path glob filter via `globset::GlobSetBuilder`.
        if !rule.scope.path_globs.is_empty() {
            if files_touched.is_empty() {
                continue;
            }
            let mut builder = GlobSetBuilder::new();
            for pat in &rule.scope.path_globs {
                let Ok(glob) = Glob::new(pat) else {
                    continue 'rules;
                };
                builder.add(glob);
            }
            let Ok(globset) = builder.build() else {
                continue;
            };
            if !files_touched.iter().any(|f| globset.is_match(f)) {
                continue;
            }
        }

        matched.push(rule);
    }

    matched
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::TaskStatus;
    use crate::ids::{ProjectId, TaskId};

    fn sample_task(is_subtask: bool, priority: u8, size: TaskSize, area_tags: Vec<&str>) -> Task {
        Task {
            id: TaskId::new(),
            project_id: ProjectId::new(),
            epic_id: None,
            milestone_id: None,
            parent_task_id: if is_subtask {
                Some(TaskId::new())
            } else {
                None
            },
            task_num: 1,
            sub_num: if is_subtask { Some(1) } else { None },
            code: if is_subtask { "1.1".into() } else { "1".into() },
            title: "Sample task".into(),
            description: String::new(),
            status: TaskStatus::InProgress,
            priority,
            size,
            area_tags: area_tags.into_iter().map(String::from).collect(),
            pct: 50,
            status_msg: None,
            stall_reason: None,
            stall_question_id: None,
            assignee_principal_id: None,
            created_by_principal_id: None,
            active_ms_accum: 0,
            blocked_ms_accum: 0,
            pace_drift_level: 0,
            branch: None,
            commit_sha: None,
            pr_url: None,
            no_commit: false,
            review_cycle: 0,
            harness_retry_count: 0,
            completed_at_ms: None,
            deleted_at_ms: None,
            version: 1,
            created_at_ms: 0,
            updated_at_ms: 0,
        }
    }

    #[test]
    fn all_four_presets_parse_roundtrip_and_validate() {
        for &preset in HarnessPreset::ALL {
            let spec = preset_policy(preset);
            assert!(
                validate_policy(&spec).is_ok(),
                "preset {} failed validation",
                preset.as_str()
            );
            assert!(spec.auto_complete_on_pass);
            assert_eq!(spec.max_gate_retries, 3);
            let yaml = to_harness_yaml(&spec).unwrap();
            let reparsed = parse_harness_yaml(&yaml).unwrap();
            assert_eq!(reparsed, spec);
        }
    }

    #[test]
    fn yaml_parser_validates_pr_merge_epic_milestone_globs_and_retries() {
        // Reject pr_merge on epic.
        let bad_epic = r#"
version: 1
rules:
  - id: bad-pr
    name: PR on epic
    scope:
      entity_kinds: [epic]
    gate:
      kind: pr_merge
      trigger: manual
"#;
        let err = parse_harness_yaml(bad_epic).unwrap_err();
        assert!(err.contains("pr_merge"), "unexpected err: {err}");

        // Reject pr_merge on milestone.
        let bad_ms = r#"
version: 1
rules:
  - id: bad-pr-ms
    name: PR on milestone
    scope:
      entity_kinds: [task, milestone]
    gate:
      kind: pr_merge
      trigger: auto_after_ci
"#;
        assert!(parse_harness_yaml(bad_ms).is_err());

        // Accept pr_merge on task + subtask.
        let good_pr = r#"
version: 1
rules:
  - id: ok-pr
    name: Small PR
    scope:
      entity_kinds: [task, subtask]
    gate:
      kind: pr_merge
      trigger: auto_after_peer_review
      require_small_pr: true
"#;
        assert!(parse_harness_yaml(good_pr).is_ok());

        // Reject max_gate_retries == 0.
        let zero_retry = "version: 1\nmax_gate_retries: 0\nrules: []\n";
        assert!(parse_harness_yaml(zero_retry).is_err());

        // Reject invalid glob syntax.
        let bad_glob = r#"
version: 1
rules:
  - id: bad-glob
    name: Invalid glob
    scope:
      path_globs: ["crates/[unclosed"]
    gate:
      kind: deterministic_check
      commands: ["cargo test"]
"#;
        assert!(parse_harness_yaml(bad_glob).is_err());

        // Reject duplicate rule IDs.
        let dup_ids = r#"
version: 1
rules:
  - id: dup
    name: First
    gate:
      kind: deterministic_check
      commands: ["cargo test"]
  - id: dup
    name: Second
    gate:
      kind: human_approval
      min_approvals: 1
"#;
        assert!(parse_harness_yaml(dup_ids).is_err());
    }

    #[test]
    fn locked_org_baseline_cannot_be_weakened_but_can_be_tightened() {
        let org_yaml = r#"
version: 1
auto_complete_on_pass: true
max_gate_retries: 3
rules:
  - id: org-review
    name: Org independent review
    gate:
      kind: independent_review
      independence: distinct_tool
      require_subagent_ro: false
  - id: org-ci
    name: Org CI
    gate:
      kind: deterministic_check
      commands: ["cargo test"]
      require_github_ci: true
"#;
        let org_spec = parse_harness_yaml(org_yaml).unwrap();

        // 1. Weakening independence level (distinct_tool -> distinct_session) MUST fail.
        let weaken_ind = parse_harness_yaml(
            r#"
version: 1
rules:
  - id: org-review
    name: Weaker review
    gate:
      kind: independent_review
      independence: distinct_session
"#,
        )
        .unwrap();
        let err = compile_layered_policy(&[
            (PolicyLayer::OrgBaseline, true, org_spec.clone()),
            (PolicyLayer::ProjectDb, false, weaken_ind),
        ])
        .unwrap_err();
        assert!(err.contains("independence"), "err was: {err}");

        // 2. Dropping a locked rule via disabled_rules or required=false MUST fail.
        let drop_rule = parse_harness_yaml(
            r#"
version: 1
disabled_rules: ["org-ci"]
rules: []
"#,
        )
        .unwrap();
        assert!(
            compile_layered_policy(&[
                (PolicyLayer::OrgBaseline, true, org_spec.clone()),
                (PolicyLayer::ProjectDb, false, drop_rule),
            ])
            .is_err()
        );

        let make_optional = parse_harness_yaml(
            r#"
version: 1
rules:
  - id: org-ci
    name: Optional CI
    required: false
    gate:
      kind: deterministic_check
      commands: ["cargo test"]
      require_github_ci: true
"#,
        )
        .unwrap();
        assert!(
            compile_layered_policy(&[
                (PolicyLayer::OrgBaseline, true, org_spec.clone()),
                (PolicyLayer::ProjectDb, false, make_optional),
            ])
            .is_err()
        );

        // 3. Raising max_gate_retries above locked cap (3 -> 5) MUST fail.
        let raise_retries =
            parse_harness_yaml("version: 1\nmax_gate_retries: 5\nrules: []\n").unwrap();
        assert!(
            compile_layered_policy(&[
                (PolicyLayer::OrgBaseline, true, org_spec.clone()),
                (PolicyLayer::ProjectDb, false, raise_retries),
            ])
            .is_err()
        );

        // 4. Tightening (distinct_tool -> distinct_owner, retry cap 3 -> 2, adding human gate) MUST succeed!
        let tighten = parse_harness_yaml(
            r#"
version: 1
max_gate_retries: 2
rules:
  - id: org-review
    name: Stricter distinct-owner review
    gate:
      kind: independent_review
      independence: distinct_owner
      require_subagent_ro: true
  - id: proj-human
    name: Human signoff
    gate:
      kind: human_approval
      min_approvals: 1
"#,
        )
        .unwrap();
        let compiled = compile_layered_policy(&[
            (PolicyLayer::ProjectDb, false, tighten), // intentionally out of order to verify sorting
            (PolicyLayer::OrgBaseline, true, org_spec),
        ])
        .unwrap();
        assert_eq!(compiled.max_gate_retries, 2);
        assert_eq!(compiled.locked_max_gate_retries, Some(3));
        assert_eq!(compiled.rules.len(), 3);
        assert_eq!(
            compiled.applied_layers,
            vec![PolicyLayer::OrgBaseline, PolicyLayer::ProjectDb]
        );
        let review_rule = compiled
            .rules
            .iter()
            .find(|r| r.id == "org-review")
            .unwrap();
        assert!(review_rule.locked);
        assert_eq!(
            review_rule.gate,
            GateKind::IndependentReview {
                independence: IndependenceLevel::DistinctOwner,
                require_subagent_ro: true,
            }
        );
    }

    #[test]
    fn globset_and_metadata_scope_matching() {
        let yaml = r#"
version: 1
rules:
  - id: auth-security
    name: Auth security gate
    scope:
      entity_kinds: [task]
      path_globs: ["crates/estado-server/src/auth*.rs", "**/rbac.rs"]
      area_tags: ["security", "auth"]
      min_priority: 1
      min_size: M
    gate:
      kind: human_approval
      min_approvals: 1
  - id: subtask-tests
    name: Subtask tests
    scope:
      entity_kinds: [subtask]
    gate:
      kind: deterministic_check
      commands: ["cargo test"]
"#;
        let spec = parse_harness_yaml(yaml).unwrap();
        let compiled = compile_layered_policy(&[(PolicyLayer::RepoYaml, false, spec)]).unwrap();

        // Matching P1 M task with tag `auth` touching rbac.rs.
        let t_match = sample_task(false, 1, TaskSize::M, vec!["auth"]);
        let matched = match_rules_for_task(
            &compiled,
            &t_match,
            &["crates/estado-core/src/rbac.rs".into()],
        );
        assert_eq!(matched.len(), 1);
        assert_eq!(matched[0].id, "auth-security");

        // Wrong priority (P2 > min_priority 1) -> does not match.
        let t_low_prio = sample_task(false, 2, TaskSize::L, vec!["auth"]);
        assert!(
            match_rules_for_task(
                &compiled,
                &t_low_prio,
                &["crates/estado-core/src/rbac.rs".into()]
            )
            .is_empty()
        );

        // Wrong size (S < min_size M) -> does not match.
        let t_small = sample_task(false, 0, TaskSize::S, vec!["security"]);
        assert!(
            match_rules_for_task(
                &compiled,
                &t_small,
                &["crates/estado-server/src/auth.rs".into()]
            )
            .is_empty()
        );

        // Non-matching file glob -> does not match.
        assert!(match_rules_for_task(&compiled, &t_match, &["README.md".into()]).is_empty());

        // Subtask matches only `subtask-tests`.
        let sub = sample_task(true, 0, TaskSize::XL, vec!["security"]);
        let sub_matched = match_rules_for_task(
            &compiled,
            &sub,
            &["crates/estado-server/src/auth.rs".into()],
        );
        assert_eq!(sub_matched.len(), 1);
        assert_eq!(sub_matched[0].id, "subtask-tests");
    }

    #[test]
    fn deny_rules_and_sandbox_parse_validate_and_tighten_monotonically() {
        let org_yaml = r#"
version: 1
deny_rules:
  commands:
    - "rm -rf"
  file_globs:
    - ".env*"
sandbox:
  worktree_only: true
  network: allowlist
rules: []
"#;
        let repo_yaml = r#"
version: 1
deny_rules:
  commands:
    - "git push --force"
    - "rm -rf"
  file_globs:
    - "**/.ssh/**"
sandbox:
  strip_host_env: true
  network: full
rules: []
"#;
        let org = parse_harness_yaml(org_yaml).expect("org yaml");
        let repo = parse_harness_yaml(repo_yaml).expect("repo yaml");
        let compiled = compile_layered_policy(&[
            (PolicyLayer::OrgBaseline, true, org),
            (PolicyLayer::RepoYaml, false, repo),
        ])
        .expect("compile");
        assert_eq!(
            compiled.deny_rules.commands,
            vec!["rm -rf", "git push --force"]
        );
        assert_eq!(compiled.deny_rules.file_globs, vec![".env*", "**/.ssh/**"]);
        assert!(compiled.sandbox.worktree_only);
        assert!(compiled.sandbox.strip_host_env);
        // `full` must NOT weaken `allowlist`!
        assert_eq!(compiled.sandbox.network.as_deref(), Some("allowlist"));

        assert!(parse_harness_yaml("version: 1\nsandbox:\n  network: bogus\nrules: []\n").is_err());
    }
}
