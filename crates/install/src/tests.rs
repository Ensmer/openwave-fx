use super::*;

const WAVE: &str = "{0.0.1.00000000}.{a9cda7d4-eb80-4f47-b861-d7d079e61f8d}";
const DRIVER_FX: &str = "{62dc1a93-ae24-464c-a43e-452f824c4250}";

fn temp(name: &str) -> PathBuf {
    let dir =
        std::env::temp_dir().join(format!("openwave-fx-install-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// A machine with a microphone's empty effects key, the DLL built in `dir`.
fn setup(name: &str) -> (MemRegistry, Paths) {
    let dir = temp(name);
    std::fs::write(dir.join(DLL_NAME), b"dll").unwrap();
    let mut reg = MemRegistry::default();
    reg.add_key(&fx_key(WAVE));
    reg.add_key(&props_key(WAVE));
    let paths = Paths {
        source_dll: Some(dir.join(DLL_NAME)),
        dll: dir.join("Program Files").join(DLL_NAME),
        backups: dir.join("backup"),
        config: dir.join("config.toml"),
    };
    (reg, paths)
}

fn install(reg: &mut MemRegistry, paths: &Paths, replace: bool) -> anyhow::Result<Vec<Action>> {
    let actions = plan_install(reg, paths, WAVE, replace)?;
    apply(reg, &actions)?;
    Ok(actions)
}

fn uninstall(reg: &mut MemRegistry, paths: &Paths) {
    let actions = plan_uninstall(reg, paths, WAVE).unwrap();
    apply(reg, &actions).unwrap();
}

#[test]
fn values_round_trip() {
    assert_eq!(Value::sz("Both").strings(), ["Both"]);
    assert_eq!(Value::multi_sz(&["a", "bc"]).strings(), ["a", "bc"]);
    assert_eq!(Value::dword(15).as_dword(), Some(15));
    assert!(Value::sz(&CLSID_TEXT.to_lowercase()).names(CLSID_TEXT));
    let b = Backup {
        endpoint: WAVE.into(),
        values: BTreeMap::from([
            (STREAM.to_string(), Value::sz(DRIVER_FX)),
            (STREAM_MODES.to_string(), Value::multi_sz(&[DEFAULT_MODE])),
        ]),
    };
    assert_eq!(toml::from_str::<Backup>(&b.to_text()).unwrap(), b);
    assert_eq!(
        endpoint_guid(WAVE),
        "{a9cda7d4-eb80-4f47-b861-d7d079e61f8d}"
    );
}

#[test]
fn installs_on_a_free_mic_and_uninstalls_cleanly() {
    let (mut reg, paths) = setup("free");
    let before = reg.clone();
    assert_eq!(mic_fx(&reg, WAVE).unwrap(), MicFx::Free);

    let actions = install(&mut reg, &paths, false).unwrap();
    assert!(actions.iter().any(|a| matches!(a, Action::CopyFile { .. })));
    assert_eq!(mic_fx(&reg, WAVE).unwrap(), MicFx::Installed);
    assert_eq!(installed_mics(&reg).unwrap(), [WAVE.to_string()]);
    assert_eq!(std::fs::read(&paths.dll).unwrap(), b"dll");
    let server = format!(r"{CLASS_KEY}\{CLSID_TEXT}\InprocServer32");
    assert_eq!(
        reg.value(&server, "").unwrap(),
        Some(Value::sz(&paths.dll.display().to_string()))
    );
    let apo = format!(r"{APO_KEY}\{CLSID_TEXT}");
    assert_eq!(reg.value(&apo, "Flags").unwrap(), Some(Value::dword(FLAGS)));
    assert_eq!(
        reg.value(&fx_key(WAVE), STREAM_MODES).unwrap(),
        Some(Value::multi_sz(&[DEFAULT_MODE]))
    );

    // The config is there for everyone to edit, keeping what it had.
    assert!(
        std::fs::read_to_string(&paths.config)
            .unwrap()
            .starts_with("# openwave-fx")
    );
    std::fs::write(&paths.config, "# edited\n").unwrap();

    // Again: only the DLL copy and the sharing are left to do.
    let again = plan_install(&reg, &paths, WAVE, false).unwrap();
    apply(&mut reg, &again).unwrap();
    assert_eq!(
        std::fs::read_to_string(&paths.config).unwrap(),
        "# edited\n"
    );
    assert!(
        again
            .iter()
            .all(|a| matches!(a, Action::CopyFile { .. } | Action::ShareFile { .. })),
        "{again:?}"
    );

    uninstall(&mut reg, &paths);
    assert_eq!(mic_fx(&reg, WAVE).unwrap(), MicFx::Free);
    assert!(!Backup::path(&paths.backups, WAVE).exists());
    let unregister = plan_unregister(&reg, &paths).unwrap();
    apply(&mut reg, &unregister).unwrap();
    assert!(!paths.dll.exists());
    assert_eq!(reg.keys, before.keys, "everything as it was");
}

#[test]
fn leaves_driver_effects_alone_unless_told() {
    let (mut reg, paths) = setup("taken");
    let key = fx_key(WAVE);
    reg.set(&key, STREAM, &Value::sz(DRIVER_FX), false).unwrap();
    reg.set(
        &key,
        STREAM_MODES,
        &Value::multi_sz(&["{other-mode}"]),
        false,
    )
    .unwrap();
    reg.set(
        &key,
        COMPOSITE_STREAM,
        &Value::multi_sz(&[DRIVER_FX]),
        false,
    )
    .unwrap();
    reg.set(
        &format!(r"{APO_KEY}\{DRIVER_FX}"),
        "FriendlyName",
        &Value::sz("Driver Effects"),
        true,
    )
    .unwrap();
    let before = reg.clone();

    let err = plan_install(&reg, &paths, WAVE, false).unwrap_err();
    assert_eq!(
        err.downcast_ref::<InstallError>(),
        Some(&InstallError::Taken(vec!["Driver Effects".into()]))
    );

    install(&mut reg, &paths, true).unwrap();
    assert_eq!(mic_fx(&reg, WAVE).unwrap(), MicFx::Installed);
    assert_eq!(reg.value(&key, COMPOSITE_STREAM).unwrap(), None);
    // Installing again keeps the first backup (the driver's values).
    install(&mut reg, &paths, true).unwrap();

    uninstall(&mut reg, &paths);
    assert_eq!(
        reg.values(&key).unwrap(),
        before.values(&key).unwrap(),
        "driver effects back"
    );
}

#[test]
fn refuses_a_mic_without_effect_settings() {
    let (mut reg, paths) = setup("nosettings");
    reg.delete_key(&fx_key(WAVE)).unwrap();
    let err = plan_install(&reg, &paths, WAVE, true).unwrap_err();
    assert_eq!(
        err.downcast_ref::<InstallError>(),
        Some(&InstallError::NoSettings)
    );
    // Setting a value on a missing key fails rather than creating it.
    assert!(
        apply(
            &mut reg,
            &[Action::Set {
                key: fx_key(WAVE),
                name: STREAM.into(),
                value: Value::sz(CLSID_TEXT),
                create: false,
            }]
        )
        .is_err()
    );
}

#[test]
fn uninstall_without_backup_removes_only_the_filter() {
    let (mut reg, paths) = setup("nobackup");
    let key = fx_key(WAVE);
    reg.set(&key, PREMIX, &Value::sz(DRIVER_FX), false).unwrap();
    reg.set(&key, STREAM, &Value::sz(CLSID_TEXT), false)
        .unwrap();
    uninstall(&mut reg, &paths);
    assert_eq!(reg.value(&key, PREMIX).unwrap(), Some(Value::sz(DRIVER_FX)));
    assert_eq!(reg.value(&key, STREAM).unwrap(), None);
    assert!(plan_uninstall(&reg, &paths, WAVE).unwrap().is_empty());
}

#[test]
fn reports_enhancements_off() {
    let (mut reg, _) = setup("sysfx");
    assert!(!enhancements_off(&reg, WAVE).unwrap());
    reg.set(&props_key(WAVE), DISABLE_SYSFX, &Value::dword(1), false)
        .unwrap();
    assert!(enhancements_off(&reg, WAVE).unwrap());
}

#[test]
fn remove_matches_ids_in_any_case_and_unregisters_last() {
    let (mut reg, paths) = setup("remove");
    let other = "{0.0.1.00000000}.{0f0f0f0f-0000-0000-0000-000000000000}";
    reg.add_key(&fx_key(other));
    install(&mut reg, &paths, false).unwrap();
    let actions = plan_install(&reg, &paths, other, false).unwrap();
    apply(&mut reg, &actions).unwrap();

    // Windows gives the ID in upper case; the registry keys are lower case.
    let (actions, left) = plan_remove(&reg, &paths, Some(&WAVE.to_uppercase())).unwrap();
    assert_eq!(left.len(), 1, "the other mic keeps it");
    assert!(!actions.iter().any(|a| matches!(a, Action::DeleteKey(_))));
    apply(&mut reg, &actions).unwrap();

    let (actions, left) = plan_remove(&reg, &paths, None).unwrap();
    assert!(left.is_empty());
    assert!(actions.iter().any(|a| matches!(a, Action::DeleteKey(_))));
    apply(&mut reg, &actions).unwrap();
    assert!(installed_mics(&reg).unwrap().is_empty());
    assert!(!paths.dll.exists());
}

#[test]
fn system_paths_use_program_files_and_program_data() {
    let p = Paths::system(None);
    assert!(p.dll.ends_with(Path::new("openwave-fx").join(DLL_NAME)));
    assert!(p.backups.ends_with(Path::new("openwave-fx").join("backup")));
}
