//! What the user set for every run of the built-in workflow.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::HarnessError;
use crate::runtime::LiliaHarnessRuntime;

const FILE_NAME: &str = "flow_settings.json";
const DEFAULT_COST_LIMIT_CENTS: u64 = 1_000;
/// As in the settings.
const MOST_CENTS: u64 = 100_000_000;

#[derive(Serialize, Deserialize)]
#[serde(default)]
struct FlowSettings {
    /// Most one run may spend, in US cents.
    cost_limit_cents: Option<u64>,
}

impl Default for FlowSettings {
    fn default() -> Self {
        Self {
            cost_limit_cents: Some(DEFAULT_COST_LIMIT_CENTS),
        }
    }
}

impl FlowSettings {
    fn is_sensible(&self) -> bool {
        let limit = self.cost_limit_cents;
        limit.is_none_or(|cents| (1..=MOST_CENTS).contains(&cents))
    }
}

impl LiliaHarnessRuntime {
    /// What a new run of 实现、审查、测试 may cost, in US cents.
    pub fn flow_cost_limit_cents(&self) -> Option<u64> {
        let stored = std::fs::read_to_string(self.flow_settings_path()).ok();
        // A file that makes no sense must not take the limit away.
        let settings: FlowSettings = stored
            .and_then(|stored| serde_json::from_str(&stored).ok())
            .filter(FlowSettings::is_sensible)
            .unwrap_or_default();
        settings.cost_limit_cents
    }

    pub fn set_flow_cost_limit_cents(&self, cents: Option<u64>) -> Result<(), HarnessError> {
        let path = self.flow_settings_path();
        let settings = FlowSettings {
            cost_limit_cents: cents.filter(|cents| *cents > 0),
        };
        let written = path.with_extension("json.tmp");
        let settings = serde_json::to_string_pretty(&settings)?;
        let replaced =
            std::fs::write(&written, settings).and_then(|()| std::fs::rename(&written, &path));
        if replaced.is_err() {
            let _ = std::fs::remove_file(&written);
        }
        Ok(replaced?)
    }

    fn flow_settings_path(&self) -> PathBuf {
        self.paths().home().join(FILE_NAME)
    }
}
