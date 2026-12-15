import { describe, it } from "node:test";
import assert from "node:assert/strict";
import {
  buildDefaultHarnessPresets,
  getActiveSpecialists,
  getVerificationCommands,
  hasHighPriorityHumanApproval,
  hasSensitivePathHumanApproval,
  hasTestIntegrityGuard,
  HIGH_PRIORITY_RULE_ID,
  normalizeHarnessPresets,
  parseCommandsInput,
  SENSITIVE_PATH_GLOBS,
  SENSITIVE_PATH_RULE_ID,
  serializeHarnessYaml,
  setAutoCompleteOnPass,
  setMaxGateRetries,
  setVerificationCommands,
  TEST_INTEGRITY_RULE_ID,
  toggleHighPriorityHumanApproval,
  toggleSensitivePathHumanApproval,
  toggleSpecialist,
  toggleTestIntegrityGuard,
} from "./harnessBuilder.ts";
import type { HarnessPolicySpec } from "../types/estado.ts";

function baseSpec(): HarnessPolicySpec {
  return buildDefaultHarnessPresets(["cargo test"])[0].spec;
}

describe("harnessBuilder — 6-preset lineup & normalization", () => {
  it("builds all 6 canonical presets with expected autonomy and recommended badge", () => {
    const presets = buildDefaultHarnessPresets(["npm test"]);
    assert.deepEqual(
      presets.map((p) => p.preset),
      [
        "minimal",
        "solo_subagent_review",
        "cross_tool_adversarial",
        "autonomous_specialists",
        "risk_tiered",
        "team_peer_review",
      ],
    );

    const autonomous = presets.find((p) => p.preset === "autonomous_specialists");
    assert.ok(autonomous);
    assert.equal(autonomous.autonomous, true);
    assert.equal(hasSensitivePathHumanApproval(autonomous.spec), false);
    assert.equal(hasHighPriorityHumanApproval(autonomous.spec), false);
    assert.equal(hasTestIntegrityGuard(autonomous.spec), true);
    assert.deepEqual(getActiveSpecialists(autonomous.spec), [
      "security",
      "reliability",
      "architecture",
    ]);
    assert.deepEqual(getVerificationCommands(autonomous.spec), ["npm test"]);

    const riskTiered = presets.find((p) => p.preset === "risk_tiered");
    assert.ok(riskTiered);
    assert.equal(riskTiered.recommended, true);
    assert.equal(riskTiered.autonomous, false);
    assert.equal(hasSensitivePathHumanApproval(riskTiered.spec), true);
  });

  it("normalizes both legacy { id, policy } and new { preset, spec } server payloads", () => {
    const legacy = {
      id: "solo_subagent_review",
      description: "Legacy description",
      policy: baseSpec(),
      yaml: "",
    };
    const modern = {
      preset: "cross_tool_adversarial",
      label: "Custom Cross-Tool",
      description: "Modern description",
      autonomous: true,
      recommended: false,
      spec: baseSpec(),
      yaml: "version: 1\n",
    };

    const normalized = normalizeHarnessPresets([legacy, modern]);
    assert.equal(normalized.length, 2);
    assert.equal(normalized[0].preset, "solo_subagent_review");
    assert.equal(normalized[0].label, "Solo + Subagent Review");
    assert.equal(normalized[0].autonomous, true);
    assert.ok(normalized[0].yaml.includes("deterministic-tests"));

    assert.equal(normalized[1].preset, "cross_tool_adversarial");
    assert.equal(normalized[1].label, "Custom Cross-Tool");
    assert.equal(normalized[1].description, "Modern description");
    assert.equal(normalized[1].autonomous, true);
  });
});

describe("harnessBuilder — composable visual gate toggles", () => {
  it("toggles sensitive-path human approval rule cleanly without mutating input", () => {
    const original = baseSpec();
    assert.equal(hasSensitivePathHumanApproval(original), false);

    const enabled = toggleSensitivePathHumanApproval(original, true);
    assert.equal(hasSensitivePathHumanApproval(original), false);
    assert.equal(hasSensitivePathHumanApproval(enabled), true);

    const rule = enabled.rules.find((r) => r.id === SENSITIVE_PATH_RULE_ID);
    assert.ok(rule);
    assert.equal(rule.gate.kind, "human_approval");
    assert.deepEqual(rule.scope.path_globs, [...SENSITIVE_PATH_GLOBS]);

    // Idempotent second enable
    const enabledTwice = toggleSensitivePathHumanApproval(enabled, true);
    assert.equal(
      enabledTwice.rules.filter((r) => r.id === SENSITIVE_PATH_RULE_ID).length,
      1,
    );

    const disabled = toggleSensitivePathHumanApproval(enabled, false);
    assert.equal(hasSensitivePathHumanApproval(disabled), false);
  });

  it("toggles P0/P1 high-priority human approval rule", () => {
    const original = baseSpec();
    assert.equal(hasHighPriorityHumanApproval(original), false);

    const enabled = toggleHighPriorityHumanApproval(original, true);
    assert.equal(hasHighPriorityHumanApproval(enabled), true);
    const rule = enabled.rules.find((r) => r.id === HIGH_PRIORITY_RULE_ID);
    assert.ok(rule);
    assert.equal(rule.scope.min_priority, 1);
    assert.equal(rule.gate.kind, "human_approval");

    const disabled = toggleHighPriorityHumanApproval(enabled, false);
    assert.equal(hasHighPriorityHumanApproval(disabled), false);
  });

  it("toggles test-integrity guard without colliding with verification commands", () => {
    const original = baseSpec();
    assert.equal(hasTestIntegrityGuard(original), false);

    const enabled = toggleTestIntegrityGuard(original, true);
    assert.equal(hasTestIntegrityGuard(enabled), true);
    assert.ok(enabled.rules.some((r) => r.id === TEST_INTEGRITY_RULE_ID));

    // Updating verification commands preserves the test-integrity guard intact
    const updatedCmds = setVerificationCommands(enabled, [
      "cargo test --workspace",
      "npm test",
    ]);
    assert.equal(hasTestIntegrityGuard(updatedCmds), true);
    assert.deepEqual(getVerificationCommands(updatedCmds), [
      "cargo test --workspace",
      "npm test",
    ]);
    const guardRule = updatedCmds.rules.find(
      (r) => r.id === TEST_INTEGRITY_RULE_ID,
    );
    assert.ok(guardRule && guardRule.gate.kind === "deterministic_check");
    assert.ok(guardRule.gate.commands[0].includes("git diff"));

    const disabled = toggleTestIntegrityGuard(updatedCmds, false);
    assert.equal(hasTestIntegrityGuard(disabled), false);
    assert.deepEqual(getVerificationCommands(disabled), [
      "cargo test --workspace",
      "npm test",
    ]);
  });

  it("toggles specialist chips and removes specialist_pipeline when last chip is cleared", () => {
    let spec = baseSpec();
    assert.deepEqual(getActiveSpecialists(spec), []);

    spec = toggleSpecialist(spec, "security");
    assert.deepEqual(getActiveSpecialists(spec), ["security"]);

    spec = toggleSpecialist(spec, "performance");
    assert.deepEqual(getActiveSpecialists(spec), ["security", "performance"]);

    spec = toggleSpecialist(spec, "security");
    assert.deepEqual(getActiveSpecialists(spec), ["performance"]);

    spec = toggleSpecialist(spec, "performance");
    assert.deepEqual(getActiveSpecialists(spec), []);
    assert.equal(
      spec.rules.some((r) => r.gate.kind === "specialist_pipeline"),
      false,
    );
  });

  it("updates auto_complete_on_pass, clamps max_gate_retries (1..5), and parses command inputs", () => {
    let spec = baseSpec();
    spec = setAutoCompleteOnPass(spec, false);
    assert.equal(spec.auto_complete_on_pass, false);

    assert.equal(setMaxGateRetries(spec, 0).max_gate_retries, 1);
    assert.equal(setMaxGateRetries(spec, 4).max_gate_retries, 4);
    assert.equal(setMaxGateRetries(spec, 99).max_gate_retries, 5);

    assert.deepEqual(
      parseCommandsInput("cargo test, npm test\ncargo clippy\nnpm test"),
      ["cargo test", "npm test", "cargo clippy"],
    );
  });

  it("adds a deterministic-tests rule when setting commands on a policy without one", () => {
    const empty: HarnessPolicySpec = {
      version: 1,
      auto_complete_on_pass: true,
      max_gate_retries: 3,
      rules: [],
    };
    const next = setVerificationCommands(empty, ["pytest -q"]);
    assert.equal(next.rules.length, 1);
    assert.deepEqual(getVerificationCommands(next), ["pytest -q"]);
  });
});

describe("harnessBuilder — YAML serialization", () => {
  it("emits valid, readable YAML with properly quoted globs and shell commands", () => {
    let spec = baseSpec();
    spec = toggleTestIntegrityGuard(spec, true);
    spec = toggleSpecialist(spec, "security");
    spec = toggleSpecialist(spec, "spec-compliance");
    spec = toggleSensitivePathHumanApproval(spec, true);
    spec = toggleHighPriorityHumanApproval(spec, true);
    spec = setAutoCompleteOnPass(spec, true);
    spec = setMaxGateRetries(spec, 4);

    const yaml = serializeHarnessYaml(spec);

    assert.ok(yaml.startsWith("version: 1\n"));
    assert.ok(yaml.includes("auto_complete_on_pass: true\n"));
    assert.ok(yaml.includes("max_gate_retries: 4\n"));
    assert.ok(yaml.includes("- id: deterministic-tests\n"));
    assert.ok(yaml.includes("- id: test-integrity-guard\n"));
    assert.ok(yaml.includes("- id: specialist-pipeline\n"));
    assert.ok(yaml.includes("kind: specialist_pipeline\n"));
    assert.ok(yaml.includes("- spec-compliance\n"));
    assert.ok(yaml.includes("- id: sensitive-path-human-approval\n"));
    // Globs containing `*` must be double-quoted in YAML so they aren't parsed as aliases!
    assert.ok(yaml.includes('- "**/auth/**"\n'));
    assert.ok(yaml.includes('- "**/*rbac*"\n'));
    assert.ok(yaml.includes("- id: high-priority-human-approval\n"));
    assert.ok(yaml.includes("min_priority: 1\n"));
    assert.ok(yaml.includes("kind: human_approval\n"));
  });

  it("handles empty rules cleanly", () => {
    const yaml = serializeHarnessYaml({
      version: 1,
      auto_complete_on_pass: false,
      max_gate_retries: 2,
      rules: [],
    });
    assert.equal(
      yaml,
      "version: 1\nauto_complete_on_pass: false\nmax_gate_retries: 2\nrules: []\n",
    );
  });
});
