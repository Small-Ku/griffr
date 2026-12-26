use griffr_gui::client::{Action, Client, Snapshot};

#[test]
fn native_preflight_uses_runtime_identity_and_rejects_stale_version() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path();
    let config = path.join("config.ini");
    let write_version = |version: &str| {
        let plain = format!(
        "[game]\nappcode=6LL0KJuqHBVz33WK\nregion=cn\nchannel=1\nsub_channel=1\nversion={version}\nentry=Endfield.exe\n"
    );
        let bytes = griffr_hypergryph_api::crypto::encrypt_game_files(plain.as_bytes()).unwrap();
        std::fs::write(&config, bytes).unwrap();
    };
    write_version("1.0.0");
    std::fs::write(path.join("Endfield.exe"), b"inert fixture").unwrap();
    let current = compio::runtime::Runtime::new()
        .unwrap()
        .block_on(griffr_runtime::inspect_local(path))
        .unwrap();
    assert_eq!(current.local.game.as_deref(), Some("endfield"));
    let snapshot = Snapshot {
        local: current.local,
        launch_state: Some(current.launch_state),
        update: Err("offline".into()),
        preflight: Ok(()),
    };
    let preflight = || {
        Client::Native.execute_job(Action::LaunchPreflight, &snapshot, |_| {
            panic!("unexpected event")
        })
    };
    assert!(preflight().unwrap().ends_with("Endfield.exe"));
    write_version("1.0.1");
    assert!(preflight()
        .unwrap_err()
        .contains("identity or version changed"));
}
