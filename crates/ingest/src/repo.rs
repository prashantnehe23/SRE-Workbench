//! Repository ingest (S4.1, R1, R12): a local checkout, tied to the services of the manifests, with
//! the commit its facts will cite and the places that hold secrets.
//!
//! * **Commit.** Every fact from code cites the commit it was read at, so the checkout must be a git
//!   repository. `dirty` says tracked files differ from that commit: facts read from edited files
//!   would not hold at the commit they cite, and the validator (S2.9) reads files at the commit.
//! * **Service mapping.** A compose service maps to a directory by, in order: a literal Dockerfile
//!   path, a literal build context, or the directory named like the service (`src/<service>` or
//!   `<service>`). Compose files usually give the Dockerfile as an unresolved `${VARIABLE}` whose
//!   value is in an environment file; this scan never reads one, so those services are matched by
//!   name and the mapping says so. Directories under `src/` that no service claims are listed
//!   (`unmapped_dirs`), and so are services with no directory (`services_without_code`).
//! * **Secrets.** Every text file is scanned and the *places* that hold secrets are recorded as
//!   file, line and kind, never the value. Environment files (`.env`, `.env.*`) are not opened at
//!   all; they are listed in `skipped`. `.git`, `node_modules` and `target` are not scanned, nor are
//!   files over 1 MiB or that are not UTF-8 text.

use std::collections::BTreeSet;
use std::fmt;
use std::path::{Component, Path};
use std::process::{Command, Stdio};

use sre_core::redact::Redactor;

use crate::manifest::ComposeFile;

/// Largest file that is scanned for secrets.
const MAX_SCAN_BYTES: u64 = 1024 * 1024;
const SKIP_DIRS: [&str; 4] = [".git", "node_modules", "target", ".venv"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RepoError {
    NotADirectory {
        path: String,
    },
    /// Not a git checkout, so there is no commit for facts to cite.
    NotAGitRepository {
        path: String,
    },
    /// The path is inside a git repository but is not its top level. Facts cite paths relative to
    /// the repository root, so scanning a subdirectory would cite paths that do not resolve.
    NotTheRepositoryRoot {
        path: String,
        root: String,
    },
    /// A git repository with no commit yet.
    NoCommits {
        path: String,
    },
    Git {
        message: String,
    },
    Io {
        path: String,
        message: String,
    },
}

impl fmt::Display for RepoError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotADirectory { path } => write!(f, "{path} is not a directory"),
            Self::NotAGitRepository { path } => write!(
                f,
                "{path} is not a git repository: facts from code cite a commit, so the repository must be a git checkout"
            ),
            Self::NotTheRepositoryRoot { path, root } => write!(
                f,
                "{path} is inside the git repository at {root} but is not its top level: scan the repository root, so cited paths resolve at the commit"
            ),
            Self::NoCommits { path } => write!(
                f,
                "{path} is a git repository with no commits yet: facts from code cite a commit"
            ),
            Self::Git { message } => write!(f, "git: {message}"),
            Self::Io { path, message } => write!(f, "{path}: {message}"),
        }
    }
}

impl std::error::Error for RepoError {}

/// How a service was tied to its directory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mapping {
    /// The compose file gives a literal Dockerfile path.
    Dockerfile,
    /// The compose file gives a literal build context.
    BuildContext,
    /// Matched by the directory's name only.
    DirectoryName,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MappedService {
    pub service: String,
    /// Relative to the repository root, with `/` separators.
    pub dir: String,
    pub how: Mapping,
    /// Why the mapping is what it is, in words.
    pub note: String,
}

/// A place that holds a secret. It records where, never what (R12).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SecretLocation {
    pub file: String,
    /// 1-based line where the secret starts.
    pub line: usize,
    /// 1-based line where it ends (a private key spans several).
    pub end_line: usize,
    /// `api-key`, `private-key`, `token` or `secret`.
    pub kind: &'static str,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepoScan {
    /// The commit at `HEAD`: the one facts from this checkout cite (R1).
    pub commit: String,
    /// Tracked files differ from `commit`.
    pub dirty: bool,
    pub services: Vec<MappedService>,
    pub unmapped_dirs: Vec<String>,
    pub services_without_code: Vec<String>,
    pub secrets: Vec<SecretLocation>,
    /// Environment files and directories that were not opened.
    pub skipped: Vec<String>,
    /// Files that could not be scanned, with the reason (`too large`, `not UTF-8 text`,
    /// `unreadable`, `unreadable directory`): the secret scan did not cover them.
    pub unscanned: Vec<(String, &'static str)>,
}

fn git(repo: &Path, args: &[&str]) -> Result<Option<String>, RepoError> {
    let out = Command::new("git")
        // A repository's own config can name a command git would run (`core.fsmonitor`); this
        // scan only reads, so that is turned off, and git takes no optional locks.
        .args(["-c", "core.fsmonitor=false", "-C"])
        .arg(repo)
        .args(args)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .map_err(|e| RepoError::Git {
            message: format!("cannot run git: {e}"),
        })?;
    Ok(out
        .status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_owned()))
}

fn has_variable(s: &str) -> bool {
    s.contains("${") || s.contains('$')
}

/// `a/./b/` as `a/b`; `None` if it climbs out with `..` or is absolute.
fn normalise(path: &str) -> Option<String> {
    let mut parts: Vec<String> = Vec::new();
    for c in Path::new(path).components() {
        match c {
            Component::Normal(p) => parts.push(p.to_string_lossy().into_owned()),
            Component::CurDir => {}
            _ => return None,
        }
    }
    Some(parts.join("/"))
}

fn map_service(
    repo: &Path,
    name: &str,
    build: Option<&crate::manifest::Build>,
) -> Option<MappedService> {
    let dir_exists = |d: &str| !d.is_empty() && repo.join(d).is_dir();
    let make = |dir: String, how, note: String| MappedService {
        service: name.to_owned(),
        dir,
        how,
        note,
    };
    let context = build
        .and_then(|b| b.context.as_deref())
        .filter(|c| !has_variable(c));
    let dockerfile = build.and_then(|b| b.dockerfile.as_deref());

    if let Some(df) = dockerfile.filter(|d| !has_variable(d)) {
        let joined = format!("{}/{}", context.unwrap_or("."), df);
        if let Some(path) = normalise(&joined)
            && repo.join(&path).is_file()
            && let Some(dir) = path.rsplit_once('/').map(|(d, _)| d.to_owned())
            && dir_exists(&dir)
        {
            return Some(make(
                dir,
                Mapping::Dockerfile,
                format!("the compose file gives the Dockerfile path {path}"),
            ));
        }
    }
    if let Some(ctx) = context
        && let Some(dir) = normalise(ctx)
        && dir_exists(&dir)
    {
        return Some(make(
            dir,
            Mapping::BuildContext,
            format!("the compose file gives the build context {ctx}"),
        ));
    }
    for candidate in [format!("src/{name}"), name.to_owned()] {
        if dir_exists(&candidate) {
            let note = match dockerfile.filter(|d| has_variable(d)) {
                Some(var) => format!(
                    "the Dockerfile path is `{var}`, resolved from an environment file this scan does not read; matched by directory name"
                ),
                None => "matched by directory name".to_owned(),
            };
            return Some(make(candidate, Mapping::DirectoryName, note));
        }
    }
    None
}

fn is_env_file(name: &str) -> bool {
    name == ".env" || name.starts_with(".env.") || name.ends_with(".env")
}

fn walk(root: &Path, dir: &Path, redactor: &Redactor, out: &mut Walked) {
    let rel_of = |path: &Path| {
        path.strip_prefix(root).map_or_else(
            |_| path.display().to_string(),
            |p| p.to_string_lossy().replace('\\', "/"),
        )
    };
    let Ok(read) = std::fs::read_dir(dir) else {
        // One unreadable directory must not hide the rest, and must not hide itself.
        out.unscanned.insert((rel_of(dir), "unreadable directory"));
        return;
    };
    let mut entries: Vec<_> = read.flatten().collect();
    entries.sort_by_key(std::fs::DirEntry::file_name);
    for entry in entries {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        let Ok(kind) = entry.file_type() else {
            out.unscanned.insert((rel_of(&path), "unreadable"));
            continue;
        };
        if kind.is_symlink() {
            continue;
        }
        let rel = rel_of(&path);
        // An environment file, or a directory called `.env` (often a virtualenv), is not opened.
        if is_env_file(&name) {
            out.skipped.insert(rel);
            continue;
        }
        if kind.is_dir() {
            if !SKIP_DIRS.contains(&name.as_str()) {
                walk(root, &path, redactor, out);
            }
            continue;
        }
        if !kind.is_file() {
            continue; // a pipe or socket would block the read
        }
        match entry.metadata() {
            Ok(m) if m.len() > MAX_SCAN_BYTES => {
                out.unscanned.insert((rel, "too large"));
                continue;
            }
            Err(_) => {
                out.unscanned.insert((rel, "unreadable"));
                continue;
            }
            Ok(_) => {}
        }
        let text = match std::fs::read(&path) {
            Ok(bytes) => match String::from_utf8(bytes) {
                Ok(t) => t,
                Err(_) => {
                    out.unscanned.insert((rel, "not UTF-8 text"));
                    continue;
                }
            },
            Err(_) => {
                out.unscanned.insert((rel, "unreadable"));
                continue;
            }
        };
        let line_of = |offset: usize| text[..offset].bytes().filter(|b| *b == b'\n').count() + 1;
        for span in redactor.locate(&text) {
            out.secrets.insert((
                rel.clone(),
                line_of(span.start),
                line_of(span.end.saturating_sub(1).max(span.start)),
                span.kind,
            ));
        }
    }
}

/// What the walk found.
#[derive(Default)]
struct Walked {
    secrets: BTreeSet<(String, usize, usize, &'static str)>,
    skipped: BTreeSet<String>,
    unscanned: BTreeSet<(String, &'static str)>,
}

/// Whether tracked files in the checkout differ from `HEAD` right now. Checked again just before
/// source is read, because the working tree can change after a scan.
pub fn is_dirty(repo: &Path) -> Result<bool, RepoError> {
    Ok(
        git(repo, &["status", "--porcelain", "--untracked-files=no"])?
            .is_some_and(|s| !s.is_empty()),
    )
}

/// Scan the checkout at `repo` against the services of `compose`.
pub fn scan(repo: &Path, compose: &[ComposeFile]) -> Result<RepoScan, RepoError> {
    if !repo.is_dir() {
        return Err(RepoError::NotADirectory {
            path: repo.display().to_string(),
        });
    }
    let shown = repo.display().to_string();
    let root = git(repo, &["rev-parse", "--show-toplevel"])?
        .filter(|r| !r.is_empty())
        .ok_or_else(|| RepoError::NotAGitRepository {
            path: shown.clone(),
        })?;
    let canonical = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    if canonical(Path::new(&root)) != canonical(repo) {
        return Err(RepoError::NotTheRepositoryRoot { path: shown, root });
    }
    let commit = git(repo, &["rev-parse", "--verify", "HEAD"])?
        .filter(|c| !c.is_empty())
        .ok_or(RepoError::NoCommits { path: shown })?;
    let dirty = git(repo, &["status", "--porcelain", "--untracked-files=no"])?
        .is_some_and(|s| !s.is_empty());

    // Services, merged across files; a later file's build section fills in an earlier one's gap.
    let mut services: Vec<(String, Option<crate::manifest::Build>)> = Vec::new();
    for file in compose {
        for s in &file.services {
            match services.iter_mut().find(|(n, _)| *n == s.name) {
                Some((_, existing)) => {
                    if existing.is_none() {
                        existing.clone_from(&s.build);
                    }
                }
                None => services.push((s.name.clone(), s.build.clone())),
            }
        }
    }
    services.sort_by(|a, b| a.0.cmp(&b.0));

    let mut mapped = Vec::new();
    let mut without = Vec::new();
    for (name, build) in &services {
        match map_service(repo, name, build.as_ref()) {
            Some(m) => mapped.push(m),
            None => without.push(name.clone()),
        }
    }
    let claimed: BTreeSet<&str> = mapped.iter().map(|m| m.dir.as_str()).collect();
    let mut unmapped = Vec::new();
    if let Ok(read) = std::fs::read_dir(repo.join("src")) {
        for entry in read.flatten() {
            if entry.file_type().is_ok_and(|t| t.is_dir()) {
                let rel = format!("src/{}", entry.file_name().to_string_lossy());
                if !claimed.contains(rel.as_str()) {
                    unmapped.push(rel);
                }
            }
        }
    }
    unmapped.sort();

    let mut walked = Walked::default();
    walk(repo, repo, &Redactor::standard(), &mut walked);

    Ok(RepoScan {
        commit,
        dirty,
        services: mapped,
        unmapped_dirs: unmapped,
        services_without_code: without,
        secrets: walked
            .secrets
            .into_iter()
            .map(|(file, line, end_line, kind)| SecretLocation {
                file,
                line,
                end_line,
                kind,
            })
            .collect(),
        skipped: walked.skipped.into_iter().collect(),
        unscanned: walked.unscanned.into_iter().collect(),
    })
}
