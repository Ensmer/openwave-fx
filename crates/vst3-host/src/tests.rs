//! The host against the test plugin (`crates/test-plugin`): a stereo-only
//! gain that saves its gain and claims 16 frames of latency.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use openwave_fx_dsp::{Effect, Vst3Config};

use crate::{Plugin, Policy, State, classes, installed, take_errors};

const RATE: f32 = 48_000.0;

/// The test plugin's DLL, as this build made it.
fn built() -> PathBuf {
    let exe = std::env::current_exe().unwrap();
    let name = "openwave_fx_test_plugin.dll";
    let mut found = Vec::new();
    for dir in exe.ancestors() {
        found.push(dir.join(name));
        if let Ok(builds) = std::fs::read_dir(dir.join("build").join("openwave-fx-test-plugin")) {
            found.extend(builds.flatten().map(|b| b.path().join("out").join(name)));
        }
    }
    found
        .into_iter()
        .filter_map(|p| Some((std::fs::metadata(&p).ok()?.modified().ok()?, p)))
        .max()
        .map(|(_, p)| p)
        .unwrap_or_else(|| panic!("{name} not built near {}", exe.display()))
}

/// A new folder holding the plugin as `Test.vst3`, a bundle like a real one.
fn folder() -> PathBuf {
    static N: AtomicUsize = AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!(
        "openwave-fx-vst3-{}-{}",
        std::process::id(),
        N.fetch_add(1, Ordering::Relaxed)
    ));
    let inner = dir.join(r"plugins\Test.vst3\Contents\x86_64-win");
    std::fs::create_dir_all(&inner).unwrap();
    std::fs::copy(built(), inner.join("Test.vst3")).unwrap();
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
    run(two.as_mut(), 1, 3 * RATE as usize);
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
