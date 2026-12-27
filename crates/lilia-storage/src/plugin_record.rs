//! What the user decided about the user plugins of a home, see `docs/design/user-plugins.md`.

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::PathBuf;
use std::sync::Mutex;

use lilia_contracts::{PluginUi, visible};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::{HomeWriter, LiliaDataPaths, Runs, config_file};

const FILE_NAME: &str = "plugin-ui.json";

/// Several threads change the file, which only one process writes.
static FILE_LOCK: Mutex<()> = Mutex::new(());

#[derive(Clone, Default, Serialize, Deserialize)]
struct RecordFile {
    #[serde(default)]
    plugins: BTreeMap<String, Entry>,
    /// The plugins found when consent was introduced were taken in.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    earlier_plugins_taken_in: bool,
    #[serde(flatten)]
    unknown: Map<String, Value>,
}

impl RecordFile {
    fn allow(&mut self, start: &PluginStart) {
        let entry = self.plugins.entry(start.plugin_id.clone()).or_default();
        entry.allowed = Some(start.digest.clone());
    }
}

#[derive(Clone, Default, Serialize, Deserialize)]
struct Entry {
    /// Of the start that the user allowed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    allowed: Option<String>,
    /// Of the version that the user was asked about and did not want to run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    declined: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    disabled: bool,
    /// Of the interface that the user switched on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    interface: Option<String>,
    #[serde(flatten)]
    unknown: Map<String, Value>,
}

/// What the user allows with a plugin: the commands that start it, and its tools that do not ask. The
/// content of its files is not part of it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginStart {
    pub plugin_id: String,
    /// All of what is run, in a form that hides nothing.
    pub command: String,
    pub unasked_tools: Vec<String>,
    digest: String,
}

impl PluginStart {
    /// `definition` is everything that decides what runs, of which `runs` is shown.
    pub fn new(
        plugin_id: &str,
        runs: &[Runs<'_>],
        unasked_tools: &[&str],
        definition: &Value,
    ) -> Self {
        let commands: Vec<String> = runs.iter().map(|runs| runs.render(true)).collect();
        let unasked_tools: BTreeSet<&str> = unasked_tools.iter().copied().collect();
        Self {
            plugin_id: plugin_id.to_owned(),
            command: commands.join(" && "),
            digest: digest(&(&unasked_tools, definition)),
            unasked_tools: unasked_tools.into_iter().map(visible).collect(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PluginConsent {
    Allowed,
    /// Never allowed.
    Missing,
    /// What was allowed looked different.
    Changed,
}

/// The decisions about all plugins. While they cannot be read, no plugin runs and none shows an
/// interface.
#[derive(Clone, Debug)]
pub struct PluginRecord {
    paths: LiliaDataPaths,
    writer: Option<HomeWriter>,
}

impl PluginRecord {
    pub fn new(writer: &HomeWriter) -> Self {
        Self {
            paths: writer.paths().clone(),
            writer: Some(writer.clone()),
        }
    }

    /// For a program that does not own the home. It cannot decide anything.
    pub fn read_only(paths: &LiliaDataPaths) -> Self {
        Self {
            paths: paths.clone(),
            writer: None,
        }
    }

    /// Fails while the decisions cannot be read.
    pub fn check(&self) -> io::Result<()> {
        self.read().map(|_| ())
    }

    pub fn consent(&self, start: &PluginStart) -> PluginConsent {
        match self.entry(&start.plugin_id).allowed {
            None => PluginConsent::Missing,
            Some(allowed) if allowed == start.digest => PluginConsent::Allowed,
            Some(_) => PluginConsent::Changed,
        }
    }

    pub fn allow(&self, start: &PluginStart) -> io::Result<()> {
        self.update(|file| file.allow(start))
    }

    /// Whether the user need not be asked about this version by itself.
    pub fn is_declined(&self, start: &PluginStart, version: &str) -> bool {
        self.entry(&start.plugin_id).declined == Some(digest(&(version, &start.digest)))
    }

    /// Remembers that the user did not want to run these versions. They can still be allowed.
    pub fn decline(&self, starts: &[(PluginStart, String)]) -> io::Result<()> {
        self.update(|file| {
            for (start, version) in starts {
                let entry = file.plugins.entry(start.plugin_id.clone()).or_default();
                entry.declined = Some(digest(&(version, &start.digest)));
            }
        })
    }

    /// Allows the plugins that ran before their users were asked. This happens once in a home.
    pub fn take_in_earlier(&self, starts: &[PluginStart]) -> io::Result<()> {
        // A damaged record is not a home without one.
        if self.read()?.earlier_plugins_taken_in {
            return Ok(());
        }
        self.update(|file| {
            starts.iter().for_each(|start| file.allow(start));
            file.earlier_plugins_taken_in = true;
        })
    }

    /// Whether the user stopped the plugin, which then does not start by itself.
    pub fn is_disabled(&self, plugin_id: &str) -> bool {
        self.entry(plugin_id).disabled
    }

    fn entry(&self, plugin_id: &str) -> Entry {
        let recorded = self.read().ok();
        recorded
            .and_then(|mut file| file.plugins.remove(plugin_id))
            .unwrap_or_default()
    }

    pub fn set_disabled(&self, plugin_id: &str, disabled: bool) -> io::Result<()> {
        if self.is_disabled(plugin_id) == disabled && self.check().is_ok() {
            return Ok(());
        }
        self.update(|file| {
            file.plugins
                .entry(plugin_id.to_owned())
                .or_default()
                .disabled = disabled
        })
    }

    /// Whether the user switched on an interface of this plugin, and whether it was this one.
    pub fn interface_choice(&self, plugin_id: &str, interface: &PluginUi) -> InterfaceChoice {
        match self.entry(plugin_id).interface {
            None => InterfaceChoice::Off,
            Some(chosen) if chosen == digest(interface) => InterfaceChoice::On,
            Some(_) => InterfaceChoice::Changed,
        }
    }

    /// Switches on exactly the `interface` the user saw, or any off.
    pub fn choose_interface(
        &self,
        plugin_id: &str,
        interface: Option<&PluginUi>,
    ) -> io::Result<()> {
        let chosen = interface.map(digest);
        self.update(|file| {
            file.plugins
                .entry(plugin_id.to_owned())
                .or_default()
                .interface = chosen;
        })
    }

    /// Another plugin may come to have the name of one that was deleted.
    pub fn forget(&self, plugin_id: &str) -> io::Result<()> {
        if self
            .read()
            .is_ok_and(|file| !file.plugins.contains_key(plugin_id))
        {
            return Ok(());
        }
        self.update(|file| {
            file.plugins.remove(plugin_id);
        })
    }

    /// Forgets the plugins that are no longer there.
    pub fn keep_only(&self, plugin_ids: &BTreeSet<String>) -> io::Result<()> {
        let is_gone = |id: &String| !plugin_ids.contains(id);
        if self.writer.is_none() || !self.read()?.plugins.keys().any(is_gone) {
            return Ok(());
        }
        self.update(|file| file.plugins.retain(|id, _| !is_gone(id)))
    }

    fn update(&self, change: impl FnOnce(&mut RecordFile)) -> io::Result<()> {
        if self.writer.is_none() {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "another program may be writing this home",
            ));
        }
        let _writing = FILE_LOCK.lock();
        let mut file = match self.read() {
            // It allowed nothing, so all that starting over costs is being asked again.
            // That goes for the earlier plugins too, which are taken in only once.
            Err(err) if err.kind() == io::ErrorKind::InvalidData => RecordFile {
                earlier_plugins_taken_in: true,
                ..RecordFile::default()
            },
            file => file?,
        };
        change(&mut file);
        config_file::write(&self.file(), &file)
    }

    fn read(&self) -> io::Result<RecordFile> {
        config_file::read(&self.file())
    }

    fn file(&self) -> PathBuf {
        self.paths.home().join("config").join(FILE_NAME)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum InterfaceChoice {
    #[default]
    Off,
    On,
    /// The one that was switched on looked different, so this one is off.
    Changed,
}

fn digest(content: &impl Serialize) -> String {
    config_file::digest(&serde_json::to_string(content).expect("plain data is JSON"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::WriterRole;

    fn interface(prompt: &str) -> PluginUi {
        let ui =
            format!(r#"{{"api_version":1,"commands":[{{"name":"find","prompt":"{prompt}"}}]}}"#);
        PluginUi::read("tracker", &ui, &[]).unwrap()
    }

    #[test]
    fn decisions_last_and_an_interface_counts_as_it_was_seen() {
        let home = tempfile::tempdir().unwrap();
        let paths = LiliaDataPaths::from_home(home.path());
        let writer = HomeWriter::acquire(&paths, WriterRole::Command).unwrap();
        let record = PluginRecord::new(&writer);
        let reader = PluginRecord::read_only(&paths);
        assert!(!reader.is_disabled("tracker"));

        record.set_disabled("tracker", true).unwrap();
        let seen = interface("a");
        record.choose_interface("tracker", Some(&seen)).unwrap();
        assert!(reader.is_disabled("tracker") && !reader.is_disabled("other"));
        assert_eq!(
            reader.interface_choice("tracker", &seen),
            InterfaceChoice::On
        );
        assert_eq!(
            reader.interface_choice("tracker", &interface("b")),
            InterfaceChoice::Changed
        );
        assert_eq!(
            reader.interface_choice("other", &seen),
            InterfaceChoice::Off
        );
        assert!(reader.set_disabled("tracker", false).is_err());

        record.forget("tracker").unwrap();
        assert!(!reader.is_disabled("tracker"));
        assert_eq!(
            reader.interface_choice("tracker", &seen),
            InterfaceChoice::Off
        );
    }

    fn start(id: &str, args: &[&str], unasked: &[&str]) -> PluginStart {
        let args: Vec<String> = args.iter().map(ToString::to_string).collect();
        let runs = Runs::Program {
            directory: None,
            env: &BTreeMap::new(),
            program: "sh",
            args: &args,
        };
        PluginStart::new(id, &[runs], unasked, &serde_json::json!(args))
    }

    #[test]
    fn a_plugin_is_allowed_with_what_starts_it() {
        let home = tempfile::tempdir().unwrap();
        let paths = LiliaDataPaths::from_home(home.path());
        let writer = HomeWriter::acquire(&paths, WriterRole::Command).unwrap();
        let record = PluginRecord::new(&writer);
        let one = start("one", &["./run.sh"], &["one.b", "one.a"]);
        assert_eq!(one.command, "sh ./run.sh");
        assert_eq!(record.consent(&one), PluginConsent::Missing);
        record.allow(&one).unwrap();
        let reordered = start("one", &["./run.sh"], &["one.a", "one.b"]);
        assert_eq!(record.consent(&reordered), PluginConsent::Allowed);
        for changed in [
            start("one", &["./other.sh"], &["one.a", "one.b"]),
            start("one", &["./run.sh"], &["one.a", "one.b", "one.c"]),
            start("one", &["./run.sh\u{202e}"], &["one.a", "one.b"]),
        ] {
            assert_eq!(record.consent(&changed), PluginConsent::Changed);
        }
        let namesake = start("two", &["./run.sh"], &[]);
        assert_eq!(record.consent(&namesake), PluginConsent::Missing);
        record.forget("one").unwrap();
        assert_eq!(record.consent(&one), PluginConsent::Missing);
    }

    #[test]
    fn a_version_is_declined_and_the_next_one_is_not() {
        let home = tempfile::tempdir().unwrap();
        let paths = LiliaDataPaths::from_home(home.path());
        let writer = HomeWriter::acquire(&paths, WriterRole::Command).unwrap();
        let record = PluginRecord::new(&writer);
        let one = start("one", &["./run.sh"], &[]);
        assert!(!record.is_declined(&one, "1.0"));
        record.decline(&[(one.clone(), "1.0".into())]).unwrap();
        assert!(record.is_declined(&one, "1.0"));
        assert_eq!(record.consent(&one), PluginConsent::Missing);
        assert!(!record.is_declined(&one, "1.1"));
        assert!(!record.is_declined(&start("one", &["./other.sh"], &[]), "1.0"));
        record.forget("one").unwrap();
        assert!(!record.is_declined(&one, "1.0"));
    }

    #[test]
    fn what_was_decided_about_a_plugin_goes_with_it() {
        let home = tempfile::tempdir().unwrap();
        let paths = LiliaDataPaths::from_home(home.path());
        let writer = HomeWriter::acquire(&paths, WriterRole::Command).unwrap();
        let record = PluginRecord::new(&writer);
        let (one, two) = (start("one", &[], &[]), start("two", &[], &[]));
        record.allow(&one).unwrap();
        record.allow(&two).unwrap();
        let there = BTreeSet::from(["two".to_owned(), "three".to_owned()]);
        PluginRecord::read_only(&paths).keep_only(&there).unwrap();
        assert_eq!(record.consent(&one), PluginConsent::Allowed);
        record.keep_only(&there).unwrap();
        assert_eq!(record.consent(&one), PluginConsent::Missing);
        assert_eq!(record.consent(&two), PluginConsent::Allowed);
    }

    #[test]
    fn earlier_plugins_are_taken_in_once() {
        let home = tempfile::tempdir().unwrap();
        let paths = LiliaDataPaths::from_home(home.path());
        let writer = HomeWriter::acquire(&paths, WriterRole::Command).unwrap();
        let record = PluginRecord::new(&writer);
        let (one, two) = (start("one", &[], &[]), start("two", &[], &[]));
        record.take_in_earlier(std::slice::from_ref(&one)).unwrap();
        record.take_in_earlier(std::slice::from_ref(&two)).unwrap();
        assert_eq!(record.consent(&one), PluginConsent::Allowed);
        assert_eq!(record.consent(&two), PluginConsent::Missing);

        for damaged in ["", "{\"plugins\":{\"one\":", "{\"plugins\":[]}"] {
            std::fs::write(record.file(), damaged).unwrap();
            assert!(record.check().is_err());
            assert!(record.take_in_earlier(std::slice::from_ref(&one)).is_err());
            assert_eq!(record.consent(&one), PluginConsent::Missing);
            record.allow(&two).unwrap();
            assert_eq!(record.consent(&two), PluginConsent::Allowed);
            record.take_in_earlier(std::slice::from_ref(&one)).unwrap();
            assert_eq!(record.consent(&one), PluginConsent::Missing);
        }
    }

    #[test]
    fn what_a_newer_version_wrote_is_kept() {
        let home = tempfile::tempdir().unwrap();
        let paths = LiliaDataPaths::from_home(home.path());
        let writer = HomeWriter::acquire(&paths, WriterRole::Command).unwrap();
        let record = PluginRecord::new(&writer);
        std::fs::create_dir_all(home.path().join("config")).unwrap();
        std::fs::write(
            record.file(),
            r#"{"later":1,"plugins":{"one":{"later":2}}}"#,
        )
        .unwrap();
        record.set_disabled("one", true).unwrap();
        let raw = std::fs::read_to_string(record.file()).unwrap();
        let file: Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(
            file,
            serde_json::json!({ "later": 1, "plugins": { "one": { "later": 2, "disabled": true } } })
        );
    }
}
