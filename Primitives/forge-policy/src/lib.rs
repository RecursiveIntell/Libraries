//! # forge-policy
//!
//! Filesystem, environment, and SQLite guardrails for internal forge runtimes.
//!
//! This Tier 3 crate centralizes low-level path safety, patch-cap checks,
//! allowlisting, and database identity validation. It is intentionally policy
//! infrastructure rather than an execution or storage layer.

use std::path::{Component, Path, PathBuf};

#[derive(Debug, thiserror::Error)]
pub enum PolicyError {
    #[error("refuse to open database: {reason}")]
    RefuseToOpenDb { reason: String },

    #[error("invalid path: {0}")]
    InvalidPath(String),

    #[error("io error: {0}")]
    Io(#[from] std::io::Error),

    #[error("database error: {0}")]
    Database(#[from] rusqlite::Error),
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Violation {
    pub kind: ViolationKind,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum ViolationKind {
    ForbiddenPath,
    CapExceeded,
    EmptyPatch,
    UselessEdit,
    DegenerateRange,
    InvalidOccurrence,
    DuplicatePath,
}

#[derive(Debug, Clone)]
pub struct DbIdentitySpec<'a> {
    pub min_user_version: u32,
    pub max_user_version: u32,
    pub required_tables: &'a [&'a str],
    pub schema_table: &'a str,
    pub schema_key: &'a str,
    pub expected_schema_hash: &'a str,
}

/// Variables a check needs, by exact name.
const ALLOWED_ENV_NAMES: &[&str] = &[
    "PATH",
    "PATHEXT",
    "HOME",
    "HOMEDRIVE",
    "HOMEPATH",
    "USER",
    "USERNAME",
    "USERPROFILE",
    "LOGNAME",
    "LANG",
    "LANGUAGE",
    "TERM",
    "TERMINFO",
    "TERMINFO_DIRS",
    "TERM_PROGRAM",
    "TERM_PROGRAM_VERSION",
    "COLORTERM",
    "SHELL",
    "TMPDIR",
    "TMP",
    "TEMP",
    "TEMPDIR",
    "CARGO",
    "CARGO_CACHE_RUSTC_INFO",
    "CARGO_ENCODED_RUSTDOCFLAGS",
    "CARGO_ENCODED_RUSTFLAGS",
    "CARGO_HOME",
    "CARGO_HTTP_CAINFO",
    "CARGO_HTTP_CHECK_REVOKE",
    "CARGO_HTTP_MULTIPLEXING",
    "CARGO_HTTP_TIMEOUT",
    "CARGO_INCREMENTAL",
    "CARGO_LOG",
    "CARGO_REGISTRY_DEFAULT",
    "RUSTC",
    "RUSTC_BOOTSTRAP",
    "RUSTC_WORKSPACE_WRAPPER",
    "RUSTC_WRAPPER",
    "RUSTDOC",
    "RUSTDOCFLAGS",
    "RUSTFLAGS",
    "RUSTFMT",
    "CC",
    "CC_ENABLE_DEBUG_OUTPUT",
    "CC_SHELL_ESCAPED_FLAGS",
    "CXX",
    "CXXFLAGS",
    "CXXSTDLIB",
    "LD_LIBRARY_PATH",
    "LD_PRELOAD",
    "LD_RUN_PATH",
    "PKG_CONFIG",
    "SCCACHE_CACHE_SIZE",
    "SCCACHE_CONF",
    "SCCACHE_DIR",
    "SCCACHE_ERROR_LOG",
    "SCCACHE_IDLE_TIMEOUT",
    "SCCACHE_LOG",
    "SCCACHE_NO_DAEMON",
    "SCCACHE_SERVER_PORT",
    "SCCACHE_SERVER_UDS",
    "CCACHE_BASEDIR",
    "CCACHE_COMPRESS",
    "CCACHE_CONFIGPATH",
    "CCACHE_CPP2",
    "CCACHE_DIR",
    "CCACHE_DISABLE",
    "CCACHE_MAXSIZE",
    "CCACHE_NOHASHDIR",
    "CCACHE_SLOPPINESS",
    "CCACHE_TEMPDIR",
];

/// Families of names in which every member is a build, locale or directory setting.
const ALLOWED_ENV_PREFIXES: &[&str] = &[
    "LC_",
    "XDG_",
    "RUST_",
    "RUSTUP_",
    "CARGO_BUILD_",
    "CARGO_NET_",
    "CARGO_PROFILE_",
    "CARGO_RESOLVER_",
    "CARGO_TARGET_",
    "CARGO_TERM_",
    "CARGO_UNSTABLE_",
    "PKG_CONFIG_",
];

/// Compiler settings for one target, such as `CC_x86_64-unknown-linux-gnu`.
const ALLOWED_ENV_TARGET_PREFIXES: &[&str] = &["CC_", "CXX_", "CXXFLAGS_"];

/// Words that mark a name as holding a credential, whatever else allows it.
const SECRET_ENV_WORDS: &[&str] = &[
    "TOKEN",
    "SECRET",
    "KEY",
    "PASSWORD",
    "PASSWD",
    "PASSPHRASE",
    "CREDENTIAL",
    "AUTH",
];

pub fn verify_sqlite_db_identity(
    path: &Path,
    spec: &DbIdentitySpec<'_>,
) -> Result<(), PolicyError> {
    if !path.exists() {
        return Ok(());
    }

    use std::io::Read;

    let mut file = std::fs::File::open(path).map_err(|error| PolicyError::RefuseToOpenDb {
        reason: format!("cannot read file: {error}"),
    })?;
    let mut magic = [0_u8; 16];
    let count = file
        .read(&mut magic)
        .map_err(|error| PolicyError::RefuseToOpenDb {
            reason: format!("cannot read magic bytes: {error}"),
        })?;
    if count < 16 || magic != *b"SQLite format 3\0" {
        return Err(PolicyError::RefuseToOpenDb {
            reason: "file is not a valid SQLite database".to_string(),
        });
    }

    let connection = rusqlite::Connection::open_with_flags(
        path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|error| PolicyError::RefuseToOpenDb {
        reason: format!("cannot open database: {error}"),
    })?;

    let user_version: u32 = connection
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .map_err(|error| PolicyError::RefuseToOpenDb {
            reason: format!("cannot read user_version: {error}"),
        })?;
    if !(spec.min_user_version..=spec.max_user_version).contains(&user_version) {
        return Err(PolicyError::RefuseToOpenDb {
            reason: format!(
                "user_version {user_version} is outside valid range [{}, {}]",
                spec.min_user_version, spec.max_user_version
            ),
        });
    }

    let has_schema_table: bool = connection
        .query_row(
            "SELECT COUNT(*) > 0 FROM sqlite_master WHERE type='table' AND name = ?1",
            [spec.schema_table],
            |row| row.get(0),
        )
        .map_err(|error| PolicyError::RefuseToOpenDb {
            reason: format!("cannot query sqlite_master: {error}"),
        })?;
    if !has_schema_table {
        return Err(PolicyError::RefuseToOpenDb {
            reason: format!("table '{}' does not exist", spec.schema_table),
        });
    }

    let query = format!("SELECT value FROM {} WHERE key = ?1", spec.schema_table);
    let stored_hash: String = connection
        .query_row(query.as_str(), [spec.schema_key], |row| row.get(0))
        .map_err(|_| PolicyError::RefuseToOpenDb {
            reason: format!("{} row '{}' not found", spec.schema_table, spec.schema_key),
        })?;
    if stored_hash != spec.expected_schema_hash {
        return Err(PolicyError::RefuseToOpenDb {
            reason: format!(
                "schema_hash mismatch: stored={stored_hash}, expected={}",
                spec.expected_schema_hash
            ),
        });
    }

    let existing_tables: Vec<String> = connection
        .prepare("SELECT name FROM sqlite_master WHERE type='table'")
        .map_err(|error| PolicyError::RefuseToOpenDb {
            reason: format!("cannot query sqlite_master for tables: {error}"),
        })?
        .query_map([], |row| row.get(0))
        .map_err(|error| PolicyError::RefuseToOpenDb {
            reason: format!("cannot iterate tables: {error}"),
        })?
        .collect::<std::result::Result<Vec<String>, _>>()
        .map_err(|error| PolicyError::RefuseToOpenDb {
            reason: format!("cannot read table names: {error}"),
        })?;

    for table in spec.required_tables {
        if !existing_tables.iter().any(|existing| existing == table) {
            return Err(PolicyError::RefuseToOpenDb {
                reason: format!("required table '{}' missing from database", table),
            });
        }
    }

    Ok(())
}

pub fn ensure_relative_path(path: &Path) -> Result<(), PolicyError> {
    if path.is_absolute() {
        return Err(PolicyError::InvalidPath(format!(
            "path '{}' is absolute",
            path.display()
        )));
    }

    for component in path.components() {
        if component == std::path::Component::ParentDir {
            return Err(PolicyError::InvalidPath(format!(
                "path '{}' contains '..'",
                path.display()
            )));
        }
    }

    Ok(())
}

/// The one plain spelling of a workspace-relative path: its names joined by `/`.
///
/// The filesystem ignores `.` parts and doubled or trailing slashes, so several spellings reach
/// the same file. Code that judges a path by its text must compare this spelling. Absolute paths,
/// `..`, paths without a name and names that are not UTF-8 are errors.
pub fn plain_relative_path(path: &Path) -> Result<String, PolicyError> {
    ensure_relative_path(path)?;
    let text = path.to_str().ok_or_else(|| {
        PolicyError::InvalidPath(format!("path '{}' is not valid UTF-8", path.display()))
    })?;
    let plain = lexical_form(text);
    if plain.is_empty() {
        return Err(PolicyError::InvalidPath(format!(
            "path '{text}' does not name a file"
        )));
    }
    Ok(plain)
}

/// Resolve `.`, `..` and extra slashes in the text alone, without looking at the disk.
fn lexical_form(path: &str) -> String {
    let mut names: Vec<String> = Vec::new();
    let mut prefix = String::new();
    for component in Path::new(path).components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                names.pop();
            }
            Component::Normal(name) => names.push(name.to_string_lossy().into_owned()),
            Component::RootDir => prefix.push('/'),
            Component::Prefix(drive) => prefix.push_str(&drive.as_os_str().to_string_lossy()),
        }
    }
    prefix + &names.join("/")
}

pub fn reject_symlinks(root: &Path, relative_path: &Path) -> Result<(), PolicyError> {
    ensure_relative_path(relative_path)?;
    let mut current = root.to_path_buf();
    for component in relative_path.components() {
        match component {
            std::path::Component::CurDir => continue,
            std::path::Component::Normal(part) => current.push(part),
            _ => {
                return Err(PolicyError::InvalidPath(format!(
                    "path '{}' has an unsupported component",
                    relative_path.display()
                )));
            }
        }
        // Use symlink_metadata so dangling symlinks are detected (Path::exists follows links).
        match std::fs::symlink_metadata(&current) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                return Err(PolicyError::InvalidPath(format!(
                    "symlink detected at {}",
                    current.display()
                )));
            }
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(PolicyError::Io(error)),
        }
    }
    Ok(())
}

/// Resolve `relative_path` under `root` without traversing symlink components.
///
/// The root is canonicalized and the result is rebuilt component-by-component from it using
/// `symlink_metadata`, so a lexically valid path can never be redirected through a symlink.
/// This remains a check-then-use API: callers that allow concurrent mutation of the workspace
/// must re-validate (or open with no-follow) at the point of the actual filesystem operation.
pub fn resolve_workspace_path(root: &Path, relative_path: &Path) -> Result<PathBuf, PolicyError> {
    ensure_relative_path(relative_path)?;
    let root_canonical = root.canonicalize().map_err(|error| {
        PolicyError::InvalidPath(format!(
            "workspace root '{}' cannot be canonicalized: {error}",
            root.display()
        ))
    })?;
    let mut current = root_canonical.clone();
    for component in relative_path.components() {
        match component {
            std::path::Component::CurDir => continue,
            std::path::Component::Normal(part) => {
                let next = current.join(part);
                match std::fs::symlink_metadata(&next) {
                    Ok(metadata) if metadata.file_type().is_symlink() => {
                        return Err(PolicyError::InvalidPath(format!(
                            "symlink detected at {}",
                            next.display()
                        )));
                    }
                    Ok(_) => current = next,
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => current = next,
                    Err(error) => return Err(PolicyError::Io(error)),
                }
            }
            _ => {
                return Err(PolicyError::InvalidPath(format!(
                    "path '{}' has an unsupported component",
                    relative_path.display()
                )));
            }
        }
    }
    if !current.starts_with(&root_canonical) {
        return Err(PolicyError::InvalidPath(format!(
            "resolved path '{}' escapes workspace '{}'",
            current.display(),
            root_canonical.display()
        )));
    }
    Ok(current)
}

/// Report every path that a forbidden pattern covers.
///
/// Paths are compared in their plain spelling and without regard to upper or lower case, because
/// on macOS and Windows `Cargo.toml` and `cargo.TOML` are the same file.
pub fn validate_forbidden_paths(
    paths: &[String],
    forbidden_patterns: &[String],
    allow_test_modifications: bool,
) -> Vec<Violation> {
    let hardcoded_denies: &[&str] = &[
        "Cargo.toml",
        "**/Cargo.toml",
        "build.rs",
        "**/build.rs",
        ".cargo/**",
        ".git/**",
        "pyproject.toml",
        "**/pyproject.toml",
        "uv.lock",
        "requirements*.txt",
        "pytest.ini",
        "conftest.py",
        "**/conftest.py",
        "test_*.py",
        "**/test_*.py",
        "**/*_test.py",
        "tests/**",
        "**/*_test.rs",
        "**/fixtures/**",
        "**/*.snap",
        "Cargo.lock",
    ];

    let mut violations = Vec::new();
    for path in paths {
        if !allow_test_modifications {
            for pattern in hardcoded_denies {
                if glob_matches(pattern, path) {
                    violations.push(Violation {
                        kind: ViolationKind::ForbiddenPath,
                        message: format!(
                            "path '{}' matches hardcoded forbidden pattern '{}'",
                            path, pattern
                        ),
                    });
                    break;
                }
            }
        }

        for pattern in forbidden_patterns {
            if !allow_test_modifications && hardcoded_denies.contains(&pattern.as_str()) {
                continue;
            }
            if glob_matches(pattern, path) {
                violations.push(Violation {
                    kind: ViolationKind::ForbiddenPath,
                    message: format!("path '{}' matches forbidden pattern '{}'", path, pattern),
                });
                break;
            }
        }
    }

    violations
}

pub fn validate_patch_caps(
    files_changed: usize,
    total_lines_changed: usize,
    per_file_lines: &[usize],
    max_files: usize,
    max_total_lines: usize,
    max_per_file: usize,
) -> Vec<Violation> {
    let mut violations = Vec::new();

    if files_changed > max_files {
        violations.push(Violation {
            kind: ViolationKind::CapExceeded,
            message: format!("files changed ({files_changed}) exceeds cap ({max_files})"),
        });
    }

    if total_lines_changed > max_total_lines {
        violations.push(Violation {
            kind: ViolationKind::CapExceeded,
            message: format!(
                "total lines changed ({total_lines_changed}) exceeds cap ({max_total_lines})"
            ),
        });
    }

    for (index, lines) in per_file_lines.iter().enumerate() {
        if *lines > max_per_file {
            violations.push(Violation {
                kind: ViolationKind::CapExceeded,
                message: format!(
                    "file {index}: lines changed ({lines}) exceeds per-file cap ({max_per_file})"
                ),
            });
        }
    }

    violations
}

/// Whether a check may inherit the environment variable `key`.
///
/// A check runs project code, so a variable that can carry a credential stays out. Names match
/// exactly, apart from families that hold only settings. A caller that needs another variable
/// passes it to the command itself.
pub fn is_env_allowed(key: &str) -> bool {
    let upper = key.to_ascii_uppercase();
    if SECRET_ENV_WORDS.iter().any(|word| upper.contains(word)) {
        return false;
    }
    ALLOWED_ENV_NAMES.contains(&key)
        || ALLOWED_ENV_PREFIXES
            .iter()
            .any(|prefix| key.starts_with(prefix))
        || ALLOWED_ENV_TARGET_PREFIXES
            .iter()
            .filter_map(|prefix| key.strip_prefix(prefix))
            .any(is_target_triple)
        || is_registry_location(key)
}

/// Target names are lower case, unlike the names people give their own variables.
fn is_target_triple(text: &str) -> bool {
    text.starts_with(|first: char| first.is_ascii_lowercase())
        && text
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || "-_.".contains(c))
}

/// `CARGO_REGISTRIES_<NAME>_INDEX` and `_PROTOCOL` say where a registry is, not how to sign in.
fn is_registry_location(key: &str) -> bool {
    key.strip_prefix("CARGO_REGISTRIES_")
        .is_some_and(|rest| rest.ends_with("_INDEX") || rest.ends_with("_PROTOCOL"))
}

/// Whether a deny pattern covers `path` as written, in its plain spelling, or in another case.
fn glob_matches(pattern: &str, path: &str) -> bool {
    let plain = lexical_form(path);
    pattern_matches(pattern, path)
        || pattern_matches(pattern, &plain)
        || pattern_matches(&fold_case(pattern), &fold_case(&plain))
}

/// Upper then lower case, so letters that only meet in upper case (such as the long s) fold too.
fn fold_case(text: &str) -> String {
    text.to_uppercase().to_lowercase()
}

fn pattern_matches(pattern: &str, path: &str) -> bool {
    match glob::Pattern::new(pattern) {
        Ok(glob) => glob.matches(path),
        Err(error) => {
            tracing::warn!("invalid glob pattern '{}': {}", pattern, error);
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use std::path::Path;

    #[test]
    fn path_guard_rejects_absolute_and_parent_components() {
        assert!(ensure_relative_path(Path::new("src/lib.rs")).is_ok());
        assert!(ensure_relative_path(Path::new("/tmp/nope")).is_err());
        assert!(ensure_relative_path(Path::new("../nope")).is_err());
    }

    #[test]
    fn path_guard_rejects_multiple_escape_shapes() {
        for candidate in [
            "/tmp/escape",
            "../escape",
            "nested/../../escape",
            "./../escape",
        ] {
            assert!(
                ensure_relative_path(Path::new(candidate)).is_err(),
                "expected '{candidate}' to be rejected"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn reject_symlinks_blocks_existing_symlink_segments() {
        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(outside.path(), root.path().join("linked")).unwrap();

        let error = reject_symlinks(root.path(), Path::new("linked/escape.txt")).unwrap_err();
        assert!(matches!(error, PolicyError::InvalidPath(_)));
        assert!(error.to_string().contains("symlink detected"));
    }

    #[cfg(unix)]
    #[test]
    fn resolve_workspace_path_rejects_symlinked_parent_escape() {
        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(root.path().join("dir")).unwrap();
        std::os::unix::fs::symlink(outside.path(), root.path().join("dir/link")).unwrap();

        let error =
            resolve_workspace_path(root.path(), Path::new("dir/link/outside.txt")).unwrap_err();
        assert!(matches!(error, PolicyError::InvalidPath(_)));
    }

    fn is_forbidden(path: &str, patterns: &[&str], allow_tests: bool) -> bool {
        let patterns: Vec<String> = patterns.iter().map(ToString::to_string).collect();
        !validate_forbidden_paths(&[path.to_string()], &patterns, allow_tests).is_empty()
    }

    #[test]
    fn forbidden_patterns_cover_every_spelling_of_the_same_file() {
        for path in [
            "check.sh",
            "./check.sh",
            "././check.sh",
            ".//check.sh",
            "src/../check.sh",
            "Check.SH",
            "check.\u{17f}h",
        ] {
            assert!(is_forbidden(path, &["check.sh"], true), "{path}");
        }
        for path in [
            "./.git/config",
            ".git//config",
            ".GIT/config",
            "./tests/gate.rs",
            "tests//gate.rs",
            "./Cargo.lock",
            "cargo.LOCK",
            "./requirements-dev.txt",
        ] {
            assert!(is_forbidden(path, &[], false), "{path}");
        }
    }

    #[test]
    fn forbidden_patterns_leave_other_files_alone() {
        for path in ["src/check.sh", "src/lib.rs", "docs/Cargo.lock.md"] {
            assert!(!is_forbidden(path, &["check.sh"], false), "{path}");
        }
        assert!(!is_forbidden(
            "./src/lib.rs",
            &["README.md", ".github/**"],
            true
        ));
    }

    #[test]
    fn plain_relative_path_gives_one_spelling_or_an_error() {
        for path in ["src/a.rs", "./src/a.rs", "src/./a.rs", "src//a.rs"] {
            assert_eq!(plain_relative_path(Path::new(path)).unwrap(), "src/a.rs");
        }
        for path in ["", ".", "./", "/etc/hosts", "../a.rs", "src/../a.rs"] {
            assert!(plain_relative_path(Path::new(path)).is_err(), "{path}");
        }
    }

    #[test]
    fn env_allowlist_passes_what_a_build_needs() {
        for key in [
            "PATH",
            "HOME",
            "CARGO_HOME",
            "CARGO_INCREMENTAL",
            "CARGO_TARGET_DIR",
            "CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER",
            "CARGO_BUILD_JOBS",
            "CARGO_PROFILE_DEV_DEBUG",
            "CARGO_NET_OFFLINE",
            "CARGO_REGISTRIES_INTERNAL_INDEX",
            "RUSTFLAGS",
            "RUSTC_WRAPPER",
            "RUST_LOG",
            "RUSTUP_TOOLCHAIN",
            "CC",
            "CC_x86_64-unknown-linux-gnu",
            "CXX_aarch64_linux_android",
            "PKG_CONFIG_PATH",
            "LD_LIBRARY_PATH",
            "LC_ALL",
            "XDG_CACHE_HOME",
            "SCCACHE_DIR",
            "CCACHE_DIR",
        ] {
            assert!(is_env_allowed(key), "{key}");
        }
    }

    #[test]
    fn env_allowlist_keeps_credentials_out() {
        for key in [
            "AWS_SECRET_ACCESS_KEY",
            "CARGO_REGISTRY_TOKEN",
            "CARGO_REGISTRIES_INTERNAL_TOKEN",
            "CARGO_REGISTRIES_INTERNAL_SECRET_KEY",
            "CARGO_HTTP_PROXY",
            "HOMEBREW_GITHUB_API_TOKEN",
            "USER_PASSWORD",
            "TERMINAL_LOGIN",
            "CC_REPORTER_ID",
            "CCACHE_REMOTE_STORAGE",
            "SCCACHE_REDIS",
            "SCCACHE_AZURE_CONNECTION_STRING",
            "LD_SDK_KEY",
            "RUST_API_TOKEN",
            "XDG_passwd",
            "PATHS_FROM_ELSEWHERE",
        ] {
            assert!(!is_env_allowed(key), "{key}");
        }
    }

    proptest! {
        #[test]
        fn relative_path_guard_rejects_parent_escape_shapes(path_tail in "[A-Za-z0-9_./-]{1,24}") {
            for candidate in [
                format!("../{path_tail}"),
                format!("nested/../../{path_tail}"),
                format!("./../{path_tail}"),
            ] {
                prop_assert!(ensure_relative_path(Path::new(&candidate)).is_err());
            }
        }

        #[test]
        fn relative_path_guard_accepts_safe_relative_shapes(path_tail in "[A-Za-z0-9_./-]{1,24}") {
            prop_assume!(!path_tail.starts_with('/'));
            prop_assume!(!path_tail.contains(".."));
            let path = format!("safe/{path_tail}");
            prop_assert!(ensure_relative_path(Path::new(&path)).is_ok());
        }
    }
}

#[cfg(test)]
mod symlink_guard_tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn dangling_symlink_is_rejected_not_treated_as_missing() {
        let root = tempfile::tempdir().unwrap();
        let link = root.path().join("dangling");
        std::os::unix::fs::symlink(root.path().join("does-not-exist"), &link).unwrap();

        let error = reject_symlinks(root.path(), Path::new("dangling")).unwrap_err();
        assert!(matches!(error, PolicyError::InvalidPath(_)));
        let error = resolve_workspace_path(root.path(), Path::new("dangling/child")).unwrap_err();
        assert!(matches!(error, PolicyError::InvalidPath(_)));
    }
}
