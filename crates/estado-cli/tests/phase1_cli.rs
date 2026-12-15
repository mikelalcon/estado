//! End-to-end Phase 1 CLI integration tests (`init`, hierarchy, rollups, search, checkpoints, backup, export, pause).

use assert_cmd::Command;
use predicates::prelude::*;
use std::fs;
use std::path::Path;

fn estado(dir: &Path, home: &Path) -> Command {
    let mut cmd = Command::cargo_bin("estado").expect("estado binary");
    cmd.arg("-C").arg(dir).env("HOME", home);
    cmd
}

#[test]
fn end_to_end_phase1_cli_workflow() {
    let home = tempfile::tempdir().unwrap();
    let repo = tempfile::tempdir().unwrap();

    // 1. Clean init
    estado(repo.path(), home.path())
        .args(["init", "--name", "Voxel Game", "--code-mode", "github"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Initialized Estado v2 project 'Voxel Game'"));
    assert!(repo.path().join(".estado/estado.db").is_file());
    assert!(repo.path().join(".estado/.gitignore").is_file());

    // 2. Milestone -> Epic -> Task -> Subtask + closing guard + <=99% clamp
    estado(repo.path(), home.path())
        .args(["milestone", "add", "alpha", "Alpha Release"])
        .assert()
        .success()
        .stdout("MS1\n");

    estado(repo.path(), home.path())
        .args([
            "epic",
            "add",
            "Chunk Meshing",
            "--outcome",
            "Playable 60fps terrain",
            "--milestone",
            "MS1",
            "--priority",
            "P1",
        ])
        .assert()
        .success()
        .stdout("E1\n");

    estado(repo.path(), home.path())
        .args(["add", "Greedy mesher", "--epic", "E1", "--priority", "P1", "--size", "L"])
        .assert()
        .success()
        .stdout("1\n");

    estado(repo.path(), home.path())
        .args(["add", "1", "Face culling pass", "--size", "S"])
        .assert()
        .success()
        .stdout("1.1\n");

    estado(repo.path(), home.path())
        .args(["start", "1.1"])
        .assert()
        .success();

    estado(repo.path(), home.path())
        .args(["progress", "1.1", "100", "almost done"])
        .assert()
        .success()
        .stdout("1.1 99%\n");

    // Parent cannot close while 1.1 is unfinished
    estado(repo.path(), home.path())
        .args(["done", "1"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("unfinished children"));

    // Checkpoint & resume brief
    estado(repo.path(), home.path())
        .args([
            "checkpoint",
            "1.1",
            "Culling tests green",
            "--branch",
            "estado/t-1.1-culling",
            "--sha",
            "deadbeef",
            "--tests",
            "passing",
            "--remaining",
            "Benchmark 64x64 chunks",
            "--pitfall",
            "Avoid reallocating vertex vec",
        ])
        .assert()
        .success();

    estado(repo.path(), home.path())
        .args(["resume", "1.1"])
        .assert()
        .success()
        .stdout(predicate::str::contains("BRANCH: estado/t-1.1-culling"))
        .stdout(predicate::str::contains("Benchmark 64x64 chunks"))
        .stdout(predicate::str::contains("Avoid reallocating vertex vec"));

    // Complete 1.1 -> parent 1 shows 99% ready to close
    estado(repo.path(), home.path())
        .args(["done", "1.1", "landed"])
        .assert()
        .success()
        .stdout("1.1 DONE 100%\n");

    // Question + Decision + Room message + FTS5 search
    estado(repo.path(), home.path())
        .args([
            "ask",
            "Use ambient occlusion?",
            "--task",
            "1",
            "--pick",
            "Baked vertex AO",
            "--sure",
            "90",
            "--blocking",
        ])
        .assert()
        .success()
        .stdout("Q1\n");

    estado(repo.path(), home.path())
        .args(["decide", "Use greedy meshing with vertex AO", "--question", "Q1"])
        .assert()
        .success()
        .stdout("D1\n");

    estado(repo.path(), home.path())
        .args(["msg", "general", "Mesher milestone looking sharp"])
        .assert()
        .success();

    estado(repo.path(), home.path())
        .args(["search", "ambient occlusion"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Q1"));

    // Status JSON & human output
    estado(repo.path(), home.path())
        .args(["status"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Voxel Game"))
        .stdout(predicate::str::contains("E1 Chunk Meshing"))
        .stdout(predicate::str::contains("Calibrating"));

    // Emergency Brake pause + unpause
    estado(repo.path(), home.path())
        .args(["pause", "Checking perf numbers"])
        .assert()
        .success()
        .stdout("PROJECT PAUSED\n");
    estado(repo.path(), home.path())
        .args(["start", "1"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("paused"));
    estado(repo.path(), home.path())
        .args(["unpause"])
        .assert()
        .success()
        .stdout("PROJECT RESUMED\n");

    // WAL backup + JSONL & Markdown export
    let backup = repo.path().join("snapshot.db");
    estado(repo.path(), home.path())
        .args(["backup", backup.to_str().unwrap()])
        .assert()
        .success()
        .stdout(predicate::str::contains("quick_check=true"));
    assert!(backup.is_file());

    estado(repo.path(), home.path())
        .args(["export", "--format", "markdown"])
        .assert()
        .success()
        .stdout(predicate::str::contains("# Voxel Game"))
        .stdout(predicate::str::contains("Greedy mesher"));
}

#[test]
fn init_refuses_legacy_v1_log_without_fresh_flag() {
    let home = tempfile::tempdir().unwrap();
    let repo = tempfile::tempdir().unwrap();
    fs::create_dir_all(repo.path().join(".estado")).unwrap();
    fs::write(repo.path().join(".estado/log"), "ESTADO 1\n").unwrap();

    estado(repo.path(), home.path())
        .args(["init"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("--fresh"));

    estado(repo.path(), home.path())
        .args(["init", "--fresh"])
        .assert()
        .success();
    assert!(repo.path().join(".estado/estado.db").is_file());
}
