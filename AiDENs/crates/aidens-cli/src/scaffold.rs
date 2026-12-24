use super::*;

pub fn new_app(profile: &str, destination: &str) -> Result<String> {
    new_app_with_model(profile, destination, None)
}

/// `aidens new <profile> <dir> [--ollama-model M [--ollama-base-url U]]`.
pub fn new_app_with_model(
    profile: &str,
    destination: &str,
    model: Option<ScaffoldModelV1>,
) -> Result<String> {
    let profile = parse_profile(profile)?;
    let summary = scaffold_project_with_model(profile, Path::new(destination), model.as_ref())?;
    let provider = match &model {
        Some(model) => format!("ollama {} at {}", model.model, model.base_url),
        None if profile == AiDENsProfile::CodingAgent => {
            "mock fixture (pass --ollama-model for a real local model)".to_string()
        }
        None => "disabled (pass --ollama-model for a real local model)".to_string(),
    };
    Ok(format!(
        "AiDENs new\nprofile: {}\nname: {}\nprovider: {provider}\ncreated: {}\nfiles: {:?}",
        profile.id(),
        summary.package_name,
        summary.app_dir.display(),
        summary.files
    ))
}

/// A local model the generated app should talk to. Never guessed: it is
/// written only when the operator names it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScaffoldModelV1 {
    pub model: String,
    pub base_url: String,
}

/// Turn deadline written next to a real local model. The 30 s runner default
/// suits the mock fixture; a local model doing a tool round trip needs more.
pub const SCAFFOLD_LOCAL_MODEL_TURN_DEADLINE_SECONDS: u64 = 300;

pub const SCAFFOLD_DEFAULT_OLLAMA_BASE_URL: &str = "http://127.0.0.1:11434";

fn validate_scaffold_model(model: &ScaffoldModelV1) -> Result<()> {
    if model.model.trim().is_empty() {
        bail!("--ollama-model must not be empty");
    }
    // Authority is everything up to the first '/', '?' or '#'. Userinfo is
    // refused outright: `http://localhost:x@evil.example` has host
    // `evil.example`, not `localhost`.
    let rest = model
        .base_url
        .strip_prefix("http://")
        .or_else(|| model.base_url.strip_prefix("https://"))
        .unwrap_or_default();
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let host = match authority.rsplit_once(':') {
        Some((host, port)) if !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) => host,
        Some(_) => "",
        None => authority,
    };
    if authority.contains('@') || !matches!(host, "127.0.0.1" | "localhost") {
        bail!(
            "generated apps only accept a loopback model endpoint (http://127.0.0.1[:port] or http://localhost[:port]); got {}. Edit aidens.toml deliberately for anything else",
            model.base_url
        );
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScaffoldSummary {
    pub app_dir: PathBuf,
    pub package_name: String,
    pub files: Vec<String>,
}

pub fn scaffold_project(
    profile: AiDENsProfile,
    name: &str,
    destination_root: &Path,
) -> Result<ScaffoldSummary> {
    let package_name = sanitize_package_name(name)?;
    scaffold_project_inner(
        profile,
        destination_root.join(&package_name),
        package_name,
        None,
    )
}

pub fn scaffold_project_at(profile: AiDENsProfile, app_dir: &Path) -> Result<ScaffoldSummary> {
    scaffold_project_with_model(profile, app_dir, None)
}

pub fn scaffold_project_with_model(
    profile: AiDENsProfile,
    app_dir: &Path,
    model: Option<&ScaffoldModelV1>,
) -> Result<ScaffoldSummary> {
    if let Some(model) = model {
        validate_scaffold_model(model)?;
    }
    let name = app_dir
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| anyhow::anyhow!("destination must include an app directory name"))?;
    let package_name = sanitize_package_name(name)?;
    scaffold_project_inner(profile, app_dir.to_path_buf(), package_name, model)
}

pub(crate) fn scaffold_project_inner(
    profile: AiDENsProfile,
    app_dir: PathBuf,
    package_name: String,
    model: Option<&ScaffoldModelV1>,
) -> Result<ScaffoldSummary> {
    if app_dir.exists() {
        bail!("target app directory already exists: {}", app_dir.display());
    }

    let plan = profile.expand(&package_name)?;
    plan.validate().map_err(anyhow::Error::msg)?;
    let mut cfg = AiDENsConfigV1::safe_default(&package_name);
    cfg.profile_id = Some(profile.id().into());
    cfg.memory_mode = plan.memory_mode;
    cfg.receipt_level = plan.receipt_level;
    cfg.provider = scaffold_provider_config(profile);
    if let Some(model) = model {
        cfg.provider = ProviderConfigV1 {
            kind: "ollama".into(),
            model: Some(model.model.clone()),
            api_key: None,
            base_url: Some(model.base_url.clone()),
            mock_response: None,
        };
        cfg.budget.turn_deadline_seconds = Some(SCAFFOLD_LOCAL_MODEL_TURN_DEADLINE_SECONDS);
    }
    cfg.receipts.store_root = Some(format!("target/aidens-receipts/{package_name}"));
    // A profile that uses memory is generated with the durable root it needs,
    // so it runs as generated. The root is the app's own; the operator's
    // canonical memory store is refused by the owner adapter.
    if cfg.memory_mode != MemoryModeV1::Disabled {
        cfg.memory.store_root = Some(format!("target/aidens-memory/{package_name}"));
    }
    cfg.tools.sandbox_root = Some(scaffold_sandbox_root(&app_dir)?.display().to_string());
    cfg.tools.enabled_bundles = scaffold_tool_bundles(profile, &plan.enabled_tool_bundles);

    let files = vec![
        "aidens-scaffold-manifest.json".to_string(),
        "Cargo.toml".to_string(),
        "Cargo.lock".to_string(),
        "aidens.toml".to_string(),
        "README.md".to_string(),
        "AGENT.md".to_string(),
        "docs/tools.md".to_string(),
        "docs/permits.md".to_string(),
        "docs/receipts.md".to_string(),
        "src/main.rs".to_string(),
        "tests/smoke.rs".to_string(),
    ];
    let dep_source = scaffold_dependency_source()?;
    let cargo_toml = render_cargo_toml(&package_name, &dep_source)?;
    let cargo_lock = scaffold_cargo_lock(&dep_source, &cargo_toml)?;
    let payloads = vec![
        (
            "aidens-scaffold-manifest.json",
            render_scaffold_manifest(profile, &package_name, &files)?,
        ),
        ("Cargo.toml", cargo_toml),
        ("Cargo.lock", cargo_lock),
        ("aidens.toml", cfg.to_toml_string()?),
        (
            "README.md",
            render_generated_readme(&package_name, profile, &cfg),
        ),
        ("AGENT.md", render_generated_agent_doc(&package_name)),
        ("docs/tools.md", render_tools_doc()),
        ("docs/permits.md", render_permits_doc()),
        ("docs/receipts.md", render_receipts_doc(&package_name)),
        ("src/main.rs", render_main_rs()),
        ("tests/smoke.rs", render_smoke_test(&package_name)),
    ];
    stage_scaffold_tree(&app_dir, &payloads)?;

    Ok(ScaffoldSummary {
        app_dir,
        package_name,
        files,
    })
}

pub(crate) fn stage_scaffold_tree(app_dir: &Path, payloads: &[(&str, String)]) -> Result<()> {
    let stage_dir = scaffold_stage_dir(app_dir)?;
    if stage_dir.exists() {
        bail!(
            "scaffold staging directory already exists: {}",
            stage_dir.display()
        );
    }
    if let Err(error) = write_staged_scaffold(&stage_dir, payloads)
        .and_then(|()| complete_staged_scaffold(&stage_dir, app_dir))
    {
        let _ = std::fs::remove_dir_all(&stage_dir);
        return Err(error);
    }
    Ok(())
}

pub(crate) fn write_staged_scaffold(stage_dir: &Path, payloads: &[(&str, String)]) -> Result<()> {
    for dir in ["src", "tests", "docs"] {
        std::fs::create_dir_all(stage_dir.join(dir))
            .with_context(|| format!("failed to create {}", stage_dir.join(dir).display()))?;
    }
    for (relative, contents) in payloads {
        write_scaffold_file(stage_dir, relative, contents)?;
    }
    Ok(())
}

pub(crate) fn complete_staged_scaffold(stage_dir: &Path, app_dir: &Path) -> Result<()> {
    if app_dir.exists() {
        bail!("target app directory already exists: {}", app_dir.display());
    }
    std::fs::rename(stage_dir, app_dir).with_context(|| {
        format!(
            "failed to atomically publish scaffold {} -> {}",
            stage_dir.display(),
            app_dir.display()
        )
    })
}

pub(crate) fn write_scaffold_file(stage_dir: &Path, relative: &str, contents: &str) -> Result<()> {
    if relative.contains("..") || Path::new(relative).is_absolute() {
        bail!("invalid scaffold relative path: {relative}");
    }
    let path = stage_dir.join(relative);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("failed to create {}", parent.display()))?;
    }
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
        .with_context(|| format!("failed to create-new scaffold file {}", path.display()))?;
    file.write_all(contents.as_bytes())
        .with_context(|| format!("failed to write scaffold file {}", path.display()))
}

pub(crate) fn scaffold_stage_dir(app_dir: &Path) -> Result<PathBuf> {
    let parent = app_dir.parent().unwrap_or_else(|| Path::new("."));
    let name = app_dir
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| anyhow::anyhow!("destination must include an app directory name"))?;
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    Ok(parent.join(format!(
        ".{name}.aidens-scaffold-tmp-{}-{nonce}",
        std::process::id()
    )))
}

pub(crate) fn scaffold_provider_config(profile: AiDENsProfile) -> ProviderConfigV1 {
    if profile == AiDENsProfile::CodingAgent {
        return ProviderConfigV1 {
            kind: "mock".into(),
            model: Some("aidens-safe-mock".into()),
            api_key: None,
            base_url: None,
            mock_response: Some(render_coding_agent_mock_response()),
        };
    }
    ProviderConfigV1 {
        kind: "disabled".into(),
        model: None,
        api_key: None,
        base_url: None,
        mock_response: None,
    }
}

pub(crate) fn scaffold_tool_bundles(
    profile: AiDENsProfile,
    plan_bundles: &[String],
) -> Vec<String> {
    if profile == AiDENsProfile::CodingAgent {
        return [
            "repo-read",
            "repo-list",
            "file-stat",
            "repo-search",
            "patch-propose",
        ]
        .into_iter()
        .map(String::from)
        .collect();
    }
    // Generated apps start with network off; an operator opts in by adding
    // the web bundles and network_policy = "permit-gated" to aidens.toml.
    plan_bundles
        .iter()
        .filter(|bundle| !aidens_config::NETWORK_TOOL_BUNDLES.contains(&bundle.as_str()))
        .cloned()
        .collect()
}

pub(crate) fn scaffold_sandbox_root(app_dir: &Path) -> Result<PathBuf> {
    if app_dir.is_absolute() {
        Ok(app_dir.to_path_buf())
    } else {
        Ok(std::env::current_dir()?.join(app_dir))
    }
}

pub(crate) fn sanitize_package_name(name: &str) -> Result<String> {
    let mut package = String::new();
    let mut last_was_dash = false;
    for ch in name.trim().chars() {
        let next = if ch.is_ascii_alphanumeric() || ch == '_' {
            ch.to_ascii_lowercase()
        } else {
            '-'
        };
        if next == '-' {
            if !last_was_dash {
                package.push(next);
            }
            last_was_dash = true;
        } else {
            package.push(next);
            last_was_dash = false;
        }
    }
    let package = package.trim_matches('-').to_string();
    if package.is_empty() {
        bail!("app name must contain at least one ASCII alphanumeric character");
    }
    if package.chars().next().is_some_and(|ch| ch.is_ascii_digit()) {
        return Ok(format!("aidens-{package}"));
    }
    Ok(package)
}

pub(crate) fn workspace_aidens_crate_path() -> Result<PathBuf> {
    if let Some(path) = std::env::var_os("AIDENS_SOURCE_DIR") {
        let path = PathBuf::from(path);
        validate_aidens_crate_root(&path).context("invalid AIDENS_SOURCE_DIR")?;
        return Ok(path);
    }

    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let path = manifest_dir
        .parent()
        .ok_or_else(|| anyhow!("cannot locate the AiDENs crate next to aidens-cli"))?
        .join("aidens");
    validate_aidens_crate_root(&path).with_context(|| {
        "scaffolding requires an AiDENs source checkout; set AIDENS_SOURCE_DIR to the absolute \
         path of its AiDENs/crates/aidens directory"
    })?;
    Ok(path)
}

pub(crate) fn validate_aidens_crate_root(path: &Path) -> Result<()> {
    if !path.is_absolute() {
        bail!("AiDENs source path must be absolute: {}", path.display());
    }
    let manifest = path.join("Cargo.toml");
    let manifest_text = std::fs::read_to_string(&manifest).with_context(|| {
        format!(
            "could not read AiDENs source manifest {}",
            manifest.display()
        )
    })?;
    let metadata: toml::Value = toml::from_str(&manifest_text)
        .with_context(|| format!("invalid AiDENs source manifest {}", manifest.display()))?;
    if metadata
        .get("package")
        .and_then(|package| package.get("name"))
        .and_then(toml::Value::as_str)
        != Some("aidens")
        || !path.join("src/lib.rs").is_file()
    {
        bail!("not an AiDENs source crate: {}", path.display());
    }
    Ok(())
}

/// Where the generated app obtains the `aidens` crate.
///
/// `Path` is the development default (an absolute checkout path). `Git` pins an
/// exact commit of an explicit remote, so the app no longer depends on the
/// checkout's location once it is generated.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DependencySource {
    Path(PathBuf),
    Git { url: String, rev: String },
}

/// A git checkout resolved to an exact commit, with its lock file captured.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedGitCheckout {
    pub rev: String,
    pub seed_lock: Vec<u8>,
}

/// Select the dependency source from the environment.
///
/// `AIDENS_GIT_URL` (with an exact `AIDENS_GIT_REV`) selects `Git`; `AIDENS_SOURCE_DIR`
/// (or the sibling crate) selects `Path`. Nothing is guessed: a git URL without a
/// revision is a typed error.
pub(crate) fn scaffold_dependency_source() -> Result<DependencySource> {
    if let Some(url) = std::env::var_os("AIDENS_GIT_URL") {
        let url = url
            .into_string()
            .map_err(|_| anyhow!("AIDENS_GIT_URL is not UTF-8"))?;
        let rev = std::env::var("AIDENS_GIT_REV")
            .map_err(|_| anyhow!("AIDENS_GIT_URL requires AIDENS_GIT_REV (exact commit)"))?;
        let crate_path = workspace_aidens_crate_path()?;
        let resolved = resolve_git_checkout(&crate_path, &url)?;
        if resolved.rev != rev {
            bail!(
                "AIDENS_GIT_REV {rev} does not match the source checkout HEAD {}",
                resolved.rev
            );
        }
        return Ok(DependencySource::Git {
            url,
            rev: resolved.rev,
        });
    }
    Ok(DependencySource::Path(workspace_aidens_crate_path()?))
}

/// Resolve the exact HEAD commit of the AiDENs checkout that contains `crate_dir`.
/// Refuses a non-repository or a dirty tree: the pinned commit must be the source.
pub(crate) fn resolve_git_checkout(crate_dir: &Path, url: &str) -> Result<ResolvedGitCheckout> {
    if url.is_empty() {
        bail!("git dependency url must not be empty");
    }
    let git = |args: &[&str]| -> Result<std::process::Output> {
        let output = std::process::Command::new("git")
            .arg("-C")
            .arg(crate_dir)
            .args(args)
            .output()
            .with_context(|| format!("failed to run git {args:?}"))?;
        if !output.status.success() {
            bail!(
                "git {args:?} failed in {}: {}",
                crate_dir.display(),
                String::from_utf8_lossy(&output.stderr).trim()
            );
        }
        Ok(output)
    };
    let head = git(&["rev-parse", "--verify", "HEAD"])
        .context("AiDENs source is not a git checkout; cannot pin a git dependency")?;
    let rev = String::from_utf8(head.stdout)
        .context("git HEAD is not UTF-8")?
        .trim()
        .to_string();
    let status = git(&["status", "--porcelain", "--untracked-files=no"])?;
    if !status.stdout.is_empty() {
        bail!("source checkout has uncommitted changes; commit them before pinning a git revision");
    }
    let lock_path = crate_dir
        .ancestors()
        .find(|dir| dir.join("Cargo.lock").is_file())
        .map(|dir| dir.join("Cargo.lock"))
        .ok_or_else(|| anyhow!("no Cargo.lock found above {}", crate_dir.display()))?;
    let seed_lock = std::fs::read(&lock_path)
        .with_context(|| format!("failed to read {}", lock_path.display()))?;
    Ok(ResolvedGitCheckout { rev, seed_lock })
}

/// The `Cargo.lock` shipped with a generated app.
///
/// The lock is derived, not copied: the checkout lock seeds a resolution of the generated
/// manifest (`cargo metadata` rewrites it for the app's dependency graph), and the result
/// must pin `aidens` to the requested source. A copied workspace lock fails `--locked`
/// because it contains entries the app does not use.
pub(crate) fn scaffold_cargo_lock(source: &DependencySource, cargo_toml: &str) -> Result<String> {
    let checkout_dir = match source {
        DependencySource::Path(path) => path.clone(),
        DependencySource::Git { .. } => workspace_aidens_crate_path()?,
    };
    if let DependencySource::Git { url, rev } = source {
        let resolved = resolve_git_checkout(&checkout_dir, url)?;
        if resolved.rev != *rev {
            bail!(
                "git rev {rev} is not the source checkout HEAD {}",
                resolved.rev
            );
        }
    }
    let seed = read_checkout_lock(&checkout_dir)?;
    let lock = derive_cargo_lock(cargo_toml, &seed)?;
    verify_lock_pins_aidens(&lock, source)?;
    Ok(lock)
}

/// A work directory no other call uses. The clock alone is not enough: two threads
/// can read the same nanosecond, and the first to finish removes the directory.
pub(crate) fn lock_work_dir() -> std::path::PathBuf {
    static CALLS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let call = CALLS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    std::env::temp_dir().join(format!("aidens-lock-{}-{nonce}-{call}", std::process::id()))
}

/// Run `cargo metadata` on a temporary copy of the generated manifest, seeded with
/// `seed_lock`, and return the lock cargo wrote. The temporary tree is always removed.
pub(crate) fn derive_cargo_lock(cargo_toml: &str, seed_lock: &str) -> Result<String> {
    let dir = lock_work_dir();
    std::fs::create_dir_all(dir.join("src"))
        .with_context(|| format!("failed to create {}", dir.display()))?;
    let result = (|| -> Result<String> {
        std::fs::write(dir.join("Cargo.toml"), cargo_toml)?;
        std::fs::write(dir.join("src").join("main.rs"), "fn main() {}\n")?;
        std::fs::write(dir.join("Cargo.lock"), seed_lock)?;
        let output = std::process::Command::new("cargo")
            .args(["metadata", "--format-version", "1", "--manifest-path"])
            .arg(dir.join("Cargo.toml"))
            .stdout(std::process::Stdio::null())
            .output()
            .context("failed to run cargo to derive Cargo.lock (is cargo on PATH?)")?;
        if !output.status.success() {
            bail!(
                "cargo could not resolve the generated app: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            );
        }
        std::fs::read_to_string(dir.join("Cargo.lock")).context("cargo wrote no Cargo.lock")
    })();
    let _ = std::fs::remove_dir_all(&dir);
    result
}

fn read_checkout_lock(crate_dir: &Path) -> Result<String> {
    let lock_path = crate_dir
        .ancestors()
        .find(|dir| dir.join("Cargo.lock").is_file())
        .map(|dir| dir.join("Cargo.lock"))
        .ok_or_else(|| anyhow!("no Cargo.lock found above {}", crate_dir.display()))?;
    std::fs::read_to_string(&lock_path)
        .with_context(|| format!("failed to read {}", lock_path.display()))
}

/// Check that a lock file pins `aidens` to the requested source.
pub(crate) fn verify_lock_pins_aidens(lock: &str, source: &DependencySource) -> Result<()> {
    let parsed: toml::Value = toml::from_str(lock).context("Cargo.lock is not valid TOML")?;
    let packages = parsed
        .get("package")
        .and_then(toml::Value::as_array)
        .ok_or_else(|| anyhow!("Cargo.lock has no [[package]] entries"))?;
    let entry = packages
        .iter()
        .find(|package| package.get("name").and_then(toml::Value::as_str) == Some("aidens"))
        .ok_or_else(|| anyhow!("Cargo.lock does not pin the aidens crate"))?;
    let source_field = entry.get("source").and_then(toml::Value::as_str);
    match source {
        DependencySource::Path(_) => {
            if source_field.is_some() {
                bail!("Cargo.lock pins aidens to a registry/git source, not the path source");
            }
        }
        DependencySource::Git { url, rev } => {
            let expected = format!("git+{url}?rev={rev}#{rev}");
            if source_field != Some(expected.as_str()) {
                bail!(
                    "Cargo.lock aidens source {:?} does not match the requested git pin {expected}",
                    source_field
                );
            }
        }
    }
    Ok(())
}

pub(crate) fn render_cargo_toml(package_name: &str, source: &DependencySource) -> Result<String> {
    let aidens_dep = match source {
        DependencySource::Path(path) => {
            let path = path
                .to_str()
                .ok_or_else(|| anyhow!("AiDENs source path is not UTF-8"))?;
            format!("{{ path = {} }}", toml::Value::String(path.to_owned()))
        }
        DependencySource::Git { url, rev } => format!(
            "{{ git = {}, rev = {} }}",
            toml::Value::String(url.clone()),
            toml::Value::String(rev.clone())
        ),
    };
    Ok(format!(
        r#"[package]
name = "{package_name}"
version = "0.1.0"
edition = "2021"

[workspace]

[dependencies]
aidens = {aidens_dep}
anyhow = "1"
tokio = {{ version = "1", features = ["rt-multi-thread", "macros"] }}
"#
    ))
}

pub(crate) fn render_main_rs() -> String {
    r#"use aidens::prelude::*;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    // The request comes from the operator, e.g. `cargo run -- "read Cargo.toml"`.
    let request = std::env::args().skip(1).collect::<Vec<_>>().join(" ");
    if request.trim().is_empty() {
        anyhow::bail!("usage: cargo run -- \"read <relative-path>\"");
    }
    let config = format!("{}/aidens.toml", env!("CARGO_MANIFEST_DIR"));
    let app = AiDENsApp::from_config(config).build().await?;
    let output = app.run_once(request).await?;
    println!("{}", output.text);
    // A refused or failed turn (absent file, path outside the sandbox, blocked tool)
    // must not look like success to the operator or to a calling script.
    if output.turn_receipt.final_state != TurnFinalStateV1::FinalOutput {
        anyhow::bail!(
            "run did not complete ({:?}); see receipts under target/aidens-receipts",
            output.turn_receipt.final_state
        );
    }
    Ok(())
}
"#
    .into()
}

pub(crate) fn render_coding_agent_mock_response() -> String {
    // The fixture names the path the operator asked for (grammar: `read <path>`);
    // the registered repo-read tool and its sandbox decide whether it is readable.
    let tool_call = format!(
        r#"{{"tool_call":{{"tool_id":"aidens:repo-read:1","input":{{"path":{}}}}}}}"#,
        aidens_provider_kit::MOCK_REQUEST_PATH_JSON_PLACEHOLDER
    );
    format!(
        "{tool_call}{TEST_AGENT_MOCK_RESPONSE_DELIMITER}Read evidence:\n{{{{last_tool_content}}}}"
    )
}

pub(crate) fn render_scaffold_manifest(
    profile: AiDENsProfile,
    package_name: &str,
    files: &[String],
) -> Result<String> {
    Ok(serde_json::to_string_pretty(&serde_json::json!({
        "schema": "AiDENsScaffoldManifestV1",
        "app_id": package_name,
        "profile_id": profile.id(),
        "support_tier": profile.product_surface_status(),
        "support_note": profile.product_surface_note(),
        "provider_route": if profile == AiDENsProfile::CodingAgent {
            "explicit-mock-fixture"
        } else {
            "disabled"
        },
        "receipt_store": format!("target/aidens-receipts/{package_name}"),
        "sandbox_root": ".",
        "files": files,
        "readiness_claim": "scaffold-generated; run receipts and smoke tests before claiming a completed app run",
        "canonical_owners": {
            "receipt_truth": "aidens-receipts / owner crate records",
            "tool_runtime": "llm-tool-runtime through aidens-tool-kit",
            "provider_route": "aidens-provider-kit route receipt"
        },
        "forbidden_claims": [
            "production-cloud-ready",
            "broad-autonomy-ready",
            "canonical-truth-owner",
            "v11B-complete",
            "v11C-complete"
        ],
        "reason_codes": [
            "scaffold-manifest-first",
            "explicit-mock-route",
            "receipt-store-declared",
            "side-effect-tools-not-enabled-by-default"
        ]
    }))?)
}

pub(crate) fn render_generated_readme(
    package_name: &str,
    profile: AiDENsProfile,
    cfg: &AiDENsConfigV1,
) -> String {
    let provider = match cfg.provider.kind.as_str() {
        "ollama" => format!(
            "local Ollama model `{}` at `{}`. This template configures no API key.",
            cfg.provider.model.as_deref().unwrap_or("unset"),
            cfg.provider.base_url.as_deref().unwrap_or("unset")
        ),
        "mock" => "explicit mock fixture; no model is called. It understands exactly one request \
form, `read <relative-path>` (for example `aidens run --config aidens.toml \"read Cargo.toml\"`), \
reads that file through the repository-read tool, and refuses anything else without a tool call. \
Regenerate with `aidens new ... --ollama-model <model>` or edit `[provider]` for a real local model."
            .to_string(),
        _ => "disabled. Nothing answers until you set `[provider]` (for example \
`aidens new ... --ollama-model <model>`)."
            .to_string(),
    };
    let memory = match cfg.memory.store_root.as_deref() {
        Some(root) => format!(
            "durable store at `{root}`, namespace `{package_name}`. Runs read it before the model is called.\n\n\
```bash\n\
aidens memory add --config aidens.toml \"a fact worth remembering\"\n\
aidens memory search --config aidens.toml \"fact\"\n\
```\n\n\
Stored facts are notes, not verified claims. The default embedder is local Ollama `nomic-embed-text`; each run's receipts name the one used."
        ),
        None => "off for this profile.".to_string(),
    };
    format!(
        r#"# {package_name}

Generated AiDENs app, profile `{profile_id}`.

## Run it

```bash
aidens run --config aidens.toml "your prompt"
```

Every run writes receipts under `target/aidens-receipts/{package_name}`:

```bash
aidens receipts list --config aidens.toml
```

## What is wired

- Provider: {provider}
- Tools: {tools}. Read-only tools run without approval.
- Side effects: writes, shell and network tools stay blocked until you pass a scoped
  permit: `aidens run --config aidens.toml --permit-json <grant.json> "..."`. See `docs/permits.md`.
- Memory: {memory}
- Network policy: `{network_policy}`.

## Build as a Rust app

`Cargo.toml` depends on the AiDENs source this app was generated from, and `Cargo.lock`
is included for `cargo build --locked`. By default the dependency is the path of that
source checkout, which must stay in place. Generated with `AIDENS_GIT_URL` and
`AIDENS_GIT_REV` set, the dependency is a pinned git commit instead.

## What this is not

A generated app is a starting point. It is not a release, and a run is only evidence of
what its receipts record. Inspect `aidens-scaffold-manifest.json` and the receipts before
claiming anything works.
"#,
        profile_id = profile.id(),
        tools = if cfg.tools.enabled_bundles.is_empty() {
            "none".to_string()
        } else {
            cfg.tools.enabled_bundles.join(", ")
        },
        network_policy = cfg.security.network_policy,
    )
}

pub(crate) fn render_generated_agent_doc(package_name: &str) -> String {
    format!(
        r#"# Agent Operator Notes

Agent: `{package_name}`

This project is a runnable AiDENs coding-agent scaffold. It uses AiDENs as the orchestration/profile/policy/product layer and delegates execution evidence to the configured runner and receipt log.

Do not add cloud provider support by editing prompt text. Provider support must be implemented and tested before it can be marked executable.

Do not claim this scaffold is a completed app run until material operation receipts exist and the generated smoke test passes.

The generated default is intentionally safe:

- explicit mock provider fixture only
- repository sandbox scoped to this project directory
- no write/admin tool exposure by default
- receipt log enabled
"#
    )
}

pub(crate) fn render_tools_doc() -> String {
    r#"# Tools

Default exposed tool bundles:

- `repo-read`
- `repo-list`
- `file-stat`
- `repo-search`
- `patch-propose`

The generated config does not enable `patch-apply`, `run-checks`, shell, network, or admin tools. Add side-effect tools only with scoped permits and tests.
"#
    .into()
}

pub(crate) fn render_permits_doc() -> String {
    r#"# Permits

Read-only inspection tools do not need permits.

Any file write, patch apply, shell command, network operation, queue/admin action, or other side-effect tool must be permit-gated with an explicit scope. Do not grant broad write or admin access by default.
"#
    .into()
}

pub(crate) fn render_receipts_doc(package_name: &str) -> String {
    format!(
        r#"# Receipts

This scaffold uses full receipt level.

Default receipt store:

```text
target/aidens-receipts/{package_name}
```

Inspect receipts from the AiDENs workspace:

```bash
cargo run -p aidens-cli -- receipts list --config path/to/{package_name}/aidens.toml
```

The run report records provider route, tool exposure, tool calls, stop rules, agency policy report IDs, degraded paths, and failures.

User-visible completion depends on durable receipt records. A final string alone is not evidence of completion.
"#
    )
}

pub(crate) fn render_smoke_test(app_id: &str) -> String {
    format!(
        r#"use aidens::prelude::*;

#[test]
fn generated_plan_is_safe_and_visible() {{
    let plan = AiDENsProfile::CodingAgent
        .expand("{app_id}")
        .expect("generated profile expands");

    assert!(!plan.dangerous_auto_approval);
    assert!(plan.validate().is_ok());
    assert!(plan.risk_summary().contains("permit_required=true"));
}}

#[test]
fn generated_config_is_receipt_first_and_secret_free() {{
    let manifest = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("aidens-scaffold-manifest.json"),
    )
    .expect("generated scaffold manifest is readable");
    assert!(manifest.contains("\"schema\": \"AiDENsScaffoldManifestV1\""));
    assert!(manifest.contains("\"receipt_store\""));
    assert!(manifest.contains("\"explicit-mock-route\""));

    let config = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("aidens.toml"),
    )
    .expect("generated scaffold config is readable");
    assert!(config.contains("kind = \"mock\""));
    assert!(config.contains("receipt_level = \"full\""));
    assert!(config.contains("store_root = \"target/aidens-receipts/{app_id}\""));
    assert!(!config.contains("api_key"));
    assert!(!config.contains("secret"));
    assert!(!config.contains("token"));
    assert!(!config.contains("patch-apply"));
    assert!(!config.contains("run-checks"));
}}
"#
    )
}
