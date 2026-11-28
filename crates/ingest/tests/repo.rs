//! S4.1: a local repository, mapped to services, with its commit and the places that hold secrets.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};
use std::process::Command;

use ingest::manifest::parse_compose;
use ingest::repo::{Mapping, RepoError, scan};
use tempfile::TempDir;

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args([
            "-c",
            "user.email=t@example.com",
            "-c",
            "user.name=t",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

fn write(root: &Path, rel: &str, text: &str) {
    let p = root.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, text).unwrap();
}

const COMPOSE: &str = "services:
  checkout:
    build:
      context: ./
      dockerfile: ${CHECKOUT_DOCKERFILE}
  payment:
    build:
      context: ./
      dockerfile: ./src/payment/Dockerfile
  billing:
    build: ./services/billing
  ghost:
    build:
      context: ./
      dockerfile: ${GHOST_DOCKERFILE}
  redis:
    image: redis
";

const FAKE_KEY: &str = "sk-proj-FAKEFAKEFAKEFAKE1234567890";

struct Repo {
    dir: TempDir,
    commit: String,
}

fn repo() -> Repo {
    let dir = TempDir::new().unwrap();
    let r = dir.path();
    git(r, &["init", "-q"]);
    write(r, "compose.yaml", COMPOSE);
    write(r, "src/checkout/Dockerfile", "FROM scratch\n");
    write(
        r,
        "src/checkout/main.go",
        &format!("package main\nconst k = \"{FAKE_KEY}\"\n"),
    );
    write(r, "src/payment/Dockerfile", "FROM scratch\n");
    write(r, "src/payment/index.js", "// clean\n");
    write(r, "services/billing/app.py", "print('x')\n");
    write(r, "src/orphan/Dockerfile", "FROM scratch\n");
    write(r, "src/shared/lib.go", "package shared\n");
    write(
        r,
        ".env",
        &format!("API_KEY={FAKE_KEY}\nOTHER_SECRET=hunter2hunter2\n"),
    );
    git(r, &["add", "-A"]);
    git(r, &["commit", "-q", "-m", "one"]);
    let commit = git(r, &["rev-parse", "HEAD"]);
    Repo { dir, commit }
}

fn compose() -> Vec<ingest::manifest::ComposeFile> {
    vec![parse_compose(COMPOSE, "compose.yaml").unwrap()]
}

#[test]
fn the_commit_is_recorded() {
    let r = repo();
    let s = scan(r.dir.path(), &compose()).unwrap();
    assert_eq!(s.commit, r.commit);
    assert_eq!(s.commit.len(), 40);
    assert!(!s.dirty);
}

#[test]
fn uncommitted_changes_are_reported_because_facts_would_not_match_the_commit() {
    let r = repo();
    write(
        r.dir.path(),
        "src/checkout/main.go",
        "package main\n// edited\n",
    );
    assert!(scan(r.dir.path(), &compose()).unwrap().dirty);
}

#[test]
fn a_directory_that_is_not_a_git_checkout_is_refused() {
    let dir = TempDir::new().unwrap();
    write(dir.path(), "a.go", "package a\n");
    let err = scan(dir.path(), &compose()).unwrap_err();
    assert!(matches!(err, RepoError::NotAGitRepository { .. }), "{err}");
    assert!(err.to_string().contains("commit"), "{err}");
    let err = scan(&dir.path().join("missing"), &compose()).unwrap_err();
    assert!(matches!(err, RepoError::NotADirectory { .. }), "{err}");
}

#[test]
fn services_map_to_directories_by_dockerfile_context_or_name_and_say_how() {
    let r = repo();
    let s = scan(r.dir.path(), &compose()).unwrap();
    let by = |n: &str| {
        s.services
            .iter()
            .find(|m| m.service == n)
            .unwrap_or_else(|| panic!("{n} not mapped"))
    };
    // A literal Dockerfile path names the directory outright.
    assert_eq!(
        (by("payment").dir.as_str(), by("payment").how),
        ("src/payment", Mapping::Dockerfile)
    );
    // A literal build context does too.
    assert_eq!(
        (by("billing").dir.as_str(), by("billing").how),
        ("services/billing", Mapping::BuildContext)
    );
    // The context is `./` and the Dockerfile path is an unresolved variable: matched by directory
    // name, and recorded as such.
    assert_eq!(
        (by("checkout").dir.as_str(), by("checkout").how),
        ("src/checkout", Mapping::DirectoryName)
    );
    assert!(
        by("checkout").note.contains("CHECKOUT_DOCKERFILE"),
        "{}",
        by("checkout").note
    );
}

#[test]
fn what_cannot_be_mapped_is_listed_not_dropped() {
    let r = repo();
    let s = scan(r.dir.path(), &compose()).unwrap();
    // Directories under src/ that no service claims.
    assert_eq!(s.unmapped_dirs, ["src/orphan", "src/shared"]);
    // Services with no code directory (an image-only service, or a name matching nothing).
    assert_eq!(s.services_without_code, ["ghost", "redis"]);
}

#[test]
fn secrets_are_located_by_file_and_line_and_never_returned() {
    let r = repo();
    let s = scan(r.dir.path(), &compose()).unwrap();
    assert_eq!(s.secrets.len(), 1, "{:?}", s.secrets);
    let hit = &s.secrets[0];
    assert_eq!(
        (hit.file.as_str(), hit.line, hit.end_line, hit.kind),
        ("src/checkout/main.go", 2, 2, "api-key")
    );
    assert!(
        !format!("{s:?}").contains("FAKEFAKEFAKE"),
        "a secret value must not appear in the result"
    );
}

#[test]
fn an_env_file_is_never_read_only_listed_as_skipped() {
    let r = repo();
    let s = scan(r.dir.path(), &compose()).unwrap();
    assert_eq!(s.skipped, [".env"]);
    assert!(s.secrets.iter().all(|h| h.file != ".env"));
    assert!(!format!("{s:?}").contains("hunter2"));
}

#[test]
fn git_internals_and_oversized_or_binary_files_are_not_scanned() {
    let r = repo();
    write(
        r.dir.path(),
        "big.txt",
        &format!("{}\n{FAKE_KEY}\n", "x".repeat(2 * 1024 * 1024)),
    );
    std::fs::write(r.dir.path().join("blob.bin"), [0u8, 159, 146, 150, 0]).unwrap();
    write(
        r.dir.path(),
        "node_modules/dep/index.js",
        &format!("const k='{FAKE_KEY}'"),
    );
    let s = scan(r.dir.path(), &compose()).unwrap();
    assert!(
        s.secrets.iter().all(|h| h.file == "src/checkout/main.go"),
        "{:?}",
        s.secrets
    );
}

#[test]
fn a_private_key_block_is_located_at_its_first_line() {
    let r = repo();
    write(
        r.dir.path(),
        "src/payment/key.pem.txt",
        "intro\n-----BEGIN RSA PRIVATE KEY-----\nMIIFAKEFAKEFAKE0123456789\n-----END RSA PRIVATE KEY-----\n",
    );
    let s = scan(r.dir.path(), &compose()).unwrap();
    let hit = s
        .secrets
        .iter()
        .find(|h| h.file == "src/payment/key.pem.txt")
        .unwrap();
    // The whole block is recorded: it starts on line 2 and ends on line 4.
    assert_eq!((hit.line, hit.end_line, hit.kind), (2, 4, "private-key"));
}

fn fixture() -> PathBuf {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/otel-demo");
    assert!(
        p.join("repo/compose.yaml").exists(),
        "the demo repository is missing: run scripts/fetch-fixture.sh $(cat fixtures/otel-demo/COMMIT)"
    );
    p
}

#[test]
fn on_the_fixture_the_commit_is_the_pinned_one_and_the_key_services_have_code() {
    let root = fixture();
    let repo = root.join("repo");
    let read = |f: &str| std::fs::read_to_string(repo.join(f)).unwrap();
    let files = [
        parse_compose(&read("compose.yaml"), "compose.yaml").unwrap(),
        parse_compose(&read("compose.full.yaml"), "compose.full.yaml").unwrap(),
    ];
    let s = scan(&repo, &files).unwrap();
    assert_eq!(
        s.commit,
        std::fs::read_to_string(root.join("COMMIT")).unwrap().trim()
    );
    let key: serde_yaml_ng::Value =
        serde_yaml_ng::from_str(&std::fs::read_to_string(root.join("answer-key.yaml")).unwrap())
            .unwrap();
    for svc in key["services"].as_sequence().unwrap() {
        let name = svc.as_str().unwrap();
        let m = s
            .services
            .iter()
            .find(|m| m.service == name)
            .unwrap_or_else(|| panic!("{name} has no code directory"));
        assert!(repo.join(&m.dir).is_dir(), "{name}: {}", m.dir);
    }
    let dir = |n: &str| {
        s.services
            .iter()
            .find(|m| m.service == n)
            .unwrap()
            .dir
            .clone()
    };
    assert_eq!(dir("checkout"), "src/checkout");
    assert_eq!(dir("payment"), "src/payment");
    assert_eq!(dir("fraud-detection"), "src/fraud-detection");
    // The unmapped directories are listed, and none of them is a service the key names.
    assert!(!s.unmapped_dirs.is_empty());
    assert!(
        s.unmapped_dirs
            .iter()
            .all(|d| d != "src/checkout" && d != "src/payment")
    );
    // The demo's `.env` is skipped, not read.
    assert!(s.skipped.iter().any(|f| f == ".env"));
}

#[test]
fn what_could_not_be_scanned_is_listed_with_the_reason() {
    let r = repo();
    write(
        r.dir.path(),
        "big.txt",
        &format!("{}\n", "x".repeat(2 * 1024 * 1024)),
    );
    std::fs::write(r.dir.path().join("blob.bin"), [0u8, 159, 146, 150, 0]).unwrap();
    let s = scan(r.dir.path(), &compose()).unwrap();
    let reason = |f: &str| s.unscanned.iter().find(|(p, _)| p == f).map(|(_, r)| *r);
    assert_eq!(reason("big.txt"), Some("too large"));
    assert_eq!(reason("blob.bin"), Some("not UTF-8 text"));
}

#[test]
fn a_directory_called_dot_env_is_not_opened_either() {
    let dir = TempDir::new().unwrap();
    git(dir.path(), &["init", "-q"]);
    write(
        dir.path(),
        ".env/lib/site.py",
        &format!("KEY = '{FAKE_KEY}'\n"),
    );
    write(dir.path(), "a.go", "package a\n");
    git(dir.path(), &["add", "-A"]);
    git(dir.path(), &["commit", "-q", "-m", "one"]);
    let s = scan(dir.path(), &compose()).unwrap();
    assert!(s.skipped.contains(&".env".to_owned()));
    assert!(
        s.secrets.iter().all(|h| !h.file.starts_with(".env")),
        "{:?}",
        s.secrets
    );
}

#[test]
fn a_subdirectory_of_a_repository_is_refused_because_its_paths_would_not_resolve() {
    let r = repo();
    let err = scan(&r.dir.path().join("src"), &compose()).unwrap_err();
    assert!(
        matches!(err, RepoError::NotTheRepositoryRoot { .. }),
        "{err}"
    );
    std::fs::create_dir_all(r.dir.path().join("plain")).unwrap();
    assert!(scan(&r.dir.path().join("plain"), &compose()).is_err());
}

#[test]
fn a_repository_with_no_commits_is_refused_with_that_reason() {
    let dir = TempDir::new().unwrap();
    git(dir.path(), &["init", "-q"]);
    write(dir.path(), "a.go", "package a\n");
    let err = scan(dir.path(), &compose()).unwrap_err();
    assert!(matches!(err, RepoError::NoCommits { .. }), "{err}");
}

#[test]
fn a_repository_config_cannot_make_the_scan_run_a_command() {
    use std::os::unix::fs::PermissionsExt;
    let r = repo();
    let marker = r.dir.path().join("pwned.txt");
    let script = r.dir.path().join("fsmonitor.sh");
    std::fs::write(
        &script,
        format!("#!/bin/sh\ntouch '{}'\nexit 0\n", marker.display()),
    )
    .unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    git(
        r.dir.path(),
        &["config", "core.fsmonitor", script.to_str().unwrap()],
    );
    scan(r.dir.path(), &compose()).unwrap();
    assert!(!marker.exists(), "the repository's fsmonitor command ran");
}

#[test]
fn compose_paths_that_climb_out_of_the_repository_map_nothing() {
    let r = repo();
    let hostile = parse_compose(
        "services:\n  evil:\n    build:\n      context: ../../../../etc\n      dockerfile: /etc/passwd\n  evil2:\n    build: /etc\n",
        "compose.yaml",
    )
    .unwrap();
    let s = scan(r.dir.path(), &[hostile]).unwrap();
    assert!(s.services.is_empty(), "{:?}", s.services);
    assert_eq!(s.services_without_code, ["evil", "evil2"]);
}

#[test]
fn an_unreadable_directory_is_reported_and_does_not_stop_the_scan() {
    use std::os::unix::fs::PermissionsExt;
    let r = repo();
    let locked = r.dir.path().join("locked");
    std::fs::create_dir_all(&locked).unwrap();
    std::fs::write(locked.join("a.txt"), "x").unwrap();
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
    let result = scan(r.dir.path(), &compose());
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
    let s = result.unwrap();
    assert!(
        s.unscanned
            .iter()
            .any(|(p, why)| p == "locked" && *why == "unreadable directory"),
        "{:?}",
        s.unscanned
    );
    assert!(s.secrets.iter().any(|h| h.file == "src/checkout/main.go"));
}
