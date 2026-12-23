//! Runs against the real login keychain, in its own process because the other tests replace the
//! process-wide credential store with an in-memory one.
#![cfg(target_os = "macos")]

use lilia_harness::{LiliaHarnessRuntime, LiliaMode, LiliaProviderProfile, delete_provider_secret};
use uuid::Uuid;

#[test]
fn macos_save_provider_rotates_credential_key_when_existing_entry_owned_by_another_binary() {
    if !lilia_platform::check_keyring_status().available {
        return;
    }

    struct SeededAndRotatedGuard {
        seeded_key: String,
        rotated_key: Option<String>,
    }

    impl Drop for SeededAndRotatedGuard {
        fn drop(&mut self) {
            let _ = std::process::Command::new("/usr/bin/security")
                .args([
                    "delete-generic-password",
                    "-s",
                    lilia_platform::DEFAULT_CREDENTIAL_SERVICE,
                    "-a",
                    &self.seeded_key,
                ])
                .output();
            if let Some(rotated) = self.rotated_key.as_deref() {
                let _ = delete_provider_secret(rotated);
            }
        }
    }

    let seeded_key = format!("test.lilia.crossbin.provider.{}", Uuid::new_v4());
    let mut guard = SeededAndRotatedGuard {
        seeded_key: seeded_key.clone(),
        rotated_key: None,
    };

    let status = std::process::Command::new("/usr/bin/security")
        .args([
            "add-generic-password",
            "-s",
            lilia_platform::DEFAULT_CREDENTIAL_SERVICE,
            "-a",
            &seeded_key,
            "-w",
            "old-secret",
        ])
        .status()
        .expect("run /usr/bin/security add-generic-password");
    assert!(status.success(), "failed to seed keychain entry");

    let home = tempfile::tempdir().expect("temp home");
    let runtime = LiliaHarnessRuntime::open_in_dir(home.path(), LiliaMode::Standard).expect("open");

    let profile = LiliaProviderProfile {
        id: "opencode-go-test".into(),
        label: "OpenCode Go".into(),
        protocol_family: "openai.chat-completions".into(),
        endpoint: "https://opencode.ai/inference/go/openai/v1".into(),
        model: "deepseek-v4.1-flash".into(),
        credential_key: seeded_key.clone(),
        is_default: true,
        models: vec!["deepseek-v4.1-flash".into()],
        ..Default::default()
    };

    runtime
        .save_provider_profile_with_secret(profile.clone(), None)
        .expect("save metadata without re-entering secret");
    assert!(runtime.has_registered_provider());

    let saved = runtime
        .save_provider_profile_with_secret(profile, Some("sk-rotated-fresh"))
        .expect("save with new secret should rotate credential_key");
    let rotated = saved[0].credential_key.clone();
    guard.rotated_key = Some(rotated.clone());

    assert_ne!(rotated, seeded_key);
    assert!(
        rotated.starts_with("provider.opencode-go-test."),
        "unexpected rotated key: {rotated}"
    );
    assert_eq!(
        lilia_harness::resolve_provider_credential(&rotated)
            .expect("resolve rotated credential")
            .as_deref(),
        Some("sk-rotated-fresh")
    );
}
