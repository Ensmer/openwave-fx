//! The host against the test plugin (`crates/test-plugin`): a stereo-only
//! gain that saves its gain and claims 16 frames of latency.

use crate::{only_admins_can_change, only_admins_can_change_folder};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use openwave_fx_dsp::{Effect, Vst3Config};

use crate::{Plugin, Policy, State, classes, installed, take_errors};

const RATE: f32 = 48_000.0;

/// A new folder holding the plugin as `Test.vst3`, a bundle like a real one.
fn folder() -> PathBuf {
    static N: AtomicUsize = AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!(
        "openwave-fx-vst3-{}-{}",
        std::process::id(),
        N.fetch_add(1, Ordering::Relaxed)
    ));
    // Left by an earlier run, with its crash markers.
    let _ = std::fs::remove_dir_all(&dir);
    let inner = dir.join(r"plugins\Test.vst3\Contents\x86_64-win");
    std::fs::create_dir_all(&inner).unwrap();
    std::fs::copy(openwave_fx_test_plugin::dll(), inner.join("Test.vst3")).unwrap();
    dir
}

fn config(dir: &Path) -> Vst3Config {
    Vst3Config {
        path: dir.join(r"plugins\Test.vst3").display().to_string(),
        ..Default::default()
    }
}

/// The test plugin's state for a normalized gain (0.5 is unity).
fn gain(value: f64) -> State {
    State {
        component: Some(value.to_le_bytes().to_vec()),
        controller: None,
    }
}

fn run(effect: &mut dyn Effect, channels: usize, frames: usize) -> Vec<f32> {
    let mut x = vec![0.25; frames * channels];
    effect.process(&mut x);
    x
}

fn all_near(x: &[f32], want: f32) -> bool {
    x.iter().all(|s| (s - want).abs() < 1e-6)
}

#[test]
fn finds_the_effect_in_a_bundle() {
    let dir = folder();
    let dlls = installed(&dir.join("plugins"));
    assert_eq!(dlls.len(), 1, "{dlls:?}");
    let found = classes(Path::new(&config(&dir).path)).unwrap();
    assert_eq!(found.len(), 1, "the controller is not an effect: {found:?}");
    assert_eq!(found[0].name, openwave_fx_test_plugin::NAME);
    assert_eq!(found[0].vendor, "openwave-fx");
    assert_eq!(found[0].id.len(), 32);
    // By class id too.
    let mut named = config(&dir);
    named.class = Some(found[0].id.to_lowercase());
    Plugin::load(&named).unwrap();
    named.class = Some("0".repeat(32));
    assert!(Plugin::load(&named).is_err());
}

#[test]
fn processes_mono_stereo_and_long_blocks() {
    let dir = folder();
    let mut c = config(&dir);
    gain(0.25).write_to(&mut c);
    let mut plugin = Plugin::load(&c).unwrap();
    assert!(all_near(&run(&mut plugin, 1, 4), 0.25), "not prepared: dry");
    assert_eq!(plugin.latency(), 0);
    // The plugin is stereo only; a mono stream goes through it all the same.
    for channels in [1, 2] {
        plugin.prepare(RATE, channels);
        assert_eq!(plugin.latency(), openwave_fx_test_plugin::LATENCY as usize);
        assert!(all_near(&run(&mut plugin, channels, 480), 0.125));
        assert!(all_near(&run(&mut plugin, channels, 10_000), 0.125));
    }
    assert_eq!(take_errors(), Vec::<String>::new());
}

#[test]
fn saves_what_changes() {
    let dir = folder();
    let mut plugin = Plugin::load(&config(&dir)).unwrap();
    plugin.prepare(RATE, 1);
    assert!(all_near(&run(&mut plugin, 1, 8), 0.25), "default: unity");
    // As the editor does it.
    plugin.apply(&[(0, 1.0)]);
    assert!(all_near(&run(&mut plugin, 1, 8), 0.5));
    assert_eq!(plugin.component_state(), gain(1.0).component);
}

#[test]
fn a_remote_changes_the_running_plugin_until_it_closes() {
    let dir = folder();
    let mut plugin = Plugin::load(&config(&dir)).unwrap();
    plugin.prepare(RATE, 1);
    let remote = plugin.remote();
    let mut louder = config(&dir);
    gain(1.0).write_to(&mut louder);
    assert!(remote.set_state(&louder));
    assert!(all_near(&run(&mut plugin, 1, 8), 0.5));
    assert!(!remote.set_state(&config(&dir)), "no settings to give");
    drop(plugin);
    assert!(!remote.set_state(&louder), "closed");
}

#[test]
fn state_goes_through_the_config() {
    let mut c = Vst3Config::default();
    let state = State {
        component: Some(vec![0, 255, 7]),
        controller: Some(vec![1]),
    };
    state.write_to(&mut c);
    assert_eq!(State::from_config(&c).unwrap(), state);
    c.state = Some("not base64!".into());
    assert!(State::from_config(&c).is_err());
}

fn policy(dir: &Path) -> Policy {
    Policy {
        folder: dir.join("plugins"),
        added: Vec::new(),
        trusted: only_admins_can_change,
        approved: |_| true,
        markers: dir.join("markers"),
    }
}

fn markers(dir: &Path) -> Vec<String> {
    std::fs::read_dir(dir.join("markers"))
        .map(|d| {
            d.flatten()
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default()
}

#[test]
fn loads_only_approved_plugins_from_the_folder() {
    let dir = folder();
    let c = config(&dir);
    let why = |p: &Policy| p.load(&c).err().unwrap();
    let mut p = policy(&dir);
    p.approved = |_| false;
    assert!(why(&p).contains("not approved"));
    let mut p = policy(&dir);
    p.folder = dir.join("elsewhere");
    std::fs::create_dir_all(&p.folder).unwrap();
    assert!(why(&p).contains("not in"));
    // Stepping out of the folder does not get in.
    p.folder = dir.join("elsewhere");
    let sneaky = Vst3Config {
        path: format!(r"{}\..\plugins\Test.vst3", p.folder.display()),
        ..Default::default()
    };
    assert!(p.load(&sneaky).err().unwrap().contains("not in"));
    assert!(policy(&dir).load(&c).is_ok());
}

#[test]
fn the_marker_goes_once_the_plugin_is_proven_or_closed() {
    let dir = folder();
    let p = policy(&dir);
    let c = config(&dir);
    // Two streams at once: neither blames the other.
    let one = p.load(&c).unwrap();
    let mut two = p.load(&c).unwrap();
    assert_eq!(markers(&dir).len(), 1, "{:?}", markers(&dir));
    drop(one);
    assert_eq!(markers(&dir).len(), 1, "the other is still new");
    two.prepare(RATE, 1);
    run(&mut two, 1, 3 * RATE as usize);
    let start = Instant::now();
    while !markers(&dir).is_empty() && start.elapsed() < Duration::from_secs(5) {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(markers(&dir).is_empty(), "proven: {:?}", markers(&dir));
    drop(two);
    drop(p.load(&c).unwrap());
    assert!(markers(&dir).is_empty(), "closed: {:?}", markers(&dir));
}

#[test]
fn a_plugin_that_crashed_stays_off_until_forgiven() {
    let dir = folder();
    let p = policy(&dir);
    let c = config(&dir);
    let held = p.load(&c).unwrap();
    let marker = dir.join("markers").join(&markers(&dir)[0]);
    drop(held);
    // What a dead process leaves behind.
    std::fs::write(&marker, "0").unwrap();
    let dll = Path::new(&c.path).join(r"Contents\x86_64-win\Test.vst3");
    for _ in 0..2 {
        assert!(p.load(&c).err().unwrap().contains("crashed"));
    }
    assert!(Policy::crashed(&p.markers, &dll));
    Policy::forgive(&p.markers, &dll).unwrap();
    assert!(!Policy::crashed(&p.markers, &dll));
    assert!(p.load(&c).is_ok());
}

/// The test plugin's config, set to do `what`.
fn set_to(dir: &Path, what: f64) -> Vst3Config {
    let mut c = config(dir);
    State {
        component: Some(what.to_le_bytes().to_vec()),
        controller: None,
    }
    .write_to(&mut c);
    c
}

#[test]
fn a_crash_is_caught_and_the_second_turns_the_plugin_off() {
    let dir = folder();
    let p = policy(&dir);
    let c = set_to(&dir, openwave_fx_test_plugin::CRASH_PROCESSING);
    let dll = Path::new(&c.path).join(r"Contents\x86_64-win\Test.vst3");
    for again in [false, true] {
        let mut plugin = p.load(&c).unwrap();
        plugin.prepare(RATE, 1);
        let remote = plugin.remote();
        assert_eq!(remote.crashed(), None);
        assert!(all_near(&run(&mut plugin, 1, 480), 0.25), "passes dry");
        assert!(
            all_near(&run(&mut plugin, 1, 480), 0.25),
            "not called again"
        );
        assert_eq!(plugin.latency(), 0);
        let said = remote.crashed().unwrap();
        assert_eq!(said.contains("so it is off"), again, "{said}");
        assert_eq!(remote.crashed(), None, "told once");
        assert_eq!(Policy::crashed(&p.markers, &dll), again);
        drop(plugin);
    }
    assert!(p.load(&c).err().unwrap().contains("crashed"));
    Policy::forgive(&p.markers, &dll).unwrap();
    assert!(p.load(&c).is_ok());
}

#[test]
fn a_crash_taking_new_settings_is_caught() {
    let dir = folder();
    let mut plugin = Plugin::load(&config(&dir)).unwrap();
    plugin.prepare(RATE, 1);
    let remote = plugin.remote();
    assert!(!remote.set_state(&set_to(&dir, openwave_fx_test_plugin::CRASH_SET_STATE)));
    assert!(remote.crashed().is_some());
    assert!(all_near(&run(&mut plugin, 1, 8), 0.25), "passes dry");
}

#[test]
fn a_plugin_that_crashes_loading_is_off_at_once() {
    let dir = folder();
    let p = policy(&dir);
    let c = set_to(&dir, openwave_fx_test_plugin::CRASH_SET_STATE);
    assert!(p.load(&c).err().unwrap().contains("crashed while loading"));
    let dll = Path::new(&c.path).join(r"Contents\x86_64-win\Test.vst3");
    assert!(Policy::crashed(&p.markers, &dll));
}

/// Run by the test below, in a process of its own to lose.
#[test]
fn doomed_process() {
    let Some(dir) = std::env::var_os("OPENWAVE_FX_DOOMED") else {
        return;
    };
    // No error dialog for this one.
    unsafe {
        windows::Win32::System::Diagnostics::Debug::SetErrorMode(
            windows::Win32::System::Diagnostics::Debug::SEM_NOGPFAULTERRORBOX,
        )
    };
    let dir = PathBuf::from(dir);
    let c = set_to(&dir, openwave_fx_test_plugin::CRASH_THREAD);
    let mut plugin = policy(&dir).load(&c).unwrap();
    plugin.prepare(RATE, 1);
    run(&mut plugin, 1, 8);
}

#[test]
fn a_crash_nothing_catches_turns_the_plugin_off_on_the_way_down() {
    let dir = folder();
    let c = config(&dir);
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "tests::doomed_process"])
        .env("OPENWAVE_FX_DOOMED", &dir)
        .output()
        .unwrap()
        .status;
    assert!(!status.success(), "it should have died");
    let dll = Path::new(&c.path).join(r"Contents\x86_64-win\Test.vst3");
    assert!(
        Policy::crashed(&dir.join("markers"), &dll),
        "{:?}",
        markers(&dir)
    );
}

#[test]
fn an_added_folder_is_for_plugins_only_administrators_can_change() {
    let dir = folder();
    let c = config(&dir);
    let mut p = policy(&dir);
    p.folder = dir.join("system");
    std::fs::create_dir_all(&p.folder).unwrap();
    assert!(p.load(&c).err().unwrap().contains("not in a plugin folder"));
    // Added, but this user made it.
    p.added = vec![dir.join("plugins")];
    let why = p.load(&c).err().unwrap();
    assert!(why.contains("can be changed by"), "{why}");
    p.trusted = |_, _| Ok(());
    assert!(p.load(&c).is_ok());
}

#[test]
fn windows_own_files_are_administrators_only() {
    let windows = PathBuf::from(std::env::var_os("SystemRoot").unwrap());
    // A folder with few files in it, all Windows' own.
    let folder = windows.join(r"System32\drivers\etc");
    let hosts = folder.join("hosts");
    only_admins_can_change(&hosts, &folder).unwrap();
    only_admins_can_change_folder(&folder).unwrap();
    assert!(only_admins_can_change_folder(&std::env::temp_dir()).is_err());
    let share = Path::new(r"\\server\share\x.vst3");
    assert!(only_admins_can_change(share, Path::new(r"\\server\share")).is_err());
}
