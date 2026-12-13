//! Named effect chains. Built-in presets live in `presets/*.toml` and are
//! compiled in; users can write their own in the same format.

use serde::{Deserialize, Serialize};

use crate::EffectConfig;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Preset {
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default, rename = "effect")]
    pub effects: Vec<EffectConfig>,
}

impl Preset {
    /// Read a preset and check every effect's settings.
    pub fn parse(text: &str) -> Result<Self, String> {
        let p: Preset = toml::from_str(text).map_err(|e| e.to_string())?;
        for e in &p.effects {
            e.validate().map_err(|e| e.to_string())?;
        }
        Ok(p)
    }
}

/// Built-in presets: (key, TOML).
const BUILT_IN: [(&str, &str); 4] = [
    ("clean", include_str!("../presets/clean.toml")),
    ("broadcast", include_str!("../presets/broadcast.toml")),
    ("quiet-room", include_str!("../presets/quiet-room.toml")),
    ("robot", include_str!("../presets/robot.toml")),
];

/// Every built-in preset with its key, in a fixed order.
pub fn presets() -> Vec<(&'static str, Preset)> {
    BUILT_IN
        .iter()
        .map(|(key, text)| {
            let p = Preset::parse(text)
                .unwrap_or_else(|e| panic!("built-in preset {key} is invalid: {e}"));
            (*key, p)
        })
        .collect()
}

/// One built-in preset by key.
pub fn preset(key: &str) -> Option<Preset> {
    presets()
        .into_iter()
        .find(|(k, _)| *k == key)
        .map(|(_, p)| p)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Chain;
    use crate::test_signal::*;

    #[test]
    fn built_in_presets_are_valid_and_run() {
        let all = presets();
        assert_eq!(all.len(), BUILT_IN.len());
        for (key, p) in all {
            assert!(!p.effects.is_empty(), "{key}");
            let mut c = Chain::new(&p.effects).unwrap();
            c.prepare(RATE, 2);
            let mono = sine(220.0, 0.5, 0.3);
            let mut x: Vec<f32> = mono.iter().flat_map(|s| [*s, *s]).collect();
            c.process(&mut x);
            assert!(x.iter().all(|s| s.is_finite() && s.abs() <= 1.0), "{key}");
            assert_eq!(c.latency(), 0, "{key}");
        }
    }

    #[test]
    fn finds_presets_by_key() {
        assert_eq!(preset("clean").unwrap().name, "Clean voice");
        assert!(preset("nope").is_none());
    }

    #[test]
    fn rejects_bad_presets() {
        assert!(Preset::parse("name = \"x\"\nbogus = 1\n").is_err());
        assert!(Preset::parse("name = \"x\"\n[[effect]]\ntype = \"gain\"\ngain = 99\n").is_err());
    }
}
