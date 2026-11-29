//! P3 (R05) pins: in `sealed_local` mode `select_backend` never returns the
//! Host backend unless `sealed_allow_host_backend` is explicitly set, for
//! every preference string — including `auto`, `container` with no reachable
//! runtime, and unknown/typo values. Assertions are environment-robust: a
//! successfully detected container runtime is acceptable; Host never is.

use check_runner::{select_backend, BackendConfig, ExecutionBackendKind, RunnerError};

fn sealed(preference: &str) -> BackendConfig {
    BackendConfig {
        mode: "sealed_local".into(),
        execution_backend_preference: preference.into(),
        // Forces container detection to fail so the fallback path is exercised.
        container_runtime_preference: "nonexistent_runtime".into(),
        sealed_allow_host_backend: false,
        rust_image: "rust:1.75".into(),
        command_timeout_secs: 30,
        memory_limit: "1g".into(),
        cpu_limit: "1.0".into(),
    }
}

fn never_host(preference: &str) {
    match select_backend(&sealed(preference)) {
        Ok(backend) => assert_ne!(
            backend.kind(),
            ExecutionBackendKind::Host,
            "sealed preference {preference:?} silently fell back to Host"
        ),
        Err(error) => assert!(
            matches!(
                error,
                RunnerError::SealedModeUnsupported { .. } | RunnerError::NoContainerRuntime
            ),
            "unexpected refusal for {preference:?}: {error}"
        ),
    }
}

#[test]
fn sealed_auto_without_opt_in_never_falls_back_to_host() {
    never_host("auto");
}

#[test]
fn sealed_container_without_runtime_never_falls_back_to_host() {
    never_host("container");
}

#[test]
fn sealed_unknown_or_typo_preference_never_selects_host() {
    for preference in ["", "hots", "HOST", "Host", " host", "docker", "podman"] {
        never_host(preference);
    }
}

#[test]
fn sealed_auto_with_unavailable_runtime_is_refused_not_host() {
    // Unknown runtime preferences fall through to probing docker/podman/nerdctl,
    // so a runner with a real container runtime legitimately selects it. The
    // pinned property is that sealed `auto` is a container or a refusal, and
    // that the refusal is the sealed-mode one when nothing is reachable.
    match select_backend(&sealed("auto")) {
        Ok(backend) => assert_eq!(
            backend.kind(),
            ExecutionBackendKind::Container,
            "sealed auto selected a non-container backend"
        ),
        Err(error) => assert!(
            matches!(error, RunnerError::SealedModeUnsupported { .. }),
            "{error}"
        ),
    }
}

#[test]
fn explicit_opt_in_is_the_only_route_to_host_in_sealed_mode() {
    let mut config = sealed("host");
    assert!(select_backend(&config).is_err());
    config.sealed_allow_host_backend = true;
    let backend = select_backend(&config).expect("explicit opt-in selects host");
    assert_eq!(backend.kind(), ExecutionBackendKind::Host);
}
