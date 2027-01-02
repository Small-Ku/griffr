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

#[test]
fn native_install_worker_protects_a_populated_destination() {
    use griffr_core::{GameId, GameTarget, RegionId};

    let temp = tempfile::tempdir().unwrap();
    let existing = temp.path().join("existing.txt");
    std::fs::write(&existing, b"keep").unwrap();
    let target = GameTarget::yostar(GameId::ARKNIGHTS, RegionId::En).unwrap();
    let error = Client::Native
        .install_job(target, temp.path().into(), |_| {
            panic!("unexpected progress")
        })
        .unwrap_err();
    assert!(error.contains("not empty"));
    assert_eq!(std::fs::read(&existing).unwrap(), b"keep");
    assert_eq!(std::fs::read_dir(temp.path()).unwrap().count(), 1);
}
