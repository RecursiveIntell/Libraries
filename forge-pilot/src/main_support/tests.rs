use super::provider::{masked_key, pick_api_key, ChatProviderConfig};
use super::storage::{
    detect_project_root, managed_storage_root_for_workspace, normalize_user_path,
};
use super::tui::AppState;
use std::fs;
use std::path::Path;
use tempfile::TempDir;

#[test]
fn normalize_user_path_expands_tilde() {
    let home = std::env::var("HOME").unwrap();
    let path = normalize_user_path(Path::new("~/forge-pilot-path-test"));
    assert_eq!(path, Path::new(&home).join("forge-pilot-path-test"));
}

#[test]
fn normalize_user_path_makes_relative_paths_absolute() {
    let cwd = std::env::current_dir().unwrap();
    let path = normalize_user_path(Path::new("forge-pilot-relative-test"));
    assert_eq!(path, cwd.join("forge-pilot-relative-test"));
}

#[test]
fn detect_project_root_walks_up_from_nested_source_folder() {
    let dir = TempDir::new().unwrap();
    fs::write(
        dir.path().join("Cargo.toml"),
        "[package]\nname='x'\nversion='0.1.0'\n",
    )
    .unwrap();
    let nested = dir.path().join("src/stores");
    fs::create_dir_all(&nested).unwrap();

    assert_eq!(detect_project_root(&nested), dir.path());
}

#[test]
fn managed_storage_root_prefers_project_root_over_source_subdir() {
    let dir = TempDir::new().unwrap();
    fs::write(dir.path().join("package.json"), "{ \"name\": \"x\" }").unwrap();
    let nested = dir.path().join("src/stores");
    fs::create_dir_all(&nested).unwrap();

    assert_eq!(
        managed_storage_root_for_workspace(&nested),
        dir.path().join(".forge-pilot")
    );
}

#[test]
fn prepare_runtime_layout_moves_managed_defaults_out_of_source_tree() {
    let dir = TempDir::new().unwrap();
    fs::write(
        dir.path().join("Cargo.toml"),
        "[package]\nname='x'\nversion='0.1.0'\n",
    )
    .unwrap();
    let nested = dir.path().join("src/stores");
    fs::create_dir_all(&nested).unwrap();

    let mut state = AppState {
        workspace_path: nested.clone(),
        namespace: "test".into(),
        memory_dir: nested.join("memory"),
        forge_db: nested.join("forge.db"),
        loop_interval_secs: 5,
        max_iterations: 4,
        provider: None,
    };

    state.prepare_runtime_layout().unwrap();

    assert_eq!(state.memory_dir, dir.path().join(".forge-pilot/memory"));
    assert_eq!(state.forge_db, dir.path().join(".forge-pilot/forge.db"));
    assert!(state.memory_dir.is_dir());
    assert!(state.forge_db.parent().expect("forge db parent").is_dir());
}

fn open_ai(previous: Option<&ChatProviderConfig>, typed_key: &str) -> ChatProviderConfig {
    ChatProviderConfig::open_ai(
        previous,
        "https://provider.example".into(),
        "some-model".into(),
        typed_key.into(),
    )
}

#[test]
fn a_typed_key_works_in_the_session_and_stays_out_of_the_settings_file() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("nested/tui-config.json");
    let state = AppState {
        provider: Some(open_ai(None, "typed-key-0123456789")),
        ..AppState::default()
    };
    assert_eq!(state.openai_api_key(""), "typed-key-0123456789");

    state.save_to(&path).unwrap();

    let text = fs::read_to_string(&path).unwrap();
    assert!(!text.contains("typed-key"), "{text}");
    let loaded = AppState::load_from(&path).unwrap();
    assert_eq!(loaded.openai_api_key(""), "");
    assert_eq!(
        loaded.openai_api_key("from-the-environment"),
        "from-the-environment"
    );
    assert_eq!(loaded.openai_base_url(), "https://provider.example");
}

#[test]
fn a_key_saved_by_an_earlier_version_keeps_working_until_it_is_replaced() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("tui-config.json");
    AppState::default().save_to(&path).unwrap();
    let mut file: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    file["provider"] = serde_json::json!({
        "provider": "open_ai",
        "base_url": "https://provider.example",
        "model": "some-model",
        "api_key": "saved-key-0123456789"
    });
    fs::write(&path, file.to_string()).unwrap();

    let mut state = AppState::load_from(&path).unwrap();
    assert_eq!(state.openai_api_key(""), "saved-key-0123456789");
    state.provider = Some(open_ai(state.provider.as_ref(), ""));
    state.save_to(&path).unwrap();
    let mut state = AppState::load_from(&path).unwrap();
    assert_eq!(state.openai_api_key(""), "saved-key-0123456789");

    state.provider = Some(open_ai(state.provider.as_ref(), "typed-key-0123456789"));
    state.save_to(&path).unwrap();
    assert!(!fs::read_to_string(&path).unwrap().contains("-key-"));
}

#[cfg(unix)]
#[test]
fn the_settings_file_is_for_its_owner_only() {
    use std::os::unix::fs::PermissionsExt;
    let dir = TempDir::new().unwrap();
    let old = dir.path().join("old.json");
    fs::write(&old, "{}").unwrap();
    fs::set_permissions(&old, fs::Permissions::from_mode(0o644)).unwrap();
    for path in [old, dir.path().join("new.json")] {
        AppState::default().save_to(&path).unwrap();
        let mode = fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600, "{}", path.display());
    }
}

#[test]
fn a_shown_key_gives_away_four_characters_at_most() {
    assert_eq!(masked_key("abcdefghijklmnop"), "ends in mnop");
    assert_eq!(masked_key("short-key"), "set");
}

#[test]
fn the_most_recent_choice_of_key_wins() {
    assert_eq!(pick_api_key("typed", "environment", "saved"), "typed");
    assert_eq!(pick_api_key(" ", "environment", "saved"), "environment");
    assert_eq!(pick_api_key("", "", "saved"), "saved");
    assert_eq!(pick_api_key("", "", ""), "");
}
